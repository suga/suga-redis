import { expect, test } from "vitest";

import { MINIMO_PARA_ESTIMAR, contagemEstimada as bruta } from "$lib/formato";

/** O Intl separa "290 mil" com espaço não separável; aqui só o texto importa. */
function contagemEstimada(vistas: number, fator: number | null) {
	const c = bruta(vistas, fator);
	return { ...c, texto: c.texto.replace(/\u00a0/g, " ") };
}

test("sem fator, a contagem é a exata de sempre", () => {
	expect(contagemEstimada(293_434, null)).toEqual({ texto: "293.434", estimada: false });
});

test("com a amostra, a contagem vira estimativa compacta, sem sinais", () => {
	// 40 vistas em 1.000 lidas de 7,2 milhões: ~4% do banco.
	expect(contagemEstimada(40, 7_215_120 / 1_000)).toEqual({ texto: "290 mil", estimada: true });
	expect(contagemEstimada(780, 7_200)).toEqual({ texto: "5,6 mi", estimada: true });
});

test("pouco visto mostra o que foi visto, sem '+', ainda marcado como estimativa", () => {
	// Um prefixo de 3 chaves visto uma vez no primeiro lote não pode virar
	// "7,2 mil": ele é só o que já apareceu.
	expect(contagemEstimada(1, 7_215)).toEqual({ texto: "1", estimada: true });
	expect(contagemEstimada(MINIMO_PARA_ESTIMAR - 1, 10).texto).toBe(`${MINIMO_PARA_ESTIMAR - 1}`);
});

test("fator de quem já leu tudo não inventa nada", () => {
	expect(contagemEstimada(25, 1)).toEqual({ texto: "25", estimada: false });
});
