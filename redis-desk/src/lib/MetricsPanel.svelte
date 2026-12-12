<script lang="ts">
	/**
	 * A aba de métricas do host aberto.
	 *
	 * Lê `INFO` a cada 2 s e `SLOWLOG` a cada 10 s — só com a aba montada e a
	 * janela à vista. Um app esquecido na aba durante a noite não pode ficar
	 * perguntando a um banco de produção sem ninguém olhando; ao reaparecer,
	 * lê na hora, e o tempo parado vira vão no gráfico.
	 *
	 * O que o servidor não manda aparece como "este servidor não informa",
	 * nunca como zero. O Valkey serverless da AWS esconde boa parte do `INFO`.
	 */
	import { onMount } from "svelte";

	import ErroTecnico from "$lib/ErroTecnico.svelte";
	import Grafico from "$lib/Grafico.svelte";
	import { haQuantoTempo, numero } from "$lib/formato";
	import { idioma, t } from "$lib/i18n.svelte";
	import { errorMessage, serverInfo, slowlog, type SlowEntry } from "$lib/api";
	import {
		INTERVALO_COLETA_MS,
		INTERVALO_LENTO_MS,
		LIMITE_FRAGMENTACAO,
		comecarLeitura,
		maisChamados,
		serieDe,
		terminarLeitura,
	} from "$lib/metricas";

	interface Props {
		hostId: string;
		db: number;
	}

	let { hostId, db }: Props = $props();

	/** Hosts que recusaram `SLOWLOG`: não se pergunta de novo nesta sessão. */
	const semSlowlog = (globalThis as { __semSlowlog?: Set<string> }).__semSlowlog ?? new Set<string>();
	(globalThis as { __semSlowlog?: Set<string> }).__semSlowlog = semSlowlog;

	let versao = $state(0);
	let erro = $state("");
	let lentos = $state<SlowEntry[] | null | undefined>(undefined);

	// ----------------------------------------------------------------- coleta

	let parado = false;
	let relogio: ReturnType<typeof setTimeout> | null = null;
	let ultimoLento = -Infinity;

	function agendar() {
		if (relogio !== null) clearTimeout(relogio);
		relogio = null;
		if (parado || document.visibilityState === "hidden") return;
		relogio = setTimeout(ciclo, INTERVALO_COLETA_MS);
	}

	async function ciclo() {
		relogio = null;
		if (parado || document.visibilityState === "hidden") return;
		const id = hostId;
		// A trava é POR HOST, no módulo: um painel remontado com uma leitura
		// do anterior ainda pendurada não pode começar outra. Quem chegou
		// tarde só reagenda e tenta no próximo ciclo.
		if (!comecarLeitura(`info:${id}`)) {
			agendar();
			return;
		}
		try {
			const amostra = await serverInfo(id);
			if (parado || id !== hostId) return;
			serieDe(id).registrar(amostra);
			erro = "";
			versao += 1;
			if (Date.now() - ultimoLento >= INTERVALO_LENTO_MS) {
				ultimoLento = Date.now();
				lerDevagar(id);
			}
		} catch (err) {
			if (!parado && id === hostId) erro = errorMessage(err);
		} finally {
			terminarLeitura(`info:${id}`);
			agendar();
		}
	}

	/** O que é caro ou muda pouco: `SLOWLOG`, com a mesma trava por host. */
	function lerDevagar(id: string) {
		if (semSlowlog.has(id)) {
			lentos = null;
			return;
		}
		if (!comecarLeitura(`slowlog:${id}`)) return;
		slowlog(id)
			.then((r) => {
				if (r === null) semSlowlog.add(id);
				if (id === hostId) lentos = r;
			})
			.catch(() => {})
			.finally(() => terminarLeitura(`slowlog:${id}`));
	}

	function aoMudarVisibilidade() {
		if (document.visibilityState === "hidden") {
			if (relogio !== null) clearTimeout(relogio);
			relogio = null;
		} else if (relogio === null) {
			ciclo();
		}
	}

	onMount(() => {
		parado = false;
		document.addEventListener("visibilitychange", aoMudarVisibilidade);
		ciclo();
		return () => {
			parado = true;
			if (relogio !== null) clearTimeout(relogio);
			document.removeEventListener("visibilitychange", aoMudarVisibilidade);
		};
	});

	// ------------------------------------------------------------- o que mostrar

	// A série é um objeto comum, fora do sistema de reatividade: `versao`
	// sobe a cada leitura, e é a LEITURA dela aqui (não um `void versao`, que
	// o compilador descarta — ver `CONTEXTO.md`) que refaz o que depende.
	let serie = $derived(serieDe(hostId));
	let pontos = $derived(versao >= 0 ? serie.janela() : []);
	let ultimo = $derived(pontos.at(-1));
	let agora = $derived(ultimo?.amostra);
	let instavel = $derived(versao >= 0 && serie.instavel());
	/** A última taxa calculada (a leitura mais recente pode não ter uma). */
	let taxas = $derived([...pontos].reverse().find((p) => p.taxas)?.taxas ?? null);
	let tempos = $derived(pontos.map((p) => p.at));

	function bytes(n: number): string {
		const gb = 1024 ** 3;
		if (n >= gb) return `${(n / gb).toFixed(1)} GB`;
		if (n >= 1024 ** 2) return `${(n / 1024 ** 2).toFixed(1)} MB`;
		if (n >= 1024) return `${(n / 1024).toFixed(1)} kB`;
		return `${n} B`;
	}

	function compacto(n: number): string {
		return new Intl.NumberFormat(idioma(), { notation: "compact", maximumFractionDigits: 1 }).format(n);
	}

	function microssegundos(us: number): string {
		if (us >= 1000) return `${(us / 1000).toFixed(1)} ms`;
		return `${us < 10 ? us.toFixed(2) : Math.round(us)} µs`;
	}

	/**
	 * O servidor respondeu o `INFO` só com versão e papel — o Valkey
	 * serverless da AWS faz isso, e pedir seção por seção volta vazio. Em vez
	 * de uma tela de "não informa", um aviso só e o que dá para medir daqui.
	 */
	let limitado = $derived(
		!!agora &&
			agora.ops_per_sec === null &&
			agora.used_memory === null &&
			agora.connected_clients === null,
	);

	/** As chaves do banco aberto (ou de todos, se o aberto não aparecer). */
	function chavesDe(a: { keyspace: { db: number; keys: number }[] }): number | null {
		if (a.keyspace.length === 0) return null;
		return a.keyspace.find((b) => b.db === db)?.keys ?? a.keyspace.reduce((s, b) => s + b.keys, 0);
	}

	let despejando = $derived((taxas?.despejadasPorS ?? 0) > 0);
	let fragmentado = $derived((agora?.fragmentation ?? 0) > LIMITE_FRAGMENTACAO);

	let comandos = $derived.by(() => {
		if (!taxas || !agora) return [];
		const porNome = new Map(agora.commands.map((c) => [c.name, c]));
		return maisChamados(taxas)
			.filter((c) => c.porS > 0)
			.map((c) => ({ ...c, stat: porNome.get(c.nome)! }));
	});
	let maiorComando = $derived(Math.max(1, ...comandos.map((c) => c.porS)));

	let memoriaPartes = $derived.by(() => {
		if (!agora || agora.memory_dataset === null || agora.memory_overhead === null) return null;
		const partes = [
			{ rotulo: t("metricas.dados"), valor: agora.memory_dataset, classe: "dados" },
			{ rotulo: t("metricas.overhead"), valor: agora.memory_overhead, classe: "overhead" },
			{ rotulo: t("metricas.scripts"), valor: agora.memory_scripts ?? 0, classe: "scripts" },
		];
		const total = partes.reduce((s, p) => s + p.valor, 0) || 1;
		return partes.map((p) => ({ ...p, pct: (p.valor / total) * 100 }));
	});

	let bancos = $derived(agora?.keyspace ?? []);
	let maiorBanco = $derived(Math.max(1, ...bancos.map((b) => b.keys)));

	function papel(role: string | null): string {
		if (role === "master") return t("metricas.principal");
		if (role === "slave" || role === "replica") return t("metricas.replica");
		return role ?? "";
	}

	function serieDeCampo(campo: (p: (typeof pontos)[number]) => number | null): (number | null)[] {
		return pontos.map(campo);
	}
</script>

<section class="metricas">
	<header class="cabeca">
		<span class="servidor mono">
			{#if agora}
				{[
					agora.server,
					agora.uptime_secs !== null ? t("metricas.noAr", { quando: haQuantoTempo(agora.uptime_secs) }) : null,
					papel(agora.role),
				]
					.filter(Boolean)
					.join(" · ")}
			{/if}
		</span>
		<span class="cadencia">{t("metricas.cadaDois")}</span>
	</header>

	{#if erro}
		<ErroTecnico assunto="erro.aoLerMetricas" detalhe={erro} />
	{/if}

	{#if !agora}
		{#if !erro}<p class="aguardando">{t("metricas.aguardando")}</p>{/if}
	{:else}
		{#if limitado}
			<p class="aviso" data-testid="aviso-limitado">{t("metricas.limitado")}</p>
		{/if}

		<div class="cartoes">
			{#if !limitado}
			<div class="cartao" data-testid="cartao-ops">
				<span class="rotulo">{t("metricas.ops")}</span>
				{#if agora.ops_per_sec !== null}
					<span class="valor mono">{numero(agora.ops_per_sec)}</span>
				{:else}
					<span class="nao-informa">{t("metricas.naoInforma")}</span>
				{/if}
			</div>
			<div class="cartao" data-testid="cartao-memoria">
				<span class="rotulo">{t("metricas.memoria")}</span>
				{#if agora.used_memory !== null}
					<span class="valor mono">
						{bytes(agora.used_memory)}
						<small>/ {agora.maxmemory !== null ? bytes(agora.maxmemory) : t("metricas.semLimite")}</small>
					</span>
					{#if agora.maxmemory_policy}<span class="detalhe mono">{agora.maxmemory_policy}</span>{/if}
				{:else}
					<span class="nao-informa">{t("metricas.naoInforma")}</span>
				{/if}
			</div>
			<div class="cartao" data-testid="cartao-acerto">
				<span class="rotulo">{t("metricas.acerto")}</span>
				{#if instavel}
					<span class="nao-informa">{t("metricas.instavel")}</span>
				{:else if taxas?.acerto !== null && taxas?.acerto !== undefined}
					<span class="valor mono">{(taxas.acerto * 100).toLocaleString(idioma(), { maximumFractionDigits: 1 })}%</span>
				{:else if agora.keyspace_hits === null}
					<span class="nao-informa">{t("metricas.naoInforma")}</span>
				{:else}
					<span class="valor mono">—</span>
				{/if}
			</div>
			<div class="cartao" data-testid="cartao-conexoes">
				<span class="rotulo">{t("metricas.conexoes")}</span>
				{#if agora.connected_clients !== null}
					<span class="valor mono">{numero(agora.connected_clients)}</span>
					{#if agora.blocked_clients}<span class="detalhe">{t("metricas.bloqueadas", { n: agora.blocked_clients })}</span>{/if}
				{:else}
					<span class="nao-informa">{t("metricas.naoInforma")}</span>
				{/if}
			</div>
			{/if}
			<div class="cartao" data-testid="cartao-chaves">
				<span class="rotulo">{t("metricas.chaves")}</span>
				{#if chavesDe(agora) !== null}
					<span class="valor mono">{numero(chavesDe(agora)!)}</span>
				{:else}
					<span class="nao-informa">{t("metricas.naoInforma")}</span>
				{/if}
			</div>
			<div class="cartao" data-testid="cartao-latencia">
				<span class="rotulo">{t("metricas.latencia")}</span>
				{#if agora.read_ms !== null}
					<span class="valor mono">{numero(agora.read_ms)} ms</span>
				{:else}
					<span class="nao-informa">{t("metricas.naoInforma")}</span>
				{/if}
			</div>
		</div>

		{#if despejando}
			<p class="aviso" data-testid="aviso-despejo">{t("metricas.avisoDespejo")}</p>
		{/if}

		<div class="graficos">
			<Grafico
				titulo={t("metricas.graficoChaves")}
				{tempos}
				series={[{ rotulo: t("metricas.chaves"), valores: serieDeCampo((p) => chavesDe(p.amostra)), tom: "acao" }]}
				zeroNaBase={false}
				formatar={numero}
				vazio={t("metricas.naoInforma")}
			/>
			<Grafico
				titulo={t("metricas.graficoLatencia")}
				{tempos}
				series={[{ rotulo: t("metricas.latencia"), valores: serieDeCampo((p) => p.amostra.read_ms), tom: "suave" }]}
				formatar={(n) => `${numero(Math.round(n))} ms`}
				vazio={t("metricas.naoInforma")}
			/>
			{#if !limitado}
			<Grafico
				titulo={t("metricas.graficoOps")}
				{tempos}
				series={[{ rotulo: t("metricas.ops"), valores: serieDeCampo((p) => p.amostra.ops_per_sec), tom: "acao" }]}
				formatar={compacto}
				vazio={t("metricas.naoInforma")}
			/>
			<Grafico
				titulo={t("metricas.graficoMemoria")}
				{tempos}
				series={[{ rotulo: t("metricas.memoria"), valores: serieDeCampo((p) => p.amostra.used_memory), tom: "acao" }]}
				referencia={agora.maxmemory}
				formatar={bytes}
				vazio={t("metricas.naoInforma")}
			/>
			<Grafico
				titulo={t("metricas.graficoAcerto")}
				{tempos}
				series={[
					{ rotulo: t("metricas.acertos"), valores: serieDeCampo((p) => p.taxas?.hitsPorS ?? null), tom: "acao" },
					{ rotulo: t("metricas.falhas"), valores: serieDeCampo((p) => p.taxas?.missesPorS ?? null), tom: "suave" },
				]}
				empilhado
				formatar={compacto}
				vazio={instavel ? t("metricas.instavel") : t("metricas.naoInforma")}
			/>
			<Grafico
				titulo={t("metricas.graficoRede")}
				{tempos}
				series={[
					{ rotulo: t("metricas.entrada"), valores: serieDeCampo((p) => p.amostra.input_kbps), tom: "acao" },
					{ rotulo: t("metricas.saida"), valores: serieDeCampo((p) => p.amostra.output_kbps), tom: "suave" },
				]}
				formatar={(n) => `${compacto(n)} KB/s`}
				vazio={t("metricas.naoInforma")}
			/>
			<Grafico
				titulo={t("metricas.graficoExpiradas")}
				{tempos}
				series={[
					{ rotulo: t("metricas.expiradas"), valores: serieDeCampo((p) => p.taxas?.expiradasPorS ?? null), tom: "suave" },
					{ rotulo: t("metricas.despejadas"), valores: serieDeCampo((p) => p.taxas?.despejadasPorS ?? null), tom: "aviso" },
				]}
				formatar={compacto}
				vazio={instavel ? t("metricas.instavel") : t("metricas.naoInforma")}
			/>
			{/if}
		</div>

		{#if !limitado}
		<section class="bloco">
			<h3>{t("metricas.comandos")}</h3>
			{#if instavel}
				<p class="nao-informa">{t("metricas.instavel")}</p>
			{:else if agora.commands.length === 0}
				<p class="nao-informa">{t("metricas.naoInforma")}</p>
			{:else if comandos.length === 0}
				<p class="nao-informa">{t("metricas.semComandos")}</p>
			{:else}
				<ul class="barras">
					{#each comandos as c (c.nome)}
						<li>
							<span class="nome mono">{c.nome.toUpperCase()}</span>
							<span class="trilho"><span class="barra" style="width: {(c.porS / maiorComando) * 100}%"></span></span>
							<span class="num mono">{compacto(c.porS)}/s</span>
							<span class="extra mono">
								{t("metricas.porChamada", { tempo: microssegundos(c.stat.usec_per_call) })}
								{#if c.stat.p99_us !== null}· p99 {microssegundos(c.stat.p99_us)}{/if}
								{#if c.stat.failed_calls + c.stat.rejected_calls > 0}
									· {t("metricas.falhasComando", { n: numero(c.stat.failed_calls + c.stat.rejected_calls) })}
								{/if}
							</span>
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		<section class="bloco">
			<h3>{t("metricas.memoriaPorDentro")}</h3>
			{#if memoriaPartes}
				<div class="dividida">
					{#each memoriaPartes as p (p.classe)}
						<span class="parte {p.classe}" style="width: {p.pct}%" title="{p.rotulo}: {bytes(p.valor)}"></span>
					{/each}
				</div>
				<ul class="legenda-memoria">
					{#each memoriaPartes as p (p.classe)}
						<li><span class="marca {p.classe}"></span>{p.rotulo} <span class="mono">{bytes(p.valor)}</span></li>
					{/each}
				</ul>
			{:else}
				<p class="nao-informa">{t("metricas.naoInforma")}</p>
			{/if}
			{#if agora.fragmentation !== null}
				<p class="detalhe mono">{t("metricas.fragmentacao", { valor: agora.fragmentation.toLocaleString(idioma()) })}</p>
			{/if}
			{#if fragmentado}
				<p class="aviso" data-testid="aviso-fragmentacao">{t("metricas.avisoFragmentacao")}</p>
			{/if}
		</section>
		{/if}

		<section class="bloco" data-testid="bancos">
			<h3>{t("metricas.bancos")}</h3>
			{#if bancos.length === 0}
				<p class="nao-informa">{t("metricas.naoInforma")}</p>
			{:else}
				<ul class="barras">
					{#each bancos as b (b.db)}
						<li class:aberto={b.db === db}>
							<span class="nome mono">db{b.db}</span>
							<span class="trilho"><span class="barra" style="width: {(b.keys / maiorBanco) * 100}%"></span></span>
							<span class="num mono">{numero(b.keys)}</span>
							<span class="extra">
								{#if b.expires !== null}
									{t("metricas.comPrazo", { pct: b.keys ? Math.round((b.expires / b.keys) * 100) : 0 })}
								{:else}
									{t("metricas.comPrazoNaoInforma")}
								{/if}
							</span>
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		{#if !(limitado && lentos === null)}
		<section class="bloco" data-testid="lentos">
			<h3>{t("metricas.lentos")}</h3>
			{#if lentos === null}
				<p class="nao-informa">{t("metricas.naoInforma")}</p>
			{:else if lentos && lentos.length === 0}
				<p class="nao-informa">{t("metricas.semLentos")}</p>
			{:else if lentos}
				<ul class="lentos">
					{#each lentos as l (l.id)}
						<li>
							<span class="mono comando">{l.command.join(" ")}</span>
							<span class="mono duracao">{microssegundos(l.duration_us)}</span>
							<span class="quando">{haQuantoTempo(Math.max(0, Math.round(Date.now() / 1000 - l.at_s)))}</span>
							{#if l.client}<span class="mono cliente">{l.client}</span>{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</section>
		{/if}
	{/if}
</section>

<style>
	.metricas {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.cabeca {
		display: flex;
		justify-content: space-between;
		gap: 1rem;
		font-size: 0.8rem;
		color: var(--text-faint);
	}

	.aguardando {
		color: var(--text-faint);
	}

	.cartoes {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(10rem, 1fr));
		gap: 0.6rem;
	}

	.cartao {
		display: flex;
		flex-direction: column;
		gap: 0.15rem;
		padding: 0.7rem 0.8rem;
		background: var(--panel-dark);
		border: 1px solid var(--rule);
		border-radius: var(--radius);
	}

	.rotulo {
		color: var(--text-dim);
		font-size: 0.8rem;
	}

	.valor {
		font-size: 1.45rem;
		color: var(--text);
		line-height: 1.2;
	}

	.valor small {
		font-size: 0.8rem;
		color: var(--text-faint);
	}

	.detalhe {
		color: var(--text-faint);
		font-size: 0.78rem;
	}

	.nao-informa {
		color: var(--text-faint);
		font-size: 0.85rem;
	}

	.aviso {
		margin: 0;
		padding: 0.5rem 0.7rem;
		border: 1px solid var(--action);
		border-radius: var(--radius);
		background: var(--panel-dark);
		color: var(--text);
		font-size: 0.85rem;
	}

	.graficos {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(18rem, 1fr));
		gap: 0.6rem;
	}

	.bloco h3 {
		margin: 0 0 0.5rem;
		font-size: 0.85rem;
		font-weight: 500;
		color: var(--text-dim);
	}

	.barras,
	.lentos,
	.legenda-memoria {
		margin: 0;
		padding: 0;
		list-style: none;
	}

	.barras li {
		display: grid;
		grid-template-columns: 6rem 1fr 5rem;
		grid-template-areas: "nome trilho num" ". extra extra";
		align-items: center;
		column-gap: 0.6rem;
		padding: 0.2rem 0;
		font-size: 0.85rem;
	}

	.barras .nome {
		grid-area: nome;
		color: var(--text);
		overflow: hidden;
		text-overflow: ellipsis;
	}

	.barras li.aberto .nome {
		color: var(--action);
	}

	.trilho {
		grid-area: trilho;
		height: 0.55rem;
		background: var(--panel-dark);
		border-radius: 1px;
		overflow: hidden;
	}

	.barra {
		display: block;
		height: 100%;
		background: var(--action);
		opacity: 0.8;
	}

	.barras .num {
		grid-area: num;
		text-align: right;
		color: var(--text);
	}

	.barras .extra {
		grid-area: extra;
		color: var(--text-faint);
		font-size: 0.75rem;
	}

	.dividida {
		display: flex;
		height: 0.8rem;
		border-radius: 1px;
		overflow: hidden;
		background: var(--panel-dark);
	}

	.parte.dados,
	.marca.dados {
		background: var(--action);
	}
	.parte.overhead,
	.marca.overhead {
		background: var(--text-dim);
	}
	.parte.scripts,
	.marca.scripts {
		background: var(--text-faint);
	}

	.legenda-memoria {
		display: flex;
		flex-wrap: wrap;
		gap: 0.9rem;
		margin-top: 0.4rem;
		font-size: 0.78rem;
		color: var(--text-dim);
	}

	.marca {
		display: inline-block;
		width: 0.6rem;
		height: 0.6rem;
		margin-right: 0.3rem;
		border-radius: 1px;
	}

	.lentos li {
		display: flex;
		flex-wrap: wrap;
		gap: 0.3rem 0.8rem;
		padding: 0.35rem 0;
		border-bottom: 1px solid var(--rule);
		font-size: 0.82rem;
	}

	.lentos .comando {
		flex: 1 1 16rem;
		color: var(--text);
		overflow-wrap: anywhere;
	}

	.lentos .duracao {
		color: var(--action);
	}

	.lentos .quando,
	.lentos .cliente {
		color: var(--text-faint);
	}
</style>
