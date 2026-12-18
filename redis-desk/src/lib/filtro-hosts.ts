import type { Env, Host } from "$lib/api";

/**
 * Filtro e ordem da lista de hosts, sem nada de tela: a `HostList` só liga
 * estas funções aos eventos. Ficam aqui para serem testadas sem montar o
 * componente.
 */

export const AMBIENTES: readonly Env[] = ["prod", "homolog", "dev"];

/** Onde a escolha de pílulas mora. Preferência de janela, como o `Divisor`. */
export const CHAVE_FILTRO = "suga-redis.filtro-ambientes";

/** Minúsculas, sem acento e sem espaço nas pontas: "Produção " → "producao". */
export function normalizar(texto: string): string {
	return texto
		.normalize("NFD")
		.replace(/\p{M}/gu, "")
		.toLowerCase()
		.trim();
}

/**
 * Os hosts que passam pelos dois filtros, na ordem em que vieram. Conjunto
 * de ambientes vazio = todos; a busca casa em qualquer posição do nome OU
 * do endereço.
 */
export function filtrarHosts(hosts: Host[], ambientes: ReadonlySet<Env>, busca: string): Host[] {
	const agulha = normalizar(busca);
	return hosts.filter(
		(h) =>
			(ambientes.size === 0 || ambientes.has(h.env)) &&
			(agulha === "" ||
				normalizar(h.name).includes(agulha) ||
				normalizar(h.addr).includes(agulha)),
	);
}

export function contarPorAmbiente(hosts: Host[]): Record<Env, number> {
	const contagem: Record<Env, number> = { prod: 0, homolog: 0, dev: 0 };
	for (const h of hosts) contagem[h.env] += 1;
	return contagem;
}

/**
 * Clique numa pílula. Sem `somar`, isola aquele ambiente — ou volta a
 * "todos" se ele já era o único escolhido. Com `somar` (Cmd/Ctrl), liga ou
 * desliga só ele.
 */
export function alternarAmbiente(atual: ReadonlySet<Env>, env: Env, somar: boolean): Set<Env> {
	if (!somar) {
		return atual.size === 1 && atual.has(env) ? new Set() : new Set([env]);
	}
	const proximo = new Set(atual);
	if (proximo.has(env)) proximo.delete(env);
	else proximo.add(env);
	// Os três ligados é o mesmo que "Todos" — e assim a pílula acende.
	return proximo.size === AMBIENTES.length ? new Set() : proximo;
}

/**
 * Move `id` para antes ou depois de `alvoId` na lista COMPLETA de ids. Com
 * filtro ativo, os hosts ocultos ficam exatamente onde estavam uns em
 * relação aos outros — só o movido troca de lugar.
 */
export function moverHost(
	ids: string[],
	id: string,
	alvoId: string,
	posicao: "antes" | "depois",
): string[] {
	if (id === alvoId) return [...ids];
	const sem = ids.filter((x) => x !== id);
	const alvo = sem.indexOf(alvoId);
	if (alvo === -1 || sem.length === ids.length) return [...ids];
	sem.splice(posicao === "antes" ? alvo : alvo + 1, 0, id);
	return sem;
}

/** O vizinho de `id` na lista filtrada, para o `Alt+↑/↓`. `null` nas pontas. */
export function vizinhoVisivel(visiveis: Host[], id: string, direcao: -1 | 1): string | null {
	const i = visiveis.findIndex((h) => h.id === id);
	if (i === -1) return null;
	return visiveis[i + direcao]?.id ?? null;
}

/** A escolha guardada; qualquer coisa estranha vira "todos", nunca exceção. */
export function lerFiltro(): Set<Env> {
	try {
		const bruto = JSON.parse(localStorage.getItem(CHAVE_FILTRO) ?? "[]");
		if (!Array.isArray(bruto)) return new Set();
		return new Set(AMBIENTES.filter((env) => bruto.includes(env)));
	} catch {
		return new Set();
	}
}

export function gravarFiltro(ambientes: ReadonlySet<Env>): void {
	try {
		localStorage.setItem(CHAVE_FILTRO, JSON.stringify([...ambientes]));
	} catch {
		// Armazenamento cheio ou bloqueado: o filtro vale só nesta abertura.
	}
}
