//! Spec §10: um primário que para de responder DE VERDADE no meio de uma
//! varredura do cluster.
//!
//! Teste de integração (binário próprio) e não unitário: `CLIENT PAUSE ...
//! ALL` trava o nó para TODOS os clientes, e os testes unitários rodam em
//! paralelo contra o mesmo cluster. O `cargo test` roda este binário depois
//! dos testes da biblioteca, então a pausa não atrapalha ninguém.
//!
//! Precisa do cluster de teste no ar (`scripts/test-redis.sh cluster-up`).

use std::time::{Duration, Instant};

use suga_redis_lib::core::cluster::key_slot;
use suga_redis_lib::core::config::{Env, Host};
use suga_redis_lib::core::conn::{ConnError, Pool};
use suga_redis_lib::core::keys::scan_all;

/// Portas dos primários e as faixas que o `--cluster create` lhes dá. Cópia
/// de `CLUSTER_PORTS` + `RANGES` de `src/core/test_cluster.rs` (que é
/// `cfg(test)` da biblioteca e não chega a um teste de integração): mudou
/// lá, muda aqui.
const NODES: [(u16, u16, u16); 3] = [(7300, 0, 5460), (7301, 5461, 10922), (7302, 10923, 16383)];

const PAUSA_MS: u64 = 3000;

fn host() -> Host {
    Host {
        id: "cluster-integracao-pausa".to_string(),
        name: "Cluster de teste".to_string(),
        addr: "127.0.0.1".to_string(),
        port: NODES[0].0,
        db: 0,
        username: None,
        tls: false,
        env: Env::Dev,
    }
}

/// Uma chave cujo slot cai na faixa do nó.
fn key_on(start: u16, end: u16) -> String {
    (0u32..)
        .map(|n| format!("t9pausa:{{p-{n}}}:k"))
        .find(|key| (start..=end).contains(&key_slot(key.as_bytes())))
        .expect("alguma chave cai na faixa")
}

#[tokio::test]
async fn a_primary_that_stops_mid_scan_fails_the_scan() {
    let host = host();
    let pool = Pool::with_timeouts(Duration::from_millis(200), Duration::from_millis(200));
    // Conecta antes da pausa: a falha tem de vir no meio da varredura, não
    // na abertura.
    let mut conn = pool
        .get(&host, 0, None)
        .await
        .expect("cluster de teste no ar");
    let keys: Vec<String> = NODES.iter().map(|&(_, s, e)| key_on(s, e)).collect();
    for key in &keys {
        let _: () = redis::cmd("SET")
            .arg(key)
            .arg("v")
            .query_async(&mut conn)
            .await
            .unwrap();
    }

    // Pausa o ÚLTIMO primário: os dois primeiros já foram varridos quando a
    // varredura chega nele.
    let ultimo = NODES[2].0;
    let mut node = redis::Client::open(format!("redis://127.0.0.1:{ultimo}"))
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    let _: () = redis::cmd("CLIENT")
        .arg("PAUSE")
        .arg(PAUSA_MS)
        .arg("ALL")
        .query_async(&mut node)
        .await
        .unwrap();
    let pausou = Instant::now();

    let resultado = scan_all(&pool, &host, None, 0).await;
    let levou = pausou.elapsed();

    // Espera a pausa acabar antes de limpar e sair.
    tokio::time::sleep(Duration::from_millis(PAUSA_MS + 100).saturating_sub(levou)).await;
    let limpo = Pool::new();
    let mut conn = limpo.get(&host, 0, None).await.unwrap();
    for key in &keys {
        let _: i64 = redis::cmd("DEL")
            .arg(key)
            .query_async(&mut conn)
            .await
            .unwrap();
    }

    assert!(
        levou < Duration::from_millis(PAUSA_MS),
        "o erro tinha de vir antes da pausa acabar ({levou:?})"
    );
    match resultado {
        Err(ConnError::ClusterNodeUnreachable { node, .. }) => {
            assert_eq!(node, format!("127.0.0.1:{ultimo}"));
        }
        Err(other) => panic!("esperava ClusterNodeUnreachable, veio {other:?}"),
        Ok(parcial) => panic!(
            "varredura com um primário parado não pode dar resultado: {} chaves",
            parcial.len()
        ),
    }
}
