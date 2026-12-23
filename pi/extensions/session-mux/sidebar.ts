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
	wrapTextWithAnsi,
} from "@earendil-works/pi-tui";
import { DEFAULT_KEYMAPS } from "../_shared/config.ts";
import {
	createPanelTheme,
	type PanelColorRole,
	type PanelTheme,
	type PanelTintRole,
	SAFE_RESET,
} from "../_shared/panel-theme.ts";
import { VisualRangeSelection } from "../_shared/visual-select.ts";
import type { DeleteSessionResult } from "./archive.ts";
import type { SessionHeartbeat } from "./heartbeat.ts";
import { sanitizeActionNoticeMessage } from "./lifecycle.ts";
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
import { canonicalizePath, inspectGitCheckout } from "./worktree.ts";

const SPINNER_FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const ACTIVE_PROGRESS_POLL_MS = 2000;
const SETTLE_PROGRESS_POLL_MS = 3000;
const SETTLE_PROGRESS_WINDOW_MS = 20_000;
const LIVE_HEARTBEAT_POLL_MS = 2000;
const GIT_INFO_CACHE_MAX = 200;
const GIT_INFO_CACHE_TTL_MS = 5_000;
const MIN_CLOSE_GAP = 2;
const MIN_INFO_GAP = 2;

const gitInfoCache = new Map<string, { at: number; value: ReturnType<typeof inspectGitCheckout> }>();

function inspectGitCheckoutCached(cwd: string): ReturnType<typeof inspectGitCheckout> {
	const now = Date.now();
	const cached = gitInfoCache.get(cwd);
	if (cached && now - cached.at < GIT_INFO_CACHE_TTL_MS) {
		return cached.value;
	}
	const value = inspectGitCheckout(cwd);
	if (gitInfoCache.has(cwd)) gitInfoCache.delete(cwd);
	else if (gitInfoCache.size >= GIT_INFO_CACHE_MAX) {
		const oldest = gitInfoCache.keys().next().value;
		if (oldest !== undefined) gitInfoCache.delete(oldest);
	}
	gitInfoCache.set(cwd, { at: now, value });
	return value;
}

export function clearSidebarGitCache(): void {
	gitInfoCache.clear();
}

export function formatShiftMouseCaptureSeq(enable: boolean, insideTmux: boolean): string {
	const raw = enable ? "\x1b[>1s" : "\x1b[>0s";
	return insideTmux ? `\x1bPtmux;\x1b${raw}\x1b\\` : raw;
}

function toSingleLineText(raw: string): string {
	let out = "";
	for (let i = 0; i < raw.length; i++) {
		const code = raw.charCodeAt(i);
		out += code < 32 || code === 127 ? " " : raw[i];
	}
	return out.replace(/\s+/g, " ").trim();
}

function resolveBusyStepText(item: OpenedSessionItem): string {
	if (!item.isBusy) return "";
	const prog = item.progress;
	if (!prog?.activeStepText || prog.stepsFromPrevTurn) return "";
	return toSingleLineText(prog.activeStepText);
}

function splitCardTitle(rawTitle: string, line1MaxW: number, line2MaxW: number): { line1: string; line2: string } {
	const clean = toSingleLineText(rawTitle) || "(untitled)";
	const max1 = Math.max(1, line1MaxW);
	const max2 = Math.max(1, line2MaxW);
	if (visibleWidth(clean) <= max1) {
		return { line1: clean, line2: "" };
	}
	const wrapped = wrapTextWithAnsi(clean, max1);
	const rawFirst = wrapped[0] ?? "";
	const line1 = rawFirst.trimEnd();
	if (!line1) {
		return { line1: truncateToWidth(clean, max1, "…"), line2: "" };
	}
	const rest = clean.startsWith(rawFirst)
		? clean.slice(rawFirst.length).trimStart()
		: wrapped.slice(1).join(" ").trim();
	if (!rest) {
		return { line1, line2: "" };
	}
	const line2 = visibleWidth(rest) <= max2 ? rest : truncateToWidth(rest, max2, "…");
	return { line1, line2 };
}

function resolveCardAccentRole(item: OpenedSessionItem): PanelTintRole | null {
	if (item.isCurrent || item.isBusy || !item.unreadDone) return null;
	const prog = item.progress;
	if (prog?.status === "aborted" || prog?.outcomeKind === "blocked") return "error";
	if (prog?.outcomeKind === "needs_input") return "warning";
	return "success";
}

function buildStatusBadge(item: OpenedSessionItem, spinGlyph: string, inTmux: boolean, pt: PanelTheme): string {
	const prog = item.progress;
	const pill = prog?.pill ?? "";
	const pillRole: PanelColorRole =
		prog &&
		prog.totalCount > 0 &&
		prog.doneCount === prog.totalCount &&
		prog.status !== "working" &&
		prog.status !== "planning" &&
		prog.status !== "aborted" &&
		prog.status !== "stopped" &&
		(!item.unreadDone ||
			prog.outcomeKind === "needs_input" ||
			prog.outcomeKind === "blocked" ||
			prog.outcomeKind === "caveats")
			? "muted"
			: prog
				? resolveProgressPillRole(prog)
				: "muted";
	const pillPart = pill && prog ? pt.fg(pillRole, pill) : "";
	const diagErrors = prog?.diagErrors ?? 0;
	const diagPart = !item.isBusy && diagErrors > 0 ? pt.fg("error", `diag ✗${diagErrors}`) : "";
	const isSplitVisible = !item.inPool && inTmux && !item.isCurrent;
	const splitPart = isSplitVisible && !item.isBusy ? pt.fg("muted", "◫") : "";

	if (item.isBusy) {
		if (pillPart) return `${pillPart} ${pt.fg("active", spinGlyph)}`;
		return pt.fg("active", prog?.status === "planning" ? `${spinGlyph} planning` : `${spinGlyph} working`);
	}
	if (prog?.status === "aborted") {
		return [diagPart, pillPart, pt.fg("error", "✗ aborted"), splitPart].filter(Boolean).join(" ");
	}
	if (prog?.outcomeKind === "needs_input") {
		return [diagPart, pillPart, pt.fg("warning", "? need input"), splitPart].filter(Boolean).join(" ");
	}
	if (prog?.outcomeKind === "blocked") {
		return [diagPart, pillPart, pt.fg("error", "✗ blocked"), splitPart].filter(Boolean).join(" ");
	}
	if (prog?.outcomeKind === "next_step") {
		const nextRole: PanelColorRole = item.unreadDone ? "success" : "muted";
		return [diagPart, pillPart, pt.fg(nextRole, "→ next step"), splitPart].filter(Boolean).join(" ");
	}
	if (item.unreadDone) {
		return [diagPart, pillPart, pt.fg("success", "✓ finished"), splitPart].filter(Boolean).join(" ");
	}
	if (prog?.outcomeKind === "caveats") {
		const caveatLabel = prog.outcomeLabel === "unverified" ? "! unverified" : "! caveats";
		return [diagPart, pillPart, pt.fg("warning", caveatLabel), splitPart].filter(Boolean).join(" ");
	}
	if (prog?.status === "stopped") {
		return [diagPart, pillPart, pt.fg("warning", "stopped"), splitPart].filter(Boolean).join(" ");
	}
	return [diagPart, pillPart, splitPart].filter(Boolean).join(" ");
}

function formatSplitSubRow(
	subIndent: string,
	subIndentW: number,
	leftStr: string,
	rightStr: string,
	innerW: number,
): string {
	if (!rightStr) {
		const leftMaxW = Math.max(0, innerW - subIndentW);
		const safeLeft = leftMaxW > 0 ? truncateToWidth(leftStr, leftMaxW, "…") : "";
		return padExact(`${subIndent}${safeLeft}`, innerW);
	}
	const maxRightW = Math.max(0, innerW - subIndentW);
	const safeRight = visibleWidth(rightStr) > maxRightW ? truncateToWidth(rightStr, maxRightW, "…") : rightStr;
	const rightW = visibleWidth(safeRight);
	const minGap = innerW - subIndentW - rightW >= MIN_INFO_GAP + 1 ? MIN_INFO_GAP : 1;
	const leftMaxW = Math.max(0, innerW - subIndentW - rightW - minGap);
	const safeLeft = leftMaxW > 0 ? truncateToWidth(leftStr, leftMaxW, "…") : "";
	const gap = Math.max(0, innerW - subIndentW - visibleWidth(safeLeft) - rightW);
	return padExact(`${subIndent}${safeLeft}${" ".repeat(gap)}${safeRight}`, innerW);
}

function padExact(content: string, targetWidth: number): string {
	if (targetWidth <= 0) return "";
	const safe = truncateToWidth(content, targetWidth, "…").replaceAll("\x1b[0m", SAFE_RESET);
	const pad = Math.max(0, targetWidth - visibleWidth(safe));
	return `${safe}${" ".repeat(pad)}`;
}

function paintSidebarLine(content: string, width: number, pt: PanelTheme, borderRole: PanelColorRole): string {
	const w = Math.max(3, Math.floor(width));
	const innerW = w - 2;
	const border = pt.fg(borderRole, "│");
	const safe = truncateToWidth(content, innerW, "…").replaceAll("\x1b[0m", `${SAFE_RESET}\x1b[49m`);
	const pad = Math.max(0, innerW - visibleWidth(safe));
	return `${safe}${" ".repeat(pad)} ${border}\x1b[0m`;
}

function decodedChar(data: string): string | undefined {
	return decodePrintableKey(data) ?? (data.length === 1 && data >= " " && data !== "\x7f" ? data : undefined);
}

type ConfirmOp = "delete" | "close" | "archive";

export interface DirectoryGroup {
	key: string;
	cwd: string;
	label: string;
	repoKey: string;
	repoLabel: string;
	worktreeName: string | null;
	branch: string | null;
	items: OpenedSessionItem[];
}

interface RepoRenderBlock {
	repoKey: string;
	repoLabel: string;
	cwd: string;
	entries: Array<{
		itemIndex: number;
		displayNumber: number;
		item: OpenedSessionItem;
	}>;
}

interface VisualRow {
	kind: "spacer" | "dir" | "card-line";
	itemIndex?: number;
	isCloseLine?: boolean;
	isBusyLine?: boolean;
	render: (spinGlyph: string) => string;
}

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

export function buildGroupedOrder(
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

	const effectiveHomeDir = homeDir ? canonicalizePath(homeDir) : undefined;
	const baseInfos = rawGroups.map((g) => {
		const gitInfo = g.cwd ? inspectGitCheckoutCached(g.cwd) : null;
		const isLinkedWt = Boolean(
			gitInfo?.isLinkedWorktree && gitInfo.primaryRoot !== gitInfo.worktreeRoot && gitInfo.worktreeName,
		);
		const labelSourceCwd = isLinkedWt && gitInfo ? gitInfo.primaryRoot : g.cwd;
		const repoKey = normalizeDirKey(labelSourceCwd);
		const displayCwd = formatDisplayPath(labelSourceCwd, isLinkedWt ? effectiveHomeDir : homeDir);
		const special = displayCwd === "~" || displayCwd === "(unknown folder)";
		const parts = special ? [] : displayCwd.split("/").filter(Boolean);
		const base = special ? displayCwd : parts[parts.length - 1] || displayCwd;
		return {
			...g,
			repoKey,
			displayCwd,
			special,
			parts,
			base,
			worktreeName: isLinkedWt && gitInfo?.worktreeName ? gitInfo.worktreeName : null,
			branch: gitInfo?.branch ?? null,
		};
	});

	// Count unique primary repo paths per basename so a repo and its linked worktree do not disambiguate each other.
	const seenRepoKeysByBase = new Map<string, Set<string>>();
	for (const info of baseInfos) {
		let seen = seenRepoKeysByBase.get(info.base);
		if (!seen) {
			seen = new Set();
			seenRepoKeysByBase.set(info.base, seen);
		}
		seen.add(info.repoKey);
	}

	const twoSegCandidates = baseInfos.map((info) => {
		if (!info.special && (seenRepoKeysByBase.get(info.base)?.size ?? 0) > 1) {
			if (info.parts.length >= 2) {
				return `${info.parts[info.parts.length - 2]}/${info.parts[info.parts.length - 1]}`;
			}
			return info.displayCwd;
		}
		return info.base;
	});

	const seenRepoKeysByTwoSeg = new Map<string, Set<string>>();
	baseInfos.forEach((info, idx) => {
		const candidate = twoSegCandidates[idx] ?? info.base;
		let seen = seenRepoKeysByTwoSeg.get(candidate);
		if (!seen) {
			seen = new Set();
			seenRepoKeysByTwoSeg.set(candidate, seen);
		}
		seen.add(info.repoKey);
	});

	const groups: DirectoryGroup[] = baseInfos.map((info, idx) => {
		const candidate = twoSegCandidates[idx] ?? info.base;
		const repoLabel =
			!info.special && (seenRepoKeysByTwoSeg.get(candidate)?.size ?? 0) > 1 ? info.displayCwd : candidate;
		const label = info.worktreeName ? `${repoLabel} ⎇ ${info.worktreeName}` : repoLabel;
		return {
			key: info.key,
			cwd: info.cwd,
			label,
			repoKey: info.repoKey,
			repoLabel,
			worktreeName: info.worktreeName,
			branch: info.branch,
			items: info.items,
		};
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
	onCurrentOp: (op: ConfirmOp, item: OpenedSessionItem, summaryOverride?: string) => Promise<void> | void;
	onNoticeBroadcast?: (message: string, level: "info" | "warning" | "error") => void;
	onNewInDir: (cwd: string) => Promise<void> | void;
	onOpenSwitcher: (mode: "sessions" | "pick-folder") => Promise<void> | void;
	onUnfocus: () => void;
	onHide?: () => void;
	hideKey?: string;
	focusKey?: string;
	newSessionKey?: string;
	appDataDirs?: string[];
	homeDir?: string;
	disableTimers?: boolean;
	livePollMs?: number;
	activeProgressPollMs?: number;
	settlePollMs?: number;
	settleWindowMs?: number;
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
	#onNoticeBroadcast?: OpenedSessionsSidebarOptions["onNoticeBroadcast"];
	#onNewInDir: OpenedSessionsSidebarOptions["onNewInDir"];
	#onOpenSwitcher: OpenedSessionsSidebarOptions["onOpenSwitcher"];
	#onUnfocus: () => void;
	#onHide?: () => void;
	#hideKey: string;
	#focusKey: string;
	#newSessionKey: string;
	#appDataDirs?: string[];
	#homeDir?: string;
	#disableTimers: boolean;
	#livePollMs: number;
	#activeProgressPollMs: number;
	#settlePollMs: number;
	#settleWindowMs: number;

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
	#externalNoticeTimer: ReturnType<typeof setTimeout> | null = null;
	#opInFlight = false;
	#busyFiles = new Set<string>();
	#spinnerFrame = 0;
	#spinnerTimer: ReturnType<typeof setInterval> | undefined;
	#livePollTimer: ReturnType<typeof setInterval> | undefined;
	#hadBusyItems = false;
	#progressPollMode: "none" | "active" | "settle" = "none";
	#progressPollTimer: ReturnType<typeof setInterval> | undefined;
	#settleStopTimer: ReturnType<typeof setTimeout> | undefined;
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
		this.#onNoticeBroadcast = opts.onNoticeBroadcast;
		this.#onNewInDir = opts.onNewInDir;
		this.#onOpenSwitcher = opts.onOpenSwitcher;
		this.#onUnfocus = opts.onUnfocus;
		this.#onHide = opts.onHide;
		this.#hideKey = opts.hideKey !== undefined ? opts.hideKey.trim() : DEFAULT_KEYMAPS.toggleSessionsSidebar;
		this.#focusKey = opts.focusKey?.trim() || DEFAULT_KEYMAPS.focusSessionsSidebar;
		this.#newSessionKey = opts.newSessionKey?.trim() || DEFAULT_KEYMAPS.newSession;
		this.#appDataDirs = opts.appDataDirs;
		this.#homeDir = opts.homeDir;
		this.#disableTimers = Boolean(opts.disableTimers);
		this.#livePollMs = opts.livePollMs ?? LIVE_HEARTBEAT_POLL_MS;
		this.#activeProgressPollMs = opts.activeProgressPollMs ?? ACTIVE_PROGRESS_POLL_MS;
		this.#settlePollMs = opts.settlePollMs ?? SETTLE_PROGRESS_POLL_MS;
		this.#settleWindowMs = opts.settleWindowMs ?? SETTLE_PROGRESS_WINDOW_MS;

		this.refresh();
		this.#ensureLivePollTimer();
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

	get hasLivePollTimer(): boolean {
		return Boolean(this.#livePollTimer);
	}

	get hasProgressPollTimer(): boolean {
		return Boolean(this.#progressPollTimer);
	}

	#stopProgressTimers(): void {
		if (this.#progressPollTimer) {
			clearInterval(this.#progressPollTimer);
			this.#progressPollTimer = undefined;
		}
		if (this.#settleStopTimer) {
			clearTimeout(this.#settleStopTimer);
			this.#settleStopTimer = undefined;
		}
		this.#progressPollMode = "none";
	}

	#syncProgressTimers(anyBusy: boolean, settledFromBusy: boolean): void {
		if (this.#disableTimers || this.#disposed || this.#paused) {
			this.#stopProgressTimers();
			return;
		}
		if (anyBusy) {
			if (this.#progressPollMode !== "active") {
				this.#stopProgressTimers();
				this.#progressPollTimer = setInterval(() => {
					if (!this.#disposed && !this.#paused) {
						void this.#refreshProgress();
					}
				}, this.#activeProgressPollMs);
				this.#progressPollTimer.unref?.();
				this.#progressPollMode = "active";
			}
		} else if (settledFromBusy) {
			this.#stopProgressTimers();
			this.#progressPollTimer = setInterval(() => {
				if (!this.#disposed && !this.#paused) {
					void this.#refreshProgress();
				}
			}, this.#settlePollMs);
			this.#progressPollTimer.unref?.();
			this.#settleStopTimer = setTimeout(() => {
				this.#stopProgressTimers();
			}, this.#settleWindowMs);
			this.#settleStopTimer.unref?.();
			this.#progressPollMode = "settle";
		} else if (this.#progressPollMode === "active") {
			this.#stopProgressTimers();
		}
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

	#ensureLivePollTimer(): void {
		if (this.#disableTimers || this.#disposed || this.#paused || this.#livePollTimer) return;
		this.#livePollTimer = setInterval(() => {
			if (this.#disposed || this.#paused) return;
			if (this.refresh({ skipProgressIfUnchanged: true })) {
				this.#tui.requestRender();
			}
		}, this.#livePollMs);
		this.#livePollTimer.unref?.();
	}

	#stopLivePollTimer(): void {
		if (this.#livePollTimer) {
			clearInterval(this.#livePollTimer);
			this.#livePollTimer = undefined;
		}
	}

	setPaused(paused: boolean): void {
		if (this.#paused === paused) return;
		this.#paused = paused;
		if (paused) {
			this.#stopSpinnerTimer();
			this.#stopLivePollTimer();
			this.#stopProgressTimers();
		} else {
			this.#ensureLivePollTimer();
			this.refresh();
			this.invalidate();
			this.#tui.requestRender();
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

	refresh(opts?: { skipProgressIfUnchanged?: boolean }): boolean {
		if (this.#disposed) return false;
		const prevFile = this.selectedItem?.sessionFile;
		const snap = this.#loadLive();
		this.#live = snap.live;
		this.#poolPanes = snap.poolPanes;
		this.#syncSpinnerTimer();
		const changed = this.#rebuildItems(prevFile);
		const anyBusy = this.#items.some((it) => it.isBusy);
		const settledFromBusy = this.#hadBusyItems && !anyBusy;
		this.#hadBusyItems = anyBusy;
		this.#syncProgressTimers(anyBusy, settledFromBusy);
		if (!this.#paused && (!opts?.skipProgressIfUnchanged || changed)) {
			void this.#refreshProgress();
		}
		return changed;
	}

	#computeStructureSig(items: readonly OpenedSessionItem[], groups: readonly DirectoryGroup[]): string {
		const itemSig = items
			.map((it) => {
				const p = it.progress;
				return [
					it.paneId,
					it.sessionFile,
					it.cwd,
					it.title,
					it.isCurrent ? 1 : 0,
					it.isBusy ? 1 : 0,
					it.inPool ? 1 : 0,
					it.unreadDone ? 1 : 0,
					p?.pill ?? "",
					p?.status ?? "",
					p?.stepsFromPrevTurn ? 1 : 0,
					p?.activeStepText ?? "",
					p?.outcomeKind ?? "",
					p?.outcomeLabel ?? "",
					p?.diagErrors ?? 0,
				].join(":");
			})
			.join("|");
		const groupSig = groups.map((g) => `${g.repoKey}:${g.repoLabel}`).join("|");
		return `${groupSig}||${itemSig}`;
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
			if (this.#visual.active) this.#visual.clear();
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

		if (this.#visual.active) {
			const anchor = this.#visual.anchorKey;
			if (!anchor || !this.#items.some((it) => this.#sessionKey(it.sessionFile) === anchor)) {
				this.#visual.clear();
			}
		}

		let confirmChanged = false;
		if (this.#confirm) {
			const prevItems = this.#confirm.items;
			const nextConfirmItems: OpenedSessionItem[] = [];
			for (const target of prevItems) {
				const normTarget = normalizeSessionPath(target.sessionFile);
				const liveMatch = this.#items.find(
					(it) =>
						it.sessionFile === target.sessionFile ||
						(Boolean(normTarget) && normalizeSessionPath(it.sessionFile) === normTarget),
				);
				if (liveMatch) nextConfirmItems.push(liveMatch);
			}
			if (nextConfirmItems.length === 0) {
				this.#confirm = null;
				confirmChanged = true;
			} else if (
				nextConfirmItems.length !== prevItems.length ||
				nextConfirmItems.some((it, idx) => {
					const prev = prevItems[idx];
					return (
						!prev ||
						it.sessionFile !== prev.sessionFile ||
						it.title !== prev.title ||
						it.paneId !== prev.paneId ||
						it.isCurrent !== prev.isCurrent
					);
				})
			) {
				this.#confirm = { op: this.#confirm.op, items: nextConfirmItems };
				confirmChanged = true;
			}
		}

		const nextSig = this.#computeStructureSig(this.#items, this.#groups);
		const changed = nextSig !== this.#lastStructureSig || this.#selectedIndex !== prevSelected || confirmChanged;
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
				isLive: item.heartbeat.pid > 0,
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
				if (
					!prev ||
					prev.pill !== prog.pill ||
					prev.status !== prog.status ||
					prev.doneCount !== prog.doneCount ||
					prev.totalCount !== prog.totalCount ||
					prev.activeStepText !== prog.activeStepText ||
					prev.outcomeKind !== prog.outcomeKind ||
					prev.outcomeLabel !== prog.outcomeLabel ||
					prev.stepsFromPrevTurn !== prog.stepsFromPrevTurn ||
					prev.diagErrors !== prog.diagErrors
				) {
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

	#clearExternalNoticeTimer(): void {
		if (this.#externalNoticeTimer) {
			clearTimeout(this.#externalNoticeTimer);
			this.#externalNoticeTimer = null;
		}
	}

	#setNotice(message: string | null): void {
		this.#clearExternalNoticeTimer();
		this.#notice = message;
	}

	setExternalNotice(message: string, ttlMs = 6_000): void {
		if (this.#disposed) return;
		const clean = sanitizeActionNoticeMessage(message);
		if (!clean) return;
		this.#clearExternalNoticeTimer();
		this.#notice = clean;
		this.invalidate();
		this.#tui.requestRender();
		if (ttlMs > 0) {
			this.#externalNoticeTimer = setTimeout(() => {
				this.#externalNoticeTimer = null;
				if (!this.#disposed && this.#notice === clean) {
					this.#notice = null;
					this.invalidate();
					this.#tui.requestRender();
				}
			}, ttlMs);
			this.#externalNoticeTimer.unref?.();
		}
	}

	dispose(): void {
		this.#disposed = true;
		this.#clearExternalNoticeTimer();
		this.#stopSpinnerTimer();
		this.#stopLivePollTimer();
		this.#stopProgressTimers();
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

	#startNewSession(): void {
		const targetCwd = this.selectedItem?.cwd || this.#currentCwd;
		this.#clearVisualAndUnfocus();
		void Promise.resolve(this.#onNewInDir(targetCwd)).catch((err) => {
			this.#reportActionError("New session failed", err);
		});
	}

	#reportActionError(prefix: string, err: unknown): void {
		if (this.#disposed) return;
		this.#setNotice(`${prefix}: ${err instanceof Error ? err.message : String(err)}`);
		this.invalidate();
		this.#tui.requestRender();
	}

	#moveSelection(delta: number): void {
		if (this.#items.length === 0) return;
		this.#selectedIndex = Math.max(0, Math.min(this.#items.length - 1, this.#selectedIndex + delta));
		this.#setNotice(null);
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
			this.#setNotice("Action already in progress");
			this.invalidate();
			this.#tui.requestRender();
			return false;
		}
		if (items.length === 1 && items[0]) {
			const only = items[0];
			if (!skipConfirmIfIdle || only.isBusy) {
				this.#setNotice(null);
				this.#confirm = { op, items: [only] };
				this.invalidate();
				this.#tui.requestRender();
				return true;
			}
			this.#confirm = null;
			this.#visual.clear();
			this.#executeOp(op, only);
			return false;
		}
		this.#setNotice(null);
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
		this.#setNotice(`${verbGerund} 1/${items.length}…`);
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
						this.#setNotice(`${verbGerund} ${i + 1}/${items.length}…`);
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

				const pastVerb = op === "delete" ? "Deleted" : op === "archive" ? "Archived" : "Closed";
				if (currentItem && failed === 0) {
					this.#onUnfocus();
					try {
						await this.#onCurrentOp(op, currentItem, `${pastVerb} ${items.length} sessions`);
					} catch (err) {
						if (!this.#disposed) {
							const errMsg = `${op} failed: ${err instanceof Error ? err.message : String(err)}`;
							this.#setNotice(errMsg);
							this.#onNoticeBroadcast?.(errMsg, "error");
							this.invalidate();
							this.#tui.requestRender();
						}
					}
					return;
				}

				let summary: string;
				if (failed > 0 && succeeded === 0) {
					summary = currentItem ? `${failed} failed; kept current` : `${op} failed (${failed})`;
				} else if (failed > 0) {
					summary = currentItem
						? `${succeeded} ok, ${failed} fail; kept current`
						: `${pastVerb} ${succeeded} (${failed} failed)`;
				} else {
					summary = `${pastVerb} ${succeeded} sessions`;
				}
				this.#setNotice(summary);
				this.#onNoticeBroadcast?.(summary, failed > 0 ? "warning" : "info");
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
					const errMsg = `${op} failed: ${err instanceof Error ? err.message : String(err)}`;
					this.#setNotice(errMsg);
					this.#onNoticeBroadcast?.(errMsg, "error");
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

		this.#setNotice(
			op === "delete"
				? `Deleting "${item.title}"…`
				: op === "archive"
					? `Archiving "${item.title}"…`
					: `Closing "${item.title}"…`,
		);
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
				this.#setNotice(outcome.msg);
				this.#onNoticeBroadcast?.(outcome.msg, outcome.ok ? "info" : "warning");
				this.invalidate();
				this.#tui.requestRender();
			})
			.catch((err) => {
				if (this.#disposed) return;
				const errMsg = `${op} failed: ${err instanceof Error ? err.message : String(err)}`;
				this.#setNotice(errMsg);
				this.#onNoticeBroadcast?.(errMsg, "error");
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
				return { handled: true, render: false };
			}
			this.#selectedIndex = hit.index;
			this.#visual.clear();
			if (event.x >= hit.closeColStart && event.x <= hit.closeColEnd) {
				const op: ConfirmOp = event.shift ? "delete" : "close";
				const needsConfirm = this.#requestAction(op, [item], true);
				return needsConfirm ? { handled: true, focus: true, render: true } : { handled: true, render: true };
			}
			this.#confirm = null;
			this.#setNotice(null);
			this.invalidate();
			if (!item.isCurrent) {
				this.#clearVisualAndUnfocus();
				void Promise.resolve(this.#onSwitch(item)).catch((err) => {
					this.#reportActionError("Switch failed", err);
				});
				return { handled: true, render: true };
			}
			return { handled: true, render: true };
		}
		return undefined;
	}

	handleInput(data: string): void {
		if (isKeyRelease(data)) return;

		if (this.#hideKey && matchesKey(data, this.#hideKey as KeyId)) {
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
				const liveItems: OpenedSessionItem[] = [];
				for (const it of items) {
					const normIt = normalizeSessionPath(it.sessionFile);
					const match = this.#items.find(
						(cur) =>
							cur.sessionFile === it.sessionFile ||
							(Boolean(normIt) && normalizeSessionPath(cur.sessionFile) === normIt),
					);
					if (match) liveItems.push(match);
				}
				if (liveItems.length === 0) {
					this.#setNotice("Session already closed");
					this.invalidate();
					this.#tui.requestRender();
					return;
				}
				if (liveItems.length === 1 && liveItems[0]) {
					this.#executeOp(op, liveItems[0]);
				} else if (liveItems.length > 1) {
					this.#executeBulkOp(op, liveItems);
				}
				return;
			}
			return;
		}

		if (matchesKey(data, this.#newSessionKey as KeyId)) {
			this.#startNewSession();
			return;
		}
		if (matchesKey(data, "escape") || matchesKey(data, "ctrl+c")) {
			if (this.#visual.active && matchesKey(data, "escape")) {
				this.#visual.clear();
				this.#setNotice(null);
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
				this.#setNotice(null);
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
				this.#setNotice(null);
				this.invalidate();
				this.#tui.requestRender();
			}
			return;
		}
		if (ch === "G") {
			if (this.#items.length > 0) {
				this.#selectedIndex = this.#items.length - 1;
				this.#setNotice(null);
				this.invalidate();
				this.#tui.requestRender();
			}
			return;
		}
		if (ch === "v") {
			const item = this.selectedItem;
			if (item) {
				this.#visual.toggle(this.#sessionKey(item.sessionFile));
				this.#setNotice(null);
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
				this.#setNotice(null);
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
			this.#startNewSession();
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
		const innerW = Math.max(1, w - 2);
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
			footerLines.push(paintSidebarLine(pt.fg("muted", `VISUAL (${visCount})`), w, pt, borderRole));
		} else if (!this.#inTmux) {
			footerLines.push(paintSidebarLine(pt.fg("faint", "single pane (no tmux)"), w, pt, borderRole));
		}

		const bottomRows = footerLines.length > 0 ? 1 + footerLines.length : 0;
		const listBudget = Math.max(1, totalHeight - 2 - bottomRows);
		const listStartY = 2;
		const bodyLines: string[] = [];

		if (this.#items.length === 0) {
			bodyLines.push(paintSidebarLine(pt.fg("muted", "No opened sessions."), w, pt, borderRole));
		} else {
			const repoBlocks: RepoRenderBlock[] = [];
			let runningIndex = 0;
			for (const group of this.#groups) {
				const prevBlock = repoBlocks[repoBlocks.length - 1];
				const targetBlock =
					prevBlock && group.repoKey && prevBlock.repoKey === group.repoKey
						? prevBlock
						: (() => {
								const block: RepoRenderBlock = {
									repoKey: group.repoKey,
									repoLabel: group.repoLabel,
									cwd: group.cwd,
									entries: [],
								};
								repoBlocks.push(block);
								return block;
							})();
				for (const item of group.items) {
					const itemIndex = runningIndex++;
					targetBlock.entries.push({
						itemIndex,
						displayNumber: itemIndex + 1,
						item,
					});
				}
			}

			const numWidth = String(this.#items.length).length;
			const focusActive = this.#focused || this.#confirm !== null;
			const visualModeActive = focusActive && this.#visual.active;
			const visualIndices = visualModeActive
				? this.#visual.resolveIndices(
						this.#items.map((it) => this.#sessionKey(it.sessionFile)),
						this.#selectedIndex,
					)
				: new Set<number>();

			const visualRows: VisualRow[] = [];
			const cardRangeByItem: Array<{ minTop: number; start: number; end: number }> = [];

			repoBlocks.forEach((block, blockIdx) => {
				if (blockIdx > 0) {
					visualRows.push({
						kind: "spacer",
						render: () => paintSidebarLine("", w, pt, borderRole),
					});
				}
				const dirLine = paintSidebarLine(pt.fg("label", block.repoLabel), w, pt, borderRole);
				visualRows.push({
					kind: "dir",
					render: () => dirLine,
				});

				block.entries.forEach((entry, entryIdx) => {
					if (entryIdx > 0) {
						visualRows.push({
							kind: "spacer",
							render: () => paintSidebarLine("", w, pt, borderRole),
						});
					}
					const { item, itemIndex, displayNumber } = entry;
					const isSelected = itemIndex === this.#selectedIndex;
					const inVisual = visualIndices.has(itemIndex);
					const highlightRow = focusActive ? isSelected || inVisual : item.isCurrent;
					const cardAccent = resolveCardAccentRole(item);

					const numStr = String(displayNumber).padStart(numWidth, " ");
					const numRole: PanelColorRole = item.isCurrent || highlightRow ? "active" : (cardAccent ?? "muted");
					const numPart = pt.fg(numRole, numStr, { bold: item.isCurrent || highlightRow || cardAccent !== null });
					const closeGlyph = pt.fg(highlightRow || isSelected || cardAccent !== null ? "muted" : "faint", "×");
					const closeW = visibleWidth(closeGlyph);
					const titleRole: PanelColorRole = item.isCurrent ? "active" : "text";
					const titleBold = item.isCurrent || highlightRow || cardAccent !== null;
					const leadGlyph = highlightRow || (visualModeActive && inVisual) ? pt.fg("active", "▌") : " ";
					const subIndent = `${leadGlyph}${" ".repeat(numWidth + 1)}`;
					const subIndentW = visibleWidth(subIndent);
					const paintCardBg = (inner: string): string =>
						highlightRow ? pt.bgSelected(inner) : cardAccent ? pt.bgTint(cardAccent, inner) : inner;

					const closeGap = innerW - subIndentW - closeW >= MIN_CLOSE_GAP + 1 ? MIN_CLOSE_GAP : 1;
					const line1TitleMaxW = Math.max(1, innerW - subIndentW - closeW - closeGap);
					const line2TitleMaxW = Math.max(1, innerW - subIndentW);
					const titleParts = splitCardTitle(item.title, line1TitleMaxW, line2TitleMaxW);

					const line1RawLeft = `${leadGlyph}${numPart} ${pt.fg(titleRole, titleParts.line1, { bold: titleBold })}`;
					const line1SafeLeft = truncateToWidth(line1RawLeft, Math.max(1, innerW - closeW - closeGap), "…");
					const line1Gap = Math.max(1, innerW - visibleWidth(line1SafeLeft) - closeW);
					const line1Inner = padExact(`${line1SafeLeft}${" ".repeat(line1Gap)}${closeGlyph}`, innerW);
					const line1Rendered = paintSidebarLine(paintCardBg(line1Inner), w, pt, borderRole);

					const start = visualRows.length;
					const minTop = start > 0 && visualRows[start - 1]?.kind === "dir" ? start - 1 : start;

					visualRows.push({
						kind: "card-line",
						itemIndex,
						isCloseLine: true,
						isBusyLine: false,
						render: () => line1Rendered,
					});

					if (titleParts.line2) {
						const line2Inner = padExact(
							`${subIndent}${pt.fg(titleRole, titleParts.line2, { bold: titleBold })}`,
							innerW,
						);
						const line2Rendered = paintSidebarLine(paintCardBg(line2Inner), w, pt, borderRole);
						visualRows.push({
							kind: "card-line",
							itemIndex,
							isCloseLine: false,
							isBusyLine: false,
							render: () => line2Rendered,
						});
					}

					const busyStep = resolveBusyStepText(item);
					const infoLeft = busyStep ? `${pt.fg("active", "▸ ")}${pt.fg("text", busyStep)}` : "";
					const idleStatusPreview = item.isBusy ? "" : buildStatusBadge(item, spinner, this.#inTmux, pt);
					const hasInfoRow = item.isBusy || Boolean(infoLeft) || Boolean(idleStatusPreview);

					if (hasInfoRow) {
						const renderInfoRow = (spinGlyph: string): string => {
							const statusRight = item.isBusy
								? buildStatusBadge(item, spinGlyph, this.#inTmux, pt)
								: idleStatusPreview;
							const infoInner = formatSplitSubRow(subIndent, subIndentW, infoLeft, statusRight, innerW);
							return paintSidebarLine(paintCardBg(infoInner), w, pt, borderRole);
						};
						visualRows.push({
							kind: "card-line",
							itemIndex,
							isCloseLine: false,
							isBusyLine: item.isBusy,
							render: renderInfoRow,
						});
					}

					cardRangeByItem[itemIndex] = { minTop, start, end: visualRows.length };
				});
			});

			const selectedRange = cardRangeByItem[this.#selectedIndex];
			if (selectedRange) {
				const cardHeight = selectedRange.end - selectedRange.start;
				if (listBudget >= cardHeight) {
					const wantTop =
						selectedRange.end - selectedRange.minTop <= listBudget ? selectedRange.minTop : selectedRange.start;
					if (wantTop < this.#scrollRow) {
						this.#scrollRow = wantTop;
					} else if (selectedRange.end > this.#scrollRow + listBudget) {
						this.#scrollRow = selectedRange.end - listBudget;
					}
				} else {
					this.#scrollRow = selectedRange.start;
				}
			}
			const maxScroll = Math.max(0, visualRows.length - listBudget);
			this.#scrollRow = Math.max(0, Math.min(maxScroll, this.#scrollRow));

			const visibleSlice = visualRows.slice(this.#scrollRow, this.#scrollRow + listBudget);
			for (const vRow of visibleSlice) {
				const y = listStartY + bodyLines.length;
				if (vRow.kind === "card-line" && vRow.itemIndex !== undefined) {
					this.#rowHitMap.set(y, {
						index: vRow.itemIndex,
						closeColStart: vRow.isCloseLine ? Math.max(1, innerW - 2) : Number.POSITIVE_INFINITY,
						closeColEnd: vRow.isCloseLine ? Math.max(1, innerW - 1) : -1,
					});
					if (vRow.isBusyLine) {
						busyRows.push({ lineIndex: y, renderLine: vRow.render });
					}
				}
				bodyLines.push(vRow.render(spinner));
			}
		}

		while (bodyLines.length < listBudget) {
			bodyLines.push(paintSidebarLine("", w, pt, borderRole));
		}

		const rendered =
			footerLines.length > 0
				? [headerLine, ruleLine, ...bodyLines.slice(0, listBudget), ruleLine, ...footerLines]
				: [headerLine, ruleLine, ...bodyLines.slice(0, listBudget)];
		this.#cachedKey = cacheKey;
		this.#cachedSpinnerFrame = this.#spinnerFrame;
		this.#cachedBusyRows = busyRows;
		this.#cachedLines = rendered;
		return rendered;
	}
}
