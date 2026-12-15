/**
 * Shared post-compact state helpers for Antigravity ACP Pi extensions.
 */

export function extractUserMessageText(content: unknown): string {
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
			const text = (block as { text: string }).text.trim();
			if (text) parts.push(text);
		}
	}
	return parts.join(" ").trim();
}

export function isCompactCommandText(text: string): boolean {
	const clean = text.trim().toLowerCase();
	return (
		clean === "/compact" ||
		clean.startsWith("/compact ") ||
		clean === "/agy compact" ||
		clean.startsWith("/agy compact ")
	);
}

interface BranchMessage {
	role?: unknown;
	content?: unknown;
	stopReason?: unknown;
	usage?: {
		totalTokens?: unknown;
		input?: unknown;
		output?: unknown;
		cacheRead?: unknown;
		cacheWrite?: unknown;
	};
}

interface BranchEntry {
	type?: unknown;
	message?: BranchMessage;
}

export function wasLastUserMessageCompact(branch: readonly unknown[]): boolean {
	if (!Array.isArray(branch)) return false;
	for (let i = branch.length - 1; i >= 0; i--) {
		const entry = branch[i] as BranchEntry | null | undefined;
		if (entry?.type !== "message" || entry.message?.role !== "user") continue;
		return isCompactCommandText(extractUserMessageText(entry.message.content));
	}
	return false;
}

export function isUsageBearingAssistant(msg: unknown): boolean {
	if (!msg || typeof msg !== "object") return false;
	const rec = msg as BranchMessage;
	if (rec.role !== "assistant") return false;
	if (rec.stopReason === "aborted" || rec.stopReason === "error") return false;
	const usage = rec.usage;
	if (!usage || typeof usage !== "object") return false;
	const num = (v: unknown): number => (typeof v === "number" ? v : 0);
	const total =
		(typeof usage.totalTokens === "number" && usage.totalTokens) ||
		num(usage.input) + num(usage.output) + num(usage.cacheRead) + num(usage.cacheWrite);
	return typeof total === "number" && total > 0;
}

/**
 * After `/compact` finishes in Antigravity ACP, the empty assistant reply carries the
 * summarization call's pre-compact token count (`usage_update.used`) instead of the
 * reduced post-compact context size until the next turn produces a real model call.
 */
export function isPostCompactStaleUsage(branch: readonly unknown[]): boolean {
	if (!Array.isArray(branch)) return false;
	let usageIdx = -1;
	for (let i = branch.length - 1; i >= 0; i--) {
		const entry = branch[i] as BranchEntry | null | undefined;
		if (entry?.type === "message" && isUsageBearingAssistant(entry.message)) {
			usageIdx = i;
			break;
		}
	}
	if (usageIdx < 0) return false;
	const usageEntry = branch[usageIdx] as BranchEntry | undefined;
	if (usageEntry?.message?.stopReason !== "stop") return false;

	for (let i = usageIdx - 1; i >= 0; i--) {
		const entry = branch[i] as BranchEntry | null | undefined;
		if (entry?.type === "message" && entry.message?.role === "user") {
			return isCompactCommandText(extractUserMessageText(entry.message.content));
		}
	}
	return false;
}

export function didLastCompactTurnSucceed(branch: readonly unknown[]): boolean {
	if (!Array.isArray(branch)) return false;
	let lastUserIdx = -1;
	for (let i = branch.length - 1; i >= 0; i--) {
		const entry = branch[i] as BranchEntry | null | undefined;
		if (entry?.type === "message" && entry.message?.role === "user") {
			lastUserIdx = i;
			break;
		}
	}
	if (lastUserIdx < 0) return false;
	const lastUserEntry = branch[lastUserIdx] as BranchEntry | undefined;
	if (!isCompactCommandText(extractUserMessageText(lastUserEntry?.message?.content))) {
		return false;
	}
	for (let i = branch.length - 1; i > lastUserIdx; i--) {
		const entry = branch[i] as BranchEntry | null | undefined;
		if (entry?.type === "message" && entry.message?.role === "assistant") {
			return entry.message.stopReason === "stop";
		}
	}
	return false;
}

export function formatCompactedContext(threshold: number): string {
	const safe = Number.isFinite(threshold) ? Math.max(0, threshold) : 0;
	let label: string;
	if (safe >= 1_000_000) {
		const m = (safe / 1_000_000).toFixed(1);
		label = `${m.endsWith(".0") ? m.slice(0, -2) : m}M`;
	} else if (safe >= 1_000) {
		label = `${Math.round(safe / 1_000)}k`;
	} else {
		label = String(Math.round(safe));
	}
	return `compacted (${label})`;
}
