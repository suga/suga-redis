<script lang="ts">
	// Coluna de hosts de mentira: só os dois avisos que a página escuta.
	import type { Host } from "$lib/api";

	let {
		hosts,
		onSelect,
		onDisconnected,
	}: {
		hosts: Host[];
		onSelect: (host: Host, motivo?: string) => void;
		onDisconnected: (host: Host) => void;
	} = $props();
</script>

{#each hosts as host (host.id)}
	<button data-testid="abrir-{host.id}" onclick={() => onSelect(host)}>abrir</button>
	<button data-testid="desconectar-{host.id}" onclick={() => onDisconnected(host)}>sair</button>
{/each}
