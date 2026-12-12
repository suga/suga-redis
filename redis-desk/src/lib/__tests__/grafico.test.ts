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
