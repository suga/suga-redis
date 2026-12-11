import { expect, test } from "vitest";
import { teclaDeMarcar } from "$lib/plataforma";

test("no Mac a dica fala em ⌘, no resto em Ctrl", () => {
	expect(teclaDeMarcar({ platform: "MacIntel", userAgent: "" })).toBe("⌘");
	expect(teclaDeMarcar({ platform: "Win32", userAgent: "" })).toBe("Ctrl");
	expect(teclaDeMarcar({ platform: "Linux x86_64", userAgent: "" })).toBe("Ctrl");
	// `platform` vazio (descontinuado em alguns motores): cai no userAgent.
	expect(
		teclaDeMarcar({ platform: "", userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)" }),
	).toBe("⌘");
});
