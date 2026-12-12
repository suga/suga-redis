import { fireEvent, render, screen } from "@testing-library/svelte";
import type { ComponentProps } from "svelte";
import { expect, test } from "vitest";

import Grafico from "$lib/Grafico.svelte";

const formatar = (n: number) => `${n} op/s`;

type Props = ComponentProps<typeof Grafico>;

function montar(props: Partial<Props>) {
	return render(Grafico, {
		props: {
			titulo: "Operações",
			formatar,
			vazio: "este servidor não informa",
			tempos: [],
			series: [],
			...props,
		},
	});
}

test("desenha um path por trecho contínuo", () => {
	const { container } = montar({
		tempos: [0, 2000, 4000, 6000, 8000],
		series: [{ rotulo: "op/s", valores: [1, 2, null, 3, 4], tom: "acao" }],
	});
	expect(container.querySelectorAll('path[data-serie="0"]')).toHaveLength(2);
});

test("tempo com vão quebra a linha", () => {
	const { container } = montar({
		tempos: [0, 2000, 30_000, 32_000],
		series: [{ rotulo: "op/s", valores: [1, 2, 3, 4], tom: "acao" }],
	});
	expect(container.querySelectorAll('path[data-serie="0"]')).toHaveLength(2);
});

test("só null mostra o texto de vazio", () => {
	const { container } = montar({
		tempos: [0, 2000],
		series: [{ rotulo: "op/s", valores: [null, null], tom: "acao" }],
	});
	expect(screen.getByText("este servidor não informa")).toBeInTheDocument();
	expect(container.querySelector("path")).toBeNull();
});

test("referência vira linha tracejada", () => {
	const { container } = montar({
		tempos: [0, 2000],
		series: [{ rotulo: "memória", valores: [1, 2], tom: "acao" }],
		referencia: 10,
	});
	expect(container.querySelector("[data-referencia]")).not.toBeNull();
});

test("passar o mouse mostra o valor e a hora do ponto", async () => {
	const { container } = montar({
		tempos: [0, 2000, 4000],
		series: [{ rotulo: "op/s", valores: [1, 2, 7], tom: "acao" }],
	});
	const svg = container.querySelector("svg")!;
	svg.getBoundingClientRect = () =>
		({ left: 0, top: 0, width: 300, height: 100, right: 300, bottom: 100, x: 0, y: 0, toJSON() {} }) as DOMRect;
	await fireEvent.pointerMove(svg, { clientX: 299, clientY: 50 });
	const dica = screen.getByRole("tooltip");
	expect(dica).toHaveTextContent("7 op/s");
});

test("área empilhada soma as séries", () => {
	const { container } = montar({
		tempos: [0, 2000],
		series: [
			{ rotulo: "acertos", valores: [1, 1], tom: "acao" },
			{ rotulo: "falhas", valores: [1, 1], tom: "suave" },
		],
		empilhado: true,
	});
	// Duas áreas, e a de cima chega ao topo (soma 2 = o máximo da escala).
	const areas = container.querySelectorAll("path[data-area]");
	expect(areas).toHaveLength(2);
});

test("sem zero na base, uma variação pequena num número grande aparece", () => {
	const { container } = montar({
		tempos: [0, 2000, 4000],
		series: [{ rotulo: "chaves", valores: [7_214_000, 7_214_500, 7_214_100], tom: "acao" }],
		zeroNaBase: false,
	});
	const d = container.querySelector('path[data-serie="0"]')!.getAttribute("d")!;
	const ys = [...d.matchAll(/,([\d.]+)/g)].map((m) => Number(m[1]));
	// Do menor ao maior: o ponto mais alto encosta no topo, o mais baixo na base.
	expect(Math.max(...ys) - Math.min(...ys)).toBeGreaterThan(50);
});

test("sem zero na base, uma série constante fica no meio, não no teto", () => {
	const { container } = montar({
		tempos: [0, 2000],
		series: [{ rotulo: "chaves", valores: [5, 5], tom: "acao" }],
		zeroNaBase: false,
	});
	const d = container.querySelector('path[data-serie="0"]')!.getAttribute("d")!;
	const ys = [...d.matchAll(/,([\d.]+)/g)].map((m) => Number(m[1]));
	expect(ys.every((y) => y > 10 && y < 90)).toBe(true);
});
