import { expect, test } from "vitest";

import type { InfoSample } from "$lib/api";
import {
	CAPACIDADE_SERIE,
	JANELA_MS,
	INTERVALO_COLETA_MS,
	Serie,
	derivar,
	maisChamados,
	serieDe,
} from "$lib/metricas";

function amostra(partes: Partial<InfoSample> = {}): InfoSample {
	return {
		at_ms: 0,
		run_id: "a",
		server: "Redis 7.4.9",
		uptime_secs: 10,
		role: "master",
		ops_per_sec: 0,
		used_memory: 100,
		maxmemory: null,
		maxmemory_policy: "noeviction",
		connected_clients: 1,
		blocked_clients: 0,
		input_kbps: 0,
		output_kbps: 0,
		keyspace_hits: 0,
		keyspace_misses: 0,
		expired_keys: 0,
		evicted_keys: 0,
		memory_dataset: 50,
		memory_overhead: 40,
		memory_scripts: 0,
		fragmentation: 1.1,
		commands: [],
		keyspace: [],
		read_ms: 1,
		...partes,
	};
}

test("derivar calcula por segundo entre duas leituras", () => {
	const t = derivar(
		amostra({ at_ms: 0, keyspace_hits: 100, keyspace_misses: 0 }),
		amostra({ at_ms: 2000, keyspace_hits: 300, keyspace_misses: 100 }),
	)!;
	expect(t.hitsPorS).toBe(100);
	expect(t.missesPorS).toBe(50);
	expect(t.acerto).toBeCloseTo(2 / 3);
});

test("comandos por segundo saem da diferença de calls", () => {
	const cmd = (calls: number) => ({
		name: "get",
		calls,
		usec_per_call: 1,
		failed_calls: 0,
		rejected_calls: 0,
		p50_us: null,
		p99_us: null,
		p999_us: null,
	});
	const t = derivar(
		amostra({ at_ms: 0, commands: [cmd(10)] }),
		amostra({ at_ms: 2000, commands: [cmd(30)] }),
	)!;
	expect(t.comandosPorS.get("get")).toBe(10);
});

test("run_id diferente não gera taxa", () => {
	expect(derivar(amostra({ at_ms: 0 }), amostra({ at_ms: 2000, run_id: "b" }))).toBeNull();
});

test("contador que desce não gera taxa negativa", () => {
	expect(
		derivar(amostra({ at_ms: 0, expired_keys: 50 }), amostra({ at_ms: 2000, expired_keys: 10 })),
	).toBeNull();
});

test("um vão longo não vira taxa média", () => {
	expect(derivar(amostra({ at_ms: 0 }), amostra({ at_ms: 4 * INTERVALO_COLETA_MS }))).toBeNull();
});

test("campo ausente vira null, não zero", () => {
	const t = derivar(
		amostra({ at_ms: 0, keyspace_hits: null, keyspace_misses: null }),
		amostra({ at_ms: 2000, keyspace_hits: null, keyspace_misses: null }),
	)!;
	expect(t.hitsPorS).toBeNull();
	expect(t.acerto).toBeNull();
});

test("sem nada lido no intervalo, a taxa de acerto não existe", () => {
	const t = derivar(amostra({ at_ms: 0 }), amostra({ at_ms: 2000 }))!;
	expect(t.acerto).toBeNull();
});

test("a série guarda no máximo a capacidade", () => {
	const s = new Serie(3);
	for (let i = 0; i < 5; i++) s.registrar(amostra({ at_ms: i * 2000, used_memory: i }));
	expect(s.pontos()).toHaveLength(3);
	expect(s.pontos()[0].amostra.used_memory).toBe(2);
	expect(CAPACIDADE_SERIE).toBe(450);
});

test("instável com mais da metade das últimas 20 descartadas", () => {
	const s = new Serie();
	s.registrar(amostra({ at_ms: 0, run_id: "x" }));
	// 11 trocas de run_id e 9 leituras estáveis.
	let t = 0;
	for (let i = 0; i < 11; i++) s.registrar(amostra({ at_ms: (t += 2000), run_id: `r${i}` }));
	for (let i = 0; i < 9; i++) s.registrar(amostra({ at_ms: (t += 2000), run_id: "r10" }));
	expect(s.instavel()).toBe(true);

	const estavel = new Serie();
	estavel.registrar(amostra({ at_ms: 0, run_id: "x" }));
	t = 0;
	for (let i = 0; i < 10; i++) estavel.registrar(amostra({ at_ms: (t += 2000), run_id: `r${i}` }));
	for (let i = 0; i < 10; i++) estavel.registrar(amostra({ at_ms: (t += 2000), run_id: "r9" }));
	expect(estavel.instavel()).toBe(false);
});

test("um vão não conta como instabilidade", () => {
	const s = new Serie();
	let t = 0;
	for (let i = 0; i < 20; i++) s.registrar(amostra({ at_ms: (t += 60_000) }));
	expect(s.pontos().every((p) => p.taxas === null)).toBe(true);
	expect(s.instavel()).toBe(false);
});

test("serieDe devolve a mesma série para o mesmo host", () => {
	expect(serieDe("h1")).toBe(serieDe("h1"));
	expect(serieDe("h1")).not.toBe(serieDe("h2"));
});

test("maisChamados ordena e corta", () => {
	const porS = new Map([
		["get", 5],
		["set", 50],
		["scan", 1],
	]);
	const t = { at: 0, hitsPorS: null, missesPorS: null, acerto: null, expiradasPorS: null, despejadasPorS: null, comandosPorS: porS };
	expect(maisChamados(t, 2)).toEqual([
		{ nome: "set", porS: 50 },
		{ nome: "get", porS: 5 },
	]);
});

test("a janela mostra só os últimos 15 minutos antes da leitura mais nova", () => {
	const s = new Serie();
	for (let i = 0; i < 150; i++) s.registrar(amostra({ at_ms: i * 2000 }));
	const oitoHorasDepois = 8 * 60 * 60 * 1000;
	s.registrar(amostra({ at_ms: oitoHorasDepois }));
	expect(s.janela().map((p) => p.at)).toEqual([oitoHorasDepois]);
	expect(JANELA_MS).toBe(15 * 60 * 1000);
});
