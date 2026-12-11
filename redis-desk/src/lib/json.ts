/**
 * Realce e validação de JSON para o editor de string.
 *
 * Sem biblioteca: o que precisamos é um analisador de UM formato conhecido,
 * e trazer um destacador de sintaxe inteiro para colorir quatro tipos de
 * token custaria mais do que resolve.
 */

import { t } from "$lib/i18n.svelte";

/** Um pedaço do texto, com o papel dele — ou `null` para pontuação e espaço. */
export interface TokenJson {
	classe: "chave" | "texto" | "numero" | "booleano" | "nulo" | null;
	texto: string;
}

/**
 * Casa, nesta ordem: string (seguida ou não de `:`, que a torna uma chave),
 * número, booleano e nulo.
 *
 * A string vem PRIMEIRO de propósito. O motor varre da esquerda para a
 * direita, então uma aspa inicia o casamento da string e consome até a aspa
 * de fechamento — e com isso um `true` ou um `42` escrito DENTRO de um valor
 * de texto não é colorido como se fosse um literal.
 */
const PADRAO = /("(?:\\.|[^"\\])*")(\s*:)?|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)|(true|false)|(null)/g;

/** Parte o texto nos pedaços que a tela vai colorir. */
export function realcarJson(texto: string): TokenJson[] {
	const tokens: TokenJson[] = [];
	let ultimo = 0;

	for (const casamento of texto.matchAll(PADRAO)) {
		const em = casamento.index ?? 0;
		if (em > ultimo) {
			tokens.push({ classe: null, texto: texto.slice(ultimo, em) });
		}

		const [inteiro, str, doisPontos, numero, booleano, nulo] = casamento;
		if (str !== undefined) {
			tokens.push({ classe: doisPontos ? "chave" : "texto", texto: str });
			if (doisPontos) tokens.push({ classe: null, texto: doisPontos });
		} else if (numero !== undefined) {
			tokens.push({ classe: "numero", texto: numero });
		} else if (booleano !== undefined) {
			tokens.push({ classe: "booleano", texto: booleano });
		} else if (nulo !== undefined) {
			tokens.push({ classe: "nulo", texto: nulo });
		}

		ultimo = em + inteiro.length;
	}

	if (ultimo < texto.length) {
		tokens.push({ classe: null, texto: texto.slice(ultimo) });
	}
	return tokens;
}

/** O texto tem cara de JSON? Só então vale cobrar que ele seja JSON válido. */
export function pareceJson(texto: string): boolean {
	const limpo = texto.trim();
	return limpo.startsWith("{") || limpo.startsWith("[");
}

/**
 * Onde o JSON deixa de fazer sentido.
 *
 * Existe porque a mensagem do `JSON.parse` NÃO é um contrato: até o Node 20
 * ela trazia `at position N`, e do 22 em diante traz um trecho do texto no
 * lugar. Um validador que lesse essa frase para achar a posição quebraria
 * sozinho na próxima atualização do runtime.
 *
 * Então a divisão é esta: quem decide se o JSON vale é sempre o
 * `JSON.parse`; este varredor só diz ONDE está o problema. Se os dois
 * discordarem, a posição é descartada e sobra a mensagem sem ela — nunca o
 * contrário, porque errar o veredito seria pior que errar o dedo apontando.
 */
function localizarFalha(texto: string): number | null {
	let i = 0;
	const n = texto.length;

	const espaco = () => {
		while (i < n && " \t\n\r".includes(texto[i])) i++;
	};

	const cadeia = (): boolean => {
		i++; // a aspa de abertura
		while (i < n) {
			if (texto[i] === "\\") {
				i += 2;
				continue;
			}
			if (texto[i] === '"') {
				i++;
				return true;
			}
			i++;
		}
		return false; // acabou o texto com a string aberta
	};

	const numero = (): boolean => {
		const comeco = i;
		if (texto[i] === "-") i++;
		while (i < n && texto[i] >= "0" && texto[i] <= "9") i++;
		if (texto[i] === ".") {
			i++;
			while (i < n && texto[i] >= "0" && texto[i] <= "9") i++;
		}
		if (texto[i] === "e" || texto[i] === "E") {
			i++;
			if (texto[i] === "+" || texto[i] === "-") i++;
			while (i < n && texto[i] >= "0" && texto[i] <= "9") i++;
		}
		return i > comeco;
	};

	const valor = (): boolean => {
		espaco();
		if (i >= n) return false;
		const c = texto[i];
		if (c === "{") return objeto();
		if (c === "[") return lista();
		if (c === '"') return cadeia();
		if (c === "-" || (c >= "0" && c <= "9")) return numero();
		for (const literal of ["true", "false", "null"]) {
			if (texto.startsWith(literal, i)) {
				i += literal.length;
				return true;
			}
		}
		return false;
	};

	const objeto = (): boolean => {
		i++; // a chave de abertura
		espaco();
		if (texto[i] === "}") {
			i++;
			return true;
		}
		for (;;) {
			espaco();
			if (texto[i] !== '"') return false;
			if (!cadeia()) return false;
			espaco();
			if (texto[i] !== ":") return false;
			i++;
			if (!valor()) return false;
			espaco();
			if (texto[i] === ",") {
				i++;
				continue;
			}
			if (texto[i] === "}") {
				i++;
				return true;
			}
			return false;
		}
	};

	const lista = (): boolean => {
		i++; // o colchete de abertura
		espaco();
		if (texto[i] === "]") {
			i++;
			return true;
		}
		for (;;) {
			if (!valor()) return false;
			espaco();
			if (texto[i] === ",") {
				i++;
				continue;
			}
			if (texto[i] === "]") {
				i++;
				return true;
			}
			return false;
		}
	};

	if (!valor()) return i;
	espaco();
	return i < n ? i : null;
}

/**
 * O que há de errado com o JSON, em português e apontando ONDE.
 *
 * A posição vem em linha e coluna: um deslocamento em bytes corridos não
 * ajuda ninguém a achar o erro num valor de trinta linhas. `null` quer
 * dizer que está tudo certo.
 */
export function validarJson(texto: string): string | null {
	if (!pareceJson(texto)) return null;

	try {
		JSON.parse(texto);
		return null;
	} catch {
		const posicao = localizarFalha(texto);
		if (posicao === null) {
			return t("json.invalido");
		}

		const ate = texto.slice(0, posicao);
		const linha = ate.split("\n").length;
		const coluna = posicao - ate.lastIndexOf("\n");
		return t("json.invalidoEm", { linha, coluna });
	}
}

/**
 * O mesmo JSON, indentado. Devolve `null` se não der para interpretar.
 *
 * Mexe SÓ no espaço em branco fora das strings: cada número, string e
 * escape sai byte a byte como entrou. `JSON.stringify(JSON.parse(x))`
 * não serve — arredonda inteiros acima de 2^53 (ids de 64 bits viram
 * outro número), troca `1.0` por `1` e desfaz `é`. Como o editor
 * abre o valor já formatado, quem editasse um campo e salvasse gravaria
 * esses outros números junto, sem ver.
 */
export function formatarJson(texto: string): string | null {
	if (!pareceJson(texto)) return null;
	try {
		// Só o veredito: quem decide se é JSON continua sendo o `JSON.parse`.
		JSON.parse(texto);
	} catch {
		return null;
	}

	const IND = "  ";
	let saida = "";
	let nivel = 0;
	let i = 0;
	const quebra = () => `\n${IND.repeat(nivel)}`;

	while (i < texto.length) {
		const c = texto[i];
		if (c === '"') {
			// A string inteira, escapes incluídos, sem tocar em nada.
			let j = i + 1;
			while (j < texto.length && texto[j] !== '"') j += texto[j] === "\\" ? 2 : 1;
			saida += texto.slice(i, j + 1);
			i = j + 1;
			continue;
		}
		if (c === " " || c === "\n" || c === "\r" || c === "\t") {
			i++;
			continue;
		}
		if (c === "{" || c === "[") {
			// Vazio fica numa linha só: `{}` e `[]`, como o `stringify` faz.
			let j = i + 1;
			while (j < texto.length && /\s/.test(texto[j])) j++;
			const fecha = c === "{" ? "}" : "]";
			if (texto[j] === fecha) {
				saida += c + fecha;
				i = j + 1;
				continue;
			}
			nivel++;
			saida += c + quebra();
		} else if (c === "}" || c === "]") {
			nivel--;
			saida += quebra() + c;
		} else if (c === ",") {
			saida += "," + quebra();
		} else if (c === ":") {
			saida += ": ";
		} else {
			saida += c;
		}
		i++;
	}
	return saida;
}
