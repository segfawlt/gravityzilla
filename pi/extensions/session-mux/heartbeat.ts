import {
	chmodSync,
	existsSync,
	mkdirSync,
	readdirSync,
	readFileSync,
	renameSync,
	statSync,
	unlinkSync,
	utimesSync,
	writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { resolveDefaultAgentDir } from "../_shared/config.ts";

export function defaultHeartbeatDir(agentDir = resolveDefaultAgentDir()): string {
	return join(agentDir, "mux", "heartbeats");
}

export const DEFAULT_HEARTBEAT_DIR = defaultHeartbeatDir();
export const HEARTBEAT_INTERVAL_MS = 2000;
export const HEARTBEAT_STALE_MS = 6000;

export interface SessionHeartbeat {
	paneId: string;
	sessionFile: string;
	cwd: string;
	pid: number;
	owner: string;
	busy: boolean;
	/** Session display name (user-set via /name) or first user message. */
	label?: string;
	/** Path of the session this one was forked from, if any. */
	parentSessionFile?: string;
}

export function heartbeatFilePath(dir: string, paneId: string): string {
	return join(dir, `${paneId.replace(/[^a-zA-Z0-9_-]/g, "_")}.json`);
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

function readHeartbeatFile(fullPath: string): SessionHeartbeat | undefined {
	try {
		const raw = JSON.parse(readFileSync(fullPath, "utf8")) as Partial<SessionHeartbeat>;
		if (
			typeof raw.paneId !== "string" ||
			!raw.paneId ||
			typeof raw.sessionFile !== "string" ||
			!raw.sessionFile ||
			typeof raw.cwd !== "string" ||
			typeof raw.pid !== "number" ||
			typeof raw.owner !== "string"
		) {
			return undefined;
		}
		return {
			paneId: raw.paneId,
			sessionFile: raw.sessionFile,
			cwd: raw.cwd,
			pid: raw.pid,
			owner: raw.owner,
			busy: typeof raw.busy === "boolean" ? raw.busy : false,
			label: typeof raw.label === "string" && raw.label.trim() ? raw.label.trim() : undefined,
			parentSessionFile:
				typeof raw.parentSessionFile === "string" && raw.parentSessionFile ? raw.parentSessionFile : undefined,
		};
	} catch {
		return undefined;
	}
}

function writeJsonAtomic(targetPath: string, payload: SessionHeartbeat): void {
	const encoded = JSON.stringify(payload);
	const tmpPath = `${targetPath}.${process.pid}.${Date.now()}.tmp`;
	try {
		writeFileSync(tmpPath, encoded, { encoding: "utf8", mode: 0o600 });
		chmodSync(tmpPath, 0o600);
		renameSync(tmpPath, targetPath);
	} catch {
		try {
			unlinkSync(tmpPath);
		} catch {}
		try {
			writeFileSync(targetPath, encoded, { encoding: "utf8", mode: 0o600 });
			chmodSync(targetPath, 0o600);
		} catch {}
	}
}

export class SessionHeartbeatTracker {
	#dir: string;
	#currentPath: string | undefined;
	#currentEntry: SessionHeartbeat | undefined;
	#timer: ReturnType<typeof setInterval> | undefined;
	#exitListener: (() => void) | undefined;

	constructor(opts?: { dir?: string }) {
		this.#dir = opts?.dir ?? defaultHeartbeatDir();
	}

	setDir(dir: string): void {
		if (this.#dir !== dir) {
			this.stop();
			this.#dir = dir;
		}
	}

	start(entry: SessionHeartbeat): void {
		this.stop();
		mkdirSync(this.#dir, { recursive: true, mode: 0o700 });
		try {
			chmodSync(this.#dir, 0o700);
		} catch {}
		this.#currentPath = heartbeatFilePath(this.#dir, entry.paneId);
		this.#currentEntry = {
			...entry,
			label: entry.label?.trim() || undefined,
		};
		writeJsonAtomic(this.#currentPath, this.#currentEntry);

		this.#exitListener = () => {
			if (!this.#currentPath) return;
			try {
				unlinkSync(this.#currentPath);
			} catch {}
		};
		process.on("exit", this.#exitListener);

		const tick = setInterval(() => {
			if (!this.#currentPath || !this.#currentEntry) return;
			const now = new Date();
			try {
				utimesSync(this.#currentPath, now, now);
			} catch {
				writeJsonAtomic(this.#currentPath, this.#currentEntry);
			}
		}, HEARTBEAT_INTERVAL_MS);
		if (typeof tick.unref === "function") tick.unref();
		this.#timer = tick;
	}

	setBusy(busy: boolean): void {
		if (!this.#currentEntry || this.#currentEntry.busy === busy) return;
		this.#currentEntry = { ...this.#currentEntry, busy };
		if (this.#currentPath) writeJsonAtomic(this.#currentPath, this.#currentEntry);
	}

	setLabel(label: string | undefined): void {
		if (!this.#currentEntry) return;
		const next = label?.trim() ? label.trim() : undefined;
		if (this.#currentEntry.label === next) return;
		this.#currentEntry = { ...this.#currentEntry, label: next };
		if (this.#currentPath) writeJsonAtomic(this.#currentPath, this.#currentEntry);
	}

	stop(): void {
		if (this.#timer) {
			clearInterval(this.#timer);
			this.#timer = undefined;
		}
		if (this.#exitListener) {
			process.off("exit", this.#exitListener);
			this.#exitListener = undefined;
		}
		if (this.#currentPath) {
			try {
				unlinkSync(this.#currentPath);
			} catch {}
			this.#currentPath = undefined;
		}
		this.#currentEntry = undefined;
	}
}

export function hasStaleHeartbeats(dir = defaultHeartbeatDir(), nowMs = Date.now()): boolean {
	if (!existsSync(dir)) return false;
	const cutoff = nowMs - HEARTBEAT_STALE_MS;
	try {
		for (const name of readdirSync(dir)) {
			if (!name.endsWith(".json")) continue;
			try {
				if (statSync(join(dir, name)).mtimeMs < cutoff) return true;
			} catch {}
		}
	} catch {}
	return false;
}

/**
 * List active Pi slots with living PIDs and fresh (or tmux-pane-verified) heartbeats.
 * Passing `isPaneAlive` preserves living sessions across laptop sleep/wake stalls.
 */
export function listActiveHeartbeats(opts?: {
	dir?: string;
	nowMs?: number;
	isPidAlive?: (pid: number) => boolean;
	isPaneAlive?: (paneId: string) => boolean;
}): SessionHeartbeat[] {
	const dir = opts?.dir ?? defaultHeartbeatDir();
	if (!existsSync(dir)) return [];

	const nowMs = opts?.nowMs ?? Date.now();
	const cutoff = nowMs - HEARTBEAT_STALE_MS;
	const isAlive = opts?.isPidAlive ?? defaultIsPidAlive;

	let names: string[] = [];
	try {
		names = readdirSync(dir);
	} catch {
		return [];
	}

	const bySession = new Map<string, { mtimeMs: number; hb: SessionHeartbeat }>();
	for (const name of names) {
		if (!name.endsWith(".json")) continue;
		const full = join(dir, name);
		let mtimeMs = 0;
		try {
			mtimeMs = statSync(full).mtimeMs;
		} catch {
			continue;
		}
		const hb = readHeartbeatFile(full);
		const pidAlive = hb ? isAlive(hb.pid) : false;
		const stale = mtimeMs < cutoff;
		const keepStale = Boolean(hb && pidAlive && stale && opts?.isPaneAlive?.(hb.paneId));
		if (!hb || !pidAlive || (stale && !keepStale)) {
			try {
				unlinkSync(full);
			} catch {}
			continue;
		}
		const prev = bySession.get(hb.sessionFile);
		if (!prev || mtimeMs >= prev.mtimeMs) {
			bySession.set(hb.sessionFile, { mtimeMs, hb });
		}
	}

	return [...bySession.values()].map((entry) => entry.hb);
}

export function isTmuxPaneId(paneId: string): boolean {
	return /^%\d+$/.test(paneId);
}

export function resolveHeartbeatSlotId(inTmuxNow: boolean, tmuxPane: string | undefined, pid: number): string {
	if (inTmuxNow && tmuxPane) return tmuxPane;
	return `local-${pid}`;
}

/** Detect another live Pi process currently attached to the same sessionFile (tmux or non-tmux). */
export function findDoubleAttachConflict(opts: {
	sessionFile: string | undefined;
	selfPid: number;
	selfSlotId: string;
	dir?: string;
	nowMs?: number;
	isPidAlive?: (pid: number) => boolean;
}): SessionHeartbeat | undefined {
	if (!opts.sessionFile) return undefined;
	const dir = opts.dir ?? defaultHeartbeatDir();
	if (!existsSync(dir)) return undefined;
	const cutoff = (opts.nowMs ?? Date.now()) - HEARTBEAT_STALE_MS;
	const isAlive = opts.isPidAlive ?? defaultIsPidAlive;

	let names: string[] = [];
	try {
		names = readdirSync(dir);
	} catch {
		return undefined;
	}
	for (const name of names) {
		if (!name.endsWith(".json")) continue;
		const full = join(dir, name);
		try {
			if (statSync(full).mtimeMs < cutoff) continue;
		} catch {
			continue;
		}
		const hb = readHeartbeatFile(full);
		if (!hb) continue;
		if (hb.sessionFile !== opts.sessionFile) continue;
		if (hb.pid === opts.selfPid || hb.paneId === opts.selfSlotId) continue;
		if (!isAlive(hb.pid)) continue;
		return hb;
	}
	return undefined;
}

/** Match a live Pi session across all working directories by exact session file path. */
export function findLiveBySessionFile(
	heartbeats: readonly SessionHeartbeat[],
	sessionFile: string,
	excludePaneId?: string,
): SessionHeartbeat | undefined {
	if (!sessionFile) return undefined;
	return heartbeats.find(
		(entry) => entry.sessionFile === sessionFile && (!excludePaneId || entry.paneId !== excludePaneId),
	);
}
