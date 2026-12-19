<script lang="ts">
	import { untrack } from "svelte";
	import ErroTecnico from "$lib/ErroTecnico.svelte";
	/**
	 * A coluna de hosts.
	 *
	 * Cada linha carrega uma marca na cor do seu ambiente, então a coluna
	 * inteira é lida de relance como um índice colorido: dá para ver quantos
	 * hosts de produção existem sem ler nome nenhum.
	 */
	import { envChrome } from "$lib/env";
	import { IDIOMAS, definirIdioma, idioma, t, type Idioma } from "$lib/i18n.svelte";
	import {
		connect,
		disconnect,
		errorMessage,
		removeHost,
		reorderHosts,
		testHost,
		type Env,
		type Host,
	} from "$lib/api";
	import {
		AMBIENTES,
		alternarAmbiente,
		contarPorAmbiente,
		filtrarHosts,
		gravarFiltro,
		lerFiltro,
		moverHost,
		vizinhoVisivel,
	} from "$lib/filtro-hosts";

	/**
	 * O que se sabe sobre a conexão com um host, até a próxima ação.
	 *
	 * Não é o resultado do botão Testar — aquele responde "dá para
	 * alcançar?". Este responde "está conectado agora?", a pergunta que
	 * faltava quando um host de produção abriu mostrando "nenhuma chave" e
	 * não havia como dizer se era banco vazio ou conexão que nunca aconteceu.
	 */
	type EstadoConexao =
		| { tipo: "desligado" }
		| { tipo: "conectando" }
		| { tipo: "conectado"; ms: number }
		| { tipo: "falhou"; motivo: string };

	interface Props {
		hosts: Host[];
		selectedId: string | null;
		/**
		 * A versão que está rodando, no rodapé. Vem de fora (`getVersion`
		 * do Tauri, na página) para esta lista seguir testável sem o Tauri
		 * por baixo. Vazia enquanto a pergunta não voltou: aí não se mostra.
		 */
		versao?: string;
		/**
		 * Uma falha de conexão observada FORA desta lista — na prática, pela
		 * área de trabalho, quando uma operação no host aberto não alcançou
		 * o servidor.
		 *
		 * Existe porque o estado desta coluna era escrito uma vez, no
		 * clique, e nunca mais: o pool derrubava um socket morto, a nova
		 * tentativa falhava, a área de trabalho dizia "não foi possível
		 * conectar" e a linha do host continuava afirmando "conectado · 12
		 * ms" a duas colunas de distância. Uma tela, duas afirmações
		 * contrárias sobre o mesmo banco de produção.
		 *
		 * Escolhido contra um `PING` periódico: um relógio batendo em todo
		 * host cadastrado paga rede o tempo todo para descobrir o que a
		 * próxima operação descobriria de graça, e num host serverless que
		 * leva 5679 ms para responder um `PING` o custo não é teórico. A
		 * mentira que importa é a que fica na tela DEPOIS de uma falha
		 * visível, e essa o caminho de volta apaga sem perguntar nada a
		 * ninguém. Enquanto nenhuma operação falhar, "conectado" continua
		 * sendo o que o pool sabe — e é o que esta coluna promete dizer.
		 */
		falhaExterna: { hostId: string; motivo: string } | null;
		/**
		 * `falhaConexao` carrega o motivo quando quem chamou já sabe, por ter
		 * acabado de tentar `connect`, que a conexão falhou — para a casca
		 * repassar ao `Workspace` e ele nem tentar varrer. Ausente (clique no
		 * nome, sem passar por `connect`) ou `undefined` no sucesso.
		 */
		onSelect: (host: Host, falhaConexao?: string) => void;
		onNew: () => void;
		onEdit: (host: Host) => void;
		/** Chamado depois de remover, para a tela recarregar a lista. */
		onChanged: () => void;
		/** Chamado depois de desconectar — a casca fecha o workspace se era este o host aberto. */
		onDisconnected: (host: Host) => void;
	}

	let {
		versao = "",
		hosts,
		selectedId,
		falhaExterna,
		onSelect,
		onNew,
		onEdit,
		onChanged,
		onDisconnected,
	}: Props = $props();

	/** Ambientes escolhidos nas pílulas; vazio = todos. Lembrado entre aberturas. */
	let ambientes = $state<Set<Env>>(lerFiltro());
	/** Texto da busca. De propósito NÃO é lembrado: é procura do momento. */
	let busca = $state("");
	/*
	 * Ordem otimista: entre pedir `reorderHosts` e a lista nova chegar pelo
	 * prop, a tela já mostra (e calcula a próxima troca a partir de) a
	 * ordem pedida. Sem isso, dois Alt+↓ rápidos partiam da mesma ordem
	 * velha e o host andava uma posição em vez de duas. A lista que chega
	 * pelo prop é a verdade e apaga a otimista.
	 */
	let ordemOtimista = $state<string[] | null>(null);
	$effect.pre(() => {
		void hosts;
		ordemOtimista = null;
	});
	let ordenados = $derived.by(() => {
		if (!ordemOtimista) return hosts;
		const porId = new Map(hosts.map((h) => [h.id, h]));
		return ordemOtimista.map((id) => porId.get(id)).filter((h): h is Host => !!h);
	});
	let visiveis = $derived(filtrarHosts(ordenados, ambientes, busca));
	let contagem = $derived(contarPorAmbiente(hosts));

	$effect(() => {
		gravarFiltro(ambientes);
	});

	function clicarPilula(env: Env, ev: MouseEvent) {
		ambientes = alternarAmbiente(ambientes, env, ev.metaKey || ev.ctrlKey);
	}

	/*
	 * O host aberto nunca fica escondido pelo filtro. A pílula é lembrada
	 * entre aberturas: com "Dev" ligada, um host de produção recém-cadastrado
	 * abriria na área de trabalho sem aparecer na coluna, sem aviso nenhum.
	 * Só reage à TROCA de seleção — filtrar depois, com um host aberto,
	 * continua valendo.
	 */
	let ultimaSelecao: string | null = null;
	$effect(() => {
		const id = selectedId;
		if (id === ultimaSelecao) return;
		ultimaSelecao = id;
		if (id && hosts.some((h) => h.id === id) && !untrack(() => visiveis).some((h) => h.id === id)) {
			limparFiltro();
		}
	});

	function limparFiltro() {
		ambientes = new Set();
		busca = "";
	}

	/**
	 * Reordenar. Com busca preenchida fica desligado: a lista é de
	 * momento, e soltar um host "entre" dois resultados de busca não diz
	 * onde ele deveria ficar na lista inteira. Com pílula, pode — o host
	 * vai para antes/depois do alvo na lista completa (`moverHost`).
	 */
	let podeReordenar = $derived(busca.trim() === "");
	let erroOrdem = $state("");
	/** O arraste em curso: quem está sendo levado e onde cairia agora. */
	let arraste = $state<{ id: string; alvo: string | null; posicao: "antes" | "depois" } | null>(
		null,
	);

	async function salvarOrdem(ids: string[]) {
		ordemOtimista = ids;
		try {
			await reorderHosts(ids);
			erroOrdem = "";
		} catch {
			erroOrdem = t("ordem.erro");
		}
		// Recarrega nos dois casos: no erro, o cadastro pode ter mudado por
		// fora, e insistir sobre a lista velha falharia de novo.
		onChanged();
	}

	function moverPara(id: string, alvo: string, posicao: "antes" | "depois") {
		const atual = ordenados.map((h) => h.id);
		const novos = moverHost(atual, id, alvo, posicao);
		if (novos.join() !== atual.join()) void salvarOrdem(novos);
	}

	function teclaNaAlca(ev: KeyboardEvent, id: string) {
		if (!podeReordenar || !ev.altKey) return;
		if (ev.key !== "ArrowUp" && ev.key !== "ArrowDown") return;
		ev.preventDefault();
		const direcao = ev.key === "ArrowUp" ? -1 : 1;
		const vizinho = vizinhoVisivel(visiveis, id, direcao);
		if (vizinho) moverPara(id, vizinho, direcao === -1 ? "antes" : "depois");
	}

	/*
	 * Arrastar com eventos de ponteiro, e não com o drag-and-drop do HTML:
	 * o Tauri trata arquivos soltos sobre a janela e, em algumas
	 * plataformas, isso engole os eventos de DnD do HTML.
	 */
	function iniciarArraste(ev: PointerEvent, id: string) {
		if (!podeReordenar || ev.button !== 0) return;
		(ev.currentTarget as HTMLElement).setPointerCapture?.(ev.pointerId);
		arraste = { id, alvo: null, posicao: "antes" };
	}

	/** Distância da borda da lista, em px, em que o arraste rola a lista. */
	const BORDA_DE_ROLAGEM = 32;
	let lista = $state<HTMLElement | null>(null);

	function moverArraste(ev: PointerEvent) {
		if (!arraste) return;
		const caixaDaLista = lista?.getBoundingClientRect();
		if (lista && caixaDaLista && caixaDaLista.height > 0) {
			if (ev.clientY > caixaDaLista.bottom - BORDA_DE_ROLAGEM) lista.scrollBy?.({ top: 16 });
			else if (ev.clientY < caixaDaLista.top + BORDA_DE_ROLAGEM) lista.scrollBy?.({ top: -16 });
		}
		const linha = document
			.elementFromPoint(ev.clientX, ev.clientY)
			?.closest<HTMLElement>("li[data-id]");
		const alvo = linha?.dataset.id ?? null;
		if (!linha || !alvo || alvo === arraste.id) {
			arraste = { ...arraste, alvo: null };
			return;
		}
		const caixa = linha.getBoundingClientRect();
		const posicao = ev.clientY < caixa.top + caixa.height / 2 ? "antes" : "depois";
		arraste = { ...arraste, alvo, posicao };
	}

	function soltarArraste() {
		const fim = arraste;
		arraste = null;
		if (fim?.alvo) moverPara(fim.id, fim.alvo, fim.posicao);
	}

	function cancelarArraste() {
		arraste = null;
	}

	/** Resultado do último teste por host: a latência, ou a falha. */
	let testes = $state<Record<string, { ms: number } | { erro: string }>>({});
	let testando = $state<string | null>(null);
	/**
	 * Falha ao REMOVER, por host. Slot próprio, e não o de `testes`: a
	 * remoção escrevia o erro dela no resultado do botão Testar, que ficava
	 * escondido justamente no estado "conectado" — uma remoção que falhava
	 * não deixava rastro nenhum na tela.
	 */
	let errosRemocao = $state<Record<string, string>>({});

	/** Estado de conexão por host. Ausente = nunca mexeram neste host ainda. */
	let estados = $state<Record<string, EstadoConexao>>({});
	/** Qual host está no meio de um `disconnect()` agora — evita que um
	 *  clique duplo dispare duas chamadas concorrentes, do mesmo jeito que
	 *  `conectando` já protege o lado de conectar. */
	let desconectando = $state<string | null>(null);

	function estadoDe(hostId: string): EstadoConexao {
		return estados[hostId] ?? { tipo: "desligado" };
	}

	/**
	 * Uma falha vinda de fora derruba o "conectado" do host a que ela se
	 * refere — e só dele.
	 *
	 * Idempotente de propósito: um efeito pode re-disparar (ver Svelte 5 em
	 * `docs/CONTEXTO.md`), e escrever o mesmo estado duas vezes não muda
	 * nada. `falhaExterna` é o único valor lido aqui, então escrever
	 * `estados` não realimenta o efeito.
	 */
	$effect(() => {
		const falha = falhaExterna;
		if (!falha) return;
		estados[falha.hostId] = { tipo: "falhou", motivo: falha.motivo };
	});

	/**
	 * Conecta de verdade e só então abre o workspace — nos dois desfechos.
	 * Falhando, o workspace abre do mesmo jeito, em estado de falha: é lá
	 * que vive a aba Logs, e é justamente quando a conexão falha que ela
	 * precisa estar alcançável. O motivo (se houver) viaja com `onSelect`
	 * para a casca repassar ao `Workspace`, que não tenta varrer um host já
	 * sabido inalcançável.
	 */
	async function conectar(host: Host) {
		// O resultado do Testar responde "dá para alcançar?" — e uma
		// tentativa de conexão responde a MESMA pergunta, agora. Deixar o
		// antigo na tela foi o que fez um "timed out" de antes da VPN voltar
		// continuar embaixo de um host recém-conectado.
		delete testes[host.id];
		estados[host.id] = { tipo: "conectando" };
		try {
			const ms = await connect(host.id);
			estados[host.id] = { tipo: "conectado", ms };
			onSelect(host);
		} catch (err) {
			const motivo = errorMessage(err);
			estados[host.id] = { tipo: "falhou", motivo };
			onSelect(host, motivo);
		}
	}

	/**
	 * `disconnect` também pode falhar (host desconhecido, por exemplo). Uma
	 * funcionalidade cuja razão de existir é dizer a verdade sobre a conexão
	 * não pode ter um caminho de falha mudo: se não desconectou de fato, a
	 * linha mostra o motivo — do mesmo jeito que uma falha de `connect` — em
	 * vez de ficar presa em "conectado" sem avisar ninguém.
	 */
	async function desconectar(host: Host) {
		desconectando = host.id;
		try {
			await disconnect(host.id);
			estados[host.id] = { tipo: "desligado" };
			onDisconnected(host);
		} catch (err) {
			estados[host.id] = { tipo: "falhou", motivo: errorMessage(err) };
		} finally {
			desconectando = null;
		}
	}

	async function testar(host: Host) {
		testando = host.id;
		try {
			testes[host.id] = { ms: await testHost(host.id) };
		} catch (err) {
			testes[host.id] = { erro: errorMessage(err) };
		} finally {
			testando = null;
		}
	}

	async function remover(host: Host) {
		errosRemocao[host.id] = "";
		try {
			await removeHost(host.id);
			onChanged();
		} catch (err) {
			errosRemocao[host.id] = errorMessage(err);
		}
	}
</script>

<nav>
	<div class="topo">
		<h2>{t("titulo.hosts")}</h2>
		<button onclick={onNew}>{t("acao.novoHost")}</button>
	</div>

	{#if hosts.length > 0}
		<div class="filtro">
			<input
				type="search"
				class="busca"
				placeholder={t("hostsFiltro.busca")}
				aria-label={t("hostsFiltro.busca")}
				bind:value={busca}
				onkeydown={(ev) => {
					if (ev.key === "Escape") busca = "";
				}}
			/>
			<div class="pilulas" role="group" aria-label={t("hostsFiltro.ambientes")}>
				<button
					class="pilula"
					aria-pressed={ambientes.size === 0}
					onclick={() => (ambientes = new Set())}
				>
					{t("hostsFiltro.todos")} <span class="conta">{hosts.length}</span>
				</button>
				{#each AMBIENTES as env (env)}
					<button
						class="pilula"
						aria-pressed={ambientes.has(env)}
						style="--cor: {envChrome(env).band}"
						data-env={env}
						onclick={(ev) => clicarPilula(env, ev)}
					>
						{t(`hostsFiltro.${env}`)} <span class="conta">{contagem[env]}</span>
					</button>
				{/each}
			</div>
		</div>
	{/if}

	{#if hosts.length === 0}
		<p class="vazio">{t("hosts.vazio")}</p>
	{:else if visiveis.length === 0}
		<div class="vazio">
			<p>{t("hostsFiltro.vazio")}</p>
			<button onclick={limparFiltro}>{t("hostsFiltro.limpar")}</button>
		</div>
	{:else}
		{#if erroOrdem}
			<p class="erro-ordem" role="alert">{erroOrdem}</p>
		{/if}
		<ul bind:this={lista}>
			{#each visiveis as host (host.id)}
				{@const resultado = testes[host.id]}
				{@const erroRemocao = errosRemocao[host.id]}
				{@const chrome = envChrome(host.env)}
				{@const estado = estadoDe(host.id)}
				<li
					class="linha"
					class:selecionada={host.id === selectedId}
					class:arrastando={arraste?.id === host.id}
					class:cai-antes={arraste?.alvo === host.id && arraste.posicao === "antes"}
					class:cai-depois={arraste?.alvo === host.id && arraste.posicao === "depois"}
					style="--marca: {chrome.band}"
					data-env={host.env}
					data-id={host.id}
				>
					<div class="cabeca">
						<button
							class="alca"
							aria-label={t("ordem.alca")}
							title={t("ordem.alca")}
							aria-disabled={!podeReordenar}
							onkeydown={(ev) => teclaNaAlca(ev, host.id)}
							onpointerdown={(ev) => iniciarArraste(ev, host.id)}
							onpointermove={moverArraste}
							onpointerup={soltarArraste}
							onpointercancel={cancelarArraste}
							onlostpointercapture={cancelarArraste}
						>⋮⋮</button>
						<!-- Clicar no nome conecta, igual ao botão: montar a área de
						     trabalho sem conectar deixava a árvore aparecer (o
						     `scan_tree` abre o socket por conta própria, lá no Rust)
						     com a linha dizendo "nunca conectado" ao lado. Num banco
						     vazio isso vira "Nenhuma chave neste banco" debaixo de
						     "nunca conectado" — a conclusão errada que originou este
						     trabalho. É barato: com o socket já no pool, `connect` é
						     um PING. -->
						<button class="abrir" data-testid="host-nome" onclick={() => conectar(host)}>
							{host.name}
						</button>
						<span class="flag" data-testid="flag-ambiente">{chrome.label}</span>
					</div>

					<!-- Endereço de cluster gerenciado passa de 70 caracteres. Cortado
					     para caber na coluna; o texto inteiro fica no `title`, porque é
					     ele que distingue dois clusters do mesmo ambiente. -->
					<p
						class="endereco mono"
						data-testid="endereco"
						title="{host.addr}:{host.port}/{host.db}"
					>
						{host.addr}:{host.port}/{host.db}
					</p>

					<div class="acoes">
						{#if estado.tipo === "conectado"}
							<button
								class="conectar"
								onclick={() => desconectar(host)}
								disabled={desconectando === host.id}
							>
								{desconectando === host.id ? t("acao.desconectando") : t("acao.desconectar")}
							</button>
						{:else}
							<button
								class="conectar"
								onclick={() => conectar(host)}
								disabled={estado.tipo === "conectando"}
							>
								{estado.tipo === "conectando" ? t("acao.conectando") : t("acao.conectar")}
							</button>
						{/if}
						<button onclick={() => testar(host)} disabled={testando === host.id}>
							{testando === host.id ? t("acao.testando") : t("acao.testar")}
						</button>
						<button onclick={() => onEdit(host)}>{t("acao.editar")}</button>
						<button class="danger" onclick={() => remover(host)}>{t("acao.remover")}</button>
					</div>

					<p class="estado" data-testid="estado-conexao" data-tipo={estado.tipo}>
						{#if estado.tipo === "desligado"}
							{t("estado.nuncaConectado")}
						{:else if estado.tipo === "conectando"}
							{t("estado.conectando")}
						{:else if estado.tipo === "conectado"}
							{t("estado.conectado", { ms: estado.ms, banco: host.db })}
						{:else}
							{estado.motivo}
						{/if}
					</p>

					<!-- Sem condição de estado: escondido fora de "desligado", o
					     botão Testar virava um rótulo que pisca e não responde
					     nada — e o pior caso era o estado "falhou", justo quando
					     se pergunta "mas dá para alcançar?". Testar responde outra
					     pergunta que a linha de estado, e as duas cabem juntas. -->
					{#if resultado && "ms" in resultado}
						<p class="resultado mono">{t("teste.respondeu", { ms: resultado.ms })}</p>
					{:else if resultado}
						<ErroTecnico assunto="erro.aoTestar" detalhe={resultado.erro} />
					{/if}

					{#if erroRemocao}
						<ErroTecnico assunto="erro.aoRemoverHost" detalhe={erroRemocao} testid="erro-remocao" />
					{/if}
				</li>
			{/each}
		</ul>
	{/if}

	<div class="rodape">
		<label class="idioma">
			<span>{t("idioma.rotulo")}</span>
			<select
				value={idioma()}
				onchange={(e) => definirIdioma(e.currentTarget.value as Idioma)}
			>
				{#each IDIOMAS as tag (tag)}
					<option value={tag}>{t(`idioma.${tag}`)}</option>
				{/each}
			</select>
		</label>
		{#if versao}
			<p class="versao mono" data-testid="versao">{t("app.versao", { versao })}</p>
		{/if}
	</div>
</nav>

<style>
	.filtro {
		display: flex;
		flex-direction: column;
		gap: 0.45rem;
		padding: 0.6rem 0.8rem;
		border-bottom: 1px solid var(--rule);
	}

	.busca {
		width: 100%;
		box-sizing: border-box;
	}

	/* Uma linha só, sempre: as quatro dividem a largura da coluna. Por isso
	   os rótulos são curtos ("Homolog", "Dev") — o nome inteiro do ambiente
	   já está no selo de cada host. */
	.pilulas {
		display: flex;
		flex-wrap: nowrap;
		gap: 0.3rem;
	}

	/* Caixa normal de propósito: caixa alta na interface é só o selo do
	   ambiente. Cada pílula carrega a cor do seu ambiente o tempo todo —
	   contorno quando desligada, fundo cheio quando ligada. "Todos" não tem
	   `--cor` e fica no neutro. */
	.pilula {
		flex: 1 1 0;
		min-width: 0;
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
		font-size: 0.72rem;
		padding: 0.15rem 0.35rem;
		border-radius: 999px;
		border: 1px solid var(--cor, var(--rule));
		background: color-mix(in srgb, var(--cor, transparent) 14%, transparent);
		color: var(--text);
	}

	.pilula[aria-pressed="true"] {
		background: var(--cor, var(--text));
		border-color: var(--cor, var(--text));
		color: #f6f8fa;
	}

	/* Mesma regra do selo: o âmbar é claro demais para texto branco, e a
	   "Todos" ligada tem fundo claro (`--text`). */
	.pilula[aria-pressed="true"][data-env="homolog"],
	.pilula[aria-pressed="true"]:not([data-env]) {
		color: #1c2024;
	}

	.conta {
		opacity: 0.7;
		font-variant-numeric: tabular-nums;
	}

	.rodape {
		/* Empurrado para o fim da coluna: é controle de preferência, não de
		   operação — fica à mão sem competir com a lista de hosts. */
		margin-top: auto;
		padding: 0.6rem 0.75rem;
		border-top: 1px solid var(--rule);
	}

	.versao {
		margin: 0.4rem 0 0;
		font-size: 0.72rem;
		color: var(--text-dim);
	}

	.idioma {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		font-size: 0.8rem;
		color: var(--text-dim);
	}

	.idioma select {
		flex: 1;
		min-width: 0;
	}

	nav {
		display: flex;
		flex-direction: column;
		height: 100%;
		min-width: 0;
		background: var(--panel);
		border-right: 1px solid var(--rule);
	}

	.topo {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
		padding: 0.7rem 0.8rem;
		border-bottom: 1px solid var(--rule);
	}

	h2 {
		margin: 0;
		font-size: 1.05rem;
		font-weight: 600;
	}

	.vazio {
		margin: 0;
		padding: 1rem 0.8rem;
		color: var(--text-faint);
	}

	ul {
		list-style: none;
		margin: 0;
		padding: 0;
		min-width: 0;
		overflow-y: auto;
	}

	/* A marca do ambiente: a informação que precisa sobreviver a uma olhada
	   rápida na coluna inteira. */
	.linha {
		min-width: 0;
		border-left: 4px solid var(--marca);
		border-bottom: 1px solid var(--rule);
		padding: 0.5rem 0.8rem 0.6rem;
	}

	.linha.selecionada {
		background: var(--panel-dark);
	}

	/* `min-width: 0` em toda a cadeia: sem isso um item de flex se recusa a
	   encolher abaixo do conteúdo, e um endereço de 70 caracteres sem espaço
	   nenhum empurra a coluna inteira, criando a barra de rolagem horizontal. */
	.cabeca {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 0.5rem;
		min-width: 0;
	}

	/* Alça de reordenar: discreta até o hover, para não disputar com o nome. */
	.alca {
		flex: none;
		padding: 0 0.15rem;
		border: none;
		background: transparent;
		color: var(--text-dim);
		cursor: grab;
		touch-action: none;
		opacity: 0.45;
		letter-spacing: -0.15em;
	}

	.linha:hover .alca,
	.alca:focus-visible {
		opacity: 1;
	}

	.alca[aria-disabled="true"] {
		cursor: default;
		opacity: 0.15;
	}

	.arrastando {
		opacity: 0.5;
	}

	.cai-antes {
		box-shadow: inset 0 2px 0 var(--action);
	}

	.cai-depois {
		box-shadow: inset 0 -2px 0 var(--action);
	}

	.erro-ordem {
		margin: 0.5rem 0.8rem 0;
		font-size: 0.8rem;
		color: var(--danger, var(--text));
	}

	.abrir {
		margin-right: auto;
		min-width: 0;
		padding: 0;
		border: none;
		text-align: left;
		font-weight: 500;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.abrir:hover {
		color: var(--action);
	}

	/* A flag diz em palavras o que a marca colorida da borda diz em cor.
	   Quem não decorou o código de cores ainda assim lê onde está. */
	.flag {
		flex: none;
		padding: 0.05rem 0.35rem;
		border-radius: var(--radius);
		background: var(--marca);
		color: #f6f8fa;
		font-size: 0.7rem;
		font-weight: 700;
		letter-spacing: 0.08em;
	}

	/* O âmbar da homologação é claro demais para texto branco. */
	.linha[data-env="homolog"] .flag {
		color: #1c2024;
	}

	.endereco {
		margin: 0.1rem 0 0;
		color: var(--text-dim);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.acoes {
		display: flex;
		flex-wrap: wrap;
		gap: 0.3rem;
		margin-top: 0.45rem;
	}

	/* Ação principal da linha, sem usar o âmbar: uma coluna com dez hosts
	   teria dez botões gritando, e o âmbar deixaria de significar "a ação
	   desta tela". */
	.acoes .conectar {
		color: var(--text);
		border-color: var(--text-faint);
	}

	.acoes button {
		padding: 0.15rem 0.45rem;
		font-size: 0.88rem;
		color: var(--text-dim);
	}

	.resultado {
		margin: 0.45rem 0 0;
		color: var(--text-dim);
		font-size: 0.9rem;
	}


	/* Verde, âmbar e cinza — nunca vermelho, que neste app só quer dizer
	   produção, e nunca caixa alta, que só a flag do ambiente usa. Mesmos
	   tons de LogPanel.svelte, para a mesma ideia ter a mesma cor na tela
	   inteira. */
	.estado {
		margin: 0.45rem 0 0;
		color: var(--text-faint);
		font-size: 0.88rem;
	}

	.estado[data-tipo="conectado"] {
		color: #87a18e;
	}

	.estado[data-tipo="falhou"] {
		color: #bbac81;
	}
</style>
