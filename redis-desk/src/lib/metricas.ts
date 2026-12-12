/**
 * O que a aba de métricas calcula entre duas leituras de `INFO`.
 *
 * O servidor só dá contadores acumulados desde que subiu ("253.530 acertos").
 * O que interessa é o RITMO agora, e ele sai da diferença entre duas
 * leituras dividida pelo tempo entre elas. Três coisas tornam essa
 * diferença sem sentido, e aí não há ponto — nunca um número inventado:
 * outro processo respondeu (`run_id` mudou), um contador desceu (reinício),
 * ou passou tempo demais (a aba ficou fechada: a média de um vão não é um
 * ponto).
 */
import type { InfoSample } from "$lib/api";

export const INTERVALO_COLETA_MS = 2000;
export const INTERVALO_LENTO_MS = 10_000;
/** 15 minutos a cada 2 s. */
export const CAPACIDADE_SERIE = 450;
export const LIMITE_FRAGMENTACAO = 1.5;
/** O que os gráficos mostram: os últimos 15 minutos antes da leitura mais nova. */
export const JANELA_MS = 15 * 60 * 1000;
/** Acima disto entre duas leituras, é um vão, não um intervalo. */
const VAO_MS = 3 * INTERVALO_COLETA_MS;
/** "Instável": descartes em mais da metade destas últimas leituras. */
const JANELA_INSTAVEL = 20;

export interface Taxas {
	at: number;
	hitsPorS: number | null;
	missesPorS: number | null;
	/** De 0 a 1, no intervalo. `null` sem leitura nenhuma no intervalo. */
	acerto: number | null;
	expiradasPorS: number | null;
	despejadasPorS: number | null;
	comandosPorS: Map<string, number>;
}

/** Um contador por segundo — ou "desceu", que invalida o intervalo. */
function porSegundo(
	antes: number | null,
	depois: number | null,
	segundos: number,
): number | null | "desceu" {
	if (antes === null || depois === null) return null;
	if (depois < antes) return "desceu";
	return (depois - antes) / segundos;
}

export function derivar(anterior: InfoSample | null, atual: InfoSample): Taxas | null {
	if (!anterior) return null;
	if (anterior.run_id !== atual.run_id) return null;
	const ms = atual.at_ms - anterior.at_ms;
	if (ms <= 0 || ms > VAO_MS) return null;
	const s = ms / 1000;

	const hits = porSegundo(anterior.keyspace_hits, atual.keyspace_hits, s);
	const misses = porSegundo(anterior.keyspace_misses, atual.keyspace_misses, s);
	const expiradas = porSegundo(anterior.expired_keys, atual.expired_keys, s);
	const despejadas = porSegundo(anterior.evicted_keys, atual.evicted_keys, s);
	if ([hits, misses, expiradas, despejadas].includes("desceu")) return null;

	const comandosPorS = new Map<string, number>();
	const antes = new Map(anterior.commands.map((c) => [c.name, c.calls]));
	for (const cmd of atual.commands) {
		const base = antes.get(cmd.name) ?? 0;
		if (cmd.calls < base) return null;
		comandosPorS.set(cmd.name, (cmd.calls - base) / s);
	}

	const h = hits as number | null;
	const m = misses as number | null;
	const lidas = h !== null && m !== null ? h + m : null;
	return {
		at: atual.at_ms,
		hitsPorS: h,
		missesPorS: m,
		acerto: lidas ? h! / lidas : null,
		expiradasPorS: expiradas as number | null,
		despejadasPorS: despejadas as number | null,
		comandosPorS,
	};
}

export interface Ponto {
	at: number;
	amostra: InfoSample;
	taxas: Taxas | null;
	/** Sem taxa por contador que não se sustenta (não por vão nem por ser o primeiro). */
	descartado: boolean;
}

/** As leituras de um host, num anel de tamanho fixo. */
export class Serie {
	#pontos: Ponto[] = [];

	constructor(private capacidade = CAPACIDADE_SERIE) {}

	registrar(amostra: InfoSample): Ponto {
		const anterior = this.#pontos.at(-1)?.amostra ?? null;
		const taxas = derivar(anterior, amostra);
		const vao = anterior !== null && amostra.at_ms - anterior.at_ms > VAO_MS;
		const ponto: Ponto = {
			at: amostra.at_ms,
			amostra,
			taxas,
			descartado: taxas === null && anterior !== null && !vao,
		};
		this.#pontos.push(ponto);
		if (this.#pontos.length > this.capacidade) this.#pontos.shift();
		return ponto;
	}

	pontos(): Ponto[] {
		return this.#pontos;
	}

	/**
	 * Os pontos dos últimos `JANELA_MS` antes do mais novo. Depois de uma
	 * noite com a aba fechada, o anel ainda guarda os minutos de ontem; no
	 * mesmo eixo, eles esmagariam a leitura de agora num filete.
	 */
	janela(): Ponto[] {
		const fim = this.#pontos.at(-1)?.at;
		if (fim === undefined) return [];
		return this.#pontos.filter((p) => p.at >= fim - JANELA_MS);
	}

	ultimo(): Ponto | undefined {
		return this.#pontos.at(-1);
	}

	/** Mais da metade das últimas 20 leituras sem taxa possível. */
	instavel(): boolean {
		const janela = this.#pontos.slice(-JANELA_INSTAVEL);
		return janela.filter((p) => p.descartado).length * 2 > JANELA_INSTAVEL;
	}
}

/**
 * Os hosts com uma leitura em voo. No módulo, e não no painel: sair e voltar
 * à aba monta um painel NOVO, e com um host travado (uma leitura pode levar
 * 15 s entre tempo esgotado e nova tentativa) cada volta empilharia mais um
 * `INFO` no mesmo servidor.
 */
const emVoo = new Set<string>();

/** Marca `chave` em voo; `false` se já estava — quem chamou não deve ler. */
export function comecarLeitura(chave: string): boolean {
	if (emVoo.has(chave)) return false;
	emVoo.add(chave);
	return true;
}

export function terminarLeitura(chave: string): void {
	emVoo.delete(chave);
}

/** Uma série por host, viva enquanto o app estiver aberto. */
const series = new Map<string, Serie>();

export function serieDe(hostId: string): Serie {
	let serie = series.get(hostId);
	if (!serie) {
		serie = new Serie();
		series.set(hostId, serie);
	}
	return serie;
}

export function maisChamados(t: Taxas, n = 10): { nome: string; porS: number }[] {
	return [...t.comandosPorS]
		.map(([nome, porS]) => ({ nome, porS }))
		.sort((a, b) => b.porS - a.porS)
		.slice(0, n);
}
