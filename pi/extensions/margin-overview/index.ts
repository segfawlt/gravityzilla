import { execFile } from "node:child_process";
import { mkdirSync, watch } from "node:fs";
import { promisify } from "node:util";
import { type ExtensionAPI, type ExtensionContext, getAgentDir } from "@earendil-works/pi-coding-agent";
import type { KeyId, OverlayHandle, TUI } from "@earendil-works/pi-tui";
import { getAcpBridgeState, subscribeAcpBridge } from "../_shared/acp-bridge.ts";
import { formatCompactedContext, isPostCompactStaleUsage } from "../_shared/compact-state.ts";
import {
	MAX_COMPACT_THRESHOLD_TOKENS,
	MIN_COMPACT_THRESHOLD_TOKENS,
	readPiAgyConfig,
	updatePiAgySection,
} from "../_shared/config.ts";
import { type FooterSnapshot, registerFooterSlot, renderFooterLine, updateFooterSnapshot } from "../_shared/footer.ts";
import { cleanModelName, isAgyProvider } from "../_shared/models.ts";
import { type DockSlotHandle, getActiveTui, getOrCreateRightDock, setActiveTui } from "../_shared/right-dock.ts";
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
		store.setExternalHidden(true);
		syncVisibility();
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
							: Math.max(34, Math.floor(cols * 0.34));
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
				component: comp,
				isVisible: (w, h) => w >= MIN_COLS && h >= MIN_ROWS && store.shouldShow(),
				preferredWidth: (cols, _rows, both) =>
					both
						? Math.min(36, Math.max(26, Math.floor(cols * 0.23)))
						: Math.min(44, Math.max(28, Math.floor(cols * 0.26))),
				onFocusChange: (focused) => {
					store.setFocused(focused);
					component?.invalidate();
				},
			});
			closeOverlay = () => {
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
		unsubResume();
		unsubModelEffort();
		unsubCompact();
		unsubCompactDone();
		unregisterSlots();
		btwOpen = false;
		parkedPoller.dispose();
		activeGetGitBranch = null;
		store.dispose();
		const shuttingTui = tuiRef;
		closeOverlay?.();
		if (shuttingTui && getActiveTui() === shuttingTui) {
			setActiveTui(null);
		}
		dockHandle = null;
		handle = null;
		component = null;
		tuiRef = null;
		latestCtx = null;
		mounted = false;
	});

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
