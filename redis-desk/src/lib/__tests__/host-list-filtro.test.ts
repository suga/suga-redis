import { cleanup, render, screen } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test, vi } from "vitest";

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

import type { Env, Host } from "$lib/api";
import HostList from "$lib/HostList.svelte";

afterEach(() => {
	localStorage.clear();
});

function host(id: string, env: Env, name: string, addr = "127.0.0.1"): Host {
	return { id, name, addr, port: 6379, db: 0, username: null, tls: false, env };
}

const hosts = [
	host("a", "prod", "Fila principal"),
	host("b", "homolog", "Loja", "loja.interno"),
	host("c", "prod", "Sessões"),
	host("d", "dev", "Local"),
];

function montar(lista: Host[] = hosts) {
	render(HostList, {
		props: {
			hosts: lista,
			selectedId: null,
			falhaExterna: null,
			onSelect: vi.fn(),
			onNew: vi.fn(),
			onEdit: vi.fn(),
			onChanged: vi.fn(),
			onDisconnected: vi.fn(),
		},
	});
}

function nomesVisiveis(): string[] {
	return screen.queryAllByTestId("host-nome").map((n) => n.textContent?.trim() ?? "");
}

function pilula(nome: RegExp) {
	return screen.getByRole("button", { name: nome });
}

test("pílula Homologação mostra só homolog", async () => {
	montar();
	await userEvent.click(pilula(/^Homolog/));
	expect(nomesVisiveis()).toEqual(["Loja"]);
	expect(pilula(/^Homolog/)).toHaveAttribute("aria-pressed", "true");
});

test("Cmd/Ctrl+clique soma ambientes", async () => {
	montar();
	const usuario = userEvent.setup();
	await usuario.click(pilula(/^Homolog/));
	await usuario.keyboard("{Meta>}");
	await usuario.click(pilula(/^Dev/));
	await usuario.keyboard("{/Meta}");
	expect(nomesVisiveis()).toEqual(["Loja", "Local"]);
});

test("pílula mostra a contagem do ambiente", () => {
	montar();
	expect(pilula(/^Produção/)).toHaveTextContent("2");
	expect(pilula(/^Todos/)).toHaveTextContent("4");
});

test("busca filtra por nome e endereço; Esc limpa", async () => {
	montar();
	const campo = screen.getByRole("searchbox", { name: "Filtrar hosts…" });
	await userEvent.type(campo, "sessoes");
	expect(nomesVisiveis()).toEqual(["Sessões"]);

	await userEvent.clear(campo);
	await userEvent.type(campo, "LOJA.INT");
	expect(nomesVisiveis()).toEqual(["Loja"]);

	await userEvent.keyboard("{Escape}");
	expect(campo).toHaveValue("");
	expect(nomesVisiveis()).toHaveLength(4);
});

test("filtro vazio mostra 'Nenhum host com esse filtro' e limpar restaura", async () => {
	montar();
	await userEvent.type(screen.getByRole("searchbox"), "nada disso");
	expect(screen.getByText("Nenhum host com esse filtro.")).toBeInTheDocument();
	expect(screen.queryByText("Cadastre um host para começar.")).not.toBeInTheDocument();

	await userEvent.click(screen.getByRole("button", { name: "Limpar filtro" }));
	expect(nomesVisiveis()).toHaveLength(4);
	expect(screen.getByRole("searchbox")).toHaveValue("");
});

test("sem hosts cadastrados continua 'Cadastre um host para começar.'", () => {
	montar([]);
	expect(screen.getByText("Cadastre um host para começar.")).toBeInTheDocument();
	expect(screen.queryByText("Nenhum host com esse filtro.")).not.toBeInTheDocument();
});

test("a escolha de pílula sobrevive a remontar o componente; a busca não", async () => {
	montar();
	await userEvent.click(pilula(/^Produção/));
	await userEvent.type(screen.getByRole("searchbox"), "fila");
	cleanup();

	montar();
	expect(pilula(/^Produção/)).toHaveAttribute("aria-pressed", "true");
	expect(screen.getByRole("searchbox")).toHaveValue("");
	expect(nomesVisiveis()).toEqual(["Fila principal", "Sessões"]);
});

test("host selecionado escondido pelo filtro reaparece (filtro é limpo)", async () => {
	const { rerender } = render(HostList, {
		props: {
			hosts,
			selectedId: null,
			falhaExterna: null,
			onSelect: vi.fn(),
			onNew: vi.fn(),
			onEdit: vi.fn(),
			onChanged: vi.fn(),
			onDisconnected: vi.fn(),
		},
	});
	await userEvent.click(pilula(/^Dev/));
	expect(nomesVisiveis()).toEqual(["Local"]);

	// Ex.: acabou de cadastrar um host de produção com a pílula Dev ligada.
	await rerender({ selectedId: "a" });
	expect(nomesVisiveis()).toContain("Fila principal");
	expect(pilula(/^Todos/)).toHaveAttribute("aria-pressed", "true");
});

test("o grupo de pílulas tem nome próprio, diferente da busca", () => {
	montar();
	expect(screen.getByRole("group", { name: "Ambientes" })).toBeInTheDocument();
});
