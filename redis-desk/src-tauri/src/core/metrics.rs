//! Métricas do servidor: o parsing de `INFO` e `SLOWLOG`, e a leitura.
//!
//! Tudo o que o servidor NÃO manda vira `None`, nunca `0`: o Valkey
//! serverless da AWS devolve um `INFO` parcial, e um gráfico em zero que
//! quer dizer "não sei" mente sobre um banco de produção.

use serde::Serialize;

use super::cluster::ScanTarget;

/// Quantos argumentos de um comando lento a tela recebe, e até quantos
/// caracteres cada um. O resto é cortado: um `SET` lento carregaria o valor
/// inteiro — dado de produção que a aba não tem por que exibir.
pub const SLOW_ARGS: usize = 4;
pub const SLOW_ARG_CHARS: usize = 32;

/// Uma leitura de `INFO`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InfoSample {
    pub at_ms: i64,
    /// Identidade do processo que respondeu. Mudou entre duas leituras: o
    /// servidor reiniciou, ou outro nó respondeu atrás de um proxy — e as
    /// diferenças de contador entre as duas não querem dizer nada.
    pub run_id: Option<String>,
    /// "Redis 7.4.9" ou "Valkey 8.0.1".
    pub server: Option<String>,
    pub uptime_secs: Option<u64>,
    pub role: Option<String>,
    pub ops_per_sec: Option<f64>,
    pub used_memory: Option<u64>,
    /// `None` também quando o servidor diz `0`, que é "sem limite".
    pub maxmemory: Option<u64>,
    pub maxmemory_policy: Option<String>,
    pub connected_clients: Option<u64>,
    pub blocked_clients: Option<u64>,
    pub input_kbps: Option<f64>,
    pub output_kbps: Option<f64>,
    pub keyspace_hits: Option<u64>,
    pub keyspace_misses: Option<u64>,
    pub expired_keys: Option<u64>,
    pub evicted_keys: Option<u64>,
    pub memory_dataset: Option<u64>,
    pub memory_overhead: Option<u64>,
    pub memory_scripts: Option<u64>,
    pub fragmentation: Option<f64>,
    pub commands: Vec<CommandStat>,
    pub keyspace: Vec<DbKeys>,
    /// Quanto o `INFO` levou, ida e volta, medido daqui. Vale para qualquer
    /// servidor — inclusive o que não expõe métrica nenhuma — e é o que a
    /// pessoa sente ao usar o banco. `None` quando a amostra não veio de uma
    /// leitura (o parsing puro não sabe).
    pub read_ms: Option<u64>,
}

/// Uma linha `cmdstat_*`, com os percentis de `latency_percentiles_usec_*`
/// quando o servidor os manda (Redis 7+).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CommandStat {
    pub name: String,
    pub calls: u64,
    pub usec_per_call: f64,
    pub failed_calls: u64,
    pub rejected_calls: u64,
    pub p50_us: Option<f64>,
    pub p99_us: Option<f64>,
    pub p999_us: Option<f64>,
}

/// Uma linha `dbN:keys=…,expires=…` de `INFO keyspace`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DbKeys {
    pub db: u8,
    pub keys: u64,
    pub expires: Option<u64>,
}

/// Uma entrada de `SLOWLOG GET`, com o comando já cortado.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SlowEntry {
    pub id: u64,
    pub at_s: i64,
    pub duration_us: u64,
    pub command: Vec<String>,
    pub client: Option<String>,
    /// Endereço do primário de onde a entrada veio. Só no modo cluster;
    /// `None` (omitido na serialização) num servidor simples.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
}

/// Os campos `k=v` de uma linha como `calls=600,usec=…`.
fn campo<'a>(campos: &'a str, nome: &str) -> Option<&'a str> {
    campos.split(',').find_map(|par| {
        let (k, v) = par.split_once('=')?;
        (k == nome).then_some(v)
    })
}

/// Lê a resposta de `INFO` (qualquer seção, ou todas). Nunca falha: linha
/// que não se entende é ignorada, e o campo dela fica `None`.
pub fn parse_info(text: &str, at_ms: i64) -> InfoSample {
    let mut valores = std::collections::HashMap::new();
    let mut commands: Vec<CommandStat> = Vec::new();
    let mut percentis: Vec<(String, &str)> = Vec::new();
    let mut keyspace = Vec::new();

    for linha in text.lines() {
        let linha = linha.trim_end_matches('\r');
        if linha.is_empty() || linha.starts_with('#') {
            continue;
        }
        let Some((chave, valor)) = linha.split_once(':') else {
            continue;
        };
        if let Some(nome) = chave.strip_prefix("cmdstat_") {
            let calls = campo(valor, "calls").and_then(|v| v.parse().ok());
            let usec = campo(valor, "usec_per_call").and_then(|v| v.parse().ok());
            if let (Some(calls), Some(usec_per_call)) = (calls, usec) {
                commands.push(CommandStat {
                    name: nome.to_string(),
                    calls,
                    usec_per_call,
                    failed_calls: campo(valor, "failed_calls")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0),
                    rejected_calls: campo(valor, "rejected_calls")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0),
                    p50_us: None,
                    p99_us: None,
                    p999_us: None,
                });
            }
        } else if let Some(nome) = chave.strip_prefix("latency_percentiles_usec_") {
            percentis.push((nome.to_string(), valor));
        } else if let Some(indice) = chave.strip_prefix("db")
            && let Ok(db) = indice.parse::<u8>()
        {
            if let Some(keys) = campo(valor, "keys").and_then(|v| v.parse().ok()) {
                keyspace.push(DbKeys {
                    db,
                    keys,
                    expires: campo(valor, "expires").and_then(|v| v.parse().ok()),
                });
            }
        } else {
            valores.insert(chave, valor);
        }
    }

    for (nome, valor) in percentis {
        if let Some(cmd) = commands.iter_mut().find(|c| c.name == nome) {
            cmd.p50_us = campo(valor, "p50").and_then(|v| v.parse().ok());
            cmd.p99_us = campo(valor, "p99").and_then(|v| v.parse().ok());
            cmd.p999_us = campo(valor, "p99.9").and_then(|v| v.parse().ok());
        }
    }

    let texto = |k: &str| valores.get(k).map(|v| v.to_string());
    let inteiro = |k: &str| valores.get(k).and_then(|v| v.parse::<u64>().ok());
    let real = |k: &str| valores.get(k).and_then(|v| v.parse::<f64>().ok());

    // O Valkey manda `redis_version` também (compatibilidade), com um
    // número que não é o dele: o nome dele vem primeiro.
    let server = texto("valkey_version")
        .map(|v| format!("Valkey {v}"))
        .or_else(|| texto("redis_version").map(|v| format!("Redis {v}")));

    InfoSample {
        at_ms,
        run_id: texto("run_id"),
        server,
        uptime_secs: inteiro("uptime_in_seconds"),
        role: texto("role"),
        ops_per_sec: real("instantaneous_ops_per_sec"),
        used_memory: inteiro("used_memory"),
        maxmemory: inteiro("maxmemory").filter(|&m| m > 0),
        maxmemory_policy: texto("maxmemory_policy"),
        connected_clients: inteiro("connected_clients"),
        blocked_clients: inteiro("blocked_clients"),
        input_kbps: real("instantaneous_input_kbps"),
        output_kbps: real("instantaneous_output_kbps"),
        keyspace_hits: inteiro("keyspace_hits"),
        keyspace_misses: inteiro("keyspace_misses"),
        expired_keys: inteiro("expired_keys"),
        evicted_keys: inteiro("evicted_keys"),
        memory_dataset: inteiro("used_memory_dataset"),
        memory_overhead: inteiro("used_memory_overhead"),
        memory_scripts: inteiro("used_memory_scripts"),
        fragmentation: real("mem_fragmentation_ratio"),
        commands,
        keyspace,
        read_ms: None,
    }
}

fn como_texto(v: &redis::Value) -> Option<String> {
    match v {
        redis::Value::BulkString(b) => Some(String::from_utf8_lossy(b).into_owned()),
        redis::Value::SimpleString(s) => Some(s.clone()),
        redis::Value::VerbatimString { text, .. } => Some(text.clone()),
        redis::Value::Int(n) => Some(n.to_string()),
        _ => None,
    }
}

fn como_inteiro(v: &redis::Value) -> Option<i64> {
    match v {
        redis::Value::Int(n) => Some(*n),
        outro => como_texto(outro)?.parse().ok(),
    }
}

fn cortar(arg: &str) -> String {
    if arg.chars().count() <= SLOW_ARG_CHARS {
        return arg.to_string();
    }
    let mut curto: String = arg.chars().take(SLOW_ARG_CHARS - 1).collect();
    curto.push('…');
    curto
}

/// Lê a resposta de `SLOWLOG GET`. Entradas com 4 campos (servidores
/// antigos) ou 6 (com cliente e nome); o que não tiver a forma é ignorado.
pub fn parse_slowlog(value: &redis::Value) -> Vec<SlowEntry> {
    let redis::Value::Array(entradas) = value else {
        return Vec::new();
    };
    entradas
        .iter()
        .filter_map(|entrada| {
            let redis::Value::Array(campos) = entrada else {
                return None;
            };
            if campos.len() < 4 {
                return None;
            }
            let redis::Value::Array(args) = &campos[3] else {
                return None;
            };
            let mut command: Vec<String> = args
                .iter()
                .take(SLOW_ARGS)
                .filter_map(como_texto)
                .map(|a| cortar(&a))
                .collect();
            if args.len() > SLOW_ARGS {
                command.push("…".to_string());
            }
            Some(SlowEntry {
                id: como_inteiro(&campos[0])? as u64,
                at_s: como_inteiro(&campos[1])?,
                duration_us: como_inteiro(&campos[2])? as u64,
                command,
                client: campos.get(4).and_then(como_texto).filter(|c| !c.is_empty()),
                node: None,
            })
        })
        .collect()
}

/// Sem `INFO keyspace` (o Valkey serverless responde a seção vazia), a
/// contagem do banco aberto vem do `DBSIZE`, sem prazo de expiração — o
/// mesmo recuo do seletor de bancos (`Pool::db_sizes`), mas aqui dentro da
/// leitura de métricas: pela fachada, ele passaria pelo registro de
/// lentidão e, a 750 ms por ida e volta, encheria a aba Logs.
pub fn completar_keyspace(amostra: &mut InfoSample, db: u8, dbsize: u64) {
    if amostra.keyspace.is_empty() {
        amostra.keyspace.push(DbKeys {
            db,
            keys: dbsize,
            expires: None,
        });
    }
}

/// Funde as leituras de `INFO` de todos os primários numa só (spec §6).
/// Soma o que é volume, pega o pior caso do que é latência/fragmentação e o
/// menor `uptime_secs` (o nó que reiniciou há menos tempo). `maxmemory` só
/// soma quando todos os nós têm limite; um sem limite deixa o total sem. O `run_id` vira a
/// lista ordenada dos `run_id` dos nós: reiniciar qualquer um muda o texto, e
/// a tela descarta as taxas calculadas entre as duas leituras.
pub fn aggregate(samples: &[InfoSample]) -> InfoSample {
    let Some(first) = samples.first() else {
        return parse_info("", 0);
    };
    fn soma_u(it: impl Iterator<Item = Option<u64>>) -> Option<u64> {
        it.flatten().reduce(|a, b| a + b)
    }
    fn soma_f(it: impl Iterator<Item = Option<f64>>) -> Option<f64> {
        it.flatten().reduce(|a, b| a + b)
    }
    fn max_f(it: impl Iterator<Item = Option<f64>>) -> Option<f64> {
        it.flatten().reduce(f64::max)
    }

    let mut run_ids: Vec<&str> = samples.iter().filter_map(|s| s.run_id.as_deref()).collect();
    run_ids.sort_unstable();

    let mut commands: Vec<CommandStat> = Vec::new();
    for cmd in samples.iter().flat_map(|s| s.commands.iter()) {
        match commands.iter_mut().find(|c| c.name == cmd.name) {
            Some(acc) => {
                acc.calls += cmd.calls;
                acc.failed_calls += cmd.failed_calls;
                acc.rejected_calls += cmd.rejected_calls;
                acc.usec_per_call = acc.usec_per_call.max(cmd.usec_per_call);
                acc.p50_us = max_f([acc.p50_us, cmd.p50_us].into_iter());
                acc.p99_us = max_f([acc.p99_us, cmd.p99_us].into_iter());
                acc.p999_us = max_f([acc.p999_us, cmd.p999_us].into_iter());
            }
            None => commands.push(cmd.clone()),
        }
    }

    let mut keyspace: Vec<DbKeys> = Vec::new();
    for db in samples.iter().flat_map(|s| s.keyspace.iter()) {
        match keyspace.iter_mut().find(|d| d.db == db.db) {
            Some(acc) => {
                acc.keys += db.keys;
                acc.expires = soma_u([acc.expires, db.expires].into_iter());
            }
            None => keyspace.push(db.clone()),
        }
    }
    keyspace.sort_by_key(|d| d.db);

    InfoSample {
        at_ms: samples.iter().map(|s| s.at_ms).max().unwrap_or(first.at_ms),
        run_id: (!run_ids.is_empty()).then(|| run_ids.join(",")),
        server: first.server.clone(),
        uptime_secs: samples.iter().filter_map(|s| s.uptime_secs).min(),
        role: first.role.clone(),
        ops_per_sec: soma_f(samples.iter().map(|s| s.ops_per_sec)),
        used_memory: soma_u(samples.iter().map(|s| s.used_memory)),
        // `None` aqui é "sem limite" (o servidor disse 0) ou "não informou":
        // um nó sem limite deixa o cluster sem limite. Só soma quando TODOS
        // têm limite.
        maxmemory: samples.iter().map(|s| s.maxmemory).sum::<Option<u64>>(),
        maxmemory_policy: first.maxmemory_policy.clone(),
        connected_clients: soma_u(samples.iter().map(|s| s.connected_clients)),
        blocked_clients: soma_u(samples.iter().map(|s| s.blocked_clients)),
        input_kbps: soma_f(samples.iter().map(|s| s.input_kbps)),
        output_kbps: soma_f(samples.iter().map(|s| s.output_kbps)),
        keyspace_hits: soma_u(samples.iter().map(|s| s.keyspace_hits)),
        keyspace_misses: soma_u(samples.iter().map(|s| s.keyspace_misses)),
        expired_keys: soma_u(samples.iter().map(|s| s.expired_keys)),
        evicted_keys: soma_u(samples.iter().map(|s| s.evicted_keys)),
        memory_dataset: soma_u(samples.iter().map(|s| s.memory_dataset)),
        memory_overhead: soma_u(samples.iter().map(|s| s.memory_overhead)),
        memory_scripts: soma_u(samples.iter().map(|s| s.memory_scripts)),
        fragmentation: max_f(samples.iter().map(|s| s.fragmentation)),
        commands,
        keyspace,
        read_ms: samples.iter().filter_map(|s| s.read_ms).max(),
    }
}

/// Um erro que veio do SERVIDOR (comando desconhecido, não permitido,
/// argumento recusado) — e não da conexão. O primeiro quer dizer "este
/// servidor não faz isso"; o segundo, "não deu para perguntar".
fn recusado_pelo_servidor(err: &redis::RedisError) -> bool {
    !(err.is_io_error()
        || err.is_connection_dropped()
        || err.is_connection_refusal()
        || err.is_timeout())
}

/// Lê `INFO everything` do host, no banco padrão dele. Um servidor que
/// recuse o argumento (gerenciado, antigo) é perguntado de novo com `INFO`
/// puro — menos seções, mas alguma coisa.
pub async fn read_info(
    pool: &super::conn::Pool,
    host: &super::config::Host,
    pw: Option<&str>,
) -> Result<InfoSample, super::conn::ConnError> {
    let antes = std::time::Instant::now();
    // Cluster: um `INFO` por primário, em sequência, e a soma deles. No
    // modo simples `scan_targets` é `[Default]` e tudo segue como sempre.
    let textos: Vec<String> = pool
        .with_fresh_topology(host, host.db, pw, |mut conn| async move {
            let mut textos = Vec::new();
            for alvo in conn.scan_targets() {
                let texto = match conn
                    .query_on::<String>(&alvo, redis::cmd("INFO").arg("everything"))
                    .await
                {
                    Err(err) if recusado_pelo_servidor(&err) => {
                        conn.query_on::<String>(&alvo, &redis::cmd("INFO")).await?
                    }
                    outro => outro?,
                };
                textos.push(texto);
            }
            Ok(textos)
        })
        .await?;
    let at_ms = super::log::now_ms() as i64;
    let amostras: Vec<InfoSample> = textos.iter().map(|t| parse_info(t, at_ms)).collect();
    let mut amostra = if amostras.len() == 1 {
        amostras.into_iter().next().expect("uma amostra")
    } else {
        aggregate(&amostras)
    };
    amostra.read_ms = Some(antes.elapsed().as_millis() as u64);
    if amostra.keyspace.is_empty() {
        let dbsize: u64 = pool
            .with_retry(host, host.db, pw, |mut conn| async move {
                redis::cmd("DBSIZE").query_async(&mut conn).await
            })
            .await?;
        completar_keyspace(&mut amostra, host.db, dbsize);
    }
    Ok(amostra)
}

/// Lê os 20 últimos `SLOWLOG`. `Ok(None)` quando o servidor recusa o
/// comando — o Valkey serverless da AWS faz isso — para a tela dizer "este
/// servidor não informa" e parar de perguntar.
pub async fn read_slowlog(
    pool: &super::conn::Pool,
    host: &super::config::Host,
    pw: Option<&str>,
) -> Result<Option<Vec<SlowEntry>>, super::conn::ConnError> {
    pool.with_fresh_topology(host, host.db, pw, |mut conn| async move {
        let alvos = conn.scan_targets();
        let cluster = conn.is_cluster();
        // (posição no log do próprio nó, entrada): o `at_s` é em segundos, e
        // sem desempate um nó ocupado ocuparia os 20 lugares sozinho.
        let mut todas: Vec<(usize, SlowEntry)> = Vec::new();
        for alvo in alvos {
            let mut cmd = redis::cmd("SLOWLOG");
            cmd.arg("GET").arg(20);
            match conn.query_on::<redis::Value>(&alvo, &cmd).await {
                Ok(valor) => {
                    let mut entradas = parse_slowlog(&valor);
                    if let ScanTarget::Node(addr) = &alvo {
                        for e in &mut entradas {
                            e.node = Some(addr.to_string());
                        }
                    }
                    todas.extend(entradas.into_iter().enumerate());
                }
                Err(err) if recusado_pelo_servidor(&err) => return Ok(None),
                Err(err) => return Err(err),
            }
        }
        if cluster {
            todas.sort_by(|a, b| b.1.at_s.cmp(&a.1.at_s).then(a.0.cmp(&b.0)));
            todas.truncate(20);
        }
        Ok(Some(todas.into_iter().map(|(_, e)| e).collect()))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = "# Server\r\nredis_version:7.4.9\r\nrun_id:abc123\r\nuptime_in_seconds:10168\r\n\r\n# Clients\r\nconnected_clients:1\r\nblocked_clients:0\r\n\r\n# Memory\r\nused_memory:2109800\r\nused_memory_overhead:990072\r\nused_memory_dataset:1119728\r\nused_memory_scripts:192\r\nmaxmemory:0\r\nmaxmemory_policy:noeviction\r\nmem_fragmentation_ratio:5.34\r\n\r\n# Stats\r\ninstantaneous_ops_per_sec:0\r\ninstantaneous_input_kbps:0.00\r\ninstantaneous_output_kbps:1.50\r\nexpired_keys:1\r\nevicted_keys:0\r\nkeyspace_hits:253530\r\nkeyspace_misses:4440\r\n\r\n# Replication\r\nrole:master\r\n\r\n# Commandstats\r\ncmdstat_scan:calls=600,usec=15967,usec_per_call=26.61,rejected_calls=0,failed_calls=0\r\ncmdstat_get:calls=8904,usec=6336,usec_per_call=0.71,rejected_calls=0,failed_calls=2\r\n\r\n# Latencystats\r\nlatency_percentiles_usec_get:p50=0.001,p99=2.007,p99.9=15.039\r\n\r\n# Keyspace\r\ndb0:keys=3,expires=1,avg_ttl=0\r\n";

    #[test]
    fn parse_info_le_os_campos_do_instante() {
        let a = parse_info(INFO, 42);
        assert_eq!(a.at_ms, 42);
        assert_eq!(a.ops_per_sec, Some(0.0));
        assert_eq!(a.used_memory, Some(2_109_800));
        assert_eq!(
            a.maxmemory, None,
            "maxmemory 0 é 'sem limite', não um limite de zero"
        );
        assert_eq!(a.maxmemory_policy.as_deref(), Some("noeviction"));
        assert_eq!(a.server.as_deref(), Some("Redis 7.4.9"));
        assert_eq!(a.fragmentation, Some(5.34));
        assert_eq!(a.run_id.as_deref(), Some("abc123"));
        assert_eq!(a.role.as_deref(), Some("master"));
        assert_eq!(a.output_kbps, Some(1.5));
        assert_eq!(a.keyspace_hits, Some(253_530));
        assert_eq!(a.memory_dataset, Some(1_119_728));
        assert_eq!(a.read_ms, None, "o parsing não sabe quanto a leitura levou");
    }

    #[test]
    fn parse_info_le_comandos_e_percentis() {
        let a = parse_info(INFO, 0);
        let scan = a.commands.iter().find(|c| c.name == "scan").unwrap();
        assert_eq!(scan.calls, 600);
        assert_eq!(scan.usec_per_call, 26.61);
        assert_eq!(scan.p99_us, None);
        let get = a.commands.iter().find(|c| c.name == "get").unwrap();
        assert_eq!(get.failed_calls, 2);
        assert_eq!(get.p50_us, Some(0.001));
        assert_eq!(get.p99_us, Some(2.007));
        assert_eq!(get.p999_us, Some(15.039));
    }

    #[test]
    fn sem_keyspace_a_contagem_vem_do_dbsize() {
        let mut a = parse_info("# Server\r\nvalkey_version:8.1.0\r\n", 0);
        completar_keyspace(&mut a, 0, 7_214_267);
        assert_eq!(
            a.keyspace,
            vec![DbKeys {
                db: 0,
                keys: 7_214_267,
                expires: None
            }]
        );
    }

    #[test]
    fn com_keyspace_o_dbsize_nao_mexe() {
        let mut a = parse_info(INFO, 0);
        completar_keyspace(&mut a, 0, 999);
        assert_eq!(a.keyspace[0].keys, 3);
    }

    #[test]
    fn parse_info_le_bancos() {
        let a = parse_info(INFO, 0);
        assert_eq!(
            a.keyspace,
            vec![DbKeys {
                db: 0,
                keys: 3,
                expires: Some(1)
            }]
        );
    }

    #[test]
    fn campo_ausente_e_none_nao_zero() {
        let a = parse_info(
            "# Server\r\nredis_version:7.2.4\r\nvalkey_version:8.0.1\r\n",
            0,
        );
        assert_eq!(a.used_memory, None);
        assert_eq!(a.keyspace_hits, None);
        assert!(a.commands.is_empty());
        assert!(a.keyspace.is_empty());
        assert_eq!(a.server.as_deref(), Some("Valkey 8.0.1"));
    }

    #[test]
    fn linha_estragada_nao_derruba() {
        let a = parse_info("used_memory:abc\r\ncmdstat_x:lixo\r\ndbX:keys=1\r\n", 0);
        assert_eq!(a.used_memory, None);
    }

    fn texto(s: &str) -> redis::Value {
        redis::Value::BulkString(s.as_bytes().to_vec())
    }

    #[test]
    fn slowlog_corta_argumentos() {
        let longo = "x".repeat(100);
        let entrada = redis::Value::Array(vec![
            redis::Value::Int(7),
            redis::Value::Int(1_700_000_000),
            redis::Value::Int(42_000),
            redis::Value::Array(vec![
                texto("HSET"),
                texto("user:1"),
                texto(&longo),
                texto("a"),
                texto("b"),
                texto("c"),
            ]),
            texto("127.0.0.1:5555"),
            texto(""),
        ]);
        let lidos = parse_slowlog(&redis::Value::Array(vec![entrada]));
        assert_eq!(lidos.len(), 1);
        let e = &lidos[0];
        assert_eq!(e.id, 7);
        assert_eq!(e.at_s, 1_700_000_000);
        assert_eq!(e.duration_us, 42_000);
        assert_eq!(e.command.len(), SLOW_ARGS + 1);
        assert_eq!(e.command.last().unwrap(), "…");
        assert!(
            e.command
                .iter()
                .all(|a| a.chars().count() <= SLOW_ARG_CHARS)
        );
        assert!(e.command[2].ends_with('…'));
        assert_eq!(e.client.as_deref(), Some("127.0.0.1:5555"));
    }

    #[test]
    fn slowlog_antigo_de_quatro_campos() {
        let entrada = redis::Value::Array(vec![
            redis::Value::Int(1),
            redis::Value::Int(10),
            redis::Value::Int(5),
            redis::Value::Array(vec![texto("GET"), texto("k")]),
        ]);
        let lidos = parse_slowlog(&redis::Value::Array(vec![entrada]));
        assert_eq!(lidos[0].command, vec!["GET".to_string(), "k".to_string()]);
        assert_eq!(lidos[0].client, None);
    }

    fn amostra(ops: &str, frag: &str, uptime: u64, run_id: &str) -> InfoSample {
        parse_info(
            &format!(
                "run_id:{run_id}\r\nuptime_in_seconds:{uptime}\r\nused_memory:100\r\ninstantaneous_ops_per_sec:{ops}\r\nmem_fragmentation_ratio:{frag}\r\ndb0:keys=3,expires=1,avg_ttl=0\r\ncmdstat_get:calls=10,usec=10,usec_per_call=1.00,rejected_calls=0,failed_calls=1\r\n"
            ),
            1,
        )
    }

    #[test]
    fn aggregate_sums_counters_and_takes_worst_fragmentation() {
        let a = amostra("10", "1.2", 500, "a");
        let b = amostra("5", "3.4", 200, "b");
        let total = aggregate(&[a, b]);
        assert_eq!(total.ops_per_sec, Some(15.0));
        assert_eq!(total.used_memory, Some(200));
        assert_eq!(total.fragmentation, Some(3.4));
        assert_eq!(total.uptime_secs, Some(200));
        assert_eq!(total.keyspace[0].keys, 6);
        assert_eq!(total.keyspace[0].expires, Some(2));
        assert_eq!(total.commands[0].calls, 20);
        assert_eq!(total.commands[0].failed_calls, 2);
    }

    #[test]
    fn aggregate_run_id_changes_when_any_node_restarts() {
        let junto = aggregate(&[amostra("1", "1", 1, "b"), amostra("1", "1", 1, "a")]);
        assert_eq!(junto.run_id.as_deref(), Some("a,b"));
        let reiniciado = aggregate(&[amostra("1", "1", 1, "b"), amostra("1", "1", 1, "c")]);
        assert_ne!(junto.run_id, reiniciado.run_id);
    }

    #[test]
    fn aggregate_keeps_none_when_every_node_hides_it() {
        let a = parse_info("run_id:a\r\n", 1);
        let b = parse_info("run_id:b\r\n", 1);
        let total = aggregate(&[a, b]);
        assert_eq!(total.used_memory, None);
        assert_eq!(total.ops_per_sec, None);
        assert_eq!(total.uptime_secs, None);
        assert_eq!(total.fragmentation, None);
    }

    /// Regra decidida: um nó sem limite (`maxmemory:0`, que vira `None`)
    /// deixa o cluster sem limite; só soma quando todos têm limite.
    #[test]
    fn aggregate_maxmemory_is_unlimited_if_any_node_is() {
        let com = |n: u64| parse_info(&format!("run_id:x\r\nmaxmemory:{n}\r\n"), 1);
        let todos = aggregate(&[com(100), com(200), com(300)]);
        assert_eq!(todos.maxmemory, Some(600));
        let um_sem = aggregate(&[com(100), com(0), com(300)]);
        assert_eq!(
            um_sem.maxmemory, None,
            "um nó sem limite: cluster sem limite"
        );
    }

    #[test]
    fn aggregate_percentiles_ignore_nodes_without_them() {
        let sem = parse_info(
            "cmdstat_get:calls=1,usec=1,usec_per_call=1.00,rejected_calls=0,failed_calls=0\r\n",
            1,
        );
        let com = parse_info(
            "cmdstat_get:calls=2,usec=2,usec_per_call=3.00,rejected_calls=0,failed_calls=0\r\nlatency_percentiles_usec_get:p50=1.0,p99=9.0,p99.9=20.0\r\n",
            1,
        );
        for ordem in [[sem.clone(), com.clone()], [com, sem]] {
            let total = aggregate(&ordem);
            let get = &total.commands[0];
            assert_eq!(get.calls, 3);
            assert_eq!(get.usec_per_call, 3.0);
            assert_eq!(get.p50_us, Some(1.0));
            assert_eq!(get.p99_us, Some(9.0));
            assert_eq!(get.p999_us, Some(20.0));
        }
    }

    #[test]
    fn aggregate_uptime_uses_the_nodes_that_report_it() {
        let com = parse_info("uptime_in_seconds:500\r\n", 1);
        let sem = parse_info("run_id:b\r\n", 1);
        assert_eq!(aggregate(&[sem, com]).uptime_secs, Some(500));
    }

    #[tokio::test]
    async fn read_info_on_cluster_counts_keys_on_every_node() {
        use crate::core::test_cluster::*;
        let prefix = "metricas-ks:";
        wipe_prefix(prefix).await;
        for (i, port) in CLUSTER_PORTS.into_iter().enumerate() {
            let key = format!("{prefix}{}", key_on_port(port, &format!("ks{i}")));
            let _: () = redis::cmd("SET")
                .arg(&key)
                .arg("1")
                .query_async(&mut raw_node(port).await)
                .await
                .unwrap();
        }
        let pool = crate::core::conn::Pool::new();
        let info = read_info(&pool, &cluster_host(), None).await.unwrap();
        let db0 = info.keyspace.iter().find(|d| d.db == 0).expect("db0");
        assert!(db0.keys >= 3, "soma dos nós: {}", db0.keys);
        // Um run_id por primário.
        assert_eq!(info.run_id.unwrap().split(',').count(), 3);
        wipe_prefix(prefix).await;
    }

    /// Métricas também são varredura completa: a topologia é relida antes.
    #[tokio::test]
    async fn read_info_and_slowlog_reread_the_topology_first() {
        use crate::core::test_cluster::*;
        let pool = crate::core::conn::Pool::new();
        let mut host = cluster_host();
        host.id = "cluster-metricas-fresca".to_string();

        shrink_topology(&pool, &host).await;
        let info = read_info(&pool, &host, None).await.unwrap();
        assert_eq!(
            info.run_id.unwrap().split(',').count(),
            3,
            "um INFO por primário"
        );

        shrink_topology(&pool, &host).await;
        read_slowlog(&pool, &host, None).await.unwrap();
        assert_eq!(pool.known_shards(&host.id), Some(3));
    }

    #[tokio::test]
    async fn slowlog_on_cluster_tags_each_entry_with_its_node() {
        use crate::core::test_cluster::*;
        // Guarda a config de cada nó para restaurar mesmo se algo falhar:
        // o cluster é compartilhado pela suíte inteira.
        let mut originais = Vec::new();
        for port in CLUSTER_PORTS {
            let (_, v): (String, String) = redis::cmd("CONFIG")
                .arg("GET")
                .arg("slowlog-log-slower-than")
                .query_async(&mut raw_node(port).await)
                .await
                .unwrap();
            originais.push((port, v));
        }
        let corpo = tokio::spawn(async {
            for port in CLUSTER_PORTS {
                let _: () = redis::cmd("CONFIG")
                    .arg("SET")
                    .arg("slowlog-log-slower-than")
                    .arg(0)
                    .query_async(&mut raw_node(port).await)
                    .await
                    .unwrap();
                // Esvazia o log: o corte em 20 não pode expulsar os comandos
                // deste teste por causa do barulho de outros.
                let _: () = redis::cmd("SLOWLOG")
                    .arg("RESET")
                    .query_async(&mut raw_node(port).await)
                    .await
                    .unwrap();
            }
            let pool = crate::core::conn::Pool::new();
            let host = cluster_host();
            // Aquece o pool: a conexão inicial (PING, CLUSTER SLOTS...) também
            // vai para o log e empurraria os SET para fora do corte.
            read_slowlog(&pool, &host, None).await.unwrap();
            let mut chaves = Vec::new();
            for (i, port) in CLUSTER_PORTS.into_iter().enumerate() {
                let key = key_on_port(port, &format!("slow{i}"));
                let _: () = redis::cmd("SET")
                    .arg(&key)
                    .arg("1")
                    .query_async(&mut raw_node(port).await)
                    .await
                    .unwrap();
                chaves.push((port, key));
            }
            let entradas = read_slowlog(&pool, &host, None).await.unwrap().unwrap();
            assert!(entradas.len() <= 20);
            assert!(entradas.iter().all(|e| e.node.is_some()));
            assert!(entradas.windows(2).all(|w| w[0].at_s >= w[1].at_s));
            // Outros testes rodam no mesmo cluster e, com o limiar em 0,
            // podem empurrar um SET para fora do corte de 20 (o `at_s` é em
            // segundos, sem desempate entre nós). O que aparecer tem que
            // estar marcado com o nó certo; e algum deles tem que aparecer.
            let mut achados = 0;
            for (port, key) in chaves {
                if let Some(entrada) = entradas
                    .iter()
                    .find(|e| e.command.iter().any(|a| a == &key))
                {
                    achados += 1;
                    assert!(
                        entrada
                            .node
                            .as_deref()
                            .unwrap()
                            .ends_with(&format!(":{port}")),
                        "{:?}",
                        entrada.node
                    );
                }
            }
            assert!(achados >= 1, "nenhum SET do teste no slowlog: {entradas:?}");
        });
        let resultado = corpo.await;
        // Restaura TODOS os nós antes de falhar por qualquer coisa: parar no
        // primeiro erro deixaria os outros com o limiar em 0 para a suíte.
        let mut falhas = Vec::new();
        for (port, v) in originais {
            let restaurado: redis::RedisResult<()> = redis::cmd("CONFIG")
                .arg("SET")
                .arg("slowlog-log-slower-than")
                .arg(v)
                .query_async(&mut raw_node(port).await)
                .await;
            if let Err(err) = restaurado {
                falhas.push(format!("nó {port}: {err}"));
            }
        }
        resultado.unwrap();
        assert!(
            falhas.is_empty(),
            "restauração do slowlog falhou: {falhas:?}"
        );
    }
}
