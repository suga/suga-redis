/**
 * O diálogo que fica entre uma pessoa e apagar tudo que há sob um prefixo.
 *
 * A trava de produção não mora aqui — ela mora em `commands.rs`, onde um
 * botão não pode esquecer de perguntar. O que mora aqui é a outra metade do
 * consentimento informado: é desta tela que a pessoa aprende o que está
 * prestes a fazer. Por isso os testes cobram texto, e não só retorno de
 * função — um diálogo que engana não falha alto, devolve uma decisão errada
 * com toda a confiança.
 */
// O peso do aviso de tipo sem volta é conferido na fonte (ver o último teste).
// @ts-expect-error type error without @types/node package
import { readFileSync } from "node:fs";

import { render, screen } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { expect, test, vi } from "vitest";

import DeletePrefixDialog from "$lib/DeletePrefixDialog.svelte";
import { MAX_BACKUP_BYTES, MAX_ENUMERATED, MAX_INDEXED_KEYS } from "$lib/api";
import type { BackupRequest, EnumerationHandle, Host } from "$lib/api";

function hostDe(partes: Partial<Host> = {}): Host {
	return {
		id: "h1",
		name: "Redis pedidos",
		addr: "10.0.0.5",
		port: 6379,
		db: 0,
		username: null,
		tls: true,
		env: "prod",
		...partes,
	};
}

function enumeracaoDe(partes: Partial<EnumerationHandle> = {}): EnumerationHandle {
	return {
		id: "enum-1",
		// Os três números não se derivam um do outro de propósito: `count`
		// não é a soma de `kinds`, e `unrestorable` não é o balde de `set`.
		// Uma implementação que somasse os baldes em vez de ler o campo
		// desenharia outros dígitos, e o teste morderia.
		count: 12_345,
		kinds: [
			["string", 9_001],
			["set", 211],
		],
		truncated: false,
		unrestorable: 0,
		...partes,
	};
}

interface Partes {
	host?: Host;
	db?: number;
	prefixos?: string[];
	enumeracao?: EnumerationHandle | null;
	progresso?: { scanned: number; total: number } | null;
	apagados?: number | null;
	lidos?: number | null;
	onConfirmar?: (backup: BackupRequest, nomeDigitado: string | null) => void;
	onCancelar?: () => void;
}

function montar(partes: Partes = {}) {
	const onConfirmar = partes.onConfirmar ?? vi.fn();
	const onCancelar = partes.onCancelar ?? vi.fn();
	render(DeletePrefixDialog, {
		props: {
			host: partes.host ?? hostDe(),
			db: partes.db ?? 0,
			prefixos: partes.prefixos ?? ["sessao:"],
			enumeracao: partes.enumeracao === undefined ? enumeracaoDe() : partes.enumeracao,
			progresso: partes.progresso ?? null,
			apagados: partes.apagados ?? null,
			lidos: partes.lidos ?? null,
			onConfirmar,
			onCancelar,
		},
	});
	return { onConfirmar, onCancelar };
}

/** O host fora de produção, para os testes que não são sobre a trava. */
const DEV = hostDe({ env: "dev" });

test("mostra a contagem da enumeração, não a da árvore", () => {
	montar({ host: DEV, enumeracao: enumeracaoDe({ count: 12_345 }) });

	const dialogo = screen.getByRole("dialog");
	expect(dialogo).toHaveTextContent("12.345");
	// E diz de onde esse número veio: a varredura de agora, não o número
	// guardado na árvore — é essa diferença que faz a enumeração existir.
	expect(dialogo).toHaveTextContent("conferidas agora");
});

test("a opção de cópia vem desmarcada", async () => {
	// A cópia lê o valor de cada chave antes do UNLINK — em prefixo grande é
	// ela, e não a exclusão, que faz a janela demorar. Quem quer a rede de
	// segurança pede; o padrão é apagar rápido.
	const user = userEvent.setup();
	const { onConfirmar } = montar({ host: DEV });

	expect(screen.getByLabelText("Guardar uma cópia no histórico antes de apagar")).not.toBeChecked();
	expect(screen.getByText(/não há volta atrás/)).toBeInTheDocument();

	await user.click(
		screen.getByRole("button", { name: "Apagar 12.345 chaves sem volta atrás" }),
	);
	expect(onConfirmar).toHaveBeenCalledWith("none", null);
});

test("marcar a cópia troca o texto do botão e apaga o irreversível", async () => {
	const user = userEvent.setup();
	const { onConfirmar } = montar({ host: DEV });

	expect(screen.getByText(/não há volta atrás/)).toBeInTheDocument();

	await user.click(screen.getByLabelText("Guardar uma cópia no histórico antes de apagar"));

	expect(screen.queryByText(/não há volta atrás/)).toBeNull();
	expect(
		screen.queryByRole("button", { name: "Apagar 12.345 chaves sem volta atrás" }),
	).toBeNull();

	await user.click(screen.getByRole("button", { name: "Apagar 12.345 chaves" }));
	expect(onConfirmar).toHaveBeenCalledWith("inline", null);
});

test("avisa quantas são de tipo sem volta atrás, mesmo com a cópia marcada", async () => {
	const user = userEvent.setup();
	montar({ host: DEV, enumeracao: enumeracaoDe({ unrestorable: 337 }) });

	// Com a cópia marcada — é justamente o caso em que a pessoa se acha
	// coberta e não está.
	await user.click(screen.getByLabelText("Guardar uma cópia no histórico antes de apagar"));
	expect(screen.getByLabelText("Guardar uma cópia no histórico antes de apagar")).toBeChecked();

	const aviso = screen.getByText(/não recria/);
	// 337, o campo — não 211, o balde de `set` que está em `kinds`.
	expect(aviso).toHaveTextContent("337");
	expect(aviso).not.toHaveTextContent("211");
	expect(aviso).toHaveTextContent("nem com a cópia");
});

test("em prod o botão fica travado até o nome do host bater exatamente", async () => {
	const user = userEvent.setup();
	const { onConfirmar } = montar({ host: hostDe({ env: "prod", name: "Redis pedidos" }) });

	const apagar = screen.getByRole("button", { name: "Apagar 12.345 chaves sem volta atrás" });
	expect(apagar).toBeDisabled();

	const campo = screen.getByLabelText("Digite o nome do host para apagar");

	await user.type(campo, "redis pedidos");
	expect(apagar).toBeDisabled();

	// Nem um espaço a mais: a comparação é byte a byte, e aparar o que foi
	// digitado seria decidir pela pessoa que ela quis dizer outra coisa.
	await user.clear(campo);
	await user.type(campo, "Redis pedidos ");
	expect(apagar).toBeDisabled();

	await user.clear(campo);
	await user.type(campo, "Redis pedidos");
	expect(apagar).toBeEnabled();

	await user.click(apagar);
	expect(onConfirmar).toHaveBeenCalledWith("none", "Redis pedidos");
});

test("fora de prod não pede nome nenhum", async () => {
	const user = userEvent.setup();
	const { onConfirmar } = montar({ host: hostDe({ env: "homolog" }) });

	expect(screen.queryByLabelText("Digite o nome do host para apagar")).toBeNull();

	const apagar = screen.getByRole("button", { name: "Apagar 12.345 chaves sem volta atrás" });
	expect(apagar).toBeEnabled();

	await user.click(apagar);
	expect(onConfirmar).toHaveBeenCalledWith("none", null);
});

test("acima do teto oferece gravar em arquivo e não oferece a cópia embutida", async () => {
	const user = userEvent.setup();
	const { onConfirmar } = montar({
		host: DEV,
		enumeracao: enumeracaoDe({ count: 100_000, truncated: true }),
	});

	const arquivo = screen.getByLabelText("Gravar uma cópia em arquivo antes de apagar");
	expect(arquivo).not.toBeChecked();
	expect(screen.queryByLabelText("Guardar uma cópia no histórico antes de apagar")).toBeNull();
	// E diz por quê, com uma frase da própria ressalva: "100.000" sozinho
	// já viria da contagem e do rótulo do botão, e passaria mesmo se a
	// ressalva inteira sumisse da tela.
	expect(screen.getByText(/parou no teto/)).toBeInTheDocument();

	await user.click(arquivo);
	await user.click(screen.getByRole("button", { name: "Apagar 100.000 chaves" }));
	expect(onConfirmar).toHaveBeenCalledWith("file", null);
});

test("acima do teto avisa que vão sobrar chaves e que a operação se repete", () => {
	// O item do menu promete "Apagar tudo sob este prefixo…", e com a
	// varredura cortada isso não vai acontecer. A ressalva do teto falava
	// só da CÓPIA — o tamanho dela, para onde ela vai —, e em lugar nenhum
	// alguém dizia que o prefixo continua com chaves por baixo. O
	// anti-objetivo é explícito: sobrar chave em silêncio é pior que falhar
	// alto.
	montar({
		host: DEV,
		enumeracao: enumeracaoDe({ count: 100_000, truncated: true }),
	});

	const ressalva = screen.getByText(/parou no teto/);
	expect(ressalva).toHaveTextContent(/continuam no banco/);
	expect(ressalva).toHaveTextContent(/repita a operação/i);
});

test("a frase da leitura da cópia conta as chaves retratadas, não as apagadas", () => {
	// A fase longa: uma ida e volta por chave, antes de a primeira sair.
	// A janela mostrava "0 chaves apagadas" durante ela inteira, parada —
	// indistinguível de travada para quem está olhando.
	montar({
		host: DEV,
		enumeracao: enumeracaoDe({ count: 12_345 }),
		apagados: 0,
		lidos: 4_000,
	});

	const andamento = screen.getByTestId("andamento-apagar");
	expect(andamento).toHaveTextContent("Lendo a cópia: 4.000 de 12.345 chaves");
	// E NUNCA pelo canal do apagar: dizer "4.000 chaves apagadas" com zero
	// apagadas é pior que o número parado que estava aqui antes.
	expect(andamento).not.toHaveTextContent(/apagadas/);
});

test("o primeiro andamento do apagar toma o lugar da frase da leitura", () => {
	montar({
		host: DEV,
		enumeracao: enumeracaoDe({ count: 12_345 }),
		apagados: 500,
		lidos: 12_345,
	});

	const andamento = screen.getByTestId("andamento-apagar");
	expect(andamento).toHaveTextContent("500 chaves apagadas");
	expect(andamento).not.toHaveTextContent(/Lendo a cópia/);
});

test("sem cópia não há frase de leitura nenhuma", () => {
	// Quem escolheu apagar sem cópia não passa pela fase dos retratos, e
	// `lidos` fica nulo: a janela volta a mostrar só o que saiu.
	montar({ host: DEV, apagados: 0, lidos: null });

	expect(screen.getByTestId("andamento-apagar")).toHaveTextContent("0 chaves apagadas");
});

test("mostra o carimbo de ambiente e o banco", () => {
	montar({ db: 7, prefixos: ["sessao:"] });

	const dialogo = screen.getByRole("dialog");
	expect(dialogo).toHaveTextContent("PRODUÇÃO");
	expect(dialogo).toHaveTextContent("Redis pedidos");
	expect(screen.getByText("7")).toBeInTheDocument();
	expect(screen.getByText("sessao:")).toBeInTheDocument();
});

test("lista até cinco prefixos e diz quantos ficaram de fora", () => {
	montar({
		host: DEV,
		prefixos: ["a:", "b:", "c:", "d:", "e:", "f:", "g:"],
	});

	const dialogo = screen.getByRole("dialog");
	for (const prefixo of ["a:", "b:", "c:", "d:", "e:"]) {
		expect(screen.getByText(prefixo)).toBeInTheDocument();
	}
	expect(screen.queryByText("f:")).toBeNull();
	expect(dialogo).toHaveTextContent("e mais 2");
});

test("enquanto varre, mostra o progresso e nenhum botão de confirmar", () => {
	montar({
		host: DEV,
		enumeracao: null,
		progresso: { scanned: 4_000, total: 50_000 },
	});

	const andamento = screen.getByRole("status");
	expect(andamento).toHaveTextContent("4.000");
	expect(andamento).toHaveTextContent("50.000");

	expect(screen.queryByRole("button", { name: /^Apagar/ })).toBeNull();
	expect(screen.getByRole("button", { name: "Cancelar" })).toBeInTheDocument();
});

test("cancelar durante o apagar chama onCancelar", async () => {
	const user = userEvent.setup();
	const { onCancelar } = montar({ host: DEV, apagados: 500 });

	expect(screen.getByTestId("andamento-apagar")).toHaveTextContent("500");
	// A decisão já foi tomada: não dá para tomá-la de novo no meio.
	expect(
		screen.getByRole("button", { name: "Apagar 12.345 chaves sem volta atrás" }),
	).toBeDisabled();

	await user.click(screen.getByRole("button", { name: "Cancelar" }));
	expect(onCancelar).toHaveBeenCalledOnce();
});

test("o foco começa em Cancelar e Escape cancela", async () => {
	const user = userEvent.setup();
	const { onCancelar } = montar({ host: DEV });

	// A saída segura é a que já está sob o dedo.
	expect(screen.getByRole("button", { name: "Cancelar" })).toHaveFocus();

	await user.keyboard("{Escape}");
	expect(onCancelar).toHaveBeenCalledOnce();
});

test("o aviso de tipo sem volta tem o mesmo peso do irreversível", () => {
	// O vitest não aplica o CSS do componente — `getComputedStyle` aqui não
	// enxerga a regra —, então ela é conferida na fonte. A frase que
	// CONTRADIZ o que a pessoa acredita (a cópia está marcada e estas chaves
	// não voltam assim mesmo) não pode ser mais apagada que a que só
	// confirma uma escolha que ela acabou de fazer.
	const fonte = readFileSync("src/lib/DeletePrefixDialog.svelte", "utf8");
	const regra = /\.sem-volta,\s*\n\s*\.irreversivel\s*\{/.exec(fonte);
	expect(regra).not.toBeNull();

	const corpo = fonte.slice(regra!.index, fonte.indexOf("}", regra!.index));
	expect(corpo).toMatch(/font-weight: 600/);
	expect(corpo).toMatch(/border-left/);
	// E o degrau é peso e traço, nunca a cor do ambiente nem caixa alta.
	expect(corpo).not.toMatch(/--prod/);
	expect(corpo).not.toMatch(/uppercase/);
});

test("o teto de chaves citado na frase é o mesmo que o Rust aplica", () => {
	// Mesma razão do teste irmão abaixo, e a invariante que o `CONTEXTO.md`
	// escreve: número que vive dos dois lados da fronteira do Tauri tem
	// teste que compara os dois. Este estava digitado como prosa em três
	// catálogos, sem constante e sem teste — mudar o teto no Rust deixaria
	// os três idiomas mentindo sobre o número que acabou de cortar a
	// varredura, em silêncio.
	const fonte = readFileSync("src-tauri/src/core/bulk.rs", "utf8");
	const achado = /pub const MAX_ENUMERATED: usize = ([^;]+);/.exec(fonte);
	expect(achado).not.toBeNull();

	expect(numeroDoRust(achado![1])).toBe(MAX_ENUMERATED);
});

test("o teto do índice citado na tela é o mesmo que o Rust aplica", () => {
	const fonte = readFileSync("src-tauri/src/core/index.rs", "utf8");
	const achado = /pub const MAX_INDEXED_KEYS: u64 = ([^;]+);/.exec(fonte);
	expect(achado).not.toBeNull();

	expect(numeroDoRust(achado![1])).toBe(MAX_INDEXED_KEYS);
});

/**
 * Converte uma expressão de constante do Rust ("64 * 1024 * 1024",
 * "100_000") no número que ela vale — multiplicando à mão, sem `eval`.
 */
function numeroDoRust(expressao: string): number {
	return expressao
		.split("*")
		.map((parte) => Number(parte.trim().replace(/_/g, "")))
		.reduce((a, b) => a * b);
}

test("o teto citado na frase é o mesmo teto que o Rust aplica", () => {
	// A frase da recusa diz quantos MB não couberam. Esse número tem que
	// ser o que de fato recusou a cópia — um literal na tela andaria sozinho
	// no dia em que o Rust mudasse, e a tela passaria a mentir em silêncio,
	// porque nada quebra quando só a prosa está errada.
	const fonte = readFileSync("src-tauri/src/core/history.rs", "utf8");
	const achado = /pub const MAX_BACKUP_BYTES: usize = ([^;]+);/.exec(fonte);
	expect(achado).not.toBeNull();

	expect(numeroDoRust(achado![1])).toBe(MAX_BACKUP_BYTES);
});
