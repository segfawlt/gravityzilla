export const ACP_BRIDGE_SYMBOL = Symbol.for("pi.extensions.acpBridge.v1");

export const ACP_EVENT_STATE = "acp:state";
export const ACP_EVENT_SET_MODE = "acp:set-mode";
export const ACP_EVENT_COMPACT = "acp:compact";

export interface AcpCompactState {
	stale: boolean;
	thresholdTokens: number;
	lastCompactedAt: number;
}

export interface AcpBridgeState {
	connected: boolean;
	cid: string | null;
	mode: string | undefined;
	wantedMode: string | undefined;
	workspace: string;
	workspaces: readonly string[];
	compactState: AcpCompactState;
}

export type AcpBridgeStatePatch = Partial<Omit<AcpBridgeState, "compactState">> & {
	compactState?: Partial<AcpCompactState>;
};

export interface AcpSetModePayload {
	mode: string;
}

export interface AcpCompactPayload {
	action?: "request" | "completed" | "failed";
	stale?: boolean;
	thresholdTokens?: number;
	lastCompactedAt?: number;
	reason?: string;
}

export interface AcpEventBusLike {
	events: {
		emit(channel: string, data: unknown): void;
		on(channel: string, handler: (data: unknown) => void): () => void;
	};
}

const DEFAULT_THRESHOLD_TOKENS = 300_000;

export function createDefaultAcpBridgeState(): AcpBridgeState {
	return {
		connected: false,
		cid: null,
		mode: undefined,
		wantedMode: undefined,
		workspace: "",
		workspaces: [],
		compactState: {
			stale: false,
			thresholdTokens: DEFAULT_THRESHOLD_TOKENS,
			lastCompactedAt: 0,
		},
	};
}

export function normalizeAcpBridgeState(raw: unknown, base?: AcpBridgeState): AcpBridgeState {
	const fallback = base ?? createDefaultAcpBridgeState();
	if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
		return fallback;
	}
	const obj = raw as Record<string, unknown>;
	const rawCompact =
		obj.compactState && typeof obj.compactState === "object" && !Array.isArray(obj.compactState)
			? (obj.compactState as Record<string, unknown>)
			: undefined;

	const threshold =
		typeof rawCompact?.thresholdTokens === "number" && Number.isFinite(rawCompact.thresholdTokens)
			? Math.max(0, Math.round(rawCompact.thresholdTokens))
			: fallback.compactState.thresholdTokens;
	const lastCompactedAt =
		typeof rawCompact?.lastCompactedAt === "number" && Number.isFinite(rawCompact.lastCompactedAt)
			? rawCompact.lastCompactedAt
			: fallback.compactState.lastCompactedAt;
	const stale = typeof rawCompact?.stale === "boolean" ? rawCompact.stale : fallback.compactState.stale;

	const workspaces = Array.isArray(obj.workspaces)
		? obj.workspaces.filter((w): w is string => typeof w === "string" && w.length > 0)
		: fallback.workspaces;

	const hasMode = Object.hasOwn(obj, "mode");
	const hasWantedMode = Object.hasOwn(obj, "wantedMode");
	const hasCid = Object.hasOwn(obj, "cid");

	return {
		connected: typeof obj.connected === "boolean" ? obj.connected : fallback.connected,
		cid: hasCid ? (typeof obj.cid === "string" && obj.cid.length > 0 ? obj.cid : null) : fallback.cid,
		mode: hasMode ? (typeof obj.mode === "string" && obj.mode.length > 0 ? obj.mode : undefined) : fallback.mode,
		wantedMode: hasWantedMode
			? typeof obj.wantedMode === "string" && obj.wantedMode.length > 0
				? obj.wantedMode
				: undefined
			: fallback.wantedMode,
		workspace: typeof obj.workspace === "string" ? obj.workspace : fallback.workspace,
		workspaces,
		compactState: {
			stale,
			thresholdTokens: threshold,
			lastCompactedAt,
		},
	};
}

function readRawGlobalSnapshot(): unknown {
	return (globalThis as Record<symbol, unknown>)[ACP_BRIDGE_SYMBOL];
}

function writeRawGlobalSnapshot(state: AcpBridgeState): void {
	(globalThis as Record<symbol, unknown>)[ACP_BRIDGE_SYMBOL] = state;
}

export function getAcpBridgeState(): AcpBridgeState {
	const raw = readRawGlobalSnapshot();
	return normalizeAcpBridgeState(raw);
}

export function setAcpBridgeState(patch: AcpBridgeStatePatch, pi?: AcpEventBusLike): AcpBridgeState {
	const current = getAcpBridgeState();
	const next = normalizeAcpBridgeState(patch, current);
	writeRawGlobalSnapshot(next);
	pi?.events?.emit(ACP_EVENT_STATE, next);
	return next;
}

export function resetAcpBridgeState(): AcpBridgeState {
	const fresh = createDefaultAcpBridgeState();
	writeRawGlobalSnapshot(fresh);
	return fresh;
}

export function subscribeAcpBridge(
	pi: AcpEventBusLike,
	fn: (state: AcpBridgeState) => void,
	opts?: { emitInitial?: boolean },
): () => void {
	if (opts?.emitInitial) {
		fn(getAcpBridgeState());
	}
	return pi.events.on(ACP_EVENT_STATE, (data) => {
		const next = normalizeAcpBridgeState(data, getAcpBridgeState());
		writeRawGlobalSnapshot(next);
		fn(next);
	});
}

export function requestAcpMode(pi: AcpEventBusLike, mode: string): void {
	const clean = mode.trim();
	if (!clean) return;
	const current = getAcpBridgeState();
	writeRawGlobalSnapshot({ ...current, wantedMode: clean });
	pi.events.emit(ACP_EVENT_SET_MODE, { mode: clean } satisfies AcpSetModePayload);
}

export function emitAcpCompact(pi: AcpEventBusLike, payload: AcpCompactPayload): void {
	if (payload.stale !== undefined || payload.thresholdTokens !== undefined || payload.lastCompactedAt !== undefined) {
		const current = getAcpBridgeState();
		const next = normalizeAcpBridgeState(
			{
				compactState: {
					...(payload.stale !== undefined ? { stale: payload.stale } : {}),
					...(payload.thresholdTokens !== undefined ? { thresholdTokens: payload.thresholdTokens } : {}),
					...(payload.lastCompactedAt !== undefined ? { lastCompactedAt: payload.lastCompactedAt } : {}),
				},
			},
			current,
		);
		writeRawGlobalSnapshot(next);
		pi.events.emit(ACP_EVENT_STATE, next);
	}
	pi.events.emit(ACP_EVENT_COMPACT, payload);
}
