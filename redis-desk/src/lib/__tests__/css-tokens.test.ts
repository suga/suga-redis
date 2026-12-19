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

test("toda variável CSS usada sem recuo é definida em algum lugar", () => {
	const todas = fontes();
	const definidas = new Set<string>();
	for (const { texto } of todas) {
		// `--x:` numa regra CSS ou num `style="--x: ..."`; `style:--x=`.
		for (const m of texto.matchAll(/(?:^|[\s;{"'])--([\w-]+)\s*:/g)) definidas.add(m[1]);
		for (const m of texto.matchAll(/style:--([\w-]+)/g)) definidas.add(m[1]);
	}
	const faltando: string[] = [];
	for (const { caminho, texto } of todas) {
		// Só `var(--x)` sem vírgula: com recuo, a ausência é prevista.
		for (const m of texto.matchAll(/var\(--([\w-]+)\s*\)/g)) {
			if (!definidas.has(m[1])) faltando.push(`${caminho}: --${m[1]}`);
		}
	}
	expect(faltando).toEqual([]);
});
