//! Modo cluster: o que o app precisa saber sobre um Redis Cluster além do
//! que o cliente de cluster do redis-rs já resolve sozinho — a topologia
//! (quais primários existem e de quem é cada slot) e a `Conn`, que é o que o
//! `Pool` entrega: uma conexão simples, como sempre foi, ou a de cluster.

use std::fmt;
use std::sync::Arc;

use super::conn::node_io_error;
use redis::aio::{ConnectionLike, MultiplexedConnection};
use redis::cluster_async::ClusterConnection;
use redis::cluster_routing::{RoutingInfo, SingleNodeRoutingInfo};
use redis::{
    Cmd, ErrorKind, FromRedisValue, Pipeline, RedisError, RedisFuture, RedisResult,
    ServerErrorKind, Value,
};

/// Total de slots de um Redis Cluster.
const SLOTS: u16 = 16384;

/// Endereço de um nó como o próprio cluster o anuncia.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct NodeAddr {
    pub host: String,
    pub port: u16,
}

impl fmt::Display for NodeAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.host, self.port)
    }
}

/// Retrato da topologia lido de `CLUSTER SLOTS`: os primários, na ordem do
/// primeiro slot de cada um, e as faixas de slots apontando para eles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Topology {
    pub primaries: Vec<NodeAddr>,
    /// `(início, fim, índice em primaries)`, faixas inclusivas, ordenadas.
    slots: Vec<(u16, u16, usize)>,
}

impl Topology {
    /// Primário dono do slot da chave, ou `None` se o slot não tem dono
    /// (cluster com slots descobertos).
    pub fn owner_of(&self, key: &[u8]) -> Option<&NodeAddr> {
        let slot = key_slot(key);
        self.slots
            .iter()
            .find(|(start, end, _)| (*start..=*end).contains(&slot))
            .map(|(_, _, index)| &self.primaries[*index])
    }

    /// Cópia com um primário a mais, sem faixa de slots (só para teste:
    /// simula um nó da topologia que não está alcançável).
    #[cfg(test)]
    pub(crate) fn with_extra_primary(&self, addr: NodeAddr) -> Topology {
        let mut copy = self.clone();
        copy.primaries.push(addr);
        copy
    }

    /// Número de shards (primários).
    pub fn shards(&self) -> u32 {
        self.primaries.len() as u32
    }
}

/// CRC16/XMODEM, o hash que o Redis Cluster usa para os slots.
fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Slot de uma chave, respeitando a hash tag `{...}` (só a primeira, e só
/// se não for vazia — a mesma regra do servidor). Mora aqui, e não no
/// redis-rs, porque a 1.8.1 não exporta a dela.
pub fn key_slot(key: &[u8]) -> u16 {
    let hashed = key
        .iter()
        .position(|&b| b == b'{')
        .and_then(|open| {
            let rest = &key[open + 1..];
            rest.iter()
                .position(|&b| b == b'}')
                .filter(|&len| len > 0)
                .map(|len| &rest[..len])
        })
        .unwrap_or(key);
    crc16(hashed) % SLOTS
}

/// `true` só quando a seção `INFO cluster` traz a linha `cluster_enabled:1`.
/// Seção vazia (o Valkey serverless esconde o `INFO`), `cluster_enabled:0`
/// ou qualquer outra coisa é modo simples: na dúvida, o caminho de sempre.
pub fn cluster_enabled(info_cluster: &str) -> bool {
    info_cluster
        .lines()
        .any(|line| line.trim() == "cluster_enabled:1")
}

/// Texto de um campo de `CLUSTER SLOTS` (o IP vem como bulk string).
fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::BulkString(bytes) => String::from_utf8(bytes.clone()).ok(),
        Value::SimpleString(text) => Some(text.clone()),
        _ => None,
    }
}

/// Endereço curinga: não é onde ninguém escuta, é "qualquer interface".
fn is_wildcard(host: &str) -> bool {
    host == "0.0.0.0" || host == "::"
}

/// Número de um campo de `CLUSTER SLOTS` (slot ou porta).
fn u16_of(value: &Value) -> Option<u16> {
    match value {
        Value::Int(n) => u16::try_from(*n).ok(),
        _ => None,
    }
}

/// Monta a `Topology` a partir da resposta de `CLUSTER SLOTS`: cada entrada
/// é `[início, fim, [ip, porta, id, ...], réplicas...]`. Só o primário
/// (terceiro elemento) interessa; réplicas são ignoradas. Resposta vazia ou
/// fora desse formato é erro — um cluster sem slot nenhum não é operável.
///
/// Endereço anunciado vazio, nulo ou curinga (`0.0.0.0`, `::`) quer dizer,
/// pelo protocolo, "o mesmo endereço pelo qual você me perguntou": vira
/// `asked_host`, o host que o app usou para conectar. `?` é nó desconhecido
/// e torna a topologia inutilizável (erro).
pub fn parse_cluster_slots(value: &Value, asked_host: &str) -> Result<Topology, String> {
    let Value::Array(entries) = value else {
        return Err("resposta de CLUSTER SLOTS não é uma lista".to_string());
    };
    if entries.is_empty() {
        return Err("CLUSTER SLOTS não listou nenhuma faixa de slots".to_string());
    }

    let mut ranges: Vec<(u16, u16, NodeAddr)> = Vec::with_capacity(entries.len());
    for entry in entries {
        let malformed = || "entrada de CLUSTER SLOTS fora do formato esperado".to_string();
        let Value::Array(parts) = entry else {
            return Err(malformed());
        };
        let (Some(start), Some(end), Some(Value::Array(primary))) =
            (parts.first(), parts.get(1), parts.get(2))
        else {
            return Err(malformed());
        };
        let start = u16_of(start).ok_or_else(malformed)?;
        let end = u16_of(end).ok_or_else(malformed)?;
        // Mesma regra do redis-rs (`cluster_handling/topology.rs`): vazio,
        // nulo ou curinga quer dizer "o endereço pelo qual você me perguntou";
        // `?` é nó desconhecido, e topologia com nó desconhecido não serve.
        let host = match primary.first() {
            Some(Value::Nil) => asked_host.to_string(),
            other => match other.and_then(text_of).ok_or_else(malformed)? {
                host if host.is_empty() || is_wildcard(&host) => asked_host.to_string(),
                host if host == "?" => {
                    return Err("CLUSTER SLOTS anunciou um nó desconhecido (?)".to_string());
                }
                host => host,
            },
        };
        let port = primary.get(1).and_then(u16_of).ok_or_else(malformed)?;
        if start > end || end >= SLOTS {
            return Err(malformed());
        }
        ranges.push((start, end, NodeAddr { host, port }));
    }
    ranges.sort_by_key(|(start, _, _)| *start);

    let mut primaries: Vec<NodeAddr> = Vec::new();
    let mut slots = Vec::with_capacity(ranges.len());
    for (start, end, node) in ranges {
        let index = match primaries.iter().position(|known| known == &node) {
            Some(index) => index,
            None => {
                primaries.push(node);
                primaries.len() - 1
            }
        };
        slots.push((start, end, index));
    }

    Ok(Topology { primaries, slots })
}

/// A conexão que o `Pool` entrega. `Single` é a conexão multiplexada de
/// sempre (standalone, serverless); `Cluster` é o cliente de cluster do
/// redis-rs, que roteia cada comando de chave ao nó dono do slot, junto da
/// topologia lida na conexão. `topology` fica num `Arc` para que trocá-la
/// (depois de um `MOVED`) seja substituir a `Conn` no mapa do `Pool`.
#[derive(Clone)]
pub enum Conn {
    Single(MultiplexedConnection),
    Cluster {
        conn: ClusterConnection,
        topology: Arc<Topology>,
    },
}

/// À mão porque o cliente de cluster não é `Debug`; basta saber o modo.
impl fmt::Debug for Conn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Conn::Single(_) => f.write_str("Conn::Single"),
            Conn::Cluster { topology, .. } => f
                .debug_struct("Conn::Cluster")
                .field("topology", topology)
                .finish(),
        }
    }
}

impl Conn {
    pub fn is_cluster(&self) -> bool {
        matches!(self, Conn::Cluster { .. })
    }

    /// Número de shards; 1 no modo simples.
    pub fn shards(&self) -> u32 {
        match self {
            Conn::Single(_) => 1,
            Conn::Cluster { topology, .. } => topology.shards(),
        }
    }

    pub fn topology(&self) -> Option<&Topology> {
        match self {
            Conn::Single(_) => None,
            Conn::Cluster { topology, .. } => Some(topology),
        }
    }
}

/// Para onde vai um comando de varredura. `Default` é o caminho de sempre
/// (a conexão simples, ou o roteamento do cliente de cluster); `Node` fixa um
/// primário, porque `SCAN` não tem chave e só enxerga o nó que o recebe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanTarget {
    Default,
    Node(NodeAddr),
}

impl ScanTarget {
    fn routing(addr: &NodeAddr) -> SingleNodeRoutingInfo {
        SingleNodeRoutingInfo::ByAddress {
            host: addr.host.clone(),
            port: addr.port,
        }
    }
}

impl Conn {
    /// Os alvos de uma varredura completa: `[Default]` no modo simples; no
    /// cluster, um por primário, na ordem de `topology.primaries`.
    pub fn scan_targets(&self) -> Vec<ScanTarget> {
        match self {
            Conn::Single(_) => vec![ScanTarget::Default],
            Conn::Cluster { topology, .. } => topology
                .primaries
                .iter()
                .cloned()
                .map(ScanTarget::Node)
                .collect(),
        }
    }

    /// Um comando no alvo. `Default` é o `query_async` de sempre; `Node`
    /// manda só àquele primário (erro se ele não está conectado).
    pub async fn query_on<T: FromRedisValue>(
        &mut self,
        target: &ScanTarget,
        cmd: &Cmd,
    ) -> RedisResult<T> {
        match (target, &mut *self) {
            (ScanTarget::Node(addr), Conn::Cluster { conn, .. }) => {
                let routing = RoutingInfo::SingleNode(ScanTarget::routing(addr));
                let value = conn
                    .route_command(cmd.clone(), routing)
                    .await
                    .map_err(|err| node_io_error(addr, err))?;
                Ok(redis::from_redis_value(value.extract_error()?)?)
            }
            _ => cmd.query_async(self).await,
        }
    }

    /// Um pipeline no alvo; devolve os valores crus (um por comando).
    pub async fn pipe_on(
        &mut self,
        target: &ScanTarget,
        pipe: &Pipeline,
    ) -> RedisResult<Vec<Value>> {
        let count = pipe.len();
        match (target, &mut *self) {
            (ScanTarget::Node(addr), Conn::Cluster { conn, .. }) => conn
                .route_pipeline(pipe.clone(), 0, count, ScanTarget::routing(addr))
                .await
                .map_err(|err| node_io_error(addr, err)),
            _ => self.req_packed_commands(pipe, 0, count).await,
        }
    }

    /// `pipe_on` para pipeline com `ignore_errors`: cada resposta é um
    /// `Result` próprio, como `query_async::<Vec<RedisResult<Value>>>` dava.
    pub async fn pipe_results_on(
        &mut self,
        target: &ScanTarget,
        pipe: &Pipeline,
    ) -> RedisResult<Vec<RedisResult<Value>>> {
        let values = self.pipe_on(target, pipe).await?;
        // `ignore_errors` deixaria um `MOVED`/`ASK` virar "chave não existe":
        // topologia velha tem que falhar a varredura, não sumir com a chave.
        fail_on_stale_topology(&values)?;
        Ok(redis::from_redis_value(Value::Array(values))?)
    }
}

/// `true` quando o erro é o servidor dizendo que o slot mudou de dono
/// (`MOVED`) ou está migrando (`ASK`): a topologia que o app guarda ficou
/// velha. Quem recebe isso não pode tratar como "chave inexistente".
pub fn is_stale_topology(err: &RedisError) -> bool {
    moved_in(err) || ask_in(err)
}

/// `true` quando o erro é um `MOVED` — sozinho, ou dentro de um `MULTI`/
/// `EXEC` abortado. No nó errado, cada comando enfileirado volta `MOVED` e
/// o `EXEC` volta `EXECABORT`; o redis-rs dobra tudo num erro de tipo
/// `ExecAbort`, e o `MOVED` só aparece lá dentro. `EXECABORT` garante que
/// nada da transação foi aplicado.
pub fn moved_in(err: &RedisError) -> bool {
    has_server_kind(err, ServerErrorKind::Moved)
}

/// Como `moved_in`, para `ASK` (slot migrando).
pub fn ask_in(err: &RedisError) -> bool {
    has_server_kind(err, ServerErrorKind::Ask)
}

/// O erro é do tipo pedido, ou é uma transação abortada com algum erro
/// interno desse tipo. Só a transação é aberta: num pipeline não atômico os
/// outros comandos podem ter sido aplicados, e o erro que chega aqui é o do
/// PRIMEIRO comando que falhou (o redis-rs devolve só ele) — é o tipo de fora
/// que vale. `run_once` só recebe comando único ou `MULTI`/`EXEC`, nunca um
/// pipeline não atômico, então ali a regra não perde nada.
fn has_server_kind(err: &RedisError, wanted: ServerErrorKind) -> bool {
    if err.kind() == ErrorKind::Server(wanted) {
        return true;
    }
    if err.kind() != ErrorKind::Server(ServerErrorKind::ExecAbort) {
        return false;
    }
    err.clone()
        .into_server_errors()
        .is_some_and(|errors| errors.iter().any(|(_, inner)| inner.kind() == Some(wanted)))
}

/// Falha se alguma resposta da lista é `MOVED`/`ASK`. As demais respostas de
/// erro seguem como estão (cada uma é de um comando só, quem chama decide).
fn fail_on_stale_topology(values: &[Value]) -> RedisResult<()> {
    for value in values {
        if let Value::ServerError(err) = value {
            let err: RedisError = err.clone().into();
            if is_stale_topology(&err) {
                return Err(err);
            }
        }
    }
    Ok(())
}

/// Falha na primeira resposta de erro da lista, qualquer que seja.
fn fail_on_any_error(values: &[Value]) -> RedisResult<()> {
    for value in values {
        if let Value::ServerError(err) = value {
            return Err(err.clone().into());
        }
    }
    Ok(())
}

/// Agrupa as chaves pelo primário dono do slot: `(nó, índices em keys)`,
/// nós na ordem em que aparecem pela primeira vez. Slot sem dono é erro.
fn group_by_owner(
    topology: &Topology,
    keys: &[String],
) -> RedisResult<Vec<(NodeAddr, Vec<usize>)>> {
    let mut groups: Vec<(NodeAddr, Vec<usize>)> = Vec::new();
    for (index, key) in keys.iter().enumerate() {
        let owner = topology.owner_of(key.as_bytes()).ok_or_else(|| {
            RedisError::from((ErrorKind::Client, "chave sem primário dono do slot"))
        })?;
        match groups.iter_mut().find(|(node, _)| node == owner) {
            Some((_, indices)) => indices.push(index),
            None => groups.push((owner.clone(), vec![index])),
        }
    }
    Ok(groups)
}

/// `per_key` que não monta comando nenhum: defeito de quem chama.
fn no_command_per_key() -> RedisError {
    RedisError::from((
        ErrorKind::Client,
        "pipeline por chave sem nenhum comando por chave",
    ))
}

/// Remonta, na ordem de `keys`, as respostas por nó: cada chave contribuiu
/// com `per_key` comandos, e `replies[g]` traz os valores do grupo `g` na
/// ordem de `groups[g].1`.
fn reassemble(
    groups: &[(NodeAddr, Vec<usize>)],
    replies: Vec<Vec<Value>>,
    key_count: usize,
    per_key: usize,
) -> RedisResult<Vec<Value>> {
    if per_key == 0 {
        return Err(no_command_per_key());
    }
    let mut merged = vec![Value::Nil; key_count * per_key];
    for ((_, indices), values) in groups.iter().zip(replies) {
        for (&index, chunk) in indices.iter().zip(values.chunks(per_key)) {
            for (offset, value) in chunk.iter().enumerate() {
                merged[index * per_key + offset] = value.clone();
            }
        }
    }
    Ok(merged)
}

/// Pipeline de comandos por chave solta (cada chave contribui com o mesmo
/// número de comandos, montados por `per_key`). No modo simples é um
/// pipeline só, como sempre foi. No cluster, agrupa pelo dono do slot, manda
/// um pipeline a cada primário e devolve os valores na ordem de `keys`.
///
/// Qualquer resposta de erro (em especial `MOVED`/`ASK`, sinal de topologia
/// velha) falha o conjunto: nunca devolve resultado parcial como completo.
pub async fn pipe_by_owner(
    conn: &mut Conn,
    keys: &[String],
    per_key: impl Fn(&mut Pipeline, &str),
) -> RedisResult<Vec<Value>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let topology = match conn {
        Conn::Single(_) => {
            let mut pipe = redis::pipe();
            for key in keys {
                per_key(&mut pipe, key);
            }
            return pipe.query_async(conn).await;
        }
        Conn::Cluster { topology, .. } => topology.clone(),
    };

    let mut probe = redis::pipe();
    per_key(&mut probe, &keys[0]);
    let per = probe.len();
    if per == 0 {
        return Err(no_command_per_key());
    }

    let groups = group_by_owner(&topology, keys)?;
    let mut replies = Vec::with_capacity(groups.len());
    for (node, indices) in &groups {
        let mut pipe = redis::pipe();
        for &index in indices {
            per_key(&mut pipe, &keys[index]);
        }
        let values = conn.pipe_on(&ScanTarget::Node(node.clone()), &pipe).await?;
        fail_on_any_error(&values)?;
        replies.push(values);
    }
    reassemble(&groups, replies, keys.len(), per)
}

impl ConnectionLike for Conn {
    fn req_packed_command<'a>(&'a mut self, cmd: &'a Cmd) -> RedisFuture<'a, Value> {
        match self {
            Conn::Single(conn) => conn.req_packed_command(cmd),
            Conn::Cluster { conn, .. } => conn.req_packed_command(cmd),
        }
    }

    fn req_packed_commands<'a>(
        &'a mut self,
        pipeline: &'a Pipeline,
        offset: usize,
        count: usize,
    ) -> RedisFuture<'a, Vec<Value>> {
        match self {
            Conn::Single(conn) => conn.req_packed_commands(pipeline, offset, count),
            Conn::Cluster { conn, .. } => conn.req_packed_commands(pipeline, offset, count),
        }
    }

    fn get_db(&self) -> i64 {
        match self {
            Conn::Single(conn) => conn.get_db(),
            Conn::Cluster { conn, .. } => conn.get_db(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::{Env, Host};
    use crate::core::conn::{ConnError, Pool};
    use crate::core::log::LogRing;
    use crate::core::test_cluster::{
        CLUSTER_PORTS, cluster_host, key_on_port, raw_node, wipe_prefix,
    };
    use redis::Value;

    fn bulk(text: &str) -> Value {
        Value::BulkString(text.as_bytes().to_vec())
    }

    /// Uma entrada de `CLUSTER SLOTS`: faixa e o primário dela.
    fn slot_entry(start: i64, end: i64, port: i64) -> Value {
        Value::Array(vec![
            Value::Int(start),
            Value::Int(end),
            Value::Array(vec![bulk("127.0.0.1"), Value::Int(port), bulk("id")]),
        ])
    }

    fn standalone_host() -> Host {
        Host {
            id: "cluster-rs-standalone".to_string(),
            name: "Redis simples".to_string(),
            addr: "127.0.0.1".to_string(),
            port: 6399,
            db: 0,
            username: None,
            tls: false,
            env: Env::Dev,
        }
    }

    #[test]
    fn cluster_enabled_reads_only_the_flag() {
        assert!(cluster_enabled("cluster_enabled:1\r\n"));
        assert!(cluster_enabled("# Cluster\r\ncluster_enabled:1\r\n"));
        assert!(!cluster_enabled("cluster_enabled:0\r\n"));
        assert!(!cluster_enabled(""));
        assert!(!cluster_enabled("# Cluster\r\n"));
    }

    #[test]
    fn parse_cluster_slots_lists_primaries_and_ranges() {
        // Fora de ordem de propósito: o servidor não promete ordem.
        let value = Value::Array(vec![
            slot_entry(5461, 10922, 7301),
            slot_entry(0, 5460, 7300),
            slot_entry(10923, 16383, 7302),
        ]);
        let topology = parse_cluster_slots(&value, "127.0.0.1").unwrap();

        assert_eq!(topology.shards(), 3);
        let ports: Vec<u16> = topology.primaries.iter().map(|n| n.port).collect();
        assert_eq!(
            ports,
            vec![7300, 7301, 7302],
            "primários na ordem dos slots"
        );

        // "foo" cai no slot 12182 (valor da documentação do Redis).
        assert_eq!(key_slot(b"foo"), 12182);
        let owner = topology.owner_of(b"foo").unwrap();
        assert_eq!(owner.to_string(), "127.0.0.1:7302");

        for port in CLUSTER_PORTS {
            let key = key_on_port(port, "parse");
            assert_eq!(topology.owner_of(key.as_bytes()).unwrap().port, port);
        }
    }

    /// Entrada de `CLUSTER SLOTS` com o endereço anunciado dado (qualquer valor).
    fn anuncia(endpoint: Value, start: i64, end: i64, port: i64) -> Value {
        Value::Array(vec![
            Value::Int(start),
            Value::Int(end),
            Value::Array(vec![endpoint, Value::Int(port), bulk("id")]),
        ])
    }

    #[test]
    fn parse_cluster_slots_uses_asked_host_for_empty_nil_or_wildcard_endpoint() {
        for endpoint in [bulk(""), Value::Nil, bulk("0.0.0.0"), bulk("::")] {
            let value = Value::Array(vec![
                anuncia(endpoint.clone(), 0, 5460, 7300),
                anuncia(bulk("10.0.0.9"), 5461, 16383, 7301),
            ]);
            let topology = parse_cluster_slots(&value, "redis.exemplo").unwrap();
            let enderecos: Vec<String> = topology.primaries.iter().map(|n| n.to_string()).collect();
            assert_eq!(
                enderecos,
                ["redis.exemplo:7300", "10.0.0.9:7301"],
                "endpoint {endpoint:?}"
            );
        }
    }

    #[test]
    fn parse_cluster_slots_rejects_unknown_node_marker() {
        let value = Value::Array(vec![
            anuncia(bulk("10.0.0.9"), 0, 5460, 7300),
            anuncia(bulk("?"), 5461, 16383, 7301),
        ]);
        let err = parse_cluster_slots(&value, "redis.exemplo").unwrap_err();
        assert!(err.contains('?') || err.contains("desconhecido"), "{err}");
    }

    /// Portas do cluster de teste com TLS (`scripts/test-redis.sh
    /// cluster-tls-up`). Próprias, e não derivadas de `CLUSTER_PORTS`: são
    /// outro cluster, com a própria topologia.
    const TLS_CLUSTER_PORTS: [u16; 3] = [7400, 7401, 7402];

    /// Cluster com TLS. Sem ele no ar o teste não roda — é opcional na
    /// máquina de quem desenvolve —, a não ser com
    /// `SUGA_REQUIRE_CLUSTER_TLS=1` (a CI define): aí a ausência é falha.
    #[tokio::test]
    async fn tls_cluster_connects() {
        let no_ar = tokio::net::TcpStream::connect(("127.0.0.1", TLS_CLUSTER_PORTS[0]))
            .await
            .is_ok();
        if !no_ar {
            if std::env::var("SUGA_REQUIRE_CLUSTER_TLS").as_deref() == Ok("1") {
                panic!("SUGA_REQUIRE_CLUSTER_TLS=1, mas o cluster TLS está fora do ar");
            }
            eprintln!("tls_cluster_connects ignorado: cluster TLS fora do ar (cluster-tls-up)");
            return;
        }
        let mut host = cluster_host();
        host.id = "cluster-rs-tls".to_string();
        host.port = TLS_CLUSTER_PORTS[0];
        host.tls = true;

        let pool = Pool::new();
        let conn = pool.get(&host, 0, None).await.unwrap();
        assert!(conn.is_cluster());
        assert_eq!(conn.shards(), 3);

        // Uma chave por nó, com o dono tirado da topologia do PRÓPRIO cluster
        // TLS: prova que o cliente abre TLS para todos os primários.
        let topology = conn.topology().unwrap().clone();
        let chaves: Vec<(u16, String)> = TLS_CLUSTER_PORTS
            .iter()
            .map(|&port| {
                let alvo = (0u32..)
                    .map(|n| format!("t8tls:{{tls-{n}}}"))
                    .find(|k| {
                        topology
                            .owner_of(k.as_bytes())
                            .is_some_and(|o| o.port == port)
                    })
                    .expect("alguma chave cai no nó");
                (port, alvo)
            })
            .collect();

        let corpo = {
            let chaves = chaves.clone();
            let mut conn = conn.clone();
            tokio::spawn(async move {
                for (port, key) in &chaves {
                    let _: () = redis::cmd("SET")
                        .arg(key)
                        .arg("v")
                        .query_async(&mut conn)
                        .await
                        .unwrap_or_else(|e| panic!("SET no nó {port}: {e}"));
                    let lido: String = redis::cmd("GET")
                        .arg(key)
                        .query_async(&mut conn)
                        .await
                        .unwrap();
                    assert_eq!(lido, "v");
                }
            })
            .await
        };

        // Limpa mesmo se o corpo entrou em pânico.
        let mut conn = conn;
        for (_, key) in &chaves {
            let _: redis::RedisResult<i64> =
                redis::cmd("DEL").arg(key).query_async(&mut conn).await;
        }
        corpo.unwrap();
    }

    #[test]
    fn parse_cluster_slots_ignores_replicas() {
        // Faixa com primário 7300 e uma réplica 7310 logo depois.
        let value = Value::Array(vec![Value::Array(vec![
            Value::Int(0),
            Value::Int(16383),
            Value::Array(vec![bulk("127.0.0.1"), Value::Int(7300), bulk("p")]),
            Value::Array(vec![bulk("127.0.0.1"), Value::Int(7310), bulk("r")]),
        ])]);
        let topology = parse_cluster_slots(&value, "h").unwrap();
        assert_eq!(topology.shards(), 1);
        assert_eq!(topology.primaries[0].port, 7300);
    }

    #[test]
    fn parse_cluster_slots_dedups_a_primary_with_two_ranges() {
        let value = Value::Array(vec![
            slot_entry(0, 100, 7300),
            slot_entry(101, 8000, 7301),
            slot_entry(8001, 16383, 7300),
        ]);
        let topology = parse_cluster_slots(&value, "h").unwrap();
        assert_eq!(topology.shards(), 2, "{topology:?}");
        let ports: Vec<u16> = topology.primaries.iter().map(|n| n.port).collect();
        assert_eq!(ports, vec![7300, 7301]);
        let ultimo = key_on_port(7302, "faixa2");
        assert_eq!(topology.owner_of(ultimo.as_bytes()).unwrap().port, 7300);
    }

    #[test]
    fn parse_cluster_slots_rejects_invalid_ranges() {
        for (start, end) in [(10, 5), (0, 16384), (16384, 16384), (-1, 5)] {
            let value = Value::Array(vec![slot_entry(start, end, 7300)]);
            assert!(
                parse_cluster_slots(&value, "h").is_err(),
                "faixa {start}..{end} devia ser recusada"
            );
        }
    }

    #[test]
    fn parse_cluster_slots_rejects_garbage() {
        assert!(parse_cluster_slots(&Value::Nil, "h").is_err());
        assert!(parse_cluster_slots(&Value::Array(vec![]), "h").is_err());
        assert!(parse_cluster_slots(&Value::Array(vec![Value::Int(3)]), "h").is_err());
    }

    #[tokio::test]
    async fn detects_standalone_as_single() {
        let pool = Pool::new();
        let host = standalone_host();
        let conn = pool.get(&host, 0, None).await.unwrap();
        assert!(!conn.is_cluster());
        assert_eq!(conn.shards(), 1);
        assert!(conn.topology().is_none());
        assert_eq!(pool.topology(&host, None).await.unwrap(), (false, 1));
    }

    #[tokio::test]
    async fn detects_cluster() {
        let logs = Arc::new(LogRing::new());
        let pool = Pool::new().with_log(logs.clone());
        let host = cluster_host();
        let conn = pool.get(&host, 0, None).await.unwrap();
        assert!(conn.is_cluster());
        assert_eq!(conn.shards(), 3);
        assert_eq!(conn.topology().unwrap().primaries.len(), 3);
        assert_eq!(pool.topology(&host, None).await.unwrap(), (true, 3));

        let connect = logs
            .snapshot()
            .into_iter()
            .find(|entry| entry.operation == "connect")
            .unwrap();
        assert_eq!(connect.detail.as_deref(), Some("cluster · 3 shards"));
    }

    #[tokio::test]
    async fn cluster_db_other_than_zero_is_still_single_db_error() {
        let pool = Pool::new();
        let err = pool.get(&cluster_host(), 1, None).await.err().unwrap();
        assert!(
            matches!(err, ConnError::ClusterSingleDb { .. }),
            "esperava ClusterSingleDb, veio {err:?}"
        );
    }

    #[tokio::test]
    async fn cluster_without_cluster_permission_is_topology_error() {
        let pool = Pool::new();
        let mut host = cluster_host();
        host.id = "cluster-rs-semcluster".to_string();
        host.username = Some("semcluster".to_string());
        match pool.get(&host, 0, Some("semcluster")).await {
            Err(ConnError::ClusterTopology { host: name, detail }) => {
                assert_eq!(name, host.name);
                assert!(!detail.is_empty());
            }
            Err(other) => panic!("esperava ClusterTopology, veio {other:?}"),
            Ok(_) => panic!("nunca cair para o modo simples num cluster"),
        }
    }

    /// Usuário sem `INFO` mas com `CLUSTER` (`scripts/test-redis.sh`): o
    /// `INFO` recusado não pode mandar um cluster de verdade para o modo
    /// simples; a detecção sonda `CLUSTER SLOTS`.
    #[tokio::test]
    async fn cluster_detected_when_info_is_refused_but_cluster_slots_is_allowed() {
        let pool = Pool::new();
        let mut host = cluster_host();
        host.id = "cluster-rs-seminfo".to_string();
        host.username = Some("seminfo".to_string());
        let conn = pool.get(&host, 0, Some("seminfo")).await.unwrap();
        assert!(
            conn.is_cluster(),
            "INFO recusado num cluster: sondar CLUSTER SLOTS"
        );
        assert_eq!(conn.shards(), 3);
    }

    /// Usuário sem `INFO` nem `CLUSTER`: o cluster não tem como ser detectado
    /// e a conexão fica simples. O primeiro `MOVED` vira uma mensagem que diz
    /// o que houve e o que pedir, não "a topologia mudou".
    #[tokio::test]
    async fn moved_on_a_single_connection_is_cluster_undetected() {
        let pool = Pool::new();
        let mut host = cluster_host();
        host.id = "cluster-rs-semnada".to_string();
        host.username = Some("semnada".to_string());
        let pw = Some("semnada");
        let conn = pool.get(&host, 0, pw).await.unwrap();
        assert!(
            !conn.is_cluster(),
            "sem INFO nem CLUSTER não há como detectar"
        );

        // Chave de outro nó: o 7300 responde MOVED.
        let key = key_on_port(7302, "semnada");
        let key_ref = &key;
        let result: Result<Option<String>, ConnError> = pool
            .with_retry(&host, 0, pw, |mut conn| async move {
                redis::cmd("GET").arg(key_ref).query_async(&mut conn).await
            })
            .await;
        match result {
            Err(err @ ConnError::ClusterUndetected { .. }) => assert_eq!(
                err.to_string(),
                "o host \"Cluster de teste\" respondeu como cluster, mas não foi detectado \
                 como tal (o usuário não pode ler INFO nem CLUSTER). Peça ao administrador \
                 a permissão de INFO ou CLUSTER."
            ),
            other => panic!("esperava ClusterUndetected, veio {other:?}"),
        }

        let result: Result<(), ConnError> = pool
            .run_once(&host, 0, pw, &key, |mut conn| async move {
                redis::cmd("SET")
                    .arg(key_ref)
                    .arg("x")
                    .query_async(&mut conn)
                    .await
            })
            .await;
        assert!(
            matches!(result, Err(ConnError::ClusterUndetected { .. })),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn get_and_set_reach_keys_on_every_node() {
        let prefix = "t2getset:";
        wipe_prefix(prefix).await;
        let pool = Pool::new();
        let mut conn = pool.get(&cluster_host(), 0, None).await.unwrap();

        for port in CLUSTER_PORTS {
            let key = format!("{prefix}{}", key_on_port(port, "getset"));
            let _: () = redis::cmd("SET")
                .arg(&key)
                .arg(port)
                .query_async(&mut conn)
                .await
                .unwrap();
            let read: u16 = redis::cmd("GET")
                .arg(&key)
                .query_async(&mut conn)
                .await
                .unwrap();
            assert_eq!(read, port);

            // E a chave está mesmo no nó dono, não num nó qualquer.
            let mut node = raw_node(port).await;
            let direct: u16 = redis::cmd("GET")
                .arg(&key)
                .query_async(&mut node)
                .await
                .unwrap();
            assert_eq!(direct, port);
        }
        wipe_prefix(prefix).await;
    }

    #[tokio::test]
    async fn atomic_single_key_pipelines_work_on_cluster() {
        let prefix = "t2atomic:";
        wipe_prefix(prefix).await;
        let pool = Pool::new();
        let mut conn = pool.get(&cluster_host(), 0, None).await.unwrap();
        let key = format!("{prefix}{}", key_on_port(7302, "atomic"));

        let _: () = redis::pipe()
            .atomic()
            .del(&key)
            .ignore()
            .set(&key, "v")
            .ignore()
            .query_async(&mut conn)
            .await
            .unwrap();

        let mut node = raw_node(7302).await;
        let read: String = redis::cmd("GET")
            .arg(&key)
            .query_async(&mut node)
            .await
            .unwrap();
        assert_eq!(read, "v");
        wipe_prefix(prefix).await;
    }

    /// Topologia com os donos trocados (7300->7301->7302->7300): tudo que o
    /// app achar que é de um nó é, na verdade, de outro.
    fn forged_topology() -> Topology {
        let value = Value::Array(vec![
            slot_entry(0, 5460, 7301),
            slot_entry(5461, 10922, 7302),
            slot_entry(10923, 16383, 7300),
        ]);
        parse_cluster_slots(&value, "127.0.0.1").unwrap()
    }

    fn forged(conn: Conn) -> Conn {
        let Conn::Cluster { conn, .. } = conn else {
            panic!("esperava cluster");
        };
        Conn::Cluster {
            conn,
            topology: Arc::new(forged_topology()),
        }
    }

    #[test]
    fn pipe_by_owner_keeps_the_input_order() {
        let value = Value::Array(vec![
            slot_entry(0, 5460, 7300),
            slot_entry(5461, 10922, 7301),
            slot_entry(10923, 16383, 7302),
        ]);
        let topology = parse_cluster_slots(&value, "127.0.0.1").unwrap();
        // Intercalado de propósito: nós 2, 0, 1, 0, 2, 1.
        let keys: Vec<String> = [7302, 7300, 7301, 7300, 7302, 7301]
            .iter()
            .enumerate()
            .map(|(i, port)| key_on_port(*port, &format!("ord{i}")))
            .collect();

        let groups = group_by_owner(&topology, &keys).unwrap();
        // Um grupo por nó, na ordem em que o nó aparece pela primeira vez.
        let ports: Vec<u16> = groups.iter().map(|(node, _)| node.port).collect();
        assert_eq!(ports, vec![7302, 7300, 7301]);

        // Cada nó responde, por chave, `per_key` = 2 valores: (porta, índice
        // da chave dentro do grupo). A remontagem tem que devolver na ordem
        // de `keys`.
        let replies: Vec<Vec<Value>> = groups
            .iter()
            .map(|(node, indices)| {
                indices
                    .iter()
                    .flat_map(|i| [Value::Int(node.port as i64), Value::Int(*i as i64)])
                    .collect()
            })
            .collect();
        let merged = reassemble(&groups, replies, keys.len(), 2).unwrap();
        let expected: Vec<Value> = [7302, 7300, 7301, 7300, 7302, 7301]
            .iter()
            .enumerate()
            .flat_map(|(i, port)| [Value::Int(*port as i64), Value::Int(i as i64)])
            .collect();
        assert_eq!(merged, expected);
    }

    /// `per_key` que não monta comando nenhum é defeito de quem chama: erro
    /// de cliente, não pânico (`chunks(0)` entra em pânico).
    #[test]
    fn reassemble_with_no_command_per_key_is_a_client_error() {
        let topology = crate::core::test_cluster::topology_of(&[(0, 16383, 7300)]);
        let keys = vec![key_on_port(7300, "zero")];
        let groups = group_by_owner(&topology, &keys).unwrap();
        let err = reassemble(&groups, vec![Vec::new()], keys.len(), 0).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Client);
    }

    #[test]
    fn group_by_owner_fails_for_a_slot_without_owner() {
        let value = Value::Array(vec![slot_entry(0, 100, 7300)]);
        let topology = parse_cluster_slots(&value, "127.0.0.1").unwrap();
        let keys = vec![key_on_port(7302, "sem-dono")];
        assert!(group_by_owner(&topology, &keys).is_err());
    }

    #[tokio::test]
    async fn pipe_by_owner_returns_values_in_key_order_on_cluster() {
        let prefix = "t4pipe:";
        wipe_prefix(prefix).await;
        let pool = Pool::new();
        let mut conn = pool.get(&cluster_host(), 0, None).await.unwrap();
        let keys: Vec<String> = [7302, 7300, 7301, 7300]
            .iter()
            .enumerate()
            .map(|(i, port)| format!("{prefix}{}", key_on_port(*port, &format!("o{i}"))))
            .collect();
        for (i, key) in keys.iter().enumerate() {
            let _: () = redis::cmd("SET")
                .arg(key)
                .arg(format!("v{i}"))
                .query_async(&mut conn)
                .await
                .unwrap();
        }

        let values = pipe_by_owner(&mut conn, &keys, |pipe, key| {
            pipe.cmd("GET").arg(key);
            pipe.cmd("TYPE").arg(key);
        })
        .await
        .unwrap();
        assert_eq!(values.len(), 8);
        for (i, par) in values.chunks(2).enumerate() {
            assert_eq!(
                redis::from_redis_value::<String>(par[0].clone()).unwrap(),
                format!("v{i}")
            );
            assert_eq!(
                redis::from_redis_value::<String>(par[1].clone()).unwrap(),
                "string"
            );
        }
        wipe_prefix(prefix).await;
    }

    #[tokio::test]
    async fn pipe_by_owner_on_single_is_one_plain_pipeline() {
        let pool = Pool::new();
        let mut conn = pool.get(&standalone_host(), 0, None).await.unwrap();
        let keys = vec!["t4single:a".to_string(), "t4single:b".to_string()];
        let _: () = redis::cmd("SET")
            .arg(&keys[0])
            .arg("x")
            .query_async(&mut conn)
            .await
            .unwrap();
        let _: () = redis::cmd("DEL")
            .arg(&keys[1])
            .query_async(&mut conn)
            .await
            .unwrap();
        let values = pipe_by_owner(&mut conn, &keys, |pipe, key| {
            pipe.cmd("TYPE").arg(key);
        })
        .await
        .unwrap();
        let _: () = redis::cmd("DEL")
            .arg(&keys[0])
            .query_async(&mut conn)
            .await
            .unwrap();
        let tipos: Vec<String> = values
            .into_iter()
            .map(|v| redis::from_redis_value(v).unwrap())
            .collect();
        assert_eq!(tipos, ["string", "none"], "na ordem de keys");
    }

    fn moved_reply() -> Value {
        redis::parse_redis_value(b"-MOVED 3999 127.0.0.1:7301\r\n").unwrap()
    }

    #[test]
    fn moved_or_ask_inside_a_reply_list_fails_the_scan() {
        let ask = redis::parse_redis_value(b"-ASK 3999 127.0.0.1:7301\r\n").unwrap();
        let ok = || Value::SimpleString("string".to_string());

        let err = fail_on_stale_topology(&[ok(), moved_reply(), ok()]).unwrap_err();
        assert!(is_stale_topology(&err), "{err:?}");
        let err = fail_on_stale_topology(&[ask]).unwrap_err();
        assert!(is_stale_topology(&err), "{err:?}");

        // Outro erro de comando (ex.: MEMORY USAGE ausente) segue individual.
        let other = redis::parse_redis_value(b"-ERR unknown command\r\n").unwrap();
        assert!(fail_on_stale_topology(&[ok(), other.clone()]).is_ok());
        // Já o `pipe_by_owner`, sem `ignore_errors`, falha por qualquer erro.
        assert!(fail_on_any_error(&[ok(), other]).is_err());
        assert!(fail_on_any_error(&[ok(), moved_reply()]).is_err());
        assert!(fail_on_any_error(&[ok()]).is_ok());
    }

    #[test]
    fn stale_topology_is_only_moved_or_ask() {
        let moved: RedisError = match moved_reply() {
            Value::ServerError(err) => err.into(),
            other => panic!("{other:?}"),
        };
        assert!(is_stale_topology(&moved));
        assert!(!is_stale_topology(&RedisError::from((
            ErrorKind::Client,
            "outro"
        ))));
    }

    /// Com a topologia forjada (donos trocados) o app manda a chave ao nó
    /// errado. O cliente de cluster segue o `MOVED` sozinho, então o resultado
    /// tem de ser o dado certo — nunca "chave inexistente" nem parcial.
    #[tokio::test]
    async fn wrong_node_never_turns_into_a_missing_key() {
        let prefix = "t4stale:";
        wipe_prefix(prefix).await;
        let pool = Pool::new();
        let real = pool.get(&cluster_host(), 0, None).await.unwrap();
        let mut conn = forged(real);
        let key = format!("{prefix}{}", key_on_port(7300, "stale"));
        let _: () = redis::cmd("SET")
            .arg(&key)
            .arg("1")
            .query_async(&mut conn)
            .await
            .unwrap();
        let wrong = ScanTarget::Node(NodeAddr {
            host: "127.0.0.1".to_string(),
            port: 7301,
        });

        let mut pipe = redis::pipe();
        pipe.ignore_errors();
        pipe.cmd("TYPE").arg(&key);
        let replies = conn.pipe_results_on(&wrong, &pipe).await;

        let mut cmd = redis::cmd("TYPE");
        cmd.arg(&key);
        let kind = conn.query_on::<String>(&wrong, &cmd).await;

        let keys = vec![key.clone()];
        let values = pipe_by_owner(&mut conn, &keys, |pipe, key| {
            pipe.cmd("TYPE").arg(key);
        })
        .await;
        wipe_prefix(prefix).await;

        assert_eq!(
            redis::from_redis_value::<String>(replies.unwrap()[0].clone().unwrap()).unwrap(),
            "string"
        );
        assert_eq!(kind.unwrap(), "string");
        assert_eq!(
            redis::from_redis_value::<String>(values.unwrap()[0].clone()).unwrap(),
            "string"
        );
    }
}
