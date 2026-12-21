import { execFile, execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import {
	existsSync,
	mkdirSync,
	readdirSync,
	readFileSync,
	realpathSync,
	rmdirSync,
	statSync,
	writeFileSync,
} from "node:fs";
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);

export const AUTO_WORKTREE_MARKER = "pi-mux-auto-worktree";

function isDirectory(dirPath) {
	if (!dirPath) return false;
	try {
		return statSync(dirPath).isDirectory();
	} catch {
		return false;
	}
}

/**
 * Resolve `targetPath` via `realpathSync` on its deepest existing ancestor,
 * re-appending any non-existent trailing path segments.
 */
export function canonicalizePath(targetPath) {
	const abs = resolve(targetPath);
	const tail = [];
	let cur = abs;
	while (!existsSync(cur)) {
		const parent = dirname(cur);
		if (parent === cur) return abs;
		tail.unshift(basename(cur));
		cur = parent;
	}
	let realBase = cur;
	try {
		realBase = realpathSync(cur);
	} catch {}
	return tail.length > 0 ? join(realBase, ...tail) : realBase;
}

function readTrimmedFile(filePath) {
	try {
		return readFileSync(filePath, "utf8").trim();
	} catch {
		return null;
	}
}

function readBranchFromRefLine(raw) {
	if (!raw) return null;
	const ref = raw.startsWith("ref:") ? raw.slice("ref:".length).trim() : raw.trim();
	if (!ref.startsWith("refs/heads/")) return null;
	const branch = ref.slice("refs/heads/".length).trim();
	return branch || null;
}

function readHeadBranch(gitDir) {
	const headBranch = readBranchFromRefLine(readTrimmedFile(join(gitDir, "HEAD")));
	if (headBranch) return headBranch;

	const rebaseMerge = readBranchFromRefLine(readTrimmedFile(join(gitDir, "rebase-merge", "head-name")));
	if (rebaseMerge) return rebaseMerge;

	return readBranchFromRefLine(readTrimmedFile(join(gitDir, "rebase-apply", "head-name")));
}

function readPackedRefs(commonDir) {
	const refs = new Set();
	const packedPath = join(commonDir, "packed-refs");
	if (!existsSync(packedPath)) return refs;
	try {
		const raw = readFileSync(packedPath, "utf8");
		for (const line of raw.split("\n")) {
			const trimmed = line.trim();
			if (!trimmed || trimmed.startsWith("#") || trimmed.startsWith("^")) continue;
			const spaceIdx = trimmed.indexOf(" ");
			if (spaceIdx > 0) {
				refs.add(trimmed.slice(spaceIdx + 1).trim());
			}
		}
	} catch {}
	return refs;
}

function readPackedSymref(commonDir, refName) {
	const packedPath = join(commonDir, "packed-refs");
	if (!existsSync(packedPath)) return null;
	try {
		const raw = readFileSync(packedPath, "utf8");
		for (const line of raw.split("\n")) {
			const trimmed = line.trim();
			if (!trimmed.startsWith("ref:")) continue;
			const match = /^ref:\s*(\S+)\s+(\S+)$/.exec(trimmed);
			if (match?.[2] === refName && match[1]) {
				return match[1];
			}
		}
	} catch {}
	return null;
}

function hasRef(commonDir, refName, packedRefs) {
	if (existsSync(join(commonDir, refName))) return true;
	return (packedRefs ?? readPackedRefs(commonDir)).has(refName);
}

function resolveOriginHeadBranch(commonDir) {
	const raw = readTrimmedFile(join(commonDir, "refs", "remotes", "origin", "HEAD"));
	const target = raw?.startsWith("ref:")
		? raw.slice("ref:".length).trim()
		: readPackedSymref(commonDir, "refs/remotes/origin/HEAD");
	if (!target?.startsWith("refs/remotes/origin/")) return null;
	const branch = target.slice("refs/remotes/origin/".length).trim();
	return branch || null;
}

function resolveDefaultBranchInfo(commonDir) {
	const packedRefs = readPackedRefs(commonDir);
	const originBranch = resolveOriginHeadBranch(commonDir);
	if (
		originBranch &&
		(hasRef(commonDir, `refs/heads/${originBranch}`, packedRefs) ||
			hasRef(commonDir, `refs/remotes/origin/${originBranch}`, packedRefs))
	) {
		return { defaultBranch: originBranch, hasDefaultBranchRef: true };
	}

	for (const candidate of ["main", "master"]) {
		if (
			hasRef(commonDir, `refs/heads/${candidate}`, packedRefs) ||
			hasRef(commonDir, `refs/remotes/origin/${candidate}`, packedRefs)
		) {
			return { defaultBranch: candidate, hasDefaultBranchRef: true };
		}
	}

	return { defaultBranch: "main", hasDefaultBranchRef: false };
}

/**
 * Inspect Git checkout and linked-worktree metadata purely via `node:fs` (zero subprocesses).
 * Returns `null` if `dirPath` does not exist or is not inside a valid Git checkout.
 */
export function inspectGitCheckout(dirPath) {
	if (!dirPath || !existsSync(dirPath)) return null;

	let startDir;
	try {
		const resolved = canonicalizePath(dirPath);
		const st = statSync(resolved);
		startDir = st.isFile() ? dirname(resolved) : resolved;
	} catch {
		return null;
	}

	let cur = startDir;
	while (true) {
		const dotGit = join(cur, ".git");
		if (existsSync(dotGit)) {
			let st;
			try {
				st = statSync(dotGit);
			} catch {
				return null;
			}

			let gitDir;
			let commonDir;
			let isLinkedWorktree = false;
			let primaryRoot = cur;
			let worktreeName = null;

			if (st.isDirectory()) {
				gitDir = dotGit;
				commonDir = dotGit;
			} else if (st.isFile()) {
				let dotGitRaw;
				try {
					dotGitRaw = readFileSync(dotGit, "utf8");
				} catch {
					return null;
				}
				const match = /^gitdir:\s*(.+)$/m.exec(dotGitRaw);
				if (!match?.[1]) return null;
				gitDir = canonicalizePath(resolve(cur, match[1].trim()));
				if (!isDirectory(gitDir)) return null;

				const commondirRaw = readTrimmedFile(join(gitDir, "commondir"));
				commonDir = commondirRaw ? canonicalizePath(resolve(gitDir, commondirRaw)) : gitDir;

				const normGitDir = gitDir.replaceAll("\\", "/");
				const hasBacklinkFile = existsSync(join(gitDir, "gitdir"));
				const hasWorktreeBacklink = hasBacklinkFile || /\/worktrees\/[^/]+$/.test(normGitDir);
				const isSubmodule =
					normGitDir.includes("/.git/modules/") || (normGitDir.includes("/modules/") && !hasBacklinkFile);
				const isLinked = !isSubmodule && commonDir !== gitDir && hasWorktreeBacklink;
				const commonParent = dirname(commonDir);
				if (
					isLinked &&
					basename(commonDir) === ".git" &&
					isDirectory(commonParent) &&
					isDirectory(join(commonParent, ".git"))
				) {
					primaryRoot = commonParent;
					isLinkedWorktree = true;
					worktreeName = basename(cur);
				}
			} else {
				return null;
			}

			const branch = readHeadBranch(gitDir);
			const primaryBranch = gitDir === commonDir ? branch : readHeadBranch(commonDir);
			const { defaultBranch, hasDefaultBranchRef } = resolveDefaultBranchInfo(commonDir);

			return {
				worktreeRoot: cur,
				gitDir,
				commonDir,
				primaryRoot,
				isLinkedWorktree,
				worktreeName,
				branch,
				primaryBranch,
				defaultBranch,
				hasDefaultBranchRef,
			};
		}

		const parent = dirname(cur);
		if (parent === cur) return null;
		cur = parent;
	}
}

/**
 * Resolve a linked Git worktree path back to its primary repository checkout.
 * Preserves relative subdirectories when the same subdirectory exists in the primary checkout.
 */
export function resolvePrimaryCheckoutCwd(cwd) {
	const info = inspectGitCheckout(cwd);
	if (!info?.isLinkedWorktree || info.primaryRoot === info.worktreeRoot) {
		return cwd;
	}
	const rel = relative(info.worktreeRoot, canonicalizePath(cwd));
	if (rel && !rel.startsWith("..") && !isAbsolute(rel)) {
		const mapped = join(info.primaryRoot, rel);
		if (isDirectory(mapped)) return mapped;
	}
	return info.primaryRoot;
}

async function ensureWorktreesExcluded(primaryRoot, commonDir) {
	try {
		await execFileAsync("git", ["-C", primaryRoot, "check-ignore", "-q", ".worktrees"], { timeout: 5_000 });
		return;
	} catch {}

	const infoDir = join(commonDir, "info");
	mkdirSync(infoDir, { recursive: true });
	const excludePath = join(infoDir, "exclude");
	const existing = existsSync(excludePath) ? readFileSync(excludePath, "utf8") : "";
	const alreadyListed = existing.split("\n").some((line) => {
		const trimmed = line.trim();
		return (
			trimmed === ".worktrees" ||
			trimmed === ".worktrees/" ||
			trimmed === "/.worktrees" ||
			trimmed === "/.worktrees/"
		);
	});
	if (alreadyListed) return;

	const prefix = existing.length > 0 && !existing.endsWith("\n") ? "\n" : "";
	writeFileSync(excludePath, `${existing}${prefix}.worktrees/\n`, "utf8");
}

/**
 * Create an isolated auto-managed worktree under `<primaryRoot>/.worktrees/chat-<hex>`
 * on branch `wt/chat-<hex>` off the repository's default branch.
 */
export async function createAutoWorktreeFromDefaultBranch(primaryRoot, defaultBranch) {
	const info = inspectGitCheckout(primaryRoot);
	if (!info?.hasDefaultBranchRef) {
		throw new Error("Repository does not have a default branch commit to branch from.");
	}

	const targetDefault = defaultBranch || info.defaultBranch;
	const packedRefs = readPackedRefs(info.commonDir);
	const localRef = `refs/heads/${targetDefault}`;
	const remoteRef = `refs/remotes/origin/${targetDefault}`;
	const baseRef = hasRef(info.commonDir, localRef, packedRefs)
		? localRef
		: hasRef(info.commonDir, remoteRef, packedRefs)
			? remoteRef
			: "";
	if (!baseRef) {
		throw new Error(`Default branch ref "${targetDefault}" was not found.`);
	}

	const wtRoot = join(info.primaryRoot, ".worktrees");
	mkdirSync(wtRoot, { recursive: true });
	await ensureWorktreesExcluded(info.primaryRoot, info.commonDir);

	let slug = "";
	let branchName = "";
	let worktreePath = "";
	for (let attempt = 0; attempt < 8; attempt++) {
		const candidate = `chat-${randomBytes(3).toString("hex")}`;
		const candidatePath = join(wtRoot, candidate);
		const candidateBranch = `wt/${candidate}`;
		if (!existsSync(candidatePath) && !hasRef(info.commonDir, `refs/heads/${candidateBranch}`, packedRefs)) {
			slug = candidate;
			branchName = candidateBranch;
			worktreePath = candidatePath;
			break;
		}
	}
	if (!slug || !worktreePath || !branchName) {
		throw new Error("Could not allocate a unique worktree name.");
	}

	await execFileAsync("git", ["-C", info.primaryRoot, "worktree", "add", "-b", branchName, worktreePath, baseRef], {
		timeout: 15_000,
	});
	const { stdout } = await execFileAsync("git", ["-C", worktreePath, "rev-parse", "HEAD"], { timeout: 5_000 });
	const baseSha = stdout.trim();
	const created = inspectGitCheckout(worktreePath);
	if (!created || !baseSha) {
		throw new Error("Created worktree could not be verified.");
	}

	const marker = {
		version: 1,
		branch: branchName,
		baseSha,
		primaryRoot: info.primaryRoot,
		createdAt: Date.now(),
	};
	writeFileSync(join(created.gitDir, AUTO_WORKTREE_MARKER), `${JSON.stringify(marker)}\n`, {
		encoding: "utf8",
		mode: 0o600,
	});

	return { worktreePath, branchName };
}

/**
 * Safely remove an untouched auto-created worktree and its `wt/*` branch.
 * Never removes user-created worktrees, occupied worktrees, dirty trees, switched branches, or commits.
 */
export function tryCleanupUntouchedAutoWorktree(cwd, activeCwds = []) {
	try {
		if (!cwd || !existsSync(cwd)) return false;
		const info = inspectGitCheckout(cwd);
		if (!info?.isLinkedWorktree) return false;

		const markerPath = join(info.gitDir, AUTO_WORKTREE_MARKER);
		if (!existsSync(markerPath)) return false;

		const marker = JSON.parse(readFileSync(markerPath, "utf8"));
		if (typeof marker?.baseSha !== "string" || !marker.baseSha.trim()) return false;
		if (typeof marker?.branch !== "string" || !marker.branch.startsWith("wt/")) return false;
		if (info.branch !== marker.branch) return false;
		const baseSha = marker.baseSha.trim();

		const wtReal = canonicalizePath(info.worktreeRoot);
		const wtPrefix = wtReal.endsWith(sep) ? wtReal : `${wtReal}${sep}`;
		for (const active of activeCwds) {
			if (!active) continue;
			const actReal = canonicalizePath(active);
			if (actReal === wtReal || actReal.startsWith(wtPrefix)) {
				return false;
			}
		}

		const statusOut = execFileSync(
			"git",
			["-C", info.worktreeRoot, "status", "--porcelain", "--untracked-files=all"],
			{
				encoding: "utf8",
				stdio: ["ignore", "pipe", "ignore"],
				timeout: 5_000,
			},
		);
		if (statusOut.trim() !== "") return false;

		const headOut = execFileSync("git", ["-C", info.worktreeRoot, "rev-parse", "HEAD"], {
			encoding: "utf8",
			stdio: ["ignore", "pipe", "ignore"],
			timeout: 5_000,
		});
		if (headOut.trim() !== baseSha) return false;

		execFileSync("git", ["-C", info.primaryRoot, "worktree", "remove", info.worktreeRoot], {
			stdio: ["ignore", "ignore", "ignore"],
			timeout: 10_000,
		});

		try {
			execFileSync("git", ["-C", info.primaryRoot, "branch", "-d", marker.branch], {
				stdio: ["ignore", "ignore", "ignore"],
				timeout: 5_000,
			});
		} catch {}

		const expectedWtDir = canonicalizePath(join(info.primaryRoot, ".worktrees"));
		const parentDir = canonicalizePath(dirname(info.worktreeRoot));
		if (parentDir === expectedWtDir) {
			try {
				if (readdirSync(parentDir).length === 0) {
					rmdirSync(parentDir);
				}
			} catch {}
		}

		return true;
	} catch {
		return false;
	}
}
