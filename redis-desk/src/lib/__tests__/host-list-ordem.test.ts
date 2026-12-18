import { fireEvent, render, screen } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.mock("$lib/api", async (importOriginal) => {
	const real = await importOriginal<typeof import("$lib/api")>();
	return {
		...real,
		connect: vi.fn(),
		disconnect: vi.fn(),
		testHost: vi.fn(),
		removeHost: vi.fn(),
		reorderHosts: vi.fn(),
	};
});

import { reorderHosts, type Env, type Host } from "$lib/api";
import HostList from "$lib/HostList.svelte";

const reordenou = vi.mocked(reorderHosts);

beforeEach(() => {
	reordenou.mockReset();
	reordenou.mockResolvedValue(undefined);
});

afterEach(() => {
	localStorage.clear();
});

function host(id: string, env: Env, name: string): Host {
	return { id, name, addr: "127.0.0.1", port: 6379, db: 0, username: null, tls: false, env };
}

const hosts = [host("a", "prod", "Alfa"), host("b", "homolog", "Beta"), host("c", "prod", "Gama")];

function montar() {
	const onChanged = vi.fn();
	render(HostList, {
		props: {
			hosts,
			selectedId: null,
			falhaExterna: null,
			onSelect: vi.fn(),
			onNew: vi.fn(),
			onEdit: vi.fn(),
			onChanged,
			onDisconnected: vi.fn(),
		},
	});
	return { onChanged };
}

function alcas() {
	return screen.getAllByRole("button", { name: "Arrastar para reordenar (Alt+↑/↓)" });
}

test("Alt+↓ na alça move para depois do próximo visível", async () => {
	const { onChanged } = montar();
	await userEvent.click(screen.getByRole("button", { name: /^Produção/ }));

	alcas()[0].focus();
	await userEvent.keyboard("{Alt>}{ArrowDown}{/Alt}");

	expect(reordenou).toHaveBeenCalledWith(["b", "c", "a"]);
	await vi.waitFor(() => expect(onChanged).toHaveBeenCalled());
});

test("Alt+↑ no primeiro visível não faz nada", async () => {
	montar();
	alcas()[0].focus();
	await userEvent.keyboard("{Alt>}{ArrowUp}{/Alt}");
	expect(reordenou).not.toHaveBeenCalled();
});

test("com busca preenchida a alça fica desabilitada", async () => {
	montar();
	await userEvent.type(screen.getByRole("searchbox"), "a");

	const alca = alcas()[0];
	expect(alca).toHaveAttribute("aria-disabled", "true");
	alca.focus();
	await userEvent.keyboard("{Alt>}{ArrowDown}{/Alt}");
	expect(reordenou).not.toHaveBeenCalled();
});

test("falha ao salvar mostra a mensagem", async () => {
	reordenou.mockRejectedValue("config");
	const { onChanged } = montar();

	alcas()[0].focus();
	await userEvent.keyboard("{Alt>}{ArrowDown}{/Alt}");

	expect(await screen.findByText("Não deu para salvar a nova ordem.")).toBeInTheDocument();
});

// --- arraste por ponteiro -------------------------------------------------
// jsdom não tem `elementFromPoint` nem layout: o teste diz qual linha está
// "sob o ponteiro" e dá a cada linha uma caixa de 0 a 100 px de altura.
function sobAPonteira(id: string | null) {
	Object.defineProperty(document, "elementFromPoint", {
		configurable: true,
		value: () => (id ? document.querySelector(`li[data-id="${id}"]`) : null),
	});
}

function caixas() {
	for (const li of document.querySelectorAll("li[data-id]")) {
		(li as HTMLElement).getBoundingClientRect = () =>
			({ top: 0, height: 100, bottom: 100, left: 0, right: 100, width: 100 }) as DOMRect;
	}
}

test("arrastar e soltar na metade de baixo põe depois do alvo", async () => {
	montar();
	caixas();
	const alca = alcas()[0];
	await fireEvent.pointerDown(alca, { button: 0, pointerId: 1 });
	sobAPonteira("c");
	await fireEvent.pointerMove(alca, { pointerId: 1, clientX: 10, clientY: 80 });
	await fireEvent.pointerUp(alca, { pointerId: 1 });
	await fireEvent(alca, new Event("lostpointercapture"));

	expect(reordenou).toHaveBeenCalledTimes(1);
	expect(reordenou).toHaveBeenCalledWith(["b", "c", "a"]);
});

test("soltar fora da lista não salva nada", async () => {
	montar();
	caixas();
	const alca = alcas()[0];
	await fireEvent.pointerDown(alca, { button: 0, pointerId: 1 });
	sobAPonteira(null);
	await fireEvent.pointerMove(alca, { pointerId: 1, clientX: 10, clientY: 80 });
	await fireEvent.pointerUp(alca, { pointerId: 1 });
	expect(reordenou).not.toHaveBeenCalled();
});

test("perder a captura sem soltar o botão cancela, não solta", async () => {
	montar();
	caixas();
	const alca = alcas()[0];
	await fireEvent.pointerDown(alca, { button: 0, pointerId: 1 });
	sobAPonteira("c");
	await fireEvent.pointerMove(alca, { pointerId: 1, clientX: 10, clientY: 20 });
	await fireEvent(alca, new Event("lostpointercapture"));
	await fireEvent.pointerUp(alca, { pointerId: 1 });
	expect(reordenou).not.toHaveBeenCalled();
});

test("falha ao salvar recarrega a lista e a mensagem some no próximo sucesso", async () => {
	reordenou.mockRejectedValueOnce("config");
	const { onChanged } = montar();

	alcas()[0].focus();
	await userEvent.keyboard("{Alt>}{ArrowDown}{/Alt}");
	expect(await screen.findByText("Não deu para salvar a nova ordem.")).toBeInTheDocument();
	expect(onChanged).toHaveBeenCalledTimes(1);

	alcas()[0].focus();
	await userEvent.keyboard("{Alt>}{ArrowDown}{/Alt}");
	await vi.waitFor(() =>
		expect(screen.queryByText("Não deu para salvar a nova ordem.")).not.toBeInTheDocument(),
	);
});

test("Alt+↓ duas vezes antes de a lista recarregar anda duas posições", async () => {
	reordenou.mockImplementation(() => new Promise(() => {}));
	montar();

	alcas()[0].focus();
	await userEvent.keyboard("{Alt>}{ArrowDown}{/Alt}");
	// O foco acompanha a linha movida: a alça de "Alfa" agora é a segunda.
	screen.getAllByRole("button", { name: "Arrastar para reordenar (Alt+↑/↓)" })[1].focus();
	await userEvent.keyboard("{Alt>}{ArrowDown}{/Alt}");

	expect(reordenou).toHaveBeenNthCalledWith(1, ["b", "a", "c"]);
	expect(reordenou).toHaveBeenNthCalledWith(2, ["b", "c", "a"]);
});

test("arrastar perto da borda de baixo rola a lista", async () => {
	montar();
	caixas();
	const ul = document.querySelector("ul") as HTMLElement;
	ul.getBoundingClientRect = () =>
		({ top: 0, bottom: 300, height: 300, left: 0, right: 100, width: 100 }) as DOMRect;
	const rolou = vi.fn();
	ul.scrollBy = rolou as unknown as typeof ul.scrollBy;

	const alca = alcas()[0];
	await fireEvent.pointerDown(alca, { button: 0, pointerId: 1 });
	sobAPonteira("c");
	await fireEvent.pointerMove(alca, { pointerId: 1, clientX: 10, clientY: 295 });
	expect(rolou).toHaveBeenCalled();
	expect(rolou.mock.calls[0][0].top).toBeGreaterThan(0);
});
