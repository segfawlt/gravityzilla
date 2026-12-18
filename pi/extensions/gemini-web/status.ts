import { DEFAULT_SERVER_URL, normalizeBaseUrl } from "./config.ts";

export const DEFAULT_STATUS_TIMEOUT_MS = 8_000;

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
	startedAtMs: number;
	lastUpdatedAtMs: number;
	consecutiveErrors: number;
	pollError: string;
}

export interface FetchLiveStatusOptions {
	apiKey?: string;
	signal?: AbortSignal;
	timeoutMs?: number;
	fetchImpl?: typeof fetch;
}

export type FetchLiveStatusResult =
	| { ok: true; status: GeminiWebLiveStatus }
	| { ok: false; error: string; statusCode?: number };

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

function asInt(val: unknown): number {
	return typeof val === "number" && Number.isFinite(val) ? Math.max(0, Math.floor(val)) : 0;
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

export async function fetchChatLiveStatus(
	baseUrl: string,
	query: { cid?: string; sessionId?: string; limit?: number },
	opts: FetchLiveStatusOptions = {},
): Promise<FetchLiveStatusResult> {
	const fetchImpl = opts.fetchImpl ?? fetch;
	const timeoutMs = opts.timeoutMs ?? DEFAULT_STATUS_TIMEOUT_MS;
	const timeoutSignal = AbortSignal.timeout(timeoutMs);
	const combinedSignal = opts.signal ? AbortSignal.any([opts.signal, timeoutSignal]) : timeoutSignal;

	try {
		const cleanBaseUrl = normalizeBaseUrl(baseUrl) || DEFAULT_SERVER_URL;
		const params = new URLSearchParams();
		if (query.cid?.trim()) params.set("cid", query.cid.trim());
		if (query.sessionId?.trim()) params.set("session_id", query.sessionId.trim());
		if (typeof query.limit === "number" && Number.isFinite(query.limit) && query.limit > 0) {
			params.set("limit", String(Math.floor(query.limit)));
		}

		const headers: Record<string, string> = { Accept: "application/json" };
		const trimmedKey = opts.apiKey?.trim();
		if (trimmedKey && trimmedKey !== "unused") {
			headers.Authorization = `Bearer ${trimmedKey}`;
		}

		const res = await fetchImpl(`${cleanBaseUrl}/v1/chats/status?${params.toString()}`, {
			method: "GET",
			headers,
			redirect: "error",
			signal: combinedSignal,
		});
		if (!res.ok) {
			const text = (await res.text().catch(() => "")).trim();
			return {
				ok: false,
				statusCode: res.status,
				error: text ? `HTTP ${res.status}: ${text.slice(0, 140)}` : `HTTP ${res.status}`,
			};
		}
		const json = (await res.json()) as unknown;
		const parsed = normalizeLiveStatus(json);
		if (!parsed) {
			return { ok: false, error: "Invalid status response from server." };
		}
		return { ok: true, status: parsed };
	} catch (error) {
		return {
			ok: false,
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
		latestRid: remote.latestRid || state.latestRid,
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
