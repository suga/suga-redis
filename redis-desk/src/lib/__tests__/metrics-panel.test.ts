import { render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.mock("$lib/api", () => ({
	errorMessage: (err: unknown) => String(err),
	serverInfo: vi.fn(),
	slowlog: vi.fn(),
	listDbs: vi.fn(async () => []),
}));

import { listDbs, serverInfo, slowlog, type InfoSample } from "$lib/api";
import MetricsPanel from "$lib/MetricsPanel.svelte";

const info = vi.mocked(serverInfo);
const lentos = vi.mocked(slowlog);
const bancos = vi.mocked(listDbs);

let relogio = 0;
let seq = 0;
/** Um host novo por teste: a série de cada host vive no módulo. */
let hostId = "";

function amostra(partes: Partial<InfoSample> = {}): InfoSample {
	return {
		at_ms: (relogio += 2000),
		run_id: "a",
		server: "Redis 7.4.9",
		uptime_secs: 3600,
		role: "master",
		ops_per_sec: 120,
		used_memory: 4_000_000,
		maxmemory: 8_000_000,
		maxmemory_policy: "allkeys-lru",
		connected_clients: 3,
		blocked_clients: 0,
		input_kbps: 1,
		output_kbps: 2,
		keyspace_hits: 10,
		keyspace_misses: 1,
		expired_keys: 0,
		evicted_keys: 0,
		memory_dataset: 3_000_000,
		memory_overhead: 900_000,
		memory_scripts: 0,
		fragmentation: 1.1,
		commands: [],
		keyspace: [{ db: 0, keys: 42, expires: 4 }],
		...partes,
	};
}

function visibilidade(estado: "visible" | "hidden") {
	Object.defineProperty(document, "visibilityState", { value: estado, configurable: true });
	document.dispatchEvent(new Event("visibilitychange"));
}

beforeEach(() => {
	vi.useFakeTimers();
	hostId = `h${++seq}`;
	info.mockReset();
	lentos.mockReset();
	bancos.mockReset();
	info.mockImplementation(async () => amostra());
	lentos.mockImplementation(async () => []);
	bancos.mockImplementation(async () => []);
	visibilidade("visible");
});

afterEach(() => {
	vi.useRealTimers();
});

test("lê na hora e a cada 2 s", async () => {
	render(MetricsPanel, { props: { hostId, db: 0 } });
	await vi.advanceTimersByTimeAsync(0);
	expect(info).toHaveBeenCalledTimes(1);
	await vi.advanceTimersByTimeAsync(2000);
	expect(info).toHaveBeenCalledTimes(2);
});

test("não lê com a janela escondida, e volta a ler ao reaparecer", async () => {
	render(MetricsPanel, { props: { hostId, db: 0 } });
	await vi.advanceTimersByTimeAsync(0);
	visibilidade("hidden");
	await vi.advanceTimersByTimeAsync(10_000);
	expect(info).toHaveBeenCalledTimes(1);
	visibilidade("visible");
	await vi.advanceTimersByTimeAsync(0);
	expect(info).toHaveBeenCalledTimes(2);
});

test("nunca duas leituras em voo", async () => {
	info.mockImplementation(() => new Promise(() => {}));
	render(MetricsPanel, { props: { hostId, db: 0 } });
	await vi.advanceTimersByTimeAsync(6000);
	expect(info).toHaveBeenCalledTimes(1);
});

test("para ao desmontar", async () => {
	const { unmount } = render(MetricsPanel, { props: { hostId, db: 0 } });
	await vi.advanceTimersByTimeAsync(0);
	unmount();
	await vi.advanceTimersByTimeAsync(10_000);
	expect(info).toHaveBeenCalledTimes(1);
});

test("campo ausente diz que o servidor não informa, nunca zero", async () => {
	info.mockImplementation(async () => amostra({ used_memory: null, maxmemory: null }));
	render(MetricsPanel, { props: { hostId, db: 0 } });
	await vi.advanceTimersByTimeAsync(0);
	const cartao = screen.getByTestId("cartao-memoria");
	expect(cartao).toHaveTextContent("este servidor não informa");
	expect(cartao).not.toHaveTextContent(/\b0 B\b/);
});

test("slowlog recusado é perguntado uma vez só", async () => {
	lentos.mockImplementation(async () => null);
	render(MetricsPanel, { props: { hostId, db: 0 } });
	await vi.advanceTimersByTimeAsync(30_000);
	expect(lentos).toHaveBeenCalledTimes(1);
	expect(screen.getByTestId("lentos")).toHaveTextContent("este servidor não informa");
});

test("a contagem de chaves vem da leitura, sem passar pelo seletor de bancos", async () => {
	// No serverless o Rust completa o keyspace com o DBSIZE. A tela não
	// pergunta por fora: `listDbs` passa pelo registro de lentidão e, a
	// 750 ms por ida e volta, encheria a aba Logs.
	info.mockImplementation(async () => amostra({ keyspace: [{ db: 0, keys: 7_215_120, expires: null }] }));
	render(MetricsPanel, { props: { hostId, db: 0 } });
	await vi.advanceTimersByTimeAsync(0);
	expect(screen.getByTestId("bancos")).toHaveTextContent("7.215.120");
	expect(screen.getByTestId("bancos")).toHaveTextContent("este servidor não informa");

	// Nem quando a leitura vem sem keyspace nenhum.
	info.mockImplementation(async () => amostra({ keyspace: [] }));
	await vi.advanceTimersByTimeAsync(30_000);
	expect(bancos).not.toHaveBeenCalled();
});

test("sair e voltar à aba com o host travado não dispara uma segunda leitura", async () => {
	info.mockImplementation(() => new Promise(() => {}));
	lentos.mockImplementation(() => new Promise(() => {}));
	const primeira = render(MetricsPanel, { props: { hostId, db: 0 } });
	await vi.advanceTimersByTimeAsync(0);
	primeira.unmount();
	render(MetricsPanel, { props: { hostId, db: 0 } });
	await vi.advanceTimersByTimeAsync(30_000);
	expect(info).toHaveBeenCalledTimes(1);
});

test("despejo acende o aviso", async () => {
	let despejadas = 0;
	info.mockImplementation(async () => amostra({ evicted_keys: (despejadas += 10) }));
	render(MetricsPanel, { props: { hostId, db: 0 } });
	await vi.advanceTimersByTimeAsync(2000);
	expect(screen.getByTestId("aviso-despejo")).toBeInTheDocument();
});

test("fragmentação acima de 1,5 acende o aviso", async () => {
	info.mockImplementation(async () => amostra({ fragmentation: 2.3 }));
	render(MetricsPanel, { props: { hostId, db: 0 } });
	await vi.advanceTimersByTimeAsync(0);
	expect(screen.getByTestId("aviso-fragmentacao")).toBeInTheDocument();
});

test("contadores instáveis trocam os blocos dependentes pelo aviso", async () => {
	let n = 0;
	info.mockImplementation(async () => amostra({ run_id: `r${n++}`, ops_per_sec: 77 }));
	render(MetricsPanel, { props: { hostId, db: 0 } });
	await vi.advanceTimersByTimeAsync(2000 * 24);
	expect(screen.getAllByText(/não dá contadores estáveis/).length).toBeGreaterThan(0);
	expect(screen.getByTestId("cartao-ops")).toHaveTextContent("77");
});

test("falha de leitura mostra o erro e mantém o que já tinha", async () => {
	render(MetricsPanel, { props: { hostId, db: 0 } });
	await vi.advanceTimersByTimeAsync(0);
	info.mockImplementation(async () => {
		throw "não foi possível conectar";
	});
	await vi.advanceTimersByTimeAsync(2000);
	expect(screen.getByText(/não foi possível conectar/)).toBeInTheDocument();
	expect(screen.getByTestId("cartao-ops")).toHaveTextContent("120");
});
