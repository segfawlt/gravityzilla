import { execFile, execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, rmSync, watch, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import {
	collectMuxEnvVars,
	collectSafeMuxEnvArgs,
	muxRuntimePaths,
	resolvePiLaunch,
	writeMuxEnvFile,
} from "../_shared/bins.ts";

const execFileAsync = promisify(execFile);

export const POOL_SESSION = "_pi-mux";

const DEFAULT_RUNNER_PATH = join(dirname(fileURLToPath(import.meta.url)), "runner.mjs");

export { collectMuxEnvVars, collectSafeMuxEnvArgs };

function tmuxArgs(socket?: string): string[] {
	const clean = socket?.trim();
	return clean ? ["-L", clean] : [];
}

function runTmux(args: string[], socket?: string): string {
	return execFileSync("tmux", [...tmuxArgs(socket), ...args], {
		encoding: "utf8",
		stdio: ["ignore", "pipe", "pipe"],
	}).trim();
}

async function runTmuxAsync(args: string[], socket?: string): Promise<string> {
	const { stdout } = await execFileAsync("tmux", [...tmuxArgs(socket), ...args], {
		encoding: "utf8",
		timeout: 3000,
	});
	return stdout.trim();
}

export function inTmux(env: NodeJS.ProcessEnv = process.env): boolean {
	return Boolean(env.TMUX && env.TMUX_PANE);
}

export function signalPaneReady(env: NodeJS.ProcessEnv = process.env): void {
	const readyFile = env.PI_MUX_READY_FILE;
	if (!readyFile) return;
	delete env.PI_MUX_READY_FILE;
	try {
		writeFileSync(readyFile, "", { mode: 0o600 });
	} catch {}
}

export function resolveSafeCwd(preferredCwd: string | undefined, fallbackCwd: string): string {
	if (preferredCwd && existsSync(preferredCwd)) return preferredCwd;
	if (fallbackCwd && existsSync(fallbackCwd)) return fallbackCwd;
	return homedir();
}

export function resolvePiBinary(): string {
	return resolvePiLaunch().command;
}

export function poolExists(tmuxSocket?: string): boolean {
	try {
		runTmux(["has-session", "-t", POOL_SESSION], tmuxSocket);
		return true;
	} catch {
		return false;
	}
}

function isolatePoolSession(tmuxSocket?: string): void {
	const opts: [string, string][] = [
		["destroy-unattached", "off"],
		["remain-on-exit", "off"],
	];
	for (const [key, value] of opts) {
		try {
			runTmux(["set-option", "-t", POOL_SESSION, key, value], tmuxSocket);
		} catch {}
	}
	try {
		runTmux(["set-option", "-t", POOL_SESSION, "-w", "remain-on-exit", "off"], tmuxSocket);
	} catch {}
}

/** List every pane ID across all windows in the `_pi-mux` background pool. */
export function listPoolPanes(tmuxSocket?: string): Set<string> {
	try {
		const out = runTmux(["list-panes", "-s", "-t", POOL_SESSION, "-F", "#{pane_id}"], tmuxSocket);
		return new Set(
			out
				.split("\n")
				.map((line) => line.trim())
				.filter(Boolean),
		);
	} catch {
		return new Set();
	}
}

export async function listPoolPanesAsync(tmuxSocket?: string): Promise<Set<string>> {
	try {
		const out = await runTmuxAsync(["list-panes", "-s", "-t", POOL_SESSION, "-F", "#{pane_id}"], tmuxSocket);
		return new Set(
			out
				.split("\n")
				.map((line) => line.trim())
				.filter(Boolean),
		);
	} catch {
		return new Set();
	}
}

/** List all pane IDs across the entire tmux server (used to keep sleeping panes alive). */
export function listAllTmuxPanes(tmuxSocket?: string): Set<string> {
	try {
		const out = runTmux(["list-panes", "-a", "-F", "#{pane_id}"], tmuxSocket);
		return new Set(
			out
				.split("\n")
				.map((line) => line.trim())
				.filter(Boolean),
		);
	} catch {
		return new Set();
	}
}

export async function listAllTmuxPanesAsync(tmuxSocket?: string): Promise<Set<string>> {
	try {
		const out = await runTmuxAsync(["list-panes", "-a", "-F", "#{pane_id}"], tmuxSocket);
		return new Set(
			out
				.split("\n")
				.map((line) => line.trim())
				.filter(Boolean),
		);
	} catch {
		return new Set();
	}
}

export async function getTmuxPaneSessionAsync(paneId: string, tmuxSocket?: string): Promise<string | null> {
	if (!paneId) return null;
	try {
		const out = await runTmuxAsync(["display-message", "-t", paneId, "-p", "#{session_name}"], tmuxSocket);
		return out || null;
	} catch {
		return null;
	}
}

export function paneExists(paneId: string, tmuxSocket?: string): boolean {
	return Boolean(paneId) && listAllTmuxPanes(tmuxSocket).has(paneId);
}

export async function paneExistsAsync(paneId: string, tmuxSocket?: string): Promise<boolean> {
	if (!paneId) return false;
	const panes = await listAllTmuxPanesAsync(tmuxSocket);
	return panes.has(paneId);
}

const PANE_POLL_INTERVAL_MS = 500;

export async function waitForReadyFileAsync(
	filePath: string,
	timeoutMs: number,
	paneId: string,
	tmuxSocket?: string,
	checkPaneExists: (paneId: string, tmuxSocket?: string) => Promise<boolean> = paneExistsAsync,
): Promise<boolean> {
	if (existsSync(filePath)) return true;

	const dir = dirname(filePath);
	const targetName = basename(filePath);

	return await new Promise<boolean>((resolve) => {
		let settled = false;
		let watcher: ReturnType<typeof watch> | null = null;
		let timeoutTimer: ReturnType<typeof setTimeout> | null = null;
		let paneTimer: ReturnType<typeof setInterval> | null = null;
		let paneCheckInFlight = false;

		const finish = (ok: boolean) => {
			if (settled) return;
			settled = true;
			if (timeoutTimer) clearTimeout(timeoutTimer);
			if (paneTimer) clearInterval(paneTimer);
			try {
				watcher?.close();
			} catch {}
			resolve(ok);
		};

		try {
			watcher = watch(dir, (_eventType, filename) => {
				if (settled) return;
				if (!filename || String(filename) === targetName) {
					if (existsSync(filePath)) finish(true);
				}
			});
			watcher.on("error", () => {});
		} catch {
			// Fall back to periodic checks below if watch is unavailable.
		}

		// Re-check right after attaching watcher to avoid missed signal race.
		if (existsSync(filePath)) {
			finish(true);
			return;
		}

		const safeTimeout = Math.max(0, timeoutMs);
		timeoutTimer = setTimeout(() => {
			finish(existsSync(filePath));
		}, safeTimeout);
		timeoutTimer.unref?.();

		const pollMs = Math.min(PANE_POLL_INTERVAL_MS, Math.max(50, safeTimeout));
		paneTimer = setInterval(() => {
			if (settled) return;
			if (existsSync(filePath)) {
				finish(true);
				return;
			}
			if (paneCheckInFlight) return;
			paneCheckInFlight = true;
			void checkPaneExists(paneId, tmuxSocket)
				.then((alive) => {
					if (!alive && !existsSync(filePath)) {
						finish(false);
					}
				})
				.catch(() => {})
				.finally(() => {
					paneCheckInFlight = false;
				});
		}, pollMs);
		paneTimer.unref?.();
	});
}

function notifyMuxSwap(agentDir?: string): void {
	try {
		const paths = muxRuntimePaths(agentDir);
		writeFileSync(join(paths.root, "swap-seq"), String(Date.now()), { encoding: "utf8", mode: 0o600 });
	} catch {}
}

export interface SpawnAndSwapOptions {
	sessionFile: string;
	targetCwd: string | undefined;
	fallbackCwd: string;
	currentPaneId: string;
	piBin?: string;
	runnerPath?: string;
	commandOverride?: string[];
	readyTimeoutMs?: number;
	tmuxSocket?: string;
	agentDir?: string;
	readyDir?: string;
	envDir?: string;
}

/**
 * Spawn a new Pi process directly in `_pi-mux` using argv tokens (no shell quoting)
 * in the target session's cwd, wait asynchronously for readiness, and swap panes.
 */
export async function spawnInPoolAndSwap(opts: SpawnAndSwapOptions): Promise<string> {
	const runtime = muxRuntimePaths(opts.agentDir);
	const readyDir = opts.readyDir ?? runtime.readyDir;
	const envDir = opts.envDir ?? runtime.envDir;
	mkdirSync(readyDir, { recursive: true, mode: 0o700 });
	mkdirSync(envDir, { recursive: true, mode: 0o700 });

	const readyFile = join(readyDir, randomUUID());
	const envFile = writeMuxEnvFile(envDir, collectMuxEnvVars());
	const safeCwd = resolveSafeCwd(opts.targetCwd, opts.fallbackCwd);
	const runnerPath = opts.runnerPath ?? DEFAULT_RUNNER_PATH;
	const piLaunch = opts.piBin ? { command: opts.piBin, args: [] as string[] } : resolvePiLaunch();
	const childArgv = opts.commandOverride ?? [
		process.execPath,
		runnerPath,
		piLaunch.command,
		...piLaunch.args,
		"--session",
		opts.sessionFile,
	];

	const socket = opts.tmuxSocket?.trim() || process.env.PI_MUX_TMUX_SOCKET?.trim() || undefined;
	const envArgs = [
		"-e",
		`PI_MUX_READY_FILE=${readyFile}`,
		"-e",
		`PI_MUX_ENV_FILE=${envFile}`,
		...(socket ? ["-e", `PI_MUX_TMUX_SOCKET=${socket}`] : []),
		...collectSafeMuxEnvArgs(),
	];

	let newPane = "";
	let swapped = false;
	try {
		if (!poolExists(socket)) {
			newPane = runTmux(
				[
					"new-session",
					"-d",
					"-s",
					POOL_SESSION,
					"-c",
					safeCwd,
					"-P",
					"-F",
					"#{pane_id}",
					...envArgs,
					"--",
					...childArgv,
				],
				socket,
			);
			isolatePoolSession(socket);
		} else {
			newPane = runTmux(
				[
					"new-window",
					"-d",
					"-t",
					`${POOL_SESSION}:`,
					"-c",
					safeCwd,
					"-P",
					"-F",
					"#{pane_id}",
					...envArgs,
					"--",
					...childArgv,
				],
				socket,
			);
		}

		const ready = await waitForReadyFileAsync(readyFile, opts.readyTimeoutMs ?? 6000, newPane, socket);
		if (!ready) {
			try {
				runTmux(["kill-pane", "-t", newPane], socket);
			} catch {}
			throw new Error(`Spawned tmux pane ${newPane} did not signal ready before timeout.`);
		}
		if (!paneExists(newPane, socket)) {
			throw new Error(`Spawned tmux pane ${newPane} exited before swap.`);
		}
		runTmux(["swap-pane", "-s", newPane, "-t", opts.currentPaneId], socket);
		swapped = true;
		notifyMuxSwap(opts.agentDir);
		return newPane;
	} finally {
		try {
			rmSync(readyFile, { force: true });
		} catch {}
		if (!swapped) {
			try {
				rmSync(envFile, { force: true });
			} catch {}
		}
	}
}

/** Focus or swap a live Pi pane into view, respecting pool vs visible tmux windows. */
export function activateLivePane(
	targetPaneId: string,
	currentPaneId: string,
	poolPanes: ReadonlySet<string>,
	tmuxSocket?: string,
	agentDir?: string,
): void {
	if (!targetPaneId || targetPaneId === currentPaneId) return;
	const socket = tmuxSocket?.trim() || process.env.PI_MUX_TMUX_SOCKET?.trim() || undefined;
	if (poolPanes.has(targetPaneId)) {
		runTmux(["swap-pane", "-s", targetPaneId, "-t", currentPaneId], socket);
		notifyMuxSwap(agentDir);
		return;
	}
	try {
		runTmux(["switch-client", "-t", targetPaneId], socket);
	} catch {}
	runTmux(["select-window", "-t", targetPaneId], socket);
	runTmux(["select-pane", "-t", targetPaneId], socket);
	notifyMuxSwap(agentDir);
}

/** Kill a pane only if it currently belongs to the hidden `_pi-mux` pool. */
export function killPoolPane(paneId: string, tmuxSocket?: string): boolean {
	if (!paneId) return false;
	const socket = tmuxSocket?.trim() || process.env.PI_MUX_TMUX_SOCKET?.trim() || undefined;
	const pool = listPoolPanes(socket);
	if (!pool.has(paneId)) return false;
	try {
		runTmux(["kill-pane", "-t", paneId], socket);
		return true;
	} catch {
		return false;
	}
}
