// Apoio aos testes de integração contra o cluster local de três primários
// (`scripts/test-redis.sh cluster-up`, portas 7300–7302). Só existe em teste.
use redis::aio::MultiplexedConnection;

use super::config::{Env, Host};

/// Portas dos três primários do cluster de teste, na ordem em que o
/// `redis-cli --cluster create` os recebe (e, portanto, na ordem dos slots).
pub const CLUSTER_PORTS: [u16; 3] = [7300, 7301, 7302];

/// Total de slots de um cluster Redis.
const SLOTS: u16 = 16384;

/// Host que aponta para o primeiro nó do cluster de teste.
pub fn cluster_host() -> Host {
    Host {
        id: "cluster-test-host".to_string(),
        name: "Cluster de teste".to_string(),
        addr: "127.0.0.1".to_string(),
        port: CLUSTER_PORTS[0],
        db: 0,
        username: None,
        tls: false,
        env: Env::Dev,
    }
}

/// Conexão direta (sem roteamento de cluster) a um único nó.
pub async fn raw_node(port: u16) -> MultiplexedConnection {
    redis::Client::open(format!("redis://127.0.0.1:{port}"))
        .expect("url do nó de teste")
        .get_multiplexed_async_connection()
        .await
        .expect("nó do cluster de teste no ar (rode scripts/test-redis.sh cluster-up)")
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

/// Slot de uma chave, respeitando a hash tag `{...}`.
fn slot_of(key: &str) -> u16 {
    let bytes = key.as_bytes();
    let hashed = bytes
        .iter()
        .position(|&b| b == b'{')
        .and_then(|open| {
            let rest = &bytes[open + 1..];
            rest.iter()
                .position(|&b| b == b'}')
                .filter(|&len| len > 0)
                .map(|len| &rest[..len])
        })
        .unwrap_or(bytes);
    crc16(hashed) % SLOTS
}

/// Faixa de slots que o `--cluster create` entrega ao nó da posição `index`
/// com três primários: 0–5460, 5461–10922 e 10923–16383.
fn slot_range(index: usize) -> std::ops::RangeInclusive<u16> {
    const RANGES: [(u16, u16); 3] = [(0, 5460), (5461, 10922), (10923, 16383)];
    let (start, end) = RANGES[index];
    start..=end
}

/// Nome de chave cujo slot pertence ao nó da porta informada. O sufixo
/// `tag` entra como hash tag, então o mesmo `tag` dá sempre a mesma chave.
pub fn key_on_port(port: u16, tag: &str) -> String {
    let index = CLUSTER_PORTS
        .iter()
        .position(|&p| p == port)
        .expect("porta do cluster de teste");
    let range = slot_range(index);
    (0u32..)
        .map(|n| format!("{{{tag}-{n}}}:k"))
        .find(|key| range.contains(&slot_of(key)))
        .expect("alguma chave cai no intervalo")
}

/// Apaga as chaves com o prefixo, por `SCAN MATCH` em cada nó. Nunca
/// `FLUSH*` aqui: limpeza total só no script de teste.
pub async fn wipe_prefix(prefix: &str) {
    for port in CLUSTER_PORTS {
        let mut conn = raw_node(port).await;
        let mut cursor: u64 = 0;
        loop {
            let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg(format!("{prefix}*"))
                .arg("COUNT")
                .arg(500)
                .query_async(&mut conn)
                .await
                .expect("SCAN no nó de teste");
            // Um DEL por chave: um DEL com várias chaves de slots diferentes
            // dá CROSSSLOT mesmo falando direto com o nó dono.
            for key in &keys {
                let _: () = redis::cmd("DEL")
                    .arg(key)
                    .query_async(&mut conn)
                    .await
                    .expect("DEL no nó de teste");
            }
            if next == 0 {
                break;
            }
            cursor = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn key_on_port_lands_on_that_node() {
        for port in CLUSTER_PORTS {
            let key = key_on_port(port, "fumaca");
            let mut conn = raw_node(port).await;

            // O servidor é a fonte da verdade do slot (confere o CRC local)...
            let slot: u16 = redis::cmd("CLUSTER")
                .arg("KEYSLOT")
                .arg(&key)
                .query_async(&mut conn)
                .await
                .unwrap();
            assert_eq!(slot, slot_of(&key), "crc16 local diverge do servidor");

            // ...e CLUSTER SLOTS diz de quem é esse slot.
            let slots: Vec<redis::Value> = redis::cmd("CLUSTER")
                .arg("SLOTS")
                .query_async(&mut conn)
                .await
                .unwrap();
            let owner = slots
                .iter()
                .find_map(|entry| {
                    let redis::Value::Array(parts) = entry else {
                        return None;
                    };
                    let start: u16 = redis::from_redis_value(parts[0].clone()).ok()?;
                    let end: u16 = redis::from_redis_value(parts[1].clone()).ok()?;
                    if !(start..=end).contains(&slot) {
                        return None;
                    }
                    let redis::Value::Array(master) = &parts[2] else {
                        return None;
                    };
                    let p: u16 = redis::from_redis_value(master[1].clone()).ok()?;
                    Some(p)
                })
                .expect("slot atribuído a algum nó");
            assert_eq!(owner, port);
        }
    }

    #[tokio::test]
    async fn slot_range_matches_cluster_slots_for_every_port() {
        let mut conn = raw_node(CLUSTER_PORTS[0]).await;
        let slots: Vec<redis::Value> = redis::cmd("CLUSTER")
            .arg("SLOTS")
            .query_async(&mut conn)
            .await
            .unwrap();
        for (index, port) in CLUSTER_PORTS.into_iter().enumerate() {
            let real: Vec<(u16, u16)> = slots
                .iter()
                .filter_map(|entry| {
                    let redis::Value::Array(parts) = entry else {
                        return None;
                    };
                    let redis::Value::Array(master) = &parts[2] else {
                        return None;
                    };
                    let p: u16 = redis::from_redis_value(master[1].clone()).ok()?;
                    (p == port).then(|| {
                        (
                            redis::from_redis_value(parts[0].clone()).unwrap(),
                            redis::from_redis_value(parts[1].clone()).unwrap(),
                        )
                    })
                })
                .collect();
            let range = slot_range(index);
            assert_eq!(real, vec![(*range.start(), *range.end())], "porta {port}");
        }
    }

    #[tokio::test]
    async fn wipe_prefix_clears_keys_in_different_slots_of_one_node() {
        let prefix = "wipetest:";
        let a = format!("{prefix}{}", key_on_port(CLUSTER_PORTS[0], "wipe-a"));
        let b = format!("{prefix}{}", key_on_port(CLUSTER_PORTS[0], "wipe-b"));
        assert_ne!(slot_of(&a), slot_of(&b));
        for (port, key) in [(CLUSTER_PORTS[0], &a), (CLUSTER_PORTS[0], &b)] {
            let mut conn = raw_node(port).await;
            let _: () = redis::cmd("SET")
                .arg(key)
                .arg("1")
                .query_async(&mut conn)
                .await
                .unwrap();
        }
        wipe_prefix(prefix).await;
        for (port, key) in [(CLUSTER_PORTS[0], &a), (CLUSTER_PORTS[0], &b)] {
            let mut conn = raw_node(port).await;
            let exists: bool = redis::cmd("EXISTS")
                .arg(key)
                .query_async(&mut conn)
                .await
                .unwrap();
            assert!(!exists, "{key} sobreviveu ao wipe_prefix");
        }
    }
}
