# Aba de métricas — plano de implementação

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Uma aba "Métricas" que lê `INFO`/`SLOWLOG` do host aberto e mostra números do instante, séries de 15 min, comandos, memória, bancos e lentos.

**Architecture:** O Rust lê e faz o parsing (`core/metrics.rs`, puro + leitura), a fachada expõe dois comandos e anota no log só mudanças de estado. A tela pergunta a cada 2 s com a aba e a janela visíveis, deriva taxas entre leituras (`metricas.ts`, puro) e desenha em SVG próprio (`Grafico.svelte`).

**Tech Stack:** Rust (redis-rs, serde), Tauri 2, Svelte 5, Vitest + Testing Library.

**Spec:** `redis-desk/docs/superpowers/specs/2026-12-11-aba-de-metricas-design.md`

## Global Constraints

- Comandos ao servidor: só `INFO`, `SLOWLOG GET` e (recuo) `DBSIZE` via `listDbs` existente. Nunca `KEYS`/`FLUSHALL`/`FLUSHDB`/`CONFIG`/`CLIENT`.
- Nenhuma dependência nova no front nem no Rust.
- Coleta a cada **2000 ms**; `SLOWLOG` e recuo de `DBSIZE` a cada **10000 ms**; série de **450** pontos por host; "instável" = descarte em **mais da metade das últimas 20** leituras.
- Fragmentação: aviso acima de **1,5**. Despejo: aviso quando a taxa > 0.
- Textos nos três idiomas (`pt-BR`, `en`, `es`) pelo `t()`. Sem caixa alta, sem `--prod`.
- Cores pelos tokens de `src/app.css`: traço principal `--action`, secundário `--text-dim`, grade `--rule`, fundo `--panel-dark`. Avisos (despejo, fragmentação) em `--action` com o texto em `--text`. **Nunca** `--prod`, `--homolog`, `--dev` — são do ambiente.
- Testes Rust usam o Redis de teste em `127.0.0.1:6399` (`./scripts/test-redis.sh up`); `INFO` não precisa de banco próprio.
- Antes de cada commit Rust: `cargo fmt` (a CI tem `cargo fmt --check`).

## Review Focus

1. Servidor que não manda um campo (serverless): o cartão diz "este servidor não informa", nunca 0. → Task 1 (parse devolve `None`) e Task 5 (render).
2. Duas leituras de processos diferentes (`run_id` muda) ou contador que desce: sem ponto, nunca taxa negativa. → Task 3.
3. Janela minimizada: nenhuma leitura enquanto `document.visibilityState === "hidden"`. → Task 5.
4. Host travado: nunca duas leituras em voo para o mesmo host. → Task 5.
5. `SLOWLOG` recusado: bloco diz "não informa" e a aba para de pedir àquele host. → Task 2 (`None`) e Task 5.

---

### Task 1: Parsing de `INFO` e `SLOWLOG` (Rust, puro)

**Files:**
- Create: `redis-desk/src-tauri/src/core/metrics.rs`
- Modify: `redis-desk/src-tauri/src/core/mod.rs` (declarar `pub mod metrics;`)

**Interfaces:**
- Produces (todos `#[derive(Debug, Clone, PartialEq, Serialize)]`):
  - `pub struct InfoSample { at_ms: i64, run_id: Option<String>, server: Option<String> /* "Redis 7.4.9" | "Valkey 8.0.1" */, uptime_secs: Option<u64>, role: Option<String>, ops_per_sec: Option<f64>, used_memory: Option<u64>, maxmemory: Option<u64> /* 0 vira None */, maxmemory_policy: Option<String>, connected_clients: Option<u64>, blocked_clients: Option<u64>, input_kbps: Option<f64>, output_kbps: Option<f64>, keyspace_hits: Option<u64>, keyspace_misses: Option<u64>, expired_keys: Option<u64>, evicted_keys: Option<u64>, memory_dataset: Option<u64>, memory_overhead: Option<u64>, memory_scripts: Option<u64>, fragmentation: Option<f64>, commands: Vec<CommandStat>, keyspace: Vec<DbKeys> }`
  - `pub struct CommandStat { name: String, calls: u64, usec_per_call: f64, failed_calls: u64, rejected_calls: u64, p50_us: Option<f64>, p99_us: Option<f64>, p999_us: Option<f64> }`
  - `pub struct DbKeys { db: u8, keys: u64, expires: Option<u64> }`
  - `pub struct SlowEntry { id: u64, at_s: i64, duration_us: u64, command: Vec<String>, client: Option<String> }`
  - `pub fn parse_info(text: &str, at_ms: i64) -> InfoSample`
  - `pub fn parse_slowlog(value: &redis::Value) -> Vec<SlowEntry>`
  - `pub const SLOW_ARGS: usize = 4; pub const SLOW_ARG_CHARS: usize = 32;`

- [ ] **Step 1: Write failing tests** em `metrics.rs` (`#[cfg(test)]`), com uma string fixa de `INFO` copiada do Redis de teste (campos listados no spec):
  - `parse_info_le_os_campos_do_instante`: `ops_per_sec == Some(0.0)`, `used_memory == Some(2109800)`, `maxmemory == None` (veio `0`), `maxmemory_policy == Some("noeviction")`, `server == Some("Redis 7.4.9")`, `fragmentation == Some(5.34)`.
  - `parse_info_le_comandos_e_percentis`: `cmdstat_scan:calls=600,usec=15967,usec_per_call=26.61,rejected_calls=0,failed_calls=0` → `CommandStat { name: "scan", calls: 600, usec_per_call: 26.61, .. }`; `latency_percentiles_usec_get:p50=0.001,p99=2.007,p99.9=15.039` preenche `p99_us == Some(2.007)` do `get`.
  - `parse_info_le_bancos`: `db0:keys=3,expires=1,avg_ttl=0` → `DbKeys { db: 0, keys: 3, expires: Some(1) }`.
  - `campo_ausente_e_none_nao_zero`: `parse_info("# Server\r\nvalkey_version:8.0.1\r\n", 0)` → `used_memory == None`, `keyspace_hits == None`, `commands` vazio, `server == Some("Valkey 8.0.1")`.
  - `linha_estragada_nao_derruba`: `"used_memory:abc"` → `used_memory == None`, sem pânico.
  - `slowlog_corta_argumentos`: um `Value::Array` de uma entrada com 6 argumentos, um deles com 100 caracteres → `command.len() == SLOW_ARGS + 1` (o último é `"…"`), cada argumento com no máximo `SLOW_ARG_CHARS` caracteres (`…` no fim quando cortado); `client` vem do 5º campo (`"127.0.0.1:5555"`) quando presente.
- [ ] **Step 2:** `cd redis-desk/src-tauri && cargo test --lib metrics` → FAIL (módulo não existe).
- [ ] **Step 3: Implement** `parse_info`/`parse_slowlog`. Linhas `chave:valor`, ignora `#` e vazias, aceita `\r\n`. `server`: `valkey_version` tem precedência sobre `redis_version` (Valkey manda os dois). Entradas de `SLOWLOG` têm 4 campos (Redis < 4) ou 6; tolerar as duas.
- [ ] **Step 4:** mesmo comando → PASS.
- [ ] **Step 5:** `cargo fmt && git add … && git commit -m "feat(metrics): parse INFO and SLOWLOG"`

### Task 2: Leitura e comandos da fachada (Rust)

**Files:**
- Modify: `redis-desk/src-tauri/src/core/metrics.rs` (leitura)
- Modify: `redis-desk/src-tauri/src/commands.rs` (comandos, `AppState.metrics_failing`)
- Modify: `redis-desk/src-tauri/src/lib.rs` (registrar `cmd_server_info`, `cmd_slowlog`)

**Interfaces:**
- Consumes: Task 1.
- Produces:
  - `pub async fn read_info(pool: &Pool, host: &Host, pw: Option<&str>) -> Result<InfoSample, ConnError>` — `INFO everything`; se o servidor recusar o argumento, `INFO` puro. Usa `pool.with_retry(host, host.db, …)`.
  - `pub async fn read_slowlog(pool: &Pool, host: &Host, pw: Option<&str>) -> Result<Option<Vec<SlowEntry>>, ConnError>` — `SLOWLOG GET 20`; erro DE SERVIDOR (comando desconhecido/não permitido) → `Ok(None)`; erro de conexão → `Err`.
  - `pub async fn server_info(state: &AppState, host_id: &str) -> Result<InfoSample>` e `pub async fn slowlog(state: &AppState, host_id: &str) -> Result<Option<Vec<SlowEntry>>>` em `commands.rs`, mais `#[tauri::command] cmd_server_info(host_id)` / `cmd_slowlog(host_id)`.
  - `AppState.metrics_failing: Mutex<HashSet<String>>` (ids de host cuja última leitura falhou).

- [ ] **Step 1: Write failing tests** em `commands.rs` (`mod tests`, `test_state()` e `host_spec(Env::Dev)` existentes):
  - `server_info_reads_the_test_redis`: `server_info` → `used_memory.is_some()`, `server` começa com `"Redis"`.
  - `slowlog_reads_without_error`: `slowlog` → `Ok(Some(_))`.
  - `a_metrics_outage_logs_two_lines_not_one_per_read`: host apontando para porta fechada (`host_spec_on_port(Env::Dev, <porta livre>)`, padrão já usado nos testes de conexão); três `server_info` falhando → exatamente **1** `LogEntry` de `Failure` com `operation == "metrics"`; depois troque a porta do host para 6399 (ou use um segundo host) e mostre que a volta grava **1** linha com `detail` contendo `"voltou"`. Leitura lenta bem-sucedida não grava nada.
- [ ] **Step 2:** `cargo test --lib server_info slowlog metrics_outage` → FAIL.
- [ ] **Step 3: Implement.** `server_info` NÃO usa `registrar`: em erro, se o host não estava em `metrics_failing`, insere e faz `state.logs.push(LogEntry { kind: Failure, operation: "metrics", detail: Some(err) , .. })`; em sucesso, se estava, remove e faz `push` com `kind: LogKind::Connection`, `operation: "metrics"`, `detail: Some("voltou a responder")` (o `LogKind` já tem `Connection`, "conexão aberta ou perdida"; nenhum tipo novo). Sucesso lento não grava nada. `slowlog` não grava nada no log. Registrar os dois comandos em `lib.rs` junto de `cmd_rescan`.
- [ ] **Step 4:** `timeout 180 cargo test` → tudo PASS.
- [ ] **Step 5:** `cargo fmt && git commit -m "feat(metrics): read INFO and SLOWLOG through the facade"`

### Task 3: Tipos, chamadas e derivação no front (TS, puro)

**Files:**
- Modify: `redis-desk/src/lib/api.ts` (tipos `InfoSample`, `CommandStat`, `DbKeys`, `SlowEntry`; `serverInfo(hostId)`, `slowlog(hostId)`)
- Create: `redis-desk/src/lib/metricas.ts`
- Test: `redis-desk/src/lib/__tests__/metricas.test.ts`

**Interfaces:**
- Consumes: forma serde da Task 1 (campos em snake_case, como o resto de `api.ts`).
- Produces:
  - `export interface Taxas { at: number; hitsPorS: number | null; missesPorS: number | null; acerto: number | null /* 0..1 */; expiradasPorS: number | null; despejadasPorS: number | null; comandosPorS: Map<string, number> }`
  - `export function derivar(anterior: InfoSample | null, atual: InfoSample): Taxas | null` — `null` se `anterior` nulo, `run_id` diferente, intervalo ≤ 0, ou QUALQUER contador usado diminuiu.
  - `export interface Ponto { at: number; amostra: InfoSample; taxas: Taxas | null }`
  - `export class Serie { constructor(capacidade = 450); acrescentar(p: Ponto): void; pontos(): Ponto[]; instavel(): boolean /* taxas null em > 10 das últimas 20, contando só a partir da 2ª */ }`
  - `export function serieDe(hostId: string): Serie` — mapa em módulo, sobrevive a desmontar a aba.
  - `export const INTERVALO_COLETA_MS = 2000; INTERVALO_LENTO_MS = 10000; CAPACIDADE_SERIE = 450; LIMITE_FRAGMENTACAO = 1.5;`
  - `export function maisChamados(t: Taxas, n = 10): { nome: string; porS: number }[]` (ordem decrescente).

- [ ] **Step 1: Write failing tests** (`metricas.test.ts`):
  - `derivar calcula por segundo entre duas leituras`: hits 100→300 em 2000 ms → `hitsPorS === 100`; misses 0→100 → `acerto === 2/3`.
  - `run_id diferente não gera taxa`: → `null`.
  - `contador que desce não gera taxa negativa`: `expired_keys` 50→10 → `null`.
  - `campo ausente vira null, não zero`: `keyspace_hits: null` nas duas → `hitsPorS === null`, `acerto === null`.
  - `a série guarda no máximo a capacidade`: `new Serie(3)` + 5 pontos → `pontos().length === 3`, o primeiro é o 3º acrescentado.
  - `instavel com mais da metade das últimas 20 sem taxa`: 11 `null` em 20 → `true`; 10 → `false`.
  - `serieDe devolve a mesma série para o mesmo host`.
  - `maisChamados ordena e corta`.
- [ ] **Step 2:** `npx vitest run src/lib/__tests__/metricas.test.ts` → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4:** mesmo → PASS.
- [ ] **Step 5:** `git commit -m "feat(metrics): derive rates between readings"`

### Task 4: Gráfico de linha em SVG

**Files:**
- Create: `redis-desk/src/lib/Grafico.svelte`
- Test: `redis-desk/src/lib/__tests__/grafico.test.ts`

**Interfaces:**
- Produces: componente com props `{ titulo: string; tempos: number[]; series: { rotulo: string; valores: (number | null)[]; tom: "acao" | "suave" | "aviso" }[]; empilhado?: boolean; referencia?: number | null; formatar: (n: number) => string; vazio?: string /* texto quando todas as séries são só null */ }`. `tempos[i]` alinha com `valores[i]`. Um vão (`null`, ou dois tempos a mais de `3 × INTERVALO_COLETA_MS`) quebra a linha em outro `<path>`.

- [ ] **Step 1: Write failing tests:**
  - `desenha um path por trecho contínuo`: valores `[1, 2, null, 3, 4]` → 2 elementos `path[data-serie="0"]`.
  - `tempo com vão quebra a linha`: tempos `[0, 2000, 30000, 32000]` → 2 trechos.
  - `só null mostra o texto de vazio`: → texto `vazio` visível, nenhum `path`.
  - `referencia vira linha tracejada`: `referencia: 10` → um elemento `[data-referencia]`.
  - `hover mostra valor e hora`: `fireEvent.pointerMove` sobre o SVG → `role="tooltip"` com `formatar(valor)`.
- [ ] **Step 2:** `npx vitest run src/lib/__tests__/grafico.test.ts` → FAIL.
- [ ] **Step 3: Implement.** `viewBox` fixo, `preserveAspectRatio="none"` só no traçado; rótulos em HTML ao lado (texto não distorce). Escala Y de 0 ao máximo (ou à `referencia`, se maior). Área empilhada soma as séries na ordem. Cores por `var(--…)` conforme `tom`.
- [ ] **Step 4:** → PASS.
- [ ] **Step 5:** `git commit -m "feat(metrics): SVG line chart"`

### Task 5: Painel e aba

**Files:**
- Create: `redis-desk/src/lib/MetricsPanel.svelte`
- Modify: `redis-desk/src/lib/Workspace.svelte` (`Aba` ganha `"metricas"`; `ABAS` ganha `{ id: "metricas", chave: "aba.metricas" }`; ramo `{:else if aba === "metricas"}` com `<MetricsPanel hostId={host.id} db={db} />`)
- Modify: `redis-desk/src/lib/idiomas/{pt-BR,en,es}.ts`
- Test: `redis-desk/src/lib/__tests__/metrics-panel.test.ts`

**Interfaces:**
- Consumes: Tasks 2–4; `listDbs` (já existe) para o recuo de `DBSIZE`.

- [ ] **Step 1: Write failing tests** (`vi.useFakeTimers()`, `$lib/api` mockado):
  - `lê na hora e a cada 2 s`: montar → `serverInfo` 1×; avançar 2000 ms → 2×.
  - `não lê com a janela escondida`: `Object.defineProperty(document, "visibilityState", { value: "hidden" })` + `dispatchEvent(new Event("visibilitychange"))`; avançar 10000 ms → contagem não muda; voltar para `"visible"` → lê de novo na hora.
  - `nunca duas leituras em voo`: `serverInfo` com promessa pendente; avançar 6000 ms → chamado 1×.
  - `para ao desmontar`.
  - `campo ausente diz que o servidor não informa`: amostra com `used_memory: null` → texto de `metricas.naoInforma` no cartão de memória; nenhum `"0 B"`.
  - `slowlog recusado é perguntado uma vez só`: `slowlog` → `null`; avançar 30000 ms → `slowlog` chamado 1×; texto de `metricas.lentosNaoInforma`.
  - `keyspace vazio recua para listDbs`: amostra com `keyspace: []` → `listDbs` chamado; barras mostram a contagem dele.
  - `despejo acende o aviso`: duas amostras com `evicted_keys` 0→10 → texto de `metricas.avisoDespejo`.
  - `fragmentação acima de 1,5 acende o aviso`.
  - `contadores instáveis trocam os blocos dependentes pelo aviso`: 12 leituras com `run_id` alternando → texto de `metricas.instavel`; cartão de ops/s continua com número.
- [ ] **Step 2:** `npx vitest run src/lib/__tests__/metrics-panel.test.ts` → FAIL.
- [ ] **Step 3: Implement** o painel na ordem do spec (cartões → 5 gráficos de linha em grade `repeat(auto-fit, minmax(18rem, 1fr))` → comandos em barras HTML → memória dividida → bancos → lentos). Coleta: `setTimeout` encadeado (não `setInterval`) com bandeira `emVoo`; `visibilitychange` liga/desliga. Erro → `ErroTecnico` no topo, série mantida. Chaves novas nos três catálogos: `aba.metricas`, `metricas.*` (o teste `i18n.test.ts` existente cobra paridade entre catálogos).
- [ ] **Step 4:** `npx vitest run && npm run check` → tudo PASS, 0 erros.
- [ ] **Step 5:** `git commit -m "feat(metrics): metrics tab"`

### Task 6: Validação real, docs e versão

**Files:**
- Modify: `redis-desk/docs/CONTEXTO.md` (seção curta: o que a aba lê, a regra do `run_id`, o que o serverless informa de fato)
- Modify: o spec, seção "Pergunta em aberto", com o achado

- [ ] **Step 1:** Abrir o app (`npm run tauri dev`), aba Métricas, num host local e no host serverless do dono (o dono abre; não usar credenciais dele por fora do app). Anotar quais blocos vieram e se o `run_id` oscila.
- [ ] **Step 2:** Se oscilar, conferir que o aviso "contadores instáveis" aparece e o resto segue; se algum campo vier com nome diferente no Valkey, ajustar `parse_info` com teste novo (Task 1, mesmo ciclo).
- [ ] **Step 3:** Atualizar `CONTEXTO.md` e o spec.
- [ ] **Step 4:** `cd src-tauri && cargo fmt --check && timeout 180 cargo test && cd .. && npx vitest run && npm run check` → tudo verde.
- [ ] **Step 5:** commit; merge `--no-ff` em `main`; `npm run versao <X.Y.Z>`; `git push && git push origin v<X.Y.Z>`.
