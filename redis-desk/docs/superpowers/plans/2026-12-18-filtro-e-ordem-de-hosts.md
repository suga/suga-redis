# Filtro e ordem dos hosts — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Lista lateral de hosts com filtro por ambiente (pílulas), busca por texto e ordem livre persistida.

**Architecture:** A ordem é a do `Vec<Host>` em `hosts.json`; um `HostStore::reorder` novo a regrava, exposto por `cmd_reorder_hosts`. Toda a lógica de tela (filtrar, normalizar texto, mover na lista completa, ler/gravar a escolha de pílulas) vai para um módulo puro `src/lib/filtro-hosts.ts`; `HostList.svelte` só liga.

**Tech Stack:** Rust (Tauri 2, serde, thiserror), Svelte 5 (runes), vitest + @testing-library/svelte.

**Spec:** `docs/superpowers/specs/2026-12-18-filtro-e-ordem-de-hosts-design.md`

## Global Constraints

- Identificadores em inglês no Rust; comentários e texto de tela em português. Nos `.svelte`/`.ts` da tela, nomes locais em português (convenção do arquivo).
- Nada fala com o `core` a partir da tela sem passar por `commands.rs` / `api.ts`.
- Caixa alta na interface é **só** o selo do ambiente: as pílulas usam caixa normal.
- O vermelho `--prod` só significa produção.
- Todo texto novo nos três catálogos: `src/lib/idiomas/pt-BR.ts`, `en.ts`, `es.ts`.
- Escolha de pílulas em `localStorage`, todo acesso em try/catch; busca **não** persiste.
- Arrastar com eventos de ponteiro (`pointerdown/move/up`), nunca `draggable`/DnD do HTML.
- Nada no repo cita host, cliente ou projeto real (fixtures usam nomes genéricos).

## Review Focus

1. Arrastar com pílula ativa: o host cai antes/depois do alvo **na lista completa**; os ocultos não mudam de posição relativa. → teste em Task 2 (`moverHost` com ocultos).
2. Host removido/adicionado em outra janela (MCP não escreve hosts, mas o formulário sim) entre carregar e reordenar: `reorder` com ids que não batem tem de recusar sem mexer no arquivo. → testes em Task 1.
3. Busca com acento e caixa ("homolog", "Produção", "ÇÃ"): casa sem diferença. → teste em Task 2.
4. `localStorage` indisponível ou com lixo (JSON inválido, ambiente desconhecido): cai para "Todos", sem exceção. → teste em Task 2.
5. Filtro esconde tudo: estado vazio com "limpar filtro", e não a mensagem de "cadastre um host". → teste em Task 3.

---

### Task 1: `HostStore::reorder` + comando `reorder_hosts`

**Files:**
- Modify: `src-tauri/src/core/config.rs` (enum `ConfigError`; `impl HostStore`; `mod tests`)
- Modify: `src-tauri/src/commands.rs` (seção `// --- hosts` perto de `remove_host`, ~linha 447; cascas `cmd_*` perto de `cmd_remove_host`, ~linha 1803)
- Modify: `src-tauri/src/lib.rs` (registrar `commands::cmd_reorder_hosts` ao lado de `cmd_remove_host`, ~linha 119)
- Modify: `src/lib/api.ts` (ao lado de `removeHost`, ~linha 380)

**Interfaces:**
- Produces: `HostStore::reorder(&mut self, ids: &[String]) -> Result<()>`; `ConfigError::InvalidOrder`; `commands::reorder_hosts(state: &AppState, ids: Vec<String>) -> Result<()>`; `cmd_reorder_hosts(state, ids: Vec<String>)`; TS `reorderHosts(ids: string[]): Promise<void>` → `invoke("cmd_reorder_hosts", { ids })`.

- [ ] **Step 1: Testes que falham em `config.rs`**

```rust
#[test]
fn reorder_persists_the_new_order() {
    // add a, b, c; reorder([c, a, b]); list() ids == [c, a, b];
    // HostStore::open(mesmo dir) de novo → mesma ordem
}
#[test]
fn reorder_rejects_missing_extra_or_duplicate_ids() {
    // [a, b] (falta c), [a, b, c, x], [a, a, b] → Err(ConfigError::InvalidOrder)
    // list() continua [a, b, c] e hosts.json inalterado (comparar conteúdo)
}
```

- [ ] **Step 2: Rodar e ver falhar**

Run: `cd src-tauri && cargo test --lib core::config::tests::reorder`
Expected: FAIL (método `reorder` não existe)

- [ ] **Step 3: Implementar**

`ConfigError::InvalidOrder` com `#[error("a nova ordem não corresponde aos hosts cadastrados")]`. `reorder`: aceita só permutação exata (mesmo tamanho, sem repetidos, todo id existe); monta o novo `Vec` e só então troca e chama `persist()`. Em `commands.rs`, `reorder_hosts` = casca como `remove_host` (sem `forget_bulk_state`). Erro já sai como código `"config"` pelo `CommandError::Config` existente.

- [ ] **Step 4: Rodar e ver passar**

Run: `cd src-tauri && cargo test --lib core::config && cargo clippy --all-targets`
Expected: PASS; nenhum aviso novo de clippy (3 pré-existentes são conhecidos).

- [ ] **Step 5: Commit**

```bash
git add src-tauri/src/core/config.rs src-tauri/src/commands.rs src-tauri/src/lib.rs src/lib/api.ts
git commit -m "feat(hosts): persist a custom host order"
```

---

### Task 2: módulo puro `filtro-hosts.ts`

**Files:**
- Create: `src/lib/filtro-hosts.ts`
- Test: `src/lib/__tests__/filtro-hosts.test.ts`

**Interfaces:**
- Consumes: `Host`, `Env` de `$lib/api`.
- Produces:
  - `const AMBIENTES: readonly Env[] = ["prod", "homolog", "dev"]`
  - `normalizar(texto: string): string` — minúsculas, sem diacríticos (`normalize("NFD")` + remover `\p{Diacritic}`), trim.
  - `filtrarHosts(hosts: Host[], ambientes: ReadonlySet<Env>, busca: string): Host[]` — conjunto vazio = todos; busca casa em `name` **ou** `addr`, por substring normalizada; mantém a ordem de entrada.
  - `contarPorAmbiente(hosts: Host[]): Record<Env, number>`
  - `alternarAmbiente(atual: ReadonlySet<Env>, env: Env, somar: boolean): Set<Env>` — `somar=false` → `{env}` (ou vazio se `atual` já era exatamente `{env}`); `somar=true` → liga/desliga `env` mantendo os outros.
  - `moverHost(ids: string[], id: string, alvoId: string, posicao: "antes" | "depois"): string[]` — opera na lista **completa**; `id === alvoId` devolve cópia igual.
  - `vizinhoVisivel(visiveis: Host[], id: string, direcao: -1 | 1): string | null` — id do vizinho na lista filtrada (para `Alt+↑/↓`), `null` nas pontas.
  - `CHAVE_FILTRO = "suga-redis.filtro-ambientes"`; `lerFiltro(): Set<Env>`; `gravarFiltro(ambientes: ReadonlySet<Env>): void` — JSON array; qualquer falha ou valor desconhecido → conjunto vazio / silêncio.

- [ ] **Step 1: Testes que falham**

```ts
test("filtra por ambiente e mantém a ordem", ...)            // {homolog} → só homolog, ordem preservada
test("conjunto vazio mostra todos", ...)
test("busca casa nome ou endereço, sem caixa nem acento", ...) // "producao" acha "Produção API"; "LOCALHOST" acha addr "localhost"
test("busca e ambiente combinam (E)", ...)
test("alternarAmbiente: clique simples isola, repetir limpa", ...)
test("alternarAmbiente: somar liga e desliga", ...)
test("moverHost com ocultos: ocultos não mudam de posição relativa", () => {
  // ids [p1, h1, p2, d1, p3]; mover p3 para antes de p1
  expect(moverHost(ids, "p3", "p1", "antes")).toEqual(["p3", "p1", "h1", "p2", "d1"]);
  expect(moverHost(ids, "p1", "p2", "depois")).toEqual(["h1", "p2", "p1", "d1", "p3"]);
});
test("vizinhoVisivel pula ocultos e devolve null nas pontas", ...)
test("lerFiltro tolera lixo e storage que lança", ...)      // "x{", '["prod","marte"]' → {prod}; getItem que lança → vazio
test("gravarFiltro e lerFiltro fazem ida e volta", ...)
```

- [ ] **Step 2: Rodar e ver falhar**

Run: `npx vitest run src/lib/__tests__/filtro-hosts.test.ts`
Expected: FAIL (módulo não existe)

- [ ] **Step 3: Implementar `src/lib/filtro-hosts.ts`** com as assinaturas acima.

- [ ] **Step 4: Rodar e ver passar**

Run: `npx vitest run src/lib/__tests__/filtro-hosts.test.ts`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add src/lib/filtro-hosts.ts src/lib/__tests__/filtro-hosts.test.ts
git commit -m "feat(hosts): pure helpers for filtering and moving hosts"
```

---

### Task 3: busca + pílulas na `HostList`

**Files:**
- Modify: `src/lib/HostList.svelte` (cabeçalho ~linha 190–199; `{#each hosts ...}` ~linha 201)
- Modify: `src/lib/idiomas/pt-BR.ts`, `en.ts`, `es.ts`
- Test: `src/lib/__tests__/host-list-filtro.test.ts`

**Interfaces:**
- Consumes: Task 2 inteiro.
- Produces: estado local `busca: string`, `ambientes: Set<Env>`, `visiveis: Host[]` (derivado) — usados pela Task 4.

Chaves novas (pt-BR / en / es):

| chave | pt-BR | en | es |
|---|---|---|---|
| `filtro.busca` (placeholder e `aria-label`) | Filtrar hosts… | Filter hosts… | Filtrar hosts… |
| `filtro.todos` | Todos | All | Todos |
| `filtro.prod` | Produção | Production | Producción |
| `filtro.homolog` | Homologação | Staging | Homologación |
| `filtro.dev` | Desenvolvimento | Development | Desarrollo |
| `filtro.vazio` | Nenhum host com esse filtro. | No host matches this filter. | Ningún host coincide con este filtro. |
| `filtro.limpar` | Limpar filtro | Clear filter | Limpiar filtro |

- [ ] **Step 1: Testes que falham** (mesmo `vi.mock("$lib/api")` de `host-state.test.ts`)

```ts
test("pílula Homologação mostra só homolog", ...)
test("Cmd/Ctrl+clique soma ambientes", ...)        // userEvent.keyboard("{Meta>}") + click
test("pílula mostra a contagem do ambiente", ...)  // "Produção 2"
test("busca filtra por nome e endereço; Esc limpa", ...)
test("filtro vazio mostra 'Nenhum host com esse filtro' e limpar restaura", ...)
test("sem hosts cadastrados continua 'Cadastre um host para começar.'", ...)
test("a escolha de pílula sobrevive a remontar o componente", ...)
```

- [ ] **Step 2: Rodar e ver falhar**

Run: `npx vitest run src/lib/__tests__/host-list-filtro.test.ts`
Expected: FAIL

- [ ] **Step 3: Implementar**

Campo `<input type="search">` e `<div role="group">` de pílulas (`<button aria-pressed>`) entre o título e a `<ul>`; `{#each visiveis ...}` no lugar de `{#each hosts ...}`. A pílula ativa usa a cor do ambiente (`envChrome(env).band`) como borda/fundo; `Todos` neutra. Clique: `ambientes = alternarAmbiente(ambientes, env, ev.metaKey || ev.ctrlKey)`; `$effect` grava com `gravarFiltro`. Estado inicial de `ambientes` vem de `lerFiltro()`.

- [ ] **Step 4: Rodar e ver passar**

Run: `npx vitest run src/lib/__tests__/host-list-filtro.test.ts src/lib/__tests__/host-state.test.ts src/lib/__tests__/i18n.test.ts src/lib/__tests__/i18n-tela.test.ts`
Expected: PASS (incluindo paridade de chaves entre catálogos)

- [ ] **Step 5: Commit**

```bash
git add src/lib/HostList.svelte src/lib/idiomas src/lib/__tests__/host-list-filtro.test.ts
git commit -m "feat(hosts): filter the host list by environment and text"
```

---

### Task 4: reordenar (arrastar + `Alt+↑/↓`)

**Files:**
- Modify: `src/lib/HostList.svelte`
- Modify: `src/lib/idiomas/pt-BR.ts`, `en.ts`, `es.ts`
- Modify: `docs/CONTEXTO.md` (seção "Arquitetura"/"O que mudou": uma linha sobre ordem em `hosts.json` e o motivo de não usar DnD do HTML)
- Test: `src/lib/__tests__/host-list-ordem.test.ts`

**Interfaces:**
- Consumes: `reorderHosts` (Task 1); `moverHost`, `vizinhoVisivel` (Task 2); `visiveis`, `busca` (Task 3); prop existente `onChanged()` para a tela recarregar a lista.

Chaves novas: `ordem.alca` (`aria-label` da alça) — pt-BR "Arrastar para reordenar (Alt+↑/↓)", en "Drag to reorder (Alt+↑/↓)", es "Arrastrar para reordenar (Alt+↑/↓)"; `ordem.erro` — pt-BR "Não deu para salvar a nova ordem.", en "Couldn't save the new order.", es "No se pudo guardar el nuevo orden."

- [ ] **Step 1: Testes que falham**

```ts
test("Alt+↓ na alça move para depois do próximo visível", async () => {
  // hosts [a(prod), b(homolog), c(prod)], pílula Produção ativa, foco na alça de a
  // Alt+ArrowDown → reorderHosts chamado com ["b", "c", "a"]; depois onChanged()
});
test("Alt+↑ no primeiro visível não faz nada", ...)  // reorderHosts não chamado
test("com busca preenchida a alça fica desabilitada", ...) // aria-disabled="true"; Alt+↓ não chama
test("falha ao salvar mostra 'Não deu para salvar a nova ordem.' e não chama onChanged", ...)
```

- [ ] **Step 2: Rodar e ver falhar**

Run: `npx vitest run src/lib/__tests__/host-list-ordem.test.ts`
Expected: FAIL

- [ ] **Step 3: Implementar**

Alça `⋮⋮` (`<button>` com `aria-label={t("ordem.alca")}`) à esquerda do nome. Teclado: `Alt+ArrowUp/Down` → `vizinhoVisivel` → `moverHost(hosts.map(h => h.id), id, vizinho, "antes"|"depois")` → `salvarOrdem(ids)`. Ponteiro: `pointerdown` na alça com `setPointerCapture`; em `pointermove`, achar a `<li>` sob o ponteiro (`document.elementFromPoint` + `closest("li[data-id]")`) e marcar linha de inserção antes/depois pela metade da altura; `pointerup` → `moverHost` + `salvarOrdem`; `Escape`/`pointercancel` cancela. `salvarOrdem(ids)`: `await reorderHosts(ids)`, depois `onChanged()`; erro → mensagem `ordem.erro` no topo da lista. Com `busca.trim() !== ""`, alça `aria-disabled` e handlers ignoram.

- [ ] **Step 4: Rodar a suíte inteira**

Run: `npm test && npm run check && (cd src-tauri && cargo test)`
Expected: PASS (Redis de teste em 6399 no ar: `scripts/test-redis.sh up`)

- [ ] **Step 5: Ver no app** — use a skill `run`: arrastar um host com pílula Produção ativa, fechar e reabrir, conferir a ordem e o filtro lembrados; conferir que a busca não volta.

- [ ] **Step 6: Commit**

```bash
git add src/lib/HostList.svelte src/lib/idiomas src/lib/__tests__/host-list-ordem.test.ts docs/CONTEXTO.md
git commit -m "feat(hosts): reorder hosts by drag or Alt+arrow"
```
