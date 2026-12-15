import { execFileSync, spawn } from "node:child_process";
import { existsSync, readFileSync, unlinkSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { resolveAgyBinary } from "../_shared/bins.ts";
import {
	readPiAgyConfig,
	resolveDefaultAgentDir,
	updatePiAgySection,
	writeFileAtomicSecure,
} from "../_shared/config.ts";
import { defaultHeartbeatDir, heartbeatFilePath, listActiveHeartbeats, type SessionHeartbeat } from "./heartbeat.ts";
import { normalizeSessionPath } from "./progress.ts";
import { killPoolPane, listAllTmuxPanes, listPoolPanes, POOL_SESSION } from "./tmux-pool.ts";

export interface SidebarUiState {
	sidebarHidden: boolean;
}

export function defaultUiStatePath(agentDir = resolveDefaultAgentDir()): string {
	return join(agentDir, "mux", "ui-state.json");
}

export const DEFAULT_UI_STATE_PATH = defaultUiStatePath();
const CLEANUP_WORKER_PATH = join(dirname(fileURLToPath(import.meta.url)), "cleanup-worker.mjs");

export function readSidebarUiState(filePath?: string, agentDir?: string): SidebarUiState {
	const target = filePath ?? defaultUiStatePath(agentDir);
	try {
		const parsed = JSON.parse(readFileSync(target, "utf8")) as Partial<SidebarUiState>;
		return { sidebarHidden: parsed?.sidebarHidden === true };
	} catch {
		if (!filePath) {
			// Non-destructive fallback to pi-agy.json / legacy ~/.pi-mux/ui-state.json
			try {
				const cfg = readPiAgyConfig(agentDir ?? resolveDefaultAgentDir());
				return { sidebarHidden: cfg.sessionMux.sidebarHidden };
			} catch {}
			try {
				const legacy = JSON.parse(
					readFileSync(join(homedir(), ".pi-mux", "ui-state.json"), "utf8"),
				) as Partial<SidebarUiState>;
				return { sidebarHidden: legacy?.sidebarHidden === true };
			} catch {}
		}
		return { sidebarHidden: false };
	}
}

export function writeSidebarUiState(state: SidebarUiState, filePath?: string, agentDir?: string): void {
	const target = filePath ?? defaultUiStatePath(agentDir);
	writeFileAtomicSecure(target, `${JSON.stringify({ sidebarHidden: state.sidebarHidden }, null, 2)}\n`);
	if (!filePath) {
		try {
			const resolvedAgentDir = agentDir ?? resolveDefaultAgentDir();
			const cur = readPiAgyConfig(resolvedAgentDir);
			if (cur.sessionMux.sidebarHidden !== state.sidebarHidden) {
				updatePiAgySection(resolvedAgentDir, "sessionMux", {
					...cur.sessionMux,
					sidebarHidden: state.sidebarHidden,
				});
			}
		} catch {}
	}
}

function defaultIsPidAlive(pid: number): boolean {
	if (!Number.isInteger(pid) || pid <= 0) return false;
	try {
		process.kill(pid, 0);
		return true;
	} catch {
		return false;
	}
}

export function isPiOrNodePid(pid: number): boolean {
	if (!Number.isInteger(pid) || pid <= 0) return false;
	const procCmdline = `/proc/${pid}/cmdline`;
	if (existsSync(procCmdline)) {
		try {
			const raw = readFileSync(procCmdline, "utf8");
			const args = raw.split("\0").filter(Boolean);
			if (args.length === 0) return false;
			const exe = basename(args[0] ?? "").toLowerCase();
			if (exe === "pi" || exe === "node" || exe.startsWith("node")) return true;
			return args.some((a) => basename(a).toLowerCase() === "pi");
		} catch {
			return false;
		}
	}
	try {
		const comm = execFileSync("ps", ["-p", String(pid), "-o", "comm="], {
			encoding: "utf8",
			stdio: ["ignore", "pipe", "ignore"],
		}).trim();
		const base = basename(comm).toLowerCase();
		return base === "pi" || base === "node" || base.startsWith("node");
	} catch {
		return false;
	}
}

function defaultSignalPid(pid: number, signal: NodeJS.Signals): void {
	try {
		process.kill(pid, signal);
	} catch (err) {
		if ((err as NodeJS.ErrnoException)?.code !== "ESRCH") throw err;
	}
}

async function waitUntilDead(pid: number, isAlive: (pid: number) => boolean, timeoutMs: number): Promise<boolean> {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		if (!isAlive(pid)) return true;
		await new Promise((resolve) => setTimeout(resolve, 30));
	}
	return !isAlive(pid);
}

export interface CloseBackgroundOptions {
	sessionFile: string;
	paneId?: string;
	heartbeatDir?: string;
	tmuxSocket?: string;
	termTimeoutMs?: number;
	killTimeoutMs?: number;
	readLiveHeartbeats?: () => SessionHeartbeat[];
	listPoolPanes?: () => Set<string>;
	killPoolPane?: (paneId: string) => boolean;
	isPidAlive?: (pid: number) => boolean;
	verifyPidIdentity?: (pid: number) => boolean;
	signalPid?: (pid: number, signal: NodeJS.Signals) => void;
	unlinkHeartbeat?: (paneId: string) => void;
}

export interface CloseBackgroundResult {
	ok: boolean;
	alreadyClosed?: boolean;
	error?: string;
}

export async function closeBackgroundLiveSession(opts: CloseBackgroundOptions): Promise<CloseBackgroundResult> {
	const heartbeatDir = opts.heartbeatDir ?? defaultHeartbeatDir();
	const socket = opts.tmuxSocket?.trim() || process.env.PI_MUX_TMUX_SOCKET?.trim() || undefined;
	const readHeartbeats =
		opts.readLiveHeartbeats ??
		(() => {
			const panes = listAllTmuxPanes(socket);
			return listActiveHeartbeats({
				dir: heartbeatDir,
				isPaneAlive: panes.size > 0 ? (paneId) => panes.has(paneId) : undefined,
			});
		});
	const getPoolPanes = opts.listPoolPanes ?? (() => listPoolPanes(socket));
	const killPool = opts.killPoolPane ?? ((paneId: string) => killPoolPane(paneId, socket));
	const isAlive = opts.isPidAlive ?? defaultIsPidAlive;
	const verifyPid = opts.verifyPidIdentity ?? (opts.isPidAlive ? () => true : isPiOrNodePid);
	const signalPid = opts.signalPid ?? defaultSignalPid;
	const unlinkHb =
		opts.unlinkHeartbeat ??
		((paneId: string) => {
			try {
				unlinkSync(heartbeatFilePath(heartbeatDir, paneId));
			} catch {}
		});

	const normTarget = normalizeSessionPath(opts.sessionFile);
	const findMatch = (list: readonly SessionHeartbeat[]): SessionHeartbeat | undefined => {
		const matches = list.filter(
			(hb) =>
				hb.sessionFile === opts.sessionFile ||
				(Boolean(normTarget) && normalizeSessionPath(hb.sessionFile) === normTarget),
		);
		if (matches.length === 0) return undefined;
		return (opts.paneId ? matches.find((m) => m.paneId === opts.paneId) : undefined) ?? matches[0];
	};

	const liveMatch = findMatch(readHeartbeats());
	if (!liveMatch) {
		return { ok: true, alreadyClosed: true };
	}

	if (!verifyPid(liveMatch.pid)) {
		unlinkHb(liveMatch.paneId);
		return { ok: true, alreadyClosed: true };
	}

	signalPid(liveMatch.pid, "SIGTERM");
	let dead = await waitUntilDead(liveMatch.pid, isAlive, opts.termTimeoutMs ?? 2000);
	if (!dead) {
		if (!verifyPid(liveMatch.pid)) {
			unlinkHb(liveMatch.paneId);
			return { ok: true, alreadyClosed: true };
		}
		signalPid(liveMatch.pid, "SIGKILL");
		dead = await waitUntilDead(liveMatch.pid, isAlive, opts.killTimeoutMs ?? 1000);
	}
	if (!dead) {
		return { ok: false, error: "Timed out stopping live session process." };
	}

	unlinkHb(liveMatch.paneId);

	const poolPanes = getPoolPanes();
	const stillRegistered = readHeartbeats().some((hb) => hb.paneId === liveMatch.paneId);
	if (poolPanes.has(liveMatch.paneId) && !stillRegistered) {
		killPool(liveMatch.paneId);
	}

	return { ok: true, alreadyClosed: false };
}

export interface CurrentCleanupPayload {
	oldPid: number;
	oldPaneId: string;
	heartbeatPath: string;
	poolSession?: string;
	tmuxSocket?: string;
	op: "close" | "archive" | "delete";
	sessionFile?: string;
	cid?: string | null;
	sessionsRootDir?: string;
	agyBin?: string;
	skipIdentityCheck?: boolean;
}

export function spawnDetachedCurrentCleanup(payload: CurrentCleanupPayload): void {
	if (!existsSync(CLEANUP_WORKER_PATH)) return;
	const tmuxSocket = payload.tmuxSocket ?? (process.env.PI_MUX_TMUX_SOCKET?.trim() || undefined);
	const agyBin = payload.agyBin ?? resolveAgyBinary({ choice: "cli" })?.command;
	const child = spawn(
		process.execPath,
		[
			CLEANUP_WORKER_PATH,
			JSON.stringify({
				poolSession: POOL_SESSION,
				...payload,
				...(tmuxSocket ? { tmuxSocket } : {}),
				...(agyBin ? { agyBin } : {}),
			}),
		],
		{
			detached: true,
			stdio: "ignore",
		},
	);
	child.unref();
}
