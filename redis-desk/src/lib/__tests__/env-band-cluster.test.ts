import { render, screen } from "@testing-library/svelte";
import { beforeEach, expect, test, vi } from "vitest";

// `api.ts` importa `@tauri-apps/api`, que só existe dentro da janela do app.
vi.mock("$lib/api", () => ({}));

import EnvBand from "$lib/EnvBand.svelte";
import { definirIdioma } from "$lib/i18n.svelte";
import type { Env, Host } from "$lib/api";

function host(env: Env = "prod"): Host {
	return {
		id: `id-${env}`,
		name: "Redis",
		addr: "127.0.0.1",
		port: 6379,
		db: 0,
		username: null,
		tls: false,
		env,
	};
}

beforeEach(() => {
	definirIdioma("pt-BR");
});

test("faixa mostra 'cluster · 3 shards' quando o host é cluster", () => {
	render(EnvBand, {
		props: { host: host(), topologia: { cluster: true, shards: 3 } },
	});

	const rotulo = screen.getByTestId("env-band-cluster");
	expect(rotulo).toHaveTextContent("cluster · 3 shards");
	// Caixa alta é só do ambiente: o rótulo do cluster fica em minúsculas.
	expect(rotulo.textContent).toBe(rotulo.textContent?.toLowerCase());
});

test("faixa traduz o rótulo do cluster", () => {
	definirIdioma("es");
	render(EnvBand, {
		props: { host: host("dev"), topologia: { cluster: true, shards: 3 } },
	});
	expect(screen.getByTestId("env-band-cluster")).toHaveTextContent("clúster · 3 shards");
});

test("faixa não mostra nada de cluster num host simples", () => {
	render(EnvBand, {
		props: { host: host(), topologia: { cluster: false, shards: 1 } },
	});
	expect(screen.queryByTestId("env-band-cluster")).toBeNull();
	expect(screen.getByTestId("env-band")).not.toHaveTextContent(/cluster/i);
});

test("faixa sem topologia conhecida não mostra nada de cluster", () => {
	render(EnvBand, { props: { host: host() } });
	expect(screen.queryByTestId("env-band-cluster")).toBeNull();
});
