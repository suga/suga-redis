# Suporte a Redis em modo cluster — design

Data: 2026-12-18. Estado: rascunho para aprovação.

## Por que

Um host Redis com **cluster mode** ligado (o endpoint de configuração do
ElastiCache, `*.clustercfg.*`, ou qualquer Redis/Valkey OSS com
`cluster-enabled yes`) espalha as chaves por N shards, cada um dono de uma
faixa dos 16.384 slots. O Suga-Redis hoje abre **uma**
`MultiplexedConnection` para o endereço cadastrado e cai num nó só. O
resultado é pior que um erro, porque é silencioso:

- a árvore e a busca por nome mostram só as chaves daquele shard (`SCAN`
  não atravessa nós);
- a contagem (`DBSIZE`, `INFO keyspace`) é a de um nó;
- ler ou escrever uma chave de outro shard devolve `MOVED <slot> <ip>:<porta>`,
  que hoje chega à tela como `ConnError::Protocol` com o texto cru;
- a aba de métricas descreve um nó só.

O objetivo é que o app inteiro — janela **e** servidor MCP — trate um host em
cluster como um banco só, que enxerga todos os shards.

## Objetivos

1. **Detecção automática.** Nenhum campo novo no cadastro. O app descobre na
   conexão se o host é cluster e troca de cliente sozinho.
2. Árvore, paginação de galho, busca (nome e índice de valores), enumeração e
   exclusão em massa veem **todos os primários**.
3. Ler, escrever, TTL, cópia de segurança, histórico e volta atrás funcionam
   em qualquer chave, qualquer shard.
4. Contagens somam os primários.
5. Métricas: visão agregada do cluster.
6. MCP: todas as ferramentas funcionam igual, e a LLM sabe que o host é
   cluster e quantos shards tem.
7. Erros de cluster que sobrarem (`MOVED` persistente, nó inalcançável,
   `CROSSSLOT`) viram mensagem em português que diz o que fazer, nunca texto
   cru do protocolo.

## Não-objetivos

- Ler de réplicas. Tudo vai aos primários.
- Visão por shard na tela (escolher um nó, ver as chaves de um shard). A
  topologia aparece só como informação ("cluster · 3 shards").
- Bancos diferentes de 0 em cluster — não existem; continua valendo
  `ConnError::ClusterSingleDb`.
- Sentinel.
- Reescrever endereços de nó (NAT / túnel SSH). Ver Restrições. O dono
  acessa a VPC por VPN, que alcança cada nó — o caso de túnel não existe hoje.

## Anti-objetivos (falha mesmo que "funcione")

- **Mudar o comportamento de host que não é cluster.** Standalone e o Valkey
  serverless da AWS (que é um proxy e já funciona hoje) continuam no caminho
  atual, byte a byte. O serverless esconde o `INFO`; se a detecção não tiver
  certeza, o caminho é o simples.
- **Varredura que diz "completa" tendo pulado um shard.** Se um primário falhar
  no meio, a operação falha ou avisa que é parcial — nunca devolve um retrato
  menor como se fosse o todo. Mesma régua para a enumeração da exclusão em
  massa: apagar a partir de uma lista incompleta e dizer que esvaziou é o pior
  resultado possível.
- **Multiplicar a carga em produção.** Primários varridos em **sequência**, um
  cursor de cada vez, com o mesmo `COUNT` adaptativo e o mesmo orçamento de
  tempo de servidor por `SCAN` que existem hoje.
- Quebrar qualquer invariante de `docs/CONTEXTO.md` (sem `KEYS`/`FLUSH*`,
  apagar o enumerado, trava de produção em `commands.rs`, etc.).
- Citar host, cliente ou projeto real no repositório (o repo é público).

## Restrições

- Biblioteca: `redis` 1.8.1, já no `Cargo.lock`. Ligar a feature
  `cluster-async` (usar o mesmo conjunto de TLS: `tokio-rustls-comp`,
  `tls-rustls-webpki-roots`). Nenhuma dependência nova além disso.
- O cliente de cluster fala com os endereços que o próprio cluster anuncia
  (IPs privados dos nós). A máquina precisa alcançar **cada nó**, não só o
  endpoint de configuração. Isso é premissa de qualquer cliente de cluster; o
  app só precisa dizer isso com clareza quando falhar (ver Erros).
- TLS: em cluster com TLS o `ClusterClient` precisa validar o certificado
  contra o nome que o nó anuncia. Manter o comportamento atual de TLS (mesmo
  provedor `ring`, mesmas raízes).
- O servidor MCP roda em **outro processo** (`run_stdio`), com o próprio
  `Pool`. A detecção vale por processo; não há estado compartilhado novo.

## Abordagens consideradas

**A. Conexão que serve aos dois modos, roteamento da biblioteca (escolhida).**
O `Pool` passa a devolver um enum (`Conexao { Simples(MultiplexedConnection),
Cluster(ClusterConnection) }`) que implementa `redis::aio::ConnectionLike`.
Comandos de uma chave e multi-chave seguem pelo roteamento do redis-rs
(slot, `MOVED`/`ASK`, refresh do mapa, `DEL`/`UNLINK`/`EXISTS` divididos por
slot e somados, `DBSIZE` somado nos primários). O que a biblioteca não faz —
`SCAN` por nó e pipeline de chaves soltas — o app faz com `route_command` /
`route_pipeline` + `SingleNodeRoutingInfo::ByAddress`. Custo: troca mecânica
de tipo em ~50 assinaturas em 9 arquivos.

**B. Roteamento próprio sobre N `MultiplexedConnection`.** Nenhuma assinatura
muda, mas o app reimplementa mapa de slots, `MOVED`/`ASK`, failover e
resharding — código novo exatamente onde é mais fácil errar em produção, e já
resolvido e testado na biblioteca. Descartada.

**C. Um "host virtual" por shard.** Barato, mas ler/escrever uma chave continua
dando `MOVED` e a pessoa precisa saber em que shard a chave mora. Não resolve o
problema. Descartada.

Escolha do dono: **A**.

## Design

### 1. Detecção (decidido: automática)

Na primeira conexão de um host (por processo), em `core/conn.rs`:

1. Abre a conexão simples como hoje.
2. Manda `INFO cluster`.
   - `cluster_enabled:1` → modo cluster.
   - `cluster_enabled:0`, seção vazia (serverless) ou comando recusado →
     modo simples. **Na dúvida, simples.**
3. Em modo cluster: monta um `ClusterClient` com o mesmo endereço, usuário,
   senha, TLS e timeouts, e lê a topologia (lista de primários e mapa de
   slots) por `CLUSTER SHARDS`, com recuo para `CLUSTER SLOTS` — o
   `ClusterConnection` assíncrono não expõe a topologia.
   **Decidido pelo dono:** se o host é cluster (`cluster_enabled:1`) e o app
   não consegue montar a visão de todos os nós — sem permissão para
   `CLUSTER SHARDS`/`SLOTS`, nó inalcançável, cliente de cluster que não
   sobe — a conexão **falha** com erro claro ("este host é cluster e não foi
   possível ver os nós: …"). **Nunca** cai para o modo simples: isso seria
   mostrar um shard como se fosse o banco.
4. O modo detectado fica guardado no `Pool` por host (ao lado das conexões),
   e é descartado junto com elas em `drop_host`. Assim, reconectar redetecta.

Como `SELECT` não existe em cluster, a chave do cache `(host, db)` continua
igual; em cluster só `db = 0` é válido e qualquer outro dá
`ClusterSingleDb`, como hoje.

### 2. O tipo de conexão

- `Pool::get`, `with_retry`, `run_once` e `run` passam a trabalhar com o
  enum. Os módulos de `core/` (e `approval/`, `commands.rs`, `mcp/tools.rs`)
  trocam o tipo nas assinaturas; quem usa `query_async(&mut conn)` não muda
  mais nada.
- O enum expõe: `is_cluster()`, `primaries() -> Vec<NodeAddr>` (vazio no
  simples), e os dois roteamentos explícitos usados abaixo.
- **Escritas não idempotentes (decidido pelo dono: opção c).** O cliente de
  cluster do redis-rs reenvia sozinho comandos quando a conexão cai (até 16
  vezes, `cluster_handling/async_connection/request.rs`), o que anularia o
  `run_once`. Em modo cluster, `run_once` **não** usa o roteamento da
  biblioteca: manda o comando direto ao nó dono do slot da chave
  (`route_command` + `ByAddress`, conexão sem reenvio), e:
  - erro de classe conexão → `ConnError::Ambiguous`, como hoje;
  - `MOVED` → relê a topologia e tenta **uma** vez no nó novo (o servidor
    recusou o comando, então ele não foi aplicado);
  - `ASK` ou segundo `MOVED` → erro `ClusterMoved`.
  Teste obrigatório: socket derrubado no meio de um `RPUSH` em cluster dá
  `Ambiguous` e o item entra no máximo uma vez.
- Pipelines `atomic()` existentes (`value.rs` LSET/LREM, `history.rs`
  DEL+recriação) envolvem **uma** chave → mesmo slot → funcionam sem mudança.
  Ter teste que prove isso contra o cluster de teste.

### 3. Varredura por nó

Hoje há cinco laços de `SCAN`: `keys::expand_branch`, `keys::scan_trie`,
`keys::scan_matching_names`, `keys::scan_all` e `bulk::enumerate` (o índice
usa `scan_all`). Todos passam a usar **um** iterador comum:

- No modo simples: exatamente o laço de hoje.
- No modo cluster: percorre os primários **em sequência**; para cada um,
  `SCAN cursor [MATCH] COUNT n` roteado `ByAddress` até o cursor voltar a 0,
  e então o próximo nó. `COUNT` adaptativo e orçamento de tempo de servidor
  valem por chamada, como hoje.
- Os lotes de metadados que seguem um lote de `SCAN` (`TYPE`/`PTTL`/`MEMORY`
  em pipeline) vão com `route_pipeline` para **o mesmo nó** de onde as chaves
  vieram — servidor não reclama de pipeline com slots diferentes, só o
  roteador do cliente.
- Progresso: a estimativa total é o `DBSIZE` somado (a biblioteca já soma);
  o andamento soma as chaves vistas em todos os nós. A tela não precisa
  saber de nós.
- **Falha no meio:** se um primário falhar depois de `with_retry`, a operação
  inteira falha com erro que nomeia o problema (ver Erros). Nada de devolver
  trie/enumeração parcial como completa. Cancelamento continua funcionando
  entre lotes, como hoje.
- **Topologia que muda no meio** (failover, resharding): a lista de primários
  é lida no início da varredura. Se um nó sumir no meio, é falha (acima); a
  pessoa repete. Chaves podem aparecer duplicadas ou faltar durante um
  resharding — o mesmo tipo de garantia fraca que `SCAN` já tem num nó só, e
  os laços de hoje já deduplicam (`bulk.rs` tem `vistas`; a trie insere por
  nome). Documentar, não resolver.

- **Exclusão em massa (minha decisão).** `unlink_keys` agrupa cada lote de
  500 por nó e manda um `UNLINK` por nó, para que `attempted` continue
  descrevendo exatamente um prefixo da lista quando um nó falha (a divisão
  por slot da biblioteca é invisível e quebraria essa conta).
- **Caches antigos (minha decisão).** A trie em memória e o índice de valores
  (SQLite) de um host feitos antes no modo simples cobrem um shard só. Quando
  um host é detectado como cluster e o índice não sabe disso, o índice é
  tratado como velho (`NEVER_SCANNED`) e a trie é refeita.

### 4. Pipelines de chaves soltas

`search.rs` (TYPE+PTTL dos candidatos do índice) e qualquer outro pipeline com
chaves que não vieram de um mesmo `SCAN` daria `CROSSSLOT` no cliente. Um
helper em `core/` agrupa os comandos por nó dono do slot da chave
(`get_slot` + mapa de slots lido da topologia), manda um pipeline por nó e
remonta as respostas **na ordem original**. No modo simples, é o pipeline de
hoje. Se um nó responder `MOVED` (mapa velho), refaz uma vez depois de
reler a topologia; na segunda, falha.

### 5. Contagens

- `Pool::db_sizes` em cluster: não usa `INFO keyspace` (um nó só); usa
  `DBSIZE` (somado) e devolve só o banco 0.
- `DBSIZE` nos laços de varredura: já sai somado.

### 6. Métricas (minha decisão — corrigível)

Visão agregada, sem seletor de nó:

- `INFO everything` lido de **cada primário**; somar o que é soma (ops/s,
  memória usada, clientes conectados, kbps, hits/misses, expiradas,
  despejadas, chamadas por comando, keyspace); `maxmemory` somado;
  `fragmentation` e percentis por comando = pior nó (máximo), não média;
  `uptime` = menor; `run_id` = concatenação ordenada dos `run_id` dos nós
  (troca se qualquer nó reiniciar, o que já invalida as taxas como hoje).
- `SLOWLOG GET 20` de cada primário, juntado, ordenado por horário, cortado
  em 20, com o endereço do nó no campo `client` ou num campo novo.
- A leitura continua uma por host em voo; os N `INFO` de um ciclo vão em
  sequência dentro dela.
- Se o `INFO` vier escondido (serverless), o modo limitado atual continua.

### 7. Erros

Novas variantes em `ConnError` (texto em português, com instrução):

- `ClusterNodeUnreachable { host, node }` — conectou ao endpoint mas não a um
  nó que o cluster anunciou. Dizer que o cluster entrega endereços internos
  de cada nó e que a máquina precisa alcançá-los (VPN/rede), não só o
  endpoint.
- `ClusterTopology { host, detail }` — é cluster mas a visão dos nós não
  pôde ser montada (sem permissão para `CLUSTER SHARDS`/`SLOTS`, cliente de
  cluster que não sobe). Dizer o motivo e que o app não opera um cluster
  vendo só parte dele.
- `ClusterMoved` — `MOVED`/`ASK` que sobreviveu ao roteamento da biblioteca
  (topologia mudando). Dizer para tentar de novo em instantes.
- `CrossSlot` — não deveria acontecer depois do item 4; se acontecer, é bug,
  e a mensagem diz isso em vez de expor o protocolo.

Cada uma ganha código em `commands.rs` (`CommandError` → string estável) e em
`src/lib/api.ts`, com texto nos catálogos de idioma da tela.

### 8. Tela

- O cabeçalho do host conectado mostra, em texto discreto (minúsculas — caixa
  alta é só do ambiente), "cluster · N shards". Nenhum outro elemento novo.
- Nada mais muda na tela: árvore, busca, editor, exclusão em massa e
  métricas recebem os mesmos tipos de hoje.

### 9. MCP

- `list_hosts` **continua sem conectar** em ninguém (hoje só lê o cadastro;
  conectar listaria todos os hosts de produção a cada chamada).
- `list_databases` ganha `cluster: bool` e `shards: u32` (0 no simples) —
  é a primeira ferramenta que conecta, e é onde a LLM aprende a topologia.
- `count_keys`, `summarize_prefixes`, `search_keys` e `key_ttls` passam a
  varrer todos os primários pelo item 3, sem mudança de contrato.
- `read_key`, `write_key`, `delete_key`, `set_ttl`: roteados pelo slot, sem
  mudança de contrato; a trava de aprovação não muda.
- As `instructions` do servidor ganham um parágrafo: host em cluster tem só
  o banco 0, as contagens e varreduras já cobrem todos os shards, e um erro
  de nó inalcançável é de rede da máquina, não do banco.

### 10. Testes

- Cluster de teste local: `scripts/test-redis.sh` ganha `cluster-up` /
  `cluster-down` (o `FLUSHALL` continua só nesse script). 3 primários,
  sem réplicas, portas fixas no host (ex.: 7000–7002), cada nó com
  `cluster-announce-ip 127.0.0.1` e a mesma porta dentro e fora do
  contêiner — no Docker do macOS os IPs internos do contêiner não são
  alcançáveis do host, e sem isso o cliente recebe endereços que não
  consegue abrir.
- CI: job (ou serviço) equivalente no `.github/workflows/ci.yml`.
- Testes de integração contra o cluster, no mínimo:
  - detecção: standalone → simples; cluster → cluster;
  - árvore e `scan_all` com chaves espalhadas pelos 3 nós (usar hash tags
    para forçar slots conhecidos) veem todas;
  - `bulk::enumerate` + `unlink_keys` apagam em todos os nós; `attempted`
    e `deleted` corretos;
  - leitura/escrita/TTL/volta atrás numa chave de cada nó;
  - pipelines `atomic()` de `value.rs` e `history.rs`;
  - busca por valor (índice) com candidatos em nós diferentes;
  - nó derrubado no meio da varredura → erro, não retrato parcial;
  - `db_sizes` soma;
  - host cluster sem permissão para `CLUSTER SHARDS`/`SLOTS` (usuário ACL
    restrito) → erro, nunca modo simples;
  - `RPUSH` com socket derrubado → `Ambiguous`, item no máximo uma vez;
  - cluster com TLS (nós com certificado de teste) conecta — o caminho TLS
    não pode ficar sem teste, como ficou o do `rustls`;
  - MCP `list_databases` devolve `cluster: true, shards: 3`.
- A suíte atual contra o standalone tem de passar sem mudança de expectativa.

### 11. Documentação

`docs/CONTEXTO.md`: módulo/arquitetura, um "fato que custou caro" sobre
`SCAN` por nó e IPs anunciados, e a regra "na dúvida, simples" junto do
bloco do serverless. `docs/mcp-setup.md`: os campos novos de
`list_databases`.

## Deixado ao construtor

- Nome e forma exata do enum, do iterador de varredura e do helper de
  pipeline; onde moram dentro de `core/`.
- Como guardar o mapa de slots (pedir à conexão de cluster ou ler
  `CLUSTER SHARDS`/`CLUSTER SLOTS` por conta própria).
- Ordem dos commits e da troca de assinaturas.
- Como mostrar o endereço do nó no slowlog agregado.
