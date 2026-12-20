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
import { getGeminiWebChatBridge } from "../_shared/gemini-web-bridge.ts";
import { type DockSlotHandle, getActiveTui, getOrCreateRightDock, setActiveTui } from "../_shared/right-dock.ts";
import { deleteSessionAndConversation, readArchivedSessions, writeArchivedSessions } from "./archive.ts";
import { expandUserPath, isExistingDirectory, isHomeDir } from "./folders.ts";
import {
	defaultHeartbeatDir,
	findLiveBySessionFile,
	hasStaleHeartbeats,
	heartbeatFilePath,
	inspectHeartbeats,
	listActiveHeartbeats,
	type SessionHeartbeat,
	SessionHeartbeatTracker,
} from "./heartbeat.ts";
import {
	closeBackgroundLiveSession,
	isEmptyUnnamedSessionFile,
	rankFallbackLiveSessions,
	readSidebarUiState,
	spawnDetachedCurrentCleanup,
	writeSidebarUiState,
} from "./lifecycle.ts";
import {
	type CatalogSessionItem,
	extractSessionTailMeta,
	normalizeSessionPath,
	type OpenedSessionItem,
	readSessionHeaderCwd,
	SessionProgressCache,
} from "./progress.ts";
import { OpenedSessionsSidebar } from "./sidebar.ts";
import { SessionMuxPicker, type SwitcherAction } from "./switcher.ts";
import {
	activateLivePane,
	getTmuxPaneSession,
	getTmuxPaneVisibilityAsync,
	inTmux,
	listAllTmuxPanes,
	listAllTmuxPanesAsync,
	listPoolPanes,
	listPoolPanesAsync,
	POOL_SESSION,
	resolveSafeCwd,
	type SpawnAndSwapOptions,
	signalPaneReady,
	spawnInPoolAndSwap,
	willPromptForProjectTrust,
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

function resolveCustomSessionDir(cwd: string, sessionDir: string | undefined): string | undefined {
	if (!sessionDir) return undefined;
	const defaultDir = SessionManager.create(cwd).getSessionDir();
	return normalizeSessionPath(sessionDir) !== normalizeSessionPath(defaultDir) ? sessionDir : undefined;
}

export function didLastTurnFinishCleanly(
	sm: Pick<ExtensionContext["sessionManager"], "getBranch">,
	aborted = false,
): boolean {
	if (aborted) return false;
	const branch = sm.getBranch();
	for (let i = branch.length - 1; i >= 0; i--) {
		const entry = branch[i];
		if (entry?.type !== "message") continue;
		const msg = entry.message;
		if (msg?.role === "user") return false;
		if (msg?.role !== "assistant") continue;
		const rawStop = "stopReason" in msg ? (msg as { stopReason?: unknown }).stopReason : undefined;
		const stopReason = typeof rawStop === "string" ? rawStop.trim().toLowerCase() : "";
		return stopReason !== "aborted" && stopReason !== "error";
	}
	return false;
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
	let agentBusy = false;
	let remoteBusy = false;
	let runSeq = 0;
	let visSeq = 0;
	let visCheckInFlight = false;
	let visCheckQueued = false;
	let pendingSwitcherTimer: ReturnType<typeof setTimeout> | null = null;
	let unreadFocusTimer: ReturnType<typeof setInterval> | null = null;
	let unsubTerminalInput: (() => void) | null = null;
	let unsubGwBusy: (() => void) | null = null;
	let cachedPoolPanes = new Set<string>();
	let cachedAllPanes = new Set<string>();
	let asyncTmuxRefreshInFlight = false;
	let activeSpawnController: AbortController | null = null;
	let currentOpHandledExit = false;
	let currentOpInFlight = false;
	let pendingOutsideTmuxOp: {
		op: "close" | "archive" | "delete";
		targetFile: string;
		cid: string | null;
		title: string;
	} | null = null;

	const runTmuxSpawnAndSwap = async (
		opts: Omit<SpawnAndSwapOptions, "signal">,
		createdSessionFile?: string,
	): Promise<string> => {
		if (activeSpawnController) {
			if (createdSessionFile) {
				try {
					rmSync(createdSessionFile, { force: true });
				} catch {}
			}
			throw new Error("Session switch already in progress.");
		}
		const controller = new AbortController();
		activeSpawnController = controller;
		try {
			return await spawnInPoolAndSwap({ ...opts, signal: controller.signal });
		} catch (err) {
			if (createdSessionFile) {
				try {
					rmSync(createdSessionFile, { force: true });
				} catch {}
			}
			throw err;
		} finally {
			if (activeSpawnController === controller) {
				activeSpawnController = null;
			}
		}
	};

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
		});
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
		const paneId = process.env.TMUX_PANE;
		if (!inTmux() || !paneId) {
			tracker.stop();
			return;
		}
		const sessionFile = ctx.sessionManager.getSessionFile();
		if (!sessionFile) {
			tracker.stop();
			return;
		}
		const runtime = muxRuntimePaths(getAgentDir());
		tracker.setDir(runtime.heartbeatsDir);
		tracker.start({
			paneId,
			sessionFile,
			cwd: ctx.cwd,
			pid: process.pid,
			owner: paneId,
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

	const stopUnreadFocusTimer = (): void => {
		if (unreadFocusTimer) {
			clearInterval(unreadFocusTimer);
			unreadFocusTimer = null;
		}
	};

	const clearUnreadDone = (): void => {
		runSeq += 1;
		visSeq += 1;
		visCheckInFlight = false;
		visCheckQueued = false;
		stopUnreadFocusTimer();
		tracker.setUnreadDone(false);
	};

	const ensureUnreadFocusTimer = (): void => {
		if (unreadFocusTimer || isShutDown || !inTmux() || parkedInMux || !tracker.isUnreadDone) return;
		unreadFocusTimer = setInterval(() => {
			if (isShutDown || !tracker.isUnreadDone || parkedInMux) {
				stopUnreadFocusTimer();
				return;
			}
			checkParkedInMuxAsync();
		}, 1500);
		unreadFocusTimer.unref?.();
	};

	const checkParkedInMuxAsync = (): void => {
		const paneId = process.env.TMUX_PANE;
		if (!inTmux() || !paneId) {
			visCheckQueued = false;
			if (parkedInMux) {
				parkedInMux = false;
				pi.events?.emit?.("mux:parked", { parked: false });
				syncSidebarPauseState();
			}
			stopUnreadFocusTimer();
			return;
		}
		if (visCheckInFlight) {
			visCheckQueued = true;
			return;
		}
		visCheckInFlight = true;
		const reqVisSeq = ++visSeq;
		void getTmuxPaneVisibilityAsync(paneId, tmuxSocket)
			.then((vis) => {
				if (isShutDown || !vis || visSeq !== reqVisSeq) return;
				const wasParked = parkedInMux;
				if (vis.parked !== parkedInMux) {
					parkedInMux = vis.parked;
					pi.events?.emit?.("mux:parked", { parked: parkedInMux });
					syncSidebarPauseState();
				}
				if (vis.isActivelyViewed && (tracker.isUnreadDone || wasParked)) {
					clearUnreadDone();
				} else if (!vis.parked && tracker.isUnreadDone) {
					ensureUnreadFocusTimer();
				} else if (vis.parked) {
					stopUnreadFocusTimer();
				}
			})
			.catch(() => {})
			.finally(() => {
				visCheckInFlight = false;
				if (visCheckQueued && !isShutDown) {
					visCheckQueued = false;
					checkParkedInMuxAsync();
				}
			});
	};

	const refreshLiveTmuxSnapshotAsync = (forcePoolQuery = false, knownStale?: boolean): void => {
		if (isShutDown || !inTmux() || asyncTmuxRefreshInFlight) return;
		const stale = knownStale ?? hasStaleHeartbeats(getHeartbeatsDir());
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
		if (triggerTmuxPoolQuery) {
			refreshLiveTmuxSnapshotAsync(true);
		}
		if (sidebarComp) {
			if (sidebarComp.refresh()) {
				getActiveTui()?.requestRender();
			}
		} else if (!triggerTmuxPoolQuery && hasStaleHeartbeats(getHeartbeatsDir())) {
			refreshLiveTmuxSnapshotAsync(false, true);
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
			await runTmuxSpawnAndSwap({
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
			const customSessionDir = sameDir
				? resolveCustomSessionDir(safeCwd, ctx.sessionManager.getSessionDir?.())
				: undefined;
			await runTmuxSpawnAndSwap({
				sessionDir: customSessionDir,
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
			const { live, hadStale } = inspectHeartbeats({
				dir,
				isPaneAlive: cachedAllPanes.size > 0 ? (paneId) => cachedAllPanes.has(paneId) : undefined,
			});
			if (hadStale) {
				refreshLiveTmuxSnapshotAsync(false, true);
			}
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

	const closeBackgroundSession = async (
		item: OpenedSessionItem,
		cleanupEmptySessionFile = true,
	): Promise<{ ok: boolean; error?: string }> => {
		if (!inTmux()) {
			return { ok: false, error: "Cannot close background session outside tmux." };
		}
		const res = await closeBackgroundLiveSession({
			sessionFile: item.sessionFile,
			paneId: item.paneId,
			heartbeatDir: getHeartbeatsDir(),
			tmuxSocket,
			cleanupEmptySessionFile,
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
				cleanupEmptySessionFile: false,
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
		const agentDir = getAgentDir();
		let prevArchived: Set<string>;
		let wasArchived = false;
		try {
			prevArchived = readArchivedSessions(agentDir);
			const normTarget = normalizeSessionPath(item.sessionFile);
			wasArchived = prevArchived.has(item.sessionFile) || (Boolean(normTarget) && prevArchived.has(normTarget));
			if (!wasArchived) {
				const next = new Set(prevArchived);
				next.add(item.sessionFile);
				writeArchivedSessions(agentDir, next);
			}
		} catch (err) {
			return { ok: false, error: err instanceof Error ? err.message : String(err) };
		}

		const closed = await closeBackgroundSession(item, false);
		if (!closed.ok) {
			if (!wasArchived) {
				try {
					writeArchivedSessions(agentDir, prevArchived);
				} catch {}
			}
			return closed;
		}
		sidebarComp?.refresh();
		return { ok: true };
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
		if (currentOpInFlight || currentOpHandledExit) return;
		currentOpInFlight = true;
		try {
			const targetFile = item?.sessionFile ?? ctx.sessionManager.getSessionFile() ?? "";
			const title = item?.title || computeSessionLabel(ctx.sessionManager) || "current session";
			const cid = item?.progress?.cid ?? (targetFile ? extractSessionTailMeta(targetFile).cid : null);

			if (!ctx.isIdle()) {
				ctx.abort();
			}

			const selfPane = process.env.TMUX_PANE;
			if (inTmux() && selfPane) {
				const { live, poolPanes } = await readTmuxLiveHeartbeatsAsync();
				const otherLive = live.filter((hb) => hb.paneId !== selfPane);
				const poolCandidates = otherLive.filter((hb) => poolPanes.has(hb.paneId));
				const visibleCandidates = otherLive.filter((hb) => !poolPanes.has(hb.paneId));
				const rankedFallbacks = [
					...rankFallbackLiveSessions(poolCandidates, ctx.cwd),
					...rankFallbackLiveSessions(visibleCandidates, ctx.cwd),
				];

				for (const candidate of rankedFallbacks) {
					try {
						activateLivePane(candidate.paneId, selfPane, poolPanes, tmuxSocket, getAgentDir());
						break;
					} catch {}
				}

				currentOpHandledExit = true;
				tracker.stop();

				if (op === "archive" && targetFile) {
					try {
						const archived = readArchivedSessions(getAgentDir());
						archived.add(targetFile);
						writeArchivedSessions(getAgentDir(), archived);
					} catch {}
				}
				if (op === "delete" && targetFile) {
					await getGeminiWebChatBridge()
						?.onLocalSessionDeleted(targetFile)
						.catch(() => {});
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
		} finally {
			currentOpInFlight = false;
		}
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

	const unarchiveSessionFile = (filePath: string): void => {
		if (!filePath) return;
		try {
			const agentDir = getAgentDir();
			const archived = readArchivedSessions(agentDir);
			const norm = normalizeSessionPath(filePath);
			const removedDirect = archived.delete(filePath);
			const removedNorm = norm ? archived.delete(norm) : false;
			if (removedDirect || removedNorm) {
				writeArchivedSessions(agentDir, archived);
			}
		} catch {}
	};

	const openSwitcher = async (
		ctx: ExtensionContext,
		initialMode: "sessions" | "pick-folder" | "web-chats" = "sessions",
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
						onCloseSession: (item, opts) => closeBackgroundSession(item, !opts?.forArchive),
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
			} else if (action.kind === "open-web-chat") {
				const bridge = getGeminiWebChatBridge();
				if (!bridge) {
					ctx.ui.notify("Gemini Web extension is not available.", "warning");
					return;
				}
				const snap = loadLiveSnapshot(ctx);
				const liveHit = action.materializedSessionFile
					? findLiveBySessionFile(snap.live, action.materializedSessionFile)
					: undefined;
				if (liveHit) {
					unarchiveSessionFile(liveHit.sessionFile);
					await activateSelectedSession(liveHit.sessionFile, liveHit.cwd, ctx);
					return;
				}
				const res = await bridge.openOrMaterializeChat({
					cid: action.cid,
					account: action.account,
					targetCwd: action.targetCwd,
					title: action.title,
				});
				unarchiveSessionFile(res.sessionFile);
				await activateSelectedSession(res.sessionFile, res.cwd, ctx);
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

	pi.on("project_trust", (event, ctx) => {
		if (ctx.hasUI && process.env.PI_MUX_READY_FILE && willPromptForProjectTrust(event.cwd, getAgentDir())) {
			signalPaneReady();
		}
		return { trusted: "undecided" };
	});

	const markUnreadIfNotViewed = (ctx: ExtensionContext, aborted: boolean, skipCleanCheck = false): void => {
		const paneId = process.env.TMUX_PANE;
		if (isShutDown || !inTmux() || !paneId) return;
		if (!skipCleanCheck && !didLastTurnFinishCleanly(ctx.sessionManager, aborted)) return;
		const settleSeq = runSeq;
		const settleVisSeq = ++visSeq;
		void getTmuxPaneVisibilityAsync(paneId, tmuxSocket)
			.then((vis) => {
				if (isShutDown || runSeq !== settleSeq || !ctx.isIdle()) return;
				const visIsLatest = visSeq === settleVisSeq;
				if (visIsLatest) visSeq += 1;
				if (vis) {
					if (visIsLatest && vis.parked !== parkedInMux) {
						parkedInMux = vis.parked;
						pi.events?.emit?.("mux:parked", { parked: parkedInMux });
						syncSidebarPauseState();
					}
					if (!vis.isActivelyViewed) {
						tracker.setUnreadDone(true);
						if (visIsLatest ? !vis.parked : !parkedInMux) ensureUnreadFocusTimer();
					}
				} else if (parkedInMux) {
					tracker.setUnreadDone(true);
				}
			})
			.catch(() => {
				if (isShutDown || runSeq !== settleSeq || !ctx.isIdle()) return;
				if (parkedInMux) {
					tracker.setUnreadDone(true);
				}
			});
	};

	const syncBusyState = (
		ctx: ExtensionContext,
		opts: { settled?: boolean; aborted?: boolean; skipCleanCheck?: boolean } = {},
	): void => {
		if (agentBusy || remoteBusy) {
			tracker.setBusy(true);
			return;
		}
		tracker.update({ busy: false, label: computeSessionLabel(ctx.sessionManager) });
		if (opts.settled) {
			markUnreadIfNotViewed(ctx, Boolean(opts.aborted), Boolean(opts.skipCleanCheck));
		}
	};

	const attachGwBusyListener = (): void => {
		unsubGwBusy?.();
		unsubGwBusy =
			pi.events?.on?.("gemini-web:busy", (data) => {
				if (isShutDown) return;
				const rec = data as { busy?: unknown; settled?: unknown } | undefined;
				const nextRemoteBusy = Boolean(rec?.busy);
				const settled = Boolean(rec?.settled);
				if (nextRemoteBusy === remoteBusy && !settled) return;
				remoteBusy = nextRemoteBusy;
				if (remoteBusy) {
					runSeq += 1;
					visSeq += 1;
					stopUnreadFocusTimer();
					tracker.setBusy(true);
					return;
				}
				if (latestCtx) {
					syncBusyState(latestCtx, { settled, skipCleanCheck: true });
				}
			}) ?? null;
	};

	attachGwBusyListener();

	pi.on("session_start", (_event, ctx) => {
		isShutDown = false;
		currentOpHandledExit = false;
		currentOpInFlight = false;
		agentBusy = !ctx.isIdle();
		remoteBusy = false;
		attachGwBusyListener();
		runSeq += 1;
		visSeq += 1;
		stopUnreadFocusTimer();
		unsubTerminalInput?.();
		unsubTerminalInput = null;
		if (ctx.hasUI && typeof ctx.ui.onTerminalInput === "function") {
			unsubTerminalInput = ctx.ui.onTerminalInput((data) => {
				if (tracker.isUnreadDone && data !== "\x1b[O") {
					clearUnreadDone();
				}
				return undefined;
			});
		}
		latestCtx = ctx;
		homePromptApproved = hasUserMessages(ctx.sessionManager);
		syncHomeStatus(ctx);
		signalPaneReady();
		syncHeartbeat(ctx, agentBusy || remoteBusy);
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
		agentBusy = true;
		runSeq += 1;
		visSeq += 1;
		stopUnreadFocusTimer();
		if (parkedInMux) {
			parkedInMux = false;
			pi.events?.emit?.("mux:parked", { parked: false });
			syncSidebarPauseState();
		}
		tracker.setBusy(true);
	});

	pi.on("turn_start", () => {
		agentBusy = true;
		runSeq += 1;
		visSeq += 1;
		stopUnreadFocusTimer();
		tracker.setBusy(true);
	});

	pi.on("agent_end", (_event, ctx) => {
		agentBusy = false;
		latestCtx = ctx;
		syncBusyState(ctx);
	});

	pi.on("agent_settled", (event, ctx) => {
		agentBusy = false;
		latestCtx = ctx;
		const aborted = Boolean((event as { aborted?: unknown } | undefined)?.aborted);
		syncBusyState(ctx, { settled: true, aborted });
	});

	pi.on("message_end", (_event, ctx) => {
		tracker.setLabel(computeSessionLabel(ctx.sessionManager));
	});

	pi.on("session_info_changed", (_event, ctx) => {
		tracker.setLabel(computeSessionLabel(ctx.sessionManager));
	});

	pi.on("session_shutdown", (event, ctx) => {
		isShutDown = true;
		agentBusy = false;
		remoteBusy = false;
		runSeq += 1;
		visSeq += 1;
		stopUnreadFocusTimer();
		unsubGwBusy?.();
		unsubGwBusy = null;
		unsubTerminalInput?.();
		unsubTerminalInput = null;
		activeSpawnController?.abort();
		activeSpawnController = null;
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
		if (pendingSwitcherTimer) {
			clearTimeout(pendingSwitcherTimer);
			pendingSwitcherTimer = null;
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

		const handledByOp = currentOpHandledExit;
		currentOpHandledExit = false;
		if (event?.reason === "quit" && !handledByOp) {
			const curFile = ctx?.sessionManager?.getSessionFile?.();
			let isArchived = false;
			if (curFile) {
				try {
					const archived = readArchivedSessions(getAgentDir());
					const normCur = normalizeSessionPath(curFile);
					isArchived = archived.has(curFile) || (Boolean(normCur) && archived.has(normCur));
				} catch {}
			}
			if (curFile && !isArchived && isEmptyUnnamedSessionFile(curFile)) {
				try {
					rmSync(curFile, { force: true });
				} catch {}
			}

			const selfPane = process.env.TMUX_PANE;
			if (process.env.PI_MUX_RUNNER !== "1" && inTmux() && selfPane) {
				const curSess = getTmuxPaneSession(selfPane, tmuxSocket);
				if (curSess && curSess !== POOL_SESSION) {
					const poolPanes = listPoolPanes(tmuxSocket);
					if (poolPanes.size > 0) {
						const allPanes = listAllTmuxPanes(tmuxSocket);
						const live = listActiveHeartbeats({
							dir: getHeartbeatsDir(),
							isPaneAlive: allPanes.size > 0 ? (paneId) => allPanes.has(paneId) : undefined,
						});
						const poolLive = live.filter((hb) => hb.paneId !== selfPane && poolPanes.has(hb.paneId));
						for (const fallback of rankFallbackLiveSessions(poolLive, ctx?.cwd)) {
							try {
								activateLivePane(fallback.paneId, selfPane, poolPanes, tmuxSocket, getAgentDir());
								spawnDetachedCurrentCleanup({
									oldPid: process.pid,
									oldPaneId: selfPane,
									heartbeatPath: heartbeatFilePath(getHeartbeatsDir(), selfPane),
									tmuxSocket,
									op: "close",
									sessionFile: isArchived ? undefined : curFile || undefined,
								});
								break;
							} catch {}
						}
					}
				}
			}
		}
	});

	pi.on("input", async (event, ctx) => {
		if (event.source === "interactive" && tracker.isUnreadDone) {
			clearUnreadDone();
		}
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
			if (pendingSwitcherTimer) clearTimeout(pendingSwitcherTimer);
			pendingSwitcherTimer = setTimeout(() => {
				pendingSwitcherTimer = null;
				if (!isShutDown) void openSwitcher(ctx, mode);
			}, 0);
			pendingSwitcherTimer.unref?.();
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
			const customSessionDir = resolveCustomSessionDir(ctx.cwd, ctx.sessionManager.getSessionDir?.());
			await runTmuxSpawnAndSwap({
				sessionDir: customSessionDir,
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
			await runTmuxSpawnAndSwap({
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
		if (!targetLeafId) {
			const customSessionDir = resolveCustomSessionDir(ctx.cwd, sessionDir);
			await runTmuxSpawnAndSwap({
				sessionDir: customSessionDir,
				targetCwd: ctx.cwd,
				fallbackCwd: ctx.cwd,
				currentPaneId: selfPane,
				tmuxSocket,
				agentDir: getAgentDir(),
			});
			return { cancel: true };
		}
		if (!existsSync(currentFile)) return;
		const src = SessionManager.open(currentFile, sessionDir, ctx.cwd);
		const branchedPath = src.createBranchedSession(targetLeafId);
		const newPath = branchedPath ? flushSessionFile(src) : undefined;
		if (!newPath) return;
		await runTmuxSpawnAndSwap(
			{
				sessionFile: newPath,
				targetCwd: ctx.cwd,
				fallbackCwd: ctx.cwd,
				currentPaneId: selfPane,
				tmuxSocket,
				agentDir: getAgentDir(),
			},
			newPath,
		);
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
			if (target === "--web" || target === "web") {
				await openSwitcher(ctx, "web-chats");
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
