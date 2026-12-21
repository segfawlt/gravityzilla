export declare const AUTO_WORKTREE_MARKER: "pi-mux-auto-worktree";

export interface GitCheckoutInfo {
	worktreeRoot: string;
	gitDir: string;
	commonDir: string;
	primaryRoot: string;
	isLinkedWorktree: boolean;
	worktreeName: string | null;
	branch: string | null;
	primaryBranch: string | null;
	defaultBranch: string;
	hasDefaultBranchRef: boolean;
}

export declare function canonicalizePath(targetPath: string): string;
export declare function inspectGitCheckout(dirPath: string): GitCheckoutInfo | null;
export declare function resolvePrimaryCheckoutCwd(cwd: string): string;
export declare function createAutoWorktreeFromDefaultBranch(
	primaryRoot: string,
	defaultBranch?: string,
): Promise<{ worktreePath: string; branchName: string }>;
export declare function tryCleanupUntouchedAutoWorktree(
	cwd: string | undefined,
	activeCwds?: Iterable<string>,
): boolean;
