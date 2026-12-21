import { closeSync, existsSync, openSync, readSync, realpathSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { resolve } from "node:path";
import type { SessionInfo } from "@earendil-works/pi-coding-agent";
import {
	acquireBrainWorker,
	type BrainWorkerHandle,
	type SessionOutcomeKind,
	type SessionProgressInput,
	type SessionProgressItem,
} from "../_shared/brain-worker-client.ts";
import { parseAcpAnchor } from "../_shared/cid.ts";
import type { PanelColorRole } from "../_shared/panel-theme.ts";
import type { SessionHeartbeat } from "./heartbeat.ts";

export { parseAcpAnchor, type SessionOutcomeKind };

const HEADER_READ_BYTES = 4096;
const TAIL_READ_BYTES = 262_144;
const MAX_CACHE_ENTRIES = 500;
const PATH_MEMO_TTL_MS = 10_000;

export type TaskStepStatus = "completed" | "in_progress" | "pending" | "failed" | "skipped";
export type SessionRunStatus = "working" | "planning" | "done" | "idle" | "aborted" | "stopped";

export interface TaskStepItem {
	index: number;
	text: string;
	status: TaskStepStatus;
}

export type SessionProgress = SessionProgressItem;

/** Map task progress counts and status to a semantic panel color role. */
export function resolveProgressPillRole(
	progress: Pick<SessionProgress, "status" | "doneCount" | "totalCount">,
): PanelColorRole {
	if (progress.status === "working" || progress.status === "planning") return "warning";
	if (
		progress.totalCount > 0 &&
		progress.doneCount === progress.totalCount &&
		progress.status !== "aborted" &&
		progress.status !== "stopped"
	) {
		return "success";
	}
	return "active";
}

export interface SessionTailMeta {
	cid: string | null;
	lastStopReason: string | null;
	storedCwd: string | null;
}

export interface OpenedSessionItem {
	kind: "opened";
	sessionFile: string;
	paneId: string;
	cwd: string;
	title: string;
	firstMessage: string;
	modifiedMs: number;
	isCurrent: boolean;
	isBusy: boolean;
	inPool: boolean;
	unreadDone: boolean;
	heartbeat: SessionHeartbeat;
	progress?: SessionProgress;
}

export interface ClosedSessionItem {
	kind: "closed";
	sessionFile: string;
	cwd: string;
	title: string;
	firstMessage: string;
	modifiedMs: number;
	messageCount: number;
	info: SessionInfo;
	progress?: SessionProgress;
}

export type CatalogSessionItem = OpenedSessionItem | ClosedSessionItem;

export interface PreviousFolderGroup {
	cwd: string;
	displayCwd: string;
	isCurrentCwd: boolean;
	maxModifiedMs: number;
	items: ClosedSessionItem[];
}

export interface SessionCatalog {
	opened: OpenedSessionItem[];
	previousGroups: PreviousFolderGroup[];
	archivedCount: number;
}

function setBounded<K, V>(map: Map<K, V>, key: K, value: V): void {
	if (map.has(key)) map.delete(key);
	else if (map.size >= MAX_CACHE_ENTRIES) {
		const oldest = map.keys().next().value;
		if (oldest !== undefined) map.delete(oldest);
	}
	map.set(key, value);
}

const realpathMemo = new Map<string, { at: number; value: string }>();

function memoRealpath(raw: string, fallbackResolve: boolean): string {
	const now = Date.now();
	const cached = realpathMemo.get(raw);
	if (cached && now - cached.at < PATH_MEMO_TTL_MS) {
		return cached.value;
	}
	let resolved: string;
	try {
		resolved = realpathSync(raw);
	} catch {
		resolved = fallbackResolve ? resolve(raw) : raw;
	}
	setBounded(realpathMemo, raw, { at: now, value: resolved });
	return resolved;
}

export function clearProgressPathCache(): void {
	realpathMemo.clear();
}

function statKey(filePath: string): string {
	try {
		const st = statSync(filePath);
		return `${st.mtimeMs}:${st.size}`;
	} catch {
		return "0:0";
	}
}

function safeMtimeMs(filePath: string): number | null {
	try {
		return statSync(filePath).mtimeMs;
	} catch {
		return null;
	}
}

export function normDir(p: string): string {
	return memoRealpath(p, false);
}

function readHeadSlice(filePath: string, size: number): string {
	const len = Math.min(size, HEADER_READ_BYTES);
	if (len <= 0) return "";
	const fd = openSync(filePath, "r");
	try {
		const buf = Buffer.alloc(len);
		const n = readSync(fd, buf, 0, len, 0);
		return buf.toString("utf8", 0, n);
	} finally {
		closeSync(fd);
	}
}

function readTailSlice(filePath: string, size: number): string {
	const start = Math.max(0, size - TAIL_READ_BYTES);
	const len = size - start;
	if (len <= 0) return "";
	const fd = openSync(filePath, "r");
	try {
		const buf = Buffer.alloc(len);
		const n = readSync(fd, buf, 0, len, start);
		const text = buf.toString("utf8", 0, n);
		if (start === 0) return text;
		const nl = text.indexOf("\n");
		return nl >= 0 ? text.slice(nl + 1) : text;
	} finally {
		closeSync(fd);
	}
}

export function readSessionHeaderCwd(sessionFile: string): string | null {
	if (!sessionFile || !existsSync(sessionFile)) return null;
	try {
		const st = statSync(sessionFile);
		const head = readHeadSlice(sessionFile, st.size);
		const firstLine = head.split("\n")[0]?.trim();
		if (!firstLine) return null;
		const parsed = JSON.parse(firstLine) as { type?: string; cwd?: unknown };
		if (parsed?.type === "session" && typeof parsed.cwd === "string" && parsed.cwd.trim()) {
			return parsed.cwd.trim();
		}
	} catch {}
	return null;
}

const tailMetaCache = new Map<string, { key: string; meta: SessionTailMeta }>();

/**
 * Extract the latest Antigravity conversation ID, stop reason, and header cwd
 * from the head/tail of a Pi `.jsonl` session file, cached by `mtimeMs:size`.
 */
export function extractSessionTailMeta(sessionFile: string): SessionTailMeta {
	if (!sessionFile || !existsSync(sessionFile)) {
		return { cid: null, lastStopReason: null, storedCwd: null };
	}
	const key = statKey(sessionFile);
	const cached = tailMetaCache.get(sessionFile);
	if (cached && cached.key === key) return cached.meta;

	let cid: string | null = null;
	let lastStopReason: string | null = null;
	let storedCwd: string | null = null;
	let sawNewerUserMessage = false;

	try {
		const st = statSync(sessionFile);
		const head = readHeadSlice(sessionFile, st.size);
		const firstLine = head.split("\n")[0]?.trim();
		if (firstLine) {
			try {
				const header = JSON.parse(firstLine) as { type?: string; cwd?: unknown };
				if (header?.type === "session" && typeof header.cwd === "string" && header.cwd.trim()) {
					storedCwd = header.cwd.trim();
				}
			} catch {}
		}

		const tail = st.size <= HEADER_READ_BYTES ? head : readTailSlice(sessionFile, st.size);
		const lines = tail.split("\n");
		for (let i = lines.length - 1; i >= 0; i--) {
			const raw = lines[i]?.trim();
			if (!raw) continue;
			let entry: {
				type?: unknown;
				message?: { role?: unknown; stopReason?: unknown; provider?: unknown; responseId?: unknown };
			};
			try {
				entry = JSON.parse(raw) as typeof entry;
			} catch {
				continue;
			}
			if (entry?.type !== "message") continue;
			const msg = entry.message;
			if (msg?.role === "user" && lastStopReason === null) {
				sawNewerUserMessage = true;
				continue;
			}
			if (msg?.role !== "assistant") continue;
			if (!sawNewerUserMessage && lastStopReason === null && typeof msg.stopReason === "string") {
				lastStopReason = msg.stopReason;
			}
			if (cid === null && (!msg.provider || msg.provider === "antigravity")) {
				cid = parseAcpAnchor(msg.responseId);
			}
			if (cid !== null && (lastStopReason !== null || sawNewerUserMessage)) break;
		}
	} catch {}

	const meta: SessionTailMeta = { cid, lastStopReason, storedCwd };
	setBounded(tailMetaCache, sessionFile, { key, meta });
	return meta;
}

export class SessionProgressCache {
	#cache = new Map<string, SessionProgress>();
	#workerHandle: BrainWorkerHandle | null = null;
	#acquireWorker: () => BrainWorkerHandle;
	#disposed = false;

	constructor(opts?: { acquireWorker?: () => BrainWorkerHandle }) {
		this.#acquireWorker = opts?.acquireWorker ?? acquireBrainWorker;
	}

	clear(): void {
		this.#cache.clear();
	}

	dispose(): void {
		this.#disposed = true;
		this.#cache.clear();
		if (this.#workerHandle) {
			this.#workerHandle.release();
			this.#workerHandle = null;
		}
	}

	#ensureWorker(): BrainWorkerHandle | null {
		if (this.#disposed) return null;
		if (!this.#workerHandle) {
			this.#workerHandle = this.#acquireWorker();
		}
		return this.#workerHandle;
	}

	async getBatch(
		items: readonly SessionProgressInput[],
		opts?: { nowMs?: number; appDataDirs?: string[]; home?: string },
	): Promise<Record<string, SessionProgress>> {
		if (this.#disposed || items.length === 0) return {};
		const worker = this.#ensureWorker();
		if (!worker) return {};
		try {
			const results = await worker.pollSessionsProgress({
				items,
				appDataDirs: opts?.appDataDirs,
				home: opts?.home ?? (process.env.HOME?.trim() || homedir()),
				nowMs: opts?.nowMs,
			});
			for (const [file, prog] of Object.entries(results)) {
				setBounded(this.#cache, file, prog);
			}
			return results;
		} catch {
			return {};
		}
	}

	async get(opts: {
		sessionFile: string;
		cwd: string;
		label?: string;
		modifiedMs?: number;
		isLive?: boolean;
		isBusy?: boolean;
		nowMs?: number;
		appDataDirs?: string[];
		home?: string;
	}): Promise<SessionProgress> {
		const results = await this.getBatch(
			[
				{
					sessionFile: opts.sessionFile,
					cwd: opts.cwd,
					label: opts.label,
					modifiedMs: opts.modifiedMs,
					isLive: opts.isLive,
					isBusy: opts.isBusy,
				},
			],
			{
				nowMs: opts.nowMs,
				appDataDirs: opts.appDataDirs,
				home: opts.home,
			},
		);
		const hit = results[opts.sessionFile] ?? this.#cache.get(opts.sessionFile);
		if (hit) return hit;
		return {
			cid: null,
			status: opts.isLive && opts.isBusy ? "planning" : "idle",
			goal: opts.label?.trim() || "",
			steps: [],
			stepsFromPrevTurn: false,
			doneCount: 0,
			totalCount: 0,
			activeStepText: "",
			pill: "",
			outcomeKind: "",
			outcomeLabel: "",
			outcomeSummary: "",
			topicsSummary: "",
			editedCount: 0,
			diagErrors: 0,
		};
	}
}

export function normalizeSessionPath(sessionFile: string): string {
	const trimmed = sessionFile.trim();
	if (!trimmed) return "";
	return memoRealpath(trimmed, true);
}

export function formatDisplayPath(cwd: string, homeDir = homedir()): string {
	if (!cwd) return "(unknown folder)";
	if (cwd === homeDir) return "~";
	if (homeDir && cwd.startsWith(`${homeDir}/`)) return `~${cwd.slice(homeDir.length)}`;
	return cwd;
}

function stripControlChars(raw: string): string {
	let out = "";
	for (let i = 0; i < raw.length; i++) {
		const code = raw.charCodeAt(i);
		out += code < 32 || code === 127 ? " " : raw[i];
	}
	return out.trim();
}

function matchesSearchQuery(item: CatalogSessionItem, query: string): boolean {
	const trimmed = query.trim().toLowerCase();
	if (!trimmed) return true;
	const tokens = trimmed.split(/\s+/).filter(Boolean);
	const haystack = [
		item.title,
		item.firstMessage,
		item.cwd,
		item.progress?.goal ?? "",
		item.progress?.activeStepText ?? "",
	]
		.join(" ")
		.toLowerCase();
	return tokens.every((token) => haystack.includes(token));
}

export function buildSessionCatalog(opts: {
	live: readonly SessionHeartbeat[];
	poolPanes: ReadonlySet<string>;
	currentPaneId: string;
	currentCwd: string;
	currentSessionFile?: string;
	savedSessions: readonly SessionInfo[];
	progressByFile?: ReadonlyMap<string, SessionProgress>;
	query?: string;
	homeDir?: string;
	fallbackModifiedMs?: number;
	archivedFiles?: ReadonlySet<string>;
	showArchived?: boolean;
}): SessionCatalog {
	const savedByPath = new Map<string, SessionInfo>();
	for (const info of opts.savedSessions) {
		savedByPath.set(info.path, info);
	}

	const archivedSet = opts.archivedFiles;
	const hasArchived = Boolean(archivedSet && archivedSet.size > 0);
	const isArchived = (filePath: string): boolean =>
		Boolean(
			hasArchived && archivedSet && (archivedSet.has(filePath) || archivedSet.has(normalizeSessionPath(filePath))),
		);

	const liveFiles = new Set<string>();
	const opened: OpenedSessionItem[] = [];

	for (const hb of opts.live) {
		liveFiles.add(hb.sessionFile);
		const normLive = normalizeSessionPath(hb.sessionFile);
		if (normLive) liveFiles.add(normLive);
		if (opts.showArchived) continue;
		const info = savedByPath.get(hb.sessionFile);
		const title = hb.label || info?.name || info?.firstMessage || "(empty session)";
		const modifiedMs = info?.modified?.getTime() ?? safeMtimeMs(hb.sessionFile) ?? opts.fallbackModifiedMs ?? 0;
		const isCurrent =
			hb.paneId === opts.currentPaneId ||
			(Boolean(opts.currentSessionFile) && hb.sessionFile === opts.currentSessionFile);
		const item: OpenedSessionItem = {
			kind: "opened",
			sessionFile: hb.sessionFile,
			paneId: hb.paneId,
			cwd: hb.cwd || info?.cwd || "",
			title: stripControlChars(title) || "(empty session)",
			firstMessage: info?.firstMessage ?? "",
			modifiedMs,
			isCurrent,
			isBusy: hb.busy,
			inPool: opts.poolPanes.has(hb.paneId),
			unreadDone: Boolean(hb.unreadDone && !hb.busy && !isCurrent),
			heartbeat: hb,
			progress: opts.progressByFile?.get(hb.sessionFile),
		};
		if (matchesSearchQuery(item, opts.query ?? "")) {
			opened.push(item);
		}
	}

	opened.sort((a, b) => {
		if (a.isCurrent !== b.isCurrent) return a.isCurrent ? -1 : 1;
		if (a.isBusy !== b.isBusy) return a.isBusy ? -1 : 1;
		if (a.modifiedMs !== b.modifiedMs) return b.modifiedMs - a.modifiedMs;
		return a.paneId.localeCompare(b.paneId);
	});

	let archivedCount = 0;
	const groupMap = new Map<string, { displayRoot: string; items: ClosedSessionItem[] }>();
	for (const info of opts.savedSessions) {
		if (liveFiles.has(info.path) || liveFiles.has(normalizeSessionPath(info.path))) continue;
		const archived = isArchived(info.path);
		if (archived) archivedCount += 1;
		if (opts.showArchived && !archived) continue;
		if (!opts.showArchived && archived) continue;
		const title = stripControlChars(info.name?.trim() || info.firstMessage || "(empty session)");
		const cwd = info.cwd || "";
		const groupKey = cwd ? normDir(cwd) : "";
		const item: ClosedSessionItem = {
			kind: "closed",
			sessionFile: info.path,
			cwd,
			title: title || "(empty session)",
			firstMessage: info.firstMessage ?? "",
			modifiedMs: info.modified.getTime(),
			messageCount: info.messageCount,
			info,
			progress: opts.progressByFile?.get(info.path),
		};
		if (!matchesSearchQuery(item, opts.query ?? "")) continue;
		const existing = groupMap.get(groupKey);
		if (existing) {
			existing.items.push(item);
		} else {
			groupMap.set(groupKey, { displayRoot: cwd, items: [item] });
		}
	}

	const previousGroups: PreviousFolderGroup[] = [];
	const currentNorm = opts.currentCwd ? normDir(opts.currentCwd) : "";
	for (const [groupKey, bucket] of groupMap.entries()) {
		bucket.items.sort((a, b) => b.modifiedMs - a.modifiedMs);
		const maxModifiedMs = bucket.items[0]?.modifiedMs ?? 0;
		const isCurrentCwd = Boolean(groupKey && currentNorm && groupKey === currentNorm);
		previousGroups.push({
			cwd: bucket.displayRoot,
			displayCwd: formatDisplayPath(bucket.displayRoot, opts.homeDir),
			isCurrentCwd,
			maxModifiedMs,
			items: bucket.items,
		});
	}

	previousGroups.sort((a, b) => {
		if (a.isCurrentCwd !== b.isCurrentCwd) return a.isCurrentCwd ? -1 : 1;
		return b.maxModifiedMs - a.maxModifiedMs;
	});

	return { opened, previousGroups, archivedCount };
}
