// Shared auto memory extension for Pi coding agent.
// Reads the exact same ~/.agents/memories/ store used by Antigravity (agy):
//   --home-<user>-...--/ (per project) with compact memory_summary.md (SessionStart),
//   curated MEMORY.md, rollout_summaries/, and domain skills/<name>/SKILL.md playbooks.
// The startup block (with drift notes) is rendered by `agent-memory` so both
// harnesses stay identical. Background Stage-1/Stage-2 consolidation runs in `agent-memory sync`.

import { execFile, spawn } from "node:child_process";
import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { resolveAgentMemoryBinary } from "./_shared/bins.ts";
import { isAgyProvider } from "./_shared/models.ts";

const execFileAsync = promisify(execFile);

const CONTEXT_TIMEOUT_MS = 8_000;
const COMMAND_TIMEOUT_MS = 300_000;

function shouldSkipSharedMemory(model: Parameters<typeof isAgyProvider>[0]): boolean {
	if (isAgyProvider(model)) return true;
	const provider = typeof model === "string" ? model : model?.provider;
	return provider === "gemini-web";
}

function resolveHome(): string {
	return process.env.HOME?.trim() || process.env.USERPROFILE?.trim() || homedir();
}

function getStatePath(): string {
	return join(resolveHome(), ".agents", "memories", "state.json");
}

async function isMemoryEnabled(): Promise<boolean> {
	try {
		const raw = await readFile(getStatePath(), "utf8");
		const data = JSON.parse(raw) as { enabled?: unknown } | null;
		return data?.enabled !== false;
	} catch (err) {
		const code = (err as NodeJS.ErrnoException | undefined)?.code;
		if (code === "ENOENT") return true;
		return true;
	}
}

export interface SharedMemoryDeps {
	resolveBinary?: () => string | null;
	execFile?: (
		file: string,
		args: readonly string[],
		options: { encoding: "utf8"; timeout: number },
	) => Promise<{ stdout: string; stderr: string }>;
	spawn?: typeof spawn;
	isEnabled?: () => Promise<boolean>;
}

export default function registerSharedMemory(pi: ExtensionAPI, deps?: SharedMemoryDeps): void {
	const getBinary = deps?.resolveBinary ?? (() => resolveAgentMemoryBinary());
	const runExecFile =
		deps?.execFile ??
		((file: string, args: readonly string[], options: { encoding: "utf8"; timeout: number }) =>
			execFileAsync(file, [...args], options));
	const runSpawn = deps?.spawn ?? spawn;
	const checkEnabled = deps?.isEnabled ?? isMemoryEnabled;

	let latestCtx: ExtensionContext | null = null;
	let cachedGuidance: string | null | undefined;
	let pendingGuidancePromise: Promise<string | null> | null = null;
	let pendingGuidanceCwd = "";

	const buildStartupGuidance = async (cwd: string): Promise<string | null> => {
		const bin = getBinary();
		if (!bin) return null;
		if (!(await checkEnabled())) return null;
		try {
			const { stdout } = await runExecFile(bin, ["context", "--cwd", cwd], {
				encoding: "utf8",
				timeout: CONTEXT_TIMEOUT_MS,
			});
			const trimmed = stdout.trim();
			return trimmed || null;
		} catch {
			return null;
		}
	};

	const startGuidanceFetch = (cwd: string): Promise<string | null> => {
		if (pendingGuidancePromise && pendingGuidanceCwd === cwd) {
			return pendingGuidancePromise;
		}
		pendingGuidanceCwd = cwd;
		const promise = buildStartupGuidance(cwd).then((result) => {
			if (pendingGuidancePromise === promise) {
				cachedGuidance = result;
				pendingGuidancePromise = null;
			}
			return result;
		});
		pendingGuidancePromise = promise;
		return promise;
	};

	const triggerDetachedSync = async (): Promise<void> => {
		const bin = getBinary();
		if (!bin) return;
		if (!(await checkEnabled())) return;
		try {
			const child = runSpawn(bin, ["sync", "--quiet"], {
				detached: true,
				stdio: "ignore",
			});
			child.on("error", () => {});
			child.unref?.();
		} catch {
			// Ignore background launch failures
		}
	};

	pi.on("session_start", (_event, ctx) => {
		latestCtx = ctx;
		cachedGuidance = undefined;
		pendingGuidancePromise = null;
		pendingGuidanceCwd = "";
		if (shouldSkipSharedMemory(ctx?.model)) return;
		const cwd = ctx?.cwd || process.cwd();
		void startGuidanceFetch(cwd);
		void triggerDetachedSync();
	});

	pi.on("model_select", (_event, ctx) => {
		latestCtx = ctx;
	});

	// Append static per-session guidance to systemPrompt so prompt caching remains stable across turns.
	pi.on("before_agent_start", async (event, ctx) => {
		latestCtx = ctx;
		if (shouldSkipSharedMemory(ctx?.model)) return undefined;
		const cwd = ctx?.cwd || process.cwd();
		if (cachedGuidance === undefined) {
			cachedGuidance = await startGuidanceFetch(cwd);
		}
		if (!cachedGuidance) return undefined;
		return {
			systemPrompt: `${event.systemPrompt}\n\n${cachedGuidance}`,
		};
	});

	pi.on("session_shutdown", (_event, ctx) => {
		const activeCtx = ctx ?? latestCtx;
		const skipSync = shouldSkipSharedMemory(activeCtx?.model);
		cachedGuidance = undefined;
		pendingGuidancePromise = null;
		pendingGuidanceCwd = "";
		latestCtx = null;
		if (!skipSync) {
			void triggerDetachedSync();
		}
	});

	if (typeof pi.registerCommand === "function") {
		pi.registerCommand("memory", {
			description: "Manage shared Antigravity + Pi auto memory (status | logs | sync | dream | on | off)",
			handler: async (args, ctx) => {
				const bin = getBinary();
				if (!bin) {
					ctx?.ui?.notify?.(
						"agent-memory binary not found; install agent-memory or set AGENT_MEMORY_BIN.",
						"info",
					);
					return;
				}
				const parts = (args || "status").trim().split(/\s+/);
				const sub = parts[0] || "status";
				const cwd = ctx?.cwd || process.cwd();
				const cliArgs =
					sub === "sync"
						? ["sync", "--force"]
						: sub === "dream"
							? parts[1] === "--global"
								? ["sync", "--force"]
								: ["sync", "--force", "--cwd", cwd]
							: sub === "status"
								? ["status", "--cwd", cwd]
								: [sub];
				try {
					const { stdout } = await runExecFile(bin, cliArgs, {
						encoding: "utf8",
						timeout: COMMAND_TIMEOUT_MS,
					});
					ctx?.ui?.notify?.(stdout.trim() || "Done.", "info");
				} catch (err) {
					const msg = err instanceof Error ? err.message : String(err);
					ctx?.ui?.notify?.(`agent-memory failed: ${msg}`, "error");
				}
			},
		});
	}
}
