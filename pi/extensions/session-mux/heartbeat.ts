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
	/** True when the latest run finished cleanly while this pane was not actively viewed. */
	unreadDone?: boolean;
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
			unreadDone: raw.unreadDone === true && raw.busy !== true ? true : undefined,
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
			unreadDone: entry.unreadDone === true && !entry.busy ? true : undefined,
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

	get isUnreadDone(): boolean {
		return Boolean(this.#currentEntry?.unreadDone);
	}

	update(patch: { busy?: boolean; label?: string | undefined; unreadDone?: boolean }): void {
		if (!this.#currentEntry) return;
		const nextBusy = patch.busy !== undefined ? patch.busy : this.#currentEntry.busy;
		const nextLabel =
			"label" in patch ? (patch.label?.trim() ? patch.label.trim() : undefined) : this.#currentEntry.label;
		const rawUnread = "unreadDone" in patch ? patch.unreadDone : this.#currentEntry.unreadDone;
		const nextUnreadDone = nextBusy ? undefined : rawUnread === true ? true : undefined;
		if (
			this.#currentEntry.busy === nextBusy &&
			this.#currentEntry.label === nextLabel &&
			this.#currentEntry.unreadDone === nextUnreadDone
		) {
			return;
		}
		this.#currentEntry = {
			...this.#currentEntry,
			busy: nextBusy,
			label: nextLabel,
			unreadDone: nextUnreadDone,
		};
		if (this.#currentPath) writeJsonAtomic(this.#currentPath, this.#currentEntry);
	}

	setBusy(busy: boolean): void {
		this.update({ busy });
	}

	setUnreadDone(unreadDone: boolean): void {
		this.update({ unreadDone });
	}

	setLabel(label: string | undefined): void {
		this.update({ label });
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

export interface HeartbeatInspectionOptions {
	dir?: string;
	nowMs?: number;
	isPidAlive?: (pid: number) => boolean;
	isPaneAlive?: (paneId: string) => boolean;
}

/**
 * Inspect active Pi heartbeats and report whether any entry on disk was stale in one directory pass.
 */
export function inspectHeartbeats(opts?: HeartbeatInspectionOptions): {
	live: SessionHeartbeat[];
	hadStale: boolean;
} {
	const dir = opts?.dir ?? defaultHeartbeatDir();
	if (!existsSync(dir)) return { live: [], hadStale: false };

	const nowMs = opts?.nowMs ?? Date.now();
	const cutoff = nowMs - HEARTBEAT_STALE_MS;
	const isAlive = opts?.isPidAlive ?? defaultIsPidAlive;

	let names: string[] = [];
	try {
		names = readdirSync(dir);
	} catch {
		return { live: [], hadStale: false };
	}

	let hadStale = false;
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
		const stale = mtimeMs < cutoff;
		if (stale) hadStale = true;
		const hb = readHeartbeatFile(full);
		const pidAlive = hb ? isAlive(hb.pid) : false;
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

	return {
		live: [...bySession.values()].map((entry) => entry.hb),
		hadStale,
	};
}

/**
 * List active Pi slots with living PIDs and fresh (or tmux-pane-verified) heartbeats.
 * Passing `isPaneAlive` preserves living sessions across laptop sleep/wake stalls.
 */
export function listActiveHeartbeats(opts?: HeartbeatInspectionOptions): SessionHeartbeat[] {
	return inspectHeartbeats(opts).live;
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
