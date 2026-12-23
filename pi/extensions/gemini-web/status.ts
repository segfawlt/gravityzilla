import { DEFAULT_SERVER_URL, normalizeBaseUrl } from "./config.ts";

export const DEFAULT_STATUS_TIMEOUT_MS = 8_000;

export type BackendFetchFailureKind = "unreachable" | "auth" | "not-found" | "upstream" | "http" | "invalid";

export interface GeminiWebSubagentStatus {
	title: string;
	cid: string;
	running: boolean;
	done: boolean;
	stepsCount: number;
	latestStep: string;
	goal: string;
	latestThought: string;
}

export interface GeminiWebPlanStep {
	title: string;
	description: string;
	state: "pending" | "in_progress" | "completed";
}

export interface GeminiWebLiveStatus {
	cid: string;
	running: boolean;
	phase: string;
	localActive: boolean;
	remoteActive: boolean;
	actorActive: boolean;
	turnRunning: boolean;
	headline: string;
	latestThought: string;
	latestStep: string;
	stepsCount: number;
	mainStepsCount: number;
	subagentsRunning: number;
	subagentsTotal: number;
	subagents: GeminiWebSubagentStatus[];
	plan: GeminiWebPlanStep[];
	turnsCount: number;
	latestRid: string;
	latestRcid: string;
	latestTextLen: number;
	webUrl: string;
	remoteError: string;
}

export interface GeminiWebUiState {
	streamActive: boolean;
	remoteRunning: boolean;
	manualWatch: boolean;
	cid: string;
	sessionId: string;
	phase: string;
	headline: string;
	latestThoughtLine: string;
	latestStep: string;
	stepsCount: number;
	mainStepsCount: number;
	subagentsRunning: number;
	subagentsTotal: number;
	subagents: GeminiWebSubagentStatus[];
	plan: GeminiWebPlanStep[];
	turnsCount: number;
	latestRid: string;
	latestRcid: string;
	startedAtMs: number;
	lastUpdatedAtMs: number;
	consecutiveErrors: number;
	pollError: string;
}

export interface GeminiWebTranscriptTurn {
	role: string;
	text: string;
	thoughts: string;
	rid: string;
	rcid: string;
	ordinal: number;
}

export interface GeminiWebChatTranscript {
	cid: string;
	title: string;
	webUrl: string;
	cached: boolean;
	inProgress: boolean;
	totalTurns: number;
	returnedTurns: number;
	mode: string;
	turns: GeminiWebTranscriptTurn[];
}

export interface GeminiWebTrackedRequest {
	requestId: string;
	sessionId: string;
	cid: string;
	state: string;
	effectiveState: string;
	phase: string;
	temporary: boolean;
	detached: boolean;
	text: string;
	thoughts: string;
	rid: string;
	rcid: string;
	error: string;
}

export interface FetchLiveStatusOptions {
	apiKey?: string;
	signal?: AbortSignal;
	timeoutMs?: number;
	fetchImpl?: typeof fetch;
}

export type FetchLiveStatusResult =
	| { ok: true; status: GeminiWebLiveStatus }
	| { ok: false; error: string; statusCode?: number; failureKind?: BackendFetchFailureKind };

export interface FetchChatTranscriptOptions extends FetchLiveStatusOptions {
	tail?: number;
	role?: string;
	limit?: number;
	account?: number;
	cached?: boolean;
}

export type FetchChatTranscriptResult =
	| { ok: true; transcript: GeminiWebChatTranscript }
	| { ok: false; error: string; statusCode?: number; failureKind: BackendFetchFailureKind };

export interface FetchTrackedRequestOptions extends FetchLiveStatusOptions {
	includeOutput?: boolean;
}

export type FetchTrackedRequestResult =
	| { ok: true; request: GeminiWebTrackedRequest }
	| { ok: false; error: string; statusCode?: number; failureKind: BackendFetchFailureKind };

export interface WaitForRequestOptions extends FetchTrackedRequestOptions {
	timeoutSec?: number;
}

export type WaitForRequestResult =
	| { ok: true; settled: boolean; request: GeminiWebTrackedRequest }
	| { ok: false; error: string; statusCode?: number; failureKind: BackendFetchFailureKind };

export function createIdleUiState(): GeminiWebUiState {
	return {
		streamActive: false,
		remoteRunning: false,
		manualWatch: false,
		cid: "",
		sessionId: "",
		phase: "idle",
		headline: "",
		latestThoughtLine: "",
		latestStep: "",
		stepsCount: 0,
		mainStepsCount: 0,
		subagentsRunning: 0,
		subagentsTotal: 0,
		subagents: [],
		plan: [],
		turnsCount: 0,
		latestRid: "",
		latestRcid: "",
		startedAtMs: 0,
		lastUpdatedAtMs: 0,
		consecutiveErrors: 0,
		pollError: "",
	};
}

export function extractLatestLine(text: string): string {
	if (!text) return "";
	const lines = text.split(/\r?\n/);
	for (let i = lines.length - 1; i >= 0; i--) {
		const cleaned = lines[i]?.replace(/\s+/g, " ").trim() ?? "";
		if (cleaned) return cleaned;
	}
	return "";
}

function asString(val: unknown): string {
	return typeof val === "string" ? val.trim() : "";
}

function asRawString(val: unknown): string {
	return typeof val === "string" ? val : "";
}

function asInt(val: unknown): number {
	return typeof val === "number" && Number.isFinite(val) ? Math.max(0, Math.floor(val)) : 0;
}

function classifyHttpStatus(status: number): BackendFetchFailureKind {
	if (status === 401 || status === 403) return "auth";
	if (status === 404) return "not-found";
	if (status === 502 || status === 503 || status === 504) return "upstream";
	return "http";
}

function classifyFetchError(error: unknown): BackendFetchFailureKind {
	const msg = (error instanceof Error ? error.message : String(error)).toLowerCase();
	if (
		msg.includes("disallowed insecure http://") ||
		msg.includes("unsupported url scheme") ||
		msg.includes("invalid url")
	) {
		return "invalid";
	}
	return "unreachable";
}

function buildJsonAuthHeaders(apiKey: string | undefined): Record<string, string> {
	const headers: Record<string, string> = { Accept: "application/json" };
	const trimmedKey = apiKey?.trim();
	if (trimmedKey && trimmedKey !== "unused") {
		headers.Authorization = `Bearer ${trimmedKey}`;
	}
	return headers;
}

function buildCombinedSignal(signal: AbortSignal | undefined, timeoutMs: number): AbortSignal {
	const timeoutSignal = AbortSignal.timeout(timeoutMs);
	return signal ? AbortSignal.any([signal, timeoutSignal]) : timeoutSignal;
}

async function formatNonOkResponse(
	res: Response,
): Promise<{ ok: false; statusCode: number; error: string; failureKind: BackendFetchFailureKind }> {
	const text = (await res.text().catch(() => "")).trim();
	return {
		ok: false,
		statusCode: res.status,
		failureKind: classifyHttpStatus(res.status),
		error: text ? `HTTP ${res.status}: ${text.slice(0, 140)}` : `HTTP ${res.status}`,
	};
}

function normalizeSubagent(raw: unknown): GeminiWebSubagentStatus | null {
	if (!raw || typeof raw !== "object") return null;
	const rec = raw as Record<string, unknown>;
	const title = asString(rec.title);
	const cid = asString(rec.cid);
	if (!title && !cid) return null;
	return {
		title: title || cid,
		cid,
		running: Boolean(rec.running),
		done: Boolean(rec.done),
		stepsCount: asInt(rec.steps_count ?? rec.stepsCount),
		latestStep: asString(rec.latest_step ?? rec.latestStep),
		goal: asString(rec.goal),
		latestThought: asString(rec.latest_thought ?? rec.latestThought),
	};
}

function normalizePlanStep(raw: unknown): GeminiWebPlanStep | null {
	if (!raw || typeof raw !== "object") return null;
	const rec = raw as Record<string, unknown>;
	const title = asString(rec.title);
	const description = asString(rec.description);
	if (!title && !description) return null;
	const rawState = asString(rec.state);
	const state: GeminiWebPlanStep["state"] =
		rawState === "completed" || rawState === "in_progress" ? rawState : "pending";
	return { title: title || description, description: title ? description : "", state };
}

export function normalizeLiveStatus(raw: unknown): GeminiWebLiveStatus | null {
	if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
	const rec = raw as Record<string, unknown>;
	const subagents = Array.isArray(rec.subagents)
		? rec.subagents.map(normalizeSubagent).filter((item): item is GeminiWebSubagentStatus => item !== null)
		: [];
	const plan = Array.isArray(rec.plan)
		? rec.plan.map(normalizePlanStep).filter((item): item is GeminiWebPlanStep => item !== null)
		: [];
	const subagentsTotal = asInt(rec.subagents_total ?? rec.subagentsTotal) || subagents.length;
	const subagentsRunning =
		typeof rec.subagents_running === "number" || typeof rec.subagentsRunning === "number"
			? asInt(rec.subagents_running ?? rec.subagentsRunning)
			: subagents.filter((sa) => sa.running).length;

	return {
		cid: asString(rec.cid),
		running: Boolean(rec.running),
		phase: asString(rec.phase) || (rec.running ? "working" : "idle"),
		localActive: Boolean(rec.local_active ?? rec.localActive),
		remoteActive: Boolean(rec.remote_active ?? rec.remoteActive),
		actorActive: Boolean(rec.actor_active ?? rec.actorActive),
		turnRunning: Boolean(rec.turn_running ?? rec.turnRunning),
		headline: asString(rec.headline),
		latestThought: asString(rec.latest_thought ?? rec.latestThought),
		latestStep: asString(rec.latest_step ?? rec.latestStep),
		stepsCount: asInt(rec.steps_count ?? rec.stepsCount),
		mainStepsCount: asInt(rec.main_steps_count ?? rec.mainStepsCount),
		subagentsRunning,
		subagentsTotal,
		subagents,
		plan,
		turnsCount: asInt(rec.turns_count ?? rec.turnsCount),
		latestRid: asString(rec.latest_rid ?? rec.latestRid),
		latestRcid: asString(rec.latest_rcid ?? rec.latestRcid),
		latestTextLen: asInt(rec.latest_text_len ?? rec.latestTextLen),
		webUrl: asString(rec.web_url ?? rec.webUrl),
		remoteError: asString(rec.remote_error ?? rec.remoteError),
	};
}

function normalizeTranscriptTurn(raw: unknown, fallbackOrdinal: number): GeminiWebTranscriptTurn | null {
	if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
	const rec = raw as Record<string, unknown>;
	const role = asString(rec.role) || "assistant";
	const text = asRawString(rec.text ?? rec.content);
	const thoughts = asRawString(rec.thoughts ?? rec.thought ?? rec.reasoning_content);
	const rid = asString(rec.rid ?? rec.response_id ?? rec.responseId);
	const rcid = asString(rec.rcid ?? rec.choice_id ?? rec.choiceId);
	const rawOrd = rec.ordinal ?? rec.turn ?? rec.index;
	const ordinal =
		typeof rawOrd === "number" && Number.isFinite(rawOrd) ? Math.max(0, Math.floor(rawOrd)) : fallbackOrdinal;
	return { role, text, thoughts, rid, rcid, ordinal };
}

export function normalizeChatTranscript(raw: unknown, fallbackCid = ""): GeminiWebChatTranscript | null {
	if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
	const rec = raw as Record<string, unknown>;
	const rawTurns = Array.isArray(rec.turns) ? rec.turns : Array.isArray(rec.messages) ? rec.messages : null;
	if (!rawTurns) return null;
	const turns = rawTurns
		.map((item, idx) => normalizeTranscriptTurn(item, idx + 1))
		.filter((item): item is GeminiWebTranscriptTurn => item !== null);
	const totalTurns = asInt(rec.total_turns ?? rec.totalTurns ?? rec.turns_count ?? rec.turnsCount) || turns.length;
	const returnedTurns = asInt(rec.returned_turns ?? rec.returnedTurns) || turns.length;
	return {
		cid: asString(rec.cid) || fallbackCid,
		title: asString(rec.title),
		webUrl: asString(rec.web_url ?? rec.webUrl),
		cached: Boolean(rec.cached),
		inProgress: Boolean(rec.in_progress ?? rec.inProgress),
		totalTurns,
		returnedTurns,
		mode: asString(rec.mode),
		turns,
	};
}

export function normalizeTrackedRequest(raw: unknown, fallbackRequestId = ""): GeminiWebTrackedRequest | null {
	if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
	const outer = raw as Record<string, unknown>;
	const rec =
		outer.request && typeof outer.request === "object" && !Array.isArray(outer.request)
			? (outer.request as Record<string, unknown>)
			: outer;

	const requestId = asString(rec.request_id ?? rec.requestId ?? rec.req_id ?? rec.id) || fallbackRequestId;
	const state = asString(rec.state ?? rec.status).toLowerCase() || (rec.running === true ? "running" : "");
	const effectiveState = asString(rec.effective_state ?? rec.effectiveState).toLowerCase() || state;
	if (!requestId || (!state && !effectiveState)) return null;

	let text = asRawString(rec.text ?? rec.output_text ?? rec.outputText ?? rec.final_text ?? rec.finalText);
	if (!text && typeof rec.output === "string") {
		text = rec.output;
	} else if (!text && rec.output && typeof rec.output === "object" && !Array.isArray(rec.output)) {
		const outObj = rec.output as Record<string, unknown>;
		text = asRawString(outObj.text ?? outObj.content);
	}

	const thoughts = asRawString(
		rec.thoughts ?? rec.thought ?? rec.reasoning_text ?? rec.reasoningText ?? rec.reasoning_content,
	);
	const error = asString(rec.error ?? rec.error_message ?? rec.errorMessage ?? rec.detail);

	return {
		requestId,
		sessionId: asString(rec.session_id ?? rec.sessionId),
		cid: asString(rec.cid),
		state: state || effectiveState,
		effectiveState: effectiveState || state,
		phase: asString(rec.phase),
		temporary: Boolean(rec.temporary ?? rec.is_temporary ?? rec.isTemporary),
		detached: Boolean(rec.detached),
		text,
		thoughts,
		rid: asString(rec.rid ?? rec.latest_rid ?? rec.latestRid),
		rcid: asString(rec.rcid ?? rec.latest_rcid ?? rec.latestRcid),
		error,
	};
}

const TERMINAL_REQUEST_STATES = new Set([
	"done",
	"completed",
	"complete",
	"succeeded",
	"success",
	"finished",
	"error",
	"errored",
	"failed",
	"cancelled",
	"canceled",
	"aborted",
	"expired",
	"timed_out",
	"timeout",
]);

const ACTIVE_REQUEST_STATES = new Set([
	"running",
	"recovering",
	"stalled",
	"queued",
	"pending",
	"starting",
	"connecting",
	"streaming",
	"thinking",
	"working",
	"subagents",
	"in_progress",
	"active",
	"detached",
]);

export function isTrackedRequestActive(
	request: Pick<GeminiWebTrackedRequest, "state" | "effectiveState"> | null | undefined,
): boolean {
	if (!request) return false;
	const eff = request.effectiveState.trim().toLowerCase();
	const base = request.state.trim().toLowerCase();
	const candidate = eff || base;
	if (!candidate) return false;
	if (TERMINAL_REQUEST_STATES.has(candidate) || TERMINAL_REQUEST_STATES.has(base)) return false;
	return ACTIVE_REQUEST_STATES.has(candidate) || ACTIVE_REQUEST_STATES.has(base);
}

export async function fetchChatLiveStatus(
	baseUrl: string,
	query: { cid?: string; sessionId?: string; account?: number; limit?: number },
	opts: FetchLiveStatusOptions = {},
): Promise<FetchLiveStatusResult> {
	const fetchImpl = opts.fetchImpl ?? fetch;
	const timeoutMs = opts.timeoutMs ?? DEFAULT_STATUS_TIMEOUT_MS;
	const combinedSignal = buildCombinedSignal(opts.signal, timeoutMs);

	try {
		const cleanBaseUrl = normalizeBaseUrl(baseUrl) || DEFAULT_SERVER_URL;
		const params = new URLSearchParams();
		if (query.cid?.trim()) params.set("cid", query.cid.trim());
		if (query.sessionId?.trim()) params.set("session_id", query.sessionId.trim());
		if (typeof query.account === "number" && Number.isFinite(query.account) && query.account >= 0) {
			params.set("account", String(Math.max(0, Math.floor(query.account))));
		}
		if (typeof query.limit === "number" && Number.isFinite(query.limit) && query.limit > 0) {
			params.set("limit", String(Math.floor(query.limit)));
		}

		const res = await fetchImpl(`${cleanBaseUrl}/v1/chats/status?${params.toString()}`, {
			method: "GET",
			headers: buildJsonAuthHeaders(opts.apiKey),
			redirect: "error",
			signal: combinedSignal,
		});
		if (!res.ok) {
			return await formatNonOkResponse(res);
		}
		const json = (await res.json()) as unknown;
		const parsed = normalizeLiveStatus(json);
		if (!parsed) {
			return { ok: false, error: "Invalid status response from server.", failureKind: "invalid" };
		}
		return { ok: true, status: parsed };
	} catch (error) {
		return {
			ok: false,
			failureKind: classifyFetchError(error),
			error: error instanceof Error ? error.message : String(error),
		};
	}
}

export async function fetchChatTranscript(
	baseUrl: string,
	cid: string,
	opts: FetchChatTranscriptOptions = {},
): Promise<FetchChatTranscriptResult> {
	const cleanCid = cid.trim();
	if (!cleanCid) {
		return { ok: false, error: "Chat ID is required.", failureKind: "invalid" };
	}

	const fetchImpl = opts.fetchImpl ?? fetch;
	const timeoutMs = opts.timeoutMs ?? DEFAULT_STATUS_TIMEOUT_MS;
	const combinedSignal = buildCombinedSignal(opts.signal, timeoutMs);

	try {
		const cleanBaseUrl = normalizeBaseUrl(baseUrl) || DEFAULT_SERVER_URL;
		const tail =
			typeof opts.tail === "number" && Number.isFinite(opts.tail) && opts.tail > 0 ? Math.floor(opts.tail) : 20;
		const role = opts.role === undefined ? "assistant" : opts.role.trim();
		const limit =
			typeof opts.limit === "number" && Number.isFinite(opts.limit) && opts.limit > 0 ? Math.floor(opts.limit) : 200;

		const params = new URLSearchParams();
		params.set("tail", String(tail));
		if (role) params.set("role", role);
		params.set("limit", String(limit));
		if (typeof opts.account === "number" && Number.isFinite(opts.account) && opts.account >= 0) {
			params.set("account", String(Math.max(0, Math.floor(opts.account))));
		}
		if (opts.cached !== undefined) {
			params.set("cached", opts.cached ? "true" : "false");
		}

		const res = await fetchImpl(`${cleanBaseUrl}/v1/chats/${encodeURIComponent(cleanCid)}?${params.toString()}`, {
			method: "GET",
			headers: buildJsonAuthHeaders(opts.apiKey),
			redirect: "error",
			signal: combinedSignal,
		});
		if (!res.ok) {
			return await formatNonOkResponse(res);
		}
		const json = (await res.json()) as unknown;
		const parsed = normalizeChatTranscript(json, cleanCid);
		if (!parsed) {
			return { ok: false, error: "Invalid chat transcript response from server.", failureKind: "invalid" };
		}
		return { ok: true, transcript: parsed };
	} catch (error) {
		return {
			ok: false,
			failureKind: classifyFetchError(error),
			error: error instanceof Error ? error.message : String(error),
		};
	}
}

export async function resolveBackendRequest(
	baseUrl: string,
	query: { cid?: string; sessionId?: string },
	opts: FetchTrackedRequestOptions = {},
): Promise<FetchTrackedRequestResult> {
	const cleanCid = query.cid?.trim() ?? "";
	const cleanSessionId = query.sessionId?.trim() ?? "";
	if (!cleanCid && !cleanSessionId) {
		return { ok: false, error: "Either cid or sessionId is required.", failureKind: "invalid" };
	}

	const fetchImpl = opts.fetchImpl ?? fetch;
	const timeoutMs = opts.timeoutMs ?? DEFAULT_STATUS_TIMEOUT_MS;
	const combinedSignal = buildCombinedSignal(opts.signal, timeoutMs);

	try {
		const cleanBaseUrl = normalizeBaseUrl(baseUrl) || DEFAULT_SERVER_URL;
		const params = new URLSearchParams();
		if (cleanCid) params.set("cid", cleanCid);
		if (cleanSessionId) params.set("session_id", cleanSessionId);
		if (opts.includeOutput !== undefined) {
			params.set("include_output", opts.includeOutput ? "true" : "false");
		}

		const res = await fetchImpl(`${cleanBaseUrl}/v1/requests/resolve?${params.toString()}`, {
			method: "GET",
			headers: buildJsonAuthHeaders(opts.apiKey),
			redirect: "error",
			signal: combinedSignal,
		});
		if (!res.ok) {
			return await formatNonOkResponse(res);
		}
		const json = (await res.json()) as unknown;
		const parsed = normalizeTrackedRequest(json);
		if (!parsed) {
			return { ok: false, error: "Invalid tracked request response from server.", failureKind: "invalid" };
		}
		return { ok: true, request: parsed };
	} catch (error) {
		return {
			ok: false,
			failureKind: classifyFetchError(error),
			error: error instanceof Error ? error.message : String(error),
		};
	}
}

export async function fetchRequestOutput(
	baseUrl: string,
	requestId: string,
	opts: FetchTrackedRequestOptions = {},
): Promise<FetchTrackedRequestResult> {
	const cleanId = requestId.trim();
	if (!cleanId) {
		return { ok: false, error: "Request ID is required.", failureKind: "invalid" };
	}

	const fetchImpl = opts.fetchImpl ?? fetch;
	const timeoutMs = opts.timeoutMs ?? DEFAULT_STATUS_TIMEOUT_MS;
	const combinedSignal = buildCombinedSignal(opts.signal, timeoutMs);

	try {
		const cleanBaseUrl = normalizeBaseUrl(baseUrl) || DEFAULT_SERVER_URL;
		const includeOutput = opts.includeOutput ?? true;
		const params = new URLSearchParams({ include_output: includeOutput ? "true" : "false" });

		const res = await fetchImpl(`${cleanBaseUrl}/v1/requests/${encodeURIComponent(cleanId)}?${params.toString()}`, {
			method: "GET",
			headers: buildJsonAuthHeaders(opts.apiKey),
			redirect: "error",
			signal: combinedSignal,
		});
		if (!res.ok) {
			return await formatNonOkResponse(res);
		}
		const json = (await res.json()) as unknown;
		const parsed = normalizeTrackedRequest(json, cleanId);
		if (!parsed) {
			return { ok: false, error: "Invalid request output response from server.", failureKind: "invalid" };
		}
		return { ok: true, request: parsed };
	} catch (error) {
		return {
			ok: false,
			failureKind: classifyFetchError(error),
			error: error instanceof Error ? error.message : String(error),
		};
	}
}

export function clampWaitTimeoutSec(timeoutSec: number | undefined): number {
	if (typeof timeoutSec !== "number" || !Number.isFinite(timeoutSec)) {
		return 5;
	}
	return Math.min(30, Math.max(0.1, timeoutSec));
}

export async function waitForRequest(
	baseUrl: string,
	requestId: string,
	opts: WaitForRequestOptions = {},
): Promise<WaitForRequestResult> {
	const cleanId = requestId.trim();
	if (!cleanId) {
		return { ok: false, error: "Request ID is required.", failureKind: "invalid" };
	}

	const clampedSec = clampWaitTimeoutSec(opts.timeoutSec);
	const fetchImpl = opts.fetchImpl ?? fetch;
	const timeoutMs = opts.timeoutMs ?? Math.max(DEFAULT_STATUS_TIMEOUT_MS, Math.ceil(clampedSec * 1_000) + 3_000);
	const combinedSignal = buildCombinedSignal(opts.signal, timeoutMs);

	try {
		const cleanBaseUrl = normalizeBaseUrl(baseUrl) || DEFAULT_SERVER_URL;
		const includeOutput = opts.includeOutput ?? true;
		const params = new URLSearchParams({
			timeout: String(clampedSec),
			include_output: includeOutput ? "true" : "false",
		});

		const res = await fetchImpl(
			`${cleanBaseUrl}/v1/requests/${encodeURIComponent(cleanId)}/wait?${params.toString()}`,
			{
				method: "GET",
				headers: buildJsonAuthHeaders(opts.apiKey),
				redirect: "error",
				signal: combinedSignal,
			},
		);
		if (!res.ok) {
			return await formatNonOkResponse(res);
		}
		const json = (await res.json()) as unknown;
		const parsed = normalizeTrackedRequest(json, cleanId);
		if (!parsed) {
			return { ok: false, error: "Invalid request wait response from server.", failureKind: "invalid" };
		}
		const rawRec = json && typeof json === "object" && !Array.isArray(json) ? (json as Record<string, unknown>) : {};
		const settled = typeof rawRec.settled === "boolean" ? rawRec.settled : !isTrackedRequestActive(parsed);
		return { ok: true, settled, request: parsed };
	} catch (error) {
		return {
			ok: false,
			failureKind: classifyFetchError(error),
			error: error instanceof Error ? error.message : String(error),
		};
	}
}

export function applyRemoteStatus(
	state: GeminiWebUiState,
	remote: GeminiWebLiveStatus,
	nowMs: number = Date.now(),
): GeminiWebUiState {
	const nextPhase =
		remote.subagentsRunning > 0
			? "subagents"
			: remote.phase && remote.phase !== "idle"
				? remote.phase
				: state.streamActive
					? state.phase
					: "idle";

	const nextLatestRid = remote.latestRid || state.latestRid;
	const nextLatestRcid =
		remote.latestRid && remote.latestRid !== state.latestRid
			? remote.latestRcid
			: remote.latestRcid || state.latestRcid;

	return {
		...state,
		remoteRunning: remote.running,
		cid: remote.cid || state.cid,
		phase: nextPhase,
		headline: remote.headline || state.headline,
		latestThoughtLine: extractLatestLine(remote.latestThought) || state.latestThoughtLine,
		latestStep: remote.latestStep || state.latestStep,
		stepsCount: remote.stepsCount > 0 ? remote.stepsCount : state.stepsCount,
		mainStepsCount: remote.mainStepsCount > 0 ? remote.mainStepsCount : state.mainStepsCount,
		subagentsRunning: remote.subagentsRunning,
		subagentsTotal: remote.subagentsTotal,
		subagents: remote.subagents.length > 0 ? remote.subagents : state.subagents,
		plan: remote.plan.length > 0 ? remote.plan : state.plan,
		turnsCount: remote.turnsCount > 0 ? remote.turnsCount : state.turnsCount,
		latestRid: nextLatestRid,
		latestRcid: nextLatestRcid,
		lastUpdatedAtMs: nowMs,
		consecutiveErrors: 0,
		pollError: remote.remoteError,
	};
}

export function formatElapsed(elapsedMs: number): string {
	const totalSec = Math.max(0, Math.floor(elapsedMs / 1000));
	if (totalSec < 60) return `${totalSec}s`;
	const mins = Math.floor(totalSec / 60);
	const secs = totalSec % 60;
	if (mins < 60) return `${mins}m ${String(secs).padStart(2, "0")}s`;
	const hrs = Math.floor(mins / 60);
	const remMins = mins % 60;
	return `${hrs}h ${String(remMins).padStart(2, "0")}m`;
}

export function truncateSingleLine(text: string, maxLen: number): string {
	const clean = text.replace(/\s+/g, " ").trim();
	if (!clean || maxLen <= 0) return "";
	if (clean.length <= maxLen) return clean;
	if (maxLen <= 3) return clean.slice(0, maxLen);
	return `${clean.slice(0, maxLen - 3)}...`;
}

function phaseLabel(phase: string): string {
	switch (phase) {
		case "connecting":
			return "Connecting";
		case "thinking":
			return "Thinking";
		case "working":
			return "Working";
		case "subagents":
			return "Running subagents";
		case "streaming":
			return "Streaming";
		case "recovering":
			return "Recovering";
		default:
			return phase ? phase.charAt(0).toUpperCase() + phase.slice(1) : "Working";
	}
}

export function formatWorkingLine(state: GeminiWebUiState, nowMs: number = Date.now()): string {
	const parts: string[] = [];
	if (state.subagentsRunning > 0) {
		parts.push(`${state.subagentsRunning}/${state.subagentsTotal} subagents running`);
	} else {
		parts.push(phaseLabel(state.phase));
	}
	if (state.stepsCount > 0) {
		parts.push(`${state.stepsCount} ${state.stepsCount === 1 ? "step" : "steps"}`);
	}
	const detail = state.latestStep || state.latestThoughtLine || state.headline;
	if (detail) {
		parts.push(truncateSingleLine(detail, 56));
	} else if (state.startedAtMs > 0 && nowMs >= state.startedAtMs) {
		parts.push(formatElapsed(nowMs - state.startedAtMs));
	}
	return parts.join(" · ");
}

export function formatFooterBadge(state: GeminiWebUiState): string {
	const active = state.streamActive || state.remoteRunning;
	if (!active) return "gw: tasks";
	if (state.subagentsRunning > 0) {
		const stepsPart = state.stepsCount > 0 ? ` · ${state.stepsCount} steps` : "";
		return `gw: tasks · ${state.subagentsRunning}/${state.subagentsTotal} subagents${stepsPart}`;
	}
	const phaseWord =
		state.phase === "connecting" || state.phase === "thinking" || state.phase === "streaming"
			? state.phase
			: "running";
	if (state.stepsCount > 0) {
		return `gw: tasks · ${phaseWord} · ${state.stepsCount} steps`;
	}
	return `gw: tasks · ${phaseWord}`;
}

export function formatStatusWidgetLines(
	state: GeminiWebUiState,
	maxWidth: number = 100,
	nowMs: number = Date.now(),
): string[] | undefined {
	if (!state.streamActive && !state.remoteRunning) {
		return undefined;
	}
	const width = Math.max(24, Math.floor(maxWidth));
	const lines: string[] = [];

	const headerParts = ["Gemini Web", phaseLabel(state.phase)];
	if (state.subagentsTotal > 0) {
		headerParts.push(`${state.subagentsRunning}/${state.subagentsTotal} subagents`);
	}
	if (state.stepsCount > 0) {
		headerParts.push(`${state.stepsCount} ${state.stepsCount === 1 ? "step" : "steps"}`);
	}
	if (state.startedAtMs > 0 && nowMs >= state.startedAtMs) {
		headerParts.push(formatElapsed(nowMs - state.startedAtMs));
	}
	lines.push(truncateSingleLine(headerParts.join(" · "), width));

	const pushIndented = (prefix: string, body: string) => {
		const clipped = truncateSingleLine(body, Math.max(8, width - prefix.length));
		if (clipped) lines.push(`${prefix}${clipped}`);
	};

	const activity = state.latestStep || state.latestThoughtLine || state.headline;
	if (activity) {
		pushIndented("  › ", activity);
	}

	if (state.subagents.length > 0) {
		const ordered = [...state.subagents].sort((a, b) => Number(b.running) - Number(a.running));
		const visible = ordered.slice(0, 3);
		for (const sa of visible) {
			const icon = sa.running ? "●" : "✓";
			const saSteps = sa.stepsCount > 0 ? ` (${sa.stepsCount} steps)` : sa.running ? " (starting)" : "";
			const detail = sa.running ? sa.latestThought || sa.latestStep : "";
			const body = detail ? `${sa.title}${saSteps} — ${detail}` : `${sa.title}${saSteps}`;
			pushIndented(`  ${icon} `, body);
		}
		if (ordered.length > 3) {
			pushIndented("  ", `+${ordered.length - 3} more subagents`);
		}
	} else if (state.plan.length > 0) {
		const currentStep = state.plan.find((p) => p.state === "in_progress") ?? state.plan[0];
		if (currentStep) {
			const doneCount = state.plan.filter((p) => p.state === "completed").length;
			const mark = currentStep.state === "completed" ? "✓" : currentStep.state === "in_progress" ? "●" : "○";
			pushIndented(`  ${mark} `, `${currentStep.title} (${doneCount}/${state.plan.length})`);
		}
	}

	if (state.consecutiveErrors >= 2 && state.pollError) {
		pushIndented("  ! ", `status poll retrying (${state.pollError})`);
	}

	return lines;
}

export function formatStatusNotification(remote: GeminiWebLiveStatus): string {
	const parts = [`Gemini Web (${remote.cid || "session"}): ${remote.running ? phaseLabel(remote.phase) : "idle"}`];
	if (remote.subagentsTotal > 0) {
		parts.push(`${remote.subagentsRunning}/${remote.subagentsTotal} subagents`);
	}
	if (remote.stepsCount > 0) {
		parts.push(`${remote.stepsCount} steps`);
	}
	const detail = remote.latestStep || remote.latestThought || remote.headline;
	if (detail) {
		parts.push(truncateSingleLine(detail, 70));
	}
	return parts.join(" · ");
}
