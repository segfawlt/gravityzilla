export {
	AUTO_WORKTREE_MARKER,
	canonicalizePath,
	createAutoWorktreeFromDefaultBranch,
	type GitCheckoutInfo,
	inspectGitCheckout,
	resolvePrimaryCheckoutCwd,
	tryCleanupUntouchedAutoWorktree,
	// biome-ignore lint/correctness/useImportExtensions: Biome misresolves sibling .d.mts as .mjs.mts
} from "./worktree-core.mjs";
