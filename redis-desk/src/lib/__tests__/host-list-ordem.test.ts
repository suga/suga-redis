import { render, screen } from "@testing-library/svelte";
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

test("falha ao salvar mostra 'Não deu para salvar a nova ordem.' e não chama onChanged", async () => {
	reordenou.mockRejectedValue("config");
	const { onChanged } = montar();

	alcas()[0].focus();
	await userEvent.keyboard("{Alt>}{ArrowDown}{/Alt}");

	expect(await screen.findByText("Não deu para salvar a nova ordem.")).toBeInTheDocument();
	expect(onChanged).not.toHaveBeenCalled();
});
