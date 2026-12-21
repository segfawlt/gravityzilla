import { existsSync, watch } from "node:fs";
import { basename, dirname } from "node:path";
import { type ExtensionAPI, type ExtensionContext, VERSION } from "@earendil-works/pi-coding-agent";

import type { RunningAgent } from "./agent.ts";
import { type Catalog, learn, PROVIDER, piModels, readCatalog, readCatalogStrict, writeCatalog } from "./catalog.ts";
import type { AcpClient, Workspace } from "./client.ts";
import { Conversation, parseAnchor } from "./conversation.ts";
import { readFlags } from "./flags.ts";
import { isRecord } from "./guards.ts";
import { pick } from "./pick.ts";
import type { AcpSession, SessionHooks } from "./session.ts";
import type { signIn as signInFn } from "./sign-in.ts";
import { createStream, lastAnchor } from "./stream.ts";
import { choiceLabels, TOOL_NAME, toolArguments } from "./tool.ts";

let agentModPromise: Promise<typeof import("./agent.ts")> | undefined;
let clientModPromise: Promise<typeof import("./client.ts")> | undefined;
let elicitModPromise: Promise<typeof import("./elicit.ts")> | undefined;
let signInModPromise: Promise<typeof import("./sign-in.ts")> | undefined;
let workspaceModPromise: Promise<typeof import("./workspace.ts")> | undefined;

const loadAgent = () =>
	(agentModPromise ??= import("./agent.ts").catch((err) => {
		agentModPromise = undefined;
		throw err;
	}));
const loadClient = () =>
	(clientModPromise ??= import("./client.ts").catch((err) => {
		clientModPromise = undefined;
		throw err;
	}));
const loadElicit = () =>
	(elicitModPromise ??= import("./elicit.ts").catch((err) => {
		elicitModPromise = undefined;
		throw err;
	}));
const loadSignIn = () =>
	(signInModPromise ??= import("./sign-in.ts").catch((err) => {
		signInModPromise = undefined;
		throw err;
	}));
const loadWorkspace = () =>
	(workspaceModPromise ??= import("./workspace.ts").catch((err) => {
		workspaceModPromise = undefined;
		throw err;
	}));

const STARTUP_TIMEOUT_MS = 30_000;
export const DEFAULT_IDLE_TIMEOUT_MS = 5 * 60_000;
const STATUS = "antigravity";
const PLAN = "antigravity-plan";
const ACP_BRIDGE_SYMBOL = Symbol.for("pi.extensions.acpBridge.v1");
const ACP_EVENT_STATE = "acp:state";
export const ACP_EVENT_MODELS_CHANGED = "models:catalog-changed";
const CATALOG_WATCH_DEBOUNCE_MS = 120;
const DEFAULT_COMPACT_THRESHOLD_TOKENS = 300_000;

export const selected = (ctx: ExtensionContext | undefined) => ctx?.model?.provider === PROVIDER;

interface AcpCompactState {
	stale: boolean;
	thresholdTokens: number;
	lastCompactedAt: number;
}

interface AcpBridgeState {
	connected: boolean;
	cid: string | null;
	mode: string | undefined;
	wantedMode: string | undefined;
	workspace: string;
	workspaces: readonly string[];
	compactState: AcpCompactState;
}

function readGlobalBridge(): Record<string, unknown> | undefined {
	const raw = (globalThis as Record<symbol, unknown>)[ACP_BRIDGE_SYMBOL];
	return isRecord(raw) ? raw : undefined;
}

function readCompactState(): AcpCompactState {
	const bridge = readGlobalBridge();
	if (!bridge) {
		return { stale: false, thresholdTokens: DEFAULT_COMPACT_THRESHOLD_TOKENS, lastCompactedAt: 0 };
	}
	const { compactState: raw } = bridge;
	if (!isRecord(raw)) {
		return { stale: false, thresholdTokens: DEFAULT_COMPACT_THRESHOLD_TOKENS, lastCompactedAt: 0 };
	}
	const { stale: rawStale, thresholdTokens: rawThreshold, lastCompactedAt: rawCompactedAt } = raw;
	const stale = typeof rawStale === "boolean" ? rawStale : false;
	const thresholdTokens =
		typeof rawThreshold === "number" && Number.isFinite(rawThreshold)
			? Math.max(0, Math.round(rawThreshold))
			: DEFAULT_COMPACT_THRESHOLD_TOKENS;
	const lastCompactedAt = typeof rawCompactedAt === "number" && Number.isFinite(rawCompactedAt) ? rawCompactedAt : 0;
	return { stale, thresholdTokens, lastCompactedAt };
}

export function noSuchMode(wanted: string, session: AcpSession): string {
	const offered = session.choices("mode").map((mode) => mode.value);
	const available = offered.length ? ` Available: ${offered.join(", ")}.` : "";
	return `Antigravity has no "${wanted}" mode.${available}`;
}

type Host = Pick<
	ExtensionAPI,
	"getFlag" | "getActiveTools" | "setActiveTools" | "registerProvider" | "setSessionName"
> & {
	events?: Pick<ExtensionAPI["events"], "emit">;
};

type ConnectionState =
	| { kind: "idle" }
	| { kind: "connecting"; agent: RunningAgent; ready: Promise<AcpClient> }
	| { kind: "connected"; agent: RunningAgent; client: AcpClient };

type ConversationState =
	| { kind: "none" }
	| { kind: "opening"; abort: AbortController; ready: Promise<Conversation> }
	| { kind: "live"; conversation: Conversation; piSessionId: string | undefined };

function sameLines(a: readonly string[] | undefined, b: readonly string[] | undefined): boolean {
	if (a === b) return true;
	if (!a || !b || a.length !== b.length) return false;
	return a.every((line, index) => line === b[index]);
}

export class Antigravity {
	#pi: Host;
	#catalogFile: string;
	#catalog: Catalog;
	#savedCatalog: string;
	#published = "";
	#hasPublishedOnce = false;
	#catalogWatcher: ReturnType<typeof watch> | undefined;
	#catalogWatchTimer: ReturnType<typeof setTimeout> | undefined;
	#pane: ExtensionContext | undefined;
	#running = false;
	#wantedMode: string | undefined;
	#connection: ConnectionState = { kind: "idle" };
	#conversation: ConversationState = { kind: "none" };
	#shownPlan: readonly string[] | undefined;
	#asking: Promise<unknown> = Promise.resolve();
	#idleTimeoutMs: number;
	#idleTimer: ReturnType<typeof setTimeout> | undefined;
	#pendingDialogs = 0;
	#runningCommands = 0;
	#lastKnownMode: string | undefined;
	#lastCwd: string | undefined;
	#lastSessionId: string | undefined;
	#connectionCwd: string | undefined;
	#stream = createStream({
		conversing: (piSessionId) =>
			this.#running && piSessionId !== undefined && piSessionId === this.#pane?.sessionManager.getSessionId(),
		open: (anchor, signal) => this.open(anchor, signal),
		restart: async (anchor, signal) => {
			const replaced = this.live?.session.id;
			this.#detachConversation("Antigravity session was replaced.");
			const reopen = anchor !== undefined && parseAnchor(anchor)?.sessionId === replaced ? undefined : anchor;
			const [conversation] = await Promise.all([
				this.open(reopen, signal),
				replaced === undefined ? undefined : this.#close(replaced),
			]);
			return conversation;
		},
		abandon: () => this.#lose(),
		noteTool: (tool) => {
			const { kind, title } = toolArguments(tool);
			this.#pane?.ui.notify(`Antigravity ${kind}: ${title}`, "info");
		},
	});

	constructor(pi: Host, catalogFile: string, options?: { idleTimeoutMs?: number }) {
		this.#pi = pi;
		this.#catalogFile = catalogFile;
		this.#idleTimeoutMs = options?.idleTimeoutMs ?? DEFAULT_IDLE_TIMEOUT_MS;
		this.#catalog = readCatalog(catalogFile);
		this.#savedCatalog = JSON.stringify(this.#catalog);
	}

	get live(): Conversation | undefined {
		return this.#conversation.kind === "live" ? this.#conversation.conversation : undefined;
	}

	get modes() {
		return this.#catalog.modes;
	}

	get commands() {
		return this.live?.session.commands ?? this.#catalog.commands;
	}

	get selected() {
		return selected(this.#pane);
	}

	agentInfo() {
		return this.#connection.kind === "connected" ? this.#connection.client.agent : undefined;
	}

	publish() {
		const models = piModels(this.#catalog);
		const key = JSON.stringify(models);
		if (key === this.#published) return;
		this.#published = key;
		this.#pi.registerProvider({
			id: PROVIDER,
			name: "Antigravity (ACP)",
			auth: {
				apiKey: {
					name: "Signed in through the Antigravity agent",
					resolve: () => Promise.resolve({ auth: {}, source: "Antigravity agent" }),
				},
			},
			getModels: () => models,
			stream: this.#stream,
			streamSimple: this.#stream,
		});
		if (this.#hasPublishedOnce) {
			this.#pi.events?.emit?.(ACP_EVENT_MODELS_CHANGED, { provider: PROVIDER });
		}
		this.#hasPublishedOnce = true;
	}

	reloadCatalogFromDisk(): boolean {
		if (!existsSync(this.#catalogFile)) return false;
		const next = readCatalogStrict(this.#catalogFile);
		if (!next) return false;
		const serialized = JSON.stringify(next);
		if (serialized === this.#savedCatalog) return false;
		this.#catalog = next;
		this.#savedCatalog = serialized;
		if (!this.#running) this.publish();
		return true;
	}

	#ensureCatalogWatcher() {
		if (this.#catalogWatcher) return;
		const dir = dirname(this.#catalogFile);
		if (!existsSync(dir)) return;
		const targetName = basename(this.#catalogFile);
		try {
			const watcher = watch(dir, (_eventType, filename) => {
				const name = filename ? String(filename) : "";
				if (name && name !== targetName) return;
				if (this.#catalogWatchTimer) clearTimeout(this.#catalogWatchTimer);
				this.#catalogWatchTimer = setTimeout(() => {
					this.#catalogWatchTimer = undefined;
					this.reloadCatalogFromDisk();
				}, CATALOG_WATCH_DEBOUNCE_MS);
				this.#catalogWatchTimer.unref?.();
			});
			(watcher as { unref?: () => void }).unref?.();
			watcher.on("error", () => {});
			this.#catalogWatcher = watcher;
		} catch {}
	}

	#stopCatalogWatcher() {
		if (this.#catalogWatchTimer) {
			clearTimeout(this.#catalogWatchTimer);
			this.#catalogWatchTimer = undefined;
		}
		try {
			this.#catalogWatcher?.close();
		} catch {}
		this.#catalogWatcher = undefined;
	}

	sessionStarted(ctx: ExtensionContext) {
		const nextCwd = ctx.cwd;
		const nextSessionId = ctx.sessionManager.getSessionId();
		const cwdChanged =
			(this.#lastCwd !== undefined && nextCwd !== this.#lastCwd) ||
			(this.#connectionCwd !== undefined && nextCwd !== this.#connectionCwd);
		const sessionChanged =
			(this.#lastSessionId !== undefined && nextSessionId !== this.#lastSessionId) ||
			(this.#conversation.kind === "live" && this.#conversation.piSessionId !== nextSessionId);
		this.#pane = ctx;
		this.#lastCwd = nextCwd;
		this.#lastSessionId = nextSessionId;
		this.#lastKnownMode = undefined;
		if (cwdChanged) {
			this.#forget(false);
		} else if (sessionChanged) {
			const replaced = this.live?.session.id;
			if (this.live?.session.turn) {
				void this.live.session.cancelTurn().catch(() => {});
			}
			this.#detachConversation("Pi session changed.");
			if (replaced !== undefined) void this.#close(replaced);
		}
		const { mode } = readFlags(this.#pi);
		if (mode !== undefined) this.#wantedMode = mode;
		this.#syncTool();
		this.#showStatus();
		this.#publishBridgeState();
		this.#ensureCatalogWatcher();
	}

	modelSelected(ctx: ExtensionContext) {
		this.#pane = ctx;
		this.#syncTool();
		this.#showStatus();
		this.#publishBridgeState();
	}

	runStarted(ctx: ExtensionContext) {
		this.#pane = ctx;
		this.#running = true;
		this.#clearIdleTimer();
	}

	async runEnded(ctx: ExtensionContext) {
		this.#pane = ctx;
		this.#running = false;
		if (this.live?.session.turn && !(await this.live.session.halt())) this.#lose();
		this.publish();
		this.#scheduleIdleDisconnect();
	}

	commandStarted(ctx: ExtensionContext) {
		this.#pane = ctx;
		this.#runningCommands += 1;
		this.#clearIdleTimer();
	}

	commandEnded() {
		this.#runningCommands = Math.max(0, this.#runningCommands - 1);
		this.#scheduleIdleDisconnect();
	}

	shutdown() {
		this.#stopCatalogWatcher();
		this.#lastKnownMode = undefined;
		this.#wantedMode = undefined;
		this.#forget();
	}

	modeChosen(id: string) {
		this.#wantedMode = id;
		this.#showStatus();
		this.#publishBridgeState();
	}

	setWantedMode(id: string) {
		const clean = id.trim();
		if (!clean) return;
		const prevWanted = this.#wantedMode;
		const conv = this.live;
		this.#wantedMode = clean;
		if (this.#connection.kind === "connected" && conv && clean !== conv.session.current("mode")) {
			void conv.session.select("mode", clean).catch((error: unknown) => {
				if (
					this.#conversation.kind === "live" &&
					this.#conversation.conversation === conv &&
					this.#wantedMode === clean
				) {
					this.#wantedMode = conv.session.current("mode") ?? prevWanted;
					this.#showStatus();
					this.#publishBridgeState();
					if (this.#pane?.hasUI) {
						const detail = error instanceof Error ? error.message : String(error);
						this.#pane.ui.notify(`Could not switch Antigravity mode to "${clean}": ${detail}`, "warning");
					}
				}
			});
		}
		this.#showStatus();
		this.#publishBridgeState();
	}

	openFor(ctx: ExtensionContext): Promise<Conversation> {
		const messages = ctx.sessionManager
			.getBranch()
			.flatMap((entry) => (entry.type === "message" && entry.message.role === "assistant" ? [entry.message] : []));
		return this.open(lastAnchor(messages).anchor);
	}

	open(anchor?: string, signal?: AbortSignal): Promise<Conversation> {
		if (signal?.aborted) return Promise.reject(signal.reason);
		this.#clearIdleTimer();
		if (this.#conversation.kind === "live") {
			if (anchor !== undefined && this.#conversation.conversation.anchor !== anchor) {
				const replaced = this.#conversation.conversation.session.id;
				this.#detachConversation("Antigravity session changed.");
				void this.#close(replaced);
			} else {
				if (
					anchor === undefined &&
					this.#conversation.conversation.anchor === undefined &&
					this.#conversation.conversation.session.turns === 0
				) {
					this.#conversation = {
						...this.#conversation,
						piSessionId: this.#pane?.sessionManager.getSessionId(),
					};
				}
				this.#scheduleIdleDisconnect();
				return Promise.resolve(this.#conversation.conversation);
			}
		}
		if (this.#conversation.kind === "opening") return this.#wait(this.#conversation.ready, signal);
		const abort = new AbortController();
		const piSessionId = this.#pane?.sessionManager.getSessionId();
		const cancel = () => abort.abort(signal?.reason);
		signal?.addEventListener("abort", cancel, { once: true });
		const timeOut = () => abort.abort(new Error("Antigravity startup timed out."));
		const started = performance.now();
		let timer = setTimeout(timeOut, STARTUP_TIMEOUT_MS);
		const authenticate = async (work: () => ReturnType<typeof signInFn>) => {
			clearTimeout(timer);
			const remaining = Math.max(0, STARTUP_TIMEOUT_MS - (performance.now() - started));
			try {
				return await work();
			} finally {
				if (!abort.signal.aborted) timer = setTimeout(timeOut, remaining);
			}
		};
		const ready = this.#wait(this.#start(anchor, abort.signal, authenticate), abort.signal)
			.then((conversation) => {
				if (this.#conversation.kind === "opening" && this.#conversation.abort === abort) {
					this.#conversation = { kind: "live", conversation, piSessionId };
					this.#absorb(conversation);
					this.#syncTitle(conversation.session.id);
					this.#showStatus();
					this.#publishBridgeState();
				}
				return conversation;
			})
			.catch((error: unknown) => {
				if (this.#conversation.kind === "opening" && this.#conversation.abort === abort) this.#lose();
				throw error;
			})
			.finally(() => {
				clearTimeout(timer);
				signal?.removeEventListener("abort", cancel);
				this.#scheduleIdleDisconnect();
			});
		this.#conversation = { kind: "opening", abort, ready };
		return ready;
	}

	#wait<T>(work: Promise<T>, signal: AbortSignal | undefined): Promise<T> {
		if (!signal) return work;
		if (signal.aborted) return Promise.reject(signal.reason);
		let abort: () => void;
		return new Promise<T>((resolve, reject) => {
			abort = () => reject(signal.reason);
			signal.addEventListener("abort", abort, { once: true });
			void work.then(resolve, reject);
		}).finally(() => signal.removeEventListener("abort", abort));
	}

	#publishBridgeState() {
		const workspace = this.#pane?.cwd ?? this.#lastCwd ?? "";
		const session = this.live?.session;
		const state: AcpBridgeState = {
			connected: this.#connection.kind === "connected",
			cid: session?.id ?? null,
			mode: session?.current("mode") ?? this.#lastKnownMode,
			wantedMode: this.#wantedMode,
			workspace,
			workspaces: session?.workspaces ?? (workspace ? [workspace] : []),
			compactState: readCompactState(),
		};
		(globalThis as Record<symbol, unknown>)[ACP_BRIDGE_SYMBOL] = state;
		this.#pi.events?.emit(ACP_EVENT_STATE, state);
	}

	#showStatus() {
		const pane = this.#pane;
		if (!pane?.hasUI) return;
		const mode = this.live?.session.current("mode") ?? this.#wantedMode ?? this.#lastKnownMode;
		if (mode !== undefined) this.#lastKnownMode = mode;
		pane.ui.setStatus(STATUS, selected(pane) && mode ? `agy mode: ${mode}` : undefined);
		this.#showPlan(pane);
	}

	#showPlan(pane: ExtensionContext) {
		const lines = selected(pane) ? this.live?.session.plan?.lines : undefined;
		if (sameLines(lines, this.#shownPlan)) return;
		this.#shownPlan = lines;
		pane.ui.setWidget(PLAN, lines ? [...lines] : undefined);
	}

	#syncTool() {
		const active = this.#pi.getActiveTools();
		const declared = active.includes(TOOL_NAME);
		const wanted = selected(this.#pane);
		if (wanted && !declared) this.#pi.setActiveTools([...active, TOOL_NAME]);
		else if (!wanted && declared) this.#pi.setActiveTools(active.filter((name) => name !== TOOL_NAME));
	}

	#absorb(conversation: Conversation) {
		const next = learn(this.#catalog, conversation.session);
		const serialized = JSON.stringify(next);
		if (serialized === this.#savedCatalog) return;
		this.#catalog = next;
		try {
			writeCatalog(this.#catalogFile, next);
			this.#savedCatalog = serialized;
			this.#ensureCatalogWatcher();
		} catch {}
		if (!this.#running) this.publish();
	}

	#syncTitle(sessionId: string) {
		if (this.#conversation.kind !== "live") return;
		const { conversation, piSessionId } = this.#conversation;
		const { session } = conversation;
		const pane = this.#pane;
		if (session.id !== sessionId || !session.title || !pane || !selected(pane)) return;
		if (piSessionId === undefined || pane.sessionManager.getSessionId() !== piSessionId) return;
		if (pane.sessionManager.getSessionName()) return;
		this.#pi.setSessionName(session.title);
	}

	#clearIdleTimer() {
		if (this.#idleTimer !== undefined) {
			clearTimeout(this.#idleTimer);
			this.#idleTimer = undefined;
		}
	}

	#canIdleDisconnect(): boolean {
		return (
			this.#idleTimeoutMs > 0 &&
			this.#connection.kind !== "idle" &&
			!this.#running &&
			this.#runningCommands === 0 &&
			this.#pendingDialogs === 0 &&
			this.#conversation.kind !== "opening" &&
			!this.live?.session.turn
		);
	}

	#scheduleIdleDisconnect() {
		this.#clearIdleTimer();
		if (!this.#canIdleDisconnect()) return;
		this.#idleTimer = setTimeout(() => {
			this.#idleTimer = undefined;
			if (!this.#canIdleDisconnect()) return;
			this.#lastKnownMode = this.live?.session.current("mode") ?? this.#lastKnownMode;
			this.#forget();
			this.#showStatus();
		}, this.#idleTimeoutMs);
		this.#idleTimer.unref?.();
	}

	#dialog<T>(show: () => Promise<T>): Promise<T> {
		this.#pendingDialogs += 1;
		this.#clearIdleTimer();
		const shown = this.#asking.then(show);
		this.#asking = shown.catch(() => {});
		return shown.finally(() => {
			this.#pendingDialogs = Math.max(0, this.#pendingDialogs - 1);
			this.#scheduleIdleDisconnect();
		});
	}

	#hooks: SessionHooks = {
		askPermission: (tool, options, signal) =>
			this.#dialog(async () => {
				const pane = this.#pane;
				if (signal.aborted || !pane?.hasUI) return undefined;
				const { kind, title } = toolArguments(tool);
				const question = `Antigravity asks permission · ${kind}: ${title}`;
				return pick(pane.ui, question, options, choiceLabels(options), signal);
			}),
		elicit: (request, signal) =>
			this.#dialog(async () => {
				const pane = this.#pane;
				if (!pane?.hasUI) return { action: "cancel" };
				const { answerElicitation } = await loadElicit();
				return answerElicitation(request, pane.ui, signal);
			}),
		changed: (kind, sessionId) => {
			if (kind === "catalog" && this.live) this.#absorb(this.live);
			if (kind === "title") this.#syncTitle(sessionId);
			if (kind === "plan") {
				if (this.#pane?.hasUI) this.#showPlan(this.#pane);
			} else {
				this.#showStatus();
				if (kind === "catalog") this.#publishBridgeState();
			}
		},
	};

	#detachConversation(reason: string) {
		if (this.#conversation.kind === "opening") this.#conversation.abort.abort(new Error(reason));
		else if (this.#conversation.kind === "live") this.#conversation.conversation.session.dispose();
		this.#conversation = { kind: "none" };
	}

	#forget(publish = true) {
		this.#clearIdleTimer();
		this.#detachConversation("Antigravity connection closed.");
		const connection = this.#connection;
		this.#connection = { kind: "idle" };
		this.#connectionCwd = undefined;
		if (connection.kind !== "idle") {
			connection.agent.stop();
			if (connection.kind === "connected") connection.client.close();
		}
		if (publish) this.#publishBridgeState();
	}

	#lose() {
		this.#forget();
		this.#showStatus();
	}

	async #connect(started: RunningAgent): Promise<AcpClient> {
		const { AcpClient } = await loadClient();
		const identity = { name: "pi", title: "Pi", version: VERSION };
		const connected = await AcpClient.connect(started.stream, identity, this.#hooks);
		if (this.#connection.kind !== "connecting" || this.#connection.agent !== started) {
			connected.close();
			throw new Error("Antigravity connection was replaced.");
		}
		this.#connection = { kind: "connected", agent: started, client: connected };
		const ended = () => {
			if (this.#connection.kind !== "idle" && this.#connection.agent === started) this.#lose();
		};
		void connected.closed.then(ended, ended);
		return connected;
	}

	async #close(sessionId: string) {
		if (this.#connection.kind !== "connected") return;
		await this.#connection.client.closeSession(sessionId).catch(() => {});
	}

	async #reopen(connected: AcpClient, anchor: string, where: Workspace) {
		const at = parseAnchor(anchor);
		const session = at && (await connected.loadSession(at.sessionId, where));
		if (!session) return undefined;
		if (session.turns === at.turns) return new Conversation(session, connected.accepts, anchor);
		await connected.closeSession(session.id).catch(() => {});
		return undefined;
	}

	connected(signal?: AbortSignal): Promise<AcpClient> {
		this.#clearIdleTimer();
		if (this.#connection.kind === "connected") {
			this.#scheduleIdleDisconnect();
			return Promise.resolve(this.#connection.client);
		}
		if (this.#connection.kind === "connecting") return this.#wait(this.#connection.ready, signal);
		const cwd = this.#pane?.cwd ?? process.cwd();
		this.#connectionCwd = cwd;
		const agentChoice = readFlags(this.#pi).agent;
		const deadline = signal ? undefined : new AbortController();
		const effectiveSignal = signal ?? deadline?.signal;
		const timer = deadline
			? setTimeout(() => deadline.abort(new Error("Antigravity startup timed out.")), STARTUP_TIMEOUT_MS)
			: undefined;
		const launchReady = loadAgent()
			.then(({ launch, resolveAgent }) => {
				if (effectiveSignal?.aborted) throw effectiveSignal.reason;
				const started = launch(resolveAgent(agentChoice), cwd);
				if (this.#connection.kind === "connecting") {
					this.#connection = { kind: "connecting", agent: started, ready };
				}
				return this.#connect(started).catch((error: unknown) => {
					if (this.#connection.kind === "connecting" && this.#connection.agent === started) {
						this.#connection = { kind: "idle" };
						this.#connectionCwd = undefined;
						started.stop();
						this.#publishBridgeState();
					}
					throw error;
				});
			})
			.catch((error: unknown) => {
				if (this.#connection.kind === "connecting" && this.#connection.ready === ready) {
					const agent = this.#connection.agent;
					this.#connection = { kind: "idle" };
					this.#connectionCwd = undefined;
					agent.stop();
					this.#publishBridgeState();
				}
				throw error;
			});
		const ready = this.#wait(launchReady, effectiveSignal).finally(() => {
			if (timer !== undefined) clearTimeout(timer);
			this.#scheduleIdleDisconnect();
		});
		const placeholderAgent: RunningAgent = {
			stream: undefined as unknown as RunningAgent["stream"],
			stop: () => {},
		};
		this.#connection = { kind: "connecting", agent: placeholderAgent, ready };
		return ready;
	}

	disconnect() {
		this.#lastKnownMode = undefined;
		this.#lose();
	}

	async #begin(connected: AcpClient, anchor: string | undefined, where: Workspace) {
		return (
			(anchor && (await this.#reopen(connected, anchor, where))) ||
			new Conversation(await connected.newSession(where), connected.accepts)
		);
	}

	async #start(
		anchor: string | undefined,
		signal: AbortSignal,
		authenticate: (work: () => ReturnType<typeof signInFn>) => ReturnType<typeof signInFn>,
	): Promise<Conversation> {
		const connected = await this.connected(signal);
		signal.throwIfAborted();
		const pane = this.#pane;
		const trusted = pane?.isProjectTrusted() ?? false;
		const { workspaceFor } = await loadWorkspace();
		const { where, notes } = workspaceFor(this.#pi, pane?.cwd ?? process.cwd(), trusted);
		for (const note of notes) this.#pane?.ui.notify(note, "warning");
		for (const server of where.mcpServers ?? [])
			if (!connected.takes(server))
				this.#pane?.ui.notify(
					`MCP server ${server.name}: this agent takes no HTTP servers; it does not get it.`,
					"warning",
				);
		const conversation = await this.#begin(connected, anchor, where).catch(async (error: unknown) => {
			signal.throwIfAborted();
			const title = "Antigravity needs you to sign in";
			const { SignInRequired } = await loadClient();
			if (!(error instanceof SignInRequired)) throw error;
			const { signIn } = await loadSignIn();
			if (!(await authenticate(() => signIn(connected, this.#pane, title, signal)))) throw error;
			signal.throwIfAborted();
			return this.#begin(connected, anchor, where);
		});
		const { session } = conversation;
		try {
			signal.throwIfAborted();
			const wanted = this.#wantedMode;
			const mode = wanted === undefined ? undefined : await session.select("mode", wanted);
			signal.throwIfAborted();
			if (wanted !== undefined && mode === "unavailable") {
				this.#pane?.ui.notify(noSuchMode(wanted, session), "warning");
				this.#wantedMode = undefined;
			}
		} catch (error) {
			session.dispose();
			void connected.closeSession(session.id).catch(() => {});
			throw error;
		}
		return conversation;
	}
}
