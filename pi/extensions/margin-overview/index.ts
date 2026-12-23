import { execFile } from "node:child_process";
import { mkdirSync, watch } from "node:fs";
import { promisify } from "node:util";
import { type ExtensionAPI, type ExtensionContext, getAgentDir } from "@earendil-works/pi-coding-agent";
import { isKeyRelease, type KeyId, matchesKey, type OverlayHandle, type TUI } from "@earendil-works/pi-tui";
import { getAcpBridgeState, requestAcpMode, subscribeAcpBridge } from "../_shared/acp-bridge.ts";
import { formatCompactedContext, isPostCompactStaleUsage } from "../_shared/compact-state.ts";
import {
	MAX_COMPACT_THRESHOLD_TOKENS,
	MIN_COMPACT_THRESHOLD_TOKENS,
	readPiAgyConfig,
	updatePiAgySection,
} from "../_shared/config.ts";
import { type FooterSnapshot, registerFooterSlot, renderFooterLine, updateFooterSnapshot } from "../_shared/footer.ts";
import { cleanModelName, isAgyProvider } from "../_shared/models.ts";
import {
	computeCompactLeftWidth,
	type DockSlotHandle,
	getActiveTui,
	getExistingRightDock,
	getOrCreateRightDock,
	setActiveTui,
} from "../_shared/right-dock.ts";
import {
	AltLeaderComponent,
	buildAltLeaderBindings,
	encodeShortcutSequence,
	normalizeLeaderPrintableKey,
	parseBareAltKittyEvent,
} from "./alt-leader.ts";
import { MarginOverviewComponent } from "./render.ts";
import { MarginStore } from "./store.ts";

const execFileAsync = promisify(execFile);

const MIN_COLS = 60;
const MIN_ROWS = 14;
const POOL_SESSION = "_pi-mux";
const WATCH_DEBOUNCE_MS = 120;
const WATCHED_AGENT_FILES = new Set(["pi-agy.json", "agy-autocompact.json"]);

function formatCompactTokens(n: number): string {
	if (!n || n <= 0) return "0";
	if (n >= 1_000_000) {
		const m = (n / 1_000_000).toFixed(1);
		return `${m.endsWith(".0") ? m.slice(0, -2) : m}M`;
	}
	if (n >= 1_000) return `${Math.round(n / 1_000)}k`;
	return String(n);
}

function formatContextAgainstCompact(tokens: number | null | undefined, threshold: number): string {
	if (typeof tokens !== "number" || !Number.isFinite(tokens) || tokens < 0) return "";
	const safeThreshold = Math.max(1, threshold);
	const pct = Math.round((tokens / safeThreshold) * 100);
	return `${formatCompactTokens(tokens)}/${formatCompactTokens(safeThreshold)} (${pct}%)`;
}

function formatFooterModelFromSnapshot(snapshot: FooterSnapshot): string {
	if (!snapshot.modelId && !snapshot.modelName) return "no-model";
	const clean = cleanModelName({
		provider: snapshot.provider,
		id: snapshot.modelId,
		name: snapshot.modelName,
	});
	if (snapshot.modelReasoning && snapshot.thinkingLevel && snapshot.thinkingLevel !== "off") {
		return `${clean} · ${snapshot.thinkingLevel}`;
	}
	return clean;
}

export interface TmuxParkedPollerOptions {
	getEnv?: () => NodeJS.ProcessEnv;
	execTmux?: (args: string[]) => Promise<{ stdout: string }>;
	onParkedChange: (parked: boolean) => void;
}

export function createTmuxParkedPoller(opts: TmuxParkedPollerOptions): {
	check: () => void;
	setParked: (nextParked: boolean) => void;
	isParked: () => boolean;
	reset: () => void;
	dispose: () => void;
} {
	const getEnv = opts.getEnv ?? (() => process.env);
	const execTmux =
		opts.execTmux ?? ((args: string[]) => execFileAsync("tmux", args, { encoding: "utf8", timeout: 2000 }));
	let parked = false;
	let inFlight = false;
	let queued = false;
	let disposed = false;
	let seq = 0;

	const applyParked = (nextParked: boolean): void => {
		if (nextParked !== parked) {
			parked = nextParked;
			opts.onParkedChange(parked);
		}
	};

	const check = (): void => {
		if (disposed) return;
		const env = getEnv();
		const paneId = env.TMUX_PANE;
		if (!env.TMUX || !paneId) {
			seq += 1;
			queued = false;
			applyParked(false);
			return;
		}
		if (inFlight) {
			queued = true;
			return;
		}
		inFlight = true;
		const reqSeq = ++seq;
		const socket = env.PI_MUX_TMUX_SOCKET?.trim();
		const args = [...(socket ? ["-L", socket] : []), "display-message", "-t", paneId, "-p", "#{session_name}"];
		void execTmux(args)
			.then(({ stdout }) => {
				if (disposed || seq !== reqSeq) return;
				applyParked(stdout.trim() === POOL_SESSION);
			})
			.catch(() => {})
			.finally(() => {
				inFlight = false;
				if (queued && !disposed) {
					queued = false;
					check();
				}
			});
	};

	return {
		check,
		setParked(nextParked: boolean) {
			seq += 1;
			queued = false;
			applyParked(nextParked);
		},
		isParked: () => parked,
		reset() {
			disposed = false;
		},
		dispose() {
			disposed = true;
			queued = false;
			seq += 1;
			parked = false;
		},
	};
}

export default function marginOverview(pi: ExtensionAPI) {
	const cfg = readPiAgyConfig(getAgentDir());
	const toggleKey = cfg.keymaps.toggleMarginSidebar;
	const focusKey = cfg.keymaps.focusMarginSidebar;
	const leaderModeKey = cfg.keymaps.leaderMode;
	let latestKeymaps = cfg.keymaps;
	let leaderBindings = buildAltLeaderBindings(latestKeymaps);
	const rightOverviewPreferredWidth = (cols: number, _rows: number, both: boolean): number =>
		both ? Math.min(36, Math.max(26, Math.floor(cols * 0.23))) : Math.min(44, Math.max(28, Math.floor(cols * 0.26)));

	const store = new MarginStore();
	store.setUserHidden(cfg.marginOverview.sidebarHidden);
	let mounted = false;
	let btwOpen = false;
	let compactThreshold = cfg.autoCompact.thresholdTokens;
	let handle: OverlayHandle | null = null;
	let dockHandle: DockSlotHandle | null = null;
	let component: MarginOverviewComponent | null = null;
	let tuiRef: TUI | null = null;
	let closeOverlay: (() => void) | null = null;
	let latestCtx: ExtensionContext | null = null;
	let activeGetGitBranch: (() => string | null) | null = null;
	let lastOverviewCtxTokens: number | null = null;
	let agentWatcher: ReturnType<typeof watch> | null = null;
	let watchedAgentDir = "";
	let watchTimer: ReturnType<typeof setTimeout> | null = null;
	let disposed = false;

	// Alt Leader Mode state
	let leaderActive = false;
	let leaderPinned = false;
	let leaderDockHandle: DockSlotHandle | null = null;
	let leaderFarRightHandle: DockSlotHandle | null = null;
	let leaderOverlayHandle: OverlayHandle | null = null;
	let leaderOverlayClose: (() => void) | null = null;
	let leaderComp: AltLeaderComponent | null = null;
	let unsubTerminalInput: (() => void) | null = null;
	let bareAltDownAt: number | null = null;
	let bareAltDirty = false;
	let inBracketedPaste = false;
	let prevRightTab: "margin-overview" | "btw-chat" = "margin-overview";
	const BARE_ALT_TAP_MS = 250;
	const LEADER_MIN_DOCK_COLS = 80;
	const LEADER_MIN_DOCK_ROWS = 14;
	const LEADER_MIN_OVERLAY_COLS = 52;
	const LEADER_MIN_OVERLAY_ROWS = 12;

	const syncLeaderDock = (): void => {
		leaderDockHandle?.sync();
		leaderFarRightHandle?.sync();
	};

	const closeLeaderOverlay = (): void => {
		const close = leaderOverlayClose;
		leaderOverlayClose = null;
		leaderOverlayHandle = null;
		close?.();
	};

	const closeLeader = (opts?: { clearPinned?: boolean; restoreTab?: boolean }): void => {
		const wasActive = leaderActive;
		const wasPinned = leaderPinned;
		leaderActive = false;
		if (opts?.clearPinned) {
			leaderPinned = false;
		}
		if (!leaderActive && !leaderPinned) {
			closeLeaderOverlay();
			if (leaderDockHandle?.isFocused()) {
				leaderDockHandle.unfocus();
			}
			if (leaderFarRightHandle?.isFocused()) {
				leaderFarRightHandle.unfocus();
			}
		} else if (!leaderActive && leaderPinned && leaderOverlayHandle?.isFocused()) {
			leaderOverlayHandle.unfocus();
		}
		leaderComp?.invalidate();
		syncLeaderDock();
		if (opts?.restoreTab && (wasActive || (opts.clearPinned && wasPinned))) {
			restorePreviousRightTab();
		}
		tuiRef?.requestRender();
	};

	const restorePreviousRightTab = (): void => {
		if (prevRightTab === "btw-chat" && btwOpen) {
			// Preserve editor focus instead of re-focusing /btw on leader dismissal
			syncLeaderDock();
			tuiRef?.requestRender();
			return;
		}
		syncVisibility();
	};

	const openLeaderOverlay = (ctx: ExtensionContext): void => {
		if (ctx.mode !== "tui" || leaderOverlayHandle || leaderOverlayClose) return;
		const activeTui = tuiRef;
		if (!activeTui) return;
		void ctx.ui
			.custom<void>(
				(tui, theme, _kb, done) => {
					tuiRef = tui;
					leaderOverlayClose = () => done(undefined);
					const comp = new AltLeaderComponent({
						getTheme: () => ctx.ui.theme ?? theme,
						getAcpMode: () => getAcpBridgeState().mode,
						isPinned: () => leaderPinned,
						isArmed: () => leaderActive,
						isBtwOpen: () => btwOpen,
						isGeminiWeb: () => latestCtx?.model?.provider === "gemini-web",
						isFocused: () => Boolean(leaderOverlayHandle?.isFocused()),
						getRows: () => Math.min(16, Math.max(12, tui.terminal?.rows ?? 16)),
						onKey: (data: string) => handleLeaderKey(data),
					});
					return {
						render: (w: number) => comp.render(w),
						handleInput: (data: string) => comp.handleInput(data),
						handleMouse: (event) => comp.handleMouse(event),
						invalidate: () => comp.invalidate(),
						dispose: () => {
							leaderOverlayHandle = null;
							leaderOverlayClose = null;
						},
					};
				},
				{
					overlay: true,
					overlayOptions: () => ({
						anchor: "top-right",
						width: 34,
						minWidth: 28,
						maxHeight: 16,
						nonCapturing: !leaderActive,
						visible: (w: number, h: number) =>
							(leaderActive || leaderPinned) &&
							w >= LEADER_MIN_OVERLAY_COLS &&
							w < LEADER_MIN_DOCK_COLS &&
							h >= LEADER_MIN_OVERLAY_ROWS,
					}),
					onHandle: (h) => {
						leaderOverlayHandle = h;
						if (leaderActive) {
							h.focus();
						}
						tuiRef?.requestRender();
					},
				},
			)
			.catch(() => {
				leaderOverlayHandle = null;
				leaderOverlayClose = null;
			});
	};

	const openLeader = (ctx: ExtensionContext, opts?: { pin?: boolean; arm?: boolean }): void => {
		if (ctx.mode !== "tui") return;
		const cols = tuiRef?.terminal?.columns ?? 0;
		const rows = tuiRef?.terminal?.rows ?? 0;
		if ((cols > 0 && cols < LEADER_MIN_OVERLAY_COLS) || (rows > 0 && rows < LEADER_MIN_OVERLAY_ROWS)) {
			ctx.ui.notify("Terminal too small for Keys overlay (need >= 52x12).", "info");
			closeLeader({ clearPinned: true });
			return;
		}
		if (!leaderActive && !leaderPinned) {
			prevRightTab = btwOpen ? "btw-chat" : "margin-overview";
		}
		if (opts?.pin === true && opts?.arm !== true) {
			leaderPinned = true;
			leaderActive = false;
		} else {
			leaderActive = true;
			if (opts?.pin !== undefined) {
				leaderPinned = opts.pin;
			}
		}
		mountSidebar(ctx);
		const dock = tuiRef ? getExistingRightDock(tuiRef) : null;
		const useDock = Boolean(
			dock && (cols <= 0 || cols >= LEADER_MIN_DOCK_COLS) && (rows <= 0 || rows >= LEADER_MIN_DOCK_ROWS),
		);
		if (useDock) {
			closeLeaderOverlay();
			leaderComp?.invalidate();
			syncLeaderDock();
		} else {
			syncLeaderDock();
			openLeaderOverlay(ctx);
			if (leaderActive) {
				leaderOverlayHandle?.focus();
			} else if (leaderOverlayHandle?.isFocused()) {
				leaderOverlayHandle.unfocus();
			}
		}
		tuiRef?.requestRender();
	};

	const toggleLeader = (ctx: ExtensionContext | null): void => {
		if (ctx?.mode !== "tui") return;
		if (leaderActive) {
			closeLeader({ restoreTab: !leaderPinned });
			return;
		}
		openLeader(ctx, { arm: true });
	};

	const selectRightTab = (id: "margin-overview" | "btw-chat" | "alt-leader"): void => {
		const ctx = latestCtx;
		if (id === "alt-leader") {
			if (btwOpen && leaderPinned && !leaderActive) {
				closeLeader({ clearPinned: true, restoreTab: true });
				return;
			}
			if (ctx) openLeader(ctx, { pin: true });
			return;
		}
		closeLeader({ clearPinned: true });
		if (id === "btw-chat") {
			pi.events.emit("right-dock:select-tab", { id: "btw-chat", focus: true });
			return;
		}
		if (btwOpen || store.state.externalHidden) {
			btwOpen = false;
			pi.events.emit("btw:close", undefined);
			store.setExternalHidden(false);
		}
		setUserHiddenLocal(false);
		if (ctx) mountSidebar(ctx);
		syncVisibility();
	};

	const cycleRightTab = (delta: 1 | -1): void => {
		const order: Array<"margin-overview" | "btw-chat" | "alt-leader"> = ["margin-overview", "btw-chat", "alt-leader"];
		const current: "margin-overview" | "btw-chat" | "alt-leader" =
			leaderActive || leaderPinned ? "alt-leader" : btwOpen ? "btw-chat" : "margin-overview";
		const idx = order.indexOf(current);
		const next = order[(idx + delta + order.length) % order.length] ?? "margin-overview";
		selectRightTab(next);
	};

	const handleLeaderKey = (data: string): void => {
		if (matchesKey(data, "escape") || (leaderModeKey && matchesKey(data, leaderModeKey as KeyId))) {
			if (leaderActive && leaderPinned) {
				closeLeader({ restoreTab: false });
			} else {
				closeLeader({ clearPinned: true, restoreTab: true });
			}
			return;
		}
		if (matchesKey(data, "shift+tab")) {
			cycleRightTab(-1);
			return;
		}
		if (matchesKey(data, "tab")) {
			cycleRightTab(1);
			return;
		}
		const normalized = normalizeLeaderPrintableKey(data).toLowerCase();
		const activeBindings =
			latestCtx?.model?.provider === "gemini-web"
				? buildAltLeaderBindings(latestKeymaps, { isGeminiWeb: true })
				: leaderBindings;
		const action = activeBindings[normalized];
		if (!action) {
			if (leaderActive) {
				closeLeader({ restoreTab: !leaderPinned });
			}
			return;
		}
		if (action.kind === "pin") {
			leaderPinned = !leaderPinned;
			if (leaderPinned) {
				leaderActive = false;
				if (leaderOverlayHandle?.isFocused()) {
					leaderOverlayHandle.unfocus();
				}
				leaderComp?.invalidate();
				syncLeaderDock();
				tuiRef?.requestRender();
			} else {
				closeLeader({ clearPinned: true, restoreTab: true });
			}
			return;
		}
		if (action.kind === "acp-mode") {
			closeLeader({ restoreTab: !leaderPinned });
			requestAcpMode(pi, action.mode);
			return;
		}
		if (action.kind === "event") {
			closeLeader({ restoreTab: !leaderPinned });
			pi.events.emit(action.event, action.payload);
			return;
		}
		const forceClearPinned = btwOpen && action.kind === "shortcut" && (normalized === "," || normalized === "h");
		closeLeader({ clearPinned: forceClearPinned, restoreTab: !leaderPinned || forceClearPinned });
		const seq = encodeShortcutSequence(action.keyId);
		const dock = tuiRef ? getExistingRightDock(tuiRef) : null;
		if (seq && dock) {
			dock.dispatchExtensionShortcut(seq);
		}
	};

	const installTerminalInput = (tui: TUI): void => {
		const candidate = tui as TUI & {
			addInputListener?: (fn: (data: string) => { consume?: boolean; data?: string } | undefined) => () => void;
		};
		if (typeof candidate.addInputListener !== "function") return;
		unsubTerminalInput?.();
		unsubTerminalInput = candidate.addInputListener((data: string) => {
			if (data.includes("\x1b[200~")) {
				inBracketedPaste = true;
			}
			if (inBracketedPaste) {
				if (data.includes("\x1b[201~")) {
					inBracketedPaste = false;
				}
				return undefined;
			}

			// Check passive bare-Alt press/release BEFORE filtering key-release events
			const bareAlt = parseBareAltKittyEvent(data);
			if (bareAlt === "press") {
				bareAltDownAt = Date.now();
				bareAltDirty = false;
				return undefined;
			}
			if (bareAlt === "release") {
				const downAt = bareAltDownAt;
				const dirty = bareAltDirty;
				bareAltDownAt = null;
				bareAltDirty = false;
				if (downAt !== null && !dirty && Date.now() - downAt <= BARE_ALT_TAP_MS) {
					toggleLeader(latestCtx);
					return { consume: true };
				}
				return undefined;
			}

			if (isKeyRelease(data)) return undefined;
			if (data === "\x1b[I" || data === "\x1b[O" || data.startsWith("\x1b[<")) return undefined;

			if (bareAltDownAt !== null) {
				bareAltDirty = true;
			}

			// Narrow overlay owns its own input capture while focused
			if (leaderOverlayHandle?.isFocused()) {
				return undefined;
			}

			// Auto-close leader if viewport shrank below minimum overlay dimensions
			if (leaderActive || leaderPinned) {
				const cols = tui.terminal?.columns ?? 0;
				const rows = tui.terminal?.rows ?? 0;
				if ((cols > 0 && cols < LEADER_MIN_OVERLAY_COLS) || (rows > 0 && rows < LEADER_MIN_OVERLAY_ROWS)) {
					closeLeader({ clearPinned: true });
					return undefined;
				}
			}

			if (leaderActive) {
				handleLeaderKey(data);
				return { consume: true };
			}

			if (leaderModeKey && matchesKey(data, leaderModeKey as KeyId)) {
				toggleLeader(latestCtx);
				return { consume: true };
			}
			return undefined;
		});
	};

	const persistUserHidden = (hidden: boolean): void => {
		try {
			const agentDir = getAgentDir();
			const cur = readPiAgyConfig(agentDir);
			if (cur.marginOverview.sidebarHidden !== hidden) {
				updatePiAgySection(agentDir, "marginOverview", { sidebarHidden: hidden });
			}
		} catch {}
	};

	const setUserHiddenLocal = (hidden: boolean): void => {
		store.setUserHidden(hidden);
		persistUserHidden(hidden);
	};

	const isSidebarVisibleNow = (tui?: TUI | null): boolean => {
		const t = tui ?? tuiRef;
		const cols = t?.terminal?.columns ?? 0;
		const rows = t?.terminal?.rows ?? 0;
		if (cols > 0 && cols < MIN_COLS) return false;
		if (rows > 0 && rows < MIN_ROWS) return false;
		return store.shouldShow();
	};

	const parkedPoller = createTmuxParkedPoller({
		onParkedChange: (parked) => {
			if (parked) blurOverviewUi();
			syncPauseState();
		},
	});

	const syncPauseState = (tui?: TUI | null): void => {
		const paused = parkedPoller.isParked() || !isSidebarVisibleNow(tui);
		store.setTimersPaused(paused);
	};

	const blurOverviewUi = (): void => {
		if (leaderActive) {
			closeLeader({ restoreTab: !leaderPinned });
		}
		if (leaderDockHandle?.isFocused()) {
			leaderDockHandle.unfocus();
		}
		if (leaderFarRightHandle?.isFocused()) {
			leaderFarRightHandle.unfocus();
		}
		const hadModal = store.state.modal !== null;
		const hadFocus = store.state.focused || Boolean(handle?.isFocused());
		if (!hadModal && !hadFocus) return;
		store.setModal(null);
		store.setFocused(false);
		if (dockHandle?.isDocked()) {
			dockHandle.unfocus();
		} else {
			handle?.unfocus();
		}
		component?.invalidate();
		tuiRef?.requestRender();
	};

	const checkTmuxParkedAsync = (): void => {
		if (disposed) return;
		parkedPoller.check();
	};

	const refreshFooterState = (
		ctx: ExtensionContext | null,
		branchOverride?: string | null,
		modelOverride?: ExtensionContext["model"],
	): void => {
		const acp = getAcpBridgeState();
		const model = modelOverride !== undefined ? modelOverride : ctx?.model;
		const provider = model?.provider ?? "";
		const modelId = model?.id ?? "";
		const modelName = model?.name ?? "";
		const modelReasoning = Boolean(model?.reasoning);
		let thinkingLevel = "";
		if (ctx) {
			try {
				thinkingLevel = pi.getThinkingLevel?.() ?? "";
			} catch {
				thinkingLevel = "";
			}
		}
		const agyMode = acp.mode ?? "";
		const isAgy = isAgyProvider(provider);
		const isGeminiWeb = provider === "gemini-web";

		const overviewTokens =
			typeof store.state.overview?.context?.tokens === "number" ? store.state.overview.context.tokens : null;
		let staleCompact = false;
		let tokens: number | null = null;
		let piCtxText = "";
		if (!isGeminiWeb) {
			const branchEntries = isAgy ? (ctx?.sessionManager?.getBranch?.() ?? []) : [];
			staleCompact = isAgy && isPostCompactStaleUsage(branchEntries);
			const usage = ctx?.getContextUsage?.();
			tokens = typeof usage?.tokens === "number" ? usage.tokens : overviewTokens;
			piCtxText = staleCompact
				? formatCompactedContext(compactThreshold)
				: formatContextAgainstCompact(tokens, compactThreshold);
		}
		lastOverviewCtxTokens = overviewTokens;

		const gitBranch =
			branchOverride !== undefined ? branchOverride : (activeGetGitBranch?.() ?? store.state.gitBranch);

		const { changed: snapChanged } = updateFooterSnapshot(
			{
				provider,
				modelId,
				modelName,
				modelReasoning,
				thinkingLevel,
				agyMode,
				wantedMode: acp.wantedMode ?? "",
				cid: acp.cid,
				connected: acp.connected,
				gitBranch,
				piCtxText,
				compactThreshold,
				tokens,
				isPostCompactStale: staleCompact,
			},
			acp,
		);

		const metaChanged = store.setFooterMeta(
			{
				modelId,
				thinkingLevel,
				agyMode,
				gitBranch,
				piCtxText,
			},
			true,
		);

		if (metaChanged) {
			component?.invalidate();
		}
		if (snapChanged || metaChanged) {
			tuiRef?.requestRender();
		}
	};

	const syncVisibility = () => {
		const show = store.shouldShow();
		if (!show) {
			if (store.state.modal !== null) {
				store.setModal(null);
			}
			if (store.state.focused || dockHandle?.isFocused() || handle?.isFocused()) {
				store.setFocused(false);
				dockHandle?.unfocus();
				handle?.unfocus();
			}
		}
		if (dockHandle?.isDocked()) {
			dockHandle.sync();
		} else {
			handle?.setHidden(!show);
		}
		syncPauseState();
		component?.invalidate();
		tuiRef?.requestRender();
	};

	const applyExternalConfigSync = (): void => {
		if (disposed) return;
		let nextCfg: ReturnType<typeof readPiAgyConfig>;
		try {
			nextCfg = readPiAgyConfig(getAgentDir(), { strict: true });
		} catch {
			return;
		}
		if (nextCfg.marginOverview.sidebarHidden !== store.state.userHidden) {
			store.setUserHidden(nextCfg.marginOverview.sidebarHidden);
			if (!nextCfg.marginOverview.sidebarHidden && latestCtx) {
				mountSidebar(latestCtx);
			}
			syncVisibility();
		}
		if (nextCfg.autoCompact.thresholdTokens !== compactThreshold) {
			compactThreshold = nextCfg.autoCompact.thresholdTokens;
			refreshFooterState(latestCtx);
			component?.invalidate();
			tuiRef?.requestRender();
		}
		latestKeymaps = nextCfg.keymaps;
		leaderBindings = buildAltLeaderBindings(latestKeymaps);
		leaderComp?.invalidate();
		if (leaderActive || leaderPinned) {
			syncLeaderDock();
		}
	};

	const stopAgentWatcher = (): void => {
		if (watchTimer) {
			clearTimeout(watchTimer);
			watchTimer = null;
		}
		try {
			agentWatcher?.close();
		} catch {}
		agentWatcher = null;
		watchedAgentDir = "";
	};

	const ensureAgentWatcher = (): void => {
		if (disposed) return;
		const agentDir = getAgentDir();
		if (agentWatcher && watchedAgentDir === agentDir) return;
		stopAgentWatcher();
		try {
			mkdirSync(agentDir, { recursive: true, mode: 0o700 });
		} catch {}
		try {
			const watcher = watch(agentDir, (_eventType, filename) => {
				const name = filename ? String(filename) : "";
				if (name && !WATCHED_AGENT_FILES.has(name)) return;
				if (watchTimer) clearTimeout(watchTimer);
				watchTimer = setTimeout(() => {
					watchTimer = null;
					applyExternalConfigSync();
				}, WATCH_DEBOUNCE_MS);
				watchTimer.unref?.();
			});
			(watcher as { unref?: () => void }).unref?.();
			watcher.on("error", () => {});
			agentWatcher = watcher;
			watchedAgentDir = agentDir;
		} catch {}
	};

	const unsubscribe = store.subscribe(() => {
		const ovTokens =
			typeof store.state.overview?.context?.tokens === "number" ? store.state.overview.context.tokens : null;
		if (ovTokens !== lastOverviewCtxTokens) {
			refreshFooterState(latestCtx);
		}
		if (component) component.invalidate();
		tuiRef?.requestRender();
	});

	const initialAcp = getAcpBridgeState();
	store.syncAcpState(initialAcp.cid, initialAcp.mode);
	const unsubAcp = subscribeAcpBridge(pi, (acp) => {
		store.syncAcpState(acp.cid, acp.mode);
		if (latestCtx) {
			refreshFooterState(latestCtx);
		}
		leaderComp?.invalidate();
		if (leaderActive || leaderPinned) {
			syncLeaderDock();
		}
	});

	const unsubMuxParked = pi.events.on("mux:parked", (data) => {
		const rec = data as { parked?: unknown } | undefined;
		parkedPoller.setParked(Boolean(rec?.parked));
	});

	const unsubMuxBlur = pi.events.on("mux:blur", () => {
		blurOverviewUi();
	});

	const unsubSuspend = pi.events.on("margin:suspend", () => {
		btwOpen = true;
		if (leaderActive) {
			closeLeader({ restoreTab: false });
		} else {
			leaderComp?.invalidate();
			syncLeaderDock();
		}
		store.setExternalHidden(true);
		syncVisibility();
	});

	const unsubSelectTab = pi.events.on("right-dock:select-tab", (data) => {
		const payload = data as { id?: unknown } | undefined;
		const id = typeof payload?.id === "string" ? payload.id : "";
		if (!id || id === "alt-leader") return;
		closeLeader({ clearPinned: true });
	});

	const unsubResume = pi.events.on("margin:resume", () => {
		btwOpen = false;
		store.setExternalHidden(false);
		syncVisibility();
	});

	const unsubModelEffort = pi.events.on("model-effort:changed", () => {
		refreshFooterState(latestCtx);
		component?.invalidate();
		tuiRef?.requestRender();
	});

	const unsubCompact = pi.events.on("autocompact:changed", (data) => {
		const t = (data as { thresholdTokens?: unknown } | undefined)?.thresholdTokens;
		if (typeof t === "number" && t >= MIN_COMPACT_THRESHOLD_TOKENS && t <= MAX_COMPACT_THRESHOLD_TOKENS) {
			compactThreshold = Math.round(t);
			refreshFooterState(latestCtx);
			component?.invalidate();
			tuiRef?.requestRender();
		}
	});

	const unsubCompactDone = pi.events.on("autocompact:completed", () => {
		refreshFooterState(latestCtx);
		component?.invalidate();
		tuiRef?.requestRender();
	});

	let unsubFooterSlots: Array<() => void> = [];
	const registerSlots = () => {
		for (const u of unsubFooterSlots) u();
		unsubFooterSlots = [
			registerFooterSlot({
				id: "margin-overview:model",
				side: "left",
				priority: 10,
				render: ({ snapshot, theme }) => theme.fg("muted", formatFooterModelFromSnapshot(snapshot)),
			}),
			registerFooterSlot({
				id: "margin-overview:ctx",
				side: "right",
				priority: 10,
				render: ({ snapshot, theme }) => (snapshot.piCtxText ? theme.fg("dim", snapshot.piCtxText) : ""),
			}),
			registerFooterSlot({
				id: "margin-overview:branch",
				side: "right",
				priority: 20,
				render: ({ snapshot, theme }) => (snapshot.gitBranch ? theme.fg("dim", `git: ${snapshot.gitBranch}`) : ""),
			}),
		];
	};

	const unregisterSlots = () => {
		for (const u of unsubFooterSlots) u();
		unsubFooterSlots = [];
	};

	const mountFooter = (ctx: ExtensionContext) => {
		if (ctx.mode !== "tui") return;
		registerSlots();
		ctx.ui.setFooter((tui, theme, footerData) => {
			tuiRef = tui;
			setActiveTui(tui);
			activeGetGitBranch = () => footerData.getGitBranch();
			refreshFooterState(latestCtx, footerData.getGitBranch());

			const unsubBranch = footerData.onBranchChange(() => {
				refreshFooterState(latestCtx, footerData.getGitBranch());
				component?.invalidate();
				tui.requestRender();
			});

			return {
				dispose() {
					unsubBranch();
					activeGetGitBranch = null;
				},
				invalidate() {},
				// Pure read-only render reading cached FooterSnapshot + composable footer slots.
				render(width: number): string[] {
					const docked = Boolean(dockHandle?.isDocked());
					const cols = tui.terminal?.columns ?? width;
					const rows = tui.terminal?.rows ?? 0;
					const marginVisible = isSidebarVisibleNow(tui);
					const btwFallback = !marginVisible && btwOpen && cols >= MIN_COLS && rows >= 12;
					const sidebarActive = !docked && (marginVisible || btwFallback);
					const sidebarW = !sidebarActive
						? 0
						: marginVisible
							? Math.min(44, Math.max(28, Math.floor(cols * 0.26)))
							: Math.max(34, Math.floor(cols * 0.5));
					const barWidth = sidebarActive ? Math.max(16, Math.min(width, cols - sidebarW - 1)) : width;

					return [renderFooterLine({ width: barWidth, theme })];
				},
			};
		});
	};

	const mountSidebar = (ctx: ExtensionContext) => {
		if (ctx.mode !== "tui" || mounted) return;
		const dock = tuiRef ? getOrCreateRightDock(tuiRef) : null;
		if (dock && tuiRef) {
			mounted = true;
			const activeTui = tuiRef;
			const compatHandle: OverlayHandle = {
				hide: () => {
					store.setModal(null);
					setUserHiddenLocal(true);
					syncVisibility();
				},
				setHidden: (hidden: boolean) => {
					if (hidden) store.setModal(null);
					setUserHiddenLocal(hidden);
					syncVisibility();
				},
				isHidden: () => !store.shouldShow(),
				focus: () => dockHandle?.focus(),
				unfocus: () => dockHandle?.unfocus(),
				isFocused: () => dockHandle?.isFocused() ?? false,
				getBounds: () => undefined,
			};
			const comp = new MarginOverviewComponent(
				store,
				activeTui,
				() => ctx.ui.theme,
				() => compatHandle,
				(text) => ctx.ui.pasteToEditor(text),
				{
					fullHeight: true,
					toggleKey,
					focusKey,
					getRows: () => Math.max(1, (activeTui.terminal?.rows ?? 24) - dock.getHeaderRows("right")),
					onHide: () => {
						store.setModal(null);
						setUserHiddenLocal(true);
						syncVisibility();
					},
				},
			);
			component = comp;
			handle = compatHandle;
			dockHandle = dock.register({
				id: "margin-overview",
				priority: 10,
				tabLabel: "Overview",
				tabOrder: 10,
				getTheme: () => ctx.ui.theme,
				component: comp,
				isVisible: (w, h) => w >= MIN_COLS && h >= MIN_ROWS && store.shouldShow(),
				preferredWidth: rightOverviewPreferredWidth,
				onFocusChange: (focused) => {
					store.setFocused(focused);
					component?.invalidate();
				},
			});
			leaderComp = new AltLeaderComponent({
				getTheme: () => ctx.ui.theme,
				getAcpMode: () => getAcpBridgeState().mode,
				isPinned: () => leaderPinned,
				isArmed: () => leaderActive,
				isBtwOpen: () => btwOpen,
				isGeminiWeb: () => latestCtx?.model?.provider === "gemini-web",
				isFocused: () => Boolean(leaderDockHandle?.isFocused() || leaderFarRightHandle?.isFocused()),
				getRows: () => Math.max(1, (activeTui.terminal?.rows ?? 24) - (btwOpen ? 0 : dock.getHeaderRows("right"))),
				onKey: (data: string) => handleLeaderKey(data),
			});
			leaderDockHandle = dock.register({
				id: "alt-leader",
				priority: 30,
				tabLabel: "Keys",
				tabOrder: 30,
				getTheme: () => ctx.ui.theme,
				component: leaderComp,
				isVisible: (w, h) =>
					!btwOpen && (leaderActive || leaderPinned) && w >= LEADER_MIN_DOCK_COLS && h >= LEADER_MIN_DOCK_ROWS,
				preferredWidth: rightOverviewPreferredWidth,
				onFocusChange: () => {
					leaderComp?.invalidate();
				},
			});
			leaderFarRightHandle = dock.register({
				id: "alt-leader-aux",
				side: "far-right",
				priority: 30,
				suppressLeft: true,
				getTheme: () => ctx.ui.theme,
				component: leaderComp,
				isVisible: (w, h) =>
					btwOpen && (leaderActive || leaderPinned) && w >= LEADER_MIN_DOCK_COLS && h >= LEADER_MIN_DOCK_ROWS,
				preferredWidth: (cols) => computeCompactLeftWidth(cols),
				onFocusChange: () => {
					leaderComp?.invalidate();
				},
			});
			installTerminalInput(activeTui);
			closeOverlay = () => {
				leaderDockHandle?.dispose();
				leaderDockHandle = null;
				leaderFarRightHandle?.dispose();
				leaderFarRightHandle = null;
				leaderComp = null;
				dockHandle?.dispose();
				dockHandle = null;
				component = null;
				handle = null;
				mounted = false;
			};
			return;
		}

		mounted = true;

		void ctx.ui
			.custom<void>(
				(tui, theme, _kb, done) => {
					tuiRef = tui;
					closeOverlay = () => done(undefined);
					const comp = new MarginOverviewComponent(
						store,
						tui,
						() => ctx.ui.theme ?? theme,
						() => handle,
						(text) => ctx.ui.pasteToEditor(text),
						{
							toggleKey,
							focusKey,
							onHide: () => {
								store.setModal(null);
								setUserHiddenLocal(true);
								syncVisibility();
							},
						},
					);
					component = comp;
					return {
						render: (w: number) => comp.render(w),
						handleInput: (data: string) => comp.handleInput(data),
						invalidate: () => comp.invalidate(),
						dispose: () => {
							component = null;
							tuiRef = null;
							handle = null;
							closeOverlay = null;
							mounted = false;
						},
					};
				},
				{
					overlay: true,
					overlayOptions: () => ({
						anchor: "top-right",
						width: "26%",
						minWidth: 28,
						maxHeight: "100%",
						nonCapturing: true,
						visible: (w: number, h: number) => w >= MIN_COLS && h >= MIN_ROWS && store.shouldShow(),
					}),
					onHandle: (h) => {
						handle = h;
						h.setHidden(!store.shouldShow());
						syncPauseState(tuiRef);
						tuiRef?.requestRender();
					},
				},
			)
			.catch(() => {
				mounted = false;
				handle = null;
				component = null;
			});
	};

	const toggleVisibility = (ctx: ExtensionContext) => {
		if (ctx.mode !== "tui") return;
		closeLeader({ clearPinned: true });
		if (!store.state.isAgy) {
			ctx.ui.notify("Margin Overview is active on Antigravity models.", "info");
			return;
		}
		if (store.state.externalHidden) {
			btwOpen = false;
			pi.events.emit("btw:close", undefined);
			store.setExternalHidden(false);
			setUserHiddenLocal(false);
			mountSidebar(ctx);
			syncVisibility();
			return;
		}
		const nextHidden = !store.state.userHidden;
		setUserHiddenLocal(nextHidden);
		if (!nextHidden) {
			mountSidebar(ctx);
		}
		syncVisibility();
	};

	const toggleFocus = (ctx: ExtensionContext) => {
		if (ctx.mode !== "tui") return;
		closeLeader({ clearPinned: true });
		if (!store.state.isAgy) {
			ctx.ui.notify("Margin Overview is active on Antigravity models.", "info");
			return;
		}
		const cols = tuiRef?.terminal?.columns ?? 0;
		const rows = tuiRef?.terminal?.rows ?? 0;
		if ((cols > 0 && cols < MIN_COLS) || (rows > 0 && rows < MIN_ROWS)) {
			return;
		}
		let unhid = false;
		if (store.state.externalHidden) {
			btwOpen = false;
			pi.events.emit("btw:close", undefined);
			store.setExternalHidden(false);
			unhid = true;
		}
		if (store.state.userHidden) {
			setUserHiddenLocal(false);
			unhid = true;
		}
		mountSidebar(ctx);
		if (unhid) {
			syncVisibility();
		}
		if (!store.shouldShow()) {
			return;
		}
		if (!handle) {
			queueMicrotask(() => {
				const nextCols = tuiRef?.terminal?.columns ?? 0;
				const nextRows = tuiRef?.terminal?.rows ?? 0;
				if (
					handle &&
					store.shouldShow() &&
					(nextCols <= 0 || nextCols >= MIN_COLS) &&
					(nextRows <= 0 || nextRows >= MIN_ROWS)
				) {
					store.setFocused(true);
					handle.focus();
					component?.invalidate();
					tuiRef?.requestRender();
				}
			});
			return;
		}
		if (handle.isFocused()) {
			store.setFocused(false);
			handle.unfocus();
		} else {
			store.setFocused(true);
			handle.focus();
		}
		component?.invalidate();
		tuiRef?.requestRender();
	};

	pi.on("session_start", (_event, ctx) => {
		disposed = false;
		parkedPoller.reset();
		latestCtx = ctx;
		const latestCfg = readPiAgyConfig(getAgentDir());
		latestKeymaps = latestCfg.keymaps;
		leaderBindings = buildAltLeaderBindings(latestKeymaps);
		compactThreshold = latestCfg.autoCompact.thresholdTokens;
		store.setUserHidden(latestCfg.marginOverview.sidebarHidden);
		const acp = getAcpBridgeState();
		store.resetSession({
			cwd: ctx.cwd,
			provider: ctx.model?.provider,
			branch: ctx.sessionManager.getBranch(),
			cid: acp.cid,
		});
		store.setModelProvider(ctx.model?.provider, ctx.model?.id);
		mountFooter(ctx);
		mountSidebar(ctx);
		refreshFooterState(ctx);
		if (ctx.mode === "tui") {
			store.startQuotaPolling();
		}
		if (ctx.mode === "tui" || ctx.hasUI) {
			ensureAgentWatcher();
		}
		syncVisibility();
		checkTmuxParkedAsync();
	});

	pi.on("session_tree", (_event, ctx) => {
		latestCtx = ctx;
		const acp = getAcpBridgeState();
		store.resetSession({
			cwd: ctx.cwd,
			provider: ctx.model?.provider,
			branch: ctx.sessionManager.getBranch(),
			cid: acp.cid,
		});
		store.setModelProvider(ctx.model?.provider, ctx.model?.id);
		refreshFooterState(ctx);
		syncVisibility();
		checkTmuxParkedAsync();
	});

	pi.on("model_select", (event, ctx) => {
		latestCtx = ctx;
		store.setModelProvider(event.model?.provider ?? ctx.model?.provider, event.model?.id ?? ctx.model?.id);
		refreshFooterState(ctx, undefined, event.model);
		leaderComp?.invalidate();
		if (leaderActive || leaderPinned) {
			syncLeaderDock();
		}
		syncVisibility();
	});

	pi.on("input", () => {
		checkTmuxParkedAsync();
		return { action: "continue" };
	});

	pi.on("agent_start", (_event, ctx) => {
		latestCtx = ctx;
		parkedPoller.setParked(false);
		syncPauseState();
		store.onAgentStart(ctx.cwd);
	});

	pi.on("tool_execution_start", () => {
		store.onActivity();
	});

	pi.on("tool_execution_end", () => {
		store.onActivity();
	});

	pi.on("turn_end", (_event, ctx) => {
		latestCtx = ctx;
		store.syncBranch(ctx.sessionManager.getBranch());
		store.onActivity();
		refreshFooterState(ctx);
	});

	pi.on("agent_end", (_event, ctx) => {
		latestCtx = ctx;
		store.onAgentSettled(ctx.sessionManager.getBranch());
		refreshFooterState(ctx);
	});

	pi.on("agent_settled", (_event, ctx) => {
		latestCtx = ctx;
		store.onAgentSettled(ctx.sessionManager.getBranch());
		refreshFooterState(ctx);
	});

	pi.on("session_shutdown", () => {
		disposed = true;
		stopAgentWatcher();
		unsubscribe();
		unsubAcp();
		unsubMuxParked();
		unsubMuxBlur();
		unsubSuspend();
		unsubSelectTab();
		unsubResume();
		unsubModelEffort();
		unsubCompact();
		unsubCompactDone();
		unsubTerminalInput?.();
		unsubTerminalInput = null;
		closeLeader({ clearPinned: true });
		unregisterSlots();
		btwOpen = false;
		bareAltDownAt = null;
		bareAltDirty = false;
		inBracketedPaste = false;
		parkedPoller.dispose();
		activeGetGitBranch = null;
		store.dispose();
		const shuttingTui = tuiRef;
		closeOverlay?.();
		if (shuttingTui && getActiveTui() === shuttingTui) {
			setActiveTui(null);
		}
		leaderDockHandle = null;
		leaderFarRightHandle = null;
		leaderComp = null;
		dockHandle = null;
		handle = null;
		component = null;
		tuiRef = null;
		latestCtx = null;
		mounted = false;
	});

	if (leaderModeKey) {
		pi.registerShortcut(leaderModeKey as KeyId, {
			description: "Toggle Alt Leader Mode (Keys cheat sheet)",
			handler: (ctx) => toggleLeader(ctx),
		});
	}

	if (toggleKey) {
		pi.registerShortcut(toggleKey as KeyId, {
			description: "Toggle Margin Overview sidebar",
			handler: (ctx) => toggleVisibility(ctx),
		});
	}

	pi.registerShortcut(focusKey as KeyId, {
		description: "Focus or unfocus Margin Overview sidebar",
		handler: (ctx) => toggleFocus(ctx),
	});

	pi.registerCommand("keys", {
		description: "Open or toggle the Alt Leader Mode Keys panel (/keys [pin | close])",
		handler: async (args, ctx) => {
			const sub = (args || "").trim().toLowerCase();
			if (sub === "close") {
				closeLeader({ clearPinned: true, restoreTab: true });
				return;
			}
			if (sub === "pin") {
				openLeader(ctx, { pin: true });
				return;
			}
			toggleLeader(ctx);
		},
	});

	pi.registerCommand("margin", {
		description: "Control Margin Overview sidebar (toggle | focus | show | hide | refresh)",
		handler: async (args, ctx) => {
			const sub = (args || "toggle").trim().toLowerCase();
			if (sub === "focus") {
				toggleFocus(ctx);
			} else if (sub === "show") {
				if (!store.state.isAgy) {
					ctx.ui.notify("Margin Overview is active on Antigravity models.", "info");
					return;
				}
				if (store.state.externalHidden) {
					pi.events.emit("btw:close", undefined);
					store.setExternalHidden(false);
				}
				setUserHiddenLocal(false);
				mountSidebar(ctx);
				syncVisibility();
			} else if (sub === "hide") {
				setUserHiddenLocal(true);
				syncVisibility();
			} else if (sub === "refresh") {
				store.poll({ force: true, triggerTopics: false });
				void store.refreshQuota({ force: true });
				ctx.ui.notify("Margin Overview refreshed.", "info");
			} else {
				toggleVisibility(ctx);
			}
		},
	});
}
