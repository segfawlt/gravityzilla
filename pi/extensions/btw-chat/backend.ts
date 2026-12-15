import { type ChildProcessByStdio, spawn } from "node:child_process";
import type { Readable } from "node:stream";
import { resolveAgyBinary } from "../_shared/bins.ts";
import { isAgyProvider, mapEffortToAgy } from "../_shared/models.ts";

export { mapEffortToAgy };

export const DEFAULT_BTW_TIMEOUT_MS = 120_000;
export const DEFAULT_BTW_MAX_BUFFER_BYTES = 2 * 1024 * 1024;

export interface ModelLike {
	provider?: string;
	id?: string;
	name?: string;
	reasoning?: boolean;
	thinkingLevelMap?: Record<string, string | null | undefined>;
}

export interface AgyTurnResult {
	conversationId: string;
	response: string;
	status: string;
	error?: string;
}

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

export function buildBtwPrompt(question: string, snapshot: string, isFirstTurn: boolean): string {
	const cleanQ = question.trim();
	if (!isFirstTurn) return cleanQ;
	const parts = [
		"You are answering a concise, read-only /btw side question in the user's sidebar while their main coding session stays separate. Do not edit files, run mutating commands, or invoke tools unnecessarily. Answer directly and concisely.",
	];
	if (snapshot.trim()) {
		parts.push(`<main_session_context>\n${snapshot.trim()}\n</main_session_context>`);
	}
	parts.push(`Question: ${cleanQ}`);
	return parts.join("\n\n");
}

export function buildAgyArgs(opts: {
	prompt: string;
	conversationId?: string | null;
	model?: ModelLike;
	effort?: string;
}): string[] {
	const args = ["--output-format", "json", "--disable-slash-commands", "--mode", "plan"];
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

export function parseAgyJsonOutput(stdout: string): AgyTurnResult {
	const trimmed = stdout.trim();
	if (!trimmed) {
		throw new Error("agy returned empty output.");
	}

	const tryParse = (raw: string): Record<string, unknown> | null => {
		try {
			const parsed = JSON.parse(raw) as unknown;
			return parsed && typeof parsed === "object" && !Array.isArray(parsed)
				? (parsed as Record<string, unknown>)
				: null;
		} catch {
			return null;
		}
	};

	let obj = trimmed.startsWith("{") ? tryParse(trimmed) : null;
	if (!obj) {
		const lines = trimmed.split(/\r?\n/);
		for (let i = lines.length - 1; i >= 0; i--) {
			const line = (lines[i] ?? "").trim();
			if (line.startsWith("{")) {
				obj = tryParse(line);
				if (obj) break;
			}
		}
	}

	if (!obj) {
		throw new Error(`Could not parse agy JSON output: ${trimmed.slice(0, 200)}`);
	}

	return {
		conversationId: typeof obj.conversation_id === "string" ? obj.conversation_id : "",
		response: typeof obj.response === "string" ? obj.response.trim() : "",
		status: typeof obj.status === "string" ? obj.status : "",
		error: typeof obj.error === "string" && obj.error ? obj.error : undefined,
	};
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

		const stdoutChunks: Buffer[] = [];
		const stderrChunks: Buffer[] = [];
		let totalBytes = 0;
		let settled = false;
		let exited = false;
		let timeoutTimer: ReturnType<typeof setTimeout> | null = null;
		let killTimer: ReturnType<typeof setTimeout> | null = null;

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

		const onData = (target: Buffer[], chunk: Buffer | string) => {
			if (settled) return;
			const buf = typeof chunk === "string" ? Buffer.from(chunk, "utf8") : chunk;
			totalBytes += buf.length;
			if (totalBytes > maxBuffer) {
				terminateWithEscalation(new Error(`agy btw output exceeded ${maxBuffer} bytes.`));
				return;
			}
			target.push(buf);
		};

		child.stdout.on("data", (chunk: Buffer | string) => {
			onData(stdoutChunks, chunk);
		});
		child.stderr.on("data", (chunk: Buffer | string) => {
			onData(stderrChunks, chunk);
		});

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
			const stdout = Buffer.concat(stdoutChunks).toString("utf8");
			const stderr = Buffer.concat(stderrChunks).toString("utf8");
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
