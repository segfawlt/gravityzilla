import { resolve } from "node:path";
import type { Theme } from "@earendil-works/pi-coding-agent";
import {
	type Component,
	decodePrintableKey,
	isKeyRelease,
	type KeyId,
	matchesKey,
	type TUI,
	type TuiMouseEvent,
	type TuiMouseEventResult,
	truncateToWidth,
	visibleWidth,
} from "@earendil-works/pi-tui";
import { DEFAULT_KEYMAPS } from "../_shared/config.ts";
import { createPanelTheme, type PanelColorRole, type PanelTheme, SAFE_RESET } from "../_shared/panel-theme.ts";
import { VisualRangeSelection } from "../_shared/visual-select.ts";
import type { DeleteSessionResult } from "./archive.ts";
import type { SessionHeartbeat } from "./heartbeat.ts";
import {
	buildSessionCatalog,
	formatDisplayPath,
	normalizeSessionPath,
	normDir,
	type OpenedSessionItem,
	resolveProgressPillRole,
	type SessionProgress,
	type SessionProgressCache,
} from "./progress.ts";

const SPINNER_FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

function padExact(content: string, targetWidth: number): string {
	if (targetWidth <= 0) return "";
	const safe = truncateToWidth(content, targetWidth, "…").replaceAll("\x1b[0m", SAFE_RESET);
	const pad = Math.max(0, targetWidth - visibleWidth(safe));
	return `${safe}${" ".repeat(pad)}`;
}

function paintSidebarLine(content: string, width: number, pt: PanelTheme, borderRole: PanelColorRole): string {
	const w = Math.max(3, Math.floor(width));
	const innerW = w - 3;
	const border = pt.fg(borderRole, "│");
	return ` ${padExact(content, innerW)} ${border}\x1b[0m`;
}

function decodedChar(data: string): string | undefined {
	return decodePrintableKey(data) ?? (data.length === 1 && data >= " " && data !== "\x7f" ? data : undefined);
}

type ConfirmOp = "delete" | "close" | "archive";

interface DirectoryGroup {
	key: string;
	cwd: string;
	label: string;
	items: OpenedSessionItem[];
}

type SidebarDisplayRow =
	| { kind: "spacer" }
	| { kind: "dir"; label: string; cwd: string }
	| { kind: "item"; itemIndex: number; displayNumber: number; item: OpenedSessionItem };

function paneSortOrder(paneId: string): number {
	const match = /^%(\d+)$/.exec(paneId.trim());
	return match?.[1] ? Number.parseInt(match[1], 10) : Number.POSITIVE_INFINITY;
}

function compareOpenedStable(a: OpenedSessionItem, b: OpenedSessionItem): number {
	const pa = paneSortOrder(a.paneId);
	const pb = paneSortOrder(b.paneId);
	if (pa !== pb) return pa - pb;
	const paneCmp = a.paneId.localeCompare(b.paneId);
	if (paneCmp !== 0) return paneCmp;
	return a.sessionFile.localeCompare(b.sessionFile);
}

function normalizeDirKey(cwd: string): string {
	const trimmed = cwd.trim();
	if (!trimmed) return "";
	const resolved = normDir(trimmed);
	return resolved === trimmed ? resolve(trimmed) : resolved;
}

function buildGroupedOrder(
	opened: readonly OpenedSessionItem[],
	homeDir?: string,
): { orderedItems: OpenedSessionItem[]; groups: DirectoryGroup[] } {
	const buckets = new Map<string, { cwd: string; items: OpenedSessionItem[] }>();
	for (const item of opened) {
		const key = normalizeDirKey(item.cwd);
		const existing = buckets.get(key);
		if (existing) {
			existing.items.push(item);
			if (!existing.cwd && item.cwd) existing.cwd = item.cwd;
		} else {
			buckets.set(key, { cwd: item.cwd, items: [item] });
		}
	}

	const rawGroups = [...buckets.entries()].map(([key, bucket]) => {
		const items = [...bucket.items].sort(compareOpenedStable);
		return { key, cwd: bucket.cwd, items };
	});
	rawGroups.sort((a, b) => {
		const aFirst = a.items[0];
		const bFirst = b.items[0];
		if (aFirst && bFirst) {
			const itemCmp = compareOpenedStable(aFirst, bFirst);
			if (itemCmp !== 0) return itemCmp;
		}
		return a.key.localeCompare(b.key);
	});

	const baseInfos = rawGroups.map((g) => {
		const displayCwd = formatDisplayPath(g.cwd, homeDir);
		const special = displayCwd === "~" || displayCwd === "(unknown folder)";
		const parts = special ? [] : displayCwd.split("/").filter(Boolean);
		const base = special ? displayCwd : parts[parts.length - 1] || displayCwd;
		return { ...g, displayCwd, special, parts, base };
	});

	const baseCounts = new Map<string, number>();
	for (const info of baseInfos) {
		baseCounts.set(info.base, (baseCounts.get(info.base) ?? 0) + 1);
	}

	const twoSegCandidates = baseInfos.map((info) => {
		if (!info.special && (baseCounts.get(info.base) ?? 0) > 1) {
			if (info.parts.length >= 2) {
				return `${info.parts[info.parts.length - 2]}/${info.parts[info.parts.length - 1]}`;
			}
			return info.displayCwd;
		}
		return info.base;
	});

	const twoSegCounts = new Map<string, number>();
	for (const label of twoSegCandidates) {
		twoSegCounts.set(label, (twoSegCounts.get(label) ?? 0) + 1);
	}

	const groups: DirectoryGroup[] = baseInfos.map((info, idx) => {
		const candidate = twoSegCandidates[idx] ?? info.base;
		const label = !info.special && (twoSegCounts.get(candidate) ?? 0) > 1 ? info.displayCwd : candidate;
		return { key: info.key, cwd: info.cwd, label, items: info.items };
	});

	const orderedItems = groups.flatMap((g) => g.items);
	return { orderedItems, groups };
}

export interface OpenedSessionsSidebarOptions {
	tui: TUI;
	getTheme: () => Theme | undefined;
	currentPaneId: string;
	currentCwd: string;
	currentSessionFile?: string;
	inTmux: boolean;
	progressCache: SessionProgressCache;
	loadLive: () => { live: SessionHeartbeat[]; poolPanes: Set<string> };
	onSwitch: (item: OpenedSessionItem) => Promise<void> | void;
	onClose: (item: OpenedSessionItem) => Promise<{ ok: boolean; error?: string }> | { ok: boolean; error?: string };
	onArchive: (item: OpenedSessionItem) => Promise<{ ok: boolean; error?: string }> | { ok: boolean; error?: string };
	onDelete: (item: OpenedSessionItem) => Promise<DeleteSessionResult> | DeleteSessionResult;
	onCurrentOp: (op: ConfirmOp, item: OpenedSessionItem) => Promise<void> | void;
	onNewInDir: (cwd: string) => Promise<void> | void;
	onOpenSwitcher: (mode: "sessions" | "pick-folder") => Promise<void> | void;
	onUnfocus: () => void;
	onHide?: () => void;
	hideKey?: string;
	focusKey?: string;
	appDataDirs?: string[];
	homeDir?: string;
	disableTimers?: boolean;
}

interface RowHitEntry {
	index: number;
	closeColStart: number;
	closeColEnd: number;
}

interface BusyRowUpdater {
	lineIndex: number;
	renderLine: (spinner: string) => string;
}

export class OpenedSessionsSidebar implements Component {
	#tui: TUI;
	#getTheme: () => Theme | undefined;
	#currentPaneId: string;
	#currentCwd: string;
	#currentSessionFile?: string;
	#inTmux: boolean;
	#progressCache: SessionProgressCache;
	#loadLive: () => { live: SessionHeartbeat[]; poolPanes: Set<string> };
	#onSwitch: OpenedSessionsSidebarOptions["onSwitch"];
	#onClose: OpenedSessionsSidebarOptions["onClose"];
	#onArchive: OpenedSessionsSidebarOptions["onArchive"];
	#onDelete: OpenedSessionsSidebarOptions["onDelete"];
	#onCurrentOp: OpenedSessionsSidebarOptions["onCurrentOp"];
	#onNewInDir: OpenedSessionsSidebarOptions["onNewInDir"];
	#onOpenSwitcher: OpenedSessionsSidebarOptions["onOpenSwitcher"];
	#onUnfocus: () => void;
	#onHide?: () => void;
	#hideKey: string;
	#focusKey: string;
	#appDataDirs?: string[];
	#homeDir?: string;
	#disableTimers: boolean;

	#live: SessionHeartbeat[] = [];
	#poolPanes = new Set<string>();
	#items: OpenedSessionItem[] = [];
	#groups: DirectoryGroup[] = [];
	#progressByFile = new Map<string, SessionProgress>();
	#selectedIndex = 0;
	#scrollRow = 0;
	#focused = false;
	#paused = false;
	#visual = new VisualRangeSelection();
	#confirm: { op: ConfirmOp; items: OpenedSessionItem[] } | null = null;
	#notice: string | null = null;
	#opInFlight = false;
	#busyFiles = new Set<string>();
	#spinnerFrame = 0;
	#spinnerTimer: ReturnType<typeof setInterval> | undefined;
	#rowHitMap = new Map<number, RowHitEntry>();
	#disposed = false;
	#progressInFlight = false;

	#stateVersion = 0;
	#cachedKey = "";
	#cachedSpinnerFrame = -1;
	#cachedLines: string[] | null = null;
	#cachedBusyRows: BusyRowUpdater[] = [];
	#lastStructureSig = "";

	constructor(opts: OpenedSessionsSidebarOptions) {
		this.#tui = opts.tui;
		this.#getTheme = opts.getTheme;
		this.#currentPaneId = opts.currentPaneId;
		this.#currentCwd = opts.currentCwd;
		this.#currentSessionFile = opts.currentSessionFile;
		this.#inTmux = opts.inTmux;
		this.#progressCache = opts.progressCache;
		this.#loadLive = opts.loadLive;
		this.#onSwitch = opts.onSwitch;
		this.#onClose = opts.onClose;
		this.#onArchive = opts.onArchive;
		this.#onDelete = opts.onDelete;
		this.#onCurrentOp = opts.onCurrentOp;
		this.#onNewInDir = opts.onNewInDir;
		this.#onOpenSwitcher = opts.onOpenSwitcher;
		this.#onUnfocus = opts.onUnfocus;
		this.#onHide = opts.onHide;
		this.#hideKey = opts.hideKey?.trim() || DEFAULT_KEYMAPS.toggleSessionsSidebar;
		this.#focusKey = opts.focusKey?.trim() || DEFAULT_KEYMAPS.focusSessionsSidebar;
		this.#appDataDirs = opts.appDataDirs;
		this.#homeDir = opts.homeDir;
		this.#disableTimers = Boolean(opts.disableTimers);

		this.refresh();
	}

	get items(): readonly OpenedSessionItem[] {
		return this.#items;
	}

	get selectedItem(): OpenedSessionItem | undefined {
		return this.#items[this.#selectedIndex];
	}

	get isPaused(): boolean {
		return this.#paused;
	}

	get visualActive(): boolean {
		return this.#visual.active;
	}

	get hasSpinnerTimer(): boolean {
		return Boolean(this.#spinnerTimer);
	}

	#syncSpinnerTimer(): void {
		if (this.#disableTimers || this.#disposed || this.#paused || !this.#live.some((hb) => hb.busy)) {
			this.#stopSpinnerTimer();
			return;
		}
		if (this.#spinnerTimer) return;
		this.#spinnerTimer = setInterval(() => {
			if (this.#disposed || this.#paused || !this.#live.some((hb) => hb.busy)) {
				this.#stopSpinnerTimer();
				return;
			}
			this.#spinnerFrame = (this.#spinnerFrame + 1) % SPINNER_FRAMES.length;
			this.#tui.requestRender();
		}, 110);
		if (typeof this.#spinnerTimer.unref === "function") this.#spinnerTimer.unref();
	}

	#stopSpinnerTimer(): void {
		if (this.#spinnerTimer) {
			clearInterval(this.#spinnerTimer);
			this.#spinnerTimer = undefined;
		}
	}

	setPaused(paused: boolean): void {
		if (this.#paused === paused) return;
		this.#paused = paused;
		if (paused) {
			this.#stopSpinnerTimer();
		} else {
			this.refresh();
		}
	}

	setFocused(focused: boolean): void {
		if (this.#focused === focused) return;
		this.#focused = focused;
		if (focused && !this.#confirm) {
			const curIdx = this.#items.findIndex((it) => it.isCurrent);
			if (curIdx >= 0) this.#selectedIndex = curIdx;
		} else if (!focused) {
			this.#visual.clear();
			if (this.#confirm) this.#confirm = null;
		}
		this.invalidate();
		this.#tui.requestRender();
	}

	setContext(ctx: { currentPaneId?: string; currentCwd?: string; currentSessionFile?: string }): void {
		if (ctx.currentPaneId !== undefined) this.#currentPaneId = ctx.currentPaneId;
		if (ctx.currentCwd !== undefined) this.#currentCwd = ctx.currentCwd;
		if ("currentSessionFile" in ctx) this.#currentSessionFile = ctx.currentSessionFile;
		this.refresh();
	}

	refresh(): boolean {
		if (this.#disposed) return false;
		const prevFile = this.selectedItem?.sessionFile;
		const snap = this.#loadLive();
		this.#live = snap.live;
		this.#poolPanes = snap.poolPanes;
		this.#syncSpinnerTimer();
		const changed = this.#rebuildItems(prevFile);
		if (!this.#paused) {
			void this.#refreshProgress();
		}
		return changed;
	}

	#computeStructureSig(items: readonly OpenedSessionItem[]): string {
		return items
			.map(
				(it) =>
					`${it.paneId}:${it.sessionFile}:${it.cwd}:${it.title}:${it.isCurrent ? 1 : 0}:${it.isBusy ? 1 : 0}:${it.inPool ? 1 : 0}:${it.unreadDone ? 1 : 0}:${it.progress?.pill ?? ""}:${it.progress?.status ?? ""}`,
			)
			.join("|");
	}

	#rebuildItems(preferredFile?: string): boolean {
		const prevSelected = this.#selectedIndex;
		const catalog = buildSessionCatalog({
			live: this.#live,
			poolPanes: this.#poolPanes,
			currentPaneId: this.#currentPaneId,
			currentCwd: this.#currentCwd,
			currentSessionFile: this.#currentSessionFile,
			savedSessions: [],
			progressByFile: this.#progressByFile,
			homeDir: this.#homeDir,
		});
		const { orderedItems, groups } = buildGroupedOrder(catalog.opened, this.#homeDir);
		this.#items = orderedItems;
		this.#groups = groups;
		if (this.#items.length === 0) {
			this.#selectedIndex = 0;
			this.#scrollRow = 0;
		} else if (preferredFile) {
			const normPref = normalizeSessionPath(preferredFile);
			const idx = this.#items.findIndex(
				(it) =>
					it.sessionFile === preferredFile ||
					(Boolean(normPref) && normalizeSessionPath(it.sessionFile) === normPref),
			);
			if (idx >= 0) {
				this.#selectedIndex = idx;
			} else {
				const curIdx = this.#items.findIndex((it) => it.isCurrent);
				this.#selectedIndex =
					curIdx >= 0 ? curIdx : Math.max(0, Math.min(this.#items.length - 1, this.#selectedIndex));
			}
		} else {
			const curIdx = this.#items.findIndex((it) => it.isCurrent);
			this.#selectedIndex =
				curIdx >= 0 ? curIdx : Math.max(0, Math.min(this.#items.length - 1, this.#selectedIndex));
		}

		const nextSig = this.#computeStructureSig(this.#items);
		const changed = nextSig !== this.#lastStructureSig || this.#selectedIndex !== prevSelected;
		if (changed) {
			this.#lastStructureSig = nextSig;
			this.#stateVersion += 1;
		}
		return changed;
	}

	async #refreshProgress(): Promise<void> {
		if (this.#progressInFlight || this.#disposed || this.#items.length === 0) return;
		this.#progressInFlight = true;
		try {
			const batchInputs = this.#items.map((item) => ({
				sessionFile: item.sessionFile,
				cwd: item.cwd,
				label: item.title,
				modifiedMs: item.modifiedMs,
				isLive: true,
				isBusy: item.isBusy,
			}));
			const results = await this.#progressCache.getBatch(batchInputs, {
				appDataDirs: this.#appDataDirs,
				home: this.#homeDir,
			});
			let changed = false;
			for (const item of this.#items) {
				const prog = results[item.sessionFile];
				if (!prog) continue;
				const prev = this.#progressByFile.get(item.sessionFile);
				if (!prev || prev.pill !== prog.pill || prev.status !== prog.status) {
					changed = true;
				}
				this.#progressByFile.set(item.sessionFile, prog);
			}
			if (!this.#disposed && changed) {
				this.#rebuildItems(this.selectedItem?.sessionFile);
				this.#tui.requestRender();
			}
		} finally {
			this.#progressInFlight = false;
		}
	}

	invalidate(): void {
		this.#stateVersion += 1;
	}

	dispose(): void {
		this.#disposed = true;
		this.#stopSpinnerTimer();
		this.#cachedLines = null;
		this.#cachedBusyRows = [];
	}

	#isBusyPath(filePath: string): boolean {
		return this.#busyFiles.has(filePath) || this.#busyFiles.has(normalizeSessionPath(filePath));
	}

	#sessionKey(filePath: string): string {
		return normalizeSessionPath(filePath) || filePath;
	}

	#getVisualTargets(): OpenedSessionItem[] {
		if (!this.#visual.active) {
			return this.selectedItem ? [this.selectedItem] : [];
		}
		return this.#visual.resolveItems(this.#items, (it) => this.#sessionKey(it.sessionFile), this.#selectedIndex);
	}

	#reportActionError(prefix: string, err: unknown): void {
		if (this.#disposed) return;
		this.#notice = `${prefix}: ${err instanceof Error ? err.message : String(err)}`;
		this.invalidate();
		this.#tui.requestRender();
	}

	#moveSelection(delta: number): void {
		if (this.#items.length === 0) return;
		this.#selectedIndex = Math.max(0, Math.min(this.#items.length - 1, this.#selectedIndex + delta));
		this.#notice = null;
		this.invalidate();
		this.#tui.requestRender();
	}

	#clearVisualAndUnfocus(): void {
		this.#visual.clear();
		this.invalidate();
		this.#onUnfocus();
	}

	#requestAction(op: ConfirmOp, items: readonly OpenedSessionItem[], skipConfirmIfIdle = false): boolean {
		if (items.length === 0) return false;
		if (this.#opInFlight || items.some((item) => this.#isBusyPath(item.sessionFile))) {
			this.#notice = "Action already in progress";
			this.invalidate();
			this.#tui.requestRender();
			return false;
		}
		if (items.length === 1 && items[0]) {
			const only = items[0];
			if (op === "delete" || !skipConfirmIfIdle || only.isBusy) {
				this.#notice = null;
				this.#confirm = { op, items: [only] };
				this.invalidate();
				this.#tui.requestRender();
				return true;
			}
			this.#visual.clear();
			this.#executeOp(op, only);
			return false;
		}
		this.#notice = null;
		this.#confirm = { op, items: [...items] };
		this.invalidate();
		this.#tui.requestRender();
		return true;
	}

	#executeBulkOp(op: ConfirmOp, items: readonly OpenedSessionItem[]): void {
		const currentItem = items.find((it) => it.isCurrent);
		const nonCurrent = items.filter((it) => !it.isCurrent);
		if (nonCurrent.length === 0 && currentItem) {
			this.#executeOp(op, currentItem);
			return;
		}

		this.#opInFlight = true;
		for (const item of items) {
			const norm = normalizeSessionPath(item.sessionFile);
			this.#busyFiles.add(item.sessionFile);
			if (norm) this.#busyFiles.add(norm);
		}

		const verbGerund = op === "delete" ? "Deleting" : op === "archive" ? "Archiving" : "Closing";
		this.#notice = `${verbGerund} 1/${items.length}…`;
		this.invalidate();
		this.#tui.requestRender();

		void (async () => {
			let succeeded = 0;
			let failed = 0;
			try {
				for (let i = 0; i < nonCurrent.length; i++) {
					const item = nonCurrent[i];
					if (!item) continue;
					if (!this.#disposed) {
						this.#notice = `${verbGerund} ${i + 1}/${items.length}…`;
						this.invalidate();
						this.#tui.requestRender();
					}
					try {
						const res =
							op === "delete"
								? await this.#onDelete(item)
								: op === "archive"
									? await this.#onArchive(item)
									: await this.#onClose(item);
						if (res.ok) {
							const normTarget = normalizeSessionPath(item.sessionFile);
							this.#live = this.#live.filter(
								(hb) =>
									hb.sessionFile !== item.sessionFile &&
									(!normTarget || normalizeSessionPath(hb.sessionFile) !== normTarget),
							);
							succeeded++;
						} else {
							failed++;
						}
					} catch {
						failed++;
					}
				}

				if (this.#disposed) return;
				this.#rebuildItems();

				if (currentItem && failed === 0) {
					this.#onUnfocus();
					try {
						await this.#onCurrentOp(op, currentItem);
					} catch (err) {
						if (!this.#disposed) {
							this.#notice = `${op} failed: ${err instanceof Error ? err.message : String(err)}`;
							this.invalidate();
							this.#tui.requestRender();
						}
					}
					return;
				}

				const pastVerb = op === "delete" ? "Deleted" : op === "archive" ? "Archived" : "Closed";
				if (failed > 0 && succeeded === 0) {
					this.#notice = currentItem ? `${failed} failed; kept current` : `${op} failed (${failed})`;
				} else if (failed > 0) {
					this.#notice = currentItem
						? `${succeeded} ok, ${failed} fail; kept current`
						: `${pastVerb} ${succeeded} (${failed} failed)`;
				} else {
					this.#notice = `${pastVerb} ${succeeded} sessions`;
				}
				this.invalidate();
				this.#tui.requestRender();
			} finally {
				for (const item of items) {
					const norm = normalizeSessionPath(item.sessionFile);
					this.#busyFiles.delete(item.sessionFile);
					if (norm) this.#busyFiles.delete(norm);
				}
				this.#opInFlight = false;
			}
		})();
	}

	#executeOp(op: ConfirmOp, item: OpenedSessionItem): void {
		const normTarget = normalizeSessionPath(item.sessionFile);
		this.#opInFlight = true;
		this.#busyFiles.add(item.sessionFile);
		if (normTarget) this.#busyFiles.add(normTarget);

		if (item.isCurrent) {
			this.#onUnfocus();
			void Promise.resolve(this.#onCurrentOp(op, item))
				.catch((err) => {
					if (this.#disposed) return;
					this.#notice = `${op} failed: ${err instanceof Error ? err.message : String(err)}`;
					this.invalidate();
					this.#tui.requestRender();
				})
				.finally(() => {
					this.#busyFiles.delete(item.sessionFile);
					if (normTarget) this.#busyFiles.delete(normTarget);
					this.#opInFlight = false;
				});
			return;
		}

		this.#notice =
			op === "delete"
				? `Deleting "${item.title}"…`
				: op === "archive"
					? `Archiving "${item.title}"…`
					: `Closing "${item.title}"…`;
		this.invalidate();
		this.#tui.requestRender();

		const work =
			op === "delete"
				? Promise.resolve(this.#onDelete(item)).then((res) => {
						if (!res.ok) return { ok: false, msg: `Delete failed: ${res.error || "error"}` };
						return { ok: true, msg: `Deleted "${item.title}"` };
					})
				: op === "archive"
					? Promise.resolve(this.#onArchive(item)).then((res) => {
							if (!res.ok) return { ok: false, msg: `Archive failed: ${res.error || "error"}` };
							return { ok: true, msg: `Archived "${item.title}"` };
						})
					: Promise.resolve(this.#onClose(item)).then((res) => {
							if (!res.ok) return { ok: false, msg: `Close failed: ${res.error || "error"}` };
							return { ok: true, msg: `Closed "${item.title}"` };
						});

		void work
			.then((outcome) => {
				if (this.#disposed) return;
				if (outcome.ok) {
					this.#live = this.#live.filter(
						(hb) =>
							hb.sessionFile !== item.sessionFile &&
							(!normTarget || normalizeSessionPath(hb.sessionFile) !== normTarget),
					);
					this.#rebuildItems();
				}
				this.#notice = outcome.msg;
				this.invalidate();
				this.#tui.requestRender();
			})
			.catch((err) => {
				if (this.#disposed) return;
				this.#notice = `${op} failed: ${err instanceof Error ? err.message : String(err)}`;
				this.invalidate();
				this.#tui.requestRender();
			})
			.finally(() => {
				this.#busyFiles.delete(item.sessionFile);
				if (normTarget) this.#busyFiles.delete(normTarget);
				this.#opInFlight = false;
			});
	}

	handleMouse(event: TuiMouseEvent): TuiMouseEventResult | undefined {
		if (event.type === "wheel" && event.wheelDelta) {
			this.#moveSelection(event.wheelDelta > 0 ? 1 : -1);
			return { handled: true, render: true };
		}
		if (event.type === "press" && event.button === "left") {
			const hit = this.#rowHitMap.get(event.y);
			const item = hit ? this.#items[hit.index] : undefined;
			if (!hit || !item) {
				return { handled: true, focus: true, render: true };
			}
			this.#selectedIndex = hit.index;
			this.#visual.clear();
			if (event.x >= hit.closeColStart && event.x <= hit.closeColEnd) {
				const needsConfirm = this.#requestAction("close", [item], true);
				return needsConfirm ? { handled: true, focus: true, render: true } : { handled: true, render: true };
			}
			this.#confirm = null;
			this.#notice = null;
			this.invalidate();
			if (!item.isCurrent) {
				void Promise.resolve(this.#onSwitch(item)).catch((err) => {
					this.#reportActionError("Switch failed", err);
				});
				return { handled: true, render: true };
			}
			return { handled: true, focus: true, render: true };
		}
		return undefined;
	}

	handleInput(data: string): void {
		if (isKeyRelease(data)) return;

		if (matchesKey(data, this.#hideKey as KeyId)) {
			this.#confirm = null;
			this.#visual.clear();
			this.invalidate();
			(this.#onHide ?? this.#onUnfocus)();
			return;
		}
		if (matchesKey(data, this.#focusKey as KeyId)) {
			this.#confirm = null;
			this.#visual.clear();
			this.invalidate();
			this.#onUnfocus();
			return;
		}

		if (this.#confirm) {
			const { op, items } = this.#confirm;
			const ch = decodedChar(data)?.toLowerCase();
			if (matchesKey(data, "escape") || matchesKey(data, "ctrl+c") || ch === "n") {
				this.#confirm = null;
				this.invalidate();
				this.#tui.requestRender();
				return;
			}
			if (matchesKey(data, "enter") || matchesKey(data, "return") || ch === "y") {
				this.#confirm = null;
				this.#visual.clear();
				this.refresh();
				const liveItems = items.map(
					(it) =>
						this.#items.find(
							(cur) => normalizeSessionPath(cur.sessionFile) === normalizeSessionPath(it.sessionFile),
						) ?? it,
				);
				if (liveItems.length === 1 && liveItems[0]) {
					this.#executeOp(op, liveItems[0]);
				} else if (liveItems.length > 1) {
					this.#executeBulkOp(op, liveItems);
				}
				return;
			}
			return;
		}

		if (matchesKey(data, "escape") || matchesKey(data, "ctrl+c")) {
			if (this.#visual.active && matchesKey(data, "escape")) {
				this.#visual.clear();
				this.#notice = null;
				this.invalidate();
				this.#tui.requestRender();
				return;
			}
			this.#clearVisualAndUnfocus();
			return;
		}
		const ch = decodedChar(data);
		if (ch && ch >= "1" && ch <= "9") {
			const targetIdx = Number(ch) - 1;
			const item = this.#items[targetIdx];
			if (item) {
				this.#selectedIndex = targetIdx;
				this.#notice = null;
				this.#clearVisualAndUnfocus();
				if (!item.isCurrent) {
					void Promise.resolve(this.#onSwitch(item)).catch((err) => {
						this.#reportActionError("Switch failed", err);
					});
				}
			}
			return;
		}
		if (ch === "q") {
			this.#clearVisualAndUnfocus();
			return;
		}
		if (matchesKey(data, "up") || matchesKey(data, "ctrl+k") || ch === "k") {
			this.#moveSelection(-1);
			return;
		}
		if (matchesKey(data, "down") || matchesKey(data, "ctrl+j") || ch === "j") {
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
		if (ch === "g") {
			if (this.#items.length > 0) {
				this.#selectedIndex = 0;
				this.#notice = null;
				this.invalidate();
				this.#tui.requestRender();
			}
			return;
		}
		if (ch === "G") {
			if (this.#items.length > 0) {
				this.#selectedIndex = this.#items.length - 1;
				this.#notice = null;
				this.invalidate();
				this.#tui.requestRender();
			}
			return;
		}
		if (ch === "v") {
			const item = this.selectedItem;
			if (item) {
				this.#visual.toggle(this.#sessionKey(item.sessionFile));
				this.#notice = null;
				this.invalidate();
				this.#tui.requestRender();
			}
			return;
		}
		if (matchesKey(data, "ctrl+a")) {
			const first = this.#items[0];
			if (first) {
				this.#visual.enter(this.#sessionKey(first.sessionFile));
				this.#selectedIndex = this.#items.length - 1;
				this.#notice = null;
				this.invalidate();
				this.#tui.requestRender();
			}
			return;
		}
		if (matchesKey(data, "enter") || matchesKey(data, "return")) {
			const item = this.selectedItem;
			this.#clearVisualAndUnfocus();
			if (!item) return;
			if (!item.isCurrent) {
				void Promise.resolve(this.#onSwitch(item)).catch((err) => {
					this.#reportActionError("Switch failed", err);
				});
			}
			return;
		}
		if (ch === "x" || ch === "X") {
			const targets = this.#getVisualTargets();
			if (targets.length > 0) this.#requestAction("close", targets, true);
			return;
		}
		if (ch === "a") {
			const targets = this.#getVisualTargets();
			if (targets.length > 0) this.#requestAction("archive", targets, true);
			return;
		}
		if (ch === "d" || ch === "D") {
			const targets = this.#getVisualTargets();
			if (targets.length > 0) this.#requestAction("delete", targets, false);
			return;
		}
		if (ch === "n" || ch === "N") {
			const targetCwd = this.selectedItem?.cwd || this.#currentCwd;
			this.#clearVisualAndUnfocus();
			void Promise.resolve(this.#onNewInDir(targetCwd)).catch((err) => {
				this.#reportActionError("New session failed", err);
			});
			return;
		}
		if (ch === "s" || ch === "S") {
			this.#clearVisualAndUnfocus();
			void Promise.resolve(this.#onOpenSwitcher("sessions")).catch(() => {});
			return;
		}
		if (ch === "o" || ch === "O") {
			this.#clearVisualAndUnfocus();
			void Promise.resolve(this.#onOpenSwitcher("pick-folder")).catch(() => {});
			return;
		}
	}

	render(width: number): string[] {
		const w = Math.max(12, Math.floor(width));
		const innerW = Math.max(1, w - 3);
		const totalHeight = Math.max(8, this.#tui?.terminal?.rows ?? 24);
		const pt = createPanelTheme(this.#getTheme());
		const cacheKey = `${w}|${totalHeight}|${pt.signature}|${this.#stateVersion}`;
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

		const borderRole: PanelColorRole = this.#focused ? "focusBorder" : "border";

		this.#rowHitMap.clear();
		const busyRows: BusyRowUpdater[] = [];

		const titleLeft = pt.fg("title", "Opened", { bold: true });
		const countRight = pt.fg("muted", `${this.#items.length}`);
		const headerGap = Math.max(1, innerW - visibleWidth(titleLeft) - visibleWidth(countRight));
		const headerLine = paintSidebarLine(`${titleLeft}${" ".repeat(headerGap)}${countRight}`, w, pt, borderRole);
		const ruleLine = paintSidebarLine(pt.fg("divider", "─".repeat(innerW)), w, pt, borderRole);

		const footerLines: string[] = [];
		if (this.#confirm) {
			const verb = this.#confirm.op === "delete" ? "Delete" : this.#confirm.op === "archive" ? "Archive" : "Stop";
			const role: PanelColorRole = this.#confirm.op === "delete" ? "error" : "warning";
			if (this.#confirm.items.length === 1 && this.#confirm.items[0]) {
				const maxT = Math.max(6, innerW - verb.length - 4);
				const safeT = truncateToWidth(this.#confirm.items[0].title, maxT, "…");
				footerLines.push(paintSidebarLine(pt.fg(role, `${verb} "${safeT}"?`), w, pt, borderRole));
			} else {
				footerLines.push(
					paintSidebarLine(pt.fg(role, `${verb} ${this.#confirm.items.length} sessions?`), w, pt, borderRole),
				);
			}
			footerLines.push(paintSidebarLine(pt.fg("muted", "y/Enter yes · n/Esc no"), w, pt, borderRole));
		} else if (this.#notice) {
			footerLines.push(paintSidebarLine(pt.fg("warning", this.#notice), w, pt, borderRole));
		} else if (this.#focused && this.#visual.active) {
			const visCount = this.#getVisualTargets().length;
			footerLines.push(
				paintSidebarLine(pt.fg("muted", `VISUAL (${visCount}) · x · a · d · Esc`), w, pt, borderRole),
			);
		} else if (this.#focused) {
			const focusHint = innerW >= 25 ? "1-9 · Enter · x · d · Esc" : "1-9 · Enter · x · d";
			footerLines.push(paintSidebarLine(pt.fg("muted", focusHint), w, pt, borderRole));
		} else if (!this.#inTmux) {
			footerLines.push(paintSidebarLine(pt.fg("faint", "single pane (no tmux)"), w, pt, borderRole));
		} else {
			const fullHint = `${this.#focusKey} focus · ${this.#hideKey} hide`;
			const navHint = innerW >= fullHint.length ? fullHint : `${this.#focusKey} · ${this.#hideKey} hide`;
			footerLines.push(paintSidebarLine(pt.fg("faint", navHint), w, pt, borderRole));
		}

		const listBudget = Math.max(1, totalHeight - 2 - footerLines.length - 1);
		const listStartY = 2;
		const bodyLines: string[] = [];

		if (this.#items.length === 0) {
			bodyLines.push(paintSidebarLine(pt.fg("muted", "No opened sessions."), w, pt, borderRole));
		} else {
			const totalWithoutSpacers = this.#groups.length + this.#items.length;
			const includeSpacers =
				this.#groups.length > 1 && listBudget >= totalWithoutSpacers + (this.#groups.length - 1);

			const displayRows: SidebarDisplayRow[] = [];
			let runningIndex = 0;
			let selectedRowIdx = 0;
			this.#groups.forEach((group, groupIdx) => {
				if (includeSpacers && groupIdx > 0) {
					displayRows.push({ kind: "spacer" });
				}
				displayRows.push({ kind: "dir", label: group.label, cwd: group.cwd });
				for (const item of group.items) {
					const itemIndex = runningIndex++;
					if (itemIndex === this.#selectedIndex) {
						selectedRowIdx = displayRows.length;
					}
					displayRows.push({
						kind: "item",
						itemIndex,
						displayNumber: itemIndex + 1,
						item,
					});
				}
			});

			const minTop =
				selectedRowIdx > 0 && displayRows[selectedRowIdx - 1]?.kind === "dir" ? selectedRowIdx - 1 : selectedRowIdx;
			if (minTop < this.#scrollRow) {
				this.#scrollRow = minTop;
			} else if (selectedRowIdx >= this.#scrollRow + listBudget) {
				this.#scrollRow = selectedRowIdx - listBudget + 1;
			}
			const maxScroll = Math.max(0, displayRows.length - listBudget);
			this.#scrollRow = Math.max(0, Math.min(maxScroll, this.#scrollRow));

			const numWidth = String(this.#items.length).length;
			const visibleRows = displayRows.slice(this.#scrollRow, this.#scrollRow + listBudget);
			const visualIndices =
				(this.#focused || this.#confirm !== null) && this.#visual.active
					? this.#visual.resolveIndices(
							this.#items.map((it) => this.#sessionKey(it.sessionFile)),
							this.#selectedIndex,
						)
					: new Set<number>();

			for (const row of visibleRows) {
				if (row.kind === "spacer") {
					bodyLines.push(paintSidebarLine("", w, pt, borderRole));
					continue;
				}
				if (row.kind === "dir") {
					bodyLines.push(paintSidebarLine(pt.fg("label", row.label), w, pt, borderRole));
					continue;
				}

				const { item, itemIndex, displayNumber } = row;
				const isSelected = itemIndex === this.#selectedIndex;
				const inVisual = visualIndices.has(itemIndex);
				const focusActive = this.#focused || this.#confirm !== null;
				const highlightRow = focusActive ? isSelected || inVisual : item.isCurrent;

				const numStr = String(displayNumber).padStart(numWidth, " ");
				const numRole: PanelColorRole = item.isCurrent || highlightRow ? "active" : "muted";
				const numPart = pt.fg(numRole, numStr, { bold: item.isCurrent || highlightRow });

				const prefixParts: string[] = [];
				if (item.progress?.pill) {
					prefixParts.push(pt.fg(resolveProgressPillRole(item.progress), item.progress.pill));
				}

				const closeGlyph = pt.fg(highlightRow || isSelected ? "muted" : "faint", "×");
				const titleRole: PanelColorRole = item.isCurrent ? "active" : "text";
				const leadGlyph = inVisual && !isSelected ? pt.fg("active", "▌") : " ";
				const rawLeft = `${leadGlyph}${numPart} ${pt.fg(titleRole, item.title, { bold: item.isCurrent || highlightRow })}`;

				const buildRow = (spinGlyph: string): string => {
					const isSplitVisible = !item.inPool && this.#inTmux && !item.isCurrent;
					const stateIcons: string[] = [];
					if (item.isBusy) {
						stateIcons.push(pt.fg("warning", spinGlyph));
					} else if (item.unreadDone) {
						stateIcons.push(pt.fg("success", "✓"));
					}
					if (isSplitVisible && !item.isBusy) {
						stateIcons.push(pt.fg("muted", "◫"));
					}
					const rightStr = [...prefixParts, ...stateIcons, closeGlyph].join(" ");
					const rightW = visibleWidth(rightStr);
					const leftBudget = Math.max(5, innerW - rightW - 1);
					const safeLeft = truncateToWidth(rawLeft, leftBudget, "…");
					const gap = Math.max(1, innerW - visibleWidth(safeLeft) - rightW);
					const rowInner = padExact(`${safeLeft}${" ".repeat(gap)}${rightStr}`, innerW);
					const rowStyled = highlightRow ? pt.bgSelected(rowInner) : rowInner;
					return paintSidebarLine(rowStyled, w, pt, borderRole);
				};

				const y = listStartY + bodyLines.length;
				const closeColEnd = innerW;
				const closeColStart = Math.max(1, innerW - 1);
				this.#rowHitMap.set(y, { index: itemIndex, closeColStart, closeColEnd });
				if (item.isBusy) {
					busyRows.push({ lineIndex: y, renderLine: buildRow });
				}
				bodyLines.push(buildRow(spinner));
			}
		}

		while (bodyLines.length < listBudget) {
			bodyLines.push(paintSidebarLine("", w, pt, borderRole));
		}

		const rendered = [headerLine, ruleLine, ...bodyLines.slice(0, listBudget), ruleLine, ...footerLines];
		this.#cachedKey = cacheKey;
		this.#cachedSpinnerFrame = this.#spinnerFrame;
		this.#cachedBusyRows = busyRows;
		this.#cachedLines = rendered;
		return rendered;
	}
}
