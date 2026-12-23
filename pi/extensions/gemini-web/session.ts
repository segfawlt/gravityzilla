import { randomBytes } from "node:crypto";
import { PROVIDER } from "./models.ts";

const TOOL_RESULT_LIMIT = 600;

export const RECOVERED_CUSTOM_TYPE = "gemini-web:recovered";

export interface ParsedAnchor {
	sessionId: string;
	turn: number;
	configFingerprint: string;
}

export interface OpenAIChatMessage {
	role: "system" | "user" | "assistant";
	content: string;
}

export interface TranscriptMessageLike {
	role: string;
	provider?: string;
	responseId?: string;
	stopReason?: string;
	customType?: string;
	details?: unknown;
	content?: unknown;
	toolName?: string;
	summary?: string;
	command?: string;
	output?: string;
}

export interface FallbackRunAnchor {
	sessionId: string;
	turn?: number;
	configFingerprint?: string;
	cid?: string;
}

export interface PlanTasksTurnInput {
	messages: readonly TranscriptMessageLike[];
	piSessionId?: string;
	seedSessionId?: string;
	configFingerprint: string;
	systemPrompt?: string;
	fallbackAnchor?: FallbackRunAnchor | null;
	mintId?: () => string;
}

export interface PlannedTasksTurn {
	sessionId: string;
	nextAnchor: string;
	reused: boolean;
	requestMessages: OpenAIChatMessage[];
}

export function formatAnchor(sessionId: string, turn: number, configFingerprint: string): string {
	return `${sessionId}/${turn}|${configFingerprint}`;
}

export function parseAnchor(raw: string | undefined): ParsedAnchor | undefined {
	if (!raw) return undefined;
	const pipe = raw.lastIndexOf("|");
	if (pipe <= 0) return undefined;
	const fingerprint = raw.slice(pipe + 1).trim();
	const head = raw.slice(0, pipe);
	const slash = head.lastIndexOf("/");
	if (slash <= 0 || !fingerprint) return undefined;
	const sessionId = head.slice(0, slash).trim();
	const turnStr = head.slice(slash + 1).trim();
	const turn = Number(turnStr);
	if (!sessionId || !Number.isInteger(turn) || turn < 1) return undefined;
	return { sessionId, turn, configFingerprint: fingerprint };
}

export function isRecoveredGeminiWebMessage(message: TranscriptMessageLike | null | undefined): boolean {
	return Boolean(message && message.role === "custom" && message.customType === RECOVERED_CUSTOM_TYPE);
}

function extractRecoveredDetailsRecord(message: TranscriptMessageLike): Record<string, unknown> | undefined {
	if (!isRecoveredGeminiWebMessage(message)) return undefined;
	if (!message.details || typeof message.details !== "object" || Array.isArray(message.details)) {
		return undefined;
	}
	return message.details as Record<string, unknown>;
}

function extractRecoveredSessionId(message: TranscriptMessageLike): string | undefined {
	const rec = extractRecoveredDetailsRecord(message);
	if (!rec) return undefined;
	if (typeof rec.anchor === "string") {
		const parsed = parseAnchor(rec.anchor);
		if (parsed?.sessionId) return parsed.sessionId;
	}
	if (typeof rec.sessionId === "string" && rec.sessionId.trim()) {
		return rec.sessionId.trim();
	}
	return undefined;
}

function defaultMintId(piSessionId?: string): string {
	const sanitized = (piSessionId ?? "").replace(/[^a-zA-Z0-9_-]/g, "").slice(0, 8) || "session";
	const suffix = randomBytes(3).toString("hex");
	return `pi-gw-${sanitized}-${suffix}`;
}

function extractTextParts(content: unknown, { includeToolSummary = false } = {}): string {
	if (typeof content === "string") return content.trim();
	if (!Array.isArray(content)) return "";
	const parts: string[] = [];
	for (const block of content) {
		if (!block || typeof block !== "object") continue;
		const item = block as Record<string, unknown>;
		if (item.type === "text" && typeof item.text === "string") {
			const text = item.text.trim();
			if (text) parts.push(text);
		} else if (item.type === "image") {
			parts.push("[image omitted: HTTP Tasks mode is text-only]");
		} else if (includeToolSummary && item.type === "toolCall" && typeof item.name === "string") {
			parts.push(`[tool ${item.name}]`);
		}
	}
	return parts.join("\n").trim();
}

function truncateText(text: string, limit: number): string {
	if (text.length <= limit) return text;
	return `${text.slice(0, limit)}...`;
}

function toOpenAIMessage(message: TranscriptMessageLike): OpenAIChatMessage | undefined {
	switch (message.role) {
		case "user": {
			const text = extractTextParts(message.content);
			return text ? { role: "user", content: text } : undefined;
		}
		case "assistant": {
			if (message.stopReason === "error" || message.stopReason === "aborted") {
				return undefined;
			}
			const text = extractTextParts(message.content, { includeToolSummary: true });
			return text ? { role: "assistant", content: text } : undefined;
		}
		case "toolResult": {
			const text = truncateText(extractTextParts(message.content), TOOL_RESULT_LIMIT);
			if (!text) return undefined;
			const label = message.toolName ? `tool result ${message.toolName}` : "tool result";
			return { role: "user", content: `[${label}]: ${text}` };
		}
		case "compactionSummary":
		case "branchSummary": {
			const text = typeof message.summary === "string" ? message.summary.trim() : "";
			return text ? { role: "user", content: text } : undefined;
		}
		case "bashExecution": {
			const cmd = typeof message.command === "string" ? message.command.trim() : "";
			const out = typeof message.output === "string" ? truncateText(message.output.trim(), TOOL_RESULT_LIMIT) : "";
			if (!cmd && !out) return undefined;
			const text = out ? `[bash: ${cmd}]\n${out}` : `[bash: ${cmd}]`;
			return { role: "user", content: text };
		}
		case "custom": {
			const text = extractTextParts(message.content);
			if (!text) return undefined;
			if (isRecoveredGeminiWebMessage(message)) {
				const rec = extractRecoveredDetailsRecord(message);
				return { role: rec?.role === "user" ? "user" : "assistant", content: text };
			}
			return { role: "user", content: text };
		}
		default:
			return undefined;
	}
}

function findLatestAnchor(
	messages: readonly TranscriptMessageLike[],
): { index: number; anchor: ParsedAnchor } | undefined {
	for (let index = messages.length - 1; index >= 0; index--) {
		const message = messages[index];
		if (!message) continue;
		if (message.role === "assistant" && message.provider === PROVIDER) {
			const parsed = parseAnchor(message.responseId);
			if (parsed) {
				return { index, anchor: parsed };
			}
			continue;
		}
		const rec = extractRecoveredDetailsRecord(message);
		if (rec && rec.role !== "user" && typeof rec.anchor === "string") {
			const parsed = parseAnchor(rec.anchor);
			if (parsed) {
				return { index, anchor: parsed };
			}
		}
	}
	return undefined;
}

function isFailedOrAbortedAssistant(message: TranscriptMessageLike): boolean {
	return message.role === "assistant" && (message.stopReason === "error" || message.stopReason === "aborted");
}

export function canReuseSessionTail(tail: readonly TranscriptMessageLike[], sessionId: string): boolean {
	let seenTrailingUser = false;
	let validTail = false;
	for (const m of tail) {
		if (m.role === "system" || isFailedOrAbortedAssistant(m)) {
			continue;
		}
		if (m.role === "user") {
			seenTrailingUser = true;
			validTail = true;
			continue;
		}
		if (!seenTrailingUser && isRecoveredGeminiWebMessage(m)) {
			if (extractRecoveredSessionId(m) === sessionId) {
				continue;
			}
		}
		validTail = false;
		break;
	}
	return validTail && seenTrailingUser;
}

export function planTasksTurn(input: PlanTasksTurnInput): PlannedTasksTurn {
	const { messages, piSessionId, configFingerprint, systemPrompt, fallbackAnchor, mintId } = input;
	const latest = findLatestAnchor(messages);

	let reused = false;
	let sessionId = "";
	let nextTurn = 1;

	if (latest && latest.anchor.configFingerprint === configFingerprint) {
		const tail = messages.slice(latest.index + 1);
		if (canReuseSessionTail(tail, latest.anchor.sessionId)) {
			reused = true;
			sessionId = latest.anchor.sessionId;
			nextTurn = latest.anchor.turn + 1;
		}
	} else if (
		!latest &&
		fallbackAnchor?.sessionId &&
		(!fallbackAnchor.configFingerprint || fallbackAnchor.configFingerprint === configFingerprint) &&
		canReuseSessionTail(messages, fallbackAnchor.sessionId)
	) {
		reused = true;
		sessionId = fallbackAnchor.sessionId;
		nextTurn = Math.max(1, fallbackAnchor.turn ?? 1);
	}

	if (!reused) {
		const seed = !latest ? input.seedSessionId?.trim() : "";
		if (seed) {
			reused = true;
			sessionId = seed;
			nextTurn = 1;
		} else {
			sessionId = mintId ? mintId() : defaultMintId(piSessionId);
			nextTurn = 1;
		}
	}

	const requestMessages: OpenAIChatMessage[] = [];
	const trimmedSystem = systemPrompt?.trim();
	if (trimmedSystem) {
		requestMessages.push({ role: "system", content: trimmedSystem });
	}

	for (const message of messages) {
		if (message.role === "system") continue;
		const converted = toOpenAIMessage(message);
		if (!converted) continue;
		const previous = requestMessages[requestMessages.length - 1];
		if (converted.role === "user" && previous?.role === "user") {
			previous.content = `${previous.content}\n\n${converted.content}`;
		} else {
			requestMessages.push(converted);
		}
	}

	return {
		sessionId,
		nextAnchor: formatAnchor(sessionId, nextTurn, configFingerprint),
		reused,
		requestMessages,
	};
}
