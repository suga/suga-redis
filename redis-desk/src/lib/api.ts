/**
 * A única porta entre a interface e o Rust.
 *
 * Nenhum outro arquivo da interface chama `invoke` direto: todo componente
 * passa por aqui. Assim existe UM lugar onde o nome de um comando e o
 * formato dos dados precisam bater com o Rust — se `commands.rs` mudar, o
 * conserto é neste arquivo, não espalhado pelos componentes.
 *
 * Os tipos abaixo espelham os `struct`/`enum` de `src-tauri/src/core/` com
 * os nomes de campo COMO O SERDE OS ESCREVE (snake_case). Os nomes dos
 * ARGUMENTOS, não: o Tauri converte camelCase daqui para snake_case lá.
 */

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

// ----------------------------------------------------------------- hosts

export type Env = "prod" | "homolog" | "dev";

export interface Host {
	id: string;
	name: string;
	addr: string;
	port: number;
	db: number;
	username: string | null;
	tls: boolean;
	env: Env;
}

// ----------------------------------------------------------------- chaves

/** Tipo de uma chave. `{ unknown: "..." }` é um tipo de módulo que não conhecemos. */
export type KeyKind =
	| "string"
	| "hash"
	| "list"
	| "zset"
	| "set"
	| "stream"
	| "json"
	| { unknown: string };

/** Os quatro tipos que este produto sabe escrever de volta. */
const EDITABLE_KINDS = ["string", "hash", "list", "zset"];

export function isEditable(kind: KeyKind): boolean {
	return typeof kind === "string" && EDITABLE_KINDS.includes(kind);
}

export interface KeyMeta {
	key: string;
	kind: KeyKind;
	ttl_ms: number | null;
	size_bytes: number;
}

/** Um filho de um nível da árvore: um galho a abrir ou uma folha a ler. */
export interface Branch {
	/** O segmento, sem o prefixo do pai. */
	label: string;
	/** O prefixo acumulado, já com o `:` no fim. Abre este galho. */
	full_prefix: string;
	count: number;
	/** Preenchido só quando este filho É uma chave, não um galho. */
	leaf_key: string | null;
}

/** Um nível da árvore: os filhos e se a lista saiu inteira. */
export interface Level {
	children: Branch[];
	/** Há mais filhos distintos aqui do que o teto permite guardar. */
	truncated: boolean;
}

/** Um retrato da varredura em andamento. */
export interface ScanSnapshot {
	scanned: number;
	total_estimate: number;
	/** Os prefixos de primeiro nível achados até aqui, já contados. */
	root: Branch[];
	done: boolean;
	/**
	 * Quando a `root` é a árvore TERMINADA da varredura anterior (guardada
	 * em disco ou ainda em memória), o instante em que ela terminou, em ms
	 * Unix. A tela a mostra inteira e exata, com a idade, enquanto a nova
	 * corre por trás. `null`: a `root` é a da varredura ao vivo, e as
	 * contagens ainda crescem — a tela as estima.
	 */
	cached_at: number | null;
}

/**
 * O mesmo retrato, dizendo de que (host, banco) ele veio. É o que deixa a
 * tela descartar um retrato que não é do par aberto, em vez de plantar as
 * chaves de um host na árvore de outro.
 */
export interface TreeProgress extends ScanSnapshot {
	host_id: string;
	db: number;
}

// ------------------------------------------------------------------ valor

/**
 * Um pedaço de dado do Redis. `text` quando é UTF-8 válido, `base64` quando
 * não é — nunca os dois, e nunca uma conversão que corromperia bytes.
 */
export interface Bytes {
	text: string | null;
	base64: string | null;
	truncated: boolean;
}

export interface StreamEntry {
	id: string;
	fields: [string, Bytes][];
}

export type Value =
	| { kind: "string"; data: Bytes }
	| { kind: "hash"; data: [string, Bytes][] }
	| { kind: "list"; data: Bytes[] }
	| { kind: "zset"; data: [Bytes, number][] }
	| { kind: "set"; data: Bytes[] }
	| { kind: "stream"; data: StreamEntry[] }
	| { kind: "read_only_text"; data: string };

export interface ValueView {
	key: string;
	kind: KeyKind;
	ttl_ms: number | null;
	size_bytes: number;
	value: Value;
	total_elements: number;
	/** O que veio não é o valor inteiro: há mais sob pedido. */
	truncated: boolean;
}

/** Uma mudança tipada. É o ÚNICO jeito de a interface escrever no Redis. */
export type WriteOp =
	| { op: "set_string"; value: Bytes }
	| { op: "set_hash_field"; field: string; value: Bytes }
	| { op: "delete_hash_field"; field: string }
	| { op: "set_list_item"; index: number; value: Bytes }
	| { op: "push_list_item"; value: Bytes; front: boolean }
	| { op: "remove_list_item"; index: number }
	| { op: "set_zset_member"; member: Bytes; score: number }
	| { op: "remove_zset_member"; member: Bytes }
	| { op: "set_ttl"; ttl_ms: number | null }
	| { op: "delete_key" }
	| {
			op: "delete_prefix";
			prefixes: string[];
			/** Quantas saíram de VERDADE — desistir no meio faz isto ser menor. */
			deleted: number;
			/** Quantas a varredura tinha achado quando a pessoa confirmou. */
			enumerated: number;
			backup: BackupKind;
	  };

/**
 * Onde (e se) a cópia de segurança de uma exclusão em massa ficou guardada.
 *
 * É por esta variante, e só por ela, que o histórico sabe se tem o que
 * restaurar: uma entrada gravada com `none` não oferece volta atrás — não
 * porque o botão esteja cinza, mas porque não existe nada para repor.
 */
export type BackupKind =
	| { backup: "inline" }
	| { backup: "file"; path: string }
	| { backup: "none" };

/** Atalho para montar um `Bytes` a partir de texto digitado na tela. */
export function textBytes(text: string): Bytes {
	return { text, base64: null, truncated: false };
}

/**
 * Uma chave que a volta atrás de uma exclusão em massa não conseguiu trazer
 * de volta, com o motivo já em texto.
 */
export interface FailedKey {
	key: string;
	reason: string;
}

/**
 * O que aconteceu com um pedido de escrita. `needs_confirmation` significa
 * que NADA foi escrito: é produção e falta confirmar. A tela mostra o
 * diálogo com `summary` e, se a pessoa autorizar, repete a mesma chamada
 * com `confirmed: true`. `deleted` e `restored` são as duas pontas da
 * exclusão em massa: uma exclusão que aconteceu, e a volta atrás dela.
 *
 * No `deleted`, os três números dizem coisas diferentes e nenhum serve
 * sozinho:
 *
 * - `deleted` é o que o servidor disse ter apagado. É um limite INFERIOR:
 *   um reenvio depois de uma resposta perdida devolve 0 para chaves que
 *   saíram, e uma chave que expirou sozinha também não entra na conta.
 * - `attempted` é o que foi enviado ao servidor — e, por isso, o número que
 *   diz se a operação PAROU. "O resto continua no banco" é verdade sobre
 *   ele e mentira sobre `deleted`.
 * - `enumerated` é o que a contagem tinha prometido.
 *
 * `entry_id` vem `null` quando nada foi tentado: não há linha de histórico,
 * porque ela registraria uma mudança que não aconteceu.
 */
export type WriteOutcome =
	| { outcome: "applied"; entry_id: number }
	| { outcome: "needs_confirmation"; summary: string }
	| {
			outcome: "deleted";
			entry_id: number | null;
			deleted: number;
			attempted: number;
			enumerated: number;
	  }
	| { outcome: "restored"; restored: number; failed: FailedKey[] };

// -------------------------------------------------------------- histórico

export type Actor = "human" | "llm";

export interface HistoryEntry {
	id: number;
	host_id: string;
	host_name: string;
	env: Env;
	db: number;
	key: string;
	/** A frase gravada quando a escrita aconteceu, em português. */
	summary: string;
	/**
	 * A operação que gerou a entrada. A tela monta a frase a partir dela, no
	 * idioma de quem lê; `null` nas entradas antigas, que só têm `summary`.
	 */
	op: WriteOp | null;
	before_json: string | null;
	after_json: string | null;
	actor: Actor;
	/** Epoch em milissegundos. */
	at: number;
	rolled_back: boolean;
}

// ------------------------------------------------------------- índice/busca

/** Andamento da varredura de nomes que monta a árvore. */
export interface ScanTick {
	scanned: number;
	/** `DBSIZE` lido antes de começar. Estimativa, não total exato. */
	total_estimate: number;
}

export interface ScanReport {
	host_id: string;
	db: number;
	keys: number;
	finished_at: number;
	duration_ms: number;
}

export type Where = "key_name" | "value";

export interface SearchHit {
	key: string;
	kind: KeyKind;
	ttl_ms: number | null;
	where_found: Where;
	snippet: string;
	/** Deslocamentos em BYTES dentro de `snippet`, para grifar o acerto. */
	match_start: number;
	match_len: number;
}

export interface SearchOutcome {
	hits: SearchHit[];
	scanned: number;
	elapsed_ms: number;
	stale_keys_removed: number;
	/** Idade do índice em segundos, ou -1 se nunca foi varrido. */
	index_age_secs: number;
}

/** `index_age_secs` quando o (host, banco) nunca foi varrido. */
export const NEVER_SCANNED = -1;

// ------------------------------------------- escrita pedida pelo Claude

/**
 * Um pedido de escrita que o Claude mandou pelo servidor MCP e que está
 * parado esperando uma decisão. Nada foi escrito enquanto ele existe.
 */
export interface ApprovalRequest {
	id: string;
	host_id: string;
	/** O texto que precisa ser digitado para liberar. */
	host_name: string;
	env: Env;
	db: number;
	key: string;
	summary: string;
	op: WriteOp;
	/** Epoch em milissegundos. */
	asked_at: number;
}

export type ApprovalVerdict = "allowed" | "denied" | "timed_out";

// ------------------------------------------------------------------ erros

/**
 * Todo comando falha assim. `kind` é o discriminante estável — a tela decide
 * por ele, nunca lendo o texto de `message`, que é copy e pode mudar.
 */
export interface ApiError {
	kind:
		| "unreachable"
		| "auth"
		| "cluster_single_db"
		/** Host em cluster cuja topologia não pôde ser montada. */
		| "cluster_topology"
		/** Um nó anunciado pelo cluster que esta máquina não alcança. */
		| "cluster_node_unreachable"
		/** A topologia do cluster mudou durante a operação. */
		| "cluster_moved"
		/** Cluster que o usuário não deixa detectar (sem INFO nem CLUSTER). */
		| "cluster_undetected"
		/** Defeito do app: comando com chaves de slots diferentes. */
		| "cross_slot"
		| "protocol"
		| "key_gone"
		/** O banco passou do teto de chaves do índice de busca nos valores. */
		| "index_too_big"
		| "not_editable"
		| "ambiguous"
		| "config"
		| "index"
		| "history"
		| "unknown_host"
		| "name_mismatch"
		| "approval"
		/** A contagem guardada venceu: é preciso enumerar de novo antes de apagar. */
		| "unknown_enumeration"
		/**
		 * A cópia de segurança passou do teto de bytes e NENHUMA chave foi
		 * apagada. Tem nome próprio porque a tela reage a ele refazendo a
		 * escolha da cópia, não mostrando um erro — ver `Workspace`.
		 */
		| "backup_too_large";
	message: string;
}

/**
 * Reconhece o erro vindo do Rust. O `catch` do TypeScript é `unknown`, e uma
 * falha do próprio `invoke` (processo morto, comando não registrado) não tem
 * este formato — por isso a checagem em vez de um cast.
 */
export function isApiError(err: unknown): err is ApiError {
	return (
		typeof err === "object" &&
		err !== null &&
		"kind" in err &&
		"message" in err
	);
}

/** A frase a mostrar para qualquer coisa que der errado, inclusive o inesperado. */
export function errorMessage(err: unknown): string {
	if (isApiError(err)) return err.message;
	return String(err);
}

// --------------------------------------------------------------- comandos

export function listHosts(): Promise<Host[]> {
	return invoke("cmd_list_hosts");
}

export function addHost(host: Host, password: string | null): Promise<string> {
	return invoke("cmd_add_host", { host, password });
}

export function updateHost(host: Host, password: string | null): Promise<void> {
	return invoke("cmd_update_host", { host, password });
}

export function removeHost(hostId: string): Promise<void> {
	return invoke("cmd_remove_host", { hostId });
}

/** Regrava a ordem da lista. `ids` precisa ser exatamente os hosts cadastrados. */
export function reorderHosts(ids: string[]): Promise<void> {
	return invoke("cmd_reorder_hosts", { ids });
}

/** Testa a conexão, devolvendo o tempo de resposta em milissegundos. */
export function testHost(hostId: string): Promise<number> {
	return invoke("cmd_test_host", { hostId });
}

/** Os bancos com ao menos uma chave, como pares `[banco, quantidade]`. */
export function listDbs(hostId: string): Promise<[number, number][]> {
	return invoke("cmd_list_dbs", { hostId });
}

/**
 * Varre o banco UMA vez e guarda a árvore de prefixos.
 *
 * Não espere por ela para mostrar alguma coisa: acompanhe `onTreeProgress`,
 * que entrega a raiz parcial enquanto a varredura corre, e use `treeLevel`
 * para abrir galhos desde o primeiro retrato.
 */
export function scanTree(hostId: string, db: number): Promise<void> {
	return invoke("cmd_scan_tree", { hostId, db });
}

/**
 * Os filhos de um prefixo, lidos da árvore já varrida — sem ida ao
 * servidor. `null` quando este banco ainda não começou a ser varrido.
 */
export function treeLevel(
	hostId: string,
	db: number,
	prefix: string,
): Promise<Level | null> {
	return invoke("cmd_tree_level", { hostId, db, prefix });
}

/**
 * Carrega mais filhos de um galho cuja lista saiu incompleta.
 *
 * Varre de novo só aquele prefixo — caro, porque o servidor percorre o
 * espaço de chaves inteiro mesmo com `MATCH`. Por isso só quando pedido.
 */
export function loadMoreChildren(
	hostId: string,
	db: number,
	prefix: string,
): Promise<Level> {
	return invoke("cmd_load_more_children", { hostId, db, prefix });
}

/**
 * Acompanha a varredura que monta a árvore. Chame o retorno para parar.
 *
 * O evento é global: quem escuta recebe o retrato de QUALQUER varredura em
 * andamento, inclusive a de um host do qual já se desconectou (ela segue
 * correndo no Rust sobre a trie dela). Por isso o retrato vem endereçado —
 * cabe a quem escuta descartar o que não é do par aberto.
 */
export function onTreeProgress(
	handler: (retrato: TreeProgress) => void,
): Promise<UnlistenFn> {
	return listen<TreeProgress>("tree://progress", (event) => handler(event.payload));
}

// --------------------------------------------------- exclusão em massa

/**
 * O resumo de uma enumeração de prefixo — e só o resumo. A lista de nomes
 * fica no Rust; só a contagem e os tipos atravessam a fronteira.
 */
export interface EnumerationHandle {
	id: string;
	count: number;
	kinds: [KeyKind, number][];
	/** A varredura bateu no teto de `MAX_ENUMERATED` chaves antes de terminar. */
	truncated: boolean;
	/** Quantas são de tipo sem volta atrás (set, stream, RedisJSON). */
	unrestorable: number;
}

/** O que a pessoa escolheu no diálogo sobre a cópia de segurança. */
export type BackupRequest = "inline" | "file" | "none";

/**
 * O teto da cópia de segurança, em BYTES — espelho de `MAX_BACKUP_BYTES`
 * em `src-tauri/src/core/history.rs`.
 *
 * Mora aqui, e não solto no diálogo, pela mesma razão que todo o resto
 * deste arquivo: é um número que precisa bater com o Rust, e ter UM lugar
 * onde ele mora é o que torna o desencontro consertável. A frase que a
 * pessoa lê quando a cópia é recusada cita este número; se ele andar de um
 * lado só, a tela passa a mentir sobre o teto que acabou de recusá-la — em
 * silêncio, porque nada quebra. `delete-prefix.test.ts` lê a constante do
 * Rust e compara com esta, para o desencontro falhar alto.
 */
export const MAX_BACKUP_BYTES = 64 * 1024 * 1024;

/**
 * O teto de chaves que uma enumeração devolve — espelho de `MAX_ENUMERATED`
 * em `src-tauri/src/core/bulk.rs`.
 *
 * Mora aqui pela mesma razão de `MAX_BACKUP_BYTES`, e com o mesmo teste: a
 * frase que a pessoa lê quando a varredura para no teto cita este número, e
 * um literal digitado nos três catálogos andaria sozinho no dia em que o
 * Rust mudasse — em silêncio, porque nada quebra quando só a prosa está
 * errada. `delete-prefix.test.ts` lê a constante do fonte Rust e compara.
 */
export const MAX_ENUMERATED = 100_000;

/**
 * Acima de quantas chaves o índice de busca nos valores não é montado —
 * espelho de `MAX_INDEXED_KEYS` em `src-tauri/src/core/index.rs`, com o
 * mesmo teste de igualdade em `delete-prefix.test.ts`. A linha do índice
 * cita este número.
 */
export const MAX_INDEXED_KEYS = 200_000;

/**
 * Varre um ou mais prefixos e guarda os nomes achados, sem apagar nada
 * ainda. Acompanhe o andamento com `onBulkScanProgress`.
 *
 * Só existe UMA enumeração por par (host, banco): chamar de novo para o
 * mesmo par descarta a anterior — por isso só um diálogo de exclusão em
 * massa pode estar aberto por banco de cada vez.
 *
 * Devolve `null` quando a varredura foi interrompida por
 * `cancelEnumeration`. Não é falha e não é resposta vazia: a lista que sai
 * de uma varredura interrompida não descreve o prefixo, então não existe
 * contagem a mostrar nem id a guardar.
 */
export function enumeratePrefix(
	hostId: string,
	db: number,
	prefixes: string[],
): Promise<EnumerationHandle | null> {
	return invoke("cmd_enumerate_prefix", { hostId, db, prefixes });
}

/**
 * Pede para parar a varredura de uma enumeração em andamento. `false` não é
 * falha: pode ser que ela já tenha acabado antes de o clique chegar.
 *
 * Endereçada por (host, banco) e não por id porque ainda não existe id — o
 * da contagem só nasce quando a varredura termina, e a desistência precisa
 * chegar antes disso.
 */
export function cancelEnumeration(hostId: string, db: number): Promise<boolean> {
	return invoke("cmd_cancel_enumeration", { hostId, db });
}

/**
 * Apaga as chaves de uma enumeração já feita. Em host de produção,
 * `typedHostName` é comparado byte a byte com o nome do host — sem
 * aparar espaços e sem ignorar maiúsculas/minúsculas; fora de produção
 * ele é ignorado. Acompanhe o andamento pelos DOIS canais: a leitura da
 * cópia (`onBulkBackupProgress`) vem antes e é a fase longa; a exclusão em
 * si (`onBulkDeleteProgress`) vem depois.
 *
 * Uma recusa (`needs_confirmation`) NÃO consome a enumeração: o mesmo
 * `enumerationId` continua válido, e a tela repete a chamada com o nome
 * digitado em vez de varrer tudo de novo.
 */
export function deletePrefix(
	enumerationId: string,
	backup: BackupRequest,
	typedHostName: string | null,
): Promise<WriteOutcome> {
	return invoke("cmd_delete_prefix", { enumerationId, backup, typedHostName });
}

/**
 * Pede para parar uma exclusão em massa em andamento. `false` não é falha:
 * pode ser que a exclusão já tenha acabado antes de o clique chegar.
 */
export function cancelDelete(enumerationId: string): Promise<boolean> {
	return invoke("cmd_cancel_delete", { enumerationId });
}

/** Acompanha a varredura de uma enumeração. Chame o retorno para parar. */
export function onBulkScanProgress(
	handler: (tick: ScanTick) => void,
): Promise<UnlistenFn> {
	return listen<ScanTick>("bulk://scan-progress", (event) => handler(event.payload));
}

/**
 * Acompanha a exclusão em massa já confirmada: quantas chaves já saíram.
 * Chame o retorno para parar.
 */
export function onBulkDeleteProgress(
	handler: (deleted: number) => void,
): Promise<UnlistenFn> {
	return listen<number>("bulk://delete-progress", (event) => handler(event.payload));
}

/**
 * Acompanha a LEITURA da cópia de segurança: quantas chaves já foram
 * retratadas. Chame o retorno para parar.
 *
 * Canal próprio, e não o mesmo do apagar, porque os dois números querem
 * dizer coisas diferentes: esta é a fase longa da operação — uma ida e
 * volta por chave — e durante ela nenhuma chave saiu ainda.
 */
export function onBulkBackupProgress(
	handler: (read: number) => void,
): Promise<UnlistenFn> {
	return listen<number>("bulk://backup-progress", (event) => handler(event.payload));
}

// ---------------------------------------------------------------- métricas

/** Uma leitura de `INFO`. `null` em qualquer campo: o servidor não informou. */
export interface InfoSample {
	at_ms: number;
	/** Muda quando outro processo responde (reinício, ou outro nó atrás de proxy). */
	run_id: string | null;
	/** "Redis 7.4.9" ou "Valkey 8.0.1". */
	server: string | null;
	uptime_secs: number | null;
	role: string | null;
	ops_per_sec: number | null;
	used_memory: number | null;
	/** `null` também quando o servidor não tem limite configurado. */
	maxmemory: number | null;
	maxmemory_policy: string | null;
	connected_clients: number | null;
	blocked_clients: number | null;
	input_kbps: number | null;
	output_kbps: number | null;
	keyspace_hits: number | null;
	keyspace_misses: number | null;
	expired_keys: number | null;
	evicted_keys: number | null;
	memory_dataset: number | null;
	memory_overhead: number | null;
	memory_scripts: number | null;
	fragmentation: number | null;
	commands: CommandStat[];
	keyspace: DbKeys[];
	/** Quanto a leitura levou, ida e volta, medido daqui. */
	read_ms: number | null;
}

export interface CommandStat {
	name: string;
	calls: number;
	usec_per_call: number;
	failed_calls: number;
	rejected_calls: number;
	p50_us: number | null;
	p99_us: number | null;
	p999_us: number | null;
}

export interface DbKeys {
	db: number;
	keys: number;
	expires: number | null;
}

/** Um comando lento, com os argumentos já cortados pelo Rust. */
export interface SlowEntry {
	id: number;
	at_s: number;
	duration_us: number;
	command: string[];
	client: string | null;
	/** Primário de origem, só no modo cluster. */
	node?: string;
}

/** Lê `INFO` do host. Não vai ao log a cada leitura — só a queda e a volta. */
export function serverInfo(hostId: string): Promise<InfoSample> {
	return invoke("cmd_server_info", { hostId });
}

/** Os últimos comandos lentos. `null`: o servidor não informa. */
export function slowlog(hostId: string): Promise<SlowEntry[] | null> {
	return invoke("cmd_slowlog", { hostId });
}

/** Refaz o índice de busca. Não emite andamento: corre em segundo plano. */
export function rescan(hostId: string, db: number): Promise<ScanReport> {
	return invoke("cmd_rescan", { hostId, db });
}

export function scanStatus(
	hostId: string,
	db: number,
): Promise<ScanReport | null> {
	return invoke("cmd_scan_status", { hostId, db });
}

export function readValue(
	hostId: string,
	db: number,
	key: string,
): Promise<ValueView> {
	return invoke("cmd_read_value", { hostId, db, key });
}

/** A próxima fatia de uma coleção grande. */
export function readValueMore(
	hostId: string,
	db: number,
	key: string,
	offset: number,
): Promise<ValueView> {
	return invoke("cmd_read_value_more", { hostId, db, key, offset });
}

/**
 * Aplica uma mudança. Em host de produção, a primeira chamada deve ir com
 * `confirmed: false`: se voltar `needs_confirmation`, mostre o diálogo e só
 * então repita com `confirmed: true`.
 */
export function writeValue(
	hostId: string,
	db: number,
	key: string,
	op: WriteOp,
	confirmed: boolean,
): Promise<WriteOutcome> {
	return invoke("cmd_write_value", { hostId, db, key, op, confirmed });
}

export function listHistory(
	hostId: string,
	limit: number,
): Promise<HistoryEntry[]> {
	return invoke("cmd_list_history", { hostId, limit });
}

/** Desfaz uma entrada do histórico. Mesma regra de confirmação da escrita. */
export function rollback(
	entryId: number,
	confirmed: boolean,
): Promise<WriteOutcome> {
	return invoke("cmd_rollback", { entryId, confirmed });
}

export function search(
	hostId: string,
	db: number,
	needle: string,
): Promise<SearchOutcome> {
	return invoke("cmd_search", { hostId, db, needle });
}

/** Os pedidos de escrita do Claude que estão esperando uma decisão. */
export function pendingApprovals(): Promise<ApprovalRequest[]> {
	return invoke("cmd_pending_approvals");
}

/**
 * Libera uma escrita pedida pelo Claude. `typedHostName` tem que ser
 * exatamente o nome do host — qualquer outra coisa falha com `name_mismatch`
 * e o pedido continua esperando.
 */
export function resolveApproval(
	requestId: string,
	typedHostName: string,
): Promise<ApprovalVerdict> {
	return invoke("cmd_resolve_approval", { requestId, typedHostName });
}

/** Recusa uma escrita pedida pelo Claude. */
export function denyApproval(requestId: string): Promise<ApprovalVerdict> {
	return invoke("cmd_deny_approval", { requestId });
}

/** Avisa que a fila de pedidos mudou. Chame a função devolvida para parar. */
export function onApprovalsChanged(
	handler: (pending: number) => void,
): Promise<UnlistenFn> {
	return listen<number>("approvals://changed", (event) => handler(event.payload));
}

// ------------------------------------------------------------------- log

export type LogKind = "connection" | "failure" | "slow";

/**
 * Uma linha do log em memória: uma conexão indo ou vindo, uma falha, ou uma
 * operação lenta. `host` nunca vem vazio — quando o id não é reconhecido, a
 * fachada grava o próprio id como rótulo.
 */
export interface LogEntry {
	at_ms: number;
	kind: LogKind;
	host: string;
	db: number | null;
	operation: string;
	duration_ms: number | null;
	detail: string | null;
}

/** O log inteiro, do mais novo para o mais velho. */
export function logs(): Promise<LogEntry[]> {
	return invoke("cmd_logs");
}

/** Conecta de verdade e devolve o tempo do PING em milissegundos. */
export function connect(hostId: string): Promise<number> {
	return invoke("cmd_connect", { hostId });
}

/** Se o host é cluster e quantos shards tem (1 num host simples). */
export function topology(hostId: string): Promise<{ cluster: boolean; shards: number }> {
	return invoke("cmd_topology", { hostId });
}

/** Encerra a conexão com o host. */
export function disconnect(hostId: string): Promise<void> {
	return invoke("cmd_disconnect", { hostId });
}
