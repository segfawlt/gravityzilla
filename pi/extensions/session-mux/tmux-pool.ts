import { execFile, execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import {
	existsSync,
	mkdirSync,
	readdirSync,
	readFileSync,
	realpathSync,
	rmSync,
	statSync,
	watch,
	writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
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

export function getTmuxPaneSession(paneId: string, tmuxSocket?: string): string | null {
	if (!paneId) return null;
	try {
		const out = execFileSync(
			"tmux",
			[...tmuxArgs(tmuxSocket), "display-message", "-t", paneId, "-p", "#{session_name}"],
			{
				encoding: "utf8",
				stdio: ["ignore", "pipe", "ignore"],
				timeout: 1500,
			},
		).trim();
		return out || null;
	} catch {
		return null;
	}
}

export interface TmuxPaneVisibility {
	sessionName: string;
	windowActive: boolean;
	paneActive: boolean;
	sessionAttached: boolean;
	parked: boolean;
	isActivelyViewed: boolean;
}

export function parseTmuxPaneVisibility(raw: string): TmuxPaneVisibility | null {
	const trimmed = raw.trim();
	if (!trimmed) return null;
	const parts = trimmed.split("\t");
	if (parts.length !== 3 && parts.length !== 4) return null;
	const sessionName = parts[0]?.trim() || "";
	const winActive = parts[1]?.trim();
	const paneActiveRaw = parts[2]?.trim();
	const attachedRaw = parts[3]?.trim();
	if (!sessionName || (winActive !== "0" && winActive !== "1") || (paneActiveRaw !== "0" && paneActiveRaw !== "1")) {
		return null;
	}
	if (parts.length === 4 && !/^\d+$/.test(attachedRaw ?? "")) {
		return null;
	}
	const parked = sessionName === POOL_SESSION;
	const windowActive = winActive === "1";
	const paneActive = paneActiveRaw === "1";
	const sessionAttached = parts.length === 4 ? Number.parseInt(attachedRaw ?? "0", 10) > 0 : true;
	return {
		sessionName,
		windowActive,
		paneActive,
		sessionAttached,
		parked,
		isActivelyViewed: !parked && sessionAttached && windowActive && paneActive,
	};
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

export async function getTmuxPaneVisibilityAsync(
	paneId: string,
	tmuxSocket?: string,
): Promise<TmuxPaneVisibility | null> {
	if (!paneId) return null;
	try {
		const out = await runTmuxAsync(
			[
				"display-message",
				"-t",
				paneId,
				"-p",
				"#{session_name}\t#{window_active}\t#{pane_active}\t#{session_attached}",
			],
			tmuxSocket,
		);
		return parseTmuxPaneVisibility(out);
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
const STALE_READY_FILE_AGE_MS = 60_000;

const BLOCKING_STARTUP_PROMPT_PATTERNS = [
	/Trust project folder\?/,
	/Session cwd does not exist:/,
	/Press any key to continue/,
];

export type ReadyWaitStatus = "ready" | "prompt" | "exited" | "timeout" | "aborted";

function canonicalizePath(targetPath: string): string {
	const abs = resolve(targetPath);
	try {
		return realpathSync(abs);
	} catch {
		return abs;
	}
}

function readJsonObject(filePath: string): Record<string, unknown> | null {
	const raw = readFileSync(filePath, "utf8").replace(/^\uFEFF/, "");
	const parsed = JSON.parse(raw) as unknown;
	if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
		throw new Error(`Invalid JSON object in ${filePath}`);
	}
	return parsed as Record<string, unknown>;
}

/**
 * Predict whether Pi's `project_trust` resolver will show an interactive prompt for `cwd`.
 * Safe fallback: returns `true` if trust config cannot be read cleanly.
 */
export function willPromptForProjectTrust(cwd: string, agentDir?: string): boolean {
	const resolvedAgentDir =
		agentDir?.trim() || process.env.PI_CODING_AGENT_DIR?.trim() || join(homedir(), ".pi", "agent");
	const settingsPath = join(resolvedAgentDir, "settings.json");
	if (existsSync(settingsPath)) {
		try {
			const settings = readJsonObject(settingsPath);
			const defaultTrust = settings?.defaultProjectTrust;
			if (defaultTrust === "always" || defaultTrust === "never") {
				return false;
			}
		} catch {
			// Ignore malformed settings.json and inspect trust.json.
		}
	}

	const trustPath = join(resolvedAgentDir, "trust.json");
	if (!existsSync(trustPath)) return true;

	let parsed: Record<string, unknown> | null;
	try {
		parsed = readJsonObject(trustPath);
	} catch {
		return true;
	}
	if (!parsed) return true;

	const entries = new Map<string, boolean | null>();
	for (const [key, val] of Object.entries(parsed)) {
		if (val !== true && val !== false && val !== null) {
			return true;
		}
		entries.set(canonicalizePath(key), val);
		const abs = resolve(key);
		if (!entries.has(abs)) {
			entries.set(abs, val);
		}
	}

	let cur = canonicalizePath(cwd);
	while (true) {
		const decision = entries.get(cur);
		if (decision === true || decision === false) {
			return false;
		}
		const parent = dirname(cur);
		if (parent === cur) return true;
		cur = parent;
	}
}

export function isBlockingStartupPrompt(paneText: string): boolean {
	if (!paneText) return false;
	return BLOCKING_STARTUP_PROMPT_PATTERNS.some((pattern) => pattern.test(paneText));
}

function capturePaneText(paneId: string, tmuxSocket?: string): string {
	if (!paneId) return "";
	try {
		return runTmux(["capture-pane", "-t", paneId, "-p", "-S", "-40"], tmuxSocket);
	} catch {
		return "";
	}
}

async function capturePaneTextAsync(paneId: string, tmuxSocket?: string): Promise<string> {
	if (!paneId) return "";
	try {
		return await runTmuxAsync(["capture-pane", "-t", paneId, "-p", "-S", "-40"], tmuxSocket);
	} catch {
		return "";
	}
}

function extractPaneDiagnostic(paneText: string): string {
	const lines = paneText
		.split(/\r?\n/)
		.map((line) => line.trim())
		.filter((line) => line.length > 0 && !/^[\s─═│╭╮╰╯├┤┬┴┼-]+$/.test(line));
	if (lines.length === 0) return "";
	const summary = lines.slice(-2).join(" | ");
	return summary.length > 180 ? `${summary.slice(0, 179)}…` : summary;
}

function cleanupStaleReadyFiles(readyDir: string, maxAgeMs = STALE_READY_FILE_AGE_MS): void {
	const cutoff = Date.now() - maxAgeMs;
	try {
		for (const entry of readdirSync(readyDir)) {
			const filePath = join(readyDir, entry);
			try {
				const st = statSync(filePath);
				if (st.isFile() && st.mtimeMs < cutoff) {
					rmSync(filePath, { force: true });
				}
			} catch {}
		}
	} catch {}
}

export interface WaitReadyOptions {
	checkPaneExists?: (paneId: string, tmuxSocket?: string) => Promise<boolean>;
	capturePane?: (paneId: string, tmuxSocket?: string) => Promise<string>;
	signal?: AbortSignal;
}

export async function waitForReadyOrPromptAsync(
	filePath: string,
	timeoutMs: number,
	paneId: string,
	tmuxSocket?: string,
	opts?: WaitReadyOptions,
): Promise<ReadyWaitStatus> {
	if (opts?.signal?.aborted) return "aborted";
	if (existsSync(filePath)) return "ready";

	const dir = dirname(filePath);
	const targetName = basename(filePath);
	const checkPane = opts?.checkPaneExists ?? paneExistsAsync;
	const capturePane = opts?.capturePane ?? capturePaneTextAsync;

	return await new Promise<ReadyWaitStatus>((resolvePromise) => {
		let settled = false;
		let watcher: ReturnType<typeof watch> | null = null;
		let timeoutTimer: ReturnType<typeof setTimeout> | null = null;
		let paneTimer: ReturnType<typeof setInterval> | null = null;
		let paneCheckInFlight = false;

		const onAbort = () => {
			finish("aborted");
		};

		const finish = (status: ReadyWaitStatus) => {
			if (settled) return;
			settled = true;
			opts?.signal?.removeEventListener("abort", onAbort);
			if (timeoutTimer) clearTimeout(timeoutTimer);
			if (paneTimer) clearInterval(paneTimer);
			try {
				watcher?.close();
			} catch {}
			resolvePromise(status);
		};

		opts?.signal?.addEventListener("abort", onAbort, { once: true });

		try {
			watcher = watch(dir, (_eventType, filename) => {
				if (settled) return;
				if (!filename || String(filename) === targetName) {
					if (existsSync(filePath)) finish("ready");
				}
			});
			watcher.on("error", () => {});
		} catch {
			// Fall back to periodic checks below if watch is unavailable.
		}

		// Re-check right after attaching watcher to avoid missed signal race.
		if (existsSync(filePath)) {
			finish("ready");
			return;
		}
		if (opts?.signal?.aborted) {
			finish("aborted");
			return;
		}

		const safeTimeout = Math.max(0, timeoutMs);
		timeoutTimer = setTimeout(() => {
			finish(existsSync(filePath) ? "ready" : "timeout");
		}, safeTimeout);
		timeoutTimer.unref?.();

		const pollMs = Math.min(PANE_POLL_INTERVAL_MS, Math.max(50, Math.floor(safeTimeout / 3)));
		paneTimer = setInterval(() => {
			if (settled) return;
			if (existsSync(filePath)) {
				finish("ready");
				return;
			}
			if (paneCheckInFlight) return;
			paneCheckInFlight = true;
			void checkPane(paneId, tmuxSocket)
				.then(async (alive) => {
					if (settled) return;
					if (!alive && !existsSync(filePath)) {
						finish("exited");
						return;
					}
					if (alive) {
						const captured = await capturePane(paneId, tmuxSocket);
						if (!settled && isBlockingStartupPrompt(captured)) {
							finish("prompt");
						}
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

export async function waitForReadyFileAsync(
	filePath: string,
	timeoutMs: number,
	paneId: string,
	tmuxSocket?: string,
	checkPaneExists: (paneId: string, tmuxSocket?: string) => Promise<boolean> = paneExistsAsync,
): Promise<boolean> {
	const status = await waitForReadyOrPromptAsync(filePath, timeoutMs, paneId, tmuxSocket, { checkPaneExists });
	return status === "ready" || status === "prompt";
}

export function notifyMuxSwap(agentDir?: string): void {
	try {
		const paths = muxRuntimePaths(agentDir);
		writeFileSync(join(paths.root, "swap-seq"), String(Date.now()), { encoding: "utf8", mode: 0o600 });
	} catch {}
}

export interface SpawnAndSwapOptions {
	sessionFile?: string;
	sessionDir?: string;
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
	signal?: AbortSignal;
}

/**
 * Spawn a new Pi process directly in `_pi-mux` using argv tokens (no shell quoting)
 * in the target session's cwd, wait asynchronously for readiness, and swap panes.
 */
export async function spawnInPoolAndSwap(opts: SpawnAndSwapOptions): Promise<string> {
	if (opts.signal?.aborted) {
		throw new Error("Session switch cancelled.");
	}
	const runtime = muxRuntimePaths(opts.agentDir);
	const readyDir = opts.readyDir ?? runtime.readyDir;
	const envDir = opts.envDir ?? runtime.envDir;
	mkdirSync(readyDir, { recursive: true, mode: 0o700 });
	mkdirSync(envDir, { recursive: true, mode: 0o700 });
	cleanupStaleReadyFiles(readyDir);

	const readyFile = join(readyDir, randomUUID());
	const envFile = writeMuxEnvFile(envDir, collectMuxEnvVars());
	const safeCwd = resolveSafeCwd(opts.targetCwd, opts.fallbackCwd);
	const runnerPath = opts.runnerPath ?? DEFAULT_RUNNER_PATH;
	const piLaunch = opts.piBin ? { command: opts.piBin, args: [] as string[] } : resolvePiLaunch();
	const sessionArgs = opts.sessionFile
		? ["--session", opts.sessionFile]
		: opts.sessionDir
			? ["--session-dir", opts.sessionDir]
			: [];
	const childArgv = opts.commandOverride ?? [
		process.execPath,
		runnerPath,
		piLaunch.command,
		...piLaunch.args,
		...sessionArgs,
	];

	const socket = opts.tmuxSocket?.trim() || process.env.PI_MUX_TMUX_SOCKET?.trim() || undefined;
	const envArgs = [
		"-e",
		`PI_MUX_READY_FILE=${readyFile}`,
		"-e",
		`PI_MUX_ENV_FILE=${envFile}`,
		...(opts.agentDir ? ["-e", `PI_MUX_AGENT_DIR=${opts.agentDir}`] : []),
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

		const status = await waitForReadyOrPromptAsync(readyFile, opts.readyTimeoutMs ?? 6000, newPane, socket, {
			signal: opts.signal,
		});
		if (status !== "ready" && status !== "prompt") {
			const detail = status === "timeout" ? extractPaneDiagnostic(capturePaneText(newPane, socket)) : "";
			try {
				runTmux(["kill-pane", "-t", newPane], socket);
			} catch {}
			if (status === "aborted") {
				throw new Error(`Spawned tmux pane ${newPane} switch cancelled before ready.`);
			}
			if (status === "exited") {
				throw new Error(`Spawned tmux pane ${newPane} did not signal ready (pane exited early).`);
			}
			const suffix = detail ? ` (${detail})` : "";
			throw new Error(`Spawned tmux pane ${newPane} did not signal ready before timeout.${suffix}`);
		}
		if (opts.signal?.aborted) {
			try {
				runTmux(["kill-pane", "-t", newPane], socket);
			} catch {}
			throw new Error(`Spawned tmux pane ${newPane} switch cancelled before ready.`);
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
