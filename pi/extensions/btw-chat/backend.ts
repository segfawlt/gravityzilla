import { type ChildProcessByStdio, spawn } from "node:child_process";
import { basename } from "node:path";
import type { Readable } from "node:stream";
import { StringDecoder } from "node:string_decoder";
import type {
	Api,
	AssistantMessage,
	AssistantMessageEventStream,
	Context,
	Message,
	Model,
	Usage,
} from "@earendil-works/pi-ai";
import { resolveAgyBinary } from "../_shared/bins.ts";
import { isAgyProvider, mapEffortToAgy } from "../_shared/models.ts";

export { mapEffortToAgy };

export const DEFAULT_BTW_TIMEOUT_MS = 120_000;
export const DEFAULT_BTW_MAX_BUFFER_BYTES = 16 * 1024 * 1024;

export const ZERO_USAGE: Usage = {
	input: 0,
	output: 0,
	cacheRead: 0,
	cacheWrite: 0,
	totalTokens: 0,
	cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
};

export interface ModelLike {
	provider?: string;
	id?: string;
	name?: string;
	reasoning?: boolean;
	thinkingLevelMap?: Record<string, string | null | undefined>;
}

export interface BtwHistoryMessage {
	role: "user" | "assistant" | "error";
	text: string;
}

export interface AgyTurnResult {
	conversationId: string;
	response: string;
	status: string;
	error?: string;
}

export interface BtwToolStep {
	stepIndex: number;
	state: "ACTIVE" | "DONE";
	toolName: string;
	summary: string;
	detail?: string;
	isError?: boolean;
	durationSeconds?: number;
}

export type AgyStreamEvent =
	| { kind: "init"; conversationId: string }
	| { kind: "text_delta"; stepIndex: number; state: "ACTIVE" | "DONE"; delta: string }
	| { kind: "tool_step"; step: BtwToolStep }
	| { kind: "result"; result: AgyTurnResult }
	| { kind: "legacy_result"; result: AgyTurnResult };

interface BranchEntryLike {
	type?: unknown;
	message?: {
		role?: unknown;
		content?: unknown;
	};
}

export function extractTextContent(content: unknown): string {
	if (typeof content === "string") return content.trim();
	if (!Array.isArray(content)) return "";
	const parts: string[] = [];
	for (const block of content) {
		if (
			block &&
			typeof block === "object" &&
			(block as { type?: unknown }).type === "text" &&
			typeof (block as { text?: unknown }).text === "string"
		) {
			const t = (block as { text: string }).text.trim();
			if (t) parts.push(t);
		}
	}
	return parts.join("\n").trim();
}

export function buildMainContextSnapshot(branch: readonly unknown[], maxTurns = 12, maxChars = 8000): string {
	if (!Array.isArray(branch) || branch.length === 0) return "";
	const turns: string[] = [];
	for (const rawEntry of branch) {
		const entry = rawEntry as BranchEntryLike | null | undefined;
		if (entry?.type !== "message" || !entry.message) continue;
		const role = entry.message.role;
		if (role !== "user" && role !== "assistant") continue;
		const text = extractTextContent(entry.message.content);
		if (!text) continue;
		const clipped = text.length > 2000 ? `${text.slice(0, 1997)}...` : text;
		turns.push(`[${role}]: ${clipped}`);
	}
	if (turns.length === 0) return "";

	const recent = turns.slice(-maxTurns);
	const kept: string[] = [];
	let total = 0;
	for (let i = recent.length - 1; i >= 0; i--) {
		const item = recent[i];
		if (!item) continue;
		const nextLen = total + item.length + (kept.length > 0 ? 1 : 0);
		if (nextLen > maxChars) {
			if (kept.length === 0) {
				kept.unshift(item.slice(0, maxChars));
			}
			break;
		}
		kept.unshift(item);
		total = nextLen;
	}
	return kept.join("\n");
}

export function buildBtwSystemPrompt(snapshot: string): string {
	const parts = [
		"You are answering a read-only /btw side question while the user's main coding session stays separate. Give a complete, clear answer (and inspect files with read-only tools when helpful). Do not edit files or run mutating commands.",
	];
	if (snapshot.trim()) {
		parts.push(`<main_session_context>\n${snapshot.trim()}\n</main_session_context>`);
	}
	return parts.join("\n\n");
}

export function buildBtwPrompt(
	question: string,
	snapshot: string,
	isFirstTurn: boolean,
	priorMessages?: readonly BtwHistoryMessage[],
): string {
	const cleanQ = question.trim();
	if (!isFirstTurn) return cleanQ;
	const parts = [buildBtwSystemPrompt(snapshot)];
	if (priorMessages && priorMessages.length > 0) {
		const historyLines: string[] = [];
		for (const msg of priorMessages) {
			if (msg.role !== "user" && msg.role !== "assistant") continue;
			const t = msg.text.trim();
			if (!t) continue;
			const clipped = t.length > 2000 ? `${t.slice(0, 1997)}...` : t;
			historyLines.push(`[${msg.role}]: ${clipped}`);
		}
		if (historyLines.length > 0) {
			parts.push(`<side_chat_history>\n${historyLines.join("\n")}\n</side_chat_history>`);
		}
	}
	parts.push(`Question: ${cleanQ}`);
	return parts.join("\n\n");
}

function buildPiMessagesFromHistory(model: Model<Api>, messages: readonly BtwHistoryMessage[]): Message[] {
	const now = Date.now();
	const out: Message[] = [];
	for (const msg of messages) {
		const text = msg.text.trim();
		if (!text) continue;
		if (msg.role === "user") {
			out.push({ role: "user", content: text, timestamp: now });
		} else if (msg.role === "assistant") {
			const assistantMsg: AssistantMessage = {
				role: "assistant",
				api: model.api,
				provider: model.provider,
				model: model.id,
				content: [{ type: "text", text }],
				usage: ZERO_USAGE,
				stopReason: "stop",
				timestamp: now,
			};
			out.push(assistantMsg);
		}
	}
	return out;
}

/**
 * Stream a `/btw` side-chat turn through Pi's ModelRegistry for non-Antigravity providers.
 */
export async function runRegistryBtwTurn(opts: {
	model: Model<Api>;
	effort?: string;
	snapshot: string;
	messages: readonly BtwHistoryMessage[];
	signal?: AbortSignal;
	streamSimple: (
		model: Model<Api>,
		context: Context,
		options?: { reasoning?: string; signal?: AbortSignal },
	) => AssistantMessageEventStream;
	onDelta?: (delta: string) => void;
}): Promise<string> {
	if (opts.signal?.aborted) {
		throw new Error("Aborted");
	}
	const systemPrompt = buildBtwSystemPrompt(opts.snapshot);
	const messages = buildPiMessagesFromHistory(opts.model, opts.messages);
	const mappedReasoning =
		opts.model.reasoning && opts.effort && opts.effort !== "off"
			? !opts.model.thinkingLevelMap ||
				(opts.model.thinkingLevelMap as Record<string, string | null | undefined>)[opts.effort] != null
				? opts.effort
				: undefined
			: undefined;

	const stream = opts.streamSimple(
		opts.model,
		{ systemPrompt, messages },
		{
			...(mappedReasoning ? { reasoning: mappedReasoning } : {}),
			...(opts.signal ? { signal: opts.signal } : {}),
		},
	);

	let full = "";
	for await (const ev of stream) {
		if (opts.signal?.aborted) {
			throw new Error("Aborted");
		}
		if (ev.type === "text_delta" && ev.delta) {
			full += ev.delta;
			opts.onDelta?.(ev.delta);
		} else if (ev.type === "error") {
			throw new Error(ev.error?.errorMessage || "Side-chat stream failed.");
		}
	}
	return full.trim();
}

export function buildAgyArgs(opts: {
	prompt: string;
	conversationId?: string | null;
	model?: ModelLike;
	effort?: string;
}): string[] {
	const args = ["--output-format", "stream-json", "--disable-slash-commands", "--mode", "plan"];
	if (isAgyProvider(opts.model) && opts.model?.id && opts.model.id !== "default") {
		args.push("--model", opts.model.id);
		if (opts.model.reasoning && opts.effort) {
			const map = opts.model.thinkingLevelMap;
			const allowed = !map || map[opts.effort] != null;
			if (allowed) {
				const mapped = mapEffortToAgy(opts.effort);
				if (mapped) args.push("--effort", mapped);
			}
		}
	}
	if (opts.conversationId) {
		args.push("--conversation", opts.conversationId);
	}
	// Attached form (-p=...) prevents agy from swallowing subsequent flags as the prompt
	args.push(`-p=${opts.prompt}`);
	return args;
}

function tryParseJsonObject(raw: string): Record<string, unknown> | null {
	try {
		const parsed = JSON.parse(raw) as unknown;
		return parsed && typeof parsed === "object" && !Array.isArray(parsed)
			? (parsed as Record<string, unknown>)
			: null;
	} catch {
		return null;
	}
}

function asString(value: unknown): string {
	return typeof value === "string" ? value.trim() : "";
}

function asPositiveInt(value: unknown): number | undefined {
	return typeof value === "number" && Number.isInteger(value) && value > 0 ? value : undefined;
}

function truncateSingleLine(text: string, limit: number): string {
	const single = text.replace(/\s+/g, " ").trim();
	return single.length > limit ? `${single.slice(0, limit - 1)}…` : single;
}

function pickParam(params: Record<string, unknown>, keys: readonly string[]): string {
	for (const key of keys) {
		const val = asString(params[key]);
		if (val) return val;
	}
	return "";
}

function parseToolParameters(raw: unknown): Record<string, unknown> {
	if (raw && typeof raw === "object" && !Array.isArray(raw)) {
		return raw as Record<string, unknown>;
	}
	if (typeof raw === "string" && raw.trim().startsWith("{")) {
		return tryParseJsonObject(raw) ?? {};
	}
	return {};
}

function formatLineRange(start: number | undefined, end: number | undefined): string {
	if (start === undefined) return "";
	if (end !== undefined && end !== start) return `#L${start}-${end}`;
	return `#L${start}`;
}

const READ_TOOL_NAMES = new Set(["read_file", "view_file", "view_file_outline", "view_code_item", "read_resource"]);
const SEARCH_TOOL_NAMES = new Set([
	"grep_search",
	"find_by_name",
	"list_dir",
	"list_resources",
	"search_web",
	"gemini_search_docs",
]);
const SHELL_TOOL_NAMES = new Set(["run_command", "command_status", "bash", "execute"]);
const FETCH_TOOL_NAMES = new Set(["read_url_content", "fetch_url", "gemini_get_doc"]);
const EDIT_TOOL_NAMES = new Set(["edit_file", "write_file", "replace_file_content", "multi_replace_file_content"]);

export function formatAgyToolStep(stepUpdate: Record<string, unknown>): BtwToolStep | null {
	const stepIndex = typeof stepUpdate.step_index === "number" ? stepUpdate.step_index : -1;
	const state: "ACTIVE" | "DONE" = stepUpdate.state === "ACTIVE" ? "ACTIVE" : "DONE";
	const toolInfo =
		stepUpdate.tool_info && typeof stepUpdate.tool_info === "object" && !Array.isArray(stepUpdate.tool_info)
			? (stepUpdate.tool_info as Record<string, unknown>)
			: undefined;
	const subagentInfo =
		stepUpdate.subagent_info &&
		typeof stepUpdate.subagent_info === "object" &&
		!Array.isArray(stepUpdate.subagent_info)
			? (stepUpdate.subagent_info as Record<string, unknown>)
			: undefined;
	const toolName = asString(stepUpdate.tool_name) || asString(toolInfo?.name) || "tool";
	const lowerName = toolName.toLowerCase();
	const params = parseToolParameters(toolInfo?.parameters);
	const subagents = Array.isArray(subagentInfo?.subagents) ? subagentInfo.subagents : [];

	let activeVerb = "Running";
	let doneVerb = "Ran";
	let target = "";

	if (subagents.length > 0 || lowerName === "invoke_subagent") {
		activeVerb = "Delegating";
		doneVerb = "Delegated";
		const labels = subagents
			.map((entry) => {
				if (!entry || typeof entry !== "object") return "";
				const rec = entry as Record<string, unknown>;
				return asString(rec.role) || asString(rec.type_name);
			})
			.filter(Boolean);
		target =
			labels.length > 0
				? labels.join(", ")
				: pickParam(params, ["Role", "role", "TypeName", "type_name"]) || "subagent";
	} else if (READ_TOOL_NAMES.has(lowerName)) {
		activeVerb = "Analyzing";
		doneVerb = "Analyzed";
		const rawPath = pickParam(params, ["Path", "TargetFile", "AbsolutePath", "File", "path", "file", "Uri"]);
		const range = formatLineRange(
			asPositiveInt(params.StartLine ?? params.start_line),
			asPositiveInt(params.EndLine ?? params.end_line),
		);
		target = rawPath ? `${basename(rawPath) || rawPath}${range ? ` ${range}` : ""}` : toolName;
	} else if (SEARCH_TOOL_NAMES.has(lowerName)) {
		activeVerb = "Searching";
		doneVerb = "Searched";
		target =
			pickParam(params, ["Query", "query", "Pattern", "pattern", "SearchPath", "DirectoryPath", "Path", "path"]) ||
			toolName;
	} else if (SHELL_TOOL_NAMES.has(lowerName)) {
		activeVerb = "Running";
		doneVerb = "Ran";
		target = pickParam(params, ["toolSummary", "CommandLine", "command", "cmd"]) || toolName;
	} else if (FETCH_TOOL_NAMES.has(lowerName)) {
		activeVerb = "Fetching";
		doneVerb = "Fetched";
		target = pickParam(params, ["Url", "url", "chunk_id", "toolSummary"]) || toolName;
	} else if (EDIT_TOOL_NAMES.has(lowerName)) {
		activeVerb = "Editing";
		doneVerb = "Edited";
		const rawPath = pickParam(params, ["Path", "TargetFile", "path"]);
		target = rawPath ? basename(rawPath) || rawPath : toolName;
	} else {
		target = pickParam(params, ["toolSummary", "ToolName", "tool_name"]) || toolName;
	}

	const verb = state === "ACTIVE" ? activeVerb : doneVerb;
	const summary = `${verb} ${truncateSingleLine(target, 72)}`;
	const rawError = typeof toolInfo?.error === "string" ? toolInfo.error : "";
	const isError = rawError.trim().length > 0;
	const firstErrorLine = isError
		? rawError
				.split(/\r?\n/)
				.map((line) => line.trim())
				.find((line) => line.length > 0)
		: undefined;
	const durationSeconds =
		typeof stepUpdate.duration_seconds === "number" && Number.isFinite(stepUpdate.duration_seconds)
			? stepUpdate.duration_seconds
			: undefined;

	return {
		stepIndex,
		state,
		toolName,
		summary,
		...(isError ? { isError: true } : {}),
		...(firstErrorLine ? { detail: truncateSingleLine(firstErrorLine, 90) } : {}),
		...(durationSeconds !== undefined ? { durationSeconds } : {}),
	};
}

function toAgyTurnResult(obj: Record<string, unknown>, fallbackCid = ""): AgyTurnResult {
	return {
		conversationId: asString(obj.conversation_id) || fallbackCid,
		response: typeof obj.response === "string" ? obj.response.trim() : "",
		status: typeof obj.status === "string" ? obj.status : "",
		error: typeof obj.error === "string" && obj.error ? obj.error : undefined,
	};
}

export function parseAgyStreamLine(line: string): AgyStreamEvent | null {
	const trimmed = line.trim();
	if (!trimmed.startsWith("{")) return null;
	const obj = tryParseJsonObject(trimmed);
	if (!obj) return null;

	const eventName = typeof obj.event === "string" ? obj.event : "";
	if (eventName === "init") {
		const cid = asString(obj.conversation_id);
		return { kind: "init", conversationId: cid };
	}

	if (eventName === "step_update") {
		const stepUpdate =
			obj.step_update && typeof obj.step_update === "object" && !Array.isArray(obj.step_update)
				? (obj.step_update as Record<string, unknown>)
				: null;
		if (!stepUpdate) return null;
		const stepType = typeof stepUpdate.step_type === "string" ? stepUpdate.step_type : "";
		if (stepType === "user_input" || stepType === "checkpoint") return null;
		if (stepType === "agent_response") {
			const delta = stepUpdate.text_delta;
			if (typeof delta !== "string" || !delta) return null;
			const stepIndex = typeof stepUpdate.step_index === "number" ? stepUpdate.step_index : -1;
			const state: "ACTIVE" | "DONE" = stepUpdate.state === "ACTIVE" ? "ACTIVE" : "DONE";
			return { kind: "text_delta", stepIndex, state, delta };
		}
		if (stepType === "tool" || stepUpdate.tool_info !== undefined || stepUpdate.subagent_info !== undefined) {
			const step = formatAgyToolStep(stepUpdate);
			return step ? { kind: "tool_step", step } : null;
		}
		return null;
	}

	if (eventName === "result") {
		const resObj =
			obj.result && typeof obj.result === "object" && !Array.isArray(obj.result)
				? (obj.result as Record<string, unknown>)
				: typeof obj.status === "string" || typeof obj.error === "string" || typeof obj.response === "string"
					? obj
					: null;
		if (!resObj) return null;
		return { kind: "result", result: toAgyTurnResult(resObj, asString(obj.conversation_id)) };
	}

	if (
		!eventName &&
		(typeof obj.response === "string" || typeof obj.status === "string" || typeof obj.conversation_id === "string")
	) {
		return { kind: "legacy_result", result: toAgyTurnResult(obj) };
	}
	return null;
}

export function parseAgyJsonOutput(stdout: string): AgyTurnResult {
	const trimmed = stdout.trim();
	if (!trimmed) {
		throw new Error("agy returned empty output.");
	}

	let obj = trimmed.startsWith("{") ? tryParseJsonObject(trimmed) : null;
	if (!obj) {
		const lines = trimmed.split(/\r?\n/);
		for (let i = lines.length - 1; i >= 0; i--) {
			const line = (lines[i] ?? "").trim();
			if (line.startsWith("{")) {
				obj = tryParseJsonObject(line);
				if (obj) break;
			}
		}
	}

	if (!obj) {
		throw new Error(`Could not parse agy JSON output: ${trimmed.slice(0, 200)}`);
	}

	if (obj.event === "result" && obj.result && typeof obj.result === "object" && !Array.isArray(obj.result)) {
		return toAgyTurnResult(obj.result as Record<string, unknown>, asString(obj.conversation_id));
	}

	return toAgyTurnResult(obj);
}

interface ActiveBtwChild {
	forceKillSync: () => void;
}

const activeChildren = new Set<ActiveBtwChild>();

export function getActiveBtwProcessCount(): number {
	return activeChildren.size;
}

/**
 * Synchronously terminate all active `/btw` child process groups on session shutdown,
 * leaving zero orphan timers or background processes.
 */
export function shutdownActiveBtwProcesses(): void {
	for (const entry of [...activeChildren]) {
		entry.forceKillSync();
	}
}

function killProcessGroup(
	child: ChildProcessByStdio<null, Readable, Readable>,
	detached: boolean,
	sig: NodeJS.Signals,
): void {
	if (detached && child.pid) {
		try {
			process.kill(-child.pid, sig);
			return;
		} catch {}
	}
	try {
		child.kill(sig);
	} catch {}
}

export function runAgyBtwTurn(opts: {
	cwd: string;
	prompt: string;
	conversationId?: string | null;
	model?: ModelLike;
	effort?: string;
	signal?: AbortSignal;
	bin?: string;
	timeoutMs?: number;
	maxBuffer?: number;
	onConversationId?: (conversationId: string) => void;
	onTextDelta?: (stepIndex: number, delta: string) => void;
	onToolStep?: (step: BtwToolStep) => void;
}): Promise<AgyTurnResult> {
	return new Promise((resolve, reject) => {
		if (opts.signal?.aborted) {
			reject(new Error("Aborted"));
			return;
		}

		const bin = opts.bin?.trim() || resolveAgyBinary({ choice: "cli" })?.command || "agy";
		const timeoutMs =
			typeof opts.timeoutMs === "number" && Number.isFinite(opts.timeoutMs) && opts.timeoutMs > 0
				? opts.timeoutMs
				: DEFAULT_BTW_TIMEOUT_MS;
		const maxBuffer =
			typeof opts.maxBuffer === "number" && Number.isFinite(opts.maxBuffer) && opts.maxBuffer > 0
				? opts.maxBuffer
				: DEFAULT_BTW_MAX_BUFFER_BYTES;

		const args = buildAgyArgs({
			prompt: opts.prompt,
			conversationId: opts.conversationId,
			model: opts.model,
			effort: opts.effort,
		});

		const detached = process.platform !== "win32";
		const child = spawn(bin, args, {
			cwd: opts.cwd || process.cwd(),
			stdio: ["ignore", "pipe", "pipe"],
			detached,
			windowsHide: true,
		});

		const stdoutFallbackChunks: Buffer[] = [];
		const stderrChunks: Buffer[] = [];
		const decoder = new StringDecoder("utf8");
		let lineBuffer = "";
		let sawStreamEvent = false;
		let streamConversationId = "";
		const stepOrder: number[] = [];
		const responseByStep = new Map<number, string>();
		let finalResult: AgyTurnResult | null = null;
		let totalBytes = 0;
		let settled = false;
		let exited = false;
		let timeoutTimer: ReturnType<typeof setTimeout> | null = null;
		let killTimer: ReturnType<typeof setTimeout> | null = null;

		const handleStreamLine = (line: string) => {
			const ev = parseAgyStreamLine(line);
			if (!ev) return;
			if (ev.kind === "init") {
				sawStreamEvent = true;
				stdoutFallbackChunks.length = 0;
				if (ev.conversationId) {
					streamConversationId = ev.conversationId;
					opts.onConversationId?.(ev.conversationId);
				}
				return;
			}
			if (ev.kind === "text_delta") {
				sawStreamEvent = true;
				stdoutFallbackChunks.length = 0;
				if (!responseByStep.has(ev.stepIndex)) {
					stepOrder.push(ev.stepIndex);
					responseByStep.set(ev.stepIndex, "");
				}
				responseByStep.set(ev.stepIndex, `${responseByStep.get(ev.stepIndex) ?? ""}${ev.delta}`);
				opts.onTextDelta?.(ev.stepIndex, ev.delta);
				return;
			}
			if (ev.kind === "tool_step") {
				sawStreamEvent = true;
				stdoutFallbackChunks.length = 0;
				opts.onToolStep?.(ev.step);
				return;
			}
			if (ev.kind === "result") {
				sawStreamEvent = true;
				stdoutFallbackChunks.length = 0;
			} else if (finalResult) {
				return;
			}
			finalResult = {
				...ev.result,
				conversationId: ev.result.conversationId || streamConversationId,
			};
		};

		const clearTimers = () => {
			if (timeoutTimer) {
				clearTimeout(timeoutTimer);
				timeoutTimer = null;
			}
			if (killTimer) {
				clearTimeout(killTimer);
				killTimer = null;
			}
		};

		const cleanup = () => {
			clearTimers();
			activeChildren.delete(activeRecord);
			opts.signal?.removeEventListener("abort", onAbort);
		};

		const terminateWithEscalation = (err: Error) => {
			if (settled) return;
			settled = true;
			clearTimers();
			opts.signal?.removeEventListener("abort", onAbort);
			killProcessGroup(child, detached, "SIGTERM");
			if (!exited) {
				killTimer = setTimeout(() => {
					killTimer = null;
					if (!exited) killProcessGroup(child, detached, "SIGKILL");
					activeChildren.delete(activeRecord);
				}, 1500);
				killTimer.unref?.();
			} else {
				activeChildren.delete(activeRecord);
			}
			reject(err);
		};

		const activeRecord: ActiveBtwChild = {
			forceKillSync: () => {
				clearTimers();
				opts.signal?.removeEventListener("abort", onAbort);
				if (!exited) {
					killProcessGroup(child, detached, "SIGKILL");
				}
				activeChildren.delete(activeRecord);
				if (!settled) {
					settled = true;
					reject(new Error("Aborted"));
				}
			},
		};
		activeChildren.add(activeRecord);

		const onAbort = () => {
			terminateWithEscalation(new Error("Aborted"));
		};

		opts.signal?.addEventListener("abort", onAbort, { once: true });

		timeoutTimer = setTimeout(() => {
			terminateWithEscalation(new Error(`agy btw timed out after ${Math.round(timeoutMs / 1000)}s.`));
		}, timeoutMs);
		timeoutTimer.unref?.();

		child.once("exit", () => {
			exited = true;
			clearTimers();
			activeChildren.delete(activeRecord);
		});

		const onStdoutData = (chunk: Buffer | string) => {
			if (settled) return;
			const buf = typeof chunk === "string" ? Buffer.from(chunk, "utf8") : chunk;
			totalBytes += buf.length;
			if (totalBytes > maxBuffer) {
				terminateWithEscalation(new Error(`agy btw output exceeded ${maxBuffer} bytes.`));
				return;
			}
			if (!sawStreamEvent) {
				stdoutFallbackChunks.push(buf);
			}
			lineBuffer += decoder.write(buf);
			let nlIdx = lineBuffer.indexOf("\n");
			while (nlIdx >= 0) {
				const line = lineBuffer.slice(0, nlIdx);
				lineBuffer = lineBuffer.slice(nlIdx + 1);
				handleStreamLine(line);
				nlIdx = lineBuffer.indexOf("\n");
			}
		};

		const onStderrData = (chunk: Buffer | string) => {
			if (settled) return;
			const buf = typeof chunk === "string" ? Buffer.from(chunk, "utf8") : chunk;
			totalBytes += buf.length;
			if (totalBytes > maxBuffer) {
				terminateWithEscalation(new Error(`agy btw output exceeded ${maxBuffer} bytes.`));
				return;
			}
			stderrChunks.push(buf);
		};

		child.stdout.on("data", onStdoutData);
		child.stderr.on("data", onStderrData);

		child.on("error", (err) => {
			if (settled) return;
			settled = true;
			cleanup();
			reject(err);
		});

		child.on("close", (code) => {
			if (settled) return;
			settled = true;
			cleanup();
			lineBuffer += decoder.end();
			if (lineBuffer.trim()) {
				handleStreamLine(lineBuffer);
				lineBuffer = "";
			}
			const stderr = Buffer.concat(stderrChunks).toString("utf8");
			const synthesizeFromSteps = (): string =>
				stepOrder
					.map((idx) => (responseByStep.get(idx) ?? "").trim())
					.filter(Boolean)
					.join("\n\n")
					.trim();
			if (finalResult) {
				const result: AgyTurnResult = finalResult;
				if (result.status === "ERROR" || result.error) {
					reject(new Error(result.error || `agy error (${result.status})`));
					return;
				}
				const response = result.response || (stepOrder.length > 0 ? synthesizeFromSteps() : "");
				if (code !== 0 && (!response || (result.status && result.status !== "SUCCESS"))) {
					reject(new Error(stderr.trim() || `agy exited with code ${code}`));
					return;
				}
				resolve({ ...result, response });
				return;
			}
			if (stepOrder.length > 0) {
				if (code !== 0) {
					reject(new Error(stderr.trim() || `agy exited with code ${code}`));
					return;
				}
				const response = synthesizeFromSteps();
				resolve({
					conversationId: streamConversationId,
					response,
					status: "SUCCESS",
				});
				return;
			}
			const stdout = Buffer.concat(stdoutFallbackChunks).toString("utf8");
			try {
				const parsed = parseAgyJsonOutput(stdout);
				if (parsed.status === "ERROR" || parsed.error) {
					reject(new Error(parsed.error || `agy error (${parsed.status})`));
					return;
				}
				if (code !== 0 && !parsed.response) {
					reject(new Error(stderr.trim() || `agy exited with code ${code}`));
					return;
				}
				resolve(parsed);
			} catch (err) {
				const msg = stderr.trim() || (err instanceof Error ? err.message : String(err));
				reject(new Error(msg));
			}
		});
	});
}
