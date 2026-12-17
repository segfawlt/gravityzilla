import { existsSync, mkdirSync, rmSync, statSync, watch, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import {
	type ExtensionAPI,
	type ExtensionCommandContext,
	type ExtensionContext,
	getAgentDir,
	SessionManager,
} from "@earendil-works/pi-coding-agent";
import type { KeyId, TUI } from "@earendil-works/pi-tui";
import { muxRuntimePaths } from "../_shared/bins.ts";
import { readPiAgyConfig } from "../_shared/config.ts";
import { type DockSlotHandle, getActiveTui, getOrCreateRightDock, setActiveTui } from "../_shared/right-dock.ts";
import { deleteSessionAndConversation, readArchivedSessions, writeArchivedSessions } from "./archive.ts";
import { expandUserPath, isExistingDirectory, isHomeDir } from "./folders.ts";
import {
	defaultHeartbeatDir,
	findDoubleAttachConflict,
	findLiveBySessionFile,
	hasStaleHeartbeats,
	heartbeatFilePath,
	isTmuxPaneId,
	listActiveHeartbeats,
	resolveHeartbeatSlotId,
	type SessionHeartbeat,
	SessionHeartbeatTracker,
} from "./heartbeat.ts";
import {
	closeBackgroundLiveSession,
	readSidebarUiState,
	spawnDetachedCurrentCleanup,
	writeSidebarUiState,
} from "./lifecycle.ts";
import {
	type CatalogSessionItem,
	extractSessionTailMeta,
	type OpenedSessionItem,
	readSessionHeaderCwd,
	SessionProgressCache,
} from "./progress.ts";
import { OpenedSessionsSidebar } from "./sidebar.ts";
import { SessionMuxPicker, type SwitcherAction } from "./switcher.ts";
import {
	activateLivePane,
	getTmuxPaneSessionAsync,
	inTmux,
	listAllTmuxPanesAsync,
	listPoolPanesAsync,
	POOL_SESSION,
	resolveSafeCwd,
	signalPaneReady,
	spawnInPoolAndSwap,
} from "./tmux-pool.ts";

const MIN_SIDEBAR_COLS = 120;
const MIN_SIDEBAR_ROWS = 14;
const WATCH_DEBOUNCE_MS = 120;

function computeSessionLabel(sm: ExtensionContext["sessionManager"]): string | undefined {
	const explicit = sm.getSessionName();
	if (explicit?.trim()) return explicit.trim();
	for (const entry of sm.getBranch()) {
		if (entry.type !== "message" || entry.message.role !== "user") continue;
		const content = entry.message.content;
		if (typeof content === "string") {
			const text = content.replace(/\s+/g, " ").trim();
			if (text) return text;
			continue;
		}
		if (Array.isArray(content)) {
			for (const part of content) {
				if (part?.type === "text" && typeof part.text === "string") {
					const text = part.text.replace(/\s+/g, " ").trim();
					if (text) return text;
				}
			}
		}
	}
	return undefined;
}

/** Persist header + entries for newly created/branched sessions so spawned `pi --session` keeps parentSession. */
function flushSessionFile(sm: SessionManager): string | undefined {
	const sessionFile = sm.getSessionFile();
	if (!sessionFile || existsSync(sessionFile)) return sessionFile;
	const header = sm.getHeader();
	if (!header) return sessionFile;
	const lines = `${[header, ...sm.getEntries()].map((entry) => JSON.stringify(entry)).join("\n")}\n`;
	mkdirSync(dirname(sessionFile), { recursive: true, mode: 0o700 });
	writeFileSync(sessionFile, lines, { encoding: "utf8", mode: 0o600 });
	return sessionFile;
}

export default function sessionMuxExtension(pi: ExtensionAPI) {
	const cfg = readPiAgyConfig(getAgentDir());
	const switchKey = cfg.keymaps.switchSessions;
	const toggleKey = cfg.keymaps.toggleSessionsSidebar;
	const focusKey = cfg.keymaps.focusSessionsSidebar;
	const tmuxSocket = process.env.PI_MUX_TMUX_SOCKET?.trim() || undefined;

	const tracker = new SessionHeartbeatTracker();
	const progressCache = new SessionProgressCache();
	let pickerOpen = false;
	let homePromptApproved = false;
	const HOME_STATUS_KEY = "session-mux-home";
	let latestCtx: ExtensionContext | null = null;
	let isShutDown = false;
	let ownedTui: TUI | null = null;
	let sidebarMounted = false;
	let sidebarMountPromise: Promise<void> | null = null;
	let sidebarMountTimer: ReturnType<typeof setTimeout> | null = null;
	let watchDebounceTimer: ReturnType<typeof setTimeout> | null = null;
	let rootWatcher: ReturnType<typeof watch> | null = null;
	let hbWatcher: ReturnType<typeof watch> | null = null;
	let sidebarDockHandle: DockSlotHandle | null = null;
	let sidebarComp: OpenedSessionsSidebar | null = null;
	let uiState = readSidebarUiState(undefined, getAgentDir());
	let parkedInMux = false;
	let cachedPoolPanes = new Set<string>();
	let cachedAllPanes = new Set<string>();
	let asyncTmuxRefreshInFlight = false;
	let pendingOutsideTmuxOp: {
		op: "close" | "archive" | "delete";
		targetFile: string;
		cid: string | null;
		title: string;
	} | null = null;

	const getHeartbeatsDir = (): string => defaultHeartbeatDir(getAgentDir());

	const readTmuxLiveHeartbeatsAsync = async (): Promise<{
		live: SessionHeartbeat[];
		poolPanes: Set<string>;
	}> => {
		const [allPanes, poolPanes] = await Promise.all([
			listAllTmuxPanesAsync(tmuxSocket),
			listPoolPanesAsync(tmuxSocket),
		]);
		cachedAllPanes = allPanes;
		cachedPoolPanes = poolPanes;
		const live = listActiveHeartbeats({
			dir: getHeartbeatsDir(),
			isPaneAlive: allPanes.size > 0 ? (paneId) => allPanes.has(paneId) : undefined,
		}).filter((hb) => isTmuxPaneId(hb.paneId));
		return { live, poolPanes };
	};

	const hasUserMessages = (sm: ExtensionContext["sessionManager"]): boolean =>
		sm.getBranch().some((entry) => entry.type === "message" && entry.message.role === "user");

	const syncHomeStatus = (ctx: ExtensionContext): void => {
		if (!ctx.hasUI) return;
		if (isHomeDir(ctx.cwd)) {
			const text =
				typeof ctx.ui.theme?.fg === "function"
					? ctx.ui.theme.fg("warning", "⚠ ~ (no project — Alt+S)")
					: "⚠ ~ (no project — Alt+S)";
			ctx.ui.setStatus(HOME_STATUS_KEY, text);
		} else {
			ctx.ui.setStatus(HOME_STATUS_KEY, undefined);
		}
	};

	const syncHeartbeat = (ctx: ExtensionContext, busy: boolean) => {
		const sessionFile = ctx.sessionManager.getSessionFile();
		if (!sessionFile) {
			tracker.stop();
			return;
		}
		const slotId = resolveHeartbeatSlotId(inTmux(), process.env.TMUX_PANE, process.pid);
		const runtime = muxRuntimePaths(getAgentDir());
		if (ctx.hasUI) {
			const conflict = findDoubleAttachConflict({
				dir: runtime.heartbeatsDir,
				sessionFile,
				selfPid: process.pid,
				selfSlotId: slotId,
			});
			if (conflict) {
				ctx.ui.notify(
					`Session is already open in another terminal (PID ${conflict.pid}, ${conflict.paneId}). Concurrent edits or turns may collide.`,
					"warning",
				);
			}
		}
		tracker.setDir(runtime.heartbeatsDir);
		tracker.start({
			paneId: slotId,
			sessionFile,
			cwd: ctx.cwd,
			pid: process.pid,
			owner: slotId,
			busy,
			label: computeSessionLabel(ctx.sessionManager),
			parentSessionFile: ctx.sessionManager.getHeader()?.parentSession,
		});
	};

	const isSidebarPausedNow = (tui?: TUI | null): boolean => {
		if (parkedInMux || uiState.sidebarHidden) return true;
		const t = tui ?? getActiveTui();
		const cols = t?.terminal?.columns ?? 0;
		const rows = t?.terminal?.rows ?? 0;
		if (cols > 0 && cols < MIN_SIDEBAR_COLS) return true;
		if (rows > 0 && rows < MIN_SIDEBAR_ROWS) return true;
		return false;
	};

	const syncSidebarPauseState = (tui?: TUI | null): void => {
		sidebarComp?.setPaused(isSidebarPausedNow(tui));
	};

	const checkParkedInMuxAsync = (): void => {
		const paneId = process.env.TMUX_PANE;
		if (!inTmux() || !paneId) {
			if (parkedInMux) {
				parkedInMux = false;
				pi.events?.emit?.("mux:parked", { parked: false });
				syncSidebarPauseState();
			}
			return;
		}
		void getTmuxPaneSessionAsync(paneId, tmuxSocket)
			.then((sessionName) => {
				if (isShutDown || sessionName === null) return;
				const nextParked = sessionName === POOL_SESSION;
				if (nextParked !== parkedInMux) {
					parkedInMux = nextParked;
					pi.events?.emit?.("mux:parked", { parked: parkedInMux });
					syncSidebarPauseState();
				}
			})
			.catch(() => {});
	};

	const refreshLiveTmuxSnapshotAsync = (forcePoolQuery = false): void => {
		if (isShutDown || !inTmux() || asyncTmuxRefreshInFlight) return;
		const dir = getHeartbeatsDir();
		const stale = hasStaleHeartbeats(dir);
		if (!stale && !forcePoolQuery) return;

		asyncTmuxRefreshInFlight = true;
		void Promise.all([
			stale ? listAllTmuxPanesAsync(tmuxSocket) : Promise.resolve(cachedAllPanes),
			listPoolPanesAsync(tmuxSocket),
		])
			.then(([allPanes, poolPanes]) => {
				if (isShutDown) return;
				cachedAllPanes = allPanes;
				cachedPoolPanes = poolPanes;
				if (!isSidebarPausedNow() && sidebarComp?.refresh()) {
					getActiveTui()?.requestRender();
				}
			})
			.catch(() => {})
			.finally(() => {
				asyncTmuxRefreshInFlight = false;
			});
	};

	const handleMuxFilesystemChange = (triggerTmuxPoolQuery: boolean): void => {
		if (isShutDown || !sidebarMounted) return;
		const nextUiState = readSidebarUiState(undefined, getAgentDir());
		if (nextUiState.sidebarHidden !== uiState.sidebarHidden) {
			uiState = nextUiState;
			sidebarDockHandle?.sync();
			syncSidebarPauseState();
			getActiveTui()?.requestRender();
		}
		checkParkedInMuxAsync();
		if (isSidebarPausedNow()) return;
		if (triggerTmuxPoolQuery || hasStaleHeartbeats(getHeartbeatsDir())) {
			refreshLiveTmuxSnapshotAsync(triggerTmuxPoolQuery);
		}
		if (sidebarComp?.refresh()) {
			getActiveTui()?.requestRender();
		}
	};

	const scheduleMuxRefresh = (triggerTmuxPoolQuery = false): void => {
		if (watchDebounceTimer) clearTimeout(watchDebounceTimer);
		watchDebounceTimer = setTimeout(() => {
			watchDebounceTimer = null;
			handleMuxFilesystemChange(triggerTmuxPoolQuery);
		}, WATCH_DEBOUNCE_MS);
		watchDebounceTimer.unref?.();
	};

	const startMuxWatchers = (): void => {
		if (rootWatcher || hbWatcher || isShutDown) return;
		const runtime = muxRuntimePaths(getAgentDir());
		try {
			rootWatcher = watch(runtime.root, (_eventType, filename) => {
				const name = filename ? String(filename) : "";
				if (!name || name === "ui-state.json" || name === "swap-seq") {
					scheduleMuxRefresh(name === "swap-seq");
				}
			});
			rootWatcher.on("error", () => {});
		} catch {}
		try {
			hbWatcher = watch(runtime.heartbeatsDir, (eventType, filename) => {
				const name = filename ? String(filename) : "";
				if (eventType === "rename" && (!name || name.endsWith(".json"))) {
					scheduleMuxRefresh(true);
				}
			});
			hbWatcher.on("error", () => {});
		} catch {}
	};

	const stopMuxWatchers = (): void => {
		if (watchDebounceTimer) {
			clearTimeout(watchDebounceTimer);
			watchDebounceTimer = null;
		}
		try {
			rootWatcher?.close();
		} catch {}
		rootWatcher = null;
		try {
			hbWatcher?.close();
		} catch {}
		hbWatcher = null;
	};

	const activateSelectedSession = async (
		targetFile: string,
		targetCwd: string,
		ctx: ExtensionContext,
	): Promise<void> => {
		const currentFile = ctx.sessionManager.getSessionFile();
		if (targetFile === currentFile) return;

		const selfPane = process.env.TMUX_PANE;
		if (inTmux() && selfPane) {
			const { live, poolPanes } = await readTmuxLiveHeartbeatsAsync();
			const match = findLiveBySessionFile(live, targetFile, selfPane);
			if (match) {
				activateLivePane(match.paneId, selfPane, poolPanes, tmuxSocket, getAgentDir());
				return;
			}
			const storedCwd = targetCwd || readSessionHeaderCwd(targetFile) || ctx.cwd;
			await spawnInPoolAndSwap({
				sessionFile: targetFile,
				targetCwd: storedCwd,
				fallbackCwd: ctx.cwd,
				currentPaneId: selfPane,
				tmuxSocket,
				agentDir: getAgentDir(),
			});
			return;
		}

		if ("switchSession" in ctx && typeof ctx.switchSession === "function") {
			await (ctx as ExtensionCommandContext).switchSession(targetFile);
			return;
		}
		if (ctx.isIdle()) {
			pi.sendUserMessage(`/sessions ${targetFile}`, { expandPromptTemplates: true });
			return;
		}
		ctx.ui.notify("Session is still working; run /sessions or /resume to switch outside tmux.", "warning");
	};

	const createNewSessionInDir = async (targetCwd: string, ctx: ExtensionContext): Promise<void> => {
		const safeCwd = resolveSafeCwd(targetCwd, ctx.cwd);
		const selfPane = process.env.TMUX_PANE;
		if (inTmux() && selfPane) {
			const sameDir = safeCwd === ctx.cwd;
			const sessionDir = sameDir ? ctx.sessionManager.getSessionDir() : undefined;
			const sm = SessionManager.create(safeCwd, sessionDir);
			sm.newSession({ parentSession: sameDir ? ctx.sessionManager.getSessionFile() : undefined });
			const newPath = flushSessionFile(sm);
			if (!newPath) return;
			await spawnInPoolAndSwap({
				sessionFile: newPath,
				targetCwd: safeCwd,
				fallbackCwd: ctx.cwd,
				currentPaneId: selfPane,
				tmuxSocket,
				agentDir: getAgentDir(),
			});
			return;
		}

		if (safeCwd === ctx.cwd) {
			if ("newSession" in ctx && typeof ctx.newSession === "function") {
				await (ctx as ExtensionCommandContext).newSession();
				return;
			}
			if (ctx.isIdle()) {
				pi.sendUserMessage("/sessions --new", { expandPromptTemplates: true });
				return;
			}
			ctx.ui.notify("Session is still working; run /new to confirm starting a new session outside tmux.", "warning");
			return;
		}

		if ("switchSession" in ctx && typeof ctx.switchSession === "function") {
			const sm = SessionManager.create(safeCwd);
			sm.newSession();
			const newPath = flushSessionFile(sm);
			if (!newPath) return;
			const res = await (ctx as ExtensionCommandContext).switchSession(newPath);
			if (res?.cancelled) {
				try {
					rmSync(newPath, { force: true });
				} catch {}
			}
			return;
		}
		if (ctx.isIdle()) {
			pi.sendUserMessage(`/sessions --new-dir ${safeCwd}`, { expandPromptTemplates: true });
			return;
		}
		ctx.ui.notify(
			"Session is still working; run /sessions to open a session in another folder outside tmux.",
			"warning",
		);
	};

	const loadLiveSnapshot = (ctx: ExtensionContext) => {
		const tmuxActive = inTmux();
		const selfPane = process.env.TMUX_PANE ?? "local";
		const currentFile = ctx.sessionManager.getSessionFile();
		if (tmuxActive) {
			const dir = getHeartbeatsDir();
			if (hasStaleHeartbeats(dir)) {
				refreshLiveTmuxSnapshotAsync(false);
			}
			const live = listActiveHeartbeats({
				dir,
				isPaneAlive: cachedAllPanes.size > 0 ? (paneId) => cachedAllPanes.has(paneId) : undefined,
			}).filter((hb) => isTmuxPaneId(hb.paneId));
			return { live, poolPanes: new Set(cachedPoolPanes) };
		}
		const synth: SessionHeartbeat[] = currentFile
			? [
					{
						paneId: selfPane,
						sessionFile: currentFile,
						cwd: ctx.cwd,
						pid: process.pid,
						owner: selfPane,
						busy: !ctx.isIdle(),
						label: computeSessionLabel(ctx.sessionManager),
						parentSessionFile: ctx.sessionManager.getHeader()?.parentSession,
					},
				]
			: [];
		return { live: synth, poolPanes: new Set<string>() };
	};

	const closeBackgroundSession = async (item: OpenedSessionItem): Promise<{ ok: boolean; error?: string }> => {
		if (!inTmux()) {
			return { ok: false, error: "Cannot close background session outside tmux." };
		}
		const res = await closeBackgroundLiveSession({
			sessionFile: item.sessionFile,
			paneId: item.paneId,
			heartbeatDir: getHeartbeatsDir(),
			tmuxSocket,
		});
		sidebarComp?.refresh();
		return res.ok ? { ok: true } : { ok: false, error: res.error };
	};

	const deleteAnySession = async (item: CatalogSessionItem, otherSessionFiles: readonly string[]) => {
		if (item.kind === "opened") {
			const closed = await closeBackgroundLiveSession({
				sessionFile: item.sessionFile,
				paneId: item.paneId,
				heartbeatDir: getHeartbeatsDir(),
				tmuxSocket,
			});
			if (!closed.ok) {
				return {
					ok: false,
					agyStatus: "skipped-no-cid" as const,
					error: closed.error ?? "Failed to stop live session.",
				};
			}
		}
		const res = await deleteSessionAndConversation({
			sessionFile: item.sessionFile,
			otherSessionFiles,
			cid: item.progress?.cid ?? undefined,
		});
		sidebarComp?.refresh();
		return res;
	};

	const archiveBackgroundSession = async (item: OpenedSessionItem): Promise<{ ok: boolean; error?: string }> => {
		const closed = await closeBackgroundSession(item);
		if (!closed.ok) return closed;
		try {
			const archived = readArchivedSessions(getAgentDir());
			archived.add(item.sessionFile);
			writeArchivedSessions(getAgentDir(), archived);
			sidebarComp?.refresh();
			return { ok: true };
		} catch (err) {
			return { ok: false, error: err instanceof Error ? err.message : String(err) };
		}
	};

	const applyOutsideTmuxCleanup = async (
		op: "close" | "archive" | "delete",
		targetFile: string,
		cid: string | null,
		title: string,
		ctx: ExtensionCommandContext,
	): Promise<void> => {
		let otherFiles: string[] = [];
		try {
			otherFiles = (await SessionManager.listAll()).map((s) => s.path);
		} catch {}
		const res = await ctx.newSession();
		const activeAfter = ctx.sessionManager.getSessionFile();
		if (res?.cancelled || (targetFile && activeAfter === targetFile)) {
			return;
		}
		if (op === "archive" && targetFile) {
			try {
				const archived = readArchivedSessions(getAgentDir());
				archived.add(targetFile);
				writeArchivedSessions(getAgentDir(), archived);
				ctx.ui.notify(`Archived "${title}"`, "info");
			} catch (err) {
				ctx.ui.notify(`Archive failed: ${err instanceof Error ? err.message : String(err)}`, "warning");
			}
			return;
		}
		if (op === "delete" && targetFile) {
			const delRes = await deleteSessionAndConversation({
				sessionFile: targetFile,
				otherSessionFiles: [...otherFiles, ...(activeAfter ? [activeAfter] : [])],
				cid,
			});
			if (!delRes.ok) {
				ctx.ui.notify(`Delete failed: ${delRes.error || "unknown error"}`, "warning");
			} else if (delRes.agyStatus === "deleted") {
				ctx.ui.notify(`Deleted "${title}" (+ agy)`, "info");
			} else {
				ctx.ui.notify(`Deleted "${title}"`, "info");
			}
		}
	};

	const runCurrentSessionOp = async (
		op: "close" | "archive" | "delete",
		item: OpenedSessionItem | undefined,
		ctx: ExtensionContext,
	): Promise<void> => {
		const targetFile = item?.sessionFile ?? ctx.sessionManager.getSessionFile() ?? "";
		const title = item?.title || computeSessionLabel(ctx.sessionManager) || "current session";
		const cid = item?.progress?.cid ?? (targetFile ? extractSessionTailMeta(targetFile).cid : null);

		if (!ctx.isIdle()) {
			ctx.abort();
		}

		const selfPane = process.env.TMUX_PANE;
		if (inTmux() && selfPane) {
			const safeCwd = resolveSafeCwd(ctx.cwd, ctx.cwd);
			const sm = SessionManager.create(safeCwd, ctx.sessionManager.getSessionDir());
			sm.newSession();
			const newPath = flushSessionFile(sm);
			if (!newPath) return;

			await spawnInPoolAndSwap({
				sessionFile: newPath,
				targetCwd: safeCwd,
				fallbackCwd: ctx.cwd,
				currentPaneId: selfPane,
				tmuxSocket,
				agentDir: getAgentDir(),
			});
			tracker.stop();

			if (op === "archive" && targetFile) {
				try {
					const archived = readArchivedSessions(getAgentDir());
					archived.add(targetFile);
					writeArchivedSessions(getAgentDir(), archived);
				} catch {}
			}

			spawnDetachedCurrentCleanup({
				oldPid: process.pid,
				oldPaneId: selfPane,
				heartbeatPath: heartbeatFilePath(getHeartbeatsDir(), selfPane),
				tmuxSocket,
				op,
				sessionFile: targetFile || undefined,
				cid,
				sessionsRootDir: join(getAgentDir(), "sessions"),
			});
			ctx.shutdown();
			return;
		}

		if ("newSession" in ctx && typeof ctx.newSession === "function") {
			await applyOutsideTmuxCleanup(op, targetFile, cid, title, ctx as ExtensionCommandContext);
			return;
		}

		pendingOutsideTmuxOp = { op, targetFile, cid, title };
		pi.sendUserMessage("/sessions --apply-pending", { expandPromptTemplates: true });
	};

	const mountLeftSidebar = async (ctx: ExtensionContext): Promise<void> => {
		if (isShutDown || ctx.mode !== "tui" || !ctx.hasUI || sidebarMounted) return;
		if (sidebarMountPromise) return sidebarMountPromise;

		const run = async () => {
			if (isShutDown || sidebarMounted || ctx.mode !== "tui" || !ctx.hasUI) return;
			let tui: TUI | null = getActiveTui();
			if (!tui && ctx.isIdle() && typeof ctx.ui.custom === "function") {
				try {
					tui = await ctx.ui.custom<TUI>(
						(t, _theme, _kb, done) => {
							done(t);
							return { render: () => [], invalidate() {} };
						},
						{ overlay: true, overlayOptions: { visible: () => false } },
					);
					if (tui && !isShutDown) {
						setActiveTui(tui);
						ownedTui = tui;
					}
				} catch {
					tui = null;
				}
			}
			if (isShutDown || !tui || sidebarMounted) return;

			const dock = getOrCreateRightDock(tui);
			if (!dock) return;

			sidebarMounted = true;
			const comp = new OpenedSessionsSidebar({
				tui,
				getTheme: () => ctx.ui.theme,
				currentPaneId: process.env.TMUX_PANE ?? "local",
				currentCwd: ctx.cwd,
				currentSessionFile: ctx.sessionManager.getSessionFile(),
				inTmux: inTmux(),
				progressCache,
				loadLive: () => loadLiveSnapshot(latestCtx ?? ctx),
				onSwitch: (item) => activateSelectedSession(item.sessionFile, item.cwd, latestCtx ?? ctx),
				onClose: (item) => closeBackgroundSession(item),
				onArchive: (item) => archiveBackgroundSession(item),
				onDelete: async (item) => {
					const snap = loadLiveSnapshot(latestCtx ?? ctx);
					const saved = await SessionManager.listAll().catch(() => []);
					const otherFiles = [...saved.map((s) => s.path), ...snap.live.map((hb) => hb.sessionFile)];
					return deleteAnySession(item, otherFiles);
				},
				onCurrentOp: (op, item) => runCurrentSessionOp(op, item, latestCtx ?? ctx),
				onNewInDir: (cwd) => createNewSessionInDir(cwd, latestCtx ?? ctx),
				onOpenSwitcher: (mode) => openSwitcher(latestCtx ?? ctx, mode),
				onUnfocus: () => sidebarDockHandle?.unfocus(),
				onHide: () => {
					void toggleLeftSidebar(latestCtx ?? ctx, false);
				},
				hideKey: toggleKey,
				focusKey,
			});
			sidebarComp = comp;
			sidebarDockHandle = dock.register({
				id: "session-mux-opened",
				side: "left",
				priority: 10,
				component: comp,
				isVisible: (cols, rows) => !uiState.sidebarHidden && cols >= MIN_SIDEBAR_COLS && rows >= MIN_SIDEBAR_ROWS,
				onFocusChange: (focused) => comp.setFocused(focused),
			});

			syncSidebarPauseState(tui);
			startMuxWatchers();
			if (inTmux()) {
				refreshLiveTmuxSnapshotAsync(true);
				checkParkedInMuxAsync();
			}
		};

		sidebarMountPromise = run().finally(() => {
			sidebarMountPromise = null;
		});
		return sidebarMountPromise;
	};

	const toggleLeftSidebar = async (ctx: ExtensionContext, forceVisible?: boolean): Promise<void> => {
		if (ctx.mode !== "tui" || !ctx.hasUI) return;
		const nextHidden = forceVisible === undefined ? !uiState.sidebarHidden : !forceVisible;
		uiState = { sidebarHidden: nextHidden };
		try {
			writeSidebarUiState(uiState, undefined, getAgentDir());
		} catch {}
		if (!sidebarMounted) await mountLeftSidebar(ctx);
		sidebarDockHandle?.sync();
		syncSidebarPauseState();
		if (nextHidden && sidebarDockHandle?.isFocused()) sidebarDockHandle.unfocus();
		const cols = getActiveTui()?.terminal?.columns ?? 0;
		if (!nextHidden && cols > 0 && cols < MIN_SIDEBAR_COLS) {
			ctx.ui.notify("Opened-sessions sidebar hides below 120 columns (use Alt+S).", "info");
		}
	};

	const toggleLeftSidebarFocus = async (ctx: ExtensionContext): Promise<void> => {
		if (ctx.mode !== "tui" || !ctx.hasUI) return;
		if (uiState.sidebarHidden) {
			uiState = { sidebarHidden: false };
			try {
				writeSidebarUiState(uiState, undefined, getAgentDir());
			} catch {}
		}
		if (!sidebarMounted) await mountLeftSidebar(ctx);
		sidebarDockHandle?.sync();
		syncSidebarPauseState();
		const cols = getActiveTui()?.terminal?.columns ?? 0;
		if (cols > 0 && cols < MIN_SIDEBAR_COLS) {
			ctx.ui.notify("Opened-sessions sidebar hides below 120 columns (use Alt+S).", "info");
			return;
		}
		if (sidebarDockHandle?.isFocused()) {
			sidebarDockHandle.unfocus();
		} else {
			if (inTmux()) {
				const snap = await readTmuxLiveHeartbeatsAsync();
				cachedPoolPanes = snap.poolPanes;
			}
			sidebarComp?.refresh();
			sidebarDockHandle?.focus();
		}
	};

	const openSwitcher = async (
		ctx: ExtensionContext,
		initialMode: "sessions" | "pick-folder" = "sessions",
	): Promise<void> => {
		if (ctx.mode !== "tui") {
			ctx.ui.notify("Session switcher requires interactive TUI mode.", "info");
			return;
		}
		if (pickerOpen) return;

		pickerOpen = true;
		try {
			const tmuxActive = inTmux();
			const selfPane = process.env.TMUX_PANE ?? "local";
			const currentFile = ctx.sessionManager.getSessionFile();
			if (tmuxActive) {
				await readTmuxLiveHeartbeatsAsync().catch(() => {});
			}
			let initialArchivedFiles = new Set<string>();
			try {
				initialArchivedFiles = readArchivedSessions(getAgentDir());
			} catch (err) {
				ctx.ui.notify(
					`Cannot read archived sessions: ${err instanceof Error ? err.message : String(err)}`,
					"warning",
				);
			}

			const action = await ctx.ui.custom<SwitcherAction>(
				(tui, theme, _kb, done) =>
					new SessionMuxPicker({
						tui,
						getTheme: () => ctx.ui.theme ?? theme,
						currentPaneId: selfPane,
						currentCwd: ctx.cwd,
						currentSessionFile: currentFile,
						inTmux: tmuxActive,
						initialMode,
						initialArchivedFiles,
						progressCache,
						loadLive: () => loadLiveSnapshot(ctx),
						loadSavedSessions: () => SessionManager.listAll(),
						onRename: (item: CatalogSessionItem, nextName: string) => {
							if (item.kind === "opened") {
								if (!item.isCurrent) {
									throw new Error("Switch to this session before renaming it.");
								}
								pi.setSessionName(nextName);
								tracker.setLabel(nextName);
								return;
							}
							if (!existsSync(item.sessionFile)) {
								throw new Error("Session file is not saved yet.");
							}
							const safeCwd = resolveSafeCwd(item.cwd, ctx.cwd);
							const mgr = SessionManager.open(item.sessionFile, undefined, safeCwd);
							mgr.appendSessionInfo(nextName);
						},
						onArchiveChange: (archivedFiles) => {
							try {
								writeArchivedSessions(getAgentDir(), archivedFiles);
								sidebarComp?.refresh();
							} catch (err) {
								ctx.ui.notify(
									`Failed to save archive list: ${err instanceof Error ? err.message : String(err)}`,
									"warning",
								);
								throw err;
							}
						},
						onCloseSession: (item) => closeBackgroundSession(item),
						onDeleteSession: (item, otherSessionFiles) => deleteAnySession(item, otherSessionFiles),
						onDone: (res) => done(res),
					}),
				{
					overlay: true,
					overlayOptions: () => ({
						anchor: "center",
						width: "86%",
						minWidth: 52,
						maxHeight: "84%",
					}),
				},
			);

			if (action.kind === "select") {
				await activateSelectedSession(action.item.sessionFile, action.item.cwd, ctx);
			} else if (action.kind === "new-in-dir") {
				await createNewSessionInDir(action.cwd, ctx);
			} else if (action.kind === "current-session-op") {
				await runCurrentSessionOp(action.op, action.item, ctx);
			}
		} catch (err) {
			ctx.ui.notify(`Session switch failed: ${err instanceof Error ? err.message : String(err)}`, "error");
		} finally {
			pickerOpen = false;
			sidebarComp?.refresh();
		}
	};

	pi.on("session_start", (_event, ctx) => {
		isShutDown = false;
		latestCtx = ctx;
		homePromptApproved = hasUserMessages(ctx.sessionManager);
		syncHomeStatus(ctx);
		signalPaneReady();
		syncHeartbeat(ctx, !ctx.isIdle());
		sidebarComp?.setContext({
			currentPaneId: process.env.TMUX_PANE ?? "local",
			currentCwd: ctx.cwd,
			currentSessionFile: ctx.sessionManager.getSessionFile(),
		});
		if (ctx.mode === "tui" && ctx.hasUI && !sidebarMounted) {
			if (sidebarMountTimer) clearTimeout(sidebarMountTimer);
			sidebarMountTimer = setTimeout(() => {
				sidebarMountTimer = null;
				void mountLeftSidebar(ctx);
			}, 0);
			if (typeof sidebarMountTimer.unref === "function") sidebarMountTimer.unref();
		}
		checkParkedInMuxAsync();
	});

	pi.on("agent_start", () => {
		if (parkedInMux) {
			parkedInMux = false;
			pi.events?.emit?.("mux:parked", { parked: false });
			syncSidebarPauseState();
		}
		tracker.setBusy(true);
	});

	pi.on("turn_start", () => {
		tracker.setBusy(true);
	});

	pi.on("agent_end", (_event, ctx) => {
		tracker.setBusy(false);
		tracker.setLabel(computeSessionLabel(ctx.sessionManager));
	});

	pi.on("agent_settled", (_event, ctx) => {
		tracker.setBusy(false);
		tracker.setLabel(computeSessionLabel(ctx.sessionManager));
	});

	pi.on("message_end", (_event, ctx) => {
		tracker.setLabel(computeSessionLabel(ctx.sessionManager));
	});

	pi.on("session_info_changed", (_event, ctx) => {
		tracker.setLabel(computeSessionLabel(ctx.sessionManager));
	});

	pi.on("session_shutdown", () => {
		isShutDown = true;
		homePromptApproved = false;
		parkedInMux = false;
		tracker.stop();
		progressCache.dispose();
		stopMuxWatchers();
		latestCtx = null;
		pendingOutsideTmuxOp = null;
		if (sidebarMountTimer) {
			clearTimeout(sidebarMountTimer);
			sidebarMountTimer = null;
		}
		sidebarDockHandle?.dispose();
		sidebarDockHandle = null;
		sidebarComp?.dispose();
		sidebarComp = null;
		if (ownedTui && getActiveTui() === ownedTui) {
			setActiveTui(null);
		}
		ownedTui = null;
		sidebarMounted = false;
	});

	pi.on("input", async (event, ctx) => {
		checkParkedInMuxAsync();
		if (event.source !== "interactive") return { action: "continue" };
		if (homePromptApproved || !ctx.hasUI || ctx.mode !== "tui") return { action: "continue" };
		if (!isHomeDir(ctx.cwd)) return { action: "continue" };
		const trimmed = event.text.trimStart();
		if (!trimmed || trimmed.startsWith("/") || trimmed.startsWith("!")) return { action: "continue" };
		if (hasUserMessages(ctx.sessionManager)) {
			homePromptApproved = true;
			return { action: "continue" };
		}

		const PICK_FOLDER = "Pick a project folder (Alt+S -> o)";
		const OPEN_SWITCHER = "Open session switcher (Alt+S)";
		const CONTINUE_HOME = "Continue in ~ for this session";
		const choice = await ctx.ui.select("Working directory is ~ (no project rules or memory will load)", [
			PICK_FOLDER,
			OPEN_SWITCHER,
			CONTINUE_HOME,
		]);
		if (choice === CONTINUE_HOME) {
			homePromptApproved = true;
			return { action: "continue" };
		}
		if (typeof ctx.ui.setEditorText === "function") {
			ctx.ui.setEditorText(event.text);
		}
		if (choice === PICK_FOLDER || choice === OPEN_SWITCHER) {
			const mode = choice === PICK_FOLDER ? "pick-folder" : "sessions";
			setTimeout(() => {
				void openSwitcher(ctx, mode);
			}, 0);
			return { action: "handled" };
		}
		return { action: "handled" };
	});

	pi.on("session_before_switch", async (event, ctx) => {
		const selfPane = process.env.TMUX_PANE;
		if (!inTmux() || !selfPane) {
			if (!ctx.isIdle() && ctx.hasUI) {
				const proceed = await ctx.ui.confirm(
					"Session is still working",
					"Switching sessions outside tmux will stop the active run. Stop and switch anyway?",
				);
				if (!proceed) {
					ctx.ui.setWorkingVisible(true);
					return { cancel: true };
				}
			}
			return;
		}

		if (event.reason === "new") {
			const sm = SessionManager.create(ctx.cwd, ctx.sessionManager.getSessionDir());
			sm.newSession({ parentSession: ctx.sessionManager.getSessionFile() });
			const newPath = flushSessionFile(sm);
			if (!newPath) return;
			await spawnInPoolAndSwap({
				sessionFile: newPath,
				targetCwd: ctx.cwd,
				fallbackCwd: ctx.cwd,
				currentPaneId: selfPane,
				tmuxSocket,
				agentDir: getAgentDir(),
			});
			return { cancel: true };
		}

		if (event.reason === "resume" && event.targetSessionFile) {
			const target = event.targetSessionFile;
			if (target === ctx.sessionManager.getSessionFile()) {
				return { cancel: true };
			}
			const { live, poolPanes } = await readTmuxLiveHeartbeatsAsync();
			const match = findLiveBySessionFile(live, target, selfPane);
			if (match) {
				activateLivePane(match.paneId, selfPane, poolPanes, tmuxSocket, getAgentDir());
				return { cancel: true };
			}
			const targetCwd = readSessionHeaderCwd(target) ?? ctx.cwd;
			await spawnInPoolAndSwap({
				sessionFile: target,
				targetCwd,
				fallbackCwd: ctx.cwd,
				currentPaneId: selfPane,
				tmuxSocket,
				agentDir: getAgentDir(),
			});
			return { cancel: true };
		}
		return undefined;
	});

	pi.on("session_before_fork", async (event, ctx) => {
		const selfPane = process.env.TMUX_PANE;
		if (!inTmux() || !selfPane) return;
		const currentFile = ctx.sessionManager.getSessionFile();
		if (!currentFile) return;
		const selected = ctx.sessionManager.getEntry(event.entryId);
		if (!selected) return;

		let targetLeafId: string | null;
		if (event.position === "at") {
			targetLeafId = selected.id;
		} else {
			if (selected.type !== "message" || selected.message.role !== "user") {
				return;
			}
			targetLeafId = selected.parentId;
		}

		const sessionDir = ctx.sessionManager.getSessionDir();
		let newPath: string | undefined;
		if (!targetLeafId) {
			const sm = SessionManager.create(ctx.cwd, sessionDir);
			sm.newSession({ parentSession: currentFile });
			newPath = flushSessionFile(sm);
		} else {
			if (!existsSync(currentFile)) return;
			const src = SessionManager.open(currentFile, sessionDir, ctx.cwd);
			const branchedPath = src.createBranchedSession(targetLeafId);
			newPath = branchedPath ? flushSessionFile(src) : undefined;
		}
		if (!newPath) return;
		await spawnInPoolAndSwap({
			sessionFile: newPath,
			targetCwd: ctx.cwd,
			fallbackCwd: ctx.cwd,
			currentPaneId: selfPane,
			tmuxSocket,
			agentDir: getAgentDir(),
		});
		return { cancel: true };
	});

	pi.registerCommand("sessions", {
		description: "Open live session switcher with task progress and folder history",
		handler: async (args, ctx) => {
			const target = (args ?? "").trim();
			if (target === "--apply-pending") {
				const pending = pendingOutsideTmuxOp;
				pendingOutsideTmuxOp = null;
				if (pending) {
					await applyOutsideTmuxCleanup(pending.op, pending.targetFile, pending.cid, pending.title, ctx);
				}
				return;
			}
			if (target === "sidebar" || target.startsWith("sidebar ")) {
				const sub = target.slice("sidebar".length).trim().toLowerCase() || "toggle";
				if (sub === "show") await toggleLeftSidebar(ctx, true);
				else if (sub === "hide") await toggleLeftSidebar(ctx, false);
				else if (sub === "focus") await toggleLeftSidebarFocus(ctx);
				else await toggleLeftSidebar(ctx);
				return;
			}
			if (target === "--new") {
				await ctx.newSession();
				return;
			}
			if (target.startsWith("--new-dir ")) {
				const rawDir = target.slice("--new-dir ".length).trim();
				const dir = expandUserPath(rawDir, ctx.cwd);
				if (!isExistingDirectory(dir)) {
					ctx.ui.notify(`Folder not found: ${rawDir}`, "warning");
					return;
				}
				await createNewSessionInDir(dir, ctx);
				return;
			}
			if (target) {
				const resolved = expandUserPath(target, ctx.cwd);
				if (existsSync(resolved)) {
					try {
						const st = statSync(resolved);
						if (st.isFile()) {
							await activateSelectedSession(resolved, readSessionHeaderCwd(resolved) ?? ctx.cwd, ctx);
							return;
						}
						if (st.isDirectory()) {
							await createNewSessionInDir(resolved, ctx);
							return;
						}
					} catch {}
				}
			}
			await openSwitcher(ctx);
		},
	});

	pi.registerCommand("switch", {
		description: "Switch sessions without stopping running work (alias for /sessions)",
		handler: async (_args, ctx) => {
			await openSwitcher(ctx);
		},
	});

	pi.registerShortcut(switchKey as KeyId, {
		description: "Open live session switcher (/sessions)",
		handler: (ctx) => openSwitcher(ctx),
	});

	pi.registerShortcut(toggleKey as KeyId, {
		description: "Toggle opened-sessions left sidebar",
		handler: (ctx) => toggleLeftSidebar(ctx),
	});

	pi.registerShortcut(focusKey as KeyId, {
		description: "Focus or unfocus opened-sessions left sidebar",
		handler: (ctx) => toggleLeftSidebarFocus(ctx),
	});
}
