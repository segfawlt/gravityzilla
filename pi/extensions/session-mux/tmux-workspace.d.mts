export interface DormantSessionEntry {
	sessionFile: string;
	cwd: string;
	label?: string;
	parentSessionFile?: string;
	unreadDone?: boolean;
}

export interface PiLaunchSpec {
	command: string;
	args: string[];
}

export interface WorkspacePaneSnapshot {
	index: number;
	kind: "pi" | "shell";
	cwd: string;
	oldPaneId: string;
	sessionFile: string | null;
	label?: string;
	parentSessionFile?: string;
	unreadDone?: boolean;
}

export interface WorkspaceWindowSnapshot {
	index: number;
	name: string;
	automaticRename: boolean;
	active: boolean;
	activePaneIndex: number;
	width: number;
	height: number;
	layout: string;
	panes: WorkspacePaneSnapshot[];
}

export interface WorkspaceSessionSnapshot {
	name: string;
	activeWindowIndex: number;
	windows: WorkspaceWindowSnapshot[];
}

export interface TmuxWorkspaceSnapshot {
	version: 1;
	savedAt: number;
	activeSessionName: string;
	piLaunch: PiLaunchSpec;
	safeEnv: Record<string, string>;
	sessions: WorkspaceSessionSnapshot[];
	parkedSessions: DormantSessionEntry[];
}

export interface SaveWorkspaceOptions {
	agentDir?: string;
	tmuxSocket?: string;
	force?: boolean;
	piLaunch?: PiLaunchSpec;
}

export interface ScheduleWorkspaceSaveOptions {
	agentDir?: string;
	tmuxSocket?: string;
	debounceMs?: number;
	piLaunch?: PiLaunchSpec;
}

export interface RestoreWorkspaceOptions {
	agentDir?: string;
	tmuxSocket?: string;
	runnerPath?: string;
	piLaunch?: PiLaunchSpec;
	allowCustomSocket?: boolean;
	replaceBootSession?: boolean;
}

export interface TmuxConfOptions {
	homeDir?: string;
	nodeExec?: string;
	scriptPath?: string;
	agentDir?: string;
	tmuxSocket?: string;
	allowCustomSocket?: boolean;
}

export interface TmuxWorkspaceStatus {
	tmuxConfPath: string;
	tmuxConfInstalled: boolean;
	workspacePath: string;
	hasSnapshot: boolean;
	savedAt: number | null;
	sessionCount: number;
	windowCount: number;
	paneCount: number;
	parkedCount: number;
	dormantCount: number;
	sessions: Array<{ name: string; windows: number; panes: number }>;
}

export declare const TMUX_CONF_START_MARKER: string;
export declare const TMUX_CONF_END_MARKER: string;
export declare const WORKSPACE_FILENAME: "workspace.json";
export declare const DORMANT_SESSIONS_FILENAME: "dormant-sessions.json";
export declare const WORKSPACE_HOOK_EVENTS: readonly string[];

export declare function sanitizePaneId(paneId: string): string;
export declare function readDormantSessions(agentDir?: string): DormantSessionEntry[];
export declare function writeDormantSessions(agentDir: string | undefined, entries: DormantSessionEntry[]): void;
export declare function updateDormantSessionLabel(
	agentDir: string | undefined,
	sessionFile: string,
	label: string | undefined,
): void;
export declare function removeDormantSession(agentDir: string | undefined, sessionFile: string): void;
export declare function removeSessionFromWorkspaceSnapshot(agentDir: string | undefined, sessionFile: string): void;
export declare function readTmuxWorkspaceSnapshot(agentDir?: string): TmuxWorkspaceSnapshot | null;
export declare function saveTmuxWorkspaceSnapshot(opts?: SaveWorkspaceOptions): {
	saved: boolean;
	reason?: string;
	snapshot?: TmuxWorkspaceSnapshot;
};
export declare function isValidTmuxSocket(tmuxSocket?: string): boolean;
export declare function tmuxDoubleQuote(str: string, escapeHash?: boolean): string;
export declare function scheduleTmuxWorkspaceSave(opts?: ScheduleWorkspaceSaveOptions): {
	scheduled: boolean;
	reason?: string;
};
export declare function restoreTmuxWorkspaceSnapshot(opts?: RestoreWorkspaceOptions): {
	restored: boolean;
	reason?: string;
	sessionsRestored?: number;
	windowsRestored?: number;
	panesRestored?: number;
	dormantCount?: number;
};
export declare function clearTmuxWorkspaceSnapshot(agentDir?: string): void;
export declare function resolveTmuxConfPath(homeDir?: string): string;
export declare function installTmuxConfBlock(opts?: TmuxConfOptions): { path: string; updated: boolean };
export declare function uninstallTmuxConfBlock(opts?: { homeDir?: string }): { path: string; removed: boolean };
export declare function installLiveTmuxHooks(opts?: TmuxConfOptions): { installed: boolean; reason?: string };
export declare function getTmuxWorkspaceStatus(opts?: { agentDir?: string; homeDir?: string }): TmuxWorkspaceStatus;
