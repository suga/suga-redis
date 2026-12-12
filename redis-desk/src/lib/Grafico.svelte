<script lang="ts">
	/**
	 * Gráfico de linha (ou área empilhada) em SVG próprio.
	 *
	 * Sem biblioteca de propósito: o app só depende do Tauri, os tipos de
	 * gráfico são poucos, e as cores saem dos tokens do tema como o resto da
	 * tela. O traçado estica para a largura disponível
	 * (`preserveAspectRatio="none"` com traço que não escala); o texto mora em
	 * HTML ao lado, para não distorcer junto.
	 *
	 * Um vão — valor `null`, ou dois tempos distantes demais (a aba ficou
	 * fechada) — quebra a linha. Ligar os pontos por cima de um vão desenharia
	 * um comportamento que ninguém mediu.
	 */
	import { INTERVALO_COLETA_MS } from "$lib/metricas";

	type Tom = "acao" | "suave" | "aviso";

	interface Serie {
		rotulo: string;
		valores: (number | null)[];
		tom: Tom;
	}

	interface Props {
		titulo: string;
		/** `tempos[i]` (ms Unix) alinha com `valores[i]` de cada série. */
		tempos: number[];
		series: Serie[];
		empilhado?: boolean;
		/** Uma linha tracejada de referência (o máximo de memória, por exemplo). */
		referencia?: number | null;
		formatar: (n: number) => string;
		/**
		 * `false`: o eixo vai do menor ao maior valor, não do zero. Para um
		 * número grande que varia pouco (7,2 milhões de chaves, entrando e
		 * saindo centenas), começar do zero desenha uma reta no teto.
		 */
		zeroNaBase?: boolean;
		/** O que dizer quando nenhuma série tem um valor sequer. */
		vazio?: string;
	}

	let {
		titulo,
		tempos,
		series,
		empilhado = false,
		referencia = null,
		formatar,
		zeroNaBase = true,
		vazio = "",
	}: Props = $props();

	const L = 300;
	const A = 100;
	const VAO_MS = 3 * INTERVALO_COLETA_MS;

	let semDados = $derived(series.every((s) => s.valores.every((v) => v === null)));

	/** As séries como serão desenhadas: acumuladas, se empilhado. */
	let topos = $derived.by(() => {
		if (!empilhado) return series.map((s) => s.valores);
		const soma = tempos.map(() => 0 as number | null);
		return series.map((s) =>
			s.valores.map((v, i) => {
				if (v === null || soma[i] === null) {
					soma[i] = null;
					return null;
				}
				soma[i] = (soma[i] as number) + v;
				return soma[i];
			}),
		);
	});

	/** A faixa do eixo Y: `[base, topo]`. */
	let faixa = $derived.by((): [number, number] => {
		const todos = topos.flat().filter((v): v is number => v !== null);
		if (referencia !== null) todos.push(referencia);
		if (todos.length === 0) return [0, 1];
		const topo = Math.max(...todos);
		if (zeroNaBase) return [0, topo > 0 ? topo : 1];
		const base = Math.min(...todos);
		// Constante: uma reta no meio, e não colada no teto ou no chão.
		if (topo === base) return [base - 1, topo + 1];
		return [base, topo];
	});

	function x(i: number): number {
		const inicio = tempos[0] ?? 0;
		const fim = tempos.at(-1) ?? 0;
		if (fim === inicio) return L;
		return ((tempos[i] - inicio) / (fim - inicio)) * L;
	}

	function y(v: number): number {
		const [base, topo] = faixa;
		return A - ((v - base) / (topo - base)) * A;
	}

	/** Os índices de cada trecho contínuo de uma série. */
	function trechos(valores: (number | null)[]): number[][] {
		const todos: number[][] = [];
		let atual: number[] = [];
		valores.forEach((v, i) => {
			const vao = i > 0 && tempos[i] - tempos[i - 1] > VAO_MS;
			if (v === null || vao) {
				if (atual.length) todos.push(atual);
				atual = [];
			}
			if (v !== null) atual.push(i);
		});
		if (atual.length) todos.push(atual);
		return todos;
	}

	function linha(valores: (number | null)[], indices: number[]): string {
		return indices.map((i, k) => `${k ? "L" : "M"}${x(i)},${y(valores[i]!)}`).join(" ");
	}

	/** A área entre `valores` e a série de baixo (ou o chão), num trecho. */
	function area(valores: (number | null)[], debaixo: (number | null)[] | null, indices: number[]): string {
		const topo = indices.map((i, k) => `${k ? "L" : "M"}${x(i)},${y(valores[i]!)}`).join(" ");
		const base = [...indices]
			.reverse()
			.map((i) => `L${x(i)},${y(debaixo ? (debaixo[i] ?? faixa[0]) : faixa[0])}`)
			.join(" ");
		return `${topo} ${base} Z`;
	}

	// --------------------------------------------------- dica ao passar o mouse

	let foco = $state<number | null>(null);

	function aoMover(e: PointerEvent) {
		if (tempos.length === 0) return;
		const caixa = (e.currentTarget as SVGSVGElement).getBoundingClientRect();
		if (caixa.width <= 0) return;
		const alvo = tempos[0] + ((e.clientX - caixa.left) / caixa.width) * ((tempos.at(-1) ?? 0) - tempos[0]);
		let melhor = 0;
		tempos.forEach((t, i) => {
			if (Math.abs(t - alvo) < Math.abs(tempos[melhor] - alvo)) melhor = i;
		});
		foco = melhor;
	}

	function hora(ms: number): string {
		return new Date(ms).toLocaleTimeString();
	}

	/** O último valor da primeira série, para o número ao lado do título. */
	let atual = $derived.by(() => {
		const valores = series[0]?.valores ?? [];
		for (let i = valores.length - 1; i >= 0; i--) if (valores[i] !== null) return valores[i];
		return null;
	});
</script>

<figure class="grafico">
	<figcaption>
		<span class="titulo">{titulo}</span>
		{#if atual !== null && !semDados}
			<span class="atual mono">{formatar(atual)}</span>
		{/if}
	</figcaption>

	{#if semDados}
		<p class="vazio">{vazio}</p>
	{:else}
		{#if series.length > 1}
			<ul class="legenda">
				{#each series as s (s.rotulo)}
					<li><span class="marca tom-{s.tom}"></span>{s.rotulo}</li>
				{/each}
			</ul>
		{/if}
		<div class="area-svg">
			<svg
				viewBox="0 0 {L} {A}"
				preserveAspectRatio="none"
				role="img"
				aria-label={titulo}
				onpointermove={aoMover}
				onpointerleave={() => (foco = null)}
			>
				{#if referencia !== null}
					<line data-referencia x1="0" x2={L} y1={y(referencia)} y2={y(referencia)} class="referencia" />
				{/if}
				{#each topos as valores, s (s)}
					{#each trechos(valores) as indices, k (k)}
						{#if empilhado}
							<path data-area data-serie={s} d={area(valores, s > 0 ? topos[s - 1] : null, indices)} class="preenchimento tom-{series[s].tom}" />
						{:else}
							<path data-serie={s} d={linha(valores, indices)} class="traco tom-{series[s].tom}" />
						{/if}
					{/each}
				{/each}
				{#if foco !== null}
					<line x1={x(foco)} x2={x(foco)} y1="0" y2={A} class="cursor" />
				{/if}
			</svg>
			{#if foco !== null}
				<div class="dica" role="tooltip" style="left: {(x(foco) / L) * 100}%">
					<span class="hora mono">{hora(tempos[foco])}</span>
					{#each series as s (s.rotulo)}
						<span class="mono">
							{#if series.length > 1}{s.rotulo}: {/if}{s.valores[foco] === null ? "—" : formatar(s.valores[foco]!)}
						</span>
					{/each}
				</div>
			{/if}
		</div>
	{/if}
</figure>

<style>
	.grafico {
		margin: 0;
		padding: 0.7rem 0.8rem 0.6rem;
		background: var(--panel-dark);
		border: 1px solid var(--rule);
		border-radius: var(--radius);
		min-width: 0;
	}

	figcaption {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 0.5rem;
		margin-bottom: 0.4rem;
	}

	.titulo {
		color: var(--text-dim);
		font-size: 0.85rem;
	}

	.atual {
		color: var(--text);
		font-size: 0.95rem;
	}

	.legenda {
		display: flex;
		gap: 0.8rem;
		margin: 0 0 0.3rem;
		padding: 0;
		list-style: none;
		font-size: 0.75rem;
		color: var(--text-faint);
	}

	.marca {
		display: inline-block;
		width: 0.6rem;
		height: 0.6rem;
		margin-right: 0.3rem;
		border-radius: 1px;
	}

	.area-svg {
		position: relative;
		height: 7rem;
	}

	svg {
		display: block;
		width: 100%;
		height: 100%;
		overflow: visible;
		cursor: crosshair;
	}

	.traco {
		fill: none;
		stroke-width: 1.6;
		vector-effect: non-scaling-stroke;
		stroke-linejoin: round;
	}

	.preenchimento {
		stroke: none;
	}

	.traco.tom-acao {
		stroke: var(--action);
	}
	.traco.tom-suave {
		stroke: var(--text-dim);
	}
	.traco.tom-aviso {
		stroke: var(--action);
		stroke-dasharray: 4 3;
	}
	.preenchimento.tom-acao,
	.marca.tom-acao {
		fill: var(--action);
		background: var(--action);
		opacity: 0.75;
	}
	.preenchimento.tom-suave,
	.marca.tom-suave {
		fill: var(--text-dim);
		background: var(--text-dim);
		opacity: 0.45;
	}
	.preenchimento.tom-aviso,
	.marca.tom-aviso {
		fill: var(--action);
		background: var(--action);
		opacity: 0.35;
	}

	.referencia {
		stroke: var(--text-faint);
		stroke-dasharray: 3 3;
		vector-effect: non-scaling-stroke;
	}

	.cursor {
		stroke: var(--rule-strong);
		vector-effect: non-scaling-stroke;
	}

	.dica {
		position: absolute;
		top: 0;
		transform: translateX(-50%);
		display: flex;
		flex-direction: column;
		gap: 0.1rem;
		padding: 0.3rem 0.45rem;
		background: var(--panel);
		border: 1px solid var(--rule-strong);
		border-radius: var(--radius);
		font-size: 0.75rem;
		color: var(--text);
		pointer-events: none;
		white-space: nowrap;
	}

	.hora {
		color: var(--text-faint);
	}

	.vazio {
		margin: 0;
		padding: 2rem 0;
		text-align: center;
		color: var(--text-faint);
		font-size: 0.85rem;
	}
</style>
