import { existsSync, mkdirSync, rmSync, statSync, watch, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import {
	type ExtensionAPI,
	type ExtensionCommandContext,
	type ExtensionContext,
	getAgentDir,
	SessionManager,
} from "@earendil-works/pi-coding-agent";
import { isKeyRelease, type KeyId, type TUI } from "@earendil-works/pi-tui";
import { muxRuntimePaths, resolvePiLaunch } from "../_shared/bins.ts";
import { readPiAgyConfig, resolveDefaultAgentDir } from "../_shared/config.ts";
import { getGeminiWebChatBridge } from "../_shared/gemini-web-bridge.ts";
import {
	computeCompactLeftWidth,
	type DockSlotHandle,
	getActiveTui,
	getExistingRightDock,
	getOrCreateRightDock,
	setActiveTui,
} from "../_shared/right-dock.ts";
import { deleteSessionAndConversation, readArchivedSessions, writeArchivedSessions } from "./archive.ts";
import { clearEditorDraft, consumeRestoredEditorDraft, writeEditorDraft } from "./drafts.ts";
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
	MUX_ACTION_NOTICE_TTL_MS,
	type MuxActionNoticeLevel,
	rankFallbackLiveSessions,
	readMuxActionNotice,
	readReloadSeq,
	readSidebarUiState,
	spawnDetachedCurrentCleanup,
	writeMuxActionNotice,
	writeReloadSeq,
	writeSidebarUiState,
} from "./lifecycle.ts";
import {
	buildSessionCatalog,
	type CatalogSessionItem,
	extractSessionTailMeta,
	normalizeSessionPath,
	type OpenedSessionItem,
	readSessionHeaderCwd,
	SessionProgressCache,
} from "./progress.ts";
import type { OpenedSessionsSidebar } from "./sidebar.ts";
import type { SessionMuxPicker, SwitcherAction } from "./switcher.ts";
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
import {
	clearTmuxWorkspaceSnapshot,
	getTmuxWorkspaceStatus,
	installLiveTmuxHooks,
	installTmuxConfBlock,
	readDormantSessions,
	removeDormantSession,
	removeSessionFromWorkspaceSnapshot,
	restoreTmuxWorkspaceSnapshot,
	saveTmuxWorkspaceSnapshot,
	scheduleTmuxWorkspaceSave,
	updateDormantSessionLabel,
} from "./workspace.ts";
import {
	createAutoWorktreeFromDefaultBranch,
	inspectGitCheckout,
	resolvePrimaryCheckoutCwd,
	tryCleanupUntouchedAutoWorktree,
} from "./worktree.ts";

const MIN_SIDEBAR_COLS = 60;
const MIN_SIDEBAR_ROWS = 14;
const WATCH_DEBOUNCE_MS = 120;
const RELOAD_GUARD_SYM = Symbol.for("pi.extensions.sessionMux.reloadGuard.v1");

interface ReloadGuardEntry {
	lastSeenToken: string;
	suppressNextShutdownBroadcast: boolean;
	preservedUnreadDone: boolean;
	lastSeenActionNoticeId?: string;
}

export interface SessionMuxExtensionOptions {
	reloadInstanceId?: string;
}

function getReloadGuardMap(): Map<string, ReloadGuardEntry> {
	const g = globalThis as Record<symbol, unknown>;
	let map = g[RELOAD_GUARD_SYM] as Map<string, ReloadGuardEntry> | undefined;
	if (!(map instanceof Map)) {
		map = new Map<string, ReloadGuardEntry>();
		g[RELOAD_GUARD_SYM] = map;
	}
	return map;
}

export function clearSessionMuxReloadGuards(): void {
	getReloadGuardMap().clear();
}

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

export default function sessionMuxExtension(pi: ExtensionAPI, opts?: SessionMuxExtensionOptions) {
	const cfg = readPiAgyConfig(getAgentDir());
	const switchKey = cfg.keymaps.switchSessions;
	const newSessionKey = cfg.keymaps.newSession;
	const closeSessionKey = cfg.keymaps.closeSession;
	const deleteSessionKey = cfg.keymaps.deleteSession;
	const nextSessionKey = cfg.keymaps.nextSession;
	const prevSessionKey = cfg.keymaps.prevSession;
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
	let shiftCaptureTui: TUI | null = null;
	let shiftCaptureEnabled = false;
	let formatShiftSeq: ((enable: boolean, insideTmux: boolean) => string) | null = null;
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
	let terminalFocused = true;
	let pendingBlurSeq = 0;
	let blurRequestSeq = 0;
	let pendingMuxPoolQuery = false;
	let cycleInFlight = false;
	let newSessionInFlight = false;
	let agentRunActive = false;
	let agentBusy = false;
	let remoteBusy = false;
	let pendingReloadToken = "";
	let localReloadCommandPending = false;
	const instanceBootMs = Date.now();
	let lastSeenActionNoticeId = "";
	let runSeq = 0;
	let visSeq = 0;
	let unreadVisSeq = 0;
	let activeVisProbeId = 0;
	let visCheckInFlight = false;
	let visCheckQueued = false;
	let pendingSwitcherTimer: ReturnType<typeof setTimeout> | null = null;
	let unreadFocusTimer: ReturnType<typeof setInterval> | null = null;
	let draftSaveTimer: ReturnType<typeof setTimeout> | null = null;
	let lastPersistedDraft: { paneId: string; sessionFile: string; text: string } | null = null;
	let workspaceSaveInterval: ReturnType<typeof setInterval> | null = null;
	let workspaceSaveCoalesceTimer: ReturnType<typeof setTimeout> | null = null;
	let workspaceSaveDirty = false;
	let liveHooksEnsured = false;
	let unsubTerminalInput: (() => void) | null = null;
	let unsubRawFocus: (() => void) | null = null;
	let unsubGwBusy: (() => void) | null = null;
	let unsubOpenWebChats: (() => void) | null = null;
	let activeSwitcherPicker: SessionMuxPicker | null = null;
	let sidebarModulePromise: Promise<typeof import("./sidebar.ts")> | null = null;
	let switcherModulePromise: Promise<typeof import("./switcher.ts")> | null = null;
	const loadSidebarModule = (): Promise<typeof import("./sidebar.ts")> => {
		if (!sidebarModulePromise) {
			sidebarModulePromise = import("./sidebar.ts").catch((err) => {
				sidebarModulePromise = null;
				throw err;
			});
		}
		return sidebarModulePromise;
	};
	const loadSwitcherModule = (): Promise<typeof import("./switcher.ts")> => {
		if (!switcherModulePromise) {
			switcherModulePromise = import("./switcher.ts").catch((err) => {
				switcherModulePromise = null;
				throw err;
			});
		}
		return switcherModulePromise;
	};
	let cachedPoolPanes = new Set<string>();
	let cachedAllPanes = new Set<string>();
	let asyncTmuxRefreshInFlight = false;
	let pendingTmuxRefresh = false;
	let pendingTmuxRefreshForce = false;
	let activeSpawnController: AbortController | null = null;
	let currentOpHandledExit = false;
	let currentOpActivatedFallback = false;
	let currentOpInFlight = false;
	let currentShortcutOpInFlight = false;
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
			maybeTriggerPendingReload();
		}
	};

	const getReloadGuard = (agentDir = getAgentDir()): ReloadGuardEntry => {
		const instanceId = opts?.reloadInstanceId ?? process.env.TMUX_PANE ?? "local";
		const key = `${agentDir}::${instanceId}`;
		const map = getReloadGuardMap();
		let entry = map.get(key);
		if (!entry) {
			entry = {
				lastSeenToken: readReloadSeq(agentDir),
				suppressNextShutdownBroadcast: false,
				preservedUnreadDone: false,
			};
			map.set(key, entry);
		}
		return entry;
	};

	const canExecuteReloadNow = (ctx: ExtensionContext | null): boolean => {
		if (!ctx || isShutDown) return false;
		if (pickerOpen || agentRunActive || agentBusy || remoteBusy) return false;
		if (typeof ctx.isIdle === "function" && !ctx.isIdle()) return false;
		if (
			activeSpawnController ||
			cycleInFlight ||
			newSessionInFlight ||
			currentOpInFlight ||
			currentShortcutOpInFlight
		)
			return false;
		return true;
	};

	const maybeTriggerPendingReload = (): void => {
		if (!pendingReloadToken || localReloadCommandPending || isShutDown) return;
		const guard = getReloadGuard(getAgentDir());
		if (pendingReloadToken === guard.lastSeenToken) {
			pendingReloadToken = "";
			return;
		}
		if (!canExecuteReloadNow(latestCtx)) return;
		localReloadCommandPending = true;
		try {
			pi.sendUserMessage("/sessions --reload-local", { expandPromptTemplates: true });
		} catch {
			localReloadCommandPending = false;
		}
	};

	const checkDiskReloadSeq = (): void => {
		if (isShutDown) return;
		const agentDir = getAgentDir();
		const guard = getReloadGuard(agentDir);
		const diskToken = readReloadSeq(agentDir);
		if (!diskToken || diskToken === guard.lastSeenToken) {
			if (pendingReloadToken === guard.lastSeenToken) {
				pendingReloadToken = "";
			}
			return;
		}
		pendingReloadToken = diskToken;
		maybeTriggerPendingReload();
	};

	const rememberSeenNoticeId = (id: string): void => {
		lastSeenActionNoticeId = id;
		getReloadGuard(getAgentDir()).lastSeenActionNoticeId = id;
	};

	const broadcastActionNotice = (
		message: string,
		level: MuxActionNoticeLevel = "info",
		opts?: { deliverToFreshMount?: boolean },
	): void => {
		const written = writeMuxActionNotice(
			{
				message,
				level,
				sourcePid: process.pid,
				deliverToFreshMount: opts?.deliverToFreshMount,
			},
			getAgentDir(),
		);
		if (written) {
			rememberSeenNoticeId(written.id);
		}
	};

	const initActionNoticeCursor = (): void => {
		const guard = getReloadGuard(getAgentDir());
		if (guard.lastSeenActionNoticeId) {
			lastSeenActionNoticeId = guard.lastSeenActionNoticeId;
		}
		const existing = readMuxActionNotice(getAgentDir());
		if (!existing) return;
		if (
			existing.sourcePid === process.pid ||
			Date.now() - existing.ts > MUX_ACTION_NOTICE_TTL_MS ||
			(instanceBootMs > existing.ts + 50 && !existing.deliverToFreshMount)
		) {
			rememberSeenNoticeId(existing.id);
		}
	};

	const consumePendingActionNotice = (): void => {
		if (isShutDown || parkedInMux) return;
		const notice = readMuxActionNotice(getAgentDir());
		if (!notice || notice.id === lastSeenActionNoticeId) return;
		if (notice.sourcePid === process.pid || Date.now() - notice.ts > MUX_ACTION_NOTICE_TTL_MS) {
			rememberSeenNoticeId(notice.id);
			return;
		}
		rememberSeenNoticeId(notice.id);
		sidebarComp?.setExternalNotice(notice.message, 6_000);
		if (latestCtx?.mode === "tui" && latestCtx.hasUI && typeof latestCtx.ui?.notify === "function") {
			latestCtx.ui.notify(notice.message, notice.level);
		}
	};

	const getHeartbeatsDir = (): string => defaultHeartbeatDir(getAgentDir());

	const stopDraftSaveTimer = (): void => {
		if (draftSaveTimer) {
			clearTimeout(draftSaveTimer);
			draftSaveTimer = null;
		}
	};

	const stopWorkspaceSaveInterval = (): void => {
		if (workspaceSaveInterval) {
			clearInterval(workspaceSaveInterval);
			workspaceSaveInterval = null;
		}
		if (workspaceSaveCoalesceTimer) {
			clearTimeout(workspaceSaveCoalesceTimer);
			workspaceSaveCoalesceTimer = null;
		}
		workspaceSaveDirty = false;
	};

	const flushWorkspaceSaveNow = (): void => {
		if (workspaceSaveCoalesceTimer) {
			clearTimeout(workspaceSaveCoalesceTimer);
			workspaceSaveCoalesceTimer = null;
		}
		if (!inTmux() || isShutDown) return;
		workspaceSaveDirty = false;
		try {
			scheduleTmuxWorkspaceSave({
				agentDir: getAgentDir(),
				tmuxSocket,
				piLaunch: resolvePiLaunch(),
			});
		} catch {}
	};

	const scheduleWorkspaceSaveIfTmux = (): void => {
		if (!inTmux() || isShutDown) return;
		workspaceSaveDirty = true;
		if (workspaceSaveCoalesceTimer) return;
		workspaceSaveCoalesceTimer = setTimeout(() => {
			workspaceSaveCoalesceTimer = null;
			if (!isShutDown && workspaceSaveDirty) {
				flushWorkspaceSaveNow();
			}
		}, 400);
		workspaceSaveCoalesceTimer.unref?.();
	};

	const ensureWorkspaceSaveInterval = (): void => {
		if (!inTmux() || workspaceSaveInterval || isShutDown) return;
		workspaceSaveInterval = setInterval(() => {
			if (isShutDown || !inTmux() || parkedInMux || !terminalFocused || !workspaceSaveDirty) return;
			flushWorkspaceSaveNow();
		}, 15_000);
		workspaceSaveInterval.unref?.();
	};

	const persistCurrentDraftNow = (ctx: ExtensionContext | null, opts?: { shutdownSafe?: boolean }): void => {
		if (!ctx?.hasUI || typeof ctx.ui?.getEditorText !== "function") return;
		let text = "";
		try {
			text = ctx.ui.getEditorText();
		} catch {
			return;
		}
		if (opts?.shutdownSafe && text.length === 0) return;
		const paneId = process.env.TMUX_PANE ?? "";
		const sessionFile = ctx.sessionManager.getSessionFile() ?? "";
		if (
			lastPersistedDraft &&
			lastPersistedDraft.paneId === paneId &&
			lastPersistedDraft.sessionFile === sessionFile &&
			lastPersistedDraft.text === text
		) {
			return;
		}
		if (!lastPersistedDraft && text.length === 0) return;
		try {
			writeEditorDraft({
				agentDir: getAgentDir(),
				paneId: process.env.TMUX_PANE,
				sessionFile: ctx.sessionManager.getSessionFile(),
				cwd: ctx.cwd,
				text,
			});
			lastPersistedDraft = { paneId, sessionFile, text };
		} catch {}
	};

	const scheduleDraftSave = (ctx: ExtensionContext | null): void => {
		if (!ctx?.hasUI || typeof ctx.ui?.getEditorText !== "function") return;
		try {
			const text = ctx.ui.getEditorText();
			const paneId = process.env.TMUX_PANE ?? "";
			const sessionFile = ctx.sessionManager.getSessionFile() ?? "";
			if (
				lastPersistedDraft &&
				lastPersistedDraft.paneId === paneId &&
				lastPersistedDraft.sessionFile === sessionFile &&
				lastPersistedDraft.text === text
			) {
				return;
			}
			if (!lastPersistedDraft && text.length === 0) return;
		} catch {}
		stopDraftSaveTimer();
		draftSaveTimer = setTimeout(() => {
			draftSaveTimer = null;
			if (!isShutDown) persistCurrentDraftNow(latestCtx ?? ctx);
		}, 180);
		draftSaveTimer.unref?.();
	};

	const clearDraftOnInteractiveSubmit = (ctx: ExtensionContext): void => {
		stopDraftSaveTimer();
		lastPersistedDraft = null;
		try {
			clearEditorDraft({
				agentDir: getAgentDir(),
				paneId: process.env.TMUX_PANE,
				sessionFile: ctx.sessionManager.getSessionFile(),
			});
		} catch {}
	};

	const mergeDormantIntoLiveSnapshot = (
		live: SessionHeartbeat[],
		poolPanes: Set<string>,
		agentDir: string,
	): { live: SessionHeartbeat[]; poolPanes: Set<string> } => {
		const dormant = readDormantSessions(agentDir);
		if (dormant.length === 0) return { live, poolPanes };
		let archived = new Set<string>();
		try {
			archived = readArchivedSessions(agentDir);
		} catch {}
		const liveNorms = new Set(live.map((hb) => normalizeSessionPath(hb.sessionFile)).filter(Boolean));
		const nextPool = new Set(poolPanes);
		const synthetic: SessionHeartbeat[] = [];
		for (let i = 0; i < dormant.length; i++) {
			const entry = dormant[i];
			if (!entry) continue;
			const norm = normalizeSessionPath(entry.sessionFile);
			const isAlreadyLive = Boolean(norm && liveNorms.has(norm));
			const isArch = archived.has(entry.sessionFile) || (Boolean(norm) && archived.has(norm));
			if (isAlreadyLive || isArch) {
				continue;
			}
			const paneId = `dormant:${String(i).padStart(4, "0")}`;
			nextPool.add(paneId);
			synthetic.push({
				paneId,
				sessionFile: entry.sessionFile,
				cwd: entry.cwd,
				pid: 0,
				owner: "dormant",
				busy: false,
				label: entry.label,
				parentSessionFile: entry.parentSessionFile,
				unreadDone: entry.unreadDone,
			});
		}
		if (synthetic.length === 0) return { live, poolPanes };
		return { live: [...live, ...synthetic], poolPanes: nextPool };
	};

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

	const hasUserMessages = (sm: ExtensionContext["sessionManager"] | undefined): boolean =>
		typeof sm?.getBranch === "function" &&
		sm.getBranch().some((entry) => entry.type === "message" && entry.message.role === "user");

	const isSessionUntouchedForWorktreeCleanup = (
		sm: ExtensionContext["sessionManager"] | undefined,
		sessionFile: string | undefined,
	): boolean => {
		if (sessionFile && existsSync(sessionFile)) {
			return isEmptyUnnamedSessionFile(sessionFile) && !hasUserMessages(sm);
		}
		return typeof sm?.getBranch === "function" && !hasUserMessages(sm);
	};

	const syncHomeStatus = (ctx: ExtensionContext): void => {
		if (!ctx.hasUI) return;
		if (isHomeDir(ctx.cwd)) {
			const text =
				typeof ctx.ui.theme?.fg === "function"
					? ctx.ui.theme.fg("warning", "⚠ ~ (no project)")
					: "⚠ ~ (no project)";
			ctx.ui.setStatus(HOME_STATUS_KEY, text);
		} else {
			ctx.ui.setStatus(HOME_STATUS_KEY, undefined);
		}
	};

	const syncHeartbeat = (ctx: ExtensionContext, busy: boolean, unreadDone?: boolean) => {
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
			unreadDone,
			label: computeSessionLabel(ctx.sessionManager),
			parentSessionFile: ctx.sessionManager.getHeader()?.parentSession,
		});
	};

	const isSidebarRenderableNow = (tui?: TUI | null): boolean => {
		if (uiState.sidebarHidden) return false;
		const t = tui ?? getActiveTui();
		const cols = t?.terminal?.columns ?? 0;
		const rows = t?.terminal?.rows ?? 0;
		if (cols > 0 && cols < MIN_SIDEBAR_COLS) return false;
		if (rows > 0 && rows < MIN_SIDEBAR_ROWS) return false;
		return true;
	};

	const isSidebarPausedNow = (tui?: TUI | null): boolean => {
		if (parkedInMux) return true;
		return !isSidebarRenderableNow(tui);
	};

	const syncSidebarPauseState = (tui?: TUI | null): void => {
		sidebarComp?.setPaused(isSidebarPausedNow(tui));
	};

	const syncShiftMouseCapture = (forceReassert = false, tui?: TUI | null): void => {
		const targetTui = tui ?? shiftCaptureTui ?? ownedTui ?? getActiveTui();
		const write = targetTui?.terminal?.write;
		if (!targetTui || typeof write !== "function" || !formatShiftSeq) return;
		const want = sidebarMounted && !isShutDown && !parkedInMux && !uiState.sidebarHidden;
		if (want) {
			if (!shiftCaptureEnabled || forceReassert) {
				try {
					write.call(targetTui.terminal, formatShiftSeq(true, inTmux()));
					shiftCaptureEnabled = true;
				} catch {}
			}
			return;
		}
		if (shiftCaptureEnabled && !parkedInMux && !isShutDown) {
			try {
				write.call(targetTui.terminal, formatShiftSeq(false, inTmux()));
			} catch {}
		}
		shiftCaptureEnabled = false;
	};

	const blurSessionUi = (opts?: { closePickers?: boolean }): void => {
		if (opts?.closePickers !== false) {
			activeSwitcherPicker?.cancel();
			pi.events?.emit?.("mux:blur", undefined);
		}
		sidebarDockHandle?.unfocus();
		getExistingRightDock(getActiveTui())?.unfocus();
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
		unreadVisSeq += 1;
		activeVisProbeId += 1;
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

	const checkParkedInMuxAsync = (opts?: { checkBlurOnInactive?: boolean }): void => {
		if (opts?.checkBlurOnInactive) {
			pendingBlurSeq = ++blurRequestSeq;
		}
		const paneId = process.env.TMUX_PANE;
		if (!inTmux() || !paneId) {
			pendingBlurSeq = 0;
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
		const probeId = ++activeVisProbeId;
		const reqVisSeq = ++visSeq;
		const startedBlurSeq = pendingBlurSeq;
		void getTmuxPaneVisibilityAsync(paneId, tmuxSocket)
			.then((vis) => {
				if (isShutDown || !vis) return;
				const isLatestVis = visSeq === reqVisSeq;
				const wasParked = parkedInMux;
				if (isLatestVis && vis.parked !== parkedInMux) {
					parkedInMux = vis.parked;
					pi.events?.emit?.("mux:parked", { parked: parkedInMux });
					syncSidebarPauseState();
					if (vis.parked) {
						shiftCaptureEnabled = false;
						blurSessionUi();
					} else {
						if (vis.isActivelyViewed) {
							terminalFocused = true;
						}
						syncShiftMouseCapture(true);
						refreshLiveTmuxSnapshotAsync(true);
					}
				} else if (isLatestVis && !vis.parked && vis.isActivelyViewed && !shiftCaptureEnabled) {
					syncShiftMouseCapture(true);
				}
				if (pendingBlurSeq > 0 && startedBlurSeq >= pendingBlurSeq) {
					pendingBlurSeq = 0;
					if (!vis.isActivelyViewed) {
						blurSessionUi();
					}
				} else if (pendingBlurSeq > startedBlurSeq) {
					visCheckQueued = true;
				}
				if (isLatestVis) {
					if (!vis.parked) {
						consumePendingActionNotice();
					}
					const activelyViewedNow = vis.isActivelyViewed && terminalFocused;
					if (activelyViewedNow && (tracker.isUnreadDone || wasParked)) {
						clearUnreadDone();
					} else if (!vis.parked && tracker.isUnreadDone) {
						ensureUnreadFocusTimer();
					} else if (vis.parked) {
						stopUnreadFocusTimer();
					}
				}
			})
			.catch(() => {})
			.finally(() => {
				if (activeVisProbeId !== probeId) return;
				visCheckInFlight = false;
				if (visCheckQueued && !isShutDown) {
					visCheckQueued = false;
					checkParkedInMuxAsync();
				}
			});
	};

	const handleRawFocusData = (data: string): void => {
		if (data === "\x1b[O") {
			if (terminalFocused) {
				terminalFocused = false;
				checkParkedInMuxAsync({ checkBlurOnInactive: true });
			}
			return;
		}
		if (data === "\x1b[I") {
			terminalFocused = true;
			pendingBlurSeq = 0;
			if (tracker.isUnreadDone) {
				clearUnreadDone();
			}
			syncShiftMouseCapture(true);
			checkParkedInMuxAsync();
			refreshLiveTmuxSnapshotAsync(true);
			if (isSidebarRenderableNow() && sidebarComp?.refresh()) {
				getActiveTui()?.requestRender();
			}
		}
	};

	const attachRawFocusListener = (tui: TUI): void => {
		unsubRawFocus?.();
		unsubRawFocus = null;
		const term = tui.terminal as unknown as {
			stdinBuffer?: {
				on?: (event: string, fn: (data: string) => void) => unknown;
				off?: (event: string, fn: (data: string) => void) => unknown;
				removeListener?: (event: string, fn: (data: string) => void) => unknown;
			};
		};
		const stdinBuf = term?.stdinBuffer;
		if (stdinBuf && typeof stdinBuf.on === "function") {
			const onSeq = (seq: string) => {
				if (seq === "\x1b[O" || seq === "\x1b[I") {
					handleRawFocusData(seq);
				}
			};
			stdinBuf.on("data", onSeq);
			unsubRawFocus = () => {
				if (typeof stdinBuf.off === "function") {
					stdinBuf.off("data", onSeq);
				} else if (typeof stdinBuf.removeListener === "function") {
					stdinBuf.removeListener("data", onSeq);
				}
			};
			return;
		}
		const tuiInternal = tui as unknown as {
			inputListeners?: Set<(data: string) => { consume?: boolean; data?: string } | undefined>;
		};
		if (tuiInternal.inputListeners instanceof Set) {
			const listener = (data: string) => {
				if (data === "\x1b[O" || data === "\x1b[I") {
					handleRawFocusData(data);
				}
				return undefined;
			};
			const existing = [...tuiInternal.inputListeners];
			tuiInternal.inputListeners.clear();
			tuiInternal.inputListeners.add(listener);
			for (const fn of existing) tuiInternal.inputListeners.add(fn);
			unsubRawFocus = () => {
				tuiInternal.inputListeners?.delete(listener);
			};
		}
	};

	const refreshLiveTmuxSnapshotAsync = (forcePoolQuery = false, knownStale?: boolean): void => {
		if (isShutDown || !inTmux()) return;
		const stale = knownStale ?? hasStaleHeartbeats(getHeartbeatsDir());
		if (!stale && !forcePoolQuery) return;
		if (asyncTmuxRefreshInFlight) {
			pendingTmuxRefresh = true;
			pendingTmuxRefreshForce = pendingTmuxRefreshForce || forcePoolQuery;
			return;
		}

		asyncTmuxRefreshInFlight = true;
		void Promise.all([listAllTmuxPanesAsync(tmuxSocket), listPoolPanesAsync(tmuxSocket)])
			.then(([allPanes, poolPanes]) => {
				if (isShutDown) return;
				if (allPanes.size > 0) {
					cachedAllPanes = allPanes;
					cachedPoolPanes = poolPanes;
				}
				activeSwitcherPicker?.refreshFromExternal();
				if (sidebarMounted) {
					const changed = sidebarComp?.refresh();
					if (changed && isSidebarRenderableNow()) {
						getActiveTui()?.requestRender();
					}
				}
			})
			.catch(() => {})
			.finally(() => {
				asyncTmuxRefreshInFlight = false;
				if (!isShutDown && pendingTmuxRefresh) {
					const nextForce = pendingTmuxRefreshForce;
					pendingTmuxRefresh = false;
					pendingTmuxRefreshForce = false;
					refreshLiveTmuxSnapshotAsync(nextForce);
				}
			});
	};

	const handleMuxFilesystemChange = (triggerTmuxPoolQuery: boolean): void => {
		if (isShutDown) return;
		checkDiskReloadSeq();
		if (isShutDown) return;
		consumePendingActionNotice();
		if (!sidebarMounted) return;
		const nextUiState = readSidebarUiState(undefined, getAgentDir());
		if (nextUiState.sidebarHidden !== uiState.sidebarHidden) {
			uiState = nextUiState;
			if (nextUiState.sidebarHidden && sidebarDockHandle?.isFocused()) {
				sidebarDockHandle.unfocus();
			}
			sidebarDockHandle?.sync();
			syncSidebarPauseState();
			syncShiftMouseCapture();
			getActiveTui()?.requestRender();
		}
		checkParkedInMuxAsync();
		activeSwitcherPicker?.refreshFromExternal();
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
		pendingMuxPoolQuery = pendingMuxPoolQuery || triggerTmuxPoolQuery;
		if (watchDebounceTimer) clearTimeout(watchDebounceTimer);
		watchDebounceTimer = setTimeout(() => {
			watchDebounceTimer = null;
			const poolQuery = pendingMuxPoolQuery;
			pendingMuxPoolQuery = false;
			handleMuxFilesystemChange(poolQuery);
		}, WATCH_DEBOUNCE_MS);
		watchDebounceTimer.unref?.();
	};

	const startMuxWatchers = (): void => {
		if (rootWatcher || hbWatcher || isShutDown) return;
		const runtime = muxRuntimePaths(getAgentDir());
		try {
			mkdirSync(runtime.root, { recursive: true, mode: 0o700 });
			mkdirSync(runtime.heartbeatsDir, { recursive: true, mode: 0o700 });
		} catch {}
		try {
			rootWatcher = watch(runtime.root, (_eventType, filename) => {
				const name = filename ? String(filename) : "";
				if (
					!name ||
					name === "ui-state.json" ||
					name === "swap-seq" ||
					name === "reload-seq" ||
					name === "dormant-sessions.json" ||
					name === "action-notice.json"
				) {
					scheduleMuxRefresh(name === "swap-seq");
					if (name === "swap-seq") {
						scheduleWorkspaceSaveIfTmux();
					}
				}
			});
			(rootWatcher as { unref?: () => void }).unref?.();
			rootWatcher.on("error", () => {});
		} catch {}
		try {
			hbWatcher = watch(runtime.heartbeatsDir, (eventType, filename) => {
				const name = filename ? String(filename) : "";
				if (eventType === "rename" && (!name || name.endsWith(".json"))) {
					scheduleMuxRefresh(true);
				}
			});
			(hbWatcher as { unref?: () => void }).unref?.();
			hbWatcher.on("error", () => {});
		} catch {}
	};

	const stopMuxWatchers = (): void => {
		pendingMuxPoolQuery = false;
		pendingTmuxRefresh = false;
		pendingTmuxRefreshForce = false;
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

		blurSessionUi();
		const selfPane = process.env.TMUX_PANE;
		if (inTmux() && selfPane) {
			const { live, poolPanes } = await readTmuxLiveHeartbeatsAsync();
			const match = findLiveBySessionFile(live, targetFile, selfPane);
			if (match) {
				activateLivePane(match.paneId, selfPane, poolPanes, tmuxSocket, getAgentDir());
				scheduleWorkspaceSaveIfTmux();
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
			removeDormantSession(getAgentDir(), targetFile);
			scheduleWorkspaceSaveIfTmux();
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

	const resolveNewSessionCwd = (ctx: ExtensionContext): string => {
		if (sidebarDockHandle?.isFocused()) {
			return sidebarComp?.selectedItem?.cwd || ctx.cwd;
		}
		return ctx.cwd;
	};

	const resolveCleanMainNewSessionCwd = async (
		rawBaseCwd: string,
		ctx: ExtensionContext,
	): Promise<{ cwd: string; createdAutoWorktree: boolean } | null> => {
		const primaryCwd = resolvePrimaryCheckoutCwd(rawBaseCwd);
		const info = inspectGitCheckout(primaryCwd);
		if (!info?.hasDefaultBranchRef) return { cwd: primaryCwd, createdAutoWorktree: false };
		if (!isExistingDirectory(join(info.primaryRoot, ".git"))) return { cwd: primaryCwd, createdAutoWorktree: false };
		if (info.primaryBranch === info.defaultBranch) return { cwd: primaryCwd, createdAutoWorktree: false };
		if (ctx.mode !== "tui" || !ctx.hasUI || typeof ctx.ui?.select !== "function") {
			return { cwd: primaryCwd, createdAutoWorktree: false };
		}

		blurSessionUi();
		const branchLabel = info.primaryBranch ?? "detached HEAD";
		const freshOption = `Start fresh worktree from ${info.defaultBranch}`;
		const reuseOption = `Continue in main folder (${branchLabel})`;
		const choice = await ctx.ui.select(`Main folder is on "${branchLabel}" instead of ${info.defaultBranch}`, [
			freshOption,
			reuseOption,
		]);
		if (!choice) return null;
		if (choice === reuseOption) return { cwd: primaryCwd, createdAutoWorktree: false };
		try {
			const created = await createAutoWorktreeFromDefaultBranch(info.primaryRoot, info.defaultBranch);
			return { cwd: created.worktreePath, createdAutoWorktree: true };
		} catch (err) {
			ctx.ui.notify(
				`Failed to create worktree from ${info.defaultBranch}: ${err instanceof Error ? err.message : String(err)}`,
				"error",
			);
			return null;
		}
	};

	const createNewSessionInDir = async (targetCwd: string, ctx: ExtensionContext): Promise<boolean> => {
		blurSessionUi();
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
			scheduleWorkspaceSaveIfTmux();
			return true;
		}

		if (safeCwd === ctx.cwd) {
			if ("newSession" in ctx && typeof ctx.newSession === "function") {
				const res = await (ctx as ExtensionCommandContext).newSession();
				return !res?.cancelled;
			}
			if (ctx.isIdle()) {
				pi.sendUserMessage("/sessions --new", { expandPromptTemplates: true });
				return true;
			}
			ctx.ui.notify("Session is still working; run /new to confirm starting a new session outside tmux.", "warning");
			return false;
		}

		if ("switchSession" in ctx && typeof ctx.switchSession === "function") {
			const sm = SessionManager.create(safeCwd);
			sm.newSession();
			const newPath = flushSessionFile(sm);
			if (!newPath) return false;
			const res = await (ctx as ExtensionCommandContext).switchSession(newPath);
			if (res?.cancelled) {
				try {
					rmSync(newPath, { force: true });
				} catch {}
				return false;
			}
			return true;
		}
		if (ctx.isIdle()) {
			pi.sendUserMessage(`/sessions --new-dir ${safeCwd}`, { expandPromptTemplates: true });
			return true;
		}
		ctx.ui.notify(
			"Session is still working; run /sessions to open a session in another folder outside tmux.",
			"warning",
		);
		return false;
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
			const effectivePoolPanes = new Set(cachedPoolPanes);
			if (cachedAllPanes.size > 0) {
				for (const hb of live) {
					if (hb.paneId !== selfPane && !cachedAllPanes.has(hb.paneId)) {
						effectivePoolPanes.add(hb.paneId);
					}
				}
			}
			return mergeDormantIntoLiveSnapshot(live, effectivePoolPanes, getAgentDir());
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

	const cycleOpenedSession = async (ctx: ExtensionContext, delta: 1 | -1): Promise<void> => {
		if (isShutDown || cycleInFlight || activeSpawnController) return;
		cycleInFlight = true;
		try {
			const rawSnap = inTmux() ? await readTmuxLiveHeartbeatsAsync() : loadLiveSnapshot(ctx);
			const snap = inTmux() ? mergeDormantIntoLiveSnapshot(rawSnap.live, rawSnap.poolPanes, getAgentDir()) : rawSnap;
			if (isShutDown) return;
			const catalog = buildSessionCatalog({
				live: snap.live,
				poolPanes: snap.poolPanes,
				currentPaneId: process.env.TMUX_PANE ?? "local",
				currentCwd: ctx.cwd,
				currentSessionFile: ctx.sessionManager.getSessionFile(),
				savedSessions: [],
			});
			const { buildGroupedOrder } = await loadSidebarModule();
			if (isShutDown) return;
			const { orderedItems } = buildGroupedOrder(catalog.opened);
			if (orderedItems.length <= 1) return;
			const curIdx = orderedItems.findIndex((it) => it.isCurrent);
			const baseIdx = Math.max(curIdx, 0);
			const target = orderedItems[(baseIdx + delta + orderedItems.length) % orderedItems.length];
			if (!target || target.isCurrent) return;
			await activateSelectedSession(target.sessionFile, target.cwd, ctx);
		} catch (err) {
			ctx.ui.notify(`Session switch failed: ${err instanceof Error ? err.message : String(err)}`, "warning");
		} finally {
			cycleInFlight = false;
			maybeTriggerPendingReload();
		}
	};

	const closeBackgroundSession = async (
		item: OpenedSessionItem,
		cleanupEmptySessionFile = true,
		opts?: { clearDraft?: boolean },
	): Promise<{ ok: boolean; error?: string }> => {
		if (!inTmux()) {
			return { ok: false, error: "Cannot close background session outside tmux." };
		}
		const agentDir = getAgentDir();
		if (item.heartbeat.pid === 0) {
			removeDormantSession(agentDir, item.sessionFile);
			removeSessionFromWorkspaceSnapshot(agentDir, item.sessionFile);
			if (opts?.clearDraft !== false) {
				lastPersistedDraft = null;
				clearEditorDraft({ agentDir, sessionFile: item.sessionFile });
			}
			sidebarComp?.refresh();
			return { ok: true };
		}
		const res = await closeBackgroundLiveSession({
			sessionFile: item.sessionFile,
			paneId: item.paneId,
			heartbeatDir: getHeartbeatsDir(),
			agentDir,
			tmuxSocket,
			cleanupEmptySessionFile,
		});
		if (res.ok) {
			removeSessionFromWorkspaceSnapshot(agentDir, item.sessionFile);
			if (opts?.clearDraft !== false) {
				lastPersistedDraft = null;
				clearEditorDraft({ agentDir, paneId: item.paneId, sessionFile: item.sessionFile });
			}
		}
		sidebarComp?.refresh();
		return res.ok ? { ok: true } : { ok: false, error: res.error };
	};

	const deleteAnySession = async (item: CatalogSessionItem, otherSessionFiles: readonly string[]) => {
		const agentDir = getAgentDir();
		const isLiveOpened = item.kind === "opened" && item.heartbeat.pid > 0;
		if (isLiveOpened) {
			const closed = await closeBackgroundLiveSession({
				sessionFile: item.sessionFile,
				paneId: item.paneId,
				heartbeatDir: getHeartbeatsDir(),
				agentDir,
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
			title: item.title,
		});
		if (res.ok) {
			removeSessionFromWorkspaceSnapshot(agentDir, item.sessionFile);
			lastPersistedDraft = null;
			clearEditorDraft({
				agentDir,
				paneId: isLiveOpened ? item.paneId : undefined,
				sessionFile: item.sessionFile,
			});
			if (item.cwd) {
				const activeCwds = listActiveHeartbeats({ dir: getHeartbeatsDir() })
					.filter((hb) => !isLiveOpened || hb.paneId !== item.paneId)
					.map((hb) => hb.cwd);
				if (!inTmux() && latestCtx?.cwd) activeCwds.push(latestCtx.cwd);
				tryCleanupUntouchedAutoWorktree(item.cwd, activeCwds);
			}
		}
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

		const closed = await closeBackgroundSession(item, false, { clearDraft: false });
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
		const targetCwd = targetFile ? readSessionHeaderCwd(targetFile) : undefined;
		const wasUntouched = isSessionUntouchedForWorktreeCleanup(ctx.sessionManager, targetFile || undefined);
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
		if (op === "close") {
			lastPersistedDraft = null;
			clearEditorDraft({ agentDir: getAgentDir(), sessionFile: targetFile || undefined });
			if (wasUntouched && targetCwd) {
				tryCleanupUntouchedAutoWorktree(targetCwd, [ctx.cwd]);
			}
			return;
		}
		if (op === "delete" && targetFile) {
			lastPersistedDraft = null;
			clearEditorDraft({ agentDir: getAgentDir(), sessionFile: targetFile });
			const delRes = await deleteSessionAndConversation({
				sessionFile: targetFile,
				otherSessionFiles: [...otherFiles, ...(activeAfter ? [activeAfter] : [])],
				cid,
				title,
			});
			if (targetCwd) {
				tryCleanupUntouchedAutoWorktree(targetCwd, [ctx.cwd]);
			}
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
		summaryOverride?: string,
	): Promise<void> => {
		if (currentOpInFlight || currentOpHandledExit) return;
		currentOpInFlight = true;
		try {
			currentOpActivatedFallback = false;
			const targetFile = item?.sessionFile ?? ctx.sessionManager.getSessionFile() ?? "";
			const title = item?.title || computeSessionLabel(ctx.sessionManager) || "current session";
			const cid = item?.progress?.cid ?? (targetFile ? extractSessionTailMeta(targetFile).cid : null);

			if (!ctx.isIdle()) {
				ctx.abort();
			}

			const selfPane = process.env.TMUX_PANE;
			const agentDir = getAgentDir();
			if (targetFile) {
				removeSessionFromWorkspaceSnapshot(agentDir, targetFile);
			}
			if (op === "close" || op === "delete") {
				lastPersistedDraft = null;
				clearEditorDraft({
					agentDir,
					paneId: selfPane,
					sessionFile: targetFile || undefined,
				});
			}
			if (inTmux() && selfPane) {
				const pastVerb = op === "delete" ? "Deleted" : op === "archive" ? "Archived" : "Closed";
				const noticeMsg = summaryOverride || `${pastVerb} "${title}"`;
				broadcastActionNotice(noticeMsg, "info", { deliverToFreshMount: true });
				const { live, poolPanes } = await readTmuxLiveHeartbeatsAsync();
				const otherLive = live.filter((hb) => hb.paneId !== selfPane);
				const poolCandidates = otherLive.filter((hb) => poolPanes.has(hb.paneId));
				const visibleCandidates = otherLive.filter((hb) => !poolPanes.has(hb.paneId));
				const rankedFallbacks = [
					...rankFallbackLiveSessions(poolCandidates, ctx.cwd),
					...rankFallbackLiveSessions(visibleCandidates, ctx.cwd),
				];

				let activatedFallback = false;
				for (const candidate of rankedFallbacks) {
					try {
						activateLivePane(candidate.paneId, selfPane, poolPanes, tmuxSocket, agentDir);
						activatedFallback = true;
						break;
					} catch {}
				}

				if (!activatedFallback) {
					const merged = mergeDormantIntoLiveSnapshot([], new Set(), agentDir);
					const dormantRanked = rankFallbackLiveSessions(merged.live, ctx.cwd);
					for (const candidate of dormantRanked) {
						try {
							await runTmuxSpawnAndSwap({
								sessionFile: candidate.sessionFile,
								targetCwd: candidate.cwd,
								fallbackCwd: ctx.cwd,
								currentPaneId: selfPane,
								tmuxSocket,
								agentDir,
							});
							removeDormantSession(agentDir, candidate.sessionFile);
							activatedFallback = true;
							break;
						} catch {}
					}
				}

				currentOpActivatedFallback = activatedFallback;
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
						?.onLocalSessionDeleted(targetFile, { title })
						.catch(() => {});
				}

				const sessionUntouched =
					op === "delete" ||
					(op === "close" && isSessionUntouchedForWorktreeCleanup(ctx.sessionManager, targetFile || undefined));

				spawnDetachedCurrentCleanup({
					oldPid: process.pid,
					oldPaneId: selfPane,
					heartbeatPath: heartbeatFilePath(getHeartbeatsDir(), selfPane),
					swapSeqPath: join(muxRuntimePaths(getAgentDir()).root, "swap-seq"),
					tmuxSocket,
					op,
					sessionFile: targetFile || undefined,
					cwd: ctx.cwd,
					heartbeatsDir: getHeartbeatsDir(),
					sessionUntouched,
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
			maybeTriggerPendingReload();
		}
	};

	const triggerCurrentSessionShortcut = async (op: "close" | "delete", ctx: ExtensionContext): Promise<void> => {
		if (
			isShutDown ||
			pickerOpen ||
			currentOpInFlight ||
			currentOpHandledExit ||
			currentShortcutOpInFlight ||
			activeSpawnController ||
			newSessionInFlight
		) {
			return;
		}
		const isBusy = !ctx.isIdle() || agentRunActive || agentBusy || remoteBusy;
		const title = computeSessionLabel(ctx.sessionManager) || "current session";
		const needsConfirm = op === "delete" || isBusy;
		if (needsConfirm && (!ctx.hasUI || typeof ctx.ui?.confirm !== "function")) {
			ctx.ui?.notify?.(
				op === "delete"
					? "Permanent delete requires interactive confirmation."
					: "Session is still working; confirm unavailable.",
				"warning",
			);
			return;
		}
		currentShortcutOpInFlight = true;
		try {
			blurSessionUi();
			if (needsConfirm) {
				const confirmTitle = op === "delete" ? `Delete "${title}" permanently?` : `Close "${title}"?`;
				const confirmBody =
					op === "delete"
						? isBusy
							? "This session is still working. Stop the active run and permanently delete this session and its conversation?"
							: "Permanently delete this session and its conversation? This cannot be undone."
						: "This session is still working. Stop the active run and close it? History is kept.";
				const proceed = await ctx.ui.confirm(confirmTitle, confirmBody);
				if (!proceed || isShutDown) {
					if (!isShutDown && !ctx.isIdle()) {
						ctx.ui.setWorkingVisible?.(true);
					}
					return;
				}
			}
			await runCurrentSessionOp(op, undefined, ctx);
		} finally {
			currentShortcutOpInFlight = false;
			maybeTriggerPendingReload();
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

			const { OpenedSessionsSidebar, formatShiftMouseCaptureSeq } = await loadSidebarModule();
			if (isShutDown || sidebarMounted) return;

			formatShiftSeq = formatShiftMouseCaptureSeq;
			shiftCaptureTui = tui;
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
				onCurrentOp: (op, item, summaryOverride) =>
					runCurrentSessionOp(op, item, latestCtx ?? ctx, summaryOverride),
				onNoticeBroadcast: (msg, level) => broadcastActionNotice(msg, level),
				onNewInDir: async (cwd) => {
					await createNewSessionInDir(cwd, latestCtx ?? ctx);
				},
				onOpenSwitcher: (mode) => openSwitcher(latestCtx ?? ctx, mode),
				onUnfocus: () => sidebarDockHandle?.unfocus(),
				onHide: () => {
					void toggleLeftSidebar(latestCtx ?? ctx, false);
				},
				hideKey: toggleKey,
				focusKey,
				newSessionKey,
			});
			sidebarComp = comp;
			initActionNoticeCursor();
			sidebarDockHandle = dock.register({
				id: "session-mux-opened",
				side: "left",
				priority: 10,
				component: comp,
				isVisible: (cols, rows) => !uiState.sidebarHidden && cols >= MIN_SIDEBAR_COLS && rows >= MIN_SIDEBAR_ROWS,
				preferredWidth: (cols, _rows, both, dockCtx) =>
					dockCtx?.rightPaneId === "btw-chat"
						? computeCompactLeftWidth(cols)
						: both
							? Math.min(34, Math.max(26, Math.floor(cols * 0.23)))
							: Math.min(36, Math.max(26, Math.floor(cols * 0.24))),
				onFocusChange: (focused) => comp.setFocused(focused),
			});

			syncSidebarPauseState(tui);
			attachRawFocusListener(tui);
			startMuxWatchers();
			const syncedUiState = readSidebarUiState(undefined, getAgentDir());
			if (syncedUiState.sidebarHidden !== uiState.sidebarHidden) {
				uiState = syncedUiState;
				if (syncedUiState.sidebarHidden && sidebarDockHandle?.isFocused()) {
					sidebarDockHandle.unfocus();
				}
				sidebarDockHandle?.sync();
				syncSidebarPauseState(tui);
			}
			syncShiftMouseCapture(false, tui);
			if (inTmux()) {
				refreshLiveTmuxSnapshotAsync(true);
				checkParkedInMuxAsync();
			} else {
				consumePendingActionNotice();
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
		syncShiftMouseCapture();
		if (nextHidden && sidebarDockHandle?.isFocused()) sidebarDockHandle.unfocus();
	};

	const toggleLeftSidebarFocus = async (ctx: ExtensionContext): Promise<void> => {
		if (ctx.mode !== "tui" || !ctx.hasUI) return;
		const preTui = getActiveTui();
		const preCols = preTui?.terminal?.columns ?? 0;
		const preRows = preTui?.terminal?.rows ?? 0;
		if ((preCols > 0 && preCols < MIN_SIDEBAR_COLS) || (preRows > 0 && preRows < MIN_SIDEBAR_ROWS)) {
			return;
		}
		if (!sidebarMounted) await mountLeftSidebar(ctx);
		const tui = getActiveTui();
		const cols = tui?.terminal?.columns ?? 0;
		const rows = tui?.terminal?.rows ?? 0;
		if ((cols > 0 && cols < MIN_SIDEBAR_COLS) || (rows > 0 && rows < MIN_SIDEBAR_ROWS)) {
			return;
		}
		const persisted = readSidebarUiState(undefined, getAgentDir());
		if (uiState.sidebarHidden || persisted.sidebarHidden) {
			uiState = { sidebarHidden: false };
			try {
				writeSidebarUiState(uiState, undefined, getAgentDir());
			} catch {}
		}
		sidebarDockHandle?.sync();
		syncSidebarPauseState();
		syncShiftMouseCapture();
		if (sidebarDockHandle?.isFocused()) {
			sidebarDockHandle.unfocus();
		} else {
			if (inTmux()) {
				const snap = await readTmuxLiveHeartbeatsAsync();
				cachedPoolPanes = snap.poolPanes;
			}
			if (isShutDown || uiState.sidebarHidden) return;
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
		sidebarDockHandle?.unfocus();
		getExistingRightDock(getActiveTui())?.unfocus();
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

			const { SessionMuxPicker } = await loadSwitcherModule();
			if (isShutDown) return;

			const action = await ctx.ui.custom<SwitcherAction>(
				(tui, theme, _kb, done) => {
					const picker = new SessionMuxPicker({
						tui,
						getTheme: () => ctx.ui.theme ?? theme,
						currentPaneId: selfPane,
						currentCwd: ctx.cwd,
						currentSessionFile: currentFile,
						inTmux: tmuxActive,
						initialMode,
						initialArchivedFiles,
						webChatBridge: getGeminiWebChatBridge(),
						progressCache,
						loadLive: () => loadLiveSnapshot(ctx),
						loadSavedSessions: () => SessionManager.listAll(),
						loadArchivedFiles: () => readArchivedSessions(getAgentDir()),
						onRename: (item: CatalogSessionItem, nextName: string) => {
							if (item.kind === "opened") {
								if (!item.isCurrent && item.heartbeat.pid === 0) {
									if (!existsSync(item.sessionFile)) {
										throw new Error("Session file is not saved yet.");
									}
									const safeCwd = resolveSafeCwd(item.cwd, ctx.cwd);
									const mgr = SessionManager.open(item.sessionFile, undefined, safeCwd);
									mgr.appendSessionInfo(nextName);
									updateDormantSessionLabel(getAgentDir(), item.sessionFile, nextName);
									sidebarComp?.refresh();
									return;
								}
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
						onCloseSession: async (item, opts) => {
							const res = await closeBackgroundSession(item, !opts?.forArchive, {
								clearDraft: !opts?.forArchive,
							});
							if (!opts?.forArchive) {
								broadcastActionNotice(
									res.ok ? `Closed "${item.title}"` : `Close failed: ${res.error || "error"}`,
									res.ok ? "info" : "warning",
								);
							}
							return res;
						},
						onDeleteSession: async (item, otherSessionFiles) => {
							const res = await deleteAnySession(item, otherSessionFiles);
							broadcastActionNotice(
								res.ok ? `Deleted "${item.title}"` : `Delete failed: ${res.error || "error"}`,
								res.ok ? "info" : "warning",
							);
							return res;
						},
						onDone: (res) => done(res),
					});
					activeSwitcherPicker = picker;
					return picker;
				},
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
			activeSwitcherPicker = null;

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
				if (liveHit && liveHit.pid > 0) {
					const currentFile = ctx.sessionManager.getSessionFile();
					const isSameCurrent =
						Boolean(currentFile) &&
						normalizeSessionPath(liveHit.sessionFile) === normalizeSessionPath(currentFile ?? "");
					unarchiveSessionFile(liveHit.sessionFile);
					await activateSelectedSession(liveHit.sessionFile, liveHit.cwd, ctx);
					if (isSameCurrent) {
						pi.events?.emit?.("gemini-web:reconcile", { cid: action.cid, account: action.account });
					}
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
			activeSwitcherPicker = null;
			pickerOpen = false;
			sidebarComp?.refresh();
			maybeTriggerPendingReload();
		}
	};

	pi.on("project_trust", (event, ctx) => {
		if (ctx.hasUI && process.env.PI_MUX_READY_FILE && willPromptForProjectTrust(event.cwd, getAgentDir())) {
			signalPaneReady();
		}
		return { trusted: "undecided" };
	});

	const markUnreadIfNotViewed = (ctx: ExtensionContext, aborted: boolean, skipCleanCheck = false): boolean => {
		const paneId = process.env.TMUX_PANE;
		if (isShutDown || !inTmux() || !paneId) return false;
		if (!skipCleanCheck && !didLastTurnFinishCleanly(ctx.sessionManager, aborted)) return false;
		const settleSeq = runSeq;
		const settleUnreadSeq = unreadVisSeq;
		const settleVisSeq = ++visSeq;
		void getTmuxPaneVisibilityAsync(paneId, tmuxSocket)
			.then((vis) => {
				if (isShutDown || runSeq !== settleSeq || unreadVisSeq !== settleUnreadSeq || !ctx.isIdle()) return;
				const visIsLatest = visSeq === settleVisSeq;
				if (visIsLatest) visSeq += 1;
				if (vis) {
					if (visIsLatest && vis.parked !== parkedInMux) {
						parkedInMux = vis.parked;
						pi.events?.emit?.("mux:parked", { parked: parkedInMux });
						syncSidebarPauseState();
					}
					if (!vis.isActivelyViewed || !terminalFocused) {
						tracker.setUnreadDone(true);
						if (visIsLatest ? !vis.parked : !parkedInMux) ensureUnreadFocusTimer();
					}
				} else if (parkedInMux) {
					tracker.setUnreadDone(true);
				}
			})
			.catch(() => {
				if (isShutDown || runSeq !== settleSeq || unreadVisSeq !== settleUnreadSeq || !ctx.isIdle()) return;
				if (parkedInMux) {
					tracker.setUnreadDone(true);
				}
			})
			.finally(() => {
				if (!isShutDown) maybeTriggerPendingReload();
			});
		return true;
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
			const asyncVis = markUnreadIfNotViewed(ctx, Boolean(opts.aborted), Boolean(opts.skipCleanCheck));
			if (!asyncVis) {
				maybeTriggerPendingReload();
			}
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
					unreadVisSeq += 1;
					stopUnreadFocusTimer();
					tracker.setBusy(true);
					return;
				}
				if (latestCtx) {
					syncBusyState(latestCtx, { settled, skipCleanCheck: true });
					if (!settled) {
						maybeTriggerPendingReload();
					}
				}
			}) ?? null;
		unsubOpenWebChats?.();
		unsubOpenWebChats =
			pi.events?.on?.("session-mux:open-web-chats", (data) => {
				if (isShutDown || latestCtx?.mode !== "tui") return;
				if (data && typeof data === "object") {
					(data as { handled?: boolean }).handled = true;
				}
				void openSwitcher(latestCtx, "web-chats");
			}) ?? null;
	};

	attachGwBusyListener();

	pi.on("session_start", (event, ctx) => {
		isShutDown = false;
		currentOpHandledExit = false;
		currentOpActivatedFallback = false;
		currentOpInFlight = false;
		terminalFocused = true;
		pendingBlurSeq = 0;
		agentRunActive = !ctx.isIdle();
		agentBusy = !ctx.isIdle();
		remoteBusy = false;
		pendingReloadToken = "";
		localReloadCommandPending = false;
		const agentDir = getAgentDir();
		const guard = getReloadGuard(agentDir);
		uiState = readSidebarUiState(undefined, agentDir);
		attachGwBusyListener();
		runSeq += 1;
		visSeq += 1;
		unreadVisSeq += 1;
		stopUnreadFocusTimer();
		unsubTerminalInput?.();
		unsubTerminalInput = null;
		if (ctx.hasUI && typeof ctx.ui.onTerminalInput === "function") {
			unsubTerminalInput = ctx.ui.onTerminalInput((data) => {
				if (data === "\x1b[O" || data === "\x1b[I") {
					handleRawFocusData(data);
					return undefined;
				}
				if (isKeyRelease(data)) return undefined;
				if (data.startsWith("\x1b[")) {
					const csi = data.slice(2);
					if (
						/^6;\d+;\d+t$/.test(csi) ||
						/^<(?:32|33|34|35|64|65);\d+;\d+[Mm]$/.test(csi) ||
						/^<\d+;\d+;\d+m$/.test(csi)
					) {
						return undefined;
					}
				}
				terminalFocused = true;
				pendingBlurSeq = 0;
				if (tracker.isUnreadDone) {
					clearUnreadDone();
				}
				scheduleDraftSave(ctx);
				return undefined;
			});
		}
		latestCtx = ctx;
		lastPersistedDraft = null;
		if (ctx.hasUI) {
			const existingDraft = typeof ctx.ui.getEditorText === "function" ? ctx.ui.getEditorText() : "";
			let activeDraft = existingDraft;
			if (existingDraft.length === 0 && typeof ctx.ui.setEditorText === "function") {
				const restored = consumeRestoredEditorDraft({
					agentDir,
					paneId: process.env.TMUX_PANE,
					sessionFile: ctx.sessionManager.getSessionFile(),
					cwd: ctx.cwd,
				});
				if (restored) {
					ctx.ui.setEditorText(restored);
					activeDraft = restored;
				}
			}
			lastPersistedDraft = {
				paneId: process.env.TMUX_PANE ?? "",
				sessionFile: ctx.sessionManager.getSessionFile() ?? "",
				text: activeDraft,
			};
		}
		homePromptApproved = hasUserMessages(ctx.sessionManager);
		syncHomeStatus(ctx);
		signalPaneReady();
		const restoreUnread = event?.reason === "reload" && guard.preservedUnreadDone;
		if (event?.reason === "reload") {
			guard.preservedUnreadDone = false;
		}
		syncHeartbeat(ctx, agentBusy || remoteBusy, restoreUnread && !(agentBusy || remoteBusy));
		if (inTmux()) {
			if (
				!tmuxSocket &&
				!liveHooksEnsured &&
				agentDir === resolveDefaultAgentDir({}) &&
				getTmuxWorkspaceStatus({ agentDir }).tmuxConfInstalled
			) {
				liveHooksEnsured = true;
				const hookTimer = setTimeout(() => {
					if (isShutDown) return;
					try {
						installLiveTmuxHooks({ agentDir, tmuxSocket });
					} catch {}
				}, 0);
				hookTimer.unref?.();
			}
			scheduleWorkspaceSaveIfTmux();
			ensureWorkspaceSaveInterval();
		}
		if (ctx.mode === "tui" || ctx.hasUI) {
			startMuxWatchers();
			checkDiskReloadSeq();
		}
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
		agentRunActive = true;
		agentBusy = true;
		runSeq += 1;
		visSeq += 1;
		unreadVisSeq += 1;
		stopUnreadFocusTimer();
		if (parkedInMux) {
			parkedInMux = false;
			pi.events?.emit?.("mux:parked", { parked: false });
			syncSidebarPauseState();
		}
		tracker.setBusy(true);
	});

	pi.on("turn_start", () => {
		agentRunActive = true;
		agentBusy = true;
		runSeq += 1;
		visSeq += 1;
		unreadVisSeq += 1;
		stopUnreadFocusTimer();
		tracker.setBusy(true);
	});

	pi.on("agent_end", (_event, ctx) => {
		agentBusy = false;
		latestCtx = ctx;
		syncBusyState(ctx);
	});

	pi.on("agent_settled", (event, ctx) => {
		agentRunActive = false;
		agentBusy = false;
		latestCtx = ctx;
		const aborted = Boolean((event as { aborted?: unknown } | undefined)?.aborted);
		syncBusyState(ctx, { settled: true, aborted });
		scheduleWorkspaceSaveIfTmux();
	});

	pi.on("session_compact", () => {
		maybeTriggerPendingReload();
	});

	pi.on("session_compact_failed", () => {
		maybeTriggerPendingReload();
	});

	pi.on("message_end", (_event, ctx) => {
		tracker.setLabel(computeSessionLabel(ctx.sessionManager));
		scheduleWorkspaceSaveIfTmux();
	});

	pi.on("session_info_changed", (_event, ctx) => {
		tracker.setLabel(computeSessionLabel(ctx.sessionManager));
		scheduleWorkspaceSaveIfTmux();
	});

	pi.on("session_shutdown", (event, ctx) => {
		stopDraftSaveTimer();
		if (workspaceSaveDirty) {
			flushWorkspaceSaveNow();
		}
		stopWorkspaceSaveInterval();
		if (!currentOpHandledExit) {
			persistCurrentDraftNow(ctx ?? latestCtx, { shutdownSafe: event?.reason !== "reload" });
		}
		lastPersistedDraft = null;
		if (event?.reason === "reload") {
			const agentDir = getAgentDir();
			const guard = getReloadGuard(agentDir);
			guard.preservedUnreadDone = tracker.isUnreadDone;
			if (guard.suppressNextShutdownBroadcast) {
				guard.suppressNextShutdownBroadcast = false;
			} else {
				try {
					guard.lastSeenToken = writeReloadSeq(agentDir);
				} catch {}
			}
		}
		isShutDown = true;
		agentRunActive = false;
		agentBusy = false;
		remoteBusy = false;
		pendingReloadToken = "";
		localReloadCommandPending = false;
		runSeq += 1;
		visSeq += 1;
		unreadVisSeq += 1;
		activeVisProbeId += 1;
		visCheckInFlight = false;
		visCheckQueued = false;
		stopUnreadFocusTimer();
		unsubGwBusy?.();
		unsubGwBusy = null;
		unsubOpenWebChats?.();
		unsubOpenWebChats = null;
		unsubTerminalInput?.();
		unsubTerminalInput = null;
		unsubRawFocus?.();
		unsubRawFocus = null;
		pendingBlurSeq = 0;
		pendingTmuxRefresh = false;
		pendingTmuxRefreshForce = false;
		activeSwitcherPicker?.cancel();
		activeSwitcherPicker = null;
		activeSpawnController?.abort();
		activeSpawnController = null;
		newSessionInFlight = false;
		currentShortcutOpInFlight = false;
		const termTui = shiftCaptureTui ?? ownedTui ?? getActiveTui();
		const wasShiftCaptureEnabled = shiftCaptureEnabled;
		const wasParkedInMux = parkedInMux;
		const resetShiftSeq = formatShiftSeq;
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
		shiftCaptureTui = null;
		shiftCaptureEnabled = false;
		sidebarMounted = false;

		const handledByOp = currentOpHandledExit;
		currentOpHandledExit = false;
		let quitSwappedFallback = false;
		if (event?.reason === "quit" && !handledByOp) {
			const curFile = ctx?.sessionManager?.getSessionFile?.();
			const sessionUntouched = isSessionUntouchedForWorktreeCleanup(ctx?.sessionManager, curFile || undefined);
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

			let spawnedDetached = false;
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
									swapSeqPath: join(muxRuntimePaths(getAgentDir()).root, "swap-seq"),
									tmuxSocket,
									op: "close",
									sessionFile: isArchived ? undefined : curFile || undefined,
									cwd: ctx?.cwd,
									heartbeatsDir: getHeartbeatsDir(),
									sessionUntouched: isArchived ? false : sessionUntouched,
									signalOldPid: false,
								});
								spawnedDetached = true;
								quitSwappedFallback = true;
								break;
							} catch {}
						}
					}
				}
			}
			if (!spawnedDetached && !isArchived && sessionUntouched && ctx?.cwd) {
				const otherCwds = listActiveHeartbeats({ dir: getHeartbeatsDir() })
					.filter((hb) => hb.paneId !== selfPane)
					.map((hb) => hb.cwd);
				tryCleanupUntouchedAutoWorktree(ctx.cwd, otherCwds);
			}
		}
		const swappedToAnotherPi = (handledByOp && currentOpActivatedFallback) || quitSwappedFallback;
		currentOpActivatedFallback = false;
		if (
			wasShiftCaptureEnabled &&
			!wasParkedInMux &&
			event?.reason !== "reload" &&
			!swappedToAnotherPi &&
			resetShiftSeq
		) {
			try {
				termTui?.terminal?.write?.(resetShiftSeq(false, inTmux()));
			} catch {}
		}
	});

	pi.on("input", async (event, ctx) => {
		if (event.source === "interactive") {
			pendingBlurSeq = 0;
			if (tracker.isUnreadDone) {
				clearUnreadDone();
			}
		}
		checkParkedInMuxAsync();
		if (event.source !== "interactive") return { action: "continue" };
		if (homePromptApproved || !ctx.hasUI || ctx.mode !== "tui") {
			clearDraftOnInteractiveSubmit(ctx);
			return { action: "continue" };
		}
		if (!isHomeDir(ctx.cwd)) {
			clearDraftOnInteractiveSubmit(ctx);
			return { action: "continue" };
		}
		const trimmed = event.text.trimStart();
		if (!trimmed || trimmed.startsWith("/") || trimmed.startsWith("!")) {
			clearDraftOnInteractiveSubmit(ctx);
			return { action: "continue" };
		}
		if (hasUserMessages(ctx.sessionManager)) {
			homePromptApproved = true;
			clearDraftOnInteractiveSubmit(ctx);
			return { action: "continue" };
		}

		const PICK_FOLDER = "Pick a project folder";
		const OPEN_SWITCHER = "Open session switcher";
		const CONTINUE_HOME = "Continue in ~ for this session";
		const choice = await ctx.ui.select("Working directory is ~ (no project rules or memory will load)", [
			PICK_FOLDER,
			OPEN_SWITCHER,
			CONTINUE_HOME,
		]);
		if (choice === CONTINUE_HOME) {
			homePromptApproved = true;
			clearDraftOnInteractiveSubmit(ctx);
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
		lastPersistedDraft = null;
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
			blurSessionUi();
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
			blurSessionUi();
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
			removeDormantSession(getAgentDir(), target);
			scheduleWorkspaceSaveIfTmux();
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
		blurSessionUi();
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
			if (target === "--reload-local") {
				localReloadCommandPending = false;
				if (!canExecuteReloadNow(ctx)) {
					return;
				}
				const agentDir = getAgentDir();
				const guard = getReloadGuard(agentDir);
				const tokenToApply = readReloadSeq(agentDir) || pendingReloadToken;
				if (!tokenToApply || tokenToApply === guard.lastSeenToken) {
					pendingReloadToken = "";
					return;
				}
				const prevLastSeen = guard.lastSeenToken;
				pendingReloadToken = "";
				guard.lastSeenToken = tokenToApply;
				guard.suppressNextShutdownBroadcast = true;
				try {
					await ctx.reload();
				} finally {
					if (!isShutDown) {
						guard.suppressNextShutdownBroadcast = false;
						guard.lastSeenToken = prevLastSeen;
						pendingReloadToken = tokenToApply;
					}
				}
				return;
			}
			if (target === "--apply-pending") {
				const pending = pendingOutsideTmuxOp;
				pendingOutsideTmuxOp = null;
				if (pending) {
					await applyOutsideTmuxCleanup(pending.op, pending.targetFile, pending.cid, pending.title, ctx);
				}
				return;
			}
			if (target === "workspace" || target.startsWith("workspace ")) {
				const sub = target.slice("workspace".length).trim().toLowerCase() || "status";
				const agentDir = getAgentDir();
				const piLaunch = resolvePiLaunch();
				if (sub === "setup") {
					const confRes = installTmuxConfBlock({ agentDir, tmuxSocket });
					const hookRes = installLiveTmuxHooks({ agentDir, tmuxSocket });
					const saveRes = saveTmuxWorkspaceSnapshot({ agentDir, tmuxSocket, force: true, piLaunch });
					ctx.ui.notify(
						`Workspace configured (${confRes.path}${confRes.updated ? " updated" : ""}; hooks: ${hookRes.installed ? "ok" : (hookRes.reason ?? "skipped")}; snapshot: ${saveRes.saved ? "saved" : (saveRes.reason ?? "skipped")}).`,
						"info",
					);
					return;
				}
				if (sub === "save") {
					const saveRes = saveTmuxWorkspaceSnapshot({ agentDir, tmuxSocket, force: true, piLaunch });
					ctx.ui.notify(
						saveRes.saved
							? `Saved tmux workspace (${saveRes.snapshot?.sessions.length ?? 0} sessions).`
							: `Workspace save skipped (${saveRes.reason ?? "unknown"}).`,
						saveRes.saved ? "info" : "warning",
					);
					return;
				}
				if (sub === "restore") {
					const res = restoreTmuxWorkspaceSnapshot({ agentDir, tmuxSocket, piLaunch });
					ctx.ui.notify(
						res.restored
							? `Restored workspace (${res.sessionsRestored ?? 0} sessions, ${res.windowsRestored ?? 0} windows, ${res.panesRestored ?? 0} panes, ${res.dormantCount ?? 0} dormant).`
							: `Workspace restore skipped (${res.reason ?? "unknown"}).`,
						res.restored ? "info" : "warning",
					);
					return;
				}
				if (sub === "clear") {
					clearTmuxWorkspaceSnapshot(agentDir);
					ctx.ui.notify("Cleared saved tmux workspace snapshot.", "info");
					return;
				}
				if (sub === "status") {
					const status = getTmuxWorkspaceStatus({ agentDir });
					ctx.ui.notify(
						`tmux.conf: ${status.tmuxConfInstalled ? "installed" : "not installed"} | snapshot: ${status.hasSnapshot ? `${status.sessionCount}s/${status.windowCount}w/${status.paneCount}p/${status.parkedCount} parked` : "none"} | dormant: ${status.dormantCount}`,
						"info",
					);
					return;
				}
				ctx.ui.notify("Usage: /sessions workspace [setup|save|restore|clear|status]", "warning");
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

	pi.registerShortcut(newSessionKey as KeyId, {
		description: "Start a new chat from clean default branch",
		handler: async (ctx) => {
			if (isShutDown || newSessionInFlight || activeSpawnController) return;
			newSessionInFlight = true;
			let createdAutoWtCwd: string | null = null;
			try {
				const rawBaseCwd = resolveNewSessionCwd(ctx);
				const resolved = await resolveCleanMainNewSessionCwd(rawBaseCwd, ctx);
				if (!resolved) return;
				if (resolved.createdAutoWorktree) {
					createdAutoWtCwd = resolved.cwd;
				}
				const launched = await createNewSessionInDir(resolved.cwd, ctx);
				if (!launched && createdAutoWtCwd) {
					tryCleanupUntouchedAutoWorktree(createdAutoWtCwd, [ctx.cwd]);
				}
			} catch (err) {
				if (createdAutoWtCwd) {
					tryCleanupUntouchedAutoWorktree(createdAutoWtCwd, [ctx.cwd]);
				}
				ctx.ui.notify(`New session failed: ${err instanceof Error ? err.message : String(err)}`, "error");
			} finally {
				newSessionInFlight = false;
				maybeTriggerPendingReload();
			}
		},
	});

	pi.registerShortcut(closeSessionKey as KeyId, {
		description: "Close current session (keeps history)",
		handler: (ctx) => triggerCurrentSessionShortcut("close", ctx),
	});

	pi.registerShortcut(deleteSessionKey as KeyId, {
		description: "Permanently delete current session and conversation",
		handler: (ctx) => triggerCurrentSessionShortcut("delete", ctx),
	});

	pi.registerShortcut(nextSessionKey as KeyId, {
		description: "Switch to next opened session",
		handler: (ctx) => cycleOpenedSession(ctx, 1),
	});

	pi.registerShortcut(prevSessionKey as KeyId, {
		description: "Switch to previous opened session",
		handler: (ctx) => cycleOpenedSession(ctx, -1),
	});

	if (toggleKey) {
		pi.registerShortcut(toggleKey as KeyId, {
			description: "Toggle opened-sessions left sidebar",
			handler: (ctx) => toggleLeftSidebar(ctx),
		});
	}

	pi.registerShortcut(focusKey as KeyId, {
		description: "Focus or unfocus opened-sessions left sidebar",
		handler: (ctx) => toggleLeftSidebarFocus(ctx),
	});
}
