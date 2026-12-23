import { execFileSync, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, readFileSync, statSync, unlinkSync } from "node:fs";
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
import { normalizeSessionPath, normDir } from "./progress.ts";
import { killPoolPane, listAllTmuxPanes, listPoolPanes, notifyMuxSwap, POOL_SESSION } from "./tmux-pool.ts";
import { tryCleanupUntouchedAutoWorktree } from "./worktree.ts";

export interface SidebarUiState {
	sidebarHidden: boolean;
}

export function defaultUiStatePath(agentDir = resolveDefaultAgentDir()): string {
	return join(agentDir, "mux", "ui-state.json");
}

export function defaultReloadSeqPath(agentDir = resolveDefaultAgentDir()): string {
	return join(agentDir, "mux", "reload-seq");
}

export function readReloadSeq(agentDir = resolveDefaultAgentDir()): string {
	try {
		return readFileSync(defaultReloadSeqPath(agentDir), "utf8").trim();
	} catch {
		return "";
	}
}

export function writeReloadSeq(agentDir = resolveDefaultAgentDir()): string {
	const token = `${Date.now()}:${process.pid}:${randomUUID().slice(0, 8)}`;
	writeFileAtomicSecure(defaultReloadSeqPath(agentDir), `${token}\n`);
	return token;
}

export const MUX_ACTION_NOTICE_TTL_MS = 8_000;

export type MuxActionNoticeLevel = "info" | "warning" | "error";

export interface MuxActionNotice {
	id: string;
	ts: number;
	sourcePid: number;
	level: MuxActionNoticeLevel;
	message: string;
	deliverToFreshMount?: boolean;
}

export function defaultActionNoticePath(agentDir = resolveDefaultAgentDir()): string {
	return join(agentDir, "mux", "action-notice.json");
}

export function sanitizeActionNoticeMessage(raw: string): string {
	let out = "";
	for (let i = 0; i < raw.length; i++) {
		const code = raw.charCodeAt(i);
		if (code === 0x1b) {
			const next = raw[i + 1];
			if (next === "[") {
				i += 2;
				while (i < raw.length) {
					const c = raw.charCodeAt(i);
					if (c >= 0x40 && c <= 0x7e) break;
					i++;
				}
				continue;
			}
			if (next === "]") {
				i += 2;
				while (i < raw.length) {
					const c = raw.charCodeAt(i);
					if (c === 0x07) break;
					if (c === 0x1b && raw[i + 1] === "\\") {
						i++;
						break;
					}
					i++;
				}
				continue;
			}
			if (next !== undefined) i++;
			continue;
		}
		if (code === 0x09 || code === 0x0a || code === 0x0d) {
			out += " ";
			continue;
		}
		if (code < 0x20 || code === 0x7f || (code >= 0x80 && code <= 0x9f)) {
			continue;
		}
		out += raw[i];
	}
	return out.replace(/\s+/g, " ").trim().slice(0, 160);
}

export function writeMuxActionNotice(
	opts: {
		message: string;
		level?: MuxActionNoticeLevel;
		sourcePid?: number;
		deliverToFreshMount?: boolean;
	},
	agentDir = resolveDefaultAgentDir(),
): MuxActionNotice | null {
	const message = sanitizeActionNoticeMessage(opts.message);
	if (!message) return null;
	const ts = Date.now();
	const sourcePid = opts.sourcePid ?? process.pid;
	const notice: MuxActionNotice = {
		id: `${ts}:${sourcePid}:${randomUUID().slice(0, 8)}`,
		ts,
		sourcePid,
		level: opts.level ?? "info",
		message,
		...(opts.deliverToFreshMount ? { deliverToFreshMount: true } : {}),
	};
	writeFileAtomicSecure(defaultActionNoticePath(agentDir), `${JSON.stringify(notice)}\n`);
	return notice;
}

export function readMuxActionNotice(agentDir = resolveDefaultAgentDir()): MuxActionNotice | null {
	try {
		const raw = JSON.parse(readFileSync(defaultActionNoticePath(agentDir), "utf8")) as Partial<MuxActionNotice>;
		if (!raw || typeof raw !== "object") return null;
		const id = typeof raw.id === "string" ? raw.id.trim() : "";
		if (!id || typeof raw.ts !== "number" || !Number.isFinite(raw.ts) || typeof raw.sourcePid !== "number") {
			return null;
		}
		const message = typeof raw.message === "string" ? sanitizeActionNoticeMessage(raw.message) : "";
		if (!message) return null;
		const level: MuxActionNoticeLevel =
			raw.level === "warning" || raw.level === "error" || raw.level === "info" ? raw.level : "info";
		return {
			id,
			ts: raw.ts,
			sourcePid: raw.sourcePid,
			level,
			message,
			...(raw.deliverToFreshMount === true ? { deliverToFreshMount: true } : {}),
		};
	} catch {
		return null;
	}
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
	if (pid === process.pid) return;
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

const MAX_EMPTY_SESSION_BYTES = 65_536;
const EMPTY_SESSION_SETUP_TYPES = new Set(["model_change", "thinking_level_change"]);

/** Return true strictly when a session JSONL file contains only a session header and setup entries. */
export function isEmptyUnnamedSessionFile(filePath: string): boolean {
	if (!filePath || !existsSync(filePath)) return false;
	try {
		const st = statSync(filePath);
		if (!st.isFile() || st.size === 0 || st.size > MAX_EMPTY_SESSION_BYTES) return false;
		const raw = readFileSync(filePath, "utf8");
		const lines = raw
			.split("\n")
			.map((line) => line.trim())
			.filter(Boolean);
		if (lines.length === 0) return false;
		for (let i = 0; i < lines.length; i++) {
			const parsed = JSON.parse(lines[i] ?? "") as unknown;
			if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return false;
			const entryType = (parsed as { type?: unknown }).type;
			if (i === 0) {
				if (entryType !== "session") return false;
			} else if (typeof entryType !== "string" || !EMPTY_SESSION_SETUP_TYPES.has(entryType)) {
				return false;
			}
		}
		return true;
	} catch {
		return false;
	}
}

function parsePaneNumber(paneId: string): number {
	const match = /^%(\d+)$/.exec(paneId.trim());
	return match?.[1] ? Number.parseInt(match[1], 10) : -1;
}

/** Rank fallback live sessions, preferring non-empty, recent, busy, matching-cwd panes. */
export function rankFallbackLiveSessions(
	candidates: readonly SessionHeartbeat[],
	currentCwd?: string,
): SessionHeartbeat[] {
	if (candidates.length === 0) return [];
	const targetNormCwd = currentCwd ? normDir(currentCwd) : "";
	const ranked = candidates.map((hb) => {
		let mtimeMs = 0;
		let fileExists = false;
		if (hb.sessionFile) {
			try {
				const st = statSync(hb.sessionFile);
				if (st.isFile()) {
					fileExists = true;
					mtimeMs = st.mtimeMs;
				}
			} catch {}
		}
		const nonEmpty =
			Boolean(hb.label?.trim()) || hb.busy || (fileExists && !isEmptyUnnamedSessionFile(hb.sessionFile));
		const sameCwd = Boolean(targetNormCwd && hb.cwd && normDir(hb.cwd) === targetNormCwd);
		const paneNum = parsePaneNumber(hb.paneId);
		return { hb, nonEmpty, mtimeMs, sameCwd, paneNum };
	});

	ranked.sort((a, b) => {
		if (a.nonEmpty !== b.nonEmpty) return a.nonEmpty ? -1 : 1;
		if (a.mtimeMs !== b.mtimeMs) return b.mtimeMs - a.mtimeMs;
		if (a.hb.busy !== b.hb.busy) return a.hb.busy ? -1 : 1;
		if (a.sameCwd !== b.sameCwd) return a.sameCwd ? -1 : 1;
		if (a.paneNum !== b.paneNum) return b.paneNum - a.paneNum;
		return a.hb.paneId.localeCompare(b.hb.paneId);
	});

	return ranked.map((entry) => entry.hb);
}

/** Pick the best fallback live session, preferring non-empty, recent, busy, matching-cwd panes. */
export function pickFallbackLiveSession(
	candidates: readonly SessionHeartbeat[],
	currentCwd?: string,
): SessionHeartbeat | undefined {
	return rankFallbackLiveSessions(candidates, currentCwd)[0];
}

export interface CloseBackgroundOptions {
	sessionFile: string;
	paneId?: string;
	heartbeatDir?: string;
	agentDir?: string;
	tmuxSocket?: string;
	termTimeoutMs?: number;
	killTimeoutMs?: number;
	cleanupEmptySessionFile?: boolean;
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
	const closedCwd = liveMatch.cwd;
	const hadSessionFile = Boolean(opts.sessionFile && existsSync(opts.sessionFile));
	const isEmptyFile = hadSessionFile && isEmptyUnnamedSessionFile(opts.sessionFile);
	const wasEmptyOrUnflushed = !hadSessionFile || isEmptyFile;

	if (!verifyPid(liveMatch.pid)) {
		unlinkHb(liveMatch.paneId);
		return { ok: true, alreadyClosed: true };
	}

	if (liveMatch.pid === process.pid) {
		return { ok: false, error: "Refusing to signal current process." };
	}

	signalPid(liveMatch.pid, "SIGTERM");
	let dead = await waitUntilDead(liveMatch.pid, isAlive, opts.termTimeoutMs ?? 2000);
	if (!dead) {
		if (!verifyPid(liveMatch.pid)) {
			unlinkHb(liveMatch.paneId);
			return { ok: true, alreadyClosed: true };
		}
		if (liveMatch.pid === process.pid) {
			return { ok: false, error: "Refusing to signal current process." };
		}
		signalPid(liveMatch.pid, "SIGKILL");
		dead = await waitUntilDead(liveMatch.pid, isAlive, opts.killTimeoutMs ?? 1000);
	}
	if (!dead) {
		return { ok: false, error: "Timed out stopping live session process." };
	}

	unlinkHb(liveMatch.paneId);

	const poolPanes = getPoolPanes();
	const postCloseHeartbeats = readHeartbeats();
	const remainingHeartbeats = postCloseHeartbeats.filter((hb) => hb.paneId !== liveMatch.paneId);
	const stillRegistered = postCloseHeartbeats.some((hb) => hb.paneId === liveMatch.paneId);
	if (poolPanes.has(liveMatch.paneId) && !stillRegistered) {
		killPool(liveMatch.paneId);
	}

	if (opts.cleanupEmptySessionFile !== false && isEmptyFile && opts.sessionFile) {
		try {
			unlinkSync(opts.sessionFile);
		} catch {}
	}
	if (opts.cleanupEmptySessionFile !== false && wasEmptyOrUnflushed && closedCwd) {
		tryCleanupUntouchedAutoWorktree(
			closedCwd,
			remainingHeartbeats.map((hb) => hb.cwd),
		);
	}

	if (opts.agentDir) {
		notifyMuxSwap(opts.agentDir);
	}

	return { ok: true, alreadyClosed: false };
}

export interface CurrentCleanupPayload {
	oldPid: number;
	oldPaneId: string;
	heartbeatPath: string;
	swapSeqPath?: string;
	poolSession?: string;
	tmuxSocket?: string;
	op: "close" | "archive" | "delete";
	sessionFile?: string;
	cwd?: string;
	heartbeatsDir?: string;
	sessionUntouched?: boolean;
	cid?: string | null;
	sessionsRootDir?: string;
	agyBin?: string;
	skipIdentityCheck?: boolean;
	signalOldPid?: boolean;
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
