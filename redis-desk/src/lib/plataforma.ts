/**
 * A tecla que marca "mais um" na árvore: ⌘ no macOS, Ctrl no resto.
 *
 * O gesto em si aceita as duas (`metaKey || ctrlKey` em `KeyTree`); isto só
 * decide o que a DICA escreve. Falar em Ctrl para quem usa Mac manda a
 * pessoa apertar a tecla que no Mac abre o menu de contexto.
 */
export function teclaDeMarcar(nav: Pick<Navigator, "platform" | "userAgent"> = navigator): string {
	const origem = nav.platform || nav.userAgent || "";
	return /Mac|iPhone|iPad/i.test(origem) ? "⌘" : "Ctrl";
}
