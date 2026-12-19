//! Pool de conexões Redis por (host, banco) e as duas chamadas de metadados
//! (ping e tamanho dos bancos) usadas pelo resto da aplicação. Toda conexão
//! e toda resposta tem um timeout de 5 segundos: sem isso, uma VPN caindo
//! no meio travaria a interface indefinidamente.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use redis::aio::MultiplexedConnection;
use redis::cluster::ClusterClientBuilder;
use redis::{AsyncConnectionConfig, Client};

use super::cluster::{
    Conn, NodeAddr, Topology, ask_in, cluster_enabled, is_stale_topology, moved_in,
    parse_cluster_slots,
};
use super::config::Host;
use super::log::{LogEntry, LogKind, LogRing, now_ms};

/// Tempo máximo de espera para abrir uma conexão ou receber uma resposta do
/// Redis.
const TIMEOUT: Duration = Duration::from_secs(5);

/// Erros de conexão e protocolo. `Display` é em português e sempre cita o
/// nome do host envolvido, para que a UI mostre uma mensagem útil sem travar.
#[derive(Debug, thiserror::Error)]
pub enum ConnError {
    #[error("não foi possível conectar ao host \"{host}\": {detail}")]
    Unreachable { host: String, detail: String },

    #[error("o host \"{host}\" recusou a autenticação")]
    Auth { host: String },

    #[error(
        "o host \"{host}\" está em modo cluster, onde só existe o banco 0 \
         (é o caso de todo ElastiCache/Valkey serverless da AWS) — \
         edite o host e troque o banco para 0"
    )]
    ClusterSingleDb { host: String },

    #[error(
        "o host \"{host}\" é cluster e não foi possível ver os nós: {detail}. \
         O app não opera um cluster vendo só parte dele."
    )]
    ClusterTopology { host: String, detail: String },

    #[error("erro de protocolo do Redis: {0}")]
    Protocol(String),

    #[error("a chave \"{0}\" não existe mais")]
    KeyGone(String),

    #[error("a chave \"{key}\" é do tipo \"{kind}\", que não é editável neste produto")]
    NotEditable { key: String, kind: String },

    #[error(
        "não foi possível confirmar se a última operação na chave \"{key}\" foi aplicada \
         (a conexão caiu durante a escrita: {detail}) — confira o estado atual da chave antes \
         de tentar de novo"
    )]
    Ambiguous { key: String, detail: String },

    #[error(
        "a topologia do cluster \"{host}\" mudou durante a operação. \
         Tente de novo em instantes."
    )]
    ClusterMoved { host: String },

    #[error(
        "conectou ao cluster \"{host}\", mas não ao nó {node}. O cluster entrega o endereço \
         interno de cada nó, e esta máquina precisa alcançar todos eles (VPN/rede), \
         não só o endpoint."
    )]
    ClusterNodeUnreachable { host: String, node: String },

    #[error(
        "o host \"{host}\" respondeu como cluster, mas não foi detectado como tal \
         (o usuário não pode ler INFO nem CLUSTER). Peça ao administrador a \
         permissão de INFO ou CLUSTER."
    )]
    ClusterUndetected { host: String },

    #[error(
        "o app montou um comando com chaves de slots diferentes no cluster — \
         isso é um defeito do Suga-Redis, não do banco."
    )]
    CrossSlot,
}

/// Tentativas por comando do cliente de cluster (a biblioteca usa 16, com
/// espera crescente). Duas bastam para um failover curto e mantêm um nó fora
/// do ar falhando em segundos. Medido (`black_hole_node_fails_within_the_
/// ceiling`): um nó anunciado que não responde nada (pacotes somem, sem
/// recusa) vira `ClusterNodeUnreachable` em ~10 s — o timeout de conexão do
/// cliente de cluster (5 s) mais o da sondagem que nomeia o nó (5 s). Porta
/// fechada (recusa imediata) falha em milissegundos.
const CLUSTER_CLIENT_RETRIES: u32 = 2;

/// Resultado padrão das operações deste módulo.
pub type Result<T> = std::result::Result<T, ConnError>;

/// Pool de conexões multiplexadas, uma por (host, banco). `get` abre a
/// conexão na primeira chamada e reaproveita a mesma depois disso.
///
/// A chave do cache é `(host.id, db)`, não só `host.id`: uma
/// `MultiplexedConnection` é um único socket físico compartilhado por quem
/// quer que a use, e qual banco está selecionado é estado desse socket
/// (`SELECT`). Se duas chamadas lógicas quisessem bancos diferentes do
/// mesmo host sobre a mesma conexão cacheada, um `SELECT` de uma
/// interferiria na outra no meio de qualquer operação — a app varre bancos
/// de 0 a 15 e várias tasks recebem `db` como parâmetro explícito, então
/// isso não é hipotético.
pub struct Pool {
    connections: Mutex<HashMap<(String, u8), Conn>>,
    connection_timeout: Duration,
    response_timeout: Duration,
    /// Anel onde `connect`/`drop_host` registram o que acontece com o
    /// socket. `new`/`with_timeouts` dão ao pool um anel próprio e
    /// descartável — só `with_log` troca por um compartilhado (ver seu
    /// comentário).
    logs: Arc<LogRing>,
    /// Quantos shards cada host tinha na última conexão aberta (por id);
    /// `drop_host` o esquece, porque a topologia pode ter mudado.
    shards_seen: Mutex<HashMap<String, u32>>,
    /// Conexões simples direto a cada nó de um cluster, por (host.id, nó).
    /// É por elas que `run_once` escreve no cluster: o cliente de cluster
    /// reenvia sozinho em erro de IO, e uma escrita sem reenvio não pode
    /// passar por ele. Sempre no banco 0 (o único do cluster).
    node_connections: Mutex<HashMap<(String, NodeAddr), MultiplexedConnection>>,
}

impl Default for Pool {
    fn default() -> Pool {
        Pool::new()
    }
}

/// Instala o provedor de criptografia do `rustls`, uma vez por processo.
///
/// O `rustls` 0.23 não escolhe um sozinho: ele exige que o programa diga
/// qual usar, e ENTRA EM PÂNICO ao montar a primeira conexão se ninguém
/// disser. O `redis` habilita um provedor só nas dependências de teste
/// dele, então quem usa a biblioteca precisa trazer o seu. Sem isso, todo
/// host marcado com TLS era impossível de conectar — e como o Redis de
/// teste fala em texto puro, nenhum teste encostava nesse caminho.
///
/// `ring` e não `aws-lc-rs`: o segundo precisa de cmake e de um compilador
/// C, o que complicaria o build do linux dentro do contêiner sem nada em
/// troca aqui.
///
/// Mora aqui, na primeira conexão TLS, e não no `main`: assim vale igual
/// para a janela, para o servidor MCP e para os testes, sem depender de
/// ninguém lembrar de chamá-lo na ordem certa.
fn garantir_provedor_tls() {
    static UMA_VEZ: std::sync::Once = std::sync::Once::new();
    UMA_VEZ.call_once(|| {
        // Falha se outro já instalou um provedor; nesse caso o que está lá
        // serve, e insistir seria pior.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

impl Pool {
    /// Pool com o timeout padrão de 5 segundos para conectar e para
    /// esperar resposta — o valor que deve ser usado em produção.
    pub fn new() -> Pool {
        Pool::with_timeouts(TIMEOUT, TIMEOUT)
    }

    /// Pool com timeouts customizados. Existe para que os testes possam
    /// injetar timeouts curtos e exercitar de verdade o caminho de "host
    /// parou de responder", sem esperar 5 segundos de verdade.
    pub fn with_timeouts(connection_timeout: Duration, response_timeout: Duration) -> Pool {
        Pool {
            connections: Mutex::new(HashMap::new()),
            connection_timeout,
            response_timeout,
            logs: Arc::new(LogRing::new()),
            shards_seen: Mutex::new(HashMap::new()),
            node_connections: Mutex::new(HashMap::new()),
        }
    }

    /// Troca o anel de log do pool pelo `logs` informado, descartando o anel
    /// próprio que `new`/`with_timeouts` criaram. Existe para a Task 3: o
    /// `AppState` guarda um único `Arc<LogRing>` e o entrega aqui, para que
    /// as entradas de conexão deste pool caiam no mesmo anel que a fachada
    /// usa para falhas e operações lentas — sem isso, cada um teria seu
    /// próprio histórico e a UI veria metade da história.
    pub fn with_log(mut self, logs: Arc<LogRing>) -> Pool {
        self.logs = logs;
        self
    }

    /// Devolve a conexão do (host, banco), abrindo-a (e cacheando) se ainda
    /// não existir uma. O `SELECT` desse banco acontece uma vez, embutido na
    /// URL de conexão (ver `build_url`), no momento em que a conexão é
    /// criada — não a cada operação. É na abertura que se decide se o host
    /// é cluster (ver `connect`); a `Conn` cacheada carrega essa decisão.
    pub async fn get(&self, host: &Host, db: u8, password: Option<&str>) -> Result<Conn> {
        let key = (host.id.clone(), db);
        if let Some(conn) = self.connections.lock().unwrap().get(&key) {
            return Ok(conn.clone());
        }

        let conn = self.connect(host, db, password).await?;
        self.shards_seen
            .lock()
            .unwrap()
            .insert(host.id.clone(), conn.shards());

        // Outra chamada concorrente pode ter aberto a conexão primeiro
        // enquanto esperávamos `connect`; nesse caso ficamos com a que já
        // está no mapa, para que nunca haja duas conexões vivas por
        // (host, banco).
        let mut connections = self.connections.lock().unwrap();
        Ok(connections.entry(key).or_insert(conn).clone())
    }

    /// Descarta todas as conexões cacheadas do host (se houver, em
    /// qualquer banco), forçando conexões novas na próxima chamada a
    /// `get`. Evicta por host inteiro, não só o `(host, db)` que falhou,
    /// porque a classificação de erro de conexão (`ConnError::Unreachable`)
    /// normalmente indica que o socket caiu — e um socket é compartilhado
    /// por todos os bancos abertos daquele host.
    ///
    /// Recebe o `Host` inteiro, não só o id: o id é a chave usada para
    /// achar as conexões no mapa, mas o nome (`host.name`) é o que vai para
    /// o anel de log quando havia algo para descartar — ver `LogEntry::host`
    /// em `core::log`.
    pub fn drop_host(&self, host: &Host) {
        // Verifica se havia algo a descartar antes de mexer no mapa: sem
        // isso, todo `drop_host` (inclusive os chamados por `with_retry`
        // antes de uma conexão sequer ter sido aberta) empurraria uma
        // entrada "disconnect" vazia no anel.
        let had_connections = {
            let mut connections = self.connections.lock().unwrap();
            let had_connections = connections.keys().any(|(host_id, _db)| host_id == &host.id);
            connections.retain(|(host_id, _db), _conn| host_id != &host.id);
            self.shards_seen.lock().unwrap().remove(&host.id);
            // As conexões de nó do cluster (ver `run_once`) vão junto: um
            // socket morto ou uma topologia velha valem para elas também.
            let mut nodes = self.node_connections.lock().unwrap();
            let had_nodes = nodes.keys().any(|(host_id, _node)| host_id == &host.id);
            nodes.retain(|(host_id, _node), _conn| host_id != &host.id);
            had_connections || had_nodes
        };

        if had_connections {
            self.logs.push(LogEntry {
                at_ms: now_ms(),
                kind: LogKind::Connection,
                host: host.name.clone(),
                db: None,
                operation: "disconnect".to_string(),
                duration_ms: None,
                detail: None,
            });
        }
    }

    /// Só para teste: põe uma conexão já montada no mapa.
    #[cfg(test)]
    pub(crate) fn inject_for_test(&self, host: &Host, db: u8, conn: Conn) {
        // Como `get` faz ao abrir: o mapa de shards acompanha a `Conn`.
        self.shards_seen
            .lock()
            .unwrap()
            .insert(host.id.clone(), conn.shards());
        self.connections
            .lock()
            .unwrap()
            .insert((host.id.clone(), db), conn);
    }

    /// Shards do host na última conexão aberta, sem abrir nenhuma; `None`
    /// se não há conexão conhecida (nunca conectou, ou `drop_host` esqueceu).
    pub fn known_shards(&self, host_id: &str) -> Option<u32> {
        self.shards_seen.lock().unwrap().get(host_id).copied()
    }

    /// Se o host é cluster e quantos shards tem (1 no modo simples), a
    /// partir da conexão do banco padrão do host (`host.db`), qualquer que
    /// seja o banco aberto na tela: num cluster só existe o banco 0 (e
    /// `host.db` tem de ser 0, ou a conexão falha com `ClusterSingleDb`); no
    /// modo simples a resposta é sempre `(false, 1)`, em qualquer banco.
    pub async fn topology(&self, host: &Host, pw: Option<&str>) -> Result<(bool, u32)> {
        let conn = self.get(host, host.db, pw).await?;
        Ok((conn.is_cluster(), conn.shards()))
    }

    /// Abre a conexão simples como sempre e pergunta `INFO cluster`. Só com
    /// `cluster_enabled:1` troca para o cliente de cluster; qualquer outra
    /// resposta (seção vazia do serverless, `cluster_enabled:0`, comando
    /// recusado) fica no modo simples, exatamente como antes.
    async fn connect(&self, host: &Host, db: u8, password: Option<&str>) -> Result<Conn> {
        let start = Instant::now();
        let mut single = self.connect_single(host, db, password).await?;

        let mut info_cmd = redis::cmd("INFO");
        info_cmd.arg("cluster");
        let info: String = match info_cmd.query_async(&mut single).await {
            Ok(info) => info,
            // Socket que morre aqui é falha de conexão, não "não é cluster".
            Err(err) if err.is_io_error() => {
                let classified = classify(host, err);
                self.log_connect(host, db, None, Some(classified.to_string()));
                return Err(classified);
            }
            // `INFO` recusado (ACL, servidor gerenciado). Um usuário sem
            // `INFO` num cluster de verdade não pode cair no modo simples por
            // isso: sonda `CLUSTER SLOTS`. Topologia válida é cluster; erro ou
            // resposta estranha, o caminho de sempre. (O serverless devolve
            // `INFO` vazio, não recusado, e nem chega aqui.)
            Err(_) => {
                let probe: redis::RedisResult<redis::Value> = redis::cmd("CLUSTER")
                    .arg("SLOTS")
                    .query_async(&mut single)
                    .await;
                match probe {
                    Err(err) if err.is_io_error() => {
                        let classified = classify(host, err);
                        self.log_connect(host, db, None, Some(classified.to_string()));
                        return Err(classified);
                    }
                    Ok(slots) if parse_cluster_slots(&slots, &host.addr).is_ok() => {
                        "cluster_enabled:1".to_string()
                    }
                    _ => String::new(),
                }
            }
        };

        if !cluster_enabled(&info) {
            let elapsed_ms = start.elapsed().as_millis() as u64;
            self.log_connect(host, db, Some(elapsed_ms), None);
            return Ok(Conn::Single(single));
        }

        match self.connect_cluster(host, db, password, &mut single).await {
            Ok(conn) => {
                let elapsed_ms = start.elapsed().as_millis() as u64;
                let detail = format!("cluster · {} shards", conn.shards());
                self.log_connect(host, db, Some(elapsed_ms), Some(detail));
                Ok(conn)
            }
            Err(err) => {
                // Nunca cair para o modo simples: ver só um shard e chamar
                // isso de banco é o erro silencioso que o modo cluster evita.
                self.log_connect(host, db, None, Some(err.to_string()));
                Err(err)
            }
        }
    }

    /// Lê a topologia pela conexão simples (`CLUSTER SLOTS`) e abre o
    /// cliente de cluster com o endereço cadastrado, as mesmas credenciais,
    /// o mesmo TLS (vem do esquema da URL) e os mesmos timeouts. O texto
    /// dos erros já vem sem URL nem senha (a do driver é classificada antes
    /// de virar texto). Falha de IO ao abrir o cliente é um nó anunciado que
    /// esta máquina não alcança: `ClusterNodeUnreachable`, com o nó nomeado.
    async fn connect_cluster(
        &self,
        host: &Host,
        db: u8,
        password: Option<&str>,
        single: &mut MultiplexedConnection,
    ) -> Result<Conn> {
        let topology_error = |detail: String| ConnError::ClusterTopology {
            host: host.name.clone(),
            detail,
        };
        let slots: redis::Value = redis::cmd("CLUSTER")
            .arg("SLOTS")
            .query_async(single)
            .await
            .map_err(|err| topology_error(classify(host, err).to_string()))?;
        let topology = parse_cluster_slots(&slots, &host.addr).map_err(topology_error)?;

        // Poucas tentativas por comando: o padrão da biblioteca (16, com
        // espera crescente) deixaria um nó anunciado e fora do ar prender o
        // app por minutos, muito além do timeout de conexão. Escritas sem
        // reenvio nem passam por este cliente (ver `run_once`).
        let client = ClusterClientBuilder::new(vec![build_url(host, db, password)])
            .connection_timeout(self.connection_timeout)
            .response_timeout(self.response_timeout)
            .retries(CLUSTER_CLIENT_RETRIES)
            .build()
            .map_err(|err| topology_error(classify(host, err).to_string()))?;
        let mut conn = match client.get_async_connection().await {
            Ok(conn) => conn,
            Err(err) if err.is_io_error() => {
                return Err(self.unreachable_primary(host, password, &topology).await);
            }
            Err(err) => return Err(topology_error(classify(host, err).to_string())),
        };

        // O cliente abre a conexão mesmo com nós anunciados fora do ar e só
        // reclama quando um comando precisa deles, no meio de uma varredura.
        // Um `PING` a cada primário agora troca esse erro tardio por um que
        // nomeia o nó, antes de a pessoa ver qualquer dado.
        for primary in &topology.primaries {
            let routing = redis::cluster_routing::RoutingInfo::SingleNode(
                redis::cluster_routing::SingleNodeRoutingInfo::ByAddress {
                    host: primary.host.clone(),
                    port: primary.port,
                },
            );
            if let Err(err) = conn.route_command(redis::cmd("PING"), routing).await {
                return Err(match classify(host, node_io_error(primary, err)) {
                    unreachable @ ConnError::ClusterNodeUnreachable { .. } => unreachable,
                    other => topology_error(other.to_string()),
                });
            }
        }

        Ok(Conn::Cluster {
            conn,
            topology: Arc::new(topology),
        })
    }

    /// O cliente de cluster não diz qual nó falhou; abre uma conexão simples
    /// a cada primário anunciado, em sequência, e nomeia o primeiro que não
    /// responde. Se todos respondem (falha passageira), o erro é de topologia.
    /// As conexões de sondagem não ficam guardadas: a conexão ao host falhou,
    /// e nada dela pode sobrar no pool.
    async fn unreachable_primary(
        &self,
        host: &Host,
        password: Option<&str>,
        topology: &Topology,
    ) -> ConnError {
        for primary in &topology.primaries {
            let probe = self
                .connect_single(&node_host(host, primary), 0, password)
                .await;
            if let Err(ConnError::Unreachable { .. }) = probe {
                return ConnError::ClusterNodeUnreachable {
                    host: host.name.clone(),
                    node: primary.to_string(),
                };
            }
        }
        ConnError::ClusterTopology {
            host: host.name.clone(),
            detail: "não foi possível abrir a conexão com todos os nós".to_string(),
        }
    }

    /// A conexão multiplexada de sempre, com o registro de falha no anel.
    async fn connect_single(
        &self,
        host: &Host,
        db: u8,
        password: Option<&str>,
    ) -> Result<MultiplexedConnection> {
        if host.tls {
            garantir_provedor_tls();
        }

        let url = build_url(host, db, password);

        let client = match Client::open(url) {
            Ok(client) => client,
            Err(err) => {
                let classified = classify(host, err);
                self.log_connect(host, db, None, Some(classified.to_string()));
                return Err(classified);
            }
        };

        let config = AsyncConnectionConfig::new()
            .set_connection_timeout(Some(self.connection_timeout))
            .set_response_timeout(Some(self.response_timeout));

        client
            .get_multiplexed_async_connection_with_config(&config)
            .await
            .map_err(|err| {
                let classified = classify(host, err);
                self.log_connect(host, db, None, Some(classified.to_string()));
                classified
            })
    }

    /// Registra uma tentativa de abrir o socket de `(host, db)` no anel de
    /// log: `duration_ms` preenchido e `detail` ausente numa conexão bem
    /// sucedida, ou o inverso numa falha. `detail` é sempre o `Display` do
    /// `ConnError` já classificado (`classify`), nunca a URL de conexão —
    /// que embute a senha (ver `build_url`) — nem o erro cru do driver, que
    /// poderia carregar o mesmo texto.
    fn log_connect(&self, host: &Host, db: u8, duration_ms: Option<u64>, detail: Option<String>) {
        self.logs.push(LogEntry {
            at_ms: now_ms(),
            kind: LogKind::Connection,
            host: host.name.clone(),
            db: Some(db),
            operation: "connect".to_string(),
            duration_ms,
            detail,
        });
    }

    /// Roda uma operação assíncrona arbitrária sobre a conexão cacheada do
    /// host, entregando-lhe uma cópia da conexão multiplexada (clonar é só
    /// clonar o handle, não abrir socket novo). Se a operação falhar por um
    /// erro de conexão (a conexão cacheada morreu — ex.: a rede caiu depois
    /// que ela foi aberta, e ninguém chamou `drop_host` para avisar o pool
    /// disso), descarta essa conexão e tenta de novo exatamente uma vez com
    /// uma conexão nova. Erros lógicos do Redis (ex.: um tipo errado de
    /// comando para a chave) não disparam esse retry — eles não dizem nada
    /// sobre a saúde da conexão.
    ///
    /// Generaliza o que antes só `run` fazia para um `redis::Cmd` único: a
    /// varredura de chaves (`scan_all`, em `core::keys`) precisa de várias
    /// idas e vindas sobre a mesma tentativa de conexão — o cursor do
    /// `SCAN` e lotes de metadados em pipeline — então a operação aqui é
    /// uma closure arbitrária, não um comando isolado. `pub(crate)` porque
    /// `core::keys` precisa chamá-la diretamente.
    pub(crate) async fn with_retry<T, F, Fut>(
        &self,
        host: &Host,
        db: u8,
        password: Option<&str>,
        operation: F,
    ) -> Result<T>
    where
        F: Fn(Conn) -> Fut,
        Fut: std::future::Future<Output = std::result::Result<T, redis::RedisError>>,
    {
        let conn = self.get(host, db, password).await?;
        let cluster = conn.is_cluster();

        match operation(conn).await {
            Ok(value) => Ok(value),
            Err(err) => {
                // `MOVED`/`ASK`: a topologia guardada ficou velha. Descarta as
                // conexões (a próxima chamada relê `CLUSTER SLOTS`) e falha
                // esta — reenviar com a mesma topologia só repetiria o erro.
                if is_stale_topology(&err) {
                    self.drop_host(host);
                    return Err(stale_topology_error(host, cluster));
                }
                match classify(host, err) {
                    ConnError::Unreachable { .. } => {
                        self.drop_host(host);
                        let conn = self.get(host, db, password).await?;
                        operation(conn).await.map_err(|err| classify(host, err))
                    }
                    // Nó fora do ar: a topologia guardada pode estar velha.
                    // Sem retry (o app já nomeou o nó), mas a próxima chamada
                    // relê tudo.
                    classified @ ConnError::ClusterNodeUnreachable { .. } => {
                        self.drop_host(host);
                        Err(classified)
                    }
                    classified => Err(classified),
                }
            }
        }
    }

    /// `with_retry` para uma varredura completa (árvore, busca, exclusão em
    /// massa, métricas): antes, relê a topologia do cluster (spec §3, "a
    /// lista de primários é lida no início da varredura"). Sem isso, um shard
    /// novo ficaria de fora em silêncio — o cliente de cluster segue `MOVED`
    /// sozinho, então quase nunca há um erro que force a releitura. No modo
    /// simples é o `with_retry` de sempre.
    pub(crate) async fn with_fresh_topology<T, F, Fut>(
        &self,
        host: &Host,
        db: u8,
        password: Option<&str>,
        operation: F,
    ) -> Result<T>
    where
        F: Fn(Conn) -> Fut,
        Fut: std::future::Future<Output = std::result::Result<T, redis::RedisError>>,
    {
        self.refresh_before_scan(host, db, password).await?;
        self.with_retry(host, db, password, operation).await
    }

    /// Manda `CLUSTER SLOTS` pela conexão de cluster guardada e compara com a
    /// topologia dela. Mesmos primários e mesmas faixas: nada muda. Só as
    /// faixas mudaram: troca a topologia guardada. Primários diferentes (shard
    /// novo, failover com outro endereço) ou nenhum nó respondeu: descarta
    /// tudo do host e reconecta — o cliente de cluster precisa conhecer o nó
    /// novo, e a reconexão dá o erro certo se algum não responde.
    async fn refresh_before_scan(&self, host: &Host, db: u8, password: Option<&str>) -> Result<()> {
        let Conn::Cluster {
            mut conn,
            topology: cached,
        } = self.get(host, db, password).await?
        else {
            return Ok(());
        };

        let mut fresh = None;
        for primary in &cached.primaries {
            let routing = redis::cluster_routing::RoutingInfo::SingleNode(
                redis::cluster_routing::SingleNodeRoutingInfo::ByAddress {
                    host: primary.host.clone(),
                    port: primary.port,
                },
            );
            let mut slots_cmd = redis::cmd("CLUSTER");
            slots_cmd.arg("SLOTS");
            let reply = conn
                .route_command(slots_cmd, routing)
                .await
                .and_then(|value| value.extract_error());
            if let Ok(value) = reply
                && let Ok(topology) = parse_cluster_slots(&value, &primary.host)
            {
                fresh = Some(topology);
                break;
            }
        }

        match fresh {
            Some(fresh) if fresh.primaries == cached.primaries => {
                if fresh != *cached {
                    self.replace_topology(host, db, fresh);
                }
                Ok(())
            }
            _ => {
                self.drop_host(host);
                self.get(host, db, password).await.map(|_| ())
            }
        }
    }

    /// Troca a topologia da `Conn` de cluster guardada para `(host, db)`,
    /// junto com o número de shards que o pool lembra do host. O cliente de
    /// cluster em si continua o mesmo: ele mantém o próprio mapa.
    fn replace_topology(&self, host: &Host, db: u8, topology: Topology) {
        self.shards_seen
            .lock()
            .unwrap()
            .insert(host.id.clone(), topology.shards());
        let mut connections = self.connections.lock().unwrap();
        if let Some(Conn::Cluster {
            topology: cached, ..
        }) = connections.get_mut(&(host.id.clone(), db))
        {
            *cached = Arc::new(topology);
        }
    }

    /// Como `with_retry`, mas sem o retry: roda `operation` exatamente uma
    /// vez. Existe para operações NÃO idempotentes, onde reenviar o mesmo
    /// comando depois de um erro de classe conexão pode causar dano maior
    /// que relatar o erro — ex. `core::value::WriteOp::RemoveListItem`
    /// (um `LSET` por índice reenviado sobre uma lista que já mudou de
    /// tamanho marca e apaga o elemento errado) e `PushListItem` (reenviar
    /// um `LPUSH`/`RPUSH` que na verdade já tinha sido aplicado empurra o
    /// item duas vezes). Um erro de classe conexão (`Unreachable`) vira
    /// `ConnError::Ambiguous`: a conexão cacheada é descartada (para que a
    /// próxima chamada, de qualquer operação, não reuse um socket morto),
    /// mas esta chamada específica não tenta de novo — quem chamou só sabe
    /// que não há certeza se a operação foi aplicada, e isso é informação
    /// mais honesta que arriscar aplicar errado ou duas vezes. `pub(crate)`
    /// pela mesma razão de `with_retry`: `core::value` precisa chamá-la
    /// diretamente.
    ///
    /// No cluster, a operação não passa pelo cliente de cluster — ele
    /// reconecta e reenvia sozinho em erro de IO, justamente o que aqui não
    /// pode acontecer. Ver `run_once_on_cluster`. `operation` é `Fn` (e não
    /// `FnOnce`) só por causa do `MOVED`, o único caso em que ela roda duas
    /// vezes: o servidor recusou a primeira sem aplicá-la.
    pub(crate) async fn run_once<T, F, Fut>(
        &self,
        host: &Host,
        db: u8,
        password: Option<&str>,
        key: &str,
        operation: F,
    ) -> Result<T>
    where
        F: Fn(Conn) -> Fut,
        Fut: std::future::Future<Output = std::result::Result<T, redis::RedisError>>,
    {
        let conn = self.get(host, db, password).await?;

        if let Some(topology) = conn.topology() {
            let topology = topology.clone();
            return self
                .run_once_on_cluster(host, db, password, key, topology, &operation)
                .await;
        }

        match operation(conn).await {
            Ok(value) => Ok(value),
            Err(err) => {
                if is_stale_topology(&err) {
                    self.drop_host(host);
                    // Aqui a conexão é sempre simples (o cluster saiu acima).
                    return Err(stale_topology_error(host, false));
                }
                match classify(host, err) {
                    ConnError::Unreachable { detail, .. } => {
                        self.drop_host(host);
                        Err(ConnError::Ambiguous {
                            key: key.to_string(),
                            detail,
                        })
                    }
                    classified => Err(classified),
                }
            }
        }
    }

    /// `run_once` no cluster: roda a operação numa conexão simples direto ao
    /// primário dono do slot de `key`, embrulhada como `Conn::Single`.
    ///
    /// - Erro de conexão: descarta tudo do host (inclusive as conexões de
    ///   nó) e devolve `Ambiguous`, como no modo simples.
    /// - `MOVED`: o servidor recusou sem aplicar, então é seguro tentar de
    ///   novo — relê `CLUSTER SLOTS`, troca a topologia guardada e tenta
    ///   UMA vez no novo dono.
    /// - `ASK` (slot migrando) ou um segundo `MOVED`: `ClusterMoved`. Seguir
    ///   o `ASK` exigiria `ASKING` no nó de destino; não vale o risco numa
    ///   escrita que não pode ser repetida.
    async fn run_once_on_cluster<T, F, Fut>(
        &self,
        host: &Host,
        db: u8,
        password: Option<&str>,
        key: &str,
        topology: Topology,
        operation: &F,
    ) -> Result<T>
    where
        F: Fn(Conn) -> Fut,
        Fut: std::future::Future<Output = std::result::Result<T, redis::RedisError>>,
    {
        let owner = slot_owner(host, &topology, key)?;
        let node = self.node_connection(host, password, &owner).await?;
        let err = match operation(Conn::Single(node.clone())).await {
            Ok(value) => return Ok(value),
            Err(err) => err,
        };
        // Só `MOVED` (sozinho ou dentro de um EXECABORT) garante que nada
        // foi aplicado e que o dono é outro; com `ASK` junto, não reenvia.
        if !moved_in(&err) || ask_in(&err) {
            return Err(self.fail_once_on_cluster(host, key, err));
        }

        let topology = self.refresh_topology(host, db, &owner, node).await?;
        let owner = slot_owner(host, &topology, key)?;
        let node = self.node_connection(host, password, &owner).await?;
        operation(Conn::Single(node))
            .await
            .map_err(|err| self.fail_once_on_cluster(host, key, err))
    }

    /// Erro final de uma escrita sem reenvio no cluster. Topologia velha
    /// (`MOVED`/`ASK`) vira `ClusterMoved`; erro de conexão vira
    /// `Ambiguous`. Nos dois casos as conexões do host são descartadas.
    fn fail_once_on_cluster(&self, host: &Host, key: &str, err: redis::RedisError) -> ConnError {
        if is_stale_topology(&err) {
            self.drop_host(host);
            return ConnError::ClusterMoved {
                host: host.name.clone(),
            };
        }
        match classify(host, err) {
            ConnError::Unreachable { detail, .. } => {
                self.drop_host(host);
                ConnError::Ambiguous {
                    key: key.to_string(),
                    detail,
                }
            }
            classified => classified,
        }
    }

    /// Relê `CLUSTER SLOTS` pelo nó que respondeu `MOVED` (ele está vivo) e
    /// troca a topologia da `Conn` de cluster guardada para `(host, db)`, e o
    /// número de shards que o pool lembra (ver `replace_topology`).
    async fn refresh_topology(
        &self,
        host: &Host,
        db: u8,
        asked: &NodeAddr,
        mut node: MultiplexedConnection,
    ) -> Result<Topology> {
        let slots: redis::Value = redis::cmd("CLUSTER")
            .arg("SLOTS")
            .query_async(&mut node)
            .await
            .map_err(|err| {
                self.drop_host(host);
                classify(host, err)
            })?;
        let topology = parse_cluster_slots(&slots, &asked.host).map_err(|detail| {
            self.drop_host(host);
            ConnError::ClusterTopology {
                host: host.name.clone(),
                detail,
            }
        })?;

        self.replace_topology(host, db, topology.clone());
        Ok(topology)
    }

    /// Conexão simples ao nó `node` do cluster do host, aberta (e guardada)
    /// na primeira vez: mesmo usuário, senha, TLS e timeouts do host, banco
    /// 0. O nome do host segue o cadastrado, para as mensagens de erro.
    async fn node_connection(
        &self,
        host: &Host,
        password: Option<&str>,
        node: &NodeAddr,
    ) -> Result<MultiplexedConnection> {
        let key = (host.id.clone(), node.clone());
        if let Some(conn) = self.node_connections.lock().unwrap().get(&key) {
            return Ok(conn.clone());
        }

        let start = Instant::now();
        let conn = self
            .connect_single(&node_host(host, node), 0, password)
            .await
            .map_err(|err| match err {
                ConnError::Unreachable { .. } => ConnError::ClusterNodeUnreachable {
                    host: host.name.clone(),
                    node: node.to_string(),
                },
                other => other,
            })?;
        // A falha `connect_single` já registra; o sucesso fica aqui, com o
        // nó no detalhe — sem ele, a linha seria igual à do endpoint.
        let elapsed_ms = start.elapsed().as_millis() as u64;
        self.log_connect(host, 0, Some(elapsed_ms), Some(format!("nó {node}")));

        let mut nodes = self.node_connections.lock().unwrap();
        Ok(nodes.entry(key).or_insert(conn).clone())
    }

    /// Roda um único comando no (host, banco), reaproveitando a conexão
    /// cacheada; a lógica de resiliência (descartar e tentar de novo uma
    /// vez) fica em `with_retry`.
    async fn run<T: redis::FromRedisValue>(
        &self,
        host: &Host,
        db: u8,
        password: Option<&str>,
        cmd: &redis::Cmd,
    ) -> Result<T> {
        self.with_retry(host, db, password, move |mut conn| async move {
            cmd.query_async::<T>(&mut conn).await
        })
        .await
    }

    /// Mede o tempo de ida e volta de um `PING` no host, no banco padrão
    /// dele (`host.db`) — `PING` não depende de banco, mas toda operação
    /// passa por uma conexão de algum banco específico.
    pub async fn ping(&self, host: &Host, pw: Option<&str>) -> Result<Duration> {
        let start = Instant::now();
        self.run::<String>(host, host.db, pw, &redis::cmd("PING"))
            .await?;
        Ok(start.elapsed())
    }

    /// Lê `INFO keyspace` e devolve, por banco, o índice e o número de
    /// chaves. Bancos vazios não aparecem em `INFO keyspace` e por isso não
    /// aparecem no resultado.
    pub async fn db_sizes(&self, host: &Host, pw: Option<&str>) -> Result<Vec<(u8, u64)>> {
        // Cluster: um banco só (o 0) e `INFO keyspace` mostraria apenas o nó
        // que respondesse. `DBSIZE` o cliente de cluster manda a todos os
        // primários e soma.
        if self.get(host, host.db, pw).await?.is_cluster() {
            let total: u64 = self.run(host, host.db, pw, &redis::cmd("DBSIZE")).await?;
            return Ok(if total > 0 {
                vec![(0, total)]
            } else {
                Vec::new()
            });
        }

        let mut cmd = redis::cmd("INFO");
        cmd.arg("keyspace");

        let info: String = self.run(host, host.db, pw, &cmd).await?;
        let sizes = parse_keyspace(&info)?;
        if !sizes.is_empty() {
            return Ok(sizes);
        }

        // Alguns servidores gerenciados (o Valkey serverless da AWS, entre
        // eles) respondem `INFO keyspace` vazio. Sem este recuo, o seletor
        // de bancos da tela ficaria sem contagem nenhuma — e a contagem é
        // justamente o que diz à pessoa onde há dado.
        let dbsize = redis::cmd("DBSIZE");
        let total: u64 = self.run(host, host.db, pw, &dbsize).await?;
        Ok(if total > 0 {
            vec![(host.db, total)]
        } else {
            Vec::new()
        })
    }
}

/// Monta a URL de conexão a partir do host: `rediss://` quando `tls`,
/// senão `redis://`, com usuário/senha (se houver) e `db` como o banco
/// selecionado (não necessariamente `host.db` — quem chama escolhe, ver
/// `Pool::get`).
fn build_url(host: &Host, db: u8, password: Option<&str>) -> String {
    let scheme = if host.tls { "rediss" } else { "redis" };
    let mut url = format!("{scheme}://");

    if host.username.is_some() || password.is_some() {
        if let Some(username) = &host.username {
            url.push_str(&url_encode(username));
        }
        if let Some(password) = password {
            url.push(':');
            url.push_str(&url_encode(password));
        }
        url.push('@');
    }

    url.push_str(&host.addr);
    url.push(':');
    url.push_str(&host.port.to_string());
    url.push('/');
    url.push_str(&db.to_string());

    // Só em teste: o certificado do cluster TLS de teste é autoassinado e o
    // app confia apenas nas raízes webpki. Num build de release isto não
    // existe (nem a feature `tls-rustls-insecure` entra no binário).
    #[cfg(test)]
    if host.tls {
        url.push_str("#insecure");
    }

    url
}

/// Percent-encoding mínimo para usuário/senha dentro da URL de conexão, para
/// que caracteres como `@`, `:` ou `/` numa senha não quebrem o parsing dela.
fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `MOVED`/`ASK` recebido. Numa conexão de cluster, a topologia mudou. Numa
/// conexão simples, o host é um cluster que a detecção não enxergou (usuário
/// sem `INFO` nem `CLUSTER`): dizer "a topologia mudou" mandaria a pessoa
/// tentar de novo para sempre.
fn stale_topology_error(host: &Host, cluster: bool) -> ConnError {
    if cluster {
        ConnError::ClusterMoved {
            host: host.name.clone(),
        }
    } else {
        ConnError::ClusterUndetected {
            host: host.name.clone(),
        }
    }
}

/// O host cadastrado apontado para um nó do cluster: mesmo nome (para as
/// mensagens), usuário e TLS, no banco 0 (o único do cluster).
fn node_host(host: &Host, node: &NodeAddr) -> Host {
    Host {
        addr: node.host.clone(),
        port: node.port,
        db: 0,
        ..host.clone()
    }
}

/// Primário dono do slot de `key` na topologia; slot sem dono (cluster com
/// slots descobertos) é topologia que o app não sabe operar.
fn slot_owner(host: &Host, topology: &Topology, key: &str) -> Result<NodeAddr> {
    topology
        .owner_of(key.as_bytes())
        .cloned()
        .ok_or_else(|| ConnError::ClusterTopology {
            host: host.name.clone(),
            detail: format!("o slot da chave \"{key}\" não tem dono"),
        })
}

/// Classifica um erro do driver Redis num `ConnError`, sempre citando o nome
/// do host (`host.name`), nunca o endereço ou a senha.
///
/// `is_io_error()` cobre tanto recusa de conexão quanto timeout de conexão
/// ou de resposta: o redis-rs embrulha qualquer `std::io::Error` com
/// `ErrorKind::Io`, então checar `is_connection_refusal()`/`is_timeout()`
/// à parte seria redundante.
fn classify(host: &Host, err: redis::RedisError) -> ConnError {
    if err.is_io_error() {
        if let Some(node) = err.detail().and_then(|d| d.strip_prefix(NODE_TAG)) {
            let node = node.split_once(NODE_END).map_or(node, |(addr, _)| addr);
            return ConnError::ClusterNodeUnreachable {
                host: host.name.clone(),
                node: node.to_string(),
            };
        }
        return ConnError::Unreachable {
            host: host.name.clone(),
            detail: err.to_string(),
        };
    }

    if err.kind() == redis::ErrorKind::Server(redis::ServerErrorKind::CrossSlot) {
        return ConnError::CrossSlot;
    }

    if err.kind() == redis::ErrorKind::AuthenticationFailed {
        return ConnError::Auth {
            host: host.name.clone(),
        };
    }

    // Um servidor em modo cluster recusa o `SELECT` que o driver manda para
    // qualquer banco diferente de 0. O texto cru do protocolo não diz à
    // pessoa o que fazer; esta variante diz.
    if err
        .to_string()
        .contains("SELECT is not allowed in cluster mode")
    {
        return ConnError::ClusterSingleDb {
            host: host.name.clone(),
        };
    }

    ConnError::Protocol(err.to_string())
}

/// Marcas que levam o nó dentro de um `RedisError` de IO até `classify`
/// (o erro do driver não tem lugar para contexto próprio).
const NODE_TAG: &str = "\u{1}nó:";
const NODE_END: char = '\u{2}';

/// Anota num erro de IO o nó para onde a operação foi roteada; `classify`
/// o devolve como `ClusterNodeUnreachable`. Outros erros passam intactos.
pub(crate) fn node_io_error(node: &NodeAddr, err: redis::RedisError) -> redis::RedisError {
    // `ClusterConnectionNotFound`: o cliente de cluster não tem conexão com o
    // nó pedido (ele não conseguiu abri-la), o que para a pessoa é o mesmo.
    if !err.is_io_error() && err.kind() != redis::ErrorKind::ClusterConnectionNotFound {
        return err;
    }
    redis::RedisError::from((
        redis::ErrorKind::Io,
        "erro de IO no nó",
        format!("{NODE_TAG}{node}{NODE_END}{err}"),
    ))
}

/// Faz o parsing da resposta de `INFO keyspace`, linhas no formato
/// `db0:keys=3,expires=0,avg_ttl=0`.
fn parse_keyspace(info: &str) -> Result<Vec<(u8, u64)>> {
    let mut sizes = Vec::new();

    for line in info.lines() {
        let Some(rest) = line.strip_prefix("db") else {
            continue;
        };
        let Some((index, fields)) = rest.split_once(':') else {
            continue;
        };

        let index: u8 = index.parse().map_err(|_| {
            ConnError::Protocol(format!("índice de banco inválido em INFO keyspace: {line}"))
        })?;

        let keys = fields
            .split(',')
            .find_map(|field| field.strip_prefix("keys="))
            .ok_or_else(|| {
                ConnError::Protocol(format!("campo \"keys\" ausente em INFO keyspace: {line}"))
            })?;

        let keys: u64 = keys.parse().map_err(|_| {
            ConnError::Protocol(format!(
                "contagem de chaves inválida em INFO keyspace: {line}"
            ))
        })?;

        sizes.push((index, keys));
    }

    Ok(sizes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_PORT: u16 = 6399;
    const CLOSED_PORT: u16 = 6555;

    fn test_host(name: &str, port: u16) -> Host {
        Host {
            id: format!("conn-test-{name}"),
            name: name.to_string(),
            addr: "127.0.0.1".to_string(),
            port,
            db: 0,
            username: None,
            tls: false,
            env: super::super::config::Env::Dev,
        }
    }

    #[tokio::test]
    async fn reusing_a_cached_socket_logs_nothing() {
        let logs = Arc::new(LogRing::new());
        let pool = Pool::new().with_log(logs.clone());
        let host = test_host("Redis reaproveitado", TEST_PORT);

        pool.get(&host, host.db, None).await.unwrap();
        pool.get(&host, host.db, None).await.unwrap();

        let conexoes = logs
            .snapshot()
            .into_iter()
            .filter(|entry| entry.operation == "connect")
            .count();
        // É por isto que a fachada (`commands::connect`) não pode delegar a
        // linha de falha ao pool: na segunda chamada em diante o pool está
        // mudo, e nem toda falha o faz reconectar — só `Unreachable`. Se a
        // fachada também se calasse, um `Auth` ou um `ClusterSingleDb`
        // sobre este socket não apareceria em lugar nenhum.
        assert_eq!(
            conexoes, 1,
            "o socket em cache não abre conexão nova, logo não registra outra linha"
        );
    }

    #[tokio::test]
    async fn ping_returns_a_duration() {
        let pool = Pool::new();
        let host = test_host("Redis de teste", TEST_PORT);

        let elapsed = pool.ping(&host, None).await.unwrap();

        // Só nos importa que o PING completou e mediu algo plausível; não
        // travou nem estourou o timeout de 5s.
        assert!(elapsed < Duration::from_secs(5));
    }

    /// Lê quantas chaves `db_sizes` reporta para o db0 agora mesmo (`0` se
    /// o banco nem aparecer em `INFO keyspace`).
    fn db0_count(sizes: &[(u8, u64)]) -> u64 {
        sizes
            .iter()
            .find(|(index, _)| *index == 0)
            .map(|(_, count)| *count)
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn db_sizes_sums_every_node_on_cluster() {
        use super::super::test_cluster::{CLUSTER_PORTS, cluster_host, key_on_port, wipe_prefix};

        let prefix = "t4dbsize:";
        wipe_prefix(prefix).await;
        let pool = Pool::new();
        let host = cluster_host();
        let mut conn = pool.get(&host, 0, None).await.unwrap();
        for port in CLUSTER_PORTS {
            let _: () = redis::cmd("SET")
                .arg(format!("{prefix}{}", key_on_port(port, "dbsize")))
                .arg("1")
                .query_async(&mut conn)
                .await
                .unwrap();
        }

        let sizes = pool.db_sizes(&host, None).await.unwrap();
        wipe_prefix(prefix).await;

        assert_eq!(sizes.len(), 1, "cluster tem um banco só: {sizes:?}");
        assert_eq!(sizes[0].0, 0);
        assert!(sizes[0].1 >= 3, "soma dos nós, veio {}", sizes[0].1);
    }

    #[tokio::test]
    async fn moved_error_drops_the_hosts_connections() {
        let pool = Pool::new();
        let host = test_host("Redis moved", TEST_PORT);
        pool.get(&host, host.db, None).await.unwrap();
        assert_eq!(pool.connections.lock().unwrap().len(), 1);

        let result: Result<()> = pool
            .with_retry(&host, host.db, None, |_conn| async {
                Err(redis::RedisError::from((
                    redis::ErrorKind::Server(redis::ServerErrorKind::Moved),
                    "MOVED",
                    "3999 127.0.0.1:7301".to_string(),
                )))
            })
            .await;

        // Conexão simples recebendo `MOVED`: é um cluster que a detecção não
        // viu (M2 da revisão final) — erro com nome próprio, sem reenvio.
        assert!(
            matches!(result, Err(ConnError::ClusterUndetected { .. })),
            "{result:?}"
        );
        assert!(
            pool.connections.lock().unwrap().is_empty(),
            "a topologia velha tem que ser descartada junto com a conexão"
        );

        // Na conexão de cluster, o mesmo `MOVED` é topologia que mudou.
        let host = super::super::test_cluster::cluster_host();
        let result: Result<()> = pool
            .with_retry(&host, 0, None, |_conn| async {
                Err(redis::RedisError::from((
                    redis::ErrorKind::Server(redis::ServerErrorKind::Moved),
                    "MOVED",
                    "3999 127.0.0.1:7301".to_string(),
                )))
            })
            .await;
        assert!(
            matches!(result, Err(ConnError::ClusterMoved { .. })),
            "{result:?}"
        );
        assert!(pool.connections.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn db_sizes_counts_keys_in_db0() {
        let pool = Pool::new();
        let host = test_host("Redis de teste", TEST_PORT);
        let keys = [
            "conn_rs_test:db_sizes:a",
            "conn_rs_test:db_sizes:b",
            "conn_rs_test:db_sizes:c",
        ];

        // Conta antes de escrever, em vez de assumir que db0 está vazio: o
        // container de teste é compartilhado por toda a suíte, que roda em
        // paralelo por padrão — outro teste pode ter alguma chave própria
        // ali no mesmo instante. O que este teste garante é que db_sizes
        // enxerga exatamente as 3 chaves que ele mesmo criou, não o total
        // absoluto do banco.
        let before = pool.db_sizes(&host, None).await.unwrap();
        let before_count = db0_count(&before);

        let mut conn = pool.get(&host, host.db, None).await.unwrap();
        for key in keys {
            let _: () = redis::cmd("SET")
                .arg(key)
                .arg("1")
                .query_async(&mut conn)
                .await
                .unwrap();
        }

        let after = pool.db_sizes(&host, None).await;

        // Limpa as chaves que criamos antes de verificar o resultado, para
        // que uma falha na asserção não deixe `db0` sujo para a próxima vez
        // que este teste rodar.
        for key in keys {
            let _: () = redis::cmd("DEL")
                .arg(key)
                .query_async(&mut conn)
                .await
                .unwrap();
        }

        let after_count = db0_count(&after.unwrap());
        assert_eq!(
            after_count - before_count,
            3,
            "esperava +3 chaves em db0 depois do SET, veio before={before_count} after={after_count}"
        );
    }

    #[tokio::test]
    async fn connections_are_isolated_per_db() {
        let pool = Pool::new();
        let host = test_host("Redis de teste", TEST_PORT);

        let mut conn_db0 = pool.get(&host, 0, None).await.unwrap();
        let id0: i64 = redis::cmd("CLIENT")
            .arg("ID")
            .query_async(&mut conn_db0)
            .await
            .unwrap();

        let mut conn_db1 = pool.get(&host, 1, None).await.unwrap();
        let id1: i64 = redis::cmd("CLIENT")
            .arg("ID")
            .query_async(&mut conn_db1)
            .await
            .unwrap();

        // Dois `get()` para o mesmo host, mas bancos diferentes, não podem
        // cair na mesma conexão cacheada — senão um `SELECT` de um dos
        // lados vazaria para o outro.
        assert_ne!(
            id0, id1,
            "conexões de bancos diferentes do mesmo host devem ser sockets diferentes"
        );

        let key = "conn_rs_test:db_isolation:key";
        let _: () = redis::cmd("SET")
            .arg(key)
            .arg("valor-db1")
            .query_async(&mut conn_db1)
            .await
            .unwrap();

        let exists_in_db0: bool = redis::cmd("EXISTS")
            .arg(key)
            .query_async(&mut conn_db0)
            .await
            .unwrap();

        let _: () = redis::cmd("DEL")
            .arg(key)
            .query_async(&mut conn_db1)
            .await
            .unwrap();

        assert!(
            !exists_in_db0,
            "uma chave escrita via a conexão do db1 não pode aparecer na conexão do db0"
        );
    }

    #[tokio::test]
    async fn unreachable_host_names_itself_in_the_error() {
        let pool = Pool::new();
        let host = test_host("Servidor Inacessível", CLOSED_PORT);

        let err = pool.ping(&host, None).await.unwrap_err();

        match &err {
            ConnError::Unreachable { host: name, .. } => {
                assert_eq!(name, "Servidor Inacessível");
            }
            other => panic!("esperava ConnError::Unreachable, veio {other:?}"),
        }
        assert!(err.to_string().contains("Servidor Inacessível"));
    }

    #[tokio::test]
    async fn pool_reuses_the_same_connection() {
        let pool = Pool::new();
        let host = test_host("Redis de teste", TEST_PORT);

        let mut conn1 = pool.get(&host, host.db, None).await.unwrap();
        let id1: i64 = redis::cmd("CLIENT")
            .arg("ID")
            .query_async(&mut conn1)
            .await
            .unwrap();

        let mut conn2 = pool.get(&host, host.db, None).await.unwrap();
        let id2: i64 = redis::cmd("CLIENT")
            .arg("ID")
            .query_async(&mut conn2)
            .await
            .unwrap();

        // Dois `get()` seguidos devolvem a mesma conexão multiplexada: o
        // Redis enxerga as duas chamadas vindo do mesmo client id, ou seja,
        // nenhuma conexão nova foi aberta (o que `CLIENT LIST` também
        // mostraria, com uma linha a mais por conexão nova).
        assert_eq!(id1, id2);
    }

    #[tokio::test]
    async fn opening_a_connection_is_logged() {
        let ring = Arc::new(LogRing::new());
        let pool = Pool::new().with_log(ring.clone());
        let mut host = test_host("Redis de teste", TEST_PORT);
        host.db = 13;

        pool.get(&host, host.db, None).await.unwrap();

        let snapshot = ring.snapshot();
        let entry = snapshot
            .iter()
            .find(|e| e.operation == "connect")
            .expect("esperava uma entrada de conexão no anel");

        assert_eq!(entry.kind, LogKind::Connection);
        assert_eq!(entry.host, "Redis de teste");
        assert_eq!(entry.db, Some(13));
        assert!(
            entry.duration_ms.is_some(),
            "duration_ms devia estar preenchido para uma conexão aberta com sucesso"
        );
        assert!(entry.detail.is_none());
    }

    #[tokio::test]
    async fn a_refused_connection_is_logged_with_the_reason() {
        let ring = Arc::new(LogRing::new());
        let pool = Pool::new().with_log(ring.clone());
        // Porta 1 em loopback: ninguém escuta ali, então a recusa é
        // imediata, sem precisar do padrão de "porta fechada" usado em
        // `unreachable_host_names_itself_in_the_error`.
        let host = test_host("Servidor Inacessível", 1);
        let password = "senha-super-secreta";

        let err = pool.get(&host, host.db, Some(password)).await.unwrap_err();

        assert!(
            matches!(err, ConnError::Unreachable { .. }),
            "esperava ConnError::Unreachable, veio {err:?}"
        );

        let snapshot = ring.snapshot();
        let entry = snapshot
            .iter()
            .find(|e| e.operation == "connect")
            .expect("esperava uma entrada de conexão no anel");

        assert_eq!(entry.kind, LogKind::Connection);
        let detail = entry.detail.as_deref().unwrap_or("");
        assert_eq!(
            detail,
            err.to_string(),
            "detail precisa ser o texto já classificado de ConnError, não a URL crua"
        );
        assert!(
            !detail.contains(password),
            "a senha não pode aparecer no detail: {detail}"
        );
    }

    #[tokio::test]
    async fn dropping_a_host_is_logged() {
        let ring = Arc::new(LogRing::new());
        let pool = Pool::new().with_log(ring.clone());
        let mut host = test_host("Redis de teste", TEST_PORT);
        host.db = 13;

        pool.get(&host, host.db, None).await.unwrap();
        pool.drop_host(&host);

        let snapshot = ring.snapshot();
        let entry = snapshot
            .iter()
            .find(|e| e.operation == "disconnect")
            .expect("esperava uma entrada de desconexão no anel");

        assert_eq!(entry.kind, LogKind::Connection);
        assert_eq!(
            entry.host, "Redis de teste",
            "o campo host precisa ser o nome de exibição, não o id interno do host"
        );
    }

    #[tokio::test]
    async fn dropping_a_host_with_nothing_cached_logs_nothing() {
        let ring = Arc::new(LogRing::new());
        let pool = Pool::new().with_log(ring.clone());
        let host = test_host("Host Nunca Conectado", 1);

        pool.drop_host(&host);

        assert!(
            ring.snapshot().is_empty(),
            "não havia nada para descartar, então o anel deveria continuar vazio"
        );
    }

    #[tokio::test]
    async fn a_tls_host_fails_with_an_error_not_a_panic() {
        // O `rustls` exige um provedor de criptografia instalado no
        // processo; sem ele, ele entra em PÂNICO ao montar a conexão, antes
        // de qualquer byte na rede. O `redis` só habilita um provedor nas
        // dependências de teste dele, então quem usa a biblioteca precisa
        // trazer o seu — e durante um bom tempo este app não trouxe, o que
        // deixou TODO host com TLS impossível de conectar.
        //
        // Aqui o alvo é o Redis de teste, que NÃO fala TLS: o handshake tem
        // que falhar com um erro tratado. Se o provedor sumir de novo, este
        // teste volta a quebrar com um pânico em vez de um `Err`.
        let pool = Pool::new();
        let mut host = test_host("Redis de teste", 6399);
        host.tls = true;

        let resultado = pool.ping(&host, None).await;

        assert!(
            resultado.is_err(),
            "um servidor sem TLS não pode aceitar uma conexão TLS"
        );
    }

    #[tokio::test]
    async fn connecting_times_out_when_the_host_never_responds() {
        // Liga numa porta efêmera e aceita a conexão, mas nunca escreve nada
        // nela: simula uma VPN caindo no meio do caminho, onde os pacotes
        // somem sem RST nem FIN. Sem o timeout de conexão, isso travaria
        // `ping` (e a UI) para sempre.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.unwrap();
            // Mantém a conexão aceita (e o socket) vivos, sem responder
            // nada, até a task morrer com o fim do runtime do teste.
            std::future::pending::<()>().await
        });

        let pool = Pool::with_timeouts(Duration::from_millis(200), Duration::from_millis(200));
        let host = test_host("Host Mudo", port);

        let started = Instant::now();
        let err = pool.ping(&host, None).await.unwrap_err();
        let elapsed = started.elapsed();

        match &err {
            ConnError::Unreachable { host: name, .. } => assert_eq!(name, "Host Mudo"),
            other => panic!("esperava ConnError::Unreachable, veio {other:?}"),
        }
        assert!(
            elapsed < Duration::from_secs(1),
            "levou {elapsed:?} — o timeout de 200ms injetado não foi respeitado"
        );
    }

    #[tokio::test]
    async fn ping_evicts_a_dead_cached_connection_and_retries() {
        let pool = Pool::new();
        let host = test_host("Redis de teste", TEST_PORT);

        let mut conn = pool.get(&host, host.db, None).await.unwrap();
        let id1: i64 = redis::cmd("CLIENT")
            .arg("ID")
            .query_async(&mut conn)
            .await
            .unwrap();

        // Mata a conexão cacheada a partir de uma segunda conexão (aberta
        // diretamente, fora do pool), simulando uma queda de rede: a
        // conexão em `pool` fica morta, mas ninguém chamou `drop_host`.
        let killer_client =
            redis::Client::open(format!("redis://127.0.0.1:{TEST_PORT}/0")).unwrap();
        let mut killer = killer_client
            .get_multiplexed_async_connection()
            .await
            .unwrap();
        let _: () = redis::cmd("CLIENT")
            .arg("KILL")
            .arg("ID")
            .arg(id1)
            .query_async(&mut killer)
            .await
            .unwrap();

        // `ping` precisa perceber sozinho que a conexão cacheada morreu,
        // descartá-la e abrir uma nova — não basta devolver o erro.
        pool.ping(&host, None).await.unwrap();

        let mut conn2 = pool.get(&host, host.db, None).await.unwrap();
        let id2: i64 = redis::cmd("CLIENT")
            .arg("ID")
            .query_async(&mut conn2)
            .await
            .unwrap();

        assert_ne!(id1, id2, "o pool deveria ter aberto uma conexão nova");
    }

    #[tokio::test]
    async fn run_once_reports_ambiguous_without_retrying_a_dead_connection() {
        // Mesma simulação de queda de rede de `ping_evicts_a_dead_cached_connection_and_retries`
        // logo acima, mas contra `run_once`: ao contrário de `with_retry`,
        // que se cura sozinho e tenta de novo, `run_once` existe para
        // operações não idempotentes (ver `core::value::WriteOp::
        // RemoveListItem`/`PushListItem`) onde reenviar o mesmo comando
        // depois de um erro de classe conexão pode aplicar a operação
        // errada ou duas vezes — então aqui o certo é devolver
        // `ConnError::Ambiguous` e deixar para quem chamou decidir,
        // nunca tentar de novo sozinho.
        let pool = Pool::new();
        let host = test_host("Redis de teste", TEST_PORT);

        let mut conn = pool.get(&host, host.db, None).await.unwrap();
        let id1: i64 = redis::cmd("CLIENT")
            .arg("ID")
            .query_async(&mut conn)
            .await
            .unwrap();

        let killer_client =
            redis::Client::open(format!("redis://127.0.0.1:{TEST_PORT}/0")).unwrap();
        let mut killer = killer_client
            .get_multiplexed_async_connection()
            .await
            .unwrap();
        let _: () = redis::cmd("CLIENT")
            .arg("KILL")
            .arg("ID")
            .arg(id1)
            .query_async(&mut killer)
            .await
            .unwrap();

        let result = pool
            .run_once(
                &host,
                host.db,
                None,
                "run-once-probe",
                |mut conn| async move { redis::cmd("PING").query_async::<String>(&mut conn).await },
            )
            .await;

        match result {
            Err(ConnError::Ambiguous { key, .. }) => assert_eq!(key, "run-once-probe"),
            other => panic!("esperava ConnError::Ambiguous, veio {other:?}"),
        }

        // Mesmo sem tentar de novo, `run_once` ainda descarta a conexão
        // morta — a próxima chamada (de qualquer operação) não pode herdar
        // esse socket morto.
        let mut conn2 = pool.get(&host, host.db, None).await.unwrap();
        let id2: i64 = redis::cmd("CLIENT")
            .arg("ID")
            .query_async(&mut conn2)
            .await
            .unwrap();
        assert_ne!(
            id1, id2,
            "run_once deveria ter descartado a conexão morta mesmo sem tentar de novo"
        );
    }

    // ---- Erros do cluster ----

    #[test]
    fn classify_maps_crossslot_to_cross_slot() {
        let host = test_host("Cluster forjado", TEST_PORT);
        let err = redis::RedisError::from((
            redis::ErrorKind::Server(redis::ServerErrorKind::CrossSlot),
            "CROSSSLOT",
        ));
        assert!(matches!(classify(&host, err), ConnError::CrossSlot));
    }

    #[test]
    fn classify_names_the_node_of_a_routed_io_error() {
        let host = test_host("Cluster forjado", TEST_PORT);
        let io = redis::RedisError::from(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "recusou",
        ));
        let err = classify(&host, node_io_error(&node(7999), io));
        match err {
            ConnError::ClusterNodeUnreachable { host, node } => {
                assert_eq!(host, "Cluster forjado");
                assert_eq!(node, "127.0.0.1:7999");
            }
            other => panic!("esperava ClusterNodeUnreachable, veio {other:?}"),
        }
    }

    /// As marcas `\u{1}`/`\u{2}` que levam o nó até `classify` nunca chegam
    /// à tela: nem pelo `classify` de um erro marcado (qualquer tipo), nem
    /// pelo texto fixo de alguma variante. O `match` exaustivo obriga quem
    /// criar variante nova a passar por aqui.
    #[test]
    fn no_conn_error_display_carries_the_node_markers() {
        let host = test_host("Cluster forjado", TEST_PORT);
        let marked = |err: redis::RedisError| node_io_error(&node(7999), err);
        let io = || {
            redis::RedisError::from(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "recusou",
            ))
        };
        let mut errors = vec![
            classify(&host, marked(io())),
            classify(
                &host,
                marked(redis::RedisError::from((
                    redis::ErrorKind::ClusterConnectionNotFound,
                    "sem conexão",
                ))),
            ),
            classify(
                &host,
                marked(redis::RedisError::from((
                    redis::ErrorKind::Server(redis::ServerErrorKind::ResponseError),
                    "ERR",
                ))),
            ),
            classify(&host, io()),
        ];
        let text = |s: &str| s.to_string();
        for err in [
            ConnError::Unreachable {
                host: text("h"),
                detail: text("d"),
            },
            ConnError::Auth { host: text("h") },
            ConnError::ClusterSingleDb { host: text("h") },
            ConnError::ClusterTopology {
                host: text("h"),
                detail: classify(&host, marked(io())).to_string(),
            },
            ConnError::Protocol(text("p")),
            ConnError::KeyGone(text("k")),
            ConnError::NotEditable {
                key: text("k"),
                kind: text("t"),
            },
            ConnError::Ambiguous {
                key: text("k"),
                detail: text("d"),
            },
            ConnError::ClusterMoved { host: text("h") },
            ConnError::ClusterNodeUnreachable {
                host: text("h"),
                node: text("n"),
            },
            ConnError::ClusterUndetected { host: text("h") },
            ConnError::CrossSlot,
        ] {
            match &err {
                ConnError::Unreachable { .. }
                | ConnError::Auth { .. }
                | ConnError::ClusterSingleDb { .. }
                | ConnError::ClusterTopology { .. }
                | ConnError::Protocol(_)
                | ConnError::KeyGone(_)
                | ConnError::NotEditable { .. }
                | ConnError::Ambiguous { .. }
                | ConnError::ClusterMoved { .. }
                | ConnError::ClusterNodeUnreachable { .. }
                | ConnError::ClusterUndetected { .. }
                | ConnError::CrossSlot => {}
            }
            errors.push(err);
        }
        for err in errors {
            let shown = err.to_string();
            assert!(
                !shown.contains(['\u{1}', '\u{2}']),
                "marca de nó vazou para a tela: {shown:?}"
            );
        }
    }

    /// Um servidor falso que se diz cluster (`INFO cluster`) e anuncia um
    /// único primário em `announced_port`. Devolve a porta onde escuta.
    async fn fake_cluster_announcing(announced_port: u16) -> u16 {
        let slots = format!(
            "*1\r\n*3\r\n:0\r\n:16383\r\n*3\r\n$9\r\n127.0.0.1\r\n:{announced_port}\r\n$2\r\nid\r\n"
        );
        fake_cluster(move |_| slots.clone(), false).await
    }

    /// Servidor RESP falso que se diz cluster: responde `INFO` com
    /// `cluster_enabled:1`, `CLUSTER SLOTS` com `slots(porta própria)` e `+OK`
    /// ao resto. Com `only_once`, atende só a primeira conexão e fecha o
    /// socket de escuta: as seguintes são recusadas. Devolve a porta.
    async fn fake_cluster(slots: impl Fn(u16) -> String + Send + 'static, only_once: bool) -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let slots_reply = slots(port);
        tokio::spawn(async move {
            let mut listener = Some(listener);
            loop {
                let Some(open) = &listener else {
                    std::future::pending::<()>().await;
                    return;
                };
                let Ok((mut socket, _)) = open.accept().await else {
                    return;
                };
                if only_once {
                    listener = None;
                }
                let slots_reply = slots_reply.clone();
                tokio::spawn(async move {
                    let mut pending: Vec<u8> = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        let Ok(n) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        pending.extend_from_slice(&chunk[..n]);
                        // Cada comando é um array de bulk strings ("*N\r\n..."); o
                        // cliente pode mandar vários de uma vez, e cada um
                        // pede uma resposta.
                        let text = String::from_utf8_lossy(&pending).to_string();
                        pending.clear();
                        let mut body = String::new();
                        for command in text.split('*').filter(|c| !c.is_empty()) {
                            let command = command.to_uppercase();
                            if command.contains("SLOTS") {
                                body.push_str(&slots_reply);
                            } else if command.contains("INFO") {
                                let info = "# Cluster\r\ncluster_enabled:1\r\n";
                                body.push_str(&format!("${}\r\n{info}\r\n", info.len()));
                            } else {
                                body.push_str("+OK\r\n");
                            }
                        }
                        if socket.write_all(body.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn unreachable_announced_node_names_the_node() {
        let fake = fake_cluster_announcing(7999).await;
        let pool = Pool::new();
        let host = test_host("Cluster com nó fora", fake);

        let started = Instant::now();
        let result = pool.get(&host, 0, None).await;
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "o nó anunciado e inalcançável não pode travar a conexão ({:?})",
            started.elapsed()
        );
        match result {
            Err(ConnError::ClusterNodeUnreachable { host: name, node }) => {
                assert_eq!(name, "Cluster com nó fora");
                assert_eq!(node, "127.0.0.1:7999");
            }
            Err(other) => panic!("esperava ClusterNodeUnreachable, veio {other:?}"),
            Ok(_) => panic!("não devia conectar com um nó anunciado fora do ar"),
        }
    }

    /// Nó anunciado que não responde nada (black hole: 192.0.2.1, TEST-NET-1
    /// da RFC 5737, nunca roteado). Diferente da porta fechada, aqui ninguém
    /// recusa: só o timeout de conexão encerra a espera. O erro tem de vir
    /// nomeando o nó, e dentro de um teto que a pessoa aguenta.
    #[tokio::test]
    async fn black_hole_node_fails_within_the_ceiling() {
        let fake = fake_cluster(
            |_| {
                "*1\r\n*3\r\n:0\r\n:16383\r\n*3\r\n$9\r\n192.0.2.1\r\n:7999\r\n$2\r\nid\r\n"
                    .to_string()
            },
            false,
        )
        .await;
        let pool = Pool::new();
        let host = test_host("Cluster com buraco negro", fake);

        let started = Instant::now();
        let result = pool.get(&host, 0, None).await;
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(15),
            "nó sem resposta levou {elapsed:?} para virar erro"
        );
        match result {
            Err(ConnError::ClusterNodeUnreachable { node, .. }) => {
                assert_eq!(node, "192.0.2.1:7999")
            }
            Err(other) => panic!("esperava ClusterNodeUnreachable, veio {other:?}"),
            Ok(_) => panic!("não devia conectar"),
        }
    }

    /// O cliente de cluster não abre (o endpoint recusa a segunda conexão):
    /// `unreachable_primary` nomeia o primário que não responde — e não deixa
    /// guardada a conexão que abriu com o primário que respondeu.
    #[tokio::test]
    async fn unreachable_primary_names_the_node_and_keeps_no_node_connection() {
        let fake = fake_cluster(
            |own| {
                format!(
                    "*2\r\n\
                     *3\r\n:0\r\n:5460\r\n*3\r\n$9\r\n127.0.0.1\r\n:7300\r\n$2\r\nid\r\n\
                     *3\r\n:5461\r\n:16383\r\n*3\r\n$9\r\n127.0.0.1\r\n:{own}\r\n$2\r\nid\r\n"
                )
            },
            true,
        )
        .await;
        let pool = Pool::new();
        let host = test_host("Cluster de uma conexão só", fake);

        match pool.get(&host, 0, None).await {
            Err(ConnError::ClusterNodeUnreachable { host: name, node }) => {
                assert_eq!(name, "Cluster de uma conexão só");
                assert_eq!(node, format!("127.0.0.1:{fake}"));
            }
            Err(other) => panic!("esperava ClusterNodeUnreachable, veio {other:?}"),
            Ok(_) => panic!("não devia conectar"),
        }
        assert!(
            pool.node_connections.lock().unwrap().is_empty(),
            "a sondagem não pode deixar conexões de nó guardadas"
        );
    }

    // ---- Escrita sem reenvio no cluster (run_once) ----

    /// Uma faixa de `CLUSTER SLOTS` forjada: `start..=end` no nó `port`.
    fn forged_slots(entries: &[(i64, i64, i64)]) -> redis::Value {
        redis::Value::Array(
            entries
                .iter()
                .map(|&(start, end, port)| {
                    redis::Value::Array(vec![
                        redis::Value::Int(start),
                        redis::Value::Int(end),
                        redis::Value::Array(vec![
                            redis::Value::BulkString(b"127.0.0.1".to_vec()),
                            redis::Value::Int(port),
                            redis::Value::BulkString(b"id".to_vec()),
                        ]),
                    ])
                })
                .collect(),
        )
    }

    fn node(port: u16) -> NodeAddr {
        NodeAddr {
            host: "127.0.0.1".to_string(),
            port,
        }
    }

    fn has_node_connection(pool: &Pool, host: &Host, port: u16) -> bool {
        pool.node_connections
            .lock()
            .unwrap()
            .contains_key(&(host.id.clone(), node(port)))
    }

    async fn llen_on(port: u16, key: &str) -> i64 {
        let mut conn = super::super::test_cluster::raw_node(port).await;
        redis::cmd("LLEN")
            .arg(key)
            .query_async(&mut conn)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn run_once_on_cluster_goes_to_the_slot_owner() {
        use super::super::test_cluster::{cluster_host, key_on_port, wipe_prefix};

        let prefix = "t5dono:";
        wipe_prefix(prefix).await;
        let pool = Pool::new();
        let host = cluster_host();
        let key = format!("{prefix}{}", key_on_port(7302, "dono"));
        let key_ref = &key;

        let pushed: i64 = pool
            .run_once(&host, 0, None, &key, |mut conn| async move {
                redis::cmd("RPUSH")
                    .arg(key_ref)
                    .arg("x")
                    .query_async(&mut conn)
                    .await
            })
            .await
            .unwrap();

        let len = llen_on(7302, &key).await;
        wipe_prefix(prefix).await;
        assert_eq!(pushed, 1);
        assert_eq!(len, 1, "a escrita tem de estar no nó dono");
        assert!(
            has_node_connection(&pool, &host, 7302),
            "a escrita tem de ir por uma conexão simples direto ao dono do slot"
        );
    }

    #[tokio::test]
    async fn opening_a_node_connection_is_logged_with_the_node() {
        use super::super::test_cluster::{cluster_host, key_on_port};

        let logs = Arc::new(LogRing::new());
        let pool = Pool::new().with_log(logs.clone());
        let mut host = cluster_host();
        host.id = "cluster-conn-log-no".to_string();
        let key = key_on_port(7302, "lognode");

        let _: String = pool
            .run_once(&host, 0, None, &key, |mut conn| async move {
                redis::cmd("PING").query_async(&mut conn).await
            })
            .await
            .unwrap();

        let linha = logs
            .snapshot()
            .into_iter()
            .find(|e| {
                e.operation == "connect"
                    && e.detail
                        .as_deref()
                        .is_some_and(|d| d.contains("127.0.0.1:7302"))
            })
            .unwrap_or_else(|| panic!("sem linha da conexão ao nó: {:?}", logs.snapshot()));
        assert_eq!(linha.host, "Cluster de teste");
        assert!(linha.duration_ms.is_some());
    }

    #[tokio::test]
    async fn run_once_on_cluster_is_ambiguous_after_socket_death() {
        use super::super::test_cluster::{cluster_host, key_on_port, raw_node, wipe_prefix};

        // A mesma queda de rede de `run_once_reports_ambiguous_without_
        // retrying_a_dead_connection`, no cluster: o cliente de cluster
        // reconectaria e reenviaria sozinho; a conexão de nó não.
        let prefix = "t5morte:";
        wipe_prefix(prefix).await;
        let pool = Pool::new();
        let host = cluster_host();
        let key = format!("{prefix}{}", key_on_port(7302, "morte"));
        let key_ref = &key;

        let id: i64 = pool
            .run_once(&host, 0, None, &key, |mut conn| async move {
                redis::cmd("CLIENT").arg("ID").query_async(&mut conn).await
            })
            .await
            .unwrap();
        let mut killer = raw_node(7302).await;
        let killed: i64 = redis::cmd("CLIENT")
            .arg("KILL")
            .arg("ID")
            .arg(id)
            .query_async(&mut killer)
            .await
            .unwrap();
        assert_eq!(
            killed, 1,
            "a conexão usada por run_once tem de ser a do nó 7302"
        );

        let result = pool
            .run_once(&host, 0, None, &key, |mut conn| async move {
                redis::cmd("RPUSH")
                    .arg(key_ref)
                    .arg("x")
                    .query_async::<i64>(&mut conn)
                    .await
            })
            .await;

        let len = llen_on(7302, &key).await;
        wipe_prefix(prefix).await;
        match result {
            Err(ConnError::Ambiguous { key: k, .. }) => assert_eq!(k, key),
            other => panic!("esperava ConnError::Ambiguous, veio {other:?}"),
        }
        assert!(len <= 1, "nunca aplicar duas vezes, veio LLEN {len}");
        assert!(
            !has_node_connection(&pool, &host, 7302),
            "drop_host tem de esquecer também as conexões de nó"
        );
        assert!(pool.connections.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn run_once_retries_once_after_moved() {
        use super::super::test_cluster::{cluster_host, key_on_port, wipe_prefix};

        let prefix = "t5moved:";
        wipe_prefix(prefix).await;
        let pool = Pool::new();
        let host = cluster_host();
        let key = format!("{prefix}{}", key_on_port(7302, "moved"));
        let key_ref = &key;

        // Cliente de cluster de verdade, mas a topologia guardada diz que
        // todo slot é do 7300: a escrita vai ao nó errado e volta MOVED.
        let Conn::Cluster { conn, .. } = pool.get(&host, 0, None).await.unwrap() else {
            panic!("o cluster de teste tem de ser detectado como cluster");
        };
        let forged = parse_cluster_slots(&forged_slots(&[(0, 16383, 7300)]), "127.0.0.1").unwrap();
        pool.inject_for_test(
            &host,
            0,
            Conn::Cluster {
                conn,
                topology: Arc::new(forged),
            },
        );

        let pushed: i64 = pool
            .run_once(&host, 0, None, &key, |mut conn| async move {
                redis::cmd("RPUSH")
                    .arg(key_ref)
                    .arg("x")
                    .query_async(&mut conn)
                    .await
            })
            .await
            .unwrap();

        let len = llen_on(7302, &key).await;
        wipe_prefix(prefix).await;
        assert_eq!(pushed, 1);
        assert_eq!(len, 1, "aplicada uma vez, no dono certo");
        let cached = pool.get(&host, 0, None).await.unwrap();
        let owner = cached.topology().unwrap().owner_of(key.as_bytes()).cloned();
        assert_eq!(
            owner,
            Some(node(7302)),
            "a topologia guardada tem de ser relida"
        );
        assert_eq!(
            pool.known_shards(&host.id),
            Some(3),
            "o mapa de shards acompanha a topologia relida"
        );
    }

    #[tokio::test]
    async fn run_once_gives_up_on_a_second_moved() {
        use super::super::test_cluster::cluster_host;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let pool = Pool::new();
        let host = cluster_host();
        let calls = AtomicUsize::new(0);
        let calls_ref = &calls;

        let result: Result<()> = pool
            .run_once(&host, 0, None, "t5:qualquer", |_conn| async move {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                Err(redis::RedisError::from((
                    redis::ErrorKind::Server(redis::ServerErrorKind::Moved),
                    "MOVED",
                    "3999 127.0.0.1:7301".to_string(),
                )))
            })
            .await;

        assert_eq!(calls.load(Ordering::SeqCst), 2, "uma tentativa a mais, só");
        match result {
            Err(err @ ConnError::ClusterMoved { .. }) => assert_eq!(
                err.to_string(),
                "a topologia do cluster \"Cluster de teste\" mudou durante a operação. \
                 Tente de novo em instantes."
            ),
            other => panic!("esperava ConnError::ClusterMoved, veio {other:?}"),
        }
        assert!(pool.connections.lock().unwrap().is_empty());
        assert!(!has_node_connection(&pool, &host, 7300));
        assert!(pool.node_connections.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn run_once_does_not_follow_ask() {
        use super::super::test_cluster::cluster_host;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let pool = Pool::new();
        let host = cluster_host();
        let calls = AtomicUsize::new(0);
        let calls_ref = &calls;

        let result: Result<()> = pool
            .run_once(&host, 0, None, "t5:qualquer", |_conn| async move {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                Err(redis::RedisError::from((
                    redis::ErrorKind::Server(redis::ServerErrorKind::Ask),
                    "ASK",
                    "3999 127.0.0.1:7301".to_string(),
                )))
            })
            .await;

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            matches!(result, Err(ConnError::ClusterMoved { .. })),
            "{result:?}"
        );
        assert!(!has_node_connection(&pool, &host, 7300));
        assert!(pool.node_connections.lock().unwrap().is_empty());
    }
}
