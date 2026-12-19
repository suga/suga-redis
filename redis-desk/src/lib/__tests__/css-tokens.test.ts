/**
 * Toda variável CSS usada sem recuo (`var(--x)`) tem de existir: uma que não
 * existe não dá erro em lugar nenhum — a propriedade só deixa de valer, e a
 * cor some em silêncio (foi o que aconteceu com `--muted`, que nunca existiu
 * em `app.css`).
 */
// @ts-expect-error type error without @types/node package
import { readdirSync, readFileSync } from "node:fs";

import { expect, test } from "vitest";

function fontes(): { caminho: string; texto: string }[] {
	const nomes: string[] = readdirSync("src", { recursive: true });
	return nomes
		.filter((nome) => /\.(svelte|css)$/.test(nome))
		.map((nome) => ({
			caminho: `src/${nome}`,
			texto: readFileSync(`src/${nome}`, "utf8"),
		}));
}

test("nenhum componente usa var(--muted), que não existe", () => {
	const usam = fontes()
		.filter(({ texto }) => texto.includes("var(--muted"))
		.map(({ caminho }) => caminho);
	expect(usam).toEqual([]);
});

test("toda variável CSS usada é definida em algum lugar, com ou sem recuo", () => {
	const todas = fontes();
	const definidas = new Set<string>();
	for (const { texto } of todas) {
		// `--x:` numa regra CSS ou num `style="--x: ..."`; `style:--x=`.
		for (const m of texto.matchAll(/(?:^|[\s;{"'])--([\w-]+)\s*:/g)) definidas.add(m[1]);
		for (const m of texto.matchAll(/style:--([\w-]+)/g)) definidas.add(m[1]);
	}
	const faltando: string[] = [];
	for (const { caminho, texto } of todas) {
		// Com ou sem recuo: um `var(--x, outra)` cujo --x não existe em lugar
		// nenhum vira sempre o recuo, e esconde que o token nunca foi criado
		// (foi assim que o erro técnico acabou pintado com o vermelho de
		// produção).
		for (const m of texto.matchAll(/var\(--([\w-]+)\s*[,)]/g)) {
			if (!definidas.has(m[1])) faltando.push(`${caminho}: --${m[1]}`);
		}
	}
	expect(faltando).toEqual([]);
});

/**
 * O vermelho `--prod` quer dizer uma coisa só: "você está em produção"
 * (CONTEXTO.md). Erro, falha e aviso têm a paleta própria (`--danger`).
 * Só pode usar `--prod` o que marca produção — e cada um está listado aqui,
 * para um uso novo ter de se justificar.
 */
const MARCAM_PRODUCAO = [
	// A faixa vermelha no topo do diálogo que só aparece em host de produção.
	"src/lib/ConfirmDialog.svelte",
];

test("só o que marca produção usa var(--prod)", () => {
	const usam = fontes()
		.filter(({ caminho }) => /^src\/(lib|routes)\/.*\.svelte$/.test(caminho))
		.filter(({ texto }) => texto.includes("var(--prod"))
		.map(({ caminho }) => caminho)
		.sort();
	expect(usam).toEqual([...MARCAM_PRODUCAO].sort());
});
