import { readFileSync } from "node:fs";
import { writeFileAtomicSecure } from "../_shared/config.ts";

export const DEFAULT_THRESHOLD_TOKENS = 300_000;
export const MIN_THRESHOLD_TOKENS = 50_000;
export const MAX_THRESHOLD_TOKENS = 950_000;
export const MIN_TURNS_BETWEEN_COMPACTS = 2;
export const POST_COMPACT_GROWTH_DELTA = 50_000;
export const LOCKED_AGY_MODE = "auto";

export const AGY_ALIASES: Record<string, string> = {
	pstack: "Toggle passive pstack mode or route a task (/pstack [on|off|status|lens|<task>])",
	swarm: "Run an Antigravity swarm (/swarm [task])",
	boost: "Invoke Antigravity Boost multi-agent orchestrator (/boost [task])",
	teamwork: "Invoke an Antigravity teamwork session (/teamwork [task])",
};

export type ParsedModeCommand =
	| { kind: "status" }
	| { kind: "auto" | "plan" | "default" }
	| { kind: "lock" | "unlock" }
	| { kind: "invalid"; raw: string };

export function parseModeCommand(args?: string): ParsedModeCommand {
	const raw = (args ?? "").trim();
	const clean = raw.toLowerCase();
	if (!clean || clean === "status") return { kind: "status" };
	if (clean === "auto" || clean === "plan" || clean === "default") return { kind: clean };
	if (clean === "lock" || clean === "unlock") return { kind: clean };
	return { kind: "invalid", raw };
}

export function classifyModeCommand(args?: string): "locked_auto" | "rejected" {
	const clean = (args ?? "").trim().toLowerCase();
	return clean === "" || clean === LOCKED_AGY_MODE ? "locked_auto" : "rejected";
}

export class AutoModeEnforcer {
	#cooldownMs: number;
	#maxRetries: number;
	#initialized = false;
	#attempts = 0;
	#lastSentAt = 0;

	constructor(opts?: { cooldownMs?: number; maxRetries?: number }) {
		this.#cooldownMs = opts?.cooldownMs ?? 2000;
		this.#maxRetries = opts?.maxRetries ?? 3;
	}

	resetSession(): void {
		this.#initialized = false;
		this.#attempts = 0;
		this.#lastSentAt = 0;
	}

	noteAutoObserved(): void {
		this.#attempts = 0;
	}

	shouldInit(opts: { mode: string; isAgy: boolean; flagMode?: unknown; now?: number }): boolean {
		if (this.#initialized) return false;
		if (opts.mode !== "tui" || !opts.isAgy) return false;
		this.#initialized = true;
		if (opts.flagMode === LOCKED_AGY_MODE) return false;
		this.#lastSentAt = opts.now ?? Date.now();
		this.#attempts += 1;
		return true;
	}

	shouldCorrectDrift(opts: { mode: string; isAgy: boolean; observedMode?: string; now?: number }): boolean {
		if (opts.mode !== "tui" || !opts.isAgy || !opts.observedMode) return false;
		if (opts.observedMode === LOCKED_AGY_MODE) {
			this.noteAutoObserved();
			return false;
		}
		const now = opts.now ?? Date.now();
		if (this.#attempts >= this.#maxRetries) return false;
		if (now - this.#lastSentAt < this.#cooldownMs) return false;
		this.#lastSentAt = now;
		this.#attempts += 1;
		return true;
	}
}

export interface AutoCompactConfig {
	enabled: boolean;
	thresholdTokens: number;
}

export function formatAliasMessage(name: string, args?: string): string {
	const trimmed = (args ?? "").trim();
	return trimmed ? `/${name} ${trimmed}` : `/${name}`;
}

export function parseThreshold(raw: string): number | null {
	const clean = raw.trim().toLowerCase().replace(/_/g, "");
	const match = /^(\d+(?:\.\d+)?)\s*(k|m)?$/.exec(clean);
	if (!match) return null;
	const numStr = match[1];
	if (!numStr) return null;
	const num = Number.parseFloat(numStr);
	if (!Number.isFinite(num)) return null;
	const mult = match[2] === "k" ? 1_000 : match[2] === "m" ? 1_000_000 : 1;
	const tokens = Math.round(num * mult);
	if (tokens < MIN_THRESHOLD_TOKENS || tokens > MAX_THRESHOLD_TOKENS) return null;
	return tokens;
}

export function formatTokenCount(tokens: number): string {
	if (tokens >= 1_000_000) {
		return `${(tokens / 1_000_000).toFixed(1)}M`;
	}
	if (tokens >= 1_000) {
		return `${Math.round(tokens / 1_000)}k`;
	}
	return String(tokens);
}

export {
	didLastCompactTurnSucceed,
	isCompactCommandText,
	isPostCompactStaleUsage,
	wasLastUserMessageCompact,
} from "../_shared/compact-state.ts";

export function loadConfig(configPath: string): AutoCompactConfig {
	const defaults: AutoCompactConfig = {
		enabled: true,
		thresholdTokens: DEFAULT_THRESHOLD_TOKENS,
	};
	try {
		const parsed = JSON.parse(readFileSync(configPath, "utf8")) as Record<string, unknown>;
		const enabled = typeof parsed?.enabled === "boolean" ? parsed.enabled : defaults.enabled;
		const rawThreshold = parsed?.thresholdTokens;
		const thresholdTokens =
			typeof rawThreshold === "number" &&
			rawThreshold >= MIN_THRESHOLD_TOKENS &&
			rawThreshold <= MAX_THRESHOLD_TOKENS
				? Math.round(rawThreshold)
				: defaults.thresholdTokens;
		return { enabled, thresholdTokens };
	} catch {
		return defaults;
	}
}

export function saveConfig(configPath: string, cfg: AutoCompactConfig): void {
	writeFileAtomicSecure(configPath, `${JSON.stringify(cfg, null, 2)}\n`);
}

export interface DeferredPromptImage {
	type: "image";
	data: string;
	mimeType: string;
}

export function buildDeferredUserMessageContent(
	text: string,
	images?: readonly DeferredPromptImage[],
): string | ({ type: "text"; text: string } | DeferredPromptImage)[] {
	if (!images || images.length === 0) return text;
	return [{ type: "text", text }, ...images];
}

export function extractAssistantTotalTokens(msg: unknown): number | null {
	if (!msg || typeof msg !== "object") return null;
	const record = msg as { role?: unknown; stopReason?: unknown; usage?: unknown };
	if (record.role !== "assistant") return null;
	if (record.stopReason === "error" || record.stopReason === "aborted") return null;
	if (!record.usage || typeof record.usage !== "object") return null;
	const usage = record.usage as {
		totalTokens?: unknown;
		input?: unknown;
		output?: unknown;
		cacheRead?: unknown;
		cacheWrite?: unknown;
	};
	const num = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : 0);
	const total =
		typeof usage.totalTokens === "number" && usage.totalTokens > 0
			? usage.totalTokens
			: num(usage.input) + num(usage.output) + num(usage.cacheRead) + num(usage.cacheWrite);
	return total > 0 ? total : null;
}

export interface PrePromptCompactCheck {
	enabled: boolean;
	isAgy: boolean;
	tokens: number | null;
	threshold: number;
	isCompactInput: boolean;
	isPostCompactStale: boolean;
}

export class AutoCompactTracker {
	userTurnsSinceCompact = Number.POSITIVE_INFINITY;
	awaitingPostCompactUsage = false;
	compactInFlight = false;
	lastPostCompactTokens: number | null = null;

	reset(): void {
		this.userTurnsSinceCompact = Number.POSITIVE_INFINITY;
		this.awaitingPostCompactUsage = false;
		this.compactInFlight = false;
		this.lastPostCompactTokens = null;
	}

	markTriggered(): void {
		this.compactInFlight = true;
	}

	/** Pure check — does not mutate state, so /autocompact status can call it too. */
	shouldCompactBeforePrompt(opts: PrePromptCompactCheck): { trigger: boolean; reason: string } {
		if (!opts.enabled || !opts.isAgy) {
			return { trigger: false, reason: "disabled_or_non_agy" };
		}
		if (this.compactInFlight) {
			return { trigger: false, reason: "in_flight" };
		}
		if (opts.isCompactInput) {
			return { trigger: false, reason: "compact_command" };
		}
		if (opts.isPostCompactStale) {
			return { trigger: false, reason: "post_compact" };
		}
		if (opts.tokens == null || opts.tokens < opts.threshold) {
			return { trigger: false, reason: "below_threshold" };
		}
		if (this.userTurnsSinceCompact < MIN_TURNS_BETWEEN_COMPACTS) {
			return { trigger: false, reason: "cooldown" };
		}
		if (
			this.lastPostCompactTokens != null &&
			this.lastPostCompactTokens >= opts.threshold &&
			opts.tokens < this.lastPostCompactTokens + POST_COMPACT_GROWTH_DELTA
		) {
			return { trigger: false, reason: "hysteresis" };
		}
		return { trigger: true, reason: "threshold_reached" };
	}

	onCompactTurnEnd(): void {
		this.compactInFlight = false;
		this.userTurnsSinceCompact = 0;
		this.awaitingPostCompactUsage = true;
		this.lastPostCompactTokens = null;
	}

	noteObservedBelowThreshold(): void {
		this.userTurnsSinceCompact = Number.POSITIVE_INFINITY;
		this.awaitingPostCompactUsage = false;
		this.lastPostCompactTokens = null;
	}

	onNonCompactAgentEnd(opts: { tokens: number | null; threshold: number }): void {
		this.compactInFlight = false;
		if (opts.tokens != null && opts.tokens < opts.threshold) {
			this.noteObservedBelowThreshold();
			return;
		}
		if (this.userTurnsSinceCompact < MIN_TURNS_BETWEEN_COMPACTS) {
			this.userTurnsSinceCompact += 1;
		}
		if (this.awaitingPostCompactUsage) {
			this.awaitingPostCompactUsage = false;
			if (opts.tokens != null) {
				this.lastPostCompactTokens = opts.tokens;
			}
		}
	}
}
