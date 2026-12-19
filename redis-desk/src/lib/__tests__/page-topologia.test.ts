/**
 * A topologia (rótulo "cluster · N shards" na faixa) é do host ABERTO: some
 * ao trocar de host e ao desconectar, e uma resposta que chega atrasada, de
 * outro host, é descartada.
 */
import { render, screen } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";

vi.mock("$lib/api", () => ({
	errorMessage: (err: unknown) => String(err),
	listHosts: vi.fn(),
	onApprovalsChanged: vi.fn(() => Promise.resolve(() => {})),
	pendingApprovals: vi.fn(() => Promise.resolve([])),
	topology: vi.fn(),
}));
vi.mock("@tauri-apps/api/app", () => ({ getVersion: () => Promise.resolve("0.0.0") }));
vi.mock("$lib/atualizacao", () => ({
	INTERVALO_DE_BUSCA_MS: 3_600_000,
	oferecer: () => null,
	procurar: () => Promise.resolve(null),
}));
vi.mock("$lib/HostList.svelte", async () => ({
	default: (await import("./fixtures/HostListStub.svelte")).default,
}));
vi.mock("$lib/Workspace.svelte", async () => ({
	default: (await import("./fixtures/Vazio.svelte")).default,
}));
vi.mock("$lib/UpdateBanner.svelte", async () => ({
	default: (await import("./fixtures/Vazio.svelte")).default,
}));

import { listHosts, topology, type Host } from "$lib/api";
import { definirIdioma } from "$lib/i18n.svelte";
import Page from "../../routes/+page.svelte";

function host(id: string): Host {
	return { id, name: `Host ${id}`, addr: "127.0.0.1", port: 6379, db: 0, username: null, tls: false, env: "dev" };
}

/** Uma promessa que o teste resolve quando quiser. */
function adiada<T>() {
	let resolver!: (v: T) => void;
	const promessa = new Promise<T>((r) => (resolver = r));
	return { promessa, resolver };
}

const CLUSTER = { cluster: true, shards: 3 };

beforeEach(() => {
	definirIdioma("pt-BR");
	vi.mocked(listHosts).mockResolvedValue([host("a"), host("b")]);
	vi.mocked(topology).mockReset();
});

test("a topologia some ao trocar de host", async () => {
	const deB = adiada<typeof CLUSTER>();
	vi.mocked(topology).mockImplementation((id) =>
		id === "a" ? Promise.resolve(CLUSTER) : deB.promessa,
	);
	render(Page);
	const user = userEvent.setup();

	await user.click(await screen.findByTestId("abrir-a"));
	expect(await screen.findByTestId("env-band-cluster")).toHaveTextContent("cluster · 3 shards");

	// B ainda não respondeu: a faixa não pode seguir dizendo o que valia para A.
	await user.click(screen.getByTestId("abrir-b"));
	expect(screen.queryByTestId("env-band-cluster")).toBeNull();
});

test("a topologia some ao desconectar o host aberto", async () => {
	vi.mocked(topology).mockResolvedValue(CLUSTER);
	render(Page);
	const user = userEvent.setup();

	await user.click(await screen.findByTestId("abrir-a"));
	expect(await screen.findByTestId("env-band-cluster")).toBeInTheDocument();

	await user.click(screen.getByTestId("desconectar-a"));
	expect(screen.queryByTestId("env-band-cluster")).toBeNull();
});

test("resposta atrasada de outro host é descartada", async () => {
	const deA = adiada<typeof CLUSTER>();
	vi.mocked(topology).mockImplementation((id) =>
		id === "a" ? deA.promessa : Promise.resolve({ cluster: false, shards: 1 }),
	);
	render(Page);
	const user = userEvent.setup();

	await user.click(await screen.findByTestId("abrir-a"));
	await user.click(screen.getByTestId("abrir-b"));
	// A responde só agora, com B aberto: não vale para B.
	deA.resolver(CLUSTER);
	await deA.promessa;
	await new Promise((r) => setTimeout(r, 0));
	expect(screen.queryByTestId("env-band-cluster")).toBeNull();
});
