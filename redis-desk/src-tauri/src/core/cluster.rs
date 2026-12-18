//! Modo cluster: o que o app precisa saber sobre um Redis Cluster além do
//! que o cliente de cluster do redis-rs já resolve sozinho — a topologia
//! (quais primários existem e de quem é cada slot) e a `Conn`, que é o que o
//! `Pool` entrega: uma conexão simples, como sempre foi, ou a de cluster.

use std::fmt;
use std::sync::Arc;

use redis::aio::{ConnectionLike, MultiplexedConnection};
use redis::cluster_async::ClusterConnection;
use redis::cluster_routing::{RoutingInfo, SingleNodeRoutingInfo};
use redis::{Cmd, FromRedisValue, Pipeline, RedisFuture, RedisResult, Value};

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
#[derive(Clone, Debug)]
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
/// Endereço anunciado vazio ou `?` quer dizer, pelo protocolo, "o mesmo
/// endereço pelo qual você me perguntou": vira `asked_host`, o host que o app
/// usou para conectar. Rotear para `""` ou `?` seria inalcançável.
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
        let host = primary.first().and_then(text_of).ok_or_else(malformed)?;
        let host = if host.is_empty() || host == "?" {
            asked_host.to_string()
        } else {
            host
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
                let value = conn.route_command(cmd.clone(), routing).await?;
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
            (ScanTarget::Node(addr), Conn::Cluster { conn, .. }) => {
                conn.route_pipeline(pipe.clone(), 0, count, ScanTarget::routing(addr))
                    .await
            }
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
        Ok(redis::from_redis_value(Value::Array(values))?)
    }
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

    #[test]
    fn parse_cluster_slots_replaces_empty_or_unknown_endpoint_with_asked_host() {
        let anuncia = |endpoint: &str, start: i64, end: i64, port: i64| {
            Value::Array(vec![
                Value::Int(start),
                Value::Int(end),
                Value::Array(vec![bulk(endpoint), Value::Int(port), bulk("id")]),
            ])
        };
        let value = Value::Array(vec![
            anuncia("", 0, 5460, 7300),
            anuncia("?", 5461, 10922, 7301),
            anuncia("10.0.0.9", 10923, 16383, 7302),
        ]);
        let topology = parse_cluster_slots(&value, "redis.exemplo").unwrap();
        let enderecos: Vec<String> = topology.primaries.iter().map(|n| n.to_string()).collect();
        assert_eq!(
            enderecos,
            ["redis.exemplo:7300", "redis.exemplo:7301", "10.0.0.9:7302"]
        );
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
}
