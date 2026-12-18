# Filtro por ambiente e ordem livre dos hosts — design curto

Data: 2026-12-18. Estado: rascunho para aprovação.

**Por quê.** Com vários hosts cadastrados (a maioria de produção), a lista
lateral mostra uns cinco por vez e na ordem de cadastro. O dono quer achar
rápido o host certo e decidir a ordem.

**Objetivos.** Filtrar por ambiente; filtrar por texto; reordenar à mão, com
a ordem persistida.

**Não-objetivos.** Grupos por ambiente; linha compacta; ordenar por nome ou
uso.

**Abordagens.** Foram cinco ideias; o dono escolheu **1 + 3**: pílulas de
ambiente + caixa de busca. Descartadas: grupos recolhíveis (brigam com a ordem
livre), seletor global no rodapé (esconde hosts sem avisar), linha compacta
(mudança maior que o pedido).

**Design.**

```
Hosts                         [Novo host]
[🔍 filtrar hosts…                     ]
[Todos 6] [Produção 4] [Homologação 1] [Dev 0]
⋮⋮ Loja API                    PRODUÇÃO
```

- **Pílulas** (decidido): `Todos` + uma por ambiente, com a contagem e a cor
  do ambiente. Clique = só aquele ambiente; Cmd/Ctrl+clique soma ou tira;
  `Todos` limpa. *Minha decisão:* a escolha fica no `localStorage` (é
  preferência de janela, como o `Divisor`), protegida por try/catch.
- **Busca** (decidido): filtra por nome **e** endereço, sem diferença de caixa
  nem acento, e combina com as pílulas (E). *Minha decisão:* não persiste;
  `Esc` limpa.
- **Vazio**: "Nenhum host com esse filtro" + botão "limpar filtro".
- **Ordem**: alça `⋮⋮` à esquerda do nome; arrastar com **eventos de ponteiro**,
  não com o drag-and-drop do HTML (*minha decisão:* o tratamento de arquivos
  arrastados do Tauri atrapalha o DnD do HTML em algumas plataformas). Teclado:
  `Alt+↑/↓` com a linha em foco. Com a busca preenchida, arrastar fica
  desligado (lista transitória); com pílula ativa, pode, e o host vai para
  antes/depois do alvo **na lista completa** — os ocultos não se movem.
- **Persistência da ordem**: a ordem do `Vec<Host>` em `hosts.json` já é a
  ordem da tela. Novo `HostStore::reorder(ids)` (rejeita lista que não seja
  permutação exata dos ids) e comando Tauri `reorder_hosts` em `commands.rs`;
  `api.ts` ganha a função. O MCP lê o mesmo arquivo e passa a listar na mesma
  ordem, sem mudança de código.
- **Textos** nos três catálogos (`pt-BR`, `en`, `es`).
- **Testes**: `reorder` (permutação válida, id faltando/sobrando, persistência);
  filtro (ambiente, texto com acento, combinação, vazio); reordenar com
  pílula ativa mantém ocultos no lugar; `Alt+↑/↓`.

**Deixado ao construtor.** Estilo exato das pílulas dentro da linguagem
visual atual (caixa alta só no selo do ambiente — as pílulas usam caixa
normal); animação do arraste.
