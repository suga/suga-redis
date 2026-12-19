# Modo cluster — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** O Suga-Redis (janela e MCP) trata um host com cluster mode como um banco só, vendo todos os primários.

**Architecture:** `Pool` passa a guardar e devolver um enum `Conn { Single, Cluster }` que implementa `redis::aio::ConnectionLike`; comandos de chave seguem pelo roteamento do redis-rs. O que a biblioteca não faz (SCAN por nó, pipeline de chaves soltas, escrita sem reenvio, INFO por nó) usa a topologia lida por `CLUSTER SLOTS` e roteamento explícito por endereço. Detecção automática por `INFO cluster` na primeira conexão.

**Tech Stack:** Rust, `redis` 1.8.1 (feature `cluster-async`), tokio, Tauri 2, Svelte 5, vitest.

**Spec:** `docs/superpowers/specs/2026-12-18-modo-cluster-design.md`

## Global Constraints

- Standalone e Valkey serverless seguem **exatamente** o caminho de hoje; na dúvida da detecção, modo simples. Toda a suíte atual passa sem mudar expectativa.
- Host com `cluster_enabled:1` cuja topologia não pode ser montada → `ConnError::ClusterTopology`. **Nunca** cair para o modo simples.
- Varredura com primário que falha → erro; nunca resultado parcial como completo.
- Primários varridos **em sequência**, mesmo `COUNT` adaptativo e orçamento de tempo de servidor de hoje.
- Sem `KEYS`, `FLUSHALL`, `FLUSHDB` fora de `scripts/test-redis.sh`.
- Identificadores Rust em inglês; comentários e texto de tela em português; texto novo de tela nos três catálogos (`src/lib/idiomas/{pt-BR,en,es}.ts`).
- Nada fala com o Redis fora de `src-tauri/src/core/`.
- Nada no repo cita host, cliente ou projeto real.
- Antes de cada commit: `cd src-tauri && cargo fmt` (a CI roda `cargo fmt --check`).
- Testes de cluster rodam contra o cluster local (Task 1) em `127.0.0.1:7300-7302`; testes atuais seguem no standalone `6399`.

## Rulings do plano sobre o spec

- **`UNLINK` em massa continua um comando por lote** e deixa a biblioteca dividir por slot e somar (spec §3 pedia um `UNLINK` por nó). Motivo: o servidor recusa `UNLINK` com chaves de slots diferentes mesmo dentro de um nó (`CROSSSLOT`), então "por nó" não existe; e a semântica de `attempted` (soma dos lotes enviados, lotes na ordem da lista) não muda com a divisão interna.
- **Topologia só por `CLUSTER SLOTS`** (spec dizia `SHARDS` com recuo para `SLOTS`). `SLOTS` existe em todas as versões de Redis/Valkey e já traz primários e faixas; `SHARDS` não acrescenta nada que o app use.
- **Escrita sem reenvio usa uma `MultiplexedConnection` simples direto ao nó dono do slot** (cache por nó no `Pool`), não `route_command`: o cliente de cluster reenvia sozinho em erro de IO (`cluster_handling/async_connection/request.rs`), a conexão simples não.
- **Portas do cluster de teste: 7300–7302 (e 7400–7402 com TLS)**, não 7000–7002: no macOS a porta 7000 é do receptor AirPlay.
- **Teste de cluster com TLS usa `#insecure` só sob `cfg(test)`**: o app confia apenas nas raízes webpki, e um certificado de teste não valida nelas. O teste prova o caminho TLS do cluster (provedor `ring`, URLs `rediss://` dos nós); a validação de certificado fica fora do teste.

## Review Focus

1. Serverless (`INFO cluster` vazio) e standalone com `cluster_enabled:0`: continuam `Conn::Single`. → teste na Task 2 (`detects_standalone_as_single`, e parser com seção vazia).
2. Banco ≠ 0 num cluster: continua `ClusterSingleDb`, não `ClusterTopology`. → teste na Task 2.
3. Primário que cai no meio de `scan_trie` / `bulk::enumerate`: erro, nunca trie/enumeração parcial. → teste na Task 3.
4. Índice de valores e árvore guardados antes no modo simples: refeitos ao detectar cluster. → teste na Task 4.
5. `RPUSH` com o socket do nó derrubado: `Ambiguous`, item no máximo uma vez. → teste na Task 5.

---

### Task 1: cluster de teste local + CI + feature

**Files:**
- Modify: `src-tauri/Cargo.toml` (redis: acrescentar `"cluster-async"` às features)
- Modify: `scripts/test-redis.sh` (comandos `cluster-up`, `cluster-down`, `cluster-reset`)
- Modify: `.github/workflows/ci.yml` (raiz do repo) — passo `redis-desk/scripts/test-redis.sh cluster-up` antes do `cargo test`
- Create: `src-tauri/src/core/test_cluster.rs` (`#[cfg(test)]`, declarado em `core/mod.rs`)

**Interfaces:**
- Produces: `CLUSTER_PORTS: [u16; 3] = [7300, 7301, 7302]`; `fn cluster_host() -> Host` (addr `127.0.0.1`, port `7300`, db 0, env Dev, sem TLS); `async fn raw_node(port: u16) -> MultiplexedConnection`; `fn key_on_port(port: u16, tag: &str) -> String` (devolve um nome de chave cujo slot pertence ao nó da porta, usando hash tag e `redis::cluster_routing::get_slot`); `async fn wipe_prefix(prefix: &str)` (apaga por `SCAN MATCH` em cada nó — nunca `FLUSH*` fora do script).

- [ ] **Step 1:** `cluster-up` sobe **um** contêiner `suga-redis-cluster-test` (`redis:7-alpine`) rodando **três** `redis-server` (portas 7300–7302, `--cluster-enabled yes --cluster-announce-ip 127.0.0.1 --cluster-config-file nodes-<porta>.conf --appendonly no`), publica 7300–7302 no host, e roda `redis-cli --cluster create 127.0.0.1:7300 127.0.0.1:7301 127.0.0.1:7302 --cluster-replicas 0 --cluster-yes`; espera `cluster_state:ok`. Um contêiner só porque os nós precisam se achar em `127.0.0.1` (no macOS o IP interno do contêiner não é alcançável do host). Cria também o usuário ACL `semcluster` (senha `semcluster`, `on >semcluster ~* +@all -cluster`) em cada nó. `cluster-reset` roda `FLUSHALL` em cada nó.
- [ ] **Step 2:** Rodar `scripts/test-redis.sh cluster-up && redis-cli -p 7300 cluster info | grep cluster_state`. Expected: `cluster_state:ok`.
- [ ] **Step 3:** Teste de fumaça em `test_cluster.rs`: `key_on_port_lands_on_that_node` — para cada porta, `CLUSTER KEYSLOT` no nó devolve um slot que `CLUSTER SLOTS` atribui àquela porta.
- [ ] **Step 4:** `cd src-tauri && cargo test --lib core::test_cluster`. Expected: PASS. Depois `cargo test` inteiro: PASS (nada mudou no caminho simples).
- [ ] **Step 5:** Documentar em `docs/CONTEXTO.md` → "Como rodar": o segundo contêiner, as portas e por que um contêiner só. Commit `test(cluster): local 3-node cluster for integration tests`.

---

### Task 2: `Conn`, detecção e topologia

**Files:**
- Create: `src-tauri/src/core/cluster.rs` (topologia, parser, `Conn`)
- Modify: `src-tauri/src/core/conn.rs` (`Pool`: mapa guarda `Conn`; `connect` detecta; `get`/`with_retry`/`run_once`/`run` passam a `Conn`; `ConnError::ClusterTopology`; `drop_host` limpa também conexões por nó)
- Modify: `src-tauri/src/core/keys.rs:831,993`, `src-tauri/src/core/value.rs` (todas as funções com `conn: &mut MultiplexedConnection` → `&mut Conn`)
- Modify: `src-tauri/src/core/mod.rs`
- Test: `src-tauri/src/core/cluster.rs` (`mod tests`)

**Interfaces:**
- Produces:
  - `pub struct NodeAddr { pub host: String, pub port: u16 }` (Clone, Eq, Hash, Debug, Display `host:port`)
  - `pub struct Topology { pub primaries: Vec<NodeAddr>, slots: Vec<(u16, u16, usize)> }` com `pub fn owner_of(&self, key: &[u8]) -> Option<&NodeAddr>` e `pub fn shards(&self) -> u32`
  - `pub fn parse_cluster_slots(value: &redis::Value) -> Result<Topology, String>`
  - `pub fn cluster_enabled(info_cluster: &str) -> bool` (só `true` com a linha `cluster_enabled:1`; texto vazio → `false`)
  - `#[derive(Clone)] pub enum Conn { Single(MultiplexedConnection), Cluster { conn: ClusterConnection, topology: Arc<Topology> } }` + `impl redis::aio::ConnectionLike for Conn` (delegando)
  - `impl Conn { pub fn is_cluster(&self) -> bool; pub fn shards(&self) -> u32 /* 1 no Single */; pub fn topology(&self) -> Option<&Topology> }`
  - `ConnError::ClusterTopology { host: String, detail: String }`, mensagem: `o host "{host}" é cluster e não foi possível ver os nós: {detail}. O app não opera um cluster vendo só parte dele.`
  - `Pool::get(...) -> Result<Conn>`; `with_retry`/`run_once`: `F: Fn(Conn) -> Fut` / `FnOnce(Conn) -> Fut`
  - `Pool::topology(&self, host: &Host, pw: Option<&str>) -> Result<(bool, u32)>` (cluster?, shards) — usada nas Tasks 7 e 8.

Detecção em `Pool::connect`: abre a simples como hoje (o erro de `SELECT` ≠ 0 continua virando `ClusterSingleDb`); manda `INFO cluster` (comando recusado → simples); `cluster_enabled` verdadeiro → `CLUSTER SLOTS` pela simples, `parse_cluster_slots`, monta `ClusterClientBuilder` com o endereço cadastrado, usuário, senha, TLS e os mesmos timeouts, e `get_async_connection`. Qualquer falha nesses passos depois de `cluster_enabled` → `ClusterTopology`. Registrar no anel de log o modo (`detail: "cluster · N shards"`).

- [ ] **Step 1: Testes que falham** (`cluster.rs`)

```rust
#[test] fn cluster_enabled_reads_only_the_flag()          // "cluster_enabled:1\r\n" → true; ":0" → false; "" → false; "# Cluster\r\n" → false
#[test] fn parse_cluster_slots_lists_primaries_and_ranges() // Value forjado com 3 faixas → 3 primários; owner_of(chave com slot conhecido) correto
#[test] fn parse_cluster_slots_rejects_garbage()           // Value::Nil → Err
#[tokio::test] async fn detects_standalone_as_single()     // host 6399 → !is_cluster(), shards()==1
#[tokio::test] async fn detects_cluster()                  // cluster_host() → is_cluster(), shards()==3
#[tokio::test] async fn cluster_db_other_than_zero_is_still_single_db_error() // cluster_host() db 1 → ClusterSingleDb
#[tokio::test] async fn cluster_without_cluster_permission_is_topology_error() // usuário semcluster → ClusterTopology, nunca Ok
#[tokio::test] async fn get_and_set_reach_keys_on_every_node() // key_on_port(p) para as 3 portas: SET/GET via pool
#[tokio::test] async fn atomic_single_key_pipelines_work_on_cluster() // DEL+SET atomic numa chave do nó 7302
```

- [ ] **Step 2:** `cd src-tauri && cargo test --lib core::cluster`. Expected: FAIL (módulo não existe).
- [ ] **Step 3:** Implementar conforme Interfaces. Trocar o tipo nas assinaturas de `keys.rs` e `value.rs`; os módulos de teste que usam `MultiplexedConnection` cru (`raw_conn`) ficam como estão.
- [ ] **Step 4:** `cargo test --lib core::cluster` e depois `cargo test`. Expected: PASS em ambos (Review Focus 1 e 2 cobertos).
- [ ] **Step 5:** `cargo fmt && cargo clippy --all-targets` (só os 3 avisos conhecidos). Commit `feat(cluster): detect cluster mode and route key commands`.

---

### Task 3: varredura por nó

**Files:**
- Modify: `src-tauri/src/core/cluster.rs` (iterador de varredura)
- Modify: `src-tauri/src/core/keys.rs` (`expand_branch` ~623, `scan_trie` ~741, `scan_matching_names` ~907, `scan_all`/`scan_once` ~976–1040)
- Modify: `src-tauri/src/core/bulk.rs` (`enumerate` ~116–240)
- Test: `src-tauri/src/core/keys.rs`, `src-tauri/src/core/bulk.rs` (testes novos, sufixo `_on_cluster`)

**Interfaces:**
- Consumes: `Conn`, `Topology`, `NodeAddr` (Task 2).
- Produces:
  - `pub enum ScanTarget { Default, Node(NodeAddr) }`; `impl Conn { pub fn scan_targets(&self) -> Vec<ScanTarget> }` (`[Default]` no Single; um `Node` por primário, na ordem de `topology.primaries`)
  - `impl Conn { pub async fn query_on<T: FromRedisValue>(&mut self, target: &ScanTarget, cmd: &redis::Cmd) -> RedisResult<T>; pub async fn pipe_on(&mut self, target: &ScanTarget, pipe: &redis::Pipeline) -> RedisResult<Vec<redis::Value>> }` — `Default` = `query_async` de hoje; `Node` = `route_command` / `route_pipeline` com `SingleNodeRoutingInfo::ByAddress`. Os lotes de metadados que seguem um `SCAN` vão para o mesmo alvo.

Cada laço de `SCAN` vira: `for target in conn.scan_targets() { cursor = 0; loop { … conn.query_on(&target, SCAN …) … conn.pipe_on(&target, metadados) … } }`. `DBSIZE` de estimativa continua um comando só (a biblioteca soma nos primários). Progresso soma as chaves de todos os nós. Cancelamento e `COUNT` adaptativo como hoje, por chamada.

- [ ] **Step 1: Testes que falham**

```rust
// keys.rs — semear 1 chave por nó com key_on_port(p, "scan_<teste>")
#[tokio::test] async fn scan_all_sees_every_node_on_cluster()            // 3 nomes presentes
#[tokio::test] async fn scan_trie_sees_every_node_on_cluster()           // trie contém os 3
#[tokio::test] async fn expand_branch_sees_every_node_on_cluster()
#[tokio::test] async fn scan_matching_names_sees_every_node_on_cluster()
// bulk.rs
#[tokio::test] async fn enumerate_and_unlink_cover_every_node_on_cluster() // enumera 3; unlink_keys → deleted==3, attempted==3; EXISTS em cada nó == 0
#[tokio::test] async fn scan_fails_when_a_primary_is_unreachable()        // Topology com um primário falso (127.0.0.1:7999) injetado num Conn::Cluster de teste → scan_all Err, nunca Ok com 2 chaves
```

- [ ] **Step 2:** `cargo test --lib _on_cluster scan_fails_when`. Expected: FAIL (só as chaves do nó 7300 aparecem).
- [ ] **Step 3:** Implementar o iterador e reescrever os cinco laços.
- [ ] **Step 4:** `cargo test`. Expected: PASS, incluindo a suíte do standalone (Review Focus 3).
- [ ] **Step 5:** fmt + clippy; commit `feat(cluster): scan every primary in sequence`.

---

### Task 4: pipelines de chaves soltas, contagens e caches

**Files:**
- Modify: `src-tauri/src/core/cluster.rs` (`pipe_by_owner`)
- Modify: `src-tauri/src/core/search.rs` (~450, pipeline `TYPE`+`PTTL` dos candidatos)
- Modify: `src-tauri/src/core/conn.rs` (`db_sizes` ~377)
- Modify: `src-tauri/src/core/index.rs` (tabelas `scan_report` e `tree_cache`)
- Test: os mesmos arquivos

**Interfaces:**
- Consumes: Tasks 2–3.
- Produces:
  - `pub async fn pipe_by_owner(conn: &mut Conn, keys: &[String], per_key: impl Fn(&mut redis::Pipeline, &str)) -> RedisResult<Vec<redis::Value>>` — no Single, um pipeline só; no Cluster, agrupa por `topology.owner_of`, um `pipe_on(Node)` por nó, remonta **na ordem de `keys`** (cada chave contribui com o mesmo número de comandos).
  - `scan_report` e `tree_cache` ganham coluna `shards INTEGER NOT NULL DEFAULT 1` (migração com `ALTER TABLE … ADD COLUMN` guardada por `PRAGMA table_info`); gravadas com `conn.shards()`. Ao ler, linha com `shards` diferente do `Conn` atual = inexistente (índice `NEVER_SCANNED`, árvore refeita).
  - `db_sizes` no cluster: só `DBSIZE` (somado), devolve `[(0, total)]` se `total > 0`.

- [ ] **Step 1: Testes que falham**

```rust
#[tokio::test] async fn search_by_value_finds_keys_on_every_node_on_cluster() // índice + candidatos nos 3 nós → 3 hits com kind e ttl
#[test]        fn pipe_by_owner_keeps_the_input_order()                       // agrupar/remontar puro: separar a parte pura numa fn testável sem Redis
#[tokio::test] async fn db_sizes_sums_every_node_on_cluster()                  // 3 chaves (1 por nó) → [(0, n>=3)]
#[tokio::test] async fn index_scanned_as_single_is_stale_once_cluster()       // grava scan_report/tree_cache com shards=1 para o host de cluster → leitura trata como nunca varrido
```

- [ ] **Step 2:** `cargo test --lib on_cluster pipe_by_owner index_scanned_as_single`. Expected: FAIL.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** `cargo test`. Expected: PASS (Review Focus 4).
- [ ] **Step 5:** fmt + clippy; commit `feat(cluster): loose-key pipelines, counts and stale caches`.

---

### Task 5: escrita sem reenvio no cluster

**Files:**
- Modify: `src-tauri/src/core/conn.rs` (`run_once` ~320; cache `node_connections: Mutex<HashMap<(String, NodeAddr), MultiplexedConnection>>`; `ConnError::ClusterMoved`)
- Test: `src-tauri/src/core/conn.rs` / `src-tauri/src/core/value.rs`

**Interfaces:**
- Consumes: `Topology::owner_of`, `NodeAddr` (Task 2).
- Produces: `ConnError::ClusterMoved { host: String }`, mensagem `a topologia do cluster "{host}" mudou durante a operação. Tente de novo em instantes.`; `Pool::run_once` com o mesmo contrato de hoje no Single.

No Cluster, `run_once` (que recebe `key`) acha o dono do slot, pega/abre uma `MultiplexedConnection` simples para aquele nó (mesmo usuário, senha, TLS, timeouts; db 0) e roda a operação **nela**, embrulhada como `Conn::Single`. Erro de conexão → derruba conexões do host (incluindo as de nó) e devolve `Ambiguous`, como hoje. Resposta `MOVED` (`ErrorKind::Moved`) → relê `CLUSTER SLOTS`, troca a topologia do `Conn` cacheado e tenta **uma** vez no novo dono; `ASK` ou segundo `MOVED` → `ClusterMoved`.

- [ ] **Step 1: Testes que falham**

```rust
#[tokio::test] async fn run_once_on_cluster_goes_to_the_slot_owner()           // RPUSH em key_on_port(7302) via run_once → LLEN no nó 7302 == 1
#[tokio::test] async fn run_once_on_cluster_is_ambiguous_after_socket_death()  // abrir; CLIENT KILL ID da conexão de nó (como o teste de run_once atual, conn.rs ~940); RPUSH → Err(Ambiguous); LLEN <= 1
#[tokio::test] async fn run_once_retries_once_after_moved()                    // topologia forjada apontando a chave para o nó errado → aplica uma vez no dono certo; LLEN == 1
```

- [ ] **Step 2:** `cargo test --lib run_once_`. Expected: FAIL.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** `cargo test`. Expected: PASS (Review Focus 5).
- [ ] **Step 5:** fmt + clippy; commit `feat(cluster): non-retryable writes go straight to the slot owner`.

---

### Task 6: métricas agregadas

**Files:**
- Modify: `src-tauri/src/core/metrics.rs` (`read_info` ~283, `read_slowlog` ~319; nova fn pura de agregação)
- Test: `src-tauri/src/core/metrics.rs`

**Interfaces:**
- Consumes: `Conn::scan_targets`, `query_on` (Task 3).
- Produces: `pub fn aggregate(samples: &[InfoSample]) -> InfoSample`; `SlowEntry` ganha `pub node: Option<String>` (`None` no Single; serializa omitido quando `None`). Regras (spec §6): soma em ops/s, memória usada, `maxmemory`, clientes conectados e bloqueados, kbps, hits, misses, expiradas, despejadas, `memory_dataset/overhead/scripts`, chamadas e falhas por comando, keyspace por banco; **máximo** em `fragmentation`, `usec_per_call` e percentis por comando; **mínimo** em `uptime_secs`; `run_id` = `run_id` dos nós ordenados e unidos por `,`; `server`/`role` do primeiro; campo `None` em todos → `None`. `read_info` no Cluster lê `INFO everything` de cada primário **em sequência** e agrega; o recuo de `DBSIZE` do modo limitado continua. `read_slowlog` no Cluster junta os N `SLOWLOG GET 20`, ordena por `at_s` decrescente, corta em 20, `node` = endereço.

- [ ] **Step 1: Testes que falham**

```rust
#[test] fn aggregate_sums_counters_and_takes_worst_fragmentation()  // 2 amostras: ops 10+5=15, fragmentation max(1.2, 3.4)=3.4, uptime min
#[test] fn aggregate_run_id_changes_when_any_node_restarts()       // ["b","a"] → "a,b"; trocar um → diferente
#[test] fn aggregate_keeps_none_when_every_node_hides_it()          // used_memory None em todos → None
#[tokio::test] async fn read_info_on_cluster_counts_keys_on_every_node() // keyspace db0 soma ≥ 3 chaves semeadas
#[tokio::test] async fn slowlog_on_cluster_tags_each_entry_with_its_node() // CONFIG SET slowlog-log-slower-than 0 nos 3, um comando em cada; entries com node Some e ≤ 20; restaurar a config no fim
```

- [ ] **Step 2:** `cargo test --lib core::metrics`. Expected: FAIL.
- [ ] **Step 3:** Implementar. Espelhar `node?: string` no tipo de slowlog em `src/lib/api.ts`.
- [ ] **Step 4:** `cargo test && npm test`. Expected: PASS.
- [ ] **Step 5:** fmt + clippy; commit `feat(cluster): aggregated metrics across primaries`.

---

### Task 7: erros, comando de topologia e tela

**Files:**
- Modify: `src-tauri/src/core/conn.rs` (`ConnError::ClusterNodeUnreachable`, `ConnError::CrossSlot`; `classify`)
- Modify: `src-tauri/src/commands.rs` (~137 códigos estáveis; novo `topology` + `cmd_topology`)
- Modify: `src-tauri/src/lib.rs` (registrar `cmd_topology`)
- Modify: `src/lib/api.ts` (union `ApiError.kind`; `topology(hostId)`)
- Modify: `src/lib/EnvBand.svelte`, `src/routes/+page.svelte` (passar a topologia)
- Modify: `src/lib/idiomas/{pt-BR,en,es}.ts`
- Test: `src-tauri/src/core/conn.rs`, `src/lib/__tests__/env-band-cluster.test.ts`

**Interfaces:**
- Consumes: `Pool::topology` (Task 2), `ConnError::ClusterTopology` (Task 2), `ConnError::ClusterMoved` (Task 5).
- Produces:
  - `ConnError::ClusterNodeUnreachable { host: String, node: String }`, mensagem `conectou ao cluster "{host}", mas não ao nó {node}. O cluster entrega o endereço interno de cada nó, e esta máquina precisa alcançar todos eles (VPN/rede), não só o endpoint.` — `classify` a usa para erro de IO numa operação roteada a um `NodeAddr` (passar o nó por contexto) e para falha de conexão do `ClusterClient` a um nó anunciado.
  - `ConnError::CrossSlot`, mensagem `o app montou um comando com chaves de slots diferentes no cluster — isso é um defeito do Suga-Redis, não do banco.` — `classify` a usa para `ServerErrorKind::CrossSlot`/`ErrorKind::CrossSlot`.
  - Códigos: `"cluster_topology"`, `"cluster_node_unreachable"`, `"cluster_moved"`, `"cross_slot"`.
  - `#[derive(Serialize)] pub struct TopologyInfo { pub cluster: bool, pub shards: u32 }`; `commands::topology(state, host_id) -> Result<TopologyInfo>`; TS `topology(hostId: string): Promise<{ cluster: boolean; shards: number }>`.
  - `EnvBand` ganha prop opcional `topologia?: { cluster: boolean; shards: number } | null`; quando `cluster`, mostra ao lado do endereço o texto `t("cluster.rotulo", { shards })` em minúsculas e cor `--muted` (caixa alta é só do ambiente). Catálogos: pt-BR `"cluster · {shards} shards"`, en `"cluster · {shards} shards"`, es `"clúster · {shards} shards"`. `+page.svelte` pede `topology` depois de um `connect` bem-sucedido e zera ao trocar de host.

- [ ] **Step 1: Testes que falham**

```rust
#[test] fn classify_maps_crossslot_to_cross_slot()       // RedisError de CROSSSLOT forjado → ConnError::CrossSlot
#[test] fn every_new_conn_error_has_a_stable_code()        // os 4 códigos acima em commands.rs
#[tokio::test] async fn unreachable_announced_node_names_the_node() // topologia com primário 127.0.0.1:7999 → ClusterNodeUnreachable{ node: "127.0.0.1:7999" }
```
```ts
test("faixa mostra 'cluster · 3 shards' quando o host é cluster", ...)
test("faixa não mostra nada de cluster num host simples", ...)
```

- [ ] **Step 2:** `cd src-tauri && cargo test --lib classify_ every_new_conn_error unreachable_announced && cd .. && npx vitest run src/lib/__tests__/env-band-cluster.test.ts`. Expected: FAIL.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** `cd src-tauri && cargo test && cd .. && npm test && npm run check`. Expected: PASS.
- [ ] **Step 5:** fmt + clippy; commit `feat(cluster): clear errors and cluster label in the header`.

---

### Task 8: MCP, TLS e documentação

**Files:**
- Modify: `src-tauri/src/mcp/tools.rs` (`DatabasesResult` ~152, `list_databases` ~274, `instructions` ~628)
- Modify: `src-tauri/src/core/conn.rs` (`build_url`: `#[cfg(test)]` override que acrescenta `#insecure`)
- Modify: `scripts/test-redis.sh` (`cluster-tls-up`: segundo cluster 7400–7402 com `tls-port`, `tls-cluster yes`, certificado autoassinado gerado com `openssl` no próprio script, SAN `IP:127.0.0.1`)
- Modify: `docs/CONTEXTO.md` (Arquitetura: `cluster.rs`; Fatos que custaram caro: SCAN por nó, IPs anunciados, um contêiner só, "na dúvida, simples" junto do bloco do serverless; tabela de bancos: o cluster usa só o db 0, prefixo de chave por teste), `docs/mcp-setup.md` (campos novos)
- Test: `src-tauri/src/mcp/tools.rs`, `src-tauri/src/core/cluster.rs`

**Interfaces:**
- Consumes: `Pool::topology` (Task 2), tudo de varredura (Task 3).
- Produces: `DatabasesResult { databases, cluster: bool, shards: u32 }` (shards = 1 no simples — **ruling**: o spec dizia 0; 1 é o número verdadeiro de shards de um nó só e evita a LLM ler "0 shards"). Parágrafo nas `instructions`: `Um host em cluster (list_databases devolve cluster: true) tem só o banco 0; contagens, buscas e resumos já cobrem todos os shards. Erro de nó inalcançável é de rede desta máquina, não do banco.`

- [ ] **Step 1: Testes que falham**

```rust
#[tokio::test] async fn list_databases_reports_cluster_and_shards()   // cluster_host() → cluster: true, shards: 3; host 6399 → false, 1
#[tokio::test] async fn count_keys_counts_every_node_on_cluster()      // 1 chave por nó com prefixo próprio → 3
#[test]        fn instructions_explain_cluster_mode()                  // instructions contém "cluster: true" e "banco 0"
#[tokio::test] async fn tls_cluster_connects()                         // ignora (return) se 7400 não estiver no ar; senão host tls=true na 7400 → is_cluster, SET/GET numa chave de cada nó
```

- [ ] **Step 2:** `cargo test --lib list_databases_reports count_keys_counts_every instructions_explain tls_cluster`. Expected: FAIL.
- [ ] **Step 3:** Implementar; CI sobe também `cluster-tls-up`.
- [ ] **Step 4:** Suíte inteira: `cd src-tauri && cargo test && cargo clippy --all-targets && cargo fmt --check && cd .. && npm test && npm run check`. Expected: tudo PASS; clippy só com os 3 avisos conhecidos.
- [ ] **Step 5:** Commit `feat(cluster): MCP reports cluster topology; TLS cluster test; docs`.
