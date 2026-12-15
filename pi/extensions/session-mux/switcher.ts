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
import { createPanelTheme, type PanelColorRole, type PanelTheme, SAFE_RESET } from "../_shared/panel-theme.ts";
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
	type SessionCatalog,
	type SessionProgress,
	type SessionProgressCache,
	type SessionRunStatus,
	type TaskStepItem,
} from "./progress.ts";

const SPINNER_FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

function padExact(content: string, targetWidth: number): string {
	if (targetWidth <= 0) return "";
	const safe = truncateToWidth(content, targetWidth, "…").replaceAll("\x1b[0m", SAFE_RESET);
	const pad = Math.max(0, targetWidth - visibleWidth(safe));
	return `${safe}${" ".repeat(pad)}`;
}

function paintRow(content: string, width: number, pt: PanelTheme): string {
	const innerW = Math.max(1, width - 4);
	const border = pt.fg("border", "│");
	return `${border} ${padExact(content, innerW)} ${border}\x1b[0m`;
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

type InputMode =
	| null
	| { kind: "rename"; target: CatalogSessionItem; draft: string }
	| { kind: "confirm-action"; action: "delete" | "close" | "archive"; target: CatalogSessionItem }
	| {
			kind: "pick-folder";
			query: string;
			searchMode: boolean;
			selectedIndex: number;
			scrollOffset: number;
			candidates: FolderCandidate[];
			filtered: FolderCandidate[];
	  };

export type SwitcherAction =
	| { kind: "select"; item: CatalogSessionItem }
	| { kind: "new-in-dir"; cwd: string }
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
	initialSavedSessions?: SessionInfo[];
	initialArchivedFiles?: ReadonlySet<string>;
	initialMode?: "sessions" | "pick-folder";
	projectRoots?: readonly string[];
	onRename: (item: CatalogSessionItem, nextName: string) => Promise<void> | void;
	onArchiveChange?: (archivedFiles: ReadonlySet<string>) => Promise<void> | void;
	onCloseSession?: (
		item: OpenedSessionItem,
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
	#onRename: (item: CatalogSessionItem, nextName: string) => Promise<void> | void;
	#onArchiveChange?: (archivedFiles: ReadonlySet<string>) => Promise<void> | void;
	#onCloseSession?: (
		item: OpenedSessionItem,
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

	#live: SessionHeartbeat[] = [];
	#poolPanes = new Set<string>();
	#savedSessions: SessionInfo[] = [];
	#archivedFiles = new Set<string>();
	#showArchived = false;
	#loadingSaved = true;
	#deleteInFlight = false;
	#deletingFiles = new Set<string>();
	#progressByFile = new Map<string, SessionProgress>();
	#catalog: SessionCatalog = { opened: [], previousGroups: [], archivedCount: 0 };
	#rows: ListRow[] = [];
	#selectedRowIndex = -1;
	#scrollOffset = 0;
	#query = "";
	#searchMode = false;
	#inputMode: InputMode = null;
	#notice: string | null = null;
	#spinnerFrame = 0;
	#disposed = false;
	#refreshInFlight = false;
	#refreshTimer: ReturnType<typeof setInterval> | undefined;
	#spinnerTimer: ReturnType<typeof setInterval> | undefined;
	#rowHitMap = new Map<number, number>();
	#folderRowHitMap = new Map<number, number>();
	#listPaneMaxX = Number.POSITIVE_INFINITY;
	#lastClick: { rowIndex: number; at: number } | null = null;
	#lastFolderClick: { idx: number; at: number } | null = null;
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
		}
		void this.#initializeAsync().catch(() => {});

		if (!opts.disableTimers) {
			this.#refreshTimer = setInterval(() => {
				if (this.#disposed) return;
				this.#refreshLiveOnly();
			}, 1000);
			if (typeof this.#refreshTimer.unref === "function") this.#refreshTimer.unref();

			this.#spinnerTimer = setInterval(() => {
				if (this.#disposed) return;
				if (!this.#live.some((hb) => hb.busy)) return;
				this.#spinnerFrame = (this.#spinnerFrame + 1) % SPINNER_FRAMES.length;
				this.#tui.requestRender();
			}, 110);
			if (typeof this.#spinnerTimer.unref === "function") this.#spinnerTimer.unref();
		}
	}

	#markDirtyAndRender(): void {
		this.#stateVersion += 1;
		this.#tui.requestRender();
	}

	async #initializeAsync(): Promise<void> {
		this.#refreshInFlight = true;
		try {
			if (this.#loadingSaved) {
				try {
					this.#savedSessions = await this.#loadSavedSessions();
				} catch {
					this.#savedSessions = [];
				} finally {
					this.#loadingSaved = false;
					this.#stateVersion += 1;
				}
				if (this.#disposed) return;
				this.#rebuildRows(this.selectedItem?.sessionFile);
				if (this.#inputMode?.kind === "pick-folder") {
					this.#enterFolderPicker(
						this.#inputMode.query,
						this.#inputMode.filtered[this.#inputMode.selectedIndex]?.cwd,
						this.#inputMode.searchMode,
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

	#computeLiveSig(live: readonly SessionHeartbeat[], poolPanes: ReadonlySet<string>): string {
		return `${[...poolPanes].sort().join(",")}::${live
			.map((hb) => `${hb.paneId}:${hb.sessionFile}:${hb.busy ? 1 : 0}:${hb.label ?? ""}`)
			.join("|")}`;
	}

	#refreshLiveOnly(): void {
		const snap = this.#loadLive();
		const nextSig = this.#computeLiveSig(snap.live, snap.poolPanes);
		const liveChanged = nextSig !== this.#lastLiveSig;
		this.#lastLiveSig = nextSig;
		this.#live = snap.live;
		this.#poolPanes = snap.poolPanes;
		if (liveChanged) {
			this.#rebuildRows(this.selectedItem?.sessionFile);
		}
		if (this.#refreshInFlight) {
			if (liveChanged) this.#tui.requestRender();
			return;
		}
		this.#refreshInFlight = true;
		void this.#refreshOpenedAndVisibleProgress()
			.then((progressChanged) => {
				if (!this.#disposed && (liveChanged || progressChanged)) this.#tui.requestRender();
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
				isLive: item.kind === "opened",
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
				prev.activeStepText !== prog.activeStepText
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

	#persistArchive(): void {
		try {
			const maybePromise = this.#onArchiveChange?.(new Set(this.#archivedFiles));
			if (maybePromise && typeof (maybePromise as Promise<void>).then === "function") {
				void Promise.resolve(maybePromise).catch((err) => {
					if (this.#disposed) return;
					this.#notice = `Archive save failed: ${err instanceof Error ? err.message : String(err)}`;
					this.#tui.requestRender();
				});
			}
		} catch (err) {
			if (this.#disposed) return;
			this.#notice = `Archive save failed: ${err instanceof Error ? err.message : String(err)}`;
			this.#tui.requestRender();
		}
	}

	#archivePath(filePath: string): void {
		const normalized = normalizeSessionPath(filePath);
		if (!normalized) return;
		this.#archivedFiles.add(normalized);
		this.#persistArchive();
	}

	#unarchivePath(filePath: string, preNormalized?: string): boolean {
		const normalized = preNormalized ?? normalizeSessionPath(filePath);
		const removedRaw = this.#archivedFiles.delete(filePath);
		const removedNorm = normalized ? this.#archivedFiles.delete(normalized) : false;
		if (removedRaw || removedNorm) {
			this.#persistArchive();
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
		if (target.kind === "opened") {
			return {
				...target,
				paneId: hb.paneId,
				cwd: hb.cwd || target.cwd,
				isCurrent,
				isBusy: hb.busy,
				inPool: this.#poolPanes.has(hb.paneId),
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
			heartbeat: hb,
			progress: target.progress,
		};
	}

	#archiveClosedItem(item: ClosedSessionItem): void {
		const nextFocus = this.#neighborSessionFile(item.sessionFile);
		if (this.#showArchived) {
			this.#unarchivePath(item.sessionFile);
			this.#notice = `Unarchived "${item.title}"`;
		} else {
			this.#archivePath(item.sessionFile);
			this.#notice = `Archived "${item.title}" (A to view)`;
		}
		this.#rebuildRows(nextFocus);
		this.#ensureHighlightedProgress();
		this.#tui.requestRender();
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
		this.#deleteInFlight = true;
		this.#deletingFiles.add(item.sessionFile);
		if (normTarget) this.#deletingFiles.add(normTarget);
		this.#notice = op === "archive" ? `Closing & archiving "${item.title}"…` : `Closing "${item.title}"…`;
		this.#markDirtyAndRender();

		void Promise.resolve()
			.then(() => closeSession(item))
			.then(async (res) => {
				if (!res.ok) {
					if (!this.#disposed) {
						this.#notice = `Close failed: ${res.error || "unknown error"}`;
						this.#markDirtyAndRender();
					}
					return;
				}
				this.#live = this.#live.filter(
					(hb) => !this.#sameSessionFile(hb.sessionFile, item.sessionFile, normTarget),
				);
				if (this.#disposed) {
					if (op === "archive") this.#archivePath(item.sessionFile);
					return;
				}
				if (op === "archive") {
					this.#archivePath(item.sessionFile);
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
			})
			.catch((err) => {
				if (this.#disposed) return;
				this.#notice = `Close failed: ${err instanceof Error ? err.message : String(err)}`;
				this.#markDirtyAndRender();
			})
			.finally(() => {
				this.#deletingFiles.delete(item.sessionFile);
				if (normTarget) this.#deletingFiles.delete(normTarget);
				this.#deleteInFlight = false;
			});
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
		const otherFiles = [...this.#savedSessions.map((s) => s.path), ...this.#live.map((hb) => hb.sessionFile)];
		this.#deleteInFlight = true;
		this.#deletingFiles.add(target.sessionFile);
		if (normTarget) this.#deletingFiles.add(normTarget);
		this.#notice = target.kind === "opened" ? `Closing & deleting "${target.title}"…` : `Deleting "${target.title}"…`;
		this.#markDirtyAndRender();
		void Promise.resolve()
			.then(() => deleteSession(target, otherFiles))
			.then((res) => {
				if (!res.ok) {
					if (!this.#disposed) {
						this.#notice = `Delete failed: ${res.error || "unknown error"}`;
						this.#markDirtyAndRender();
					}
					return;
				}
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
			})
			.catch((err) => {
				if (this.#disposed) return;
				this.#notice = `Delete failed: ${err instanceof Error ? err.message : String(err)}`;
				this.#markDirtyAndRender();
			})
			.finally(() => {
				this.#deletingFiles.delete(target.sessionFile);
				if (normTarget) this.#deletingFiles.delete(normTarget);
				this.#deleteInFlight = false;
			});
	}

	#enterFolderPicker(preserveQuery?: string, preserveCwd?: string, searchMode = false): void {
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
		};
		this.#stateVersion += 1;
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
				isLive: item.kind === "opened",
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
		this.#cachedLines = null;
		this.#cachedBusyRows = [];
		if (this.#refreshTimer) {
			clearInterval(this.#refreshTimer);
			this.#refreshTimer = undefined;
		}
		if (this.#spinnerTimer) {
			clearInterval(this.#spinnerTimer);
			this.#spinnerTimer = undefined;
		}
	}

	handleMouse(event: TuiMouseEvent): TuiMouseEventResult | undefined {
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
						this.#onDone({ kind: "new-in-dir", cwd: hitFolder.cwd });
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
					void Promise.resolve(this.#onRename(mode.target, next))
						.then(() => {
							if (this.#disposed) return;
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
				const target = mode.target;
				this.#inputMode = null;
				const normTarget = normalizeSessionPath(target.sessionFile);
				const liveSnap = this.#loadLive();
				this.#live = liveSnap.live;
				this.#poolPanes = liveSnap.poolPanes;
				const liveMatch = this.#live.find((hb) =>
					this.#sameSessionFile(hb.sessionFile, target.sessionFile, normTarget),
				);
				const effectiveOpened = liveMatch ? this.#toOpenedItem(target, liveMatch) : undefined;
				if (effectiveOpened?.isCurrent) {
					this.#onDone({ kind: "current-session-op", op: mode.action, item: effectiveOpened });
					return;
				}
				if (mode.action === "close") {
					if (!effectiveOpened) {
						this.#notice = "Session is already closed";
						this.#rebuildRows(target.sessionFile);
						this.#tui.requestRender();
						return;
					}
					this.#closeOrArchiveBackground(effectiveOpened, "close");
					return;
				}
				if (mode.action === "archive") {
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
					this.#onDone({ kind: "new-in-dir", cwd: chosen.cwd });
					return;
				}
				const trimmed = mode.query.trim();
				if (trimmed) {
					const expanded = expandUserPath(trimmed, this.#currentCwd, this.#homeDir);
					if (isExistingDirectory(expanded)) {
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
				if (ch === "o" || ch === "O") {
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
				this.#searchMode = true;
				this.#notice = null;
				this.#tui.requestRender();
				return;
			}
			if (ch === "n" || ch === "N") {
				const targetCwd = this.selectedItem?.cwd || this.#currentCwd;
				this.#onDone({ kind: "new-in-dir", cwd: targetCwd });
				return;
			}
			if (ch === "o" || ch === "O") {
				this.#notice = null;
				this.#enterFolderPicker();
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
				if (item.kind === "opened" && !item.isCurrent) {
					this.#notice = "Switch to this session to rename it";
					this.#tui.requestRender();
					return;
				}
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
				const item = this.selectedItem;
				if (!item) return;
				if (item.kind === "closed") {
					this.#notice = "Session is already closed";
					this.#tui.requestRender();
					return;
				}
				if (this.#deleteInFlight || this.#isDeletingPath(item.sessionFile)) {
					this.#notice = "Action already in progress";
					this.#tui.requestRender();
					return;
				}
				if (item.isBusy) {
					this.#notice = null;
					this.#inputMode = { kind: "confirm-action", action: "close", target: item };
					this.#tui.requestRender();
					return;
				}
				if (item.isCurrent) {
					this.#onDone({ kind: "current-session-op", op: "close", item });
					return;
				}
				this.#closeOrArchiveBackground(item, "close");
				return;
			}
			if (ch === "a") {
				const item = this.selectedItem;
				if (!item) return;
				if (this.#deleteInFlight || this.#isDeletingPath(item.sessionFile)) {
					this.#notice = "Action already in progress";
					this.#tui.requestRender();
					return;
				}
				if (item.kind === "opened") {
					if (item.isBusy) {
						this.#notice = null;
						this.#inputMode = { kind: "confirm-action", action: "archive", target: item };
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
			if (ch === "A") {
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
				const item = this.selectedItem;
				if (!item) return;
				if (this.#deleteInFlight || this.#isDeletingPath(item.sessionFile)) {
					this.#notice = "Delete already in progress";
					this.#tui.requestRender();
					return;
				}
				this.#notice = null;
				this.#inputMode = { kind: "confirm-action", action: "delete", target: item };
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

	#renderListRow(row: ListRow, rowIndex: number, width: number, pt: PanelTheme, spinnerChar?: string): string {
		if (row.kind === "header") {
			const headerLine = pt.fg("text", row.label, { bold: true });
			return padExact(headerLine, width);
		}

		const item = row.item;
		const isSelected = rowIndex === this.#selectedRowIndex;
		const spinner = spinnerChar ?? SPINNER_FRAMES[this.#spinnerFrame] ?? "⠋";
		let marker: string;
		if (item.kind === "opened") {
			if (item.isCurrent) marker = pt.fg("active", isSelected ? "›●" : "● ", { bold: true });
			else if (item.isBusy) marker = pt.fg("warning", isSelected ? `›${spinner}` : `${spinner} `);
			else marker = pt.fg("success", isSelected ? "›○" : "○ ");
		} else {
			marker = isSelected ? pt.fg("active", "› ", { bold: true }) : "  ";
		}

		const prog = item.progress;
		const rightBadges: string[] = [];
		if (prog?.pill) {
			const pillRole: PanelColorRole =
				prog.status === "working" || prog.status === "planning"
					? "warning"
					: prog.doneCount === prog.totalCount
						? "success"
						: "active";
			rightBadges.push(pt.fg(pillRole, prog.pill));
		}

		if (item.kind === "opened") {
			if (item.isCurrent) {
				rightBadges.push(pt.fg("active", "current"));
			} else if (item.isBusy) {
				rightBadges.push(pt.fg("warning", "working"));
			} else if (!item.inPool) {
				rightBadges.push(pt.fg("muted", "pane"));
			} else {
				rightBadges.push(pt.fg("success", "idle"));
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
		const rawLeft = `${marker} ${pt.fg(titleRole, item.title, { bold: isSelected })}`;
		const safeLeft = truncateToWidth(rawLeft, leftBudget, "…");
		const gap = Math.max(1, width - visibleWidth(safeLeft) - rightW);
		const line = padExact(`${safeLeft}${" ".repeat(gap)}${rightStr}`, width);
		return isSelected ? pt.bgSelected(line) : line;
	}

	#renderPreviewLines(width: number, height: number, pt: PanelTheme): string[] {
		if (height <= 0 || width <= 0) return [];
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
			working: ["◐ Working", "warning"],
			planning: ["◌ Planning", "warning"],
			done: ["✓ Done", "success"],
			idle: ["○ Idle", "success"],
			aborted: ["✗ Aborted", "error"],
			stopped: ["■ Stopped", "warning"],
		};
		const statusKey: SessionRunStatus =
			prog?.status ?? (item.kind === "opened" ? (item.isBusy ? "working" : "idle") : "idle");
		const [statusText, statusRole] = statusMap[statusKey];
		const stateTag =
			item.kind === "opened" && item.isCurrent ? pt.fg("active", "Current") : pt.fg(statusRole, statusText);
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
						? (["▸", "warning", true] as const)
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

		const topBorder = `${pt.fg("border", `╭${"─".repeat(Math.max(0, renderWidth - 2))}╮`)}\x1b[0m`;
		const botBorder = `${pt.fg("border", `╰${"─".repeat(Math.max(0, renderWidth - 2))}╯`)}\x1b[0m`;
		const divider = `${pt.fg("border", `├${"─".repeat(Math.max(0, renderWidth - 2))}┤`)}\x1b[0m`;

		this.#rowHitMap.clear();
		this.#folderRowHitMap.clear();
		const busyRows: Array<{ lineIndex: number; renderLine: (s: string) => string }> = [];
		const bodyBudget = Math.max(1, maxOverlayRows - 7);
		const wide = renderWidth >= 96;
		const listStartY = 4; // 0:top, 1:header, 2:search, 3:divider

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
					const renderFullRow = (spinChar: string) => {
						const leftText = this.#renderListRow(row, rowIdx, leftW, pt, spinChar);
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
					const renderFullRow = (spinChar: string) =>
						paintRow(this.#renderListRow(row, rowIdx, innerW, pt, spinChar), renderWidth, pt);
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
			const { action, target } = this.#inputMode;
			const verb = action === "delete" ? "delete" : action === "close" ? "close" : "archive";
			const confirmHint = `Enter/y ${verb} · Esc/n cancel`;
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
			const promptRole: PanelColorRole = action === "delete" ? "error" : "warning";
			footerContent = `${pt.fg(promptRole, `${prefix}"${safeTitle}"?`)}  ${pt.fg("muted", confirmHint)}`;
		} else if (this.#notice) {
			footerContent = pt.fg("warning", this.#notice);
		} else if (this.#searchMode) {
			footerContent = pt.fg(
				"muted",
				renderWidth >= 78
					? "Type to filter  ↑↓ move  Tab section  Enter lock  Esc clear"
					: "Type to filter  ↑↓ move  Enter lock  Esc clear",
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
				renderWidth >= 122
					? "j/k move  Tab section  / search  n new  o folder  r rename  x close  a archive  d delete  Enter switch  Esc/q close"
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
