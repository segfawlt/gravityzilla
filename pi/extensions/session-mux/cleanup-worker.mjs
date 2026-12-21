import { execFile, execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import {
	closeSync,
	copyFileSync,
	existsSync,
	mkdirSync,
	openSync,
	readdirSync,
	readFileSync,
	readSync,
	realpathSync,
	renameSync,
	statSync,
	unlinkSync,
	writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { promisify } from "node:util";

// biome-ignore lint/correctness/useImportExtensions: Biome misresolves sibling .d.mts as .mjs.mts
import { tryCleanupUntouchedAutoWorktree } from "./worktree-core.mjs";

const execFileAsync = promisify(execFile);
const AGY_UUID_CID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const TAIL_BYTES = 262_144;
const MAX_EMPTY_SESSION_BYTES = 65_536;
const EMPTY_SESSION_SETUP_TYPES = new Set(["model_change", "thinking_level_change"]);

function isEmptyUnnamedSessionFile(filePath) {
	if (!filePath || !existsSync(filePath)) return false;
	try {
		const st = statSync(filePath);
		if (!st.isFile() || st.size === 0 || st.size > MAX_EMPTY_SESSION_BYTES) return false;
		const raw = readFileSync(filePath, "utf8");
		const lines = raw
			.split("\n")
			.map((line) => line.trim())
			.filter(Boolean);
		if (lines.length === 0) return false;
		for (let i = 0; i < lines.length; i++) {
			const parsed = JSON.parse(lines[i]);
			if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return false;
			const entryType = parsed.type;
			if (i === 0) {
				if (entryType !== "session") return false;
			} else if (typeof entryType !== "string" || !EMPTY_SESSION_SETUP_TYPES.has(entryType)) {
				return false;
			}
		}
		return true;
	} catch {
		return false;
	}
}

function tmuxArgs(args, tmuxSocket) {
	const socket = typeof tmuxSocket === "string" ? tmuxSocket.trim() : "";
	return socket ? ["-L", socket, ...args] : args;
}

function isPidAlive(pid) {
	if (!Number.isInteger(pid) || pid <= 0) return false;
	try {
		process.kill(pid, 0);
		return true;
	} catch {
		return false;
	}
}

function isPiOrNodeProcess(pid) {
	if (!Number.isInteger(pid) || pid <= 0) return false;
	const procCmdline = `/proc/${pid}/cmdline`;
	if (existsSync(procCmdline)) {
		try {
			const raw = readFileSync(procCmdline, "utf8");
			const args = raw.split("\0").filter(Boolean);
			if (args.length === 0) return false;
			const exe = basename(args[0]).toLowerCase();
			if (exe === "pi" || exe === "node" || exe.startsWith("node")) return true;
			return args.some((a) => basename(a).toLowerCase() === "pi");
		} catch {
			return false;
		}
	}
	try {
		const comm = execFileSync("ps", ["-p", String(pid), "-o", "comm="], {
			encoding: "utf8",
			stdio: ["ignore", "pipe", "ignore"],
		}).trim();
		const base = basename(comm).toLowerCase();
		return base === "pi" || base === "node" || base.startsWith("node");
	} catch {
		return false;
	}
}

function normalizePath(p) {
	if (!p) return "";
	try {
		return realpathSync(p);
	} catch {
		return resolve(p);
	}
}

function readTail(filePath) {
	try {
		const size = statSync(filePath).size;
		const start = Math.max(0, size - TAIL_BYTES);
		const len = size - start;
		if (len <= 0) return "";
		const fd = openSync(filePath, "r");
		try {
			const buf = Buffer.alloc(len);
			const n = readSync(fd, buf, 0, len, start);
			return buf.toString("utf8", 0, n);
		} finally {
			closeSync(fd);
		}
	} catch {
		return "";
	}
}

function isCidShared(targetFile, cid, sessionsRootDir) {
	if (!cid || !sessionsRootDir || !existsSync(sessionsRootDir)) return false;
	const normTarget = normalizePath(targetFile);
	const stack = [sessionsRootDir];
	while (stack.length > 0) {
		const dir = stack.pop();
		let entries = [];
		try {
			entries = readdirSync(dir, { withFileTypes: true });
		} catch {
			continue;
		}
		for (const entry of entries) {
			const full = join(dir, entry.name);
			if (entry.isDirectory()) {
				stack.push(full);
				continue;
			}
			if (!entry.isFile() || !entry.name.endsWith(".jsonl")) continue;
			if (normalizePath(full) === normTarget) continue;
			const tail = readTail(full);
			if (tail.includes(`"${cid}/`)) return true;
		}
	}
	return false;
}

async function waitForOldProcessExit(oldPid, skipIdentityCheck = false, signalOldPid = true) {
	if (!isPidAlive(oldPid)) return true;
	if (!skipIdentityCheck && !isPiOrNodeProcess(oldPid)) {
		return true;
	}
	const allowSignal = signalOldPid !== false && oldPid !== process.pid;
	const maxWaitMs = allowSignal ? 4500 : 250;
	const started = Date.now();
	let sentTerm = false;
	let sentKill = false;
	while (isPidAlive(oldPid)) {
		const elapsed = Date.now() - started;
		if (elapsed >= maxWaitMs) break;
		if (allowSignal && !sentTerm && elapsed >= 1500) {
			if (!skipIdentityCheck && !isPiOrNodeProcess(oldPid)) return true;
			sentTerm = true;
			try {
				if (oldPid !== process.pid) process.kill(oldPid, "SIGTERM");
			} catch {}
		}
		if (allowSignal && !sentKill && elapsed >= 3500) {
			if (!skipIdentityCheck && !isPiOrNodeProcess(oldPid)) return true;
			sentKill = true;
			try {
				if (oldPid !== process.pid) process.kill(oldPid, "SIGKILL");
			} catch {}
		}
		await new Promise((r) => setTimeout(r, 40));
	}
	return !isPidAlive(oldPid);
}

function moveIntoDirUnique(filePath, destDir, writeTrashInfo, infoDir) {
	mkdirSync(destDir, { recursive: true, mode: 0o700 });
	if (writeTrashInfo && infoDir) {
		mkdirSync(infoDir, { recursive: true, mode: 0o700 });
	}
	const base = basename(filePath);
	const uniqueName = `${base}.${process.pid}.${randomUUID().slice(0, 8)}`;
	const destPath = join(destDir, uniqueName);
	if (writeTrashInfo && infoDir) {
		const stamp = new Date().toISOString().slice(0, 19);
		const infoContent = `[Trash Info]\nPath=${encodeURI(resolve(filePath))}\nDeletionDate=${stamp}\n`;
		writeFileSync(join(infoDir, `${uniqueName}.trashinfo`), infoContent, { encoding: "utf8", mode: 0o600 });
	}
	try {
		renameSync(filePath, destPath);
	} catch (err) {
		if (err?.code !== "EXDEV") throw err;
		copyFileSync(filePath, destPath);
		unlinkSync(filePath);
	}
}

async function trashOrUnlink(filePath) {
	if (!filePath || !existsSync(filePath)) return;

	const platform = process.platform;
	const env = process.env;
	const home = env.HOME?.trim() || homedir();

	if (platform === "linux") {
		try {
			await execFileAsync("gio", ["trash", "--", filePath], { timeout: 5000 });
			if (!existsSync(filePath)) return;
		} catch {
			// Fall through to XDG Trash dir.
		}

		try {
			const dataHome = env.XDG_DATA_HOME?.trim() || join(home, ".local", "share");
			const trashRoot = join(dataHome, "Trash");
			moveIntoDirUnique(filePath, join(trashRoot, "files"), true, join(trashRoot, "info"));
			return;
		} catch {
			// Fall through to unlink.
		}
	} else if (platform === "darwin") {
		try {
			await execFileAsync("trash", [filePath], { timeout: 5000 });
			if (!existsSync(filePath)) return;
		} catch {
			// Fall through to ~/.Trash.
		}

		try {
			moveIntoDirUnique(filePath, join(home, ".Trash"), false);
			return;
		} catch {
			// Fall through to unlink.
		}
	}

	if (existsSync(filePath)) {
		try {
			unlinkSync(filePath);
		} catch {}
	}
}

function readRemainingHeartbeatCwds(hbDir, deadPaneId) {
	if (!hbDir || !existsSync(hbDir)) return [];
	const cwds = [];
	let entries = [];
	try {
		entries = readdirSync(hbDir, { withFileTypes: true });
	} catch {
		return cwds;
	}
	for (const entry of entries) {
		if (!entry.isFile() || !entry.name.endsWith(".json")) continue;
		try {
			const parsed = JSON.parse(readFileSync(join(hbDir, entry.name), "utf8"));
			if (
				typeof parsed?.paneId === "string" &&
				parsed.paneId !== deadPaneId &&
				typeof parsed?.pid === "number" &&
				isPiOrNodeProcess(parsed.pid) &&
				isPidAlive(parsed.pid) &&
				typeof parsed?.cwd === "string" &&
				parsed.cwd
			) {
				cwds.push(parsed.cwd);
			}
		} catch {}
	}
	return cwds;
}

async function main() {
	const raw = process.argv[2];
	if (!raw) process.exit(0);
	const payload = JSON.parse(raw);
	const {
		oldPid,
		oldPaneId,
		heartbeatPath,
		swapSeqPath,
		poolSession = "_pi-mux",
		tmuxSocket,
		op = "close",
		sessionFile,
		cwd,
		heartbeatsDir,
		sessionUntouched,
		cid,
		sessionsRootDir,
		agyBin,
		skipIdentityCheck = false,
		signalOldPid = true,
	} = payload;

	const exited = await waitForOldProcessExit(oldPid, Boolean(skipIdentityCheck), signalOldPid !== false);

	let claimedByOther = false;
	if (heartbeatPath && existsSync(heartbeatPath)) {
		try {
			const parsed = JSON.parse(readFileSync(heartbeatPath, "utf8"));
			if (typeof parsed?.pid === "number" && parsed.pid !== oldPid) {
				claimedByOther = true;
			}
		} catch {}
		if (!claimedByOther) {
			try {
				unlinkSync(heartbeatPath);
			} catch {}
		}
	}

	if (!claimedByOther && oldPaneId && !existsSync(heartbeatPath ?? "")) {
		try {
			const out = execFileSync(
				"tmux",
				tmuxArgs(["list-panes", "-s", "-t", poolSession, "-F", "#{pane_id}"], tmuxSocket),
				{
					encoding: "utf8",
					stdio: ["ignore", "pipe", "ignore"],
				},
			);
			const poolPanes = new Set(
				out
					.split("\n")
					.map((s) => s.trim())
					.filter(Boolean),
			);
			if (poolPanes.has(oldPaneId)) {
				execFileSync("tmux", tmuxArgs(["kill-pane", "-t", oldPaneId], tmuxSocket), {
					stdio: ["ignore", "ignore", "ignore"],
				});
			}
		} catch {}
	}

	if (!claimedByOther && typeof swapSeqPath === "string" && swapSeqPath && existsSync(dirname(swapSeqPath))) {
		try {
			writeFileSync(swapSeqPath, String(Date.now()), { encoding: "utf8", mode: 0o600 });
		} catch {}
	}

	const hadFile = Boolean(sessionFile && existsSync(sessionFile));
	const isEmptyFile = hadFile && isEmptyUnnamedSessionFile(sessionFile);

	if (op === "close" && exited) {
		if (isEmptyFile) {
			try {
				unlinkSync(sessionFile);
			} catch {}
		}
		const canCleanWorktree = !claimedByOther && cwd && (isEmptyFile || (!hadFile && sessionUntouched !== false));
		if (canCleanWorktree) {
			tryCleanupUntouchedAutoWorktree(cwd, readRemainingHeartbeatCwds(heartbeatsDir, oldPaneId));
		}
	}

	if (op === "delete" && exited) {
		if (sessionFile) {
			const safeCid = cid && AGY_UUID_CID_RE.test(cid) ? cid : null;
			const shared = safeCid ? isCidShared(sessionFile, safeCid, sessionsRootDir) : false;

			if (existsSync(sessionFile)) {
				await trashOrUnlink(sessionFile);
			}

			if (safeCid && !shared) {
				const cmd = typeof agyBin === "string" && agyBin.trim() ? agyBin.trim() : "agy";
				try {
					await execFileAsync(cmd, ["conversations", "clean", "--yes", safeCid], { timeout: 10_000 });
				} catch {}
			}
		}
		if (!claimedByOther && cwd) {
			tryCleanupUntouchedAutoWorktree(cwd, readRemainingHeartbeatCwds(heartbeatsDir, oldPaneId));
		}
	}
}

main().catch(() => {});
