import { expect, test } from "vitest";

import { MINIMO_PARA_ESTIMAR, contagemEstimada } from "$lib/formato";

test("sem fator, a contagem é a exata de sempre", () => {
	expect(contagemEstimada(293_434, null)).toBe("293.434");
});

test("com a amostra, a contagem vira estimativa de dois algarismos", () => {
	// 4% de 7,2 milhões: 288 mil vistas não, 40 vistas em 1.000 lidas.
	expect(contagemEstimada(40, 7_215_120 / 1_000)).toBe("≈ 290.000");
});

test("pouco visto não vira estimativa: é um piso", () => {
	// Um prefixo de 3 chaves visto uma vez no primeiro lote não pode virar
	// "≈ 7.200" — ele é só "pelo menos 1".
	expect(contagemEstimada(1, 7_215)).toBe("1+");
	expect(contagemEstimada(MINIMO_PARA_ESTIMAR - 1, 10)).toBe(`${MINIMO_PARA_ESTIMAR - 1}+`);
});

test("fator de quem já leu tudo não inventa nada", () => {
	expect(contagemEstimada(25, 1)).toBe("25");
});
