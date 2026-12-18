import { afterEach, expect, test, vi } from "vitest";

import type { Env, Host } from "$lib/api";
import {
	CHAVE_FILTRO,
	alternarAmbiente,
	contarPorAmbiente,
	filtrarHosts,
	gravarFiltro,
	lerFiltro,
	moverHost,
	vizinhoVisivel,
} from "$lib/filtro-hosts";

function host(id: string, env: Env, name = id, addr = "127.0.0.1"): Host {
	return { id, name, addr, port: 6379, db: 0, username: null, tls: false, env };
}

const lista = [
	host("p1", "prod", "Produção API", "cache.interno"),
	host("h1", "homolog", "Loja"),
	host("p2", "prod", "Fila"),
	host("d1", "dev", "Local", "localhost"),
	host("p3", "prod", "Sessões"),
];

afterEach(() => {
	localStorage.clear();
	vi.restoreAllMocks();
});

test("filtra por ambiente e mantém a ordem", () => {
	expect(filtrarHosts(lista, new Set<Env>(["prod"]), "").map((h) => h.id)).toEqual([
		"p1",
		"p2",
		"p3",
	]);
});

test("conjunto vazio mostra todos", () => {
	expect(filtrarHosts(lista, new Set(), "")).toHaveLength(5);
});

test("busca casa nome ou endereço, sem caixa nem acento", () => {
	expect(filtrarHosts(lista, new Set(), "producao").map((h) => h.id)).toEqual(["p1"]);
	expect(filtrarHosts(lista, new Set(), "LOCALHOST").map((h) => h.id)).toEqual(["d1"]);
	expect(filtrarHosts(lista, new Set(), "  sessoes ").map((h) => h.id)).toEqual(["p3"]);
});

test("busca e ambiente combinam (E)", () => {
	expect(filtrarHosts(lista, new Set<Env>(["dev"]), "loja")).toEqual([]);
	expect(filtrarHosts(lista, new Set<Env>(["homolog"]), "loja").map((h) => h.id)).toEqual([
		"h1",
	]);
});

test("contarPorAmbiente conta cada ambiente, inclusive zero", () => {
	expect(contarPorAmbiente([host("a", "prod")])).toEqual({ prod: 1, homolog: 0, dev: 0 });
});

test("alternarAmbiente: clique simples isola, repetir limpa", () => {
	const so = alternarAmbiente(new Set<Env>(["prod", "dev"]), "homolog", false);
	expect([...so]).toEqual(["homolog"]);
	expect(alternarAmbiente(so, "homolog", false).size).toBe(0);
});

test("alternarAmbiente: somar liga e desliga", () => {
	const dois = alternarAmbiente(new Set<Env>(["prod"]), "dev", true);
	expect(new Set(dois)).toEqual(new Set(["prod", "dev"]));
	expect([...alternarAmbiente(dois, "prod", true)]).toEqual(["dev"]);
});

test("moverHost com ocultos: ocultos não mudam de posição relativa", () => {
	const ids = ["p1", "h1", "p2", "d1", "p3"];
	expect(moverHost(ids, "p3", "p1", "antes")).toEqual(["p3", "p1", "h1", "p2", "d1"]);
	expect(moverHost(ids, "p1", "p2", "depois")).toEqual(["h1", "p2", "p1", "d1", "p3"]);
	expect(moverHost(ids, "p2", "p2", "antes")).toEqual(ids);
	expect(ids).toEqual(["p1", "h1", "p2", "d1", "p3"]);
});

test("vizinhoVisivel pula ocultos e devolve null nas pontas", () => {
	const visiveis = filtrarHosts(lista, new Set<Env>(["prod"]), "");
	expect(vizinhoVisivel(visiveis, "p1", 1)).toBe("p2");
	expect(vizinhoVisivel(visiveis, "p2", -1)).toBe("p1");
	expect(vizinhoVisivel(visiveis, "p1", -1)).toBeNull();
	expect(vizinhoVisivel(visiveis, "p3", 1)).toBeNull();
});

test("lerFiltro tolera lixo e storage que lança", () => {
	localStorage.setItem(CHAVE_FILTRO, "x{");
	expect(lerFiltro().size).toBe(0);

	localStorage.setItem(CHAVE_FILTRO, '["prod","marte"]');
	expect([...lerFiltro()]).toEqual(["prod"]);

	localStorage.setItem(CHAVE_FILTRO, '{"prod":true}');
	expect(lerFiltro().size).toBe(0);

	vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
		throw new Error("bloqueado");
	});
	expect(lerFiltro().size).toBe(0);
});

test("gravarFiltro e lerFiltro fazem ida e volta, e gravar não lança", () => {
	gravarFiltro(new Set<Env>(["homolog", "dev"]));
	expect(new Set(lerFiltro())).toEqual(new Set(["homolog", "dev"]));

	vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
		throw new Error("cheio");
	});
	expect(() => gravarFiltro(new Set<Env>(["prod"]))).not.toThrow();
});

test("normalizar tira acento mas não outros sinais", async () => {
	const { normalizar } = await import("$lib/filtro-hosts");
	expect(normalizar("a^b`c")).toBe("a^b`c");
	expect(normalizar("Ação")).toBe("acao");
});

test("ligar os três ambientes equivale a Todos", () => {
	const dois = new Set<Env>(["prod", "homolog"]);
	expect(alternarAmbiente(dois, "dev", true).size).toBe(0);
});
