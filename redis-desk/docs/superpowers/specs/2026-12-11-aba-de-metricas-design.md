# Aba de métricas do servidor

Desenho. 2026-12-11.

---

## Intenção

O app mostra o que está DENTRO do banco — chaves, valores, histórico — e
nada sobre o SERVIDOR que o guarda. Quem opera um Redis de produção quer, na
mesma janela, a resposta para "como esse servidor está agora?": quanto
trabalha, quanta memória usa, se o cache está acertando, quem é caro e o que
está lento.

O dono pediu métricas "úteis, legais e que ficam bonitas em gráfico", e
deixou com o construtor a escolha do que mostrar e de como. O catálogo
abaixo foi proposto e aceito ("pode seguir").

## Objetivos

1. Uma quinta aba, **Métricas**, ao lado de Valor, Busca, Histórico e Logs,
   sobre o host aberto.
2. Números do instante no topo, gráficos de linha dos últimos minutos,
   ranking de comandos, memória por dentro, chaves por banco e comandos
   lentos — o catálogo da seção "O que mostrar".
3. Bonita e legível nos temas claro e escuro, no mesmo vocabulário visual do
   app.
4. Honesta: o que o servidor não informa aparece como "este servidor não
   informa", nunca como gráfico zerado.
5. Barata para o servidor: só lê enquanto a aba está visível.

## Não-objetivos

- **Tendência de dias.** Nada é gravado em disco; a série vive em memória
  enquanto o app está aberto. Uma versão com histórico gravado é outra
  conversa.
- **Alertas e notificações.** A aba avisa em texto (fragmentação alta,
  despejo acontecendo), mas não dispara nada.
- **Métricas pelo MCP.** As ferramentas da LLM ficam como estão.
- **Métricas de vários hosts lado a lado.** Uma aba, um host: o aberto.
- **Comandos administrativos** (`CONFIG SET`, `CLIENT KILL`, `SLOWLOG RESET`).
  A aba só lê.

## Antiobjetivos

- Um painel que pesa no servidor que ele observa. `INFO` a cada 2 s, e nada
  mais caro que isso no ciclo curto.
- Um gráfico em zero que significa "não sei". Zero só quando o servidor disse
  zero.
- Uma aba que trava ou atrasa o resto do app enquanto lê.

## Restrições

- O app é Tauri + Rust + Svelte 5. O front depende só do Tauri: **nenhuma
  biblioteca de gráfico entra** (ver Abordagens).
- Comandos proibidos continuam proibidos (`KEYS`, `FLUSHALL`, `FLUSHDB` —
  invariantes do `CONTEXTO.md`). Esta aba usa só `INFO`, `SLOWLOG GET` e,
  no recuo descrito em "Bancos", `DBSIZE` — os três de custo constante.
- Host Valkey **serverless** da AWS (o caso real mais importante): `INFO`
  vem parcial, `SLOWLOG` costuma ser recusado, só existe o banco 0. Latência
  de ~750 ms por ida e volta — um `INFO` pode demorar quase um segundo.
- Hosts `prod` são produção real. Ler `INFO` não exige confirmação (é
  leitura), mas a aba não pode emitir nada além disso.
- A aba Logs guarda só 1.000 linhas, e `registrar` (`commands.rs`) anota
  também sucesso LENTO (> 1 s, `core/log.rs`). Uma leitura a cada 2 s num
  host a ~750 ms, ou fora do ar, inundaria o log. Ver "Registro na aba
  Logs".
- Textos nos três idiomas (pt-BR, en, es), pelo `t()` existente. Caixa alta
  e o vermelho `--prod` continuam reservados ao ambiente.

## Abordagens

Consideradas para os gráficos:

1. **SVG à mão, num componente próprio** — escolhida. Os tipos necessários
   são poucos (linha, área empilhada, barra horizontal, barra dividida) e
   simples; desenhá-los à mão mantém o front sem dependências, e as cores
   saem dos tokens do tema, como o resto do app.
2. **uPlot** — leve e rápido para série temporal, mas traz eixos, legenda e
   estilo próprios que seria preciso domar para combinar com o app; e só
   resolve o gráfico de linha.
3. **Chart.js / ECharts** — pesados demais para três tipos de gráfico, e o
   mesmo problema de estilo.

Consideradas para a coleta:

1. **A tela pergunta a cada 2 s; o Rust lê e devolve os números já
   separados** — escolhida. Mesmo padrão da aba Logs (`setInterval` com a
   aba montada). A série fica num anel em memória do lado da tela.
2. **Um amostrador no Rust, contínuo, empurrando por evento** — guardaria
   série mesmo com a aba fechada, mas é um relógio batendo no servidor de
   produção sem ninguém olhando. O app já recusou esse desenho para o `PING`
   periódico (ver `HostList.svelte`, `falhaExterna`).

O dono deixou a escolha com o construtor; as duas escolhidas são decisão do
construtor.

## O que mostrar

Na ordem em que aparecem na aba.

### 1. Agora (cartões no topo)

- Operações por segundo (`instantaneous_ops_per_sec`).
- Memória usada sobre o máximo (`used_memory` / `maxmemory`) e a política
  (`maxmemory_policy`). `maxmemory` 0 = "sem limite configurado".
- Taxa de acerto: `keyspace_hits ÷ (hits + misses)` NO INTERVALO (diferença
  entre duas leituras), não desde que o servidor subiu — o acumulado de meses
  não reage a nada.
- Conexões ativas (`connected_clients`) e bloqueadas (`blocked_clients`).
- Versão (`redis_version` ou `valkey_version`), tempo no ar
  (`uptime_in_seconds`), papel (`role`).

### 2. Ao longo do tempo (linhas, últimos 15 min)

- Operações por segundo.
- Memória usada, com o máximo como linha de referência quando houver.
- Acertos e falhas por segundo, área empilhada.
- Rede, entrada e saída em KB/s (`instantaneous_input_kbps` / `_output_kbps`).
- Expiradas e despejadas por segundo (diferença de `expired_keys` /
  `evicted_keys`). Despejo > 0 ganha aviso em texto: o servidor está jogando
  dado fora por falta de memória.

### 3. Comandos

- Os 10 mais chamados por segundo NO INTERVALO (diferença de `calls` em
  `cmdstat_*`), barras horizontais.
- Tempo médio por chamada (`usec_per_call`) ao lado de cada um.
- Percentis de latência (`latency_percentiles_usec_*`: p50, p99, p99,9) dos
  que aparecerem — só existem no Redis 7+.
- Falhas e recusas (`failed_calls`, `rejected_calls`) quando > 0.

### 4. Memória por dentro

- Barra dividida: dados (`used_memory_dataset`), overhead
  (`used_memory_overhead`), scripts (`used_memory_scripts`).
- Fragmentação (`mem_fragmentation_ratio`); acima de 1,5, uma frase dizendo o
  que isso quer dizer.

### 5. Bancos e lentidão

- Chaves por banco (`INFO keyspace`: `keys`, `expires`), barras; quantas têm
  prazo de expiração. Quando a seção vem vazia (o serverless faz isso — ver
  `CONTEXTO.md`), recua para `DBSIZE` do banco aberto, a cada 10 s junto com
  o `SLOWLOG`, como `db_sizes` já faz; "com prazo" vira "não informa".
  *(Decisão do construtor, a partir da revisão.)*
- Últimos comandos lentos (`SLOWLOG GET 20`): comando (argumentos cortados),
  duração, há quanto tempo, cliente. Relido a cada 10 s, não a cada 2.

## Comportamento

- **Coleta.** Ao montar a aba: leitura imediata, depois a cada 2 s. Para ao
  sair da aba, ao trocar de host, e também com a janela minimizada ou fora
  de vista (`document.visibilityState === "hidden"`) — um app esquecido na
  aba Métricas durante a noite não pode ler produção a cada 2 s sem ninguém
  olhando. Volta a ler ao ficar visível, e o tempo parado entra na série
  como vão. `SLOWLOG` na primeira leitura e a cada 10 s. *(Decisão do
  construtor, a partir da revisão.)*
- **Leitura lenta.** Se uma leitura ainda não voltou quando a próxima vence,
  a próxima é pulada (nunca duas em voo para o mesmo host). Com o serverless
  a ~750 ms isso não acontece a 2 s, mas um host travado não pode empilhar
  pedidos.
- **Série.** Anel de 450 pontos (15 min a 2 s) por host, em memória na tela,
  preservado enquanto o app estiver aberto: sair e voltar à aba mostra o que
  já tinha, com um vão no tempo em que ela esteve fechada (o gráfico NÃO liga
  os pontos por cima do vão).
- **Taxas.** Tudo que é "por segundo" a partir de contador vem da diferença
  entre duas leituras dividida pelo tempo entre elas. A referência é
  descartada (sem ponto naquele intervalo, nunca valor negativo) quando o
  `run_id` muda entre as duas leituras — outro processo respondeu: reinício,
  ou outro nó atrás de um proxy — ou quando algum contador diminui.
- **Contadores que não se sustentam.** Se num host a referência for
  descartada em mais da metade das últimas 20 leituras, os blocos que
  dependem de diferença (taxa de acerto, expiradas/despejadas, ranking de
  comandos por segundo) passam a dizer "este servidor não dá contadores
  estáveis" em vez de desenhar uma série que pula. Os números do instante
  (`instantaneous_*`, memória, conexões) seguem normais. É o caso provável
  do Valkey serverless, atrás de um proxy; ver Pergunta em aberto.
- **O que o servidor não informa.** Campo ausente → o cartão/gráfico mostra
  "este servidor não informa", em tom apagado. `SLOWLOG` recusado → o bloco
  diz isso uma vez e a aba para de pedir `SLOWLOG` àquele host.
- **Falha de conexão.** A leitura que falha mostra o erro no topo da aba (o
  mesmo `ErroTecnico` das outras abas), mantém a série que já tinha e tenta
  de novo no próximo ciclo.

### Registro na aba Logs

*(Decisão do construtor, a partir da revisão.)* A coleta não passa pelo
`registrar` comum. Ela anota no log só as MUDANÇAS de estado: a primeira
falha depois de leituras boas ("métricas: falhou — motivo") e a volta
("métricas: voltou a responder"). Sucesso lento não é anotado — a 750 ms de
distância, toda leitura seria "lenta" e não diria nada. Uma queda de uma
hora vira duas linhas, não 1.800.
- **Dica ao passar o mouse** num gráfico de linha: o valor e a hora daquele
  ponto.

## Visual

```
┌ Métricas ─────────────────────────────────────── a cada 2 s ┐
│ 12,4 mil op/s   4,2 / 8 GB   98,7% acerto   214 conexões    │
│ Valkey 8.0 · no ar há 41 d · principal                      │
├─────────────────────────────────────────────────────────────┤
│ op/s       ╱╲__╱‾‾╲___╱‾╲     memória   ▁▂▂▃▃▃▄▄ ─ máx       │
│ acerto/falha ▓▓▓▓▓▓▓░░         rede  in ── out ─ ─           │
│ expiradas / despejadas ▁▁▂▁▁                                 │
├─────────────────────────────────────────────────────────────┤
│ GET   ██████████████ 8,2 mil/s   0,7 µs   p99 2 µs           │
│ SET   ██████ 3,1 mil/s           0,7 µs                      │
│ SCAN  ▏ 2/s                      26 µs                       │
├─────────────────────────────────────────────────────────────┤
│ Memória: dados ███████████ overhead ██ scripts ▏  frag 1,08 │
│ Bancos: db0 ████████ 7,2 mi (12% com prazo)                  │
│ Lentos: HGETALL user:… 42 ms · há 3 min · 10.0.3.7           │
└─────────────────────────────────────────────────────────────┘
```

Coluna única que rola; os gráficos de linha em grade de duas colunas quando
a área de valor for larga, uma quando estreita. Cores pelos tokens do tema;
nenhum vermelho de `--prod` (despejo e fragmentação usam o tom de aviso que
o app já tem).

## Pergunta respondida (2026-12-11)

**O que o Valkey serverless devolve de verdade:** só a versão e o papel. O
`INFO` (e `INFO everything`) volta com a seção Server mínima; pedir seção
por seção volta vazio (relato na comunidade da AWS, e bate com a leitura
real). As métricas desse produto ficam no CloudWatch. A aba entra em
**modo limitado**: um aviso único no lugar dos blocos vazios, e o que dá
para medir do cliente — chaves no banco ao longo do tempo (`DBSIZE`) e a
latência de cada leitura —, que também aparecem para servidores completos.

## O que fica com o construtor

- A forma exata do tipo que o Rust devolve e onde o parsing de `INFO` mora
  (sugestão: um `core/metrics.rs`, reaproveitando `parse_keyspace` de
  `core/conn.rs`).
- Escala dos eixos, número de marcas, formato das horas.
- Corte dos argumentos no `SLOWLOG` (sem expor valores inteiros — o mesmo
  cuidado que o app tem com o que mostra).
- Como testar os gráficos (o componente recebe pontos e desenha; o teste
  confere o SVG gerado).
- Disciplina de testes do projeto: o Rust usa o Redis de teste em
  `127.0.0.1:6399`, cada módulo com o próprio banco (ver tabela no
  `CONTEXTO.md`); `INFO` não depende de banco, então não toma nenhum.
