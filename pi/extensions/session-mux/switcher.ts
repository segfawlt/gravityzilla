import type { SessionInfo, Theme } from "@earendil-works/pi-coding-agent";
import {
	type Component,
	decodePrintableKey,
	isKeyRelease,
	matchesKey,
	type TUI,
	type TuiMouseEvent,
	type TuiMouseEventResult,
	truncateToWidth,
	visibleWidth,
	wrapTextWithAnsi,
} from "@earendil-works/pi-tui";
import { stripTerminalAnsi } from "../_shared/details-parser.ts";
import {
	type GeminiWebChatBridge,
	type GeminiWebChatSummary,
	getGeminiWebChatBridge,
} from "../_shared/gemini-web-bridge.ts";
import {
	createPanelTheme,
	type PanelColorRole,
	type PanelTheme,
	type PanelTintRole,
	SAFE_RESET,
} from "../_shared/panel-theme.ts";
import { VisualRangeSelection } from "../_shared/visual-select.ts";
import { deleteWordBackward } from "../_shared/word-edit.ts";
import { type DeleteSessionResult, normalizeSessionPath } from "./archive.ts";
import {
	detectProjectMarkers,
	discoverProjectFolders,
	expandUserPath,
	type FolderCandidate,
	filterAndAugmentFolders,
	isExistingDirectory,
	isHomeDir,
} from "./folders.ts";
import type { SessionHeartbeat } from "./heartbeat.ts";
import {
	buildSessionCatalog,
	type CatalogSessionItem,
	type ClosedSessionItem,
	formatDisplayPath,
	type OpenedSessionItem,
	resolveProgressPillRole,
	type SessionCatalog,
	type SessionProgress,
	type SessionProgressCache,
	type SessionRunStatus,
	type TaskStepItem,
} from "./progress.ts";

const SPINNER_FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

function sanitizeWebText(raw: string): string {
	return stripTerminalAnsi(raw)
		.replace(/[\r\n\t]+/g, " ")
		.replace(/\p{Cc}/gu, "");
}

function sanitizeWebChatSummary(item: GeminiWebChatSummary): GeminiWebChatSummary {
	return {
		...item,
		cid: sanitizeWebText(item.cid).trim(),
		title: sanitizeWebText(item.title),
		model: sanitizeWebText(item.model),
		source: sanitizeWebText(item.source),
	};
}

function sanitizeWebErrorsMap(raw: Record<string, string>): Record<string, string> {
	const out: Record<string, string> = {};
	for (const [k, v] of Object.entries(raw)) {
		const cleanKey = sanitizeWebText(k).trim();
		const cleanVal = sanitizeWebText(v).trim();
		if (cleanKey && cleanVal) out[cleanKey] = cleanVal;
	}
	return out;
}

function webChatTimestampMs(ts: number): number {
	return ts > 1e12 ? ts : ts * 1000;
}

function padExact(content: string, targetWidth: number): string {
	if (targetWidth <= 0) return "";
	const safe = truncateToWidth(content, targetWidth, "…").replaceAll("\x1b[0m", SAFE_RESET);
	const pad = Math.max(0, targetWidth - visibleWidth(safe));
	return `${safe}${" ".repeat(pad)}`;
}

function paintRow(content: string, width: number, pt: PanelTheme): string {
	const innerW = Math.max(1, width - 4);
	const truncated = truncateToWidth(content, innerW, "…");
	const pad = Math.max(0, innerW - visibleWidth(truncated));
	const border = pt.fg("border", "│");
	return pt.paintSurface("modal", `${border} ${truncated}${" ".repeat(pad)} ${border}`);
}

function formatRelativeAge(ms: number, nowMs = Date.now()): string {
	if (!ms || ms <= 0) return "";
	const diff = Math.max(0, nowMs - ms);
	const sec = Math.floor(diff / 1000);
	if (sec < 60) return "now";
	const min = Math.floor(sec / 60);
	if (min < 60) return `${min}m`;
	const hrs = Math.floor(min / 60);
	if (hrs < 24) return `${hrs}h`;
	const days = Math.floor(hrs / 24);
	if (days < 30) return `${days}d`;
	const months = Math.floor(days / 30);
	return `${months}mo`;
}

function decodedChar(data: string): string | undefined {
	return decodePrintableKey(data) ?? (data.length === 1 && data >= " " && data !== "\x7f" ? data : undefined);
}

type ListRow =
	| { kind: "header"; label: string; sectionIndex: number }
	| { kind: "session"; item: CatalogSessionItem; sectionIndex: number };

interface WebChatRestoreState {
	query: string;
	accountFilter: number | null;
	selectedCid?: string;
	items: GeminiWebChatSummary[];
	accounts: number[];
	fetchedAccounts: number[];
	errorsByAccount: Record<string, string>;
	fromCache: boolean;
	targetCwd: string;
}

type InputMode =
	| null
	| { kind: "rename"; target: CatalogSessionItem; draft: string }
	| { kind: "confirm-action"; action: "delete" | "close" | "archive"; targets: CatalogSessionItem[] }
	| {
			kind: "pick-folder";
			query: string;
			searchMode: boolean;
			selectedIndex: number;
			scrollOffset: number;
			candidates: FolderCandidate[];
			filtered: FolderCandidate[];
			returnToWebChat?: WebChatRestoreState;
	  }
	| {
			kind: "web-chats";
			query: string;
			searchMode: boolean;
			selectedIndex: number;
			scrollOffset: number;
			accountFilter: number | null;
			accounts: number[];
			fetchedAccounts: Set<number>;
			targetCwd: string;
			loading: boolean;
			error: string | null;
			errorsByAccount: Record<string, string>;
			fromCache: boolean;
			items: GeminiWebChatSummary[];
			filtered: GeminiWebChatSummary[];
	  };

export type SwitcherAction =
	| { kind: "select"; item: CatalogSessionItem }
	| { kind: "new-in-dir"; cwd: string }
	| {
			kind: "open-web-chat";
			cid: string;
			account: number;
			targetCwd: string;
			title?: string;
			materializedSessionFile?: string;
	  }
	| { kind: "current-session-op"; op: "close" | "archive" | "delete"; item: OpenedSessionItem }
	| { kind: "cancel" };

export interface SessionMuxPickerOptions {
	tui: TUI;
	getTheme: () => Theme | undefined;
	currentPaneId: string;
	currentCwd: string;
	currentSessionFile?: string;
	inTmux: boolean;
	progressCache: SessionProgressCache;
	loadLive: () => { live: SessionHeartbeat[]; poolPanes: Set<string> };
	loadSavedSessions: () => Promise<SessionInfo[]>;
	loadArchivedFiles?: () => ReadonlySet<string>;
	initialSavedSessions?: SessionInfo[];
	initialArchivedFiles?: ReadonlySet<string>;
	initialMode?: "sessions" | "pick-folder" | "web-chats";
	webChatBridge?: GeminiWebChatBridge | null;
	projectRoots?: readonly string[];
	onRename: (item: CatalogSessionItem, nextName: string) => Promise<void> | void;
	onArchiveChange?: (archivedFiles: ReadonlySet<string>) => Promise<void> | void;
	onCloseSession?: (
		item: OpenedSessionItem,
		opts?: { forArchive?: boolean },
	) => Promise<{ ok: boolean; error?: string }> | { ok: boolean; error?: string };
	onDeleteSession?: (
		item: CatalogSessionItem,
		otherSessionFiles: readonly string[],
	) => Promise<DeleteSessionResult> | DeleteSessionResult;
	onDone: (action: SwitcherAction) => void;
	appDataDirs?: string[];
	homeDir?: string;
	disableTimers?: boolean;
}

export class SessionMuxPicker implements Component {
	#tui: TUI;
	#getTheme: () => Theme | undefined;
	#currentPaneId: string;
	#currentCwd: string;
	#currentSessionFile?: string;
	#inTmux: boolean;
	#progressCache: SessionProgressCache;
	#loadLive: () => { live: SessionHeartbeat[]; poolPanes: Set<string> };
	#loadSavedSessions: () => Promise<SessionInfo[]>;
	#loadArchivedFiles?: () => ReadonlySet<string>;
	#onRename: (item: CatalogSessionItem, nextName: string) => Promise<void> | void;
	#onArchiveChange?: (archivedFiles: ReadonlySet<string>) => Promise<void> | void;
	#onCloseSession?: (
		item: OpenedSessionItem,
		opts?: { forArchive?: boolean },
	) => Promise<{ ok: boolean; error?: string }> | { ok: boolean; error?: string };
	#onDeleteSession?: (
		item: CatalogSessionItem,
		otherSessionFiles: readonly string[],
	) => Promise<DeleteSessionResult> | DeleteSessionResult;
	#onDone: (action: SwitcherAction) => void;
	#appDataDirs?: string[];
	#homeDir?: string;
	#projectRoots?: readonly string[];
	#startedInFolderMode = false;
	#startedInWebChatsMode = false;
	#webChatBridge: GeminiWebChatBridge | null;
	#webChatsAbort: AbortController | null = null;
	#webChatsReqSeq = 0;

	#live: SessionHeartbeat[] = [];
	#poolPanes = new Set<string>();
	#savedSessions: SessionInfo[] = [];
	#archivedFiles = new Set<string>();
	#showArchived = false;
	#loadingSaved = true;
	#savedLoadPromise: Promise<void> | null = null;
	#savedReloadInFlight = false;
	#pendingSavedReload = false;
	#renameSeq = 0;
	#archiveWriteCount = 0;
	#cancelled = false;
	#deletedSessionKeys = new Set<string>();
	#deleteInFlight = false;
	#deletingFiles = new Set<string>();
	#progressByFile = new Map<string, SessionProgress>();
	#catalog: SessionCatalog = { opened: [], previousGroups: [], archivedCount: 0 };
	#rows: ListRow[] = [];
	#selectedRowIndex = -1;
	#scrollOffset = 0;
	#query = "";
	#searchMode = false;
	#visual = new VisualRangeSelection();
	#inputMode: InputMode = null;
	#notice: string | null = null;
	#spinnerFrame = 0;
	#disposed = false;
	#disableTimers = false;
	#refreshInFlight = false;
	#refreshTimer: ReturnType<typeof setInterval> | undefined;
	#spinnerTimer: ReturnType<typeof setInterval> | undefined;
	#rowHitMap = new Map<number, number>();
	#folderRowHitMap = new Map<number, number>();
	#webChatRowHitMap = new Map<number, number>();
	#listPaneMaxX = Number.POSITIVE_INFINITY;
	#lastClick: { rowIndex: number; at: number } | null = null;
	#lastFolderClick: { idx: number; at: number } | null = null;
	#lastWebChatClick: { idx: number; at: number } | null = null;
	#openedAtMs = Date.now();
	#stateVersion = 0;
	#cachedKey = "";
	#cachedSpinnerFrame = -1;
	#cachedLines: string[] | null = null;
	#cachedBusyRows: Array<{ lineIndex: number; renderLine: (spinner: string) => string }> = [];
	#lastLiveSig = "";

	constructor(opts: SessionMuxPickerOptions) {
		this.#tui = opts.tui;
		this.#getTheme = opts.getTheme;
		this.#currentPaneId = opts.currentPaneId;
		this.#currentCwd = opts.currentCwd;
		this.#currentSessionFile = opts.currentSessionFile;
		this.#inTmux = opts.inTmux;
		this.#progressCache = opts.progressCache;
		this.#loadLive = opts.loadLive;
		this.#loadSavedSessions = opts.loadSavedSessions;
		this.#loadArchivedFiles = opts.loadArchivedFiles;
		this.#onRename = opts.onRename;
		this.#onArchiveChange = opts.onArchiveChange;
		this.#onCloseSession = opts.onCloseSession;
		this.#onDeleteSession = opts.onDeleteSession;
		this.#onDone = opts.onDone;
		if (opts.initialArchivedFiles) {
			for (const filePath of opts.initialArchivedFiles) {
				const normalized = normalizeSessionPath(filePath);
				if (normalized) this.#archivedFiles.add(normalized);
			}
		}
		this.#appDataDirs = opts.appDataDirs;
		this.#homeDir = opts.homeDir;
		this.#projectRoots = opts.projectRoots;
		this.#startedInFolderMode = opts.initialMode === "pick-folder";
		this.#startedInWebChatsMode = opts.initialMode === "web-chats";
		this.#webChatBridge = opts.webChatBridge !== undefined ? opts.webChatBridge : getGeminiWebChatBridge();

		const snap = this.#loadLive();
		this.#live = snap.live;
		this.#poolPanes = snap.poolPanes;
		this.#lastLiveSig = this.#computeLiveSig(snap.live, snap.poolPanes);
		if (opts.initialSavedSessions) {
			this.#savedSessions = opts.initialSavedSessions;
			this.#loadingSaved = false;
		}

		this.#rebuildRows();
		if (this.#startedInFolderMode) {
			this.#enterFolderPicker();
		} else if (this.#startedInWebChatsMode) {
			this.#enterWebChatsPicker();
		}
		void this.#initializeAsync().catch(() => {});

		this.#disableTimers = Boolean(opts.disableTimers);
		if (!this.#disableTimers) {
			this.#refreshTimer = setInterval(() => {
				if (this.#disposed) return;
				this.#refreshLiveOnly();
			}, 1000);
			if (typeof this.#refreshTimer.unref === "function") this.#refreshTimer.unref();
		}
		this.#syncSpinnerTimer();
	}

	get hasSpinnerTimer(): boolean {
		return Boolean(this.#spinnerTimer);
	}

	#stopSpinnerTimer(): void {
		if (this.#spinnerTimer) {
			clearInterval(this.#spinnerTimer);
			this.#spinnerTimer = undefined;
		}
	}

	#syncSpinnerTimer(): void {
		if (this.#disableTimers || this.#disposed || !this.#live.some((hb) => hb.busy)) {
			this.#stopSpinnerTimer();
			return;
		}
		if (this.#spinnerTimer) return;
		this.#spinnerTimer = setInterval(() => {
			if (this.#disposed || !this.#live.some((hb) => hb.busy)) {
				this.#stopSpinnerTimer();
				return;
			}
			this.#spinnerFrame = (this.#spinnerFrame + 1) % SPINNER_FRAMES.length;
			this.#tui.requestRender();
		}, 110);
		if (typeof this.#spinnerTimer.unref === "function") this.#spinnerTimer.unref();
	}

	#markDirtyAndRender(): void {
		this.#stateVersion += 1;
		this.#tui.requestRender();
	}

	async #initializeAsync(): Promise<void> {
		this.#refreshInFlight = true;
		try {
			if (this.#loadingSaved) {
				const loadTask = (async () => {
					try {
						const loaded = await this.#loadSavedSessions();
						this.#savedSessions = loaded.filter((s) => !this.#deletedSessionKeys.has(this.#sessionKey(s.path)));
					} catch {
						this.#savedSessions = [];
					} finally {
						this.#loadingSaved = false;
						this.#stateVersion += 1;
					}
				})();
				this.#savedLoadPromise = loadTask;
				try {
					await loadTask;
				} finally {
					if (this.#savedLoadPromise === loadTask) {
						this.#savedLoadPromise = null;
					}
				}
				if (this.#disposed) return;
				this.#rebuildRows(this.selectedItem?.sessionFile);
				if (this.#inputMode?.kind === "pick-folder") {
					this.#enterFolderPicker(
						this.#inputMode.query,
						this.#inputMode.filtered[this.#inputMode.selectedIndex]?.cwd,
						this.#inputMode.searchMode,
						this.#inputMode.returnToWebChat,
					);
				}
			}
			await this.#refreshOpenedAndVisibleProgress();
			if (!this.#disposed) this.#markDirtyAndRender();
		} finally {
			this.#refreshInFlight = false;
		}
	}

	async refreshProgressForTesting(): Promise<void> {
		await this.#refreshOpenedAndVisibleProgress();
	}

	cancel(): void {
		if (!this.#disposed && !this.#cancelled) {
			this.#cancelled = true;
			this.#abortWebChatsFetch();
			this.#onDone({ kind: "cancel" });
		}
	}

	refreshFromExternal(): void {
		if (this.#disposed) return;
		this.#refreshLiveOnly();
	}

	#computeLiveSig(live: readonly SessionHeartbeat[], poolPanes: ReadonlySet<string>): string {
		return `${[...poolPanes].sort().join(",")}::${live
			.map((hb) => `${hb.paneId}:${hb.sessionFile}:${hb.busy ? 1 : 0}:${hb.unreadDone ? 1 : 0}:${hb.label ?? ""}`)
			.join("|")}`;
	}

	#syncExternalArchivedFiles(): boolean {
		if (!this.#loadArchivedFiles || this.#deleteInFlight || this.#archiveWriteCount > 0) return false;
		let loaded: ReadonlySet<string>;
		try {
			loaded = this.#loadArchivedFiles();
		} catch {
			return false;
		}
		const nextArchived = new Set<string>();
		for (const filePath of loaded) {
			const normalized = normalizeSessionPath(filePath);
			if (normalized) nextArchived.add(normalized);
		}
		if (nextArchived.size === this.#archivedFiles.size) {
			let same = true;
			for (const entry of nextArchived) {
				if (!this.#archivedFiles.has(entry)) {
					same = false;
					break;
				}
			}
			if (same) return false;
		}
		this.#archivedFiles = nextArchived;
		return true;
	}

	#reloadSavedSessionsAsync(): void {
		if (this.#loadingSaved || this.#deleteInFlight || this.#disposed) return;
		if (this.#savedReloadInFlight) {
			this.#pendingSavedReload = true;
			return;
		}
		const seq = this.#renameSeq;
		this.#savedReloadInFlight = true;
		void this.#loadSavedSessions()
			.then((loaded) => {
				if (this.#disposed || this.#deleteInFlight) return;
				if (seq !== this.#renameSeq) {
					this.#pendingSavedReload = true;
					return;
				}
				this.#savedSessions = loaded.filter((s) => !this.#deletedSessionKeys.has(this.#sessionKey(s.path)));
				this.#rebuildRows(this.selectedItem?.sessionFile);
				this.#markDirtyAndRender();
			})
			.catch(() => {})
			.finally(() => {
				this.#savedReloadInFlight = false;
				if (!this.#disposed && !this.#deleteInFlight && this.#pendingSavedReload) {
					this.#pendingSavedReload = false;
					this.#reloadSavedSessionsAsync();
				}
			});
	}

	#refreshLiveOnly(): void {
		const snap = this.#loadLive();
		const nextSig = this.#computeLiveSig(snap.live, snap.poolPanes);
		const liveChanged = nextSig !== this.#lastLiveSig;
		this.#lastLiveSig = nextSig;
		this.#live = snap.live;
		this.#poolPanes = snap.poolPanes;
		this.#syncSpinnerTimer();
		const archiveChanged = this.#syncExternalArchivedFiles();
		if (liveChanged || archiveChanged) {
			this.#rebuildRows(this.selectedItem?.sessionFile);
		}
		if (liveChanged) {
			this.#reloadSavedSessionsAsync();
		}
		if (this.#refreshInFlight) {
			if (liveChanged || archiveChanged) this.#markDirtyAndRender();
			return;
		}
		this.#refreshInFlight = true;
		void this.#refreshOpenedAndVisibleProgress()
			.then((progressChanged) => {
				if (!this.#disposed && (liveChanged || archiveChanged || progressChanged)) this.#markDirtyAndRender();
			})
			.catch(() => {})
			.finally(() => {
				this.#refreshInFlight = false;
			});
	}

	async #refreshOpenedAndVisibleProgress(): Promise<boolean> {
		const targets: CatalogSessionItem[] = [...this.#catalog.opened];
		const selected = this.selectedItem;
		if (selected && selected.kind === "closed") {
			targets.push(selected);
		}
		let warmed = 0;
		for (const group of this.#catalog.previousGroups) {
			for (const item of group.items) {
				if (warmed >= 15) break;
				if (!this.#progressByFile.has(item.sessionFile)) {
					targets.push(item);
				}
				warmed++;
			}
			if (warmed >= 15) break;
		}
		if (targets.length === 0) return false;

		const results = await this.#progressCache.getBatch(
			targets.map((item) => ({
				sessionFile: item.sessionFile,
				cwd: item.cwd,
				label: item.title,
				modifiedMs: item.modifiedMs,
				isLive: item.kind === "opened" && item.heartbeat.pid > 0,
				isBusy: item.kind === "opened" ? item.isBusy : false,
			})),
			{
				appDataDirs: this.#appDataDirs,
				home: this.#homeDir,
			},
		);

		let changed = false;
		for (const item of targets) {
			const prog = results[item.sessionFile];
			if (!prog) continue;
			const prev = this.#progressByFile.get(item.sessionFile);
			if (
				!prev ||
				prev.pill !== prog.pill ||
				prev.status !== prog.status ||
				prev.goal !== prog.goal ||
				prev.activeStepText !== prog.activeStepText ||
				prev.doneCount !== prog.doneCount ||
				prev.totalCount !== prog.totalCount ||
				prev.stepsFromPrevTurn !== prog.stepsFromPrevTurn ||
				prev.steps.length !== prog.steps.length ||
				prev.steps.some((s, idx) => s.status !== prog.steps[idx]?.status || s.text !== prog.steps[idx]?.text)
			) {
				changed = true;
			}
			this.#progressByFile.set(item.sessionFile, prog);
		}
		if (this.#disposed) return false;
		if (changed) {
			this.#rebuildRows(this.selectedItem?.sessionFile);
		}
		return changed;
	}

	get selectedItem(): CatalogSessionItem | undefined {
		const row = this.#rows[this.#selectedRowIndex];
		return row?.kind === "session" ? row.item : undefined;
	}

	get query(): string {
		return this.#query;
	}

	get searchMode(): boolean {
		return this.#inputMode?.kind === "pick-folder" ? this.#inputMode.searchMode : this.#searchMode;
	}

	get showArchived(): boolean {
		return this.#showArchived;
	}

	get visualActive(): boolean {
		return this.#visual.active;
	}

	get archivedFiles(): ReadonlySet<string> {
		return this.#archivedFiles;
	}

	#sameSessionFile(a: string, b: string, normB?: string): boolean {
		if (a === b) return true;
		const resolvedB = normB ?? normalizeSessionPath(b);
		return Boolean(resolvedB && normalizeSessionPath(a) === resolvedB);
	}

	#isArchivedPath(filePath: string): boolean {
		return this.#archivedFiles.has(filePath) || this.#archivedFiles.has(normalizeSessionPath(filePath));
	}

	#isDeletingPath(filePath: string): boolean {
		return this.#deletingFiles.has(filePath) || this.#deletingFiles.has(normalizeSessionPath(filePath));
	}

	#rollbackArchiveError(prevSnapshot: ReadonlySet<string> | undefined, err: unknown): void {
		if (prevSnapshot) {
			this.#archivedFiles = new Set(prevSnapshot);
		}
		if (this.#disposed) return;
		this.#notice = `Archive save failed: ${err instanceof Error ? err.message : String(err)}`;
		this.#rebuildRows(this.selectedItem?.sessionFile);
		this.#markDirtyAndRender();
	}

	#persistArchive(prevSnapshot?: ReadonlySet<string>): { ok: boolean; promise?: Promise<boolean> } {
		try {
			const maybePromise = this.#onArchiveChange?.(new Set(this.#archivedFiles));
			if (maybePromise && typeof (maybePromise as Promise<void>).then === "function") {
				this.#archiveWriteCount += 1;
				const promise = Promise.resolve(maybePromise)
					.then(
						() => true,
						(err) => {
							this.#rollbackArchiveError(prevSnapshot, err);
							return false;
						},
					)
					.finally(() => {
						this.#archiveWriteCount = Math.max(0, this.#archiveWriteCount - 1);
					});
				return { ok: true, promise };
			}
			return { ok: true };
		} catch (err) {
			this.#rollbackArchiveError(prevSnapshot, err);
			return { ok: false };
		}
	}

	#unarchivePath(filePath: string, preNormalized?: string): boolean {
		const normalized = preNormalized ?? normalizeSessionPath(filePath);
		const prev = new Set(this.#archivedFiles);
		const removedRaw = this.#archivedFiles.delete(filePath);
		const removedNorm = normalized ? this.#archivedFiles.delete(normalized) : false;
		if (removedRaw || removedNorm) {
			this.#persistArchive(prev);
			return true;
		}
		return false;
	}

	#neighborSessionFile(excludeFile: string): string | undefined {
		const normExclude = normalizeSessionPath(excludeFile);
		const sessionFiles: string[] = [];
		for (const row of this.#rows) {
			if (row.kind === "session") sessionFiles.push(row.item.sessionFile);
		}
		const idx = sessionFiles.findIndex((f) => this.#sameSessionFile(f, excludeFile, normExclude));
		if (idx < 0) return undefined;
		return sessionFiles[idx + 1] ?? sessionFiles[idx - 1];
	}

	#sessionKey(filePath: string): string {
		return normalizeSessionPath(filePath) || filePath;
	}

	#getSessionRows(): Array<{ rowIndex: number; item: CatalogSessionItem }> {
		const out: Array<{ rowIndex: number; item: CatalogSessionItem }> = [];
		for (let i = 0; i < this.#rows.length; i++) {
			const row = this.#rows[i];
			if (row?.kind === "session") out.push({ rowIndex: i, item: row.item });
		}
		return out;
	}

	#getVisualTargets(): CatalogSessionItem[] {
		if (!this.#visual.active) {
			return this.selectedItem ? [this.selectedItem] : [];
		}
		const sessionRows = this.#getSessionRows();
		const cursorPos = sessionRows.findIndex((r) => r.rowIndex === this.#selectedRowIndex);
		if (cursorPos < 0) return [];
		return this.#visual.resolveItems(
			sessionRows.map((r) => r.item),
			(it) => this.#sessionKey(it.sessionFile),
			cursorPos,
		);
	}

	#getVisualRowIndices(): Set<number> {
		if (!this.#visual.active) return new Set();
		const sessionRows = this.#getSessionRows();
		const cursorPos = sessionRows.findIndex((r) => r.rowIndex === this.#selectedRowIndex);
		if (cursorPos < 0) return new Set();
		const posSet = this.#visual.resolveIndices(
			sessionRows.map((r) => this.#sessionKey(r.item.sessionFile)),
			cursorPos,
		);
		const rowSet = new Set<number>();
		for (const pos of posSet) {
			const entry = sessionRows[pos];
			if (entry) rowSet.add(entry.rowIndex);
		}
		return rowSet;
	}

	#neighborOutsideKeys(excludeKeys: ReadonlySet<string>): string | undefined {
		const sessionRows = this.#getSessionRows();
		let firstExcludedPos = -1;
		let lastExcludedPos = -1;
		for (let i = 0; i < sessionRows.length; i++) {
			const item = sessionRows[i]?.item;
			if (!item) continue;
			if (excludeKeys.has(this.#sessionKey(item.sessionFile))) {
				if (firstExcludedPos < 0) firstExcludedPos = i;
				lastExcludedPos = i;
			}
		}
		if (lastExcludedPos >= 0) {
			for (let i = lastExcludedPos + 1; i < sessionRows.length; i++) {
				const item = sessionRows[i]?.item;
				if (item && !excludeKeys.has(this.#sessionKey(item.sessionFile))) return item.sessionFile;
			}
		}
		if (firstExcludedPos > 0) {
			for (let i = firstExcludedPos - 1; i >= 0; i--) {
				const item = sessionRows[i]?.item;
				if (item && !excludeKeys.has(this.#sessionKey(item.sessionFile))) return item.sessionFile;
			}
		}
		return undefined;
	}

	#jumpSessionEdge(edge: "top" | "bottom"): void {
		const sessionRows = this.#getSessionRows();
		if (sessionRows.length === 0) return;
		const target = edge === "top" ? sessionRows[0] : sessionRows[sessionRows.length - 1];
		if (target) this.#selectedRowIndex = target.rowIndex;
		this.#notice = null;
		this.#ensureHighlightedProgress();
		this.#stateVersion += 1;
		this.#tui.requestRender();
	}

	#selectItem(item: CatalogSessionItem): void {
		if (this.#isDeletingPath(item.sessionFile)) {
			this.#notice = "Delete already in progress";
			this.#tui.requestRender();
			return;
		}
		if (this.#isArchivedPath(item.sessionFile)) {
			this.#unarchivePath(item.sessionFile);
		}
		this.#onDone({ kind: "select", item });
	}

	#toOpenedItem(target: CatalogSessionItem, hb: SessionHeartbeat): OpenedSessionItem {
		const isCurrent =
			hb.paneId === this.#currentPaneId ||
			(Boolean(this.#currentSessionFile) && this.#sameSessionFile(this.#currentSessionFile ?? "", hb.sessionFile));
		const unreadDone = Boolean(hb.unreadDone && !hb.busy && !isCurrent);
		if (target.kind === "opened") {
			return {
				...target,
				paneId: hb.paneId,
				cwd: hb.cwd || target.cwd,
				isCurrent,
				isBusy: hb.busy,
				inPool: this.#poolPanes.has(hb.paneId),
				unreadDone,
				heartbeat: hb,
			};
		}
		return {
			kind: "opened",
			sessionFile: target.sessionFile,
			paneId: hb.paneId,
			cwd: hb.cwd || target.cwd,
			title: hb.label || target.title,
			firstMessage: target.firstMessage,
			modifiedMs: target.modifiedMs,
			isCurrent,
			isBusy: hb.busy,
			inPool: this.#poolPanes.has(hb.paneId),
			unreadDone,
			heartbeat: hb,
			progress: target.progress,
		};
	}

	#applyClosedArchiveBatch(targets: readonly ClosedSessionItem[], nextFocus?: string): void {
		const first = targets[0];
		if (!first) return;
		const resolvedFocus = nextFocus ?? this.#neighborSessionFile(first.sessionFile);
		const wasShowArchived = this.#showArchived;
		const prevArchived = new Set(this.#archivedFiles);
		for (const item of targets) {
			const norm = normalizeSessionPath(item.sessionFile);
			if (wasShowArchived) {
				this.#archivedFiles.delete(item.sessionFile);
				if (norm) this.#archivedFiles.delete(norm);
			} else if (norm) {
				this.#archivedFiles.add(norm);
			}
		}
		const finishSuccess = () => {
			if (this.#disposed) return;
			if (targets.length === 1) {
				this.#notice = wasShowArchived ? `Unarchived "${first.title}"` : `Archived "${first.title}" (A to view)`;
			} else {
				this.#notice = wasShowArchived
					? `Unarchived ${targets.length} sessions`
					: `Archived ${targets.length} sessions (A to view)`;
			}
			this.#rebuildRows(resolvedFocus);
			this.#ensureHighlightedProgress();
			this.#markDirtyAndRender();
		};
		const persistRes = this.#persistArchive(prevArchived);
		if (!persistRes.ok) return;
		if (persistRes.promise) {
			void persistRes.promise.then((saved) => {
				if (saved) finishSuccess();
			});
			return;
		}
		finishSuccess();
	}

	#archiveClosedItem(item: ClosedSessionItem): void {
		this.#applyClosedArchiveBatch([item]);
	}

	#dispatchSingleClose(item: CatalogSessionItem): void {
		if (item.kind === "closed") {
			this.#notice = "Session is already closed";
			this.#tui.requestRender();
			return;
		}
		if (item.isBusy) {
			this.#notice = null;
			this.#inputMode = { kind: "confirm-action", action: "close", targets: [item] };
			this.#tui.requestRender();
			return;
		}
		if (item.isCurrent) {
			this.#onDone({ kind: "current-session-op", op: "close", item });
			return;
		}
		this.#closeOrArchiveBackground(item, "close");
	}

	#closeOrArchiveBackground(item: OpenedSessionItem, op: "close" | "archive"): void {
		const closeSession = this.#onCloseSession;
		if (!closeSession) {
			this.#notice = "Close is not available";
			this.#markDirtyAndRender();
			return;
		}
		const normTarget = normalizeSessionPath(item.sessionFile);
		const preNextFocus = this.#neighborSessionFile(item.sessionFile);
		const prevArchived = op === "archive" ? new Set(this.#archivedFiles) : undefined;
		this.#deleteInFlight = true;
		this.#deletingFiles.add(item.sessionFile);
		if (normTarget) this.#deletingFiles.add(normTarget);
		this.#notice = op === "archive" ? `Closing & archiving "${item.title}"…` : `Closing "${item.title}"…`;
		this.#markDirtyAndRender();

		void (async () => {
			try {
				if (op === "archive") {
					if (normTarget) this.#archivedFiles.add(normTarget);
					const persistRes = this.#persistArchive(prevArchived);
					if (!persistRes.ok) return;
					if (persistRes.promise) {
						const saved = await persistRes.promise;
						if (!saved) return;
					}
				}

				const res = await closeSession(item, op === "archive" ? { forArchive: true } : undefined);
				if (!res.ok) {
					if (op === "archive" && prevArchived) {
						this.#archivedFiles = new Set(prevArchived);
						this.#persistArchive();
					}
					if (!this.#disposed) {
						this.#notice = `Close failed: ${res.error || "unknown error"}`;
						this.#markDirtyAndRender();
					}
					return;
				}
				this.#live = this.#live.filter(
					(hb) => !this.#sameSessionFile(hb.sessionFile, item.sessionFile, normTarget),
				);
				if (this.#disposed) return;
				if (op === "archive") {
					this.#notice = `Archived "${item.title}" (A to view)`;
				} else {
					const hasSaved = this.#savedSessions.some((s) =>
						this.#sameSessionFile(s.path, item.sessionFile, normTarget),
					);
					if (!hasSaved) {
						try {
							this.#savedSessions = await this.#loadSavedSessions();
						} catch {}
					}
					if (this.#disposed) return;
					this.#notice = `Closed "${item.title}"`;
				}
				const preferredFocus = op === "archive" ? preNextFocus : item.sessionFile;
				this.#rebuildRows(preferredFocus);
				this.#ensureHighlightedProgress();
				this.#markDirtyAndRender();
			} catch (err) {
				if (op === "archive" && prevArchived) {
					this.#archivedFiles = new Set(prevArchived);
					this.#persistArchive();
				}
				if (this.#disposed) return;
				this.#notice = `Close failed: ${err instanceof Error ? err.message : String(err)}`;
				this.#markDirtyAndRender();
			} finally {
				this.#deletingFiles.delete(item.sessionFile);
				if (normTarget) this.#deletingFiles.delete(normTarget);
				this.#deleteInFlight = false;
			}
		})();
	}

	#executeDelete(target: CatalogSessionItem): void {
		const deleteSession = this.#onDeleteSession;
		if (!deleteSession) {
			this.#notice = "Delete is not available";
			this.#markDirtyAndRender();
			return;
		}
		const normTarget = normalizeSessionPath(target.sessionFile);
		const preNextFocus = this.#neighborSessionFile(target.sessionFile);
		this.#deleteInFlight = true;
		this.#deletingFiles.add(target.sessionFile);
		if (normTarget) this.#deletingFiles.add(normTarget);
		this.#notice = target.kind === "opened" ? `Closing & deleting "${target.title}"…` : `Deleting "${target.title}"…`;
		this.#markDirtyAndRender();
		void (async () => {
			try {
				if (this.#loadingSaved && this.#savedLoadPromise) {
					await this.#savedLoadPromise;
				}
				const otherFiles = [...this.#savedSessions.map((s) => s.path), ...this.#live.map((hb) => hb.sessionFile)];
				const res = await deleteSession(target, otherFiles);
				if (!res.ok) {
					if (!this.#disposed) {
						this.#notice = `Delete failed: ${res.error || "unknown error"}`;
						this.#markDirtyAndRender();
					}
					return;
				}
				this.#deletedSessionKeys.add(this.#sessionKey(target.sessionFile));
				this.#unarchivePath(target.sessionFile, normTarget);
				if (this.#disposed) return;
				const curSelected = this.selectedItem?.sessionFile;
				const stillViewingDeleted =
					Boolean(curSelected) && this.#sameSessionFile(curSelected ?? "", target.sessionFile, normTarget);
				const preferredFocus = stillViewingDeleted
					? (this.#neighborSessionFile(target.sessionFile) ?? preNextFocus)
					: curSelected;
				this.#live = this.#live.filter(
					(hb) => !this.#sameSessionFile(hb.sessionFile, target.sessionFile, normTarget),
				);
				this.#savedSessions = this.#savedSessions.filter(
					(s) => !this.#sameSessionFile(s.path, target.sessionFile, normTarget),
				);
				for (const key of [...this.#progressByFile.keys()]) {
					if (this.#sameSessionFile(key, target.sessionFile, normTarget)) {
						this.#progressByFile.delete(key);
					}
				}
				if (res.agyStatus === "deleted") {
					this.#notice = `Deleted "${target.title}" (+ agy)`;
				} else if (res.agyStatus === "skipped-shared") {
					this.#notice = `Deleted "${target.title}" (kept shared agy chat)`;
				} else if (res.agyStatus === "failed") {
					this.#notice = `Deleted "${target.title}" (agy clean failed: ${res.agyError || "error"})`;
				} else {
					this.#notice = `Deleted "${target.title}"`;
				}
				this.#rebuildRows(preferredFocus);
				this.#ensureHighlightedProgress();
				this.#markDirtyAndRender();
			} catch (err) {
				if (this.#disposed) return;
				this.#notice = `Delete failed: ${err instanceof Error ? err.message : String(err)}`;
				this.#markDirtyAndRender();
			} finally {
				this.#deletingFiles.delete(target.sessionFile);
				if (normTarget) this.#deletingFiles.delete(normTarget);
				this.#deleteInFlight = false;
			}
		})();
	}

	#executeBulkAction(action: "delete" | "close" | "archive", targets: CatalogSessionItem[]): void {
		const liveSnap = this.#loadLive();
		this.#live = liveSnap.live;
		this.#poolPanes = liveSnap.poolPanes;

		const resolved = targets.map((item) => {
			const norm = normalizeSessionPath(item.sessionFile);
			const liveMatch = this.#live.find((hb) => this.#sameSessionFile(hb.sessionFile, item.sessionFile, norm));
			const effectiveOpened = liveMatch ? this.#toOpenedItem(item, liveMatch) : undefined;
			return { item, norm, effectiveOpened };
		});

		const currentEntry = resolved.find((r) => r.effectiveOpened?.isCurrent);
		const nonCurrent = resolved.filter((r) => !r.effectiveOpened?.isCurrent);

		if (nonCurrent.length === 0 && currentEntry?.effectiveOpened) {
			this.#onDone({ kind: "current-session-op", op: action, item: currentEntry.effectiveOpened });
			return;
		}

		const wasShowArchived = this.#showArchived;
		const excludeKeys = new Set(resolved.map((r) => r.norm || r.item.sessionFile));
		const preNextFocus = this.#neighborOutsideKeys(excludeKeys);

		this.#deleteInFlight = true;
		for (const entry of resolved) {
			this.#deletingFiles.add(entry.item.sessionFile);
			if (entry.norm) this.#deletingFiles.add(entry.norm);
		}

		const totalCount = nonCurrent.length + (currentEntry ? 1 : 0);
		const verbGerund = action === "delete" ? "Deleting" : action === "close" ? "Closing" : "Archiving";
		this.#notice = `${verbGerund} 1/${totalCount}…`;
		this.#markDirtyAndRender();

		void (async () => {
			let succeeded = 0;
			let failed = 0;
			let archiveSaveFailed = false;
			let needArchivePersist = false;
			let needSavedReload = false;
			const prevArchivedSnapshot = action === "archive" ? new Set(this.#archivedFiles) : undefined;
			const failedArchiveKeys = new Set<string>();

			try {
				if (action === "archive" && prevArchivedSnapshot) {
					for (const entry of nonCurrent) {
						if (wasShowArchived && !entry.effectiveOpened) {
							this.#archivedFiles.delete(entry.item.sessionFile);
							if (entry.norm) this.#archivedFiles.delete(entry.norm);
						} else if (entry.norm) {
							this.#archivedFiles.add(entry.norm);
						}
					}
					const prePersist = this.#persistArchive(prevArchivedSnapshot);
					if (!prePersist.ok) {
						archiveSaveFailed = true;
						return;
					}
					if (prePersist.promise) {
						const saved = await prePersist.promise;
						if (!saved) {
							archiveSaveFailed = true;
							return;
						}
					}
				}

				if (action === "delete" && this.#loadingSaved && this.#savedLoadPromise) {
					await this.#savedLoadPromise;
				}
				let remainingOtherFiles = [
					...this.#savedSessions.map((s) => s.path),
					...this.#live.map((hb) => hb.sessionFile),
				];

				for (let i = 0; i < nonCurrent.length; i++) {
					const entry = nonCurrent[i];
					if (!entry) continue;
					if (!this.#disposed) {
						this.#notice = `${verbGerund} ${i + 1}/${totalCount}…`;
						this.#markDirtyAndRender();
					}

					if (action === "close") {
						if (!entry.effectiveOpened) continue;
						if (!this.#onCloseSession) {
							failed++;
							continue;
						}
						try {
							const res = await this.#onCloseSession(entry.effectiveOpened);
							if (res.ok) {
								this.#live = this.#live.filter(
									(hb) => !this.#sameSessionFile(hb.sessionFile, entry.item.sessionFile, entry.norm),
								);
								if (
									!this.#savedSessions.some((s) =>
										this.#sameSessionFile(s.path, entry.item.sessionFile, entry.norm),
									)
								) {
									needSavedReload = true;
								}
								succeeded++;
							} else {
								failed++;
							}
						} catch {
							failed++;
						}
						continue;
					}

					if (action === "archive") {
						if (entry.effectiveOpened) {
							if (!this.#onCloseSession) {
								failed++;
								failedArchiveKeys.add(entry.norm || entry.item.sessionFile);
								continue;
							}
							try {
								const res = await this.#onCloseSession(entry.effectiveOpened, { forArchive: true });
								if (res.ok) {
									this.#live = this.#live.filter(
										(hb) => !this.#sameSessionFile(hb.sessionFile, entry.item.sessionFile, entry.norm),
									);
									succeeded++;
								} else {
									failed++;
									failedArchiveKeys.add(entry.norm || entry.item.sessionFile);
								}
							} catch {
								failed++;
								failedArchiveKeys.add(entry.norm || entry.item.sessionFile);
							}
						} else {
							succeeded++;
						}
						continue;
					}

					if (!this.#onDeleteSession) {
						failed++;
						continue;
					}
					const target = entry.effectiveOpened ?? entry.item;
					try {
						const res = await this.#onDeleteSession(target, remainingOtherFiles);
						if (res.ok) {
							this.#deletedSessionKeys.add(this.#sessionKey(entry.item.sessionFile));
							remainingOtherFiles = remainingOtherFiles.filter(
								(f) => !this.#sameSessionFile(f, entry.item.sessionFile, entry.norm),
							);
							this.#live = this.#live.filter(
								(hb) => !this.#sameSessionFile(hb.sessionFile, entry.item.sessionFile, entry.norm),
							);
							this.#savedSessions = this.#savedSessions.filter(
								(s) => !this.#sameSessionFile(s.path, entry.item.sessionFile, entry.norm),
							);
							for (const key of [...this.#progressByFile.keys()]) {
								if (this.#sameSessionFile(key, entry.item.sessionFile, entry.norm)) {
									this.#progressByFile.delete(key);
								}
							}
							const removedArch =
								this.#archivedFiles.delete(entry.item.sessionFile) ||
								(entry.norm ? this.#archivedFiles.delete(entry.norm) : false);
							if (removedArch) needArchivePersist = true;
							succeeded++;
						} else {
							failed++;
						}
					} catch {
						failed++;
					}
				}

				if (action === "archive" && failedArchiveKeys.size > 0 && prevArchivedSnapshot) {
					const rollbackBeforeReSave = new Set(this.#archivedFiles);
					for (const key of failedArchiveKeys) {
						if (prevArchivedSnapshot.has(key)) this.#archivedFiles.add(key);
						else this.#archivedFiles.delete(key);
					}
					const rollbackPersist = this.#persistArchive(rollbackBeforeReSave);
					if (!rollbackPersist.ok) {
						archiveSaveFailed = true;
					} else if (rollbackPersist.promise) {
						const saved = await rollbackPersist.promise;
						if (!saved) archiveSaveFailed = true;
					}
				} else if (needArchivePersist) {
					const delPersist = this.#persistArchive();
					if (!delPersist.ok) {
						archiveSaveFailed = true;
					} else if (delPersist.promise) {
						const saved = await delPersist.promise;
						if (!saved) archiveSaveFailed = true;
					}
				}

				if (needSavedReload && !this.#disposed) {
					try {
						const reloaded = await this.#loadSavedSessions();
						this.#savedSessions = reloaded.filter((s) => !this.#deletedSessionKeys.has(this.#sessionKey(s.path)));
					} catch {}
				}
			} finally {
				for (const entry of resolved) {
					this.#deletingFiles.delete(entry.item.sessionFile);
					if (entry.norm) this.#deletingFiles.delete(entry.norm);
				}
				this.#deleteInFlight = false;
			}

			if (this.#disposed || archiveSaveFailed) return;

			this.#rebuildRows(preNextFocus);
			if (currentEntry?.effectiveOpened && failed === 0) {
				this.#onDone({ kind: "current-session-op", op: action, item: currentEntry.effectiveOpened });
				return;
			}

			const pastVerb =
				action === "delete"
					? "Deleted"
					: action === "close"
						? "Closed"
						: wasShowArchived
							? "Unarchived"
							: "Archived";
			if (succeeded === 0 && failed === 0) {
				this.#notice = "Sessions already closed";
			} else if (failed > 0 && succeeded === 0) {
				this.#notice = currentEntry
					? `${action} failed (${failed} failed; kept current)`
					: `${action} failed (${failed} failed)`;
			} else if (failed > 0) {
				this.#notice = currentEntry
					? `${pastVerb} ${succeeded} (${failed} failed; kept current)`
					: `${pastVerb} ${succeeded} session${succeeded === 1 ? "" : "s"} (${failed} failed)`;
			} else if (action === "archive" && !wasShowArchived) {
				this.#notice = `Archived ${succeeded} session${succeeded === 1 ? "" : "s"} (A to view)`;
			} else {
				this.#notice = `${pastVerb} ${succeeded} session${succeeded === 1 ? "" : "s"}`;
			}
			this.#ensureHighlightedProgress();
			this.#markDirtyAndRender();
		})();
	}

	#enterFolderPicker(
		preserveQuery?: string,
		preserveCwd?: string,
		searchMode = false,
		returnToWebChat?: WebChatRestoreState,
	): void {
		const candidates = discoverProjectFolders({
			currentCwd: this.#currentCwd,
			live: this.#live,
			savedSessions: this.#savedSessions.filter((s) => !this.#isArchivedPath(s.path)),
			homeDir: this.#homeDir,
			projectRoots: this.#projectRoots,
		});
		const query = preserveQuery ?? "";
		const filtered = filterAndAugmentFolders(candidates, query, {
			currentCwd: this.#currentCwd,
			homeDir: this.#homeDir,
		});
		let selectedIndex = 0;
		if (preserveCwd) {
			const matchIdx = filtered.findIndex((c) => c.cwd === preserveCwd);
			if (matchIdx >= 0) selectedIndex = matchIdx;
		}
		if (filtered.length === 0) selectedIndex = 0;
		this.#inputMode = {
			kind: "pick-folder",
			query,
			searchMode,
			selectedIndex,
			scrollOffset: 0,
			candidates,
			filtered,
			returnToWebChat,
		};
		this.#stateVersion += 1;
	}

	#abortWebChatsFetch(): void {
		this.#webChatsReqSeq += 1;
		if (this.#webChatsAbort) {
			this.#webChatsAbort.abort();
			this.#webChatsAbort = null;
		}
	}

	#filterWebChats(
		items: readonly GeminiWebChatSummary[],
		query: string,
		accountFilter: number | null,
	): GeminiWebChatSummary[] {
		const needle = query.trim().toLowerCase();
		return items.filter((item) => {
			if (accountFilter !== null && item.account !== accountFilter) return false;
			if (!needle) return true;
			const acctTag = `/u/${item.account}`;
			return (
				item.title.toLowerCase().includes(needle) ||
				item.cid.toLowerCase().includes(needle) ||
				item.model.toLowerCase().includes(needle) ||
				acctTag.includes(needle)
			);
		});
	}

	#refilterWebChatsMode(
		mode: Extract<InputMode, { kind: "web-chats" }>,
		nextQuery: string,
		preserveCid?: string,
	): void {
		mode.query = nextQuery;
		mode.filtered = this.#filterWebChats(mode.items, nextQuery, mode.accountFilter);
		if (mode.filtered.length === 0) {
			mode.selectedIndex = 0;
			mode.scrollOffset = 0;
		} else if (preserveCid) {
			const idx = mode.filtered.findIndex((c) => c.cid === preserveCid);
			mode.selectedIndex = idx >= 0 ? idx : Math.min(mode.selectedIndex, mode.filtered.length - 1);
		} else {
			mode.selectedIndex = 0;
		}
		this.#notice = null;
		this.#stateVersion += 1;
	}

	#fetchWebChats(
		mode: Extract<InputMode, { kind: "web-chats" }>,
		refresh: boolean,
		opts?: { backgroundRevalidate?: boolean },
	): void {
		const bridge = this.#webChatBridge;
		if (!bridge) {
			mode.loading = false;
			mode.error = "Gemini Web extension is not loaded";
			this.#stateVersion += 1;
			return;
		}
		this.#abortWebChatsFetch();
		const reqSeq = this.#webChatsReqSeq;
		const controller = new AbortController();
		this.#webChatsAbort = controller;
		mode.loading = true;
		mode.error = null;
		this.#stateVersion += 1;

		const requestedAccount = mode.accountFilter;
		void bridge
			.listChats({
				allAccounts: requestedAccount === null,
				account: requestedAccount ?? undefined,
				refresh,
				limit: 80,
				signal: controller.signal,
			})
			.then((res) => {
				if (this.#disposed || reqSeq !== this.#webChatsReqSeq || this.#inputMode?.kind !== "web-chats") return;
				this.#webChatsAbort = null;
				const current = this.#inputMode;
				const preserveCid = current.filtered[current.selectedIndex]?.cid;
				const incomingItems = res.items.map(sanitizeWebChatSummary);
				const incomingErrors = sanitizeWebErrorsMap(res.errorsByAccount);
				let nextItems: GeminiWebChatSummary[];
				let nextErrors: Record<string, string>;
				if (requestedAccount === null) {
					nextItems = incomingItems;
					nextErrors = incomingErrors;
					if (refresh) {
						current.fetchedAccounts.clear();
					}
				} else {
					if (refresh) {
						current.fetchedAccounts.add(requestedAccount);
					}
					const incomingKeys = new Set(incomingItems.map((it) => `${it.account}:${it.cid}`));
					const keptSiblings = current.items.filter(
						(it) => it.account !== requestedAccount && !incomingKeys.has(`${it.account}:${it.cid}`),
					);
					nextItems = [...keptSiblings, ...incomingItems].sort((a, b) => {
						if (a.isPinned !== b.isPinned) return a.isPinned ? -1 : 1;
						return webChatTimestampMs(b.timestamp) - webChatTimestampMs(a.timestamp);
					});
					nextErrors = { ...current.errorsByAccount };
					delete nextErrors[String(requestedAccount)];
					Object.assign(nextErrors, incomingErrors);
				}
				const accountSet = new Set<number>(
					requestedAccount === null ? res.accounts : [...current.accounts, ...res.accounts],
				);
				for (const item of nextItems) accountSet.add(item.account);
				const nextAccounts = [...accountSet].sort((a, b) => a - b);
				current.items = nextItems;
				current.accounts = nextAccounts;
				current.errorsByAccount = nextErrors;
				current.fromCache = Boolean(res.fromCache);
				current.loading = false;
				current.error = null;
				if (current.accountFilter !== null && !nextAccounts.includes(current.accountFilter)) {
					current.accountFilter = null;
				}
				this.#refilterWebChatsMode(current, current.query, preserveCid);
				this.#tui.requestRender();
				if (!refresh && res.fromCache && !this.#disableTimers && !this.#disposed && this.#inputMode === current) {
					this.#fetchWebChats(current, true, { backgroundRevalidate: true });
					this.#tui.requestRender();
				}
			})
			.catch((err) => {
				if (this.#disposed || reqSeq !== this.#webChatsReqSeq || this.#inputMode?.kind !== "web-chats") return;
				this.#webChatsAbort = null;
				if (err instanceof Error && err.name === "AbortError") return;
				const current = this.#inputMode;
				const msg = sanitizeWebText(err instanceof Error ? err.message : String(err));
				current.loading = false;
				if (opts?.backgroundRevalidate && current.items.length > 0) {
					current.error = null;
					this.#notice = `Live refresh failed: ${msg}`;
				} else {
					current.error = msg;
				}
				this.#stateVersion += 1;
				this.#tui.requestRender();
			});
	}

	#enterWebChatsPicker(restore?: WebChatRestoreState): void {
		if (restore) {
			const sanitizedItems = restore.items.map(sanitizeWebChatSummary);
			const filtered = this.#filterWebChats(sanitizedItems, restore.query, restore.accountFilter);
			const matchIdx = restore.selectedCid ? filtered.findIndex((c) => c.cid === restore.selectedCid) : -1;
			this.#inputMode = {
				kind: "web-chats",
				query: restore.query,
				searchMode: false,
				selectedIndex: Math.max(matchIdx, 0),
				scrollOffset: 0,
				accountFilter: restore.accountFilter,
				accounts: [...restore.accounts],
				fetchedAccounts: new Set(restore.fetchedAccounts),
				targetCwd: restore.targetCwd,
				loading: false,
				error: null,
				errorsByAccount: sanitizeWebErrorsMap(restore.errorsByAccount),
				fromCache: restore.fromCache,
				items: sanitizedItems,
				filtered,
			};
			this.#notice = null;
			this.#stateVersion += 1;
			return;
		}
		if (!this.#webChatBridge && !this.#startedInWebChatsMode) {
			this.#notice = "Gemini Web extension is not loaded";
			this.#stateVersion += 1;
			return;
		}
		const mode: Extract<InputMode, { kind: "web-chats" }> = {
			kind: "web-chats",
			query: "",
			searchMode: false,
			selectedIndex: 0,
			scrollOffset: 0,
			accountFilter: null,
			accounts: [],
			fetchedAccounts: new Set(),
			targetCwd: this.#currentCwd,
			loading: Boolean(this.#webChatBridge),
			error: this.#webChatBridge ? null : "Gemini Web extension is not loaded",
			errorsByAccount: {},
			fromCache: false,
			items: [],
			filtered: [],
		};
		this.#inputMode = mode;
		this.#notice = null;
		this.#stateVersion += 1;
		if (this.#webChatBridge) {
			this.#fetchWebChats(mode, false);
		}
	}

	#emitOpenWebChat(mode: Extract<InputMode, { kind: "web-chats" }>, selected: GeminiWebChatSummary): void {
		this.#abortWebChatsFetch();
		const cleanTitle = sanitizeWebText(selected.title).trim();
		this.#onDone({
			kind: "open-web-chat",
			cid: sanitizeWebText(selected.cid).trim(),
			account: selected.account,
			targetCwd: mode.targetCwd,
			...(cleanTitle ? { title: cleanTitle } : {}),
			materializedSessionFile: selected.materializedSessionFile,
		});
	}

	#refilterFolderMode(
		mode: Extract<InputMode, { kind: "pick-folder" }>,
		nextQuery: string,
		preserveCwd?: string,
	): void {
		mode.query = nextQuery;
		mode.filtered = filterAndAugmentFolders(mode.candidates, nextQuery, {
			currentCwd: this.#currentCwd,
			homeDir: this.#homeDir,
		});
		if (preserveCwd) {
			const idx = mode.filtered.findIndex((c) => c.cwd === preserveCwd);
			mode.selectedIndex = Math.max(0, idx);
		} else {
			mode.selectedIndex = 0;
		}
		if (mode.filtered.length === 0) mode.scrollOffset = 0;
		this.#notice = null;
	}

	#rebuildRows(preferredFile?: string): void {
		this.#catalog = buildSessionCatalog({
			live: this.#live,
			poolPanes: this.#poolPanes,
			currentPaneId: this.#currentPaneId,
			currentCwd: this.#currentCwd,
			currentSessionFile: this.#currentSessionFile,
			savedSessions: this.#savedSessions,
			progressByFile: this.#progressByFile,
			query: this.#query,
			homeDir: this.#homeDir,
			fallbackModifiedMs: this.#openedAtMs,
			archivedFiles: this.#archivedFiles,
			showArchived: this.#showArchived,
		});

		const nextRows: ListRow[] = [];
		if (this.#catalog.opened.length > 0) {
			nextRows.push({ kind: "header", label: `Opened (${this.#catalog.opened.length})`, sectionIndex: 0 });
			for (const item of this.#catalog.opened) {
				nextRows.push({ kind: "session", item, sectionIndex: 0 });
			}
		}

		this.#catalog.previousGroups.forEach((group, idx) => {
			const sectionIndex = idx + 1;
			const tag = group.isCurrentCwd ? " · current folder" : "";
			nextRows.push({
				kind: "header",
				label: `${group.displayCwd} (${group.items.length})${tag}`,
				sectionIndex,
			});
			for (const item of group.items) {
				nextRows.push({ kind: "session", item, sectionIndex });
			}
		});

		this.#rows = nextRows;
		this.#stateVersion += 1;

		if (preferredFile) {
			const found = this.#rows.findIndex((r) => r.kind === "session" && r.item.sessionFile === preferredFile);
			if (found >= 0) {
				this.#selectedRowIndex = found;
				return;
			}
		}

		if (
			this.#selectedRowIndex >= 0 &&
			this.#selectedRowIndex < this.#rows.length &&
			this.#rows[this.#selectedRowIndex]?.kind === "session"
		) {
			return;
		}

		const firstSession = this.#rows.findIndex((r) => r.kind === "session");
		this.#selectedRowIndex = firstSession;
		if (firstSession < 0) this.#scrollOffset = 0;
	}

	#moveSelection(delta: number): void {
		const sessionIndices: number[] = [];
		for (let i = 0; i < this.#rows.length; i++) {
			if (this.#rows[i]?.kind === "session") sessionIndices.push(i);
		}
		if (sessionIndices.length === 0) return;
		const curPos = sessionIndices.indexOf(this.#selectedRowIndex);
		const startPos = Math.max(0, curPos);
		const nextPos = Math.max(0, Math.min(sessionIndices.length - 1, startPos + delta));
		const nextIdx = sessionIndices[nextPos];
		if (nextIdx !== undefined) this.#selectedRowIndex = nextIdx;
		this.#notice = null;
		this.#ensureHighlightedProgress();
		this.#stateVersion += 1;
		this.#tui.requestRender();
	}

	#jumpSection(delta: -1 | 1): void {
		const sections: number[] = [];
		const firstRowBySection = new Map<number, number>();
		for (let i = 0; i < this.#rows.length; i++) {
			const row = this.#rows[i];
			if (row?.kind !== "session") continue;
			if (!firstRowBySection.has(row.sectionIndex)) {
				sections.push(row.sectionIndex);
				firstRowBySection.set(row.sectionIndex, i);
			}
		}
		if (sections.length === 0) return;
		const currentRow = this.#rows[this.#selectedRowIndex];
		const curSectionIdx = currentRow ? sections.indexOf(currentRow.sectionIndex) : 0;
		const nextSectionIdx = (Math.max(0, curSectionIdx) + delta + sections.length) % sections.length;
		const nextSection = sections[nextSectionIdx];
		if (nextSection !== undefined) {
			this.#selectedRowIndex = firstRowBySection.get(nextSection) ?? this.#selectedRowIndex;
		}
		this.#notice = null;
		this.#ensureHighlightedProgress();
		this.#stateVersion += 1;
		this.#tui.requestRender();
	}

	#ensureHighlightedProgress(): void {
		const item = this.selectedItem;
		if (!item || this.#progressByFile.has(item.sessionFile)) return;
		void this.#progressCache
			.get({
				sessionFile: item.sessionFile,
				cwd: item.cwd,
				label: item.title,
				modifiedMs: item.modifiedMs,
				isLive: item.kind === "opened" && item.heartbeat.pid > 0,
				isBusy: item.kind === "opened" ? item.isBusy : false,
				appDataDirs: this.#appDataDirs,
				home: this.#homeDir,
			})
			.then((prog) => {
				if (this.#disposed) return;
				this.#progressByFile.set(item.sessionFile, prog);
				this.#rebuildRows(this.selectedItem?.sessionFile);
				this.#tui.requestRender();
			})
			.catch(() => {});
	}

	invalidate(): void {
		this.#stateVersion += 1;
	}

	dispose(): void {
		this.#disposed = true;
		this.#abortWebChatsFetch();
		this.#cachedLines = null;
		this.#cachedBusyRows = [];
		if (this.#refreshTimer) {
			clearInterval(this.#refreshTimer);
			this.#refreshTimer = undefined;
		}
		this.#stopSpinnerTimer();
	}

	handleMouse(event: TuiMouseEvent): TuiMouseEventResult | undefined {
		if (this.#inputMode?.kind === "web-chats") {
			const mode = this.#inputMode;
			if (event.type === "wheel" && event.wheelDelta) {
				if (mode.filtered.length > 0) {
					const delta = event.wheelDelta > 0 ? 1 : -1;
					mode.selectedIndex = Math.max(0, Math.min(mode.filtered.length - 1, mode.selectedIndex + delta));
					this.#notice = null;
					this.#stateVersion += 1;
				}
				return { handled: true, render: true };
			}
			if (event.type === "press" && event.button === "left") {
				if (event.x >= this.#listPaneMaxX) {
					return { handled: true, focus: true };
				}
				const hitIdx = this.#webChatRowHitMap.get(event.y);
				const hitChat = hitIdx !== undefined ? mode.filtered[hitIdx] : undefined;
				if (hitIdx !== undefined && hitChat) {
					const now = Date.now();
					const isDouble =
						(event.clickCount ?? 1) >= 2 ||
						(this.#lastWebChatClick !== null &&
							this.#lastWebChatClick.idx === hitIdx &&
							now - this.#lastWebChatClick.at < 450);
					this.#lastWebChatClick = { idx: hitIdx, at: now };
					mode.selectedIndex = hitIdx;
					this.#notice = null;
					this.#stateVersion += 1;
					if (isDouble) {
						this.#emitOpenWebChat(mode, hitChat);
					}
					return { handled: true, focus: true, render: true };
				}
				return { handled: true, focus: true };
			}
			return undefined;
		}
		if (this.#inputMode?.kind === "pick-folder") {
			const mode = this.#inputMode;
			if (event.type === "wheel" && event.wheelDelta) {
				if (mode.filtered.length > 0) {
					const delta = event.wheelDelta > 0 ? 1 : -1;
					mode.selectedIndex = Math.max(0, Math.min(mode.filtered.length - 1, mode.selectedIndex + delta));
					this.#notice = null;
					this.#stateVersion += 1;
				}
				return { handled: true, render: true };
			}
			if (event.type === "press" && event.button === "left") {
				if (event.x >= this.#listPaneMaxX) {
					return { handled: true, focus: true };
				}
				const hitIdx = this.#folderRowHitMap.get(event.y);
				const hitFolder = hitIdx !== undefined ? mode.filtered[hitIdx] : undefined;
				if (hitIdx !== undefined && hitFolder) {
					const now = Date.now();
					const isDouble =
						(event.clickCount ?? 1) >= 2 ||
						(this.#lastFolderClick !== null &&
							this.#lastFolderClick.idx === hitIdx &&
							now - this.#lastFolderClick.at < 450);
					this.#lastFolderClick = { idx: hitIdx, at: now };
					mode.selectedIndex = hitIdx;
					this.#notice = null;
					this.#stateVersion += 1;
					if (isDouble) {
						if (mode.returnToWebChat) {
							this.#enterWebChatsPicker({ ...mode.returnToWebChat, targetCwd: hitFolder.cwd });
						} else {
							this.#onDone({ kind: "new-in-dir", cwd: hitFolder.cwd });
						}
					}
					return { handled: true, focus: true, render: true };
				}
				return { handled: true, focus: true };
			}
			return undefined;
		}
		if (this.#inputMode !== null) {
			return { handled: true, focus: true };
		}
		if (event.type === "wheel" && event.wheelDelta) {
			this.#moveSelection(event.wheelDelta > 0 ? 1 : -1);
			return { handled: true, render: true };
		}
		if (event.type === "press" && event.button === "left") {
			if (event.x >= this.#listPaneMaxX) {
				return { handled: true, focus: true };
			}
			const hitRow = this.#rowHitMap.get(event.y);
			if (hitRow !== undefined && this.#rows[hitRow]?.kind === "session") {
				const now = Date.now();
				const isDouble =
					(event.clickCount ?? 1) >= 2 ||
					(this.#lastClick !== null && this.#lastClick.rowIndex === hitRow && now - this.#lastClick.at < 450);
				this.#lastClick = { rowIndex: hitRow, at: now };
				this.#visual.clear();
				this.#selectedRowIndex = hitRow;
				this.#notice = null;
				this.#stateVersion += 1;
				this.#ensureHighlightedProgress();
				if (isDouble) {
					const item = this.selectedItem;
					if (item) this.#selectItem(item);
				}
				return { handled: true, focus: true, render: true };
			}
			return { handled: true, focus: true };
		}
		return undefined;
	}

	handleInput(data: string): void {
		if (isKeyRelease(data)) return;
		this.#stateVersion += 1;

		if (this.#inputMode?.kind === "rename") {
			const mode = this.#inputMode;
			if (matchesKey(data, "escape") || matchesKey(data, "ctrl+c")) {
				this.#inputMode = null;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "enter") || matchesKey(data, "return")) {
				const next = mode.draft.trim();
				this.#inputMode = null;
				if (next) {
					this.#renameSeq += 1;
					void Promise.resolve(this.#onRename(mode.target, next))
						.then(() => {
							if (this.#disposed) return;
							this.#renameSeq += 1;
							mode.target.title = next;
							if (mode.target.kind === "closed") mode.target.info.name = next;
							else mode.target.heartbeat.label = next;
							this.#rebuildRows(mode.target.sessionFile);
							this.#tui.requestRender();
						})
						.catch((err) => {
							if (this.#disposed) return;
							this.#notice = `Rename failed: ${err instanceof Error ? err.message : String(err)}`;
							this.#markDirtyAndRender();
						});
				} else {
					this.#tui.requestRender();
				}
				return;
			}
			if (
				matchesKey(data, "ctrl+backspace") ||
				matchesKey(data, "ctrl+h") ||
				matchesKey(data, "alt+backspace") ||
				matchesKey(data, "ctrl+w")
			) {
				mode.draft = deleteWordBackward(mode.draft).input;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "backspace")) {
				mode.draft = mode.draft.slice(0, -1);
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "ctrl+u")) {
				mode.draft = "";
				this.#tui.requestRender();
				return;
			}
			const ch = decodedChar(data);
			if (ch) {
				mode.draft += ch;
				this.#tui.requestRender();
			}
			return;
		}

		if (this.#inputMode?.kind === "confirm-action") {
			const mode = this.#inputMode;
			const ch = decodedChar(data)?.toLowerCase();
			if (matchesKey(data, "escape") || matchesKey(data, "ctrl+c") || ch === "n") {
				this.#inputMode = null;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "enter") || matchesKey(data, "return") || ch === "y") {
				const targets = mode.targets;
				const action = mode.action;
				this.#inputMode = null;
				this.#visual.clear();
				if (targets.length === 0) {
					this.#tui.requestRender();
					return;
				}
				if (targets.length > 1) {
					this.#executeBulkAction(action, targets);
					return;
				}
				const target = targets[0];
				if (!target) {
					this.#tui.requestRender();
					return;
				}
				const normTarget = normalizeSessionPath(target.sessionFile);
				const liveSnap = this.#loadLive();
				this.#live = liveSnap.live;
				this.#poolPanes = liveSnap.poolPanes;
				const liveMatch = this.#live.find((hb) =>
					this.#sameSessionFile(hb.sessionFile, target.sessionFile, normTarget),
				);
				const effectiveOpened = liveMatch ? this.#toOpenedItem(target, liveMatch) : undefined;
				if (effectiveOpened?.isCurrent) {
					this.#onDone({ kind: "current-session-op", op: action, item: effectiveOpened });
					return;
				}
				if (action === "close") {
					if (!effectiveOpened) {
						this.#notice = "Session is already closed";
						this.#rebuildRows(target.sessionFile);
						this.#tui.requestRender();
						return;
					}
					this.#closeOrArchiveBackground(effectiveOpened, "close");
					return;
				}
				if (action === "archive") {
					if (effectiveOpened) {
						this.#closeOrArchiveBackground(effectiveOpened, "archive");
					} else {
						this.#archiveClosedItem(target as ClosedSessionItem);
					}
					return;
				}
				this.#executeDelete(effectiveOpened ?? target);
				return;
			}
			return;
		}

		if (this.#inputMode?.kind === "web-chats") {
			const mode = this.#inputMode;
			if (matchesKey(data, "escape")) {
				if (mode.searchMode || mode.query.length > 0) {
					mode.searchMode = false;
					this.#refilterWebChatsMode(mode, "", mode.filtered[mode.selectedIndex]?.cid);
					mode.scrollOffset = 0;
					this.#tui.requestRender();
					return;
				}
				this.#abortWebChatsFetch();
				if (this.#startedInWebChatsMode) {
					this.#onDone({ kind: "cancel" });
					return;
				}
				this.#inputMode = null;
				this.#notice = null;
				this.#stateVersion += 1;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "ctrl+c")) {
				this.#abortWebChatsFetch();
				if (this.#startedInWebChatsMode) {
					this.#onDone({ kind: "cancel" });
					return;
				}
				this.#inputMode = null;
				this.#notice = null;
				this.#stateVersion += 1;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "enter") || matchesKey(data, "return")) {
				if (mode.searchMode) {
					mode.searchMode = false;
					this.#stateVersion += 1;
					this.#tui.requestRender();
					return;
				}
				const selected = mode.filtered[mode.selectedIndex];
				if (selected) {
					this.#emitOpenWebChat(mode, selected);
				}
				return;
			}

			const ch = decodedChar(data);

			if (matchesKey(data, "up") || matchesKey(data, "ctrl+k") || (!mode.searchMode && ch === "k")) {
				if (mode.filtered.length > 0) {
					mode.selectedIndex = Math.max(0, mode.selectedIndex - 1);
					this.#stateVersion += 1;
				}
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "down") || matchesKey(data, "ctrl+j") || (!mode.searchMode && ch === "j")) {
				if (mode.filtered.length > 0) {
					mode.selectedIndex = Math.min(mode.filtered.length - 1, mode.selectedIndex + 1);
					this.#stateVersion += 1;
				}
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "pageUp")) {
				if (mode.filtered.length > 0) {
					mode.selectedIndex = Math.max(0, mode.selectedIndex - 6);
					this.#stateVersion += 1;
				}
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "pageDown")) {
				if (mode.filtered.length > 0) {
					mode.selectedIndex = Math.min(mode.filtered.length - 1, mode.selectedIndex + 6);
					this.#stateVersion += 1;
				}
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "tab") || matchesKey(data, "shift+tab")) {
				const options: (number | null)[] = [null, ...mode.accounts];
				if (options.length <= 1) {
					return;
				}
				this.#abortWebChatsFetch();
				mode.loading = false;
				const curIdx = Math.max(0, options.indexOf(mode.accountFilter));
				const step = matchesKey(data, "shift+tab") ? -1 : 1;
				const nextIdx = (curIdx + step + options.length) % options.length;
				mode.accountFilter = options[nextIdx] ?? null;
				this.#refilterWebChatsMode(mode, mode.query, mode.filtered[mode.selectedIndex]?.cid);
				if (!this.#disableTimers && mode.accountFilter !== null && !mode.fetchedAccounts.has(mode.accountFilter)) {
					this.#fetchWebChats(mode, true, { backgroundRevalidate: true });
				}
				this.#tui.requestRender();
				return;
			}
			if (!mode.searchMode) {
				if (ch === "/") {
					mode.searchMode = true;
					this.#notice = null;
					this.#stateVersion += 1;
					this.#tui.requestRender();
					return;
				}
				if (ch === "g") {
					if (mode.filtered.length > 0) {
						mode.selectedIndex = 0;
						this.#stateVersion += 1;
					}
					this.#notice = null;
					this.#tui.requestRender();
					return;
				}
				if (ch === "G") {
					if (mode.filtered.length > 0) {
						mode.selectedIndex = mode.filtered.length - 1;
						this.#stateVersion += 1;
					}
					this.#notice = null;
					this.#tui.requestRender();
					return;
				}
				if (ch === "r" || ch === "R") {
					this.#fetchWebChats(mode, true);
					this.#tui.requestRender();
					return;
				}
				if (ch === "o" || ch === "O") {
					this.#abortWebChatsFetch();
					const restore: WebChatRestoreState = {
						query: mode.query,
						accountFilter: mode.accountFilter,
						selectedCid: mode.filtered[mode.selectedIndex]?.cid,
						items: [...mode.items],
						accounts: [...mode.accounts],
						fetchedAccounts: [...mode.fetchedAccounts],
						errorsByAccount: { ...mode.errorsByAccount },
						fromCache: mode.fromCache,
						targetCwd: mode.targetCwd,
					};
					this.#enterFolderPicker("", mode.targetCwd, false, restore);
					this.#tui.requestRender();
					return;
				}
				if (ch === "q") {
					this.#abortWebChatsFetch();
					if (this.#startedInWebChatsMode) {
						this.#onDone({ kind: "cancel" });
						return;
					}
					this.#inputMode = null;
					this.#notice = null;
					this.#stateVersion += 1;
					this.#tui.requestRender();
					return;
				}
				return;
			}
			if (matchesKey(data, "ctrl+u")) {
				if (mode.query.length > 0) {
					this.#refilterWebChatsMode(mode, "");
					mode.scrollOffset = 0;
					this.#tui.requestRender();
				}
				return;
			}
			if (
				matchesKey(data, "ctrl+backspace") ||
				matchesKey(data, "ctrl+h") ||
				matchesKey(data, "alt+backspace") ||
				matchesKey(data, "ctrl+w")
			) {
				if (mode.query.length > 0) {
					this.#refilterWebChatsMode(
						mode,
						deleteWordBackward(mode.query).input,
						mode.filtered[mode.selectedIndex]?.cid,
					);
					this.#tui.requestRender();
				}
				return;
			}
			if (matchesKey(data, "backspace")) {
				if (mode.query.length > 0) {
					const chars = Array.from(mode.query);
					chars.pop();
					this.#refilterWebChatsMode(mode, chars.join(""), mode.filtered[mode.selectedIndex]?.cid);
					this.#tui.requestRender();
				}
				return;
			}
			if (ch) {
				this.#refilterWebChatsMode(mode, mode.query + ch, mode.filtered[mode.selectedIndex]?.cid);
				this.#tui.requestRender();
			}
			return;
		}

		if (this.#inputMode?.kind === "pick-folder") {
			const mode = this.#inputMode;
			if (matchesKey(data, "escape")) {
				if (mode.searchMode || mode.query.length > 0) {
					mode.searchMode = false;
					this.#refilterFolderMode(mode, "");
					mode.scrollOffset = 0;
					this.#tui.requestRender();
					return;
				}
				if (mode.returnToWebChat) {
					this.#enterWebChatsPicker(mode.returnToWebChat);
					this.#tui.requestRender();
					return;
				}
				if (this.#startedInFolderMode) {
					this.#onDone({ kind: "cancel" });
					return;
				}
				this.#inputMode = null;
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "ctrl+c")) {
				if (mode.returnToWebChat) {
					this.#enterWebChatsPicker(mode.returnToWebChat);
					this.#tui.requestRender();
					return;
				}
				if (this.#startedInFolderMode) {
					this.#onDone({ kind: "cancel" });
					return;
				}
				this.#inputMode = null;
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}

			if (matchesKey(data, "enter") || matchesKey(data, "return")) {
				if (mode.searchMode) {
					mode.searchMode = false;
					this.#tui.requestRender();
					return;
				}
				const chosen = mode.filtered[mode.selectedIndex];
				if (chosen) {
					if (mode.returnToWebChat) {
						this.#enterWebChatsPicker({ ...mode.returnToWebChat, targetCwd: chosen.cwd });
						this.#tui.requestRender();
						return;
					}
					this.#onDone({ kind: "new-in-dir", cwd: chosen.cwd });
					return;
				}
				const trimmed = mode.query.trim();
				if (trimmed) {
					const expanded = expandUserPath(trimmed, this.#currentCwd, this.#homeDir);
					if (isExistingDirectory(expanded)) {
						if (mode.returnToWebChat) {
							this.#enterWebChatsPicker({ ...mode.returnToWebChat, targetCwd: expanded });
							this.#tui.requestRender();
							return;
						}
						this.#onDone({ kind: "new-in-dir", cwd: expanded });
						return;
					}
					this.#notice = `Folder not found: ${trimmed}`;
					this.#tui.requestRender();
				}
				return;
			}

			const ch = decodedChar(data);

			if (matchesKey(data, "up") || matchesKey(data, "ctrl+k") || (!mode.searchMode && ch === "k")) {
				if (mode.filtered.length > 0) {
					mode.selectedIndex = Math.max(0, mode.selectedIndex - 1);
				}
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "down") || matchesKey(data, "ctrl+j") || (!mode.searchMode && ch === "j")) {
				if (mode.filtered.length > 0) {
					mode.selectedIndex = Math.min(mode.filtered.length - 1, mode.selectedIndex + 1);
				}
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "pageUp")) {
				if (mode.filtered.length > 0) {
					mode.selectedIndex = Math.max(0, mode.selectedIndex - 6);
				}
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "pageDown")) {
				if (mode.filtered.length > 0) {
					mode.selectedIndex = Math.min(mode.filtered.length - 1, mode.selectedIndex + 6);
				}
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "tab")) {
				const chosen = mode.filtered[mode.selectedIndex];
				if (chosen) {
					const prefix = `${chosen.displayPath.replace(/\/$/, "")}/`;
					this.#refilterFolderMode(mode, prefix);
					mode.scrollOffset = 0;
					this.#tui.requestRender();
				}
				return;
			}
			if (!mode.searchMode) {
				if (ch === "/") {
					mode.searchMode = true;
					this.#notice = null;
					this.#tui.requestRender();
					return;
				}
				if (ch === "g") {
					if (mode.filtered.length > 0) mode.selectedIndex = 0;
					this.#notice = null;
					this.#tui.requestRender();
					return;
				}
				if (ch === "G") {
					if (mode.filtered.length > 0) mode.selectedIndex = mode.filtered.length - 1;
					this.#notice = null;
					this.#tui.requestRender();
					return;
				}
				if (ch === "o" || ch === "O") {
					if (mode.returnToWebChat) {
						this.#enterWebChatsPicker(mode.returnToWebChat);
						this.#tui.requestRender();
						return;
					}
					this.#inputMode = null;
					this.#notice = null;
					this.#tui.requestRender();
					return;
				}
				if (ch === "q") {
					this.#onDone({ kind: "cancel" });
					return;
				}
				return;
			}
			if (matchesKey(data, "ctrl+u")) {
				if (mode.query.length > 0) {
					this.#refilterFolderMode(mode, "");
					mode.scrollOffset = 0;
					this.#tui.requestRender();
				}
				return;
			}
			if (
				matchesKey(data, "ctrl+backspace") ||
				matchesKey(data, "ctrl+h") ||
				matchesKey(data, "alt+backspace") ||
				matchesKey(data, "ctrl+w")
			) {
				if (mode.query.length > 0) {
					this.#refilterFolderMode(
						mode,
						deleteWordBackward(mode.query).input,
						mode.filtered[mode.selectedIndex]?.cwd,
					);
					this.#tui.requestRender();
				}
				return;
			}
			if (matchesKey(data, "backspace")) {
				if (mode.query.length > 0) {
					this.#refilterFolderMode(mode, mode.query.slice(0, -1), mode.filtered[mode.selectedIndex]?.cwd);
					this.#tui.requestRender();
				}
				return;
			}
			if (ch) {
				this.#refilterFolderMode(mode, mode.query + ch, mode.filtered[mode.selectedIndex]?.cwd);
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "escape")) {
			if (this.#visual.active) {
				this.#visual.clear();
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}
			if (this.#searchMode || this.#query.length > 0) {
				this.#searchMode = false;
				this.#query = "";
				this.#notice = null;
				this.#rebuildRows(this.selectedItem?.sessionFile);
				this.#tui.requestRender();
				return;
			}
			if (this.#showArchived) {
				this.#showArchived = false;
				this.#notice = null;
				this.#selectedRowIndex = -1;
				this.#scrollOffset = 0;
				this.#rebuildRows();
				this.#ensureHighlightedProgress();
				this.#tui.requestRender();
				return;
			}
			this.#onDone({ kind: "cancel" });
			return;
		}

		if (matchesKey(data, "ctrl+c")) {
			this.#onDone({ kind: "cancel" });
			return;
		}

		if (matchesKey(data, "enter") || matchesKey(data, "return")) {
			if (this.#searchMode) {
				this.#searchMode = false;
				this.#tui.requestRender();
				return;
			}
			const item = this.selectedItem;
			if (!item) {
				this.#onDone({ kind: "cancel" });
				return;
			}
			this.#selectItem(item);
			return;
		}

		const ch = decodedChar(data);

		if (matchesKey(data, "up") || matchesKey(data, "ctrl+k") || (!this.#searchMode && ch === "k")) {
			this.#moveSelection(-1);
			return;
		}
		if (matchesKey(data, "down") || matchesKey(data, "ctrl+j") || (!this.#searchMode && ch === "j")) {
			this.#moveSelection(1);
			return;
		}
		if (matchesKey(data, "pageUp")) {
			this.#moveSelection(-6);
			return;
		}
		if (matchesKey(data, "pageDown")) {
			this.#moveSelection(6);
			return;
		}
		if (matchesKey(data, "tab")) {
			this.#jumpSection(1);
			return;
		}
		if (matchesKey(data, "shift+tab")) {
			this.#jumpSection(-1);
			return;
		}

		if (!this.#searchMode) {
			if (ch === "/") {
				this.#visual.clear();
				this.#searchMode = true;
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}
			if (ch === "g") {
				this.#jumpSessionEdge("top");
				return;
			}
			if (ch === "G") {
				this.#jumpSessionEdge("bottom");
				return;
			}
			if (ch === "v") {
				const item = this.selectedItem;
				if (!item) return;
				this.#visual.toggle(this.#sessionKey(item.sessionFile));
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "ctrl+a")) {
				const sessionRows = this.#getSessionRows();
				const first = sessionRows[0];
				const last = sessionRows[sessionRows.length - 1];
				if (!first || !last) return;
				this.#visual.enter(this.#sessionKey(first.item.sessionFile));
				this.#selectedRowIndex = last.rowIndex;
				this.#notice = null;
				this.#ensureHighlightedProgress();
				this.#tui.requestRender();
				return;
			}
			if (ch === "n" || ch === "N") {
				this.#visual.clear();
				const targetCwd = this.selectedItem?.cwd || this.#currentCwd;
				this.#onDone({ kind: "new-in-dir", cwd: targetCwd });
				return;
			}
			if (ch === "o" || ch === "O") {
				this.#visual.clear();
				this.#notice = null;
				this.#enterFolderPicker();
				this.#tui.requestRender();
				return;
			}
			if (ch === "w" || ch === "W") {
				this.#visual.clear();
				this.#notice = null;
				this.#enterWebChatsPicker();
				this.#tui.requestRender();
				return;
			}
			if (ch === "r" || ch === "R") {
				const item = this.selectedItem;
				if (!item) return;
				if (this.#isDeletingPath(item.sessionFile)) {
					this.#notice = "Delete already in progress";
					this.#tui.requestRender();
					return;
				}
				if (item.kind === "opened" && !item.isCurrent && item.heartbeat.pid > 0) {
					this.#notice = "Switch to this session to rename it";
					this.#tui.requestRender();
					return;
				}
				this.#visual.clear();
				this.#notice = null;
				this.#inputMode = {
					kind: "rename",
					target: item,
					draft: item.title === "(empty session)" ? "" : item.title,
				};
				this.#tui.requestRender();
				return;
			}
			if (ch === "x") {
				const targets = this.#getVisualTargets();
				if (targets.length === 0) return;
				if (this.#deleteInFlight || targets.some((t) => this.#isDeletingPath(t.sessionFile))) {
					this.#notice = "Action already in progress";
					this.#tui.requestRender();
					return;
				}
				if (targets.length === 1 && !this.#visual.active) {
					if (targets[0]) this.#dispatchSingleClose(targets[0]);
					return;
				}
				const openedTargets = targets.filter((t): t is OpenedSessionItem => t.kind === "opened");
				if (openedTargets.length === 0) {
					this.#visual.clear();
					this.#notice = "No opened sessions selected";
					this.#tui.requestRender();
					return;
				}
				if (openedTargets.length === 1 && openedTargets[0]) {
					this.#visual.clear();
					this.#dispatchSingleClose(openedTargets[0]);
					return;
				}
				this.#notice = null;
				this.#inputMode = { kind: "confirm-action", action: "close", targets: openedTargets };
				this.#tui.requestRender();
				return;
			}
			if (ch === "a") {
				const targets = this.#getVisualTargets();
				if (targets.length === 0) return;
				if (this.#deleteInFlight || targets.some((t) => this.#isDeletingPath(t.sessionFile))) {
					this.#notice = "Action already in progress";
					this.#tui.requestRender();
					return;
				}
				if (targets.length === 1 && targets[0]) {
					const item = targets[0];
					this.#visual.clear();
					if (item.kind === "opened") {
						if (item.isBusy) {
							this.#notice = null;
							this.#inputMode = { kind: "confirm-action", action: "archive", targets: [item] };
							this.#tui.requestRender();
							return;
						}
						if (item.isCurrent) {
							this.#onDone({ kind: "current-session-op", op: "archive", item });
							return;
						}
						this.#closeOrArchiveBackground(item, "archive");
						return;
					}
					this.#archiveClosedItem(item);
					return;
				}
				if (targets.some((t) => t.kind === "opened")) {
					this.#notice = null;
					this.#inputMode = { kind: "confirm-action", action: "archive", targets };
					this.#tui.requestRender();
					return;
				}
				this.#visual.clear();
				const excludeKeys = new Set(targets.map((t) => this.#sessionKey(t.sessionFile)));
				const nextFocus = this.#neighborOutsideKeys(excludeKeys);
				this.#applyClosedArchiveBatch(targets as ClosedSessionItem[], nextFocus);
				return;
			}
			if (ch === "A") {
				if (this.#deleteInFlight) {
					this.#notice = "Action already in progress";
					this.#tui.requestRender();
					return;
				}
				this.#visual.clear();
				this.#showArchived = !this.#showArchived;
				this.#searchMode = false;
				this.#query = "";
				this.#notice = null;
				this.#selectedRowIndex = -1;
				this.#scrollOffset = 0;
				this.#rebuildRows();
				this.#ensureHighlightedProgress();
				this.#tui.requestRender();
				return;
			}
			if (ch === "d") {
				const targets = this.#getVisualTargets();
				if (targets.length === 0) return;
				if (this.#deleteInFlight || targets.some((t) => this.#isDeletingPath(t.sessionFile))) {
					this.#notice = "Delete already in progress";
					this.#tui.requestRender();
					return;
				}
				this.#notice = null;
				this.#inputMode = { kind: "confirm-action", action: "delete", targets };
				this.#tui.requestRender();
				return;
			}
			if (ch === "q") {
				this.#onDone({ kind: "cancel" });
				return;
			}
			return;
		}

		if (matchesKey(data, "ctrl+u")) {
			if (this.#query.length > 0) {
				this.#query = "";
				this.#rebuildRows(this.selectedItem?.sessionFile);
				this.#tui.requestRender();
			}
			return;
		}

		if (
			matchesKey(data, "ctrl+backspace") ||
			matchesKey(data, "ctrl+h") ||
			matchesKey(data, "alt+backspace") ||
			matchesKey(data, "ctrl+w")
		) {
			if (this.#query.length > 0) {
				this.#query = deleteWordBackward(this.#query).input;
				this.#rebuildRows(this.selectedItem?.sessionFile);
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "backspace")) {
			if (this.#query.length > 0) {
				this.#query = this.#query.slice(0, -1);
				this.#rebuildRows(this.selectedItem?.sessionFile);
				this.#tui.requestRender();
			}
			return;
		}

		if (ch) {
			this.#query += ch;
			this.#rebuildRows(this.selectedItem?.sessionFile);
			this.#tui.requestRender();
		}
	}

	#adjustScroll(listBudget: number): void {
		if (this.#rows.length === 0 || listBudget <= 0) {
			this.#scrollOffset = 0;
			return;
		}
		if (this.#selectedRowIndex < 0) {
			this.#scrollOffset = 0;
			return;
		}
		let minTop = this.#selectedRowIndex;
		if (minTop > 0 && this.#rows[minTop - 1]?.kind === "header") {
			minTop -= 1;
		}
		if (minTop < this.#scrollOffset) {
			this.#scrollOffset = minTop;
		} else if (this.#selectedRowIndex >= this.#scrollOffset + listBudget) {
			this.#scrollOffset = this.#selectedRowIndex - listBudget + 1;
		}
		const maxScroll = Math.max(0, this.#rows.length - listBudget);
		this.#scrollOffset = Math.max(0, Math.min(maxScroll, this.#scrollOffset));
	}

	#renderListRow(
		row: ListRow,
		rowIndex: number,
		width: number,
		pt: PanelTheme,
		spinnerChar?: string,
		inVisual = false,
	): string {
		if (row.kind === "header") {
			const headerLine = pt.fg("text", row.label, { bold: true });
			return padExact(headerLine, width);
		}

		const item = row.item;
		const isSelected = rowIndex === this.#selectedRowIndex;
		const spinner = spinnerChar ?? SPINNER_FRAMES[this.#spinnerFrame] ?? "⠋";
		const prog = item.progress;
		const accentRole: PanelTintRole | null =
			item.kind !== "opened" || item.isCurrent || item.isBusy
				? null
				: prog?.status === "aborted" || prog?.outcomeKind === "blocked"
					? "error"
					: prog?.outcomeKind === "needs_input"
						? "warning"
						: item.unreadDone
							? "success"
							: null;
		const formatMarker = (glyph: string, role: PanelColorRole): string =>
			isSelected
				? pt.fg(role, `›${glyph}`)
				: inVisual
					? `${pt.fg("active", "▌")}${pt.fg(role, glyph)}`
					: pt.fg(role, `${glyph} `);
		let marker: string;
		if (item.kind === "opened") {
			if (item.isCurrent) {
				marker = pt.fg("active", isSelected ? "›●" : inVisual ? "▌●" : "● ", { bold: true });
			} else if (item.isBusy) {
				marker = formatMarker(spinner, "active");
			} else if (prog?.status === "aborted" || prog?.outcomeKind === "blocked") {
				marker = formatMarker("✗", "error");
			} else if (prog?.outcomeKind === "needs_input") {
				marker = formatMarker("?", "warning");
			} else if (item.unreadDone) {
				marker = formatMarker("✓", "success");
			} else {
				marker = isSelected ? pt.fg("active", "› ", { bold: true }) : inVisual ? pt.fg("active", "▌ ") : "  ";
			}
		} else {
			marker = isSelected ? pt.fg("active", "› ", { bold: true }) : inVisual ? pt.fg("active", "▌ ") : "  ";
		}

		const rightBadges: string[] = [];
		if (prog?.pill) {
			rightBadges.push(pt.fg(resolveProgressPillRole(prog), prog.pill));
		}

		if (item.kind === "opened") {
			if (item.isCurrent) {
				rightBadges.push(pt.fg("active", "current"));
			} else if (item.isBusy) {
				rightBadges.push(pt.fg("active", prog?.status === "planning" ? "planning" : "working"));
			} else if (prog?.status === "aborted") {
				rightBadges.push(pt.fg("error", "aborted"));
				if (!item.inPool) rightBadges.push(pt.fg("muted", "pane"));
			} else if (prog?.outcomeKind === "needs_input") {
				rightBadges.push(pt.fg("warning", "need input"));
				if (!item.inPool) rightBadges.push(pt.fg("muted", "pane"));
			} else if (prog?.outcomeKind === "blocked") {
				rightBadges.push(pt.fg("error", "blocked"));
				if (!item.inPool) rightBadges.push(pt.fg("muted", "pane"));
			} else if (prog?.outcomeKind === "next_step") {
				rightBadges.push(pt.fg(item.unreadDone ? "success" : "muted", "next step"));
				if (!item.inPool) rightBadges.push(pt.fg("muted", "pane"));
			} else if (item.unreadDone) {
				rightBadges.push(pt.fg("success", "done"));
				if (!item.inPool) rightBadges.push(pt.fg("muted", "pane"));
			} else if (!item.inPool) {
				rightBadges.push(pt.fg("muted", "pane"));
			} else {
				rightBadges.push(pt.fg("muted", "idle"));
			}
			const shortDir = formatDisplayPath(item.cwd, this.#homeDir);
			const tailDir = shortDir.split("/").filter(Boolean).pop() || shortDir;
			if (item.cwd && item.cwd !== this.#currentCwd && tailDir) {
				rightBadges.push(pt.fg("muted", tailDir));
			}
		} else {
			if (prog?.status === "aborted") {
				rightBadges.push(pt.fg("error", "aborted"));
			} else if (prog?.status === "stopped") {
				rightBadges.push(pt.fg("warning", "stopped"));
			}
			const age = formatRelativeAge(item.modifiedMs);
			if (age) rightBadges.push(pt.fg("faint", age));
		}

		const rightStr = rightBadges.join(pt.fg("faint", " · "));
		const rightW = visibleWidth(rightStr);
		const leftBudget = Math.max(8, width - rightW - 2);
		const titleRole: PanelColorRole = item.kind === "opened" && item.isCurrent ? "active" : "text";
		const rawLeft = `${marker} ${pt.fg(titleRole, item.title, { bold: isSelected || accentRole !== null })}`;
		const safeLeft = truncateToWidth(rawLeft, leftBudget, "…");
		const gap = Math.max(1, width - visibleWidth(safeLeft) - rightW);
		const line = padExact(`${safeLeft}${" ".repeat(gap)}${rightStr}`, width);
		return isSelected || inVisual ? pt.bgSelected(line) : accentRole ? pt.bgTint(accentRole, line) : line;
	}

	#renderPreviewLines(width: number, height: number, pt: PanelTheme): string[] {
		if (height <= 0 || width <= 0) return [];
		if (this.#visual.active) {
			const targets = this.#getVisualTargets();
			if (targets.length > 0) {
				const openedCount = targets.filter((t) => t.kind === "opened").length;
				const runningCount = targets.filter((t) => t.kind === "opened" && t.isBusy).length;
				const closedCount = targets.length - openedCount;
				const hasCurrent = targets.some((t) => t.kind === "opened" && t.isCurrent);
				const lines: string[] = [];
				lines.push(pt.fg("active", `Visual Selection (${targets.length})`, { bold: true }));
				const countParts: string[] = [];
				if (openedCount > 0) {
					countParts.push(`${openedCount} opened${runningCount > 0 ? ` (${runningCount} running)` : ""}`);
				}
				if (closedCount > 0) countParts.push(`${closedCount} saved`);
				if (hasCurrent) countParts.push(pt.fg("warning", "includes current"));
				lines.push(truncateToWidth(pt.fg("muted", countParts.join(" · ")), width, "…"));
				if (lines.length < height) lines.push("");
				if (lines.length < height) {
					const archVerb = this.#showArchived ? "unarchive" : "archive";
					const acts = [
						`a ${archVerb}`,
						...(!this.#showArchived && openedCount > 0 ? ["x close"] : []),
						"d delete",
						"Esc/v cancel",
					];
					lines.push(truncateToWidth(pt.fg("muted", acts.join(" · ")), width, "…"));
				}
				if (lines.length < height) lines.push("");
				if (lines.length < height) {
					lines.push(pt.fg("text", `Selected (${targets.length})`, { bold: true }));
				}
				const remaining = Math.max(0, height - lines.length);
				const showCount =
					targets.length > remaining && remaining > 1 ? remaining - 1 : Math.min(targets.length, remaining);
				for (let i = 0; i < showCount; i++) {
					const t = targets[i];
					if (t) lines.push(truncateToWidth(pt.fg("muted", `• ${t.title}`), width, "…"));
				}
				if (targets.length > showCount && lines.length < height) {
					lines.push(pt.fg("faint", `+${targets.length - showCount} more`));
				}
				const padded = lines.slice(0, height).map((l) => padExact(l, width));
				while (padded.length < height) padded.push(" ".repeat(width));
				return padded;
			}
		}
		const item = this.selectedItem;
		if (!item) {
			const msg = this.#loadingSaved
				? "Loading sessions…"
				: this.#showArchived && !this.#query
					? "No archived sessions."
					: "No matching sessions.";
			const out = [padExact(pt.fg("muted", msg), width)];
			while (out.length < height) out.push(" ".repeat(width));
			return out;
		}

		const prog = item.progress ?? this.#progressByFile.get(item.sessionFile);
		const lines: string[] = [];

		const titleWrapped = wrapTextWithAnsi(item.title, width)
			.slice(0, 2)
			.map((line) => pt.fg("text", line, { bold: true }));
		lines.push(...titleWrapped);

		const statusMap: Record<SessionRunStatus, [string, PanelColorRole]> = {
			working: ["◐ Working", "active"],
			planning: ["◌ Planning", "active"],
			done: ["✓ Done", "success"],
			idle: ["○ Idle", "success"],
			aborted: ["✗ Aborted", "error"],
			stopped: ["■ Stopped", "warning"],
		};
		const statusKey: SessionRunStatus =
			prog?.status ?? (item.kind === "opened" ? (item.isBusy ? "working" : "idle") : "idle");
		const [statusText, statusRole] = statusMap[statusKey];
		const stateTag =
			item.kind === "opened" && item.isCurrent
				? pt.fg("active", "Current")
				: item.kind === "opened" && !item.isBusy && prog?.outcomeKind === "needs_input"
					? pt.fg("warning", "? Need input")
					: item.kind === "opened" && !item.isBusy && prog?.outcomeKind === "blocked"
						? pt.fg("error", "✗ Blocked")
						: pt.fg(statusRole, statusText);
		const dirLabel = pt.fg("muted", formatDisplayPath(item.cwd, this.#homeDir));
		const age = formatRelativeAge(item.modifiedMs);
		const metaParts = [stateTag, dirLabel, ...(age ? [pt.fg("faint", age)] : [])];
		lines.push(truncateToWidth(metaParts.join(pt.fg("faint", " · ")), width, "…"));

		if (lines.length < height) lines.push("");

		const goalText = prog?.goal || item.firstMessage || "(No prompt recorded yet)";
		if (lines.length < height) {
			lines.push(pt.fg("text", "Goal", { bold: true }));
			const goalMaxLines = height >= 14 ? 3 : 2;
			const goalWrapped = wrapTextWithAnsi(goalText, width)
				.slice(0, goalMaxLines)
				.map((line) => pt.fg("text", line));
			for (const gl of goalWrapped) {
				if (lines.length >= height) break;
				lines.push(gl);
			}
		}

		if (lines.length < height) lines.push("");

		if (lines.length < height) {
			const steps = prog?.steps ?? [];
			const labelPrefix = prog?.stepsFromPrevTurn ? "Last task" : "Tasks";
			const headerSuffix = steps.length > 0 ? ` (${prog?.doneCount ?? 0}/${steps.length})` : "";
			lines.push(pt.fg("text", `${labelPrefix}${headerSuffix}`, { bold: true }));

			const remaining = height - lines.length;
			if (remaining > 0) {
				if (steps.length === 0) {
					const emptyNote = prog?.cid ? "No task checklist for this turn." : "No Antigravity task data.";
					lines.push(pt.fg("faint", emptyNote));
				} else {
					const renderedSteps = this.#renderChecklistSteps(steps, width, remaining, pt);
					lines.push(...renderedSteps);
				}
			}
		}

		const padded = lines.slice(0, height).map((line) => padExact(line, width));
		while (padded.length < height) padded.push(" ".repeat(width));
		return padded;
	}

	#renderChecklistSteps(steps: readonly TaskStepItem[], width: number, budget: number, pt: PanelTheme): string[] {
		if (budget <= 0) return [];
		const stepEntries: { isActive: boolean; lines: string[] }[] = [];
		const textW = Math.max(8, width - 3);
		for (const step of steps) {
			const [mark, role, bold] =
				step.status === "completed"
					? (["✓", "success", false] as const)
					: step.status === "in_progress"
						? (["▸", "active", true] as const)
						: step.status === "failed"
							? (["✗", "error", false] as const)
							: step.status === "skipped"
								? (["–", "faint", false] as const)
								: (["○", "muted", false] as const);
			const bodyRole: PanelColorRole =
				step.status === "in_progress" ? "text" : step.status === "completed" ? "muted" : "faint";
			const wrapped = wrapTextWithAnsi(pt.fg(bodyRole, step.text, { bold }), textW);
			const lines = wrapped.map((chunk, idx) =>
				idx === 0 ? `${pt.fg(role, mark, { bold })} ${chunk}` : `  ${chunk}`,
			);
			stepEntries.push({ isActive: step.status === "in_progress", lines });
		}

		const flatAll = stepEntries.flatMap((e) => e.lines);
		if (flatAll.length <= budget) return flatAll;

		const activeIdx = stepEntries.findIndex((e) => e.isActive);
		const focusLine =
			activeIdx >= 0 ? stepEntries.slice(0, activeIdx).reduce((sum, e) => sum + e.lines.length, 0) : 0;

		if (budget <= 2) {
			const maxStart = Math.max(0, flatAll.length - budget);
			const start = Math.min(maxStart, Math.max(0, focusLine));
			return flatAll.slice(start, start + budget);
		}

		let start = Math.max(0, focusLine - Math.floor(budget / 2));
		const maxStart = Math.max(0, flatAll.length - (budget - 1));
		start = Math.min(start, maxStart);
		const hasAbove = start > 0;
		const tentativeContent = budget - (hasAbove ? 1 : 0);
		const hasBelow = start + tentativeContent < flatAll.length;
		const contentCount = Math.max(1, budget - (hasAbove ? 1 : 0) - (hasBelow ? 1 : 0));
		const end = Math.min(flatAll.length, start + contentCount);

		const out: string[] = [];
		if (hasAbove) out.push(pt.fg("faint", `↑ ${start} earlier lines`));
		out.push(...flatAll.slice(start, end));
		if (end < flatAll.length && out.length < budget) {
			out.push(pt.fg("faint", `↓ ${flatAll.length - end} more lines`));
		}
		return out.slice(0, budget);
	}

	#renderWebChatRow(
		item: GeminiWebChatSummary,
		isSelected: boolean,
		showAccount: boolean,
		width: number,
		pt: PanelTheme,
		spinnerChar: string,
	): string {
		const cursor = isSelected ? pt.fg("active", "›", { bold: true }) : " ";
		const statusMark = item.inProgress ? pt.fg("active", spinnerChar) : item.isPinned ? pt.fg("warning", "★") : " ";
		const rightBadges: string[] = [];
		const matFile = item.materializedSessionFile;
		if (matFile) {
			const norm = normalizeSessionPath(matFile);
			const isLive = this.#live.some((hb) => this.#sameSessionFile(hb.sessionFile, matFile, norm));
			rightBadges.push(isLive ? pt.fg("success", "[live]") : pt.fg("muted", "[saved]"));
		}
		if (showAccount) {
			rightBadges.push(pt.fg("muted", `/u/${item.account}`));
		}
		if (item.timestamp > 0) {
			const tsMs = item.timestamp > 1e12 ? item.timestamp : item.timestamp * 1000;
			const age = formatRelativeAge(tsMs);
			if (age) rightBadges.push(pt.fg("faint", age));
		}
		const rightStr = rightBadges.join(pt.fg("faint", " · "));
		const rightW = visibleWidth(rightStr);
		const leftBudget = Math.max(8, width - rightW - (rightW > 0 ? 2 : 0));
		const title = sanitizeWebText(item.title).trim() || sanitizeWebText(item.cid);
		const rawLeft = `${cursor}${statusMark} ${pt.fg("text", title, { bold: isSelected })}`;
		const safeLeft = truncateToWidth(rawLeft, leftBudget, "…");
		const gap = rightW > 0 ? Math.max(1, width - visibleWidth(safeLeft) - rightW) : 0;
		const line = padExact(`${safeLeft}${" ".repeat(gap)}${rightStr}`, width);
		return isSelected ? pt.bgSelected(line) : line;
	}

	#renderWebChatPreviewLines(
		item: GeminiWebChatSummary | undefined,
		mode: Extract<InputMode, { kind: "web-chats" }>,
		width: number,
		height: number,
		pt: PanelTheme,
	): string[] {
		if (height <= 0 || width <= 0) return [];
		if (!item) {
			const msg = mode.loading
				? "Loading Gemini Web chats…"
				: mode.error
					? sanitizeWebText(mode.error)
					: "No matching web chats.";
			const out = [padExact(pt.fg(mode.error ? "warning" : "muted", msg), width)];
			while (out.length < height) out.push(" ".repeat(width));
			return out;
		}
		const lines: string[] = [];
		const titleLines = wrapTextWithAnsi(sanitizeWebText(item.title).trim() || sanitizeWebText(item.cid), width)
			.slice(0, 2)
			.map((line) => pt.fg("text", line, { bold: true }));
		lines.push(...titleLines);

		const stateParts: string[] = [`/u/${item.account}`];
		if (item.inProgress) stateParts.push(pt.fg("active", "in progress"));
		if (item.isPinned) stateParts.push(pt.fg("warning", "pinned"));
		const cleanModel = sanitizeWebText(item.model).trim();
		if (cleanModel) stateParts.push(pt.fg("muted", cleanModel));
		lines.push(truncateToWidth(stateParts.join(pt.fg("faint", " · ")), width, "…"));

		if (lines.length < height) lines.push("");
		if (lines.length < height) {
			lines.push(truncateToWidth(pt.fg("muted", `CID: ${sanitizeWebText(item.cid)}`), width, "…"));
		}
		if (lines.length < height) {
			const shortTarget = formatDisplayPath(mode.targetCwd, this.#homeDir);
			lines.push(truncateToWidth(pt.fg("muted", `Target: ${shortTarget}`), width, "…"));
		}
		const matFile = item.materializedSessionFile;
		if (matFile && lines.length < height) {
			const norm = normalizeSessionPath(matFile);
			const isLive = this.#live.some((hb) => this.#sameSessionFile(hb.sessionFile, matFile, norm));
			lines.push(
				truncateToWidth(
					pt.fg(
						isLive ? "success" : "muted",
						isLive ? "Open in a live Pi pane" : "Saved locally (resumes on Enter)",
					),
					width,
					"…",
				),
			);
		}
		const errKeys = Object.keys(mode.errorsByAccount);
		if (errKeys.length > 0 && lines.length < height) {
			lines.push("");
			if (lines.length < height) {
				lines.push(
					truncateToWidth(
						pt.fg("warning", `Account errors: ${errKeys.map((k) => `/u/${sanitizeWebText(k)}`).join(", ")}`),
						width,
						"…",
					),
				);
			}
		}

		const padded = lines.slice(0, height).map((line) => padExact(line, width));
		while (padded.length < height) padded.push(" ".repeat(width));
		return padded;
	}

	#renderFolderRow(candidate: FolderCandidate, isSelected: boolean, width: number, pt: PanelTheme): string {
		const marker = isSelected ? pt.fg("active", "› ", { bold: true }) : "  ";
		let badge: string;
		if (candidate.cwd === this.#currentCwd) {
			badge = pt.fg("active", "current");
		} else if (candidate.sessionCount > 0) {
			badge = pt.fg("muted", `${candidate.sessionCount} sess`);
		} else if (candidate.source === "path") {
			badge = pt.fg("active", "path");
		} else {
			badge = pt.fg("success", "new");
		}
		const badgeW = visibleWidth(badge);
		const leftBudget = Math.max(8, width - badgeW - 2);
		const titleRole: PanelColorRole = candidate.cwd === this.#currentCwd ? "active" : "text";
		const rawLeft = `${marker}${pt.fg(titleRole, candidate.displayPath, { bold: isSelected })}`;
		const safeLeft = truncateToWidth(rawLeft, leftBudget, "…");
		const gap = Math.max(1, width - visibleWidth(safeLeft) - badgeW);
		const line = padExact(`${safeLeft}${" ".repeat(gap)}${badge}`, width);
		return isSelected ? pt.bgSelected(line) : line;
	}

	#renderFolderPreviewLines(
		folder: FolderCandidate | undefined,
		width: number,
		height: number,
		pt: PanelTheme,
	): string[] {
		if (height <= 0 || width <= 0) return [];
		if (!folder) {
			const out = [padExact(pt.fg("muted", "Type an existing path or filter folders."), width)];
			while (out.length < height) out.push(" ".repeat(width));
			return out;
		}

		const lines: string[] = [];
		const pathLines = wrapTextWithAnsi(folder.displayPath, width)
			.slice(0, 2)
			.map((line) => pt.fg("text", line, { bold: true }));
		lines.push(...pathLines);

		const markers = detectProjectMarkers(folder.cwd);
		const markerText = markers.length > 0 ? markers.join(" · ") : "No project markers found";
		lines.push(truncateToWidth(pt.fg("muted", markerText), width, "…"));

		if (lines.length < height) {
			const inHome = isHomeDir(folder.cwd, this.#homeDir);
			const statusLine = inHome
				? pt.fg("warning", "Home folder — agy skips project memory & rules")
				: pt.fg("success", "agy loads project rules & memory from here");
			lines.push(truncateToWidth(statusLine, width, "…"));
		}

		if (lines.length < height) lines.push("");

		if (lines.length < height) {
			lines.push(pt.fg("text", `Recent sessions (${folder.sessionCount})`, { bold: true }));
			if (folder.recentTitles.length === 0) {
				if (lines.length < height) {
					lines.push(pt.fg("faint", "No saved sessions in this folder yet."));
				}
			} else {
				for (const title of folder.recentTitles.slice(0, 4)) {
					if (lines.length >= height) break;
					lines.push(truncateToWidth(pt.fg("muted", `• ${title}`), width, "…"));
				}
			}
		}

		const padded = lines.slice(0, height).map((line) => padExact(line, width));
		while (padded.length < height) padded.push(" ".repeat(width));
		return padded;
	}

	render(width: number): string[] {
		const renderWidth = Math.max(20, width);
		const termRows = this.#tui?.terminal?.rows ?? 32;
		const maxOverlayRows = Math.max(8, Math.floor(termRows * 0.84));
		const pt = createPanelTheme(this.#getTheme());
		const cacheKey = `${renderWidth}|${termRows}|${pt.signature}|${this.#stateVersion}`;
		const spinner = SPINNER_FRAMES[this.#spinnerFrame] ?? "⠋";

		if (this.#cachedLines && this.#cachedKey === cacheKey) {
			if (this.#cachedSpinnerFrame !== this.#spinnerFrame && this.#cachedBusyRows.length > 0) {
				for (const updater of this.#cachedBusyRows) {
					this.#cachedLines[updater.lineIndex] = updater.renderLine(spinner);
				}
				this.#cachedSpinnerFrame = this.#spinnerFrame;
			}
			return this.#cachedLines;
		}

		const innerW = Math.max(1, renderWidth - 4);

		const topBorder = pt.paintSurface("modal", pt.fg("border", `╭${"─".repeat(Math.max(0, renderWidth - 2))}╮`));
		const botBorder = pt.paintSurface("modal", pt.fg("border", `╰${"─".repeat(Math.max(0, renderWidth - 2))}╯`));
		const divider = pt.paintSurface("modal", pt.fg("border", `├${"─".repeat(Math.max(0, renderWidth - 2))}┤`));

		this.#rowHitMap.clear();
		this.#folderRowHitMap.clear();
		this.#webChatRowHitMap.clear();
		const busyRows: Array<{ lineIndex: number; renderLine: (s: string) => string }> = [];
		const bodyBudget = Math.max(1, maxOverlayRows - 7);
		const wide = renderWidth >= 96;
		const listStartY = 4; // 0:top, 1:header, 2:search, 3:divider

		if (this.#inputMode?.kind === "web-chats") {
			const mode = this.#inputMode;
			const acctLabel = mode.accountFilter === null ? "All" : `/u/${mode.accountFilter}`;
			const statusLabel = mode.loading ? "syncing…" : mode.fromCache ? "cached" : "live";
			const shortTarget = formatDisplayPath(mode.targetCwd, this.#homeDir);
			const tailTarget = shortTarget.split("/").filter(Boolean).pop() || shortTarget;
			const titleLeft = `${pt.fg("title", "Gemini Web Chats", { bold: true })} ${pt.fg("active", `[${acctLabel}]`)}`;
			const titleRight = pt.fg("muted", `${statusLabel} · in ${tailTarget}`);
			const headerGap = Math.max(1, innerW - visibleWidth(titleLeft) - visibleWidth(titleRight));
			const headerLine = paintRow(`${titleLeft}${" ".repeat(headerGap)}${titleRight}`, renderWidth, pt);

			const searchPrompt = mode.searchMode
				? `${pt.fg("active", "/ ")}${pt.fg("text", mode.query)}${pt.fg("active", "_")}`
				: mode.query
					? `${pt.fg("muted", "Filter: ")}${pt.fg("text", mode.query)}${pt.fg("faint", "  (/ edit · Esc clear)")}`
					: `${pt.fg("muted", "Search: ")}${pt.fg("faint", "press / to filter")}`;
			const searchLine = paintRow(searchPrompt, renderWidth, pt);

			const bodyLines: string[] = [];
			const selectedChat = mode.filtered[mode.selectedIndex];
			const showAccount = mode.accountFilter === null;
			const emptyMsg = mode.loading
				? "Loading Gemini Web chats…"
				: mode.error
					? mode.error
					: "No matching web chats.";

			if (wide) {
				const leftW = Math.max(28, Math.floor((innerW - 3) * 0.54));
				const rightW = Math.max(18, innerW - 3 - leftW);
				this.#listPaneMaxX = 2 + leftW;
				if (mode.filtered.length === 0 || bodyBudget <= 0) {
					mode.scrollOffset = 0;
				} else {
					if (mode.selectedIndex < mode.scrollOffset) mode.scrollOffset = mode.selectedIndex;
					else if (mode.selectedIndex >= mode.scrollOffset + bodyBudget)
						mode.scrollOffset = mode.selectedIndex - bodyBudget + 1;
					const maxScroll = Math.max(0, mode.filtered.length - bodyBudget);
					mode.scrollOffset = Math.max(0, Math.min(maxScroll, mode.scrollOffset));
				}
				const previewLines = this.#renderWebChatPreviewLines(selectedChat, mode, rightW, bodyBudget, pt);
				const sep = pt.fg("divider", " │ ");

				for (let i = 0; i < bodyBudget; i++) {
					const idx = mode.scrollOffset + i;
					const chat = mode.filtered[idx];
					let leftText: string;
					if (chat) {
						this.#webChatRowHitMap.set(listStartY + i, idx);
						leftText = this.#renderWebChatRow(chat, idx === mode.selectedIndex, showAccount, leftW, pt, spinner);
					} else if (i === 0 && mode.filtered.length === 0) {
						leftText = padExact(pt.fg(mode.error ? "warning" : "muted", emptyMsg), leftW);
					} else {
						leftText = " ".repeat(leftW);
					}
					const rightText = previewLines[i] ?? " ".repeat(rightW);
					bodyLines.push(paintRow(`${leftText}${sep}${rightText}`, renderWidth, pt));
				}
			} else {
				this.#listPaneMaxX = renderWidth;
				const showPreview = bodyBudget >= 3;
				const listBudget = showPreview ? Math.max(1, Math.floor((bodyBudget - 1) * 0.54)) : bodyBudget;
				const previewBudget = showPreview ? Math.max(1, bodyBudget - 1 - listBudget) : 0;
				if (mode.filtered.length === 0 || listBudget <= 0) {
					mode.scrollOffset = 0;
				} else {
					if (mode.selectedIndex < mode.scrollOffset) mode.scrollOffset = mode.selectedIndex;
					else if (mode.selectedIndex >= mode.scrollOffset + listBudget)
						mode.scrollOffset = mode.selectedIndex - listBudget + 1;
					const maxScroll = Math.max(0, mode.filtered.length - listBudget);
					mode.scrollOffset = Math.max(0, Math.min(maxScroll, mode.scrollOffset));
				}
				for (let i = 0; i < listBudget; i++) {
					const idx = mode.scrollOffset + i;
					const chat = mode.filtered[idx];
					let lineText: string;
					if (chat) {
						this.#webChatRowHitMap.set(listStartY + i, idx);
						lineText = this.#renderWebChatRow(chat, idx === mode.selectedIndex, showAccount, innerW, pt, spinner);
					} else if (i === 0 && mode.filtered.length === 0) {
						lineText = padExact(pt.fg(mode.error ? "warning" : "muted", emptyMsg), innerW);
					} else {
						lineText = " ".repeat(innerW);
					}
					bodyLines.push(paintRow(lineText, renderWidth, pt));
				}
				if (showPreview && previewBudget > 0) {
					bodyLines.push(divider);
					const previewLines = this.#renderWebChatPreviewLines(selectedChat, mode, innerW, previewBudget, pt);
					for (const pl of previewLines) {
						bodyLines.push(paintRow(pl, renderWidth, pt));
					}
				}
			}

			const exitHint = this.#startedInWebChatsMode ? "Esc/q close" : "Esc back";
			const errKeys = Object.keys(mode.errorsByAccount);
			const footerContent = this.#notice
				? pt.fg("warning", this.#notice)
				: mode.error
					? pt.fg("warning", `${mode.error}  (r retry · ${exitHint})`)
					: mode.searchMode
						? pt.fg(
								"muted",
								renderWidth >= 78
									? "Type to filter  ↑↓ move  Tab acct  Enter lock  Esc clear"
									: "Type to filter  ↑↓ move  Enter lock  Esc clear",
							)
						: errKeys.length > 0 && renderWidth >= 78
							? pt.fg(
									"warning",
									`Partial error: ${errKeys.map((k) => `/u/${k}`).join(", ")} · r refresh · ${exitHint}`,
								)
							: pt.fg(
									"muted",
									renderWidth >= 86
										? `j/k move  / search  Tab acct  r refresh  o folder  Enter open  ${exitHint}`
										: `j/k move  / search  r refresh  Enter open  ${exitHint}`,
								);
			const footerLine = paintRow(footerContent, renderWidth, pt);

			const renderedWeb = [topBorder, headerLine, searchLine, divider, ...bodyLines, divider, footerLine, botBorder];
			this.#cachedKey = cacheKey;
			this.#cachedSpinnerFrame = this.#spinnerFrame;
			this.#cachedBusyRows = [];
			this.#cachedLines = renderedWeb;
			return renderedWeb;
		}

		if (this.#inputMode?.kind === "pick-folder") {
			const mode = this.#inputMode;
			const titleLeft = pt.fg("title", "New Session · Project Folder", { bold: true });
			const titleRight = pt.fg("muted", `${mode.filtered.length} folders`);
			const headerGap = Math.max(1, innerW - visibleWidth(titleLeft) - visibleWidth(titleRight));
			const headerLine = paintRow(`${titleLeft}${" ".repeat(headerGap)}${titleRight}`, renderWidth, pt);

			const searchPrompt = mode.searchMode
				? `${pt.fg("active", "/ ")}${pt.fg("text", mode.query)}${pt.fg("active", "_")}`
				: mode.query
					? `${pt.fg("muted", "Folder: ")}${pt.fg("text", mode.query)}${pt.fg("faint", "  (/ edit · Esc clear)")}`
					: `${pt.fg("muted", "Folder: ")}${pt.fg("faint", "press / to filter or enter path")}`;
			const searchLine = paintRow(searchPrompt, renderWidth, pt);

			const bodyLines: string[] = [];
			const selectedFolder = mode.filtered[mode.selectedIndex];

			if (wide) {
				const leftW = Math.max(28, Math.floor((innerW - 3) * 0.54));
				const rightW = Math.max(18, innerW - 3 - leftW);
				this.#listPaneMaxX = 2 + leftW;
				if (mode.filtered.length === 0 || bodyBudget <= 0) {
					mode.scrollOffset = 0;
				} else {
					if (mode.selectedIndex < mode.scrollOffset) mode.scrollOffset = mode.selectedIndex;
					else if (mode.selectedIndex >= mode.scrollOffset + bodyBudget)
						mode.scrollOffset = mode.selectedIndex - bodyBudget + 1;
					const maxScroll = Math.max(0, mode.filtered.length - bodyBudget);
					mode.scrollOffset = Math.max(0, Math.min(maxScroll, mode.scrollOffset));
				}
				const previewLines = this.#renderFolderPreviewLines(selectedFolder, rightW, bodyBudget, pt);
				const sep = pt.fg("divider", " │ ");

				for (let i = 0; i < bodyBudget; i++) {
					const idx = mode.scrollOffset + i;
					const candidate = mode.filtered[idx];
					let leftText: string;
					if (candidate) {
						this.#folderRowHitMap.set(listStartY + i, idx);
						leftText = this.#renderFolderRow(candidate, idx === mode.selectedIndex, leftW, pt);
					} else if (i === 0 && mode.filtered.length === 0) {
						leftText = padExact(pt.fg("muted", "No matching folders."), leftW);
					} else {
						leftText = " ".repeat(leftW);
					}
					const rightText = previewLines[i] ?? " ".repeat(rightW);
					bodyLines.push(paintRow(`${leftText}${sep}${rightText}`, renderWidth, pt));
				}
			} else {
				this.#listPaneMaxX = renderWidth;
				const showPreview = bodyBudget >= 3;
				const listBudget = showPreview ? Math.max(1, Math.floor((bodyBudget - 1) * 0.54)) : bodyBudget;
				const previewBudget = showPreview ? Math.max(1, bodyBudget - 1 - listBudget) : 0;
				if (mode.filtered.length === 0 || listBudget <= 0) {
					mode.scrollOffset = 0;
				} else {
					if (mode.selectedIndex < mode.scrollOffset) mode.scrollOffset = mode.selectedIndex;
					else if (mode.selectedIndex >= mode.scrollOffset + listBudget)
						mode.scrollOffset = mode.selectedIndex - listBudget + 1;
					const maxScroll = Math.max(0, mode.filtered.length - listBudget);
					mode.scrollOffset = Math.max(0, Math.min(maxScroll, mode.scrollOffset));
				}
				for (let i = 0; i < listBudget; i++) {
					const idx = mode.scrollOffset + i;
					const candidate = mode.filtered[idx];
					let lineText: string;
					if (candidate) {
						this.#folderRowHitMap.set(listStartY + i, idx);
						lineText = this.#renderFolderRow(candidate, idx === mode.selectedIndex, innerW, pt);
					} else if (i === 0 && mode.filtered.length === 0) {
						lineText = padExact(pt.fg("muted", "No matching folders."), innerW);
					} else {
						lineText = " ".repeat(innerW);
					}
					bodyLines.push(paintRow(lineText, renderWidth, pt));
				}
				if (showPreview && previewBudget > 0) {
					bodyLines.push(divider);
					const previewLines = this.#renderFolderPreviewLines(selectedFolder, innerW, previewBudget, pt);
					for (const pl of previewLines) {
						bodyLines.push(paintRow(pl, renderWidth, pt));
					}
				}
			}

			const exitHint = this.#startedInFolderMode ? "Esc/q close" : "Esc back";
			const footerContent = this.#notice
				? pt.fg("warning", this.#notice)
				: mode.searchMode
					? pt.fg(
							"muted",
							renderWidth >= 78
								? "Type path/filter  ↑↓ move  Tab drill in  Enter lock  Esc clear"
								: "Type path/filter  ↑↓ move  Enter lock  Esc clear",
						)
					: pt.fg(
							"muted",
							renderWidth >= 86
								? `j/k move  Tab drill in  / search  o sessions  Enter open  ${exitHint}`
								: `j/k move  / search  o sessions  Enter open  ${exitHint}`,
						);
			const footerLine = paintRow(footerContent, renderWidth, pt);

			const renderedFolder = [
				topBorder,
				headerLine,
				searchLine,
				divider,
				...bodyLines,
				divider,
				footerLine,
				botBorder,
			];
			this.#cachedKey = cacheKey;
			this.#cachedSpinnerFrame = this.#spinnerFrame;
			this.#cachedBusyRows = [];
			this.#cachedLines = renderedFolder;
			return renderedFolder;
		}

		const liveCount = this.#catalog.opened.length;
		const savedCount = this.#catalog.previousGroups.reduce((sum, g) => sum + g.items.length, 0);
		const archivedSuffix = this.#catalog.archivedCount > 0 ? ` · ${this.#catalog.archivedCount} archived` : "";
		const modeNote = this.#inTmux
			? `${liveCount} opened · ${savedCount} saved${archivedSuffix}`
			: `outside tmux (switch stops active)${archivedSuffix}`;
		const titleLeft = pt.fg("title", this.#showArchived ? "Archived Sessions" : "Sessions", { bold: true });
		const rightStatusText = this.#showArchived ? `${this.#catalog.archivedCount} archived` : modeNote;
		const titleRight = isHomeDir(this.#currentCwd, this.#homeDir)
			? `${pt.fg("warning", "⚠ in ~ · ")}${pt.fg("muted", rightStatusText)}`
			: pt.fg("muted", rightStatusText);
		const headerGap = Math.max(1, innerW - visibleWidth(titleLeft) - visibleWidth(titleRight));
		const headerLine = paintRow(`${titleLeft}${" ".repeat(headerGap)}${titleRight}`, renderWidth, pt);

		const searchPrompt = this.#searchMode
			? `${pt.fg("active", "/ ")}${pt.fg("text", this.#query)}${pt.fg("active", "_")}`
			: this.#query
				? `${pt.fg("muted", "Filter: ")}${pt.fg("text", this.#query)}${pt.fg("faint", "  (/ edit · Esc clear)")}`
				: `${pt.fg("muted", "Search: ")}${pt.fg("faint", "press / to filter")}`;
		const searchLine = paintRow(searchPrompt, renderWidth, pt);

		const bodyLines: string[] = [];
		const visualRowSet = this.#getVisualRowIndices();
		const emptyListMsg = this.#loadingSaved
			? "Loading sessions…"
			: this.#showArchived && !this.#query
				? "No archived sessions."
				: "No sessions match.";

		if (wide) {
			const leftW = Math.max(28, Math.floor((innerW - 3) * 0.54));
			const rightW = Math.max(18, innerW - 3 - leftW);
			this.#listPaneMaxX = 2 + leftW;
			this.#adjustScroll(bodyBudget);
			const previewLines = this.#renderPreviewLines(rightW, bodyBudget, pt);
			const sep = pt.fg("divider", " │ ");

			for (let i = 0; i < bodyBudget; i++) {
				const rowIdx = this.#scrollOffset + i;
				const row = this.#rows[rowIdx];
				const rightText = previewLines[i] ?? " ".repeat(rightW);
				if (row) {
					if (row.kind === "session") this.#rowHitMap.set(listStartY + i, rowIdx);
					const inVis = visualRowSet.has(rowIdx);
					const renderFullRow = (spinChar: string) => {
						const leftText = this.#renderListRow(row, rowIdx, leftW, pt, spinChar, inVis);
						return paintRow(`${leftText}${sep}${rightText}`, renderWidth, pt);
					};
					if (row.kind === "session" && row.item.kind === "opened" && !row.item.isCurrent && row.item.isBusy) {
						busyRows.push({ lineIndex: listStartY + i, renderLine: renderFullRow });
					}
					bodyLines.push(renderFullRow(spinner));
				} else if (i === 0 && this.#rows.length === 0) {
					const leftText = padExact(pt.fg("muted", emptyListMsg), leftW);
					bodyLines.push(paintRow(`${leftText}${sep}${rightText}`, renderWidth, pt));
				} else {
					const leftText = " ".repeat(leftW);
					bodyLines.push(paintRow(`${leftText}${sep}${rightText}`, renderWidth, pt));
				}
			}
		} else {
			this.#listPaneMaxX = renderWidth;
			const showPreview = bodyBudget >= 3;
			const listBudget = showPreview ? Math.max(1, Math.floor((bodyBudget - 1) * 0.54)) : bodyBudget;
			const previewBudget = showPreview ? Math.max(1, bodyBudget - 1 - listBudget) : 0;
			this.#adjustScroll(listBudget);
			for (let i = 0; i < listBudget; i++) {
				const rowIdx = this.#scrollOffset + i;
				const row = this.#rows[rowIdx];
				if (row) {
					if (row.kind === "session") this.#rowHitMap.set(listStartY + i, rowIdx);
					const inVis = visualRowSet.has(rowIdx);
					const renderFullRow = (spinChar: string) =>
						paintRow(this.#renderListRow(row, rowIdx, innerW, pt, spinChar, inVis), renderWidth, pt);
					if (row.kind === "session" && row.item.kind === "opened" && !row.item.isCurrent && row.item.isBusy) {
						busyRows.push({ lineIndex: listStartY + i, renderLine: renderFullRow });
					}
					bodyLines.push(renderFullRow(spinner));
				} else if (i === 0 && this.#rows.length === 0) {
					bodyLines.push(paintRow(padExact(pt.fg("muted", emptyListMsg), innerW), renderWidth, pt));
				} else {
					bodyLines.push(paintRow(" ".repeat(innerW), renderWidth, pt));
				}
			}
			if (showPreview && previewBudget > 0) {
				bodyLines.push(divider);
				const previewLines = this.#renderPreviewLines(innerW, previewBudget, pt);
				for (const pl of previewLines) {
					bodyLines.push(paintRow(pl, renderWidth, pt));
				}
			}
		}

		let footerContent: string;
		if (this.#inputMode?.kind === "rename") {
			footerContent = `${pt.fg("active", "Rename: ")}${pt.fg("text", this.#inputMode.draft)}${pt.fg("active", "_")}  ${pt.fg("faint", "(Enter save · Esc cancel)")}`;
		} else if (this.#inputMode?.kind === "confirm-action") {
			const { action, targets } = this.#inputMode;
			const verb = action === "delete" ? "delete" : action === "close" ? "close" : "archive";
			const confirmHint = `Enter/y ${verb} · Esc/n cancel`;
			const promptRole: PanelColorRole = action === "delete" ? "error" : "warning";
			if (targets.length === 1 && targets[0]) {
				const target = targets[0];
				const prefix =
					action === "delete"
						? target.kind === "opened" && target.isBusy
							? "Stop & delete running "
							: target.kind === "opened" && target.isCurrent
								? "Close & delete current "
								: target.kind === "opened"
									? "Close & delete "
									: "Delete "
						: action === "close"
							? "Stop & close running "
							: "Stop & archive running ";
				const maxTitleW = Math.max(8, innerW - visibleWidth(`${prefix}""?  `) - visibleWidth(confirmHint));
				const safeTitle = truncateToWidth(target.title, maxTitleW, "…");
				footerContent = `${pt.fg(promptRole, `${prefix}"${safeTitle}"?`)}  ${pt.fg("muted", confirmHint)}`;
			} else {
				const runningCount = targets.filter((t) => t.kind === "opened" && t.isBusy).length;
				const hasCurrent = targets.some((t) => t.kind === "opened" && t.isCurrent);
				const details = [
					...(runningCount > 0 ? [`${runningCount} running`] : []),
					...(hasCurrent ? ["includes current"] : []),
				];
				const detailSuffix = details.length > 0 ? ` (${details.join(", ")})` : "";
				const titleVerb =
					action === "delete"
						? "Delete"
						: action === "close"
							? "Close"
							: this.#showArchived
								? "Unarchive"
								: "Archive";
				footerContent = `${pt.fg(promptRole, `${titleVerb} ${targets.length} sessions${detailSuffix}?`)}  ${pt.fg("muted", confirmHint)}`;
			}
		} else if (this.#notice) {
			footerContent = pt.fg("warning", this.#notice);
		} else if (this.#searchMode) {
			footerContent = pt.fg(
				"muted",
				renderWidth >= 78
					? "Type to filter  ↑↓ move  Tab section  Enter lock  Esc clear"
					: "Type to filter  ↑↓ move  Enter lock  Esc clear",
			);
		} else if (this.#visual.active) {
			const visCount = this.#getVisualTargets().length;
			const archLabel = this.#showArchived ? "unarchive" : "archive";
			const closePart = this.#showArchived ? "" : "  x close";
			footerContent = pt.fg(
				"muted",
				renderWidth >= 88
					? `-- VISUAL (${visCount}) --  j/k extend  a ${archLabel}${closePart}  d delete  Esc/v cancel`
					: `-- VISUAL (${visCount}) --  a ${archLabel}${closePart}  d delete  Esc/v cancel`,
			);
		} else if (this.#showArchived) {
			footerContent = pt.fg(
				"muted",
				renderWidth >= 92
					? "j/k move  / search  a unarchive  d delete  A active  Enter open  Esc back"
					: "j/k move  / search  a unarchive  d delete  Enter open  Esc back",
			);
		} else {
			const hint =
				renderWidth >= 134
					? "j/k move  Tab section  / search  v select  n new  o folder  w web  r rename  x close  a archive  d delete  Enter switch  Esc/q close"
					: renderWidth >= 130
						? "j/k move  Tab section  / search  v select  n new  o folder  r rename  x close  a archive  d delete  Enter switch  Esc/q close"
						: renderWidth >= 110
							? "j/k move  / search  n new  o folder  w web  x close  a archive  d delete  Esc/q close"
							: renderWidth >= 96
								? "j/k move  / search  n new  o folder  x close  a archive  d delete  Esc/q close"
								: "j/k move  / search  n new  o folder  x close  d delete  Esc/q close";
			footerContent = pt.fg("muted", hint);
		}
		const footerLine = paintRow(footerContent, renderWidth, pt);

		const rendered = [topBorder, headerLine, searchLine, divider, ...bodyLines, divider, footerLine, botBorder];
		this.#cachedKey = cacheKey;
		this.#cachedSpinnerFrame = this.#spinnerFrame;
		this.#cachedBusyRows = busyRows;
		this.#cachedLines = rendered;
		return rendered;
	}
}
