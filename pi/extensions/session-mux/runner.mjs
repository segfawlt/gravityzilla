import { execFileSync, spawn, spawnSync } from "node:child_process";
import {
	existsSync,
	mkdirSync,
	readdirSync,
	readFileSync,
	realpathSync,
	statSync,
	unlinkSync,
	writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";

const POOL_SESSION = "_pi-mux";
const MAX_EMPTY_SESSION_BYTES = 65_536;
const EMPTY_SESSION_SETUP_TYPES = new Set(["model_change", "thinking_level_change"]);

function loadAndCleanEnvFile() {
	const envFile = process.env.PI_MUX_ENV_FILE;
	if (!envFile) return;
	try {
		const raw = readFileSync(envFile, "utf8");
		const parsed = JSON.parse(raw);
		if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
			for (const [key, val] of Object.entries(parsed)) {
				if (typeof val === "string" && !key.startsWith("PI_MUX_")) {
					process.env[key] = val;
				}
			}
		}
	} catch {
		// Ignore unreadable/missing handoff file; still clean up below.
	} finally {
		try {
			unlinkSync(envFile);
		} catch {}
		delete process.env.PI_MUX_ENV_FILE;
	}
}

function tmuxArgs(args) {
	const socket = process.env.PI_MUX_TMUX_SOCKET?.trim();
	return socket ? ["-L", socket, ...args] : args;
}

function runTmuxOutput(args) {
	try {
		return execFileSync("tmux", tmuxArgs(args), {
			encoding: "utf8",
			stdio: ["ignore", "pipe", "ignore"],
		}).trim();
	} catch {
		return "";
	}
}

function readTmuxPaneIds(args, excludePaneId) {
	const out = runTmuxOutput(args);
	if (!out) return [];
	return out
		.split("\n")
		.map((line) => line.trim())
		.filter((id) => Boolean(id) && id !== excludePaneId);
}

function runTmuxQuiet(args) {
	try {
		execFileSync("tmux", tmuxArgs(args), {
			stdio: ["ignore", "ignore", "ignore"],
		});
		return true;
	} catch {
		return false;
	}
}

function notifyMuxSwap(agentDir) {
	try {
		const rootDir = join(agentDir, "mux");
		mkdirSync(rootDir, { recursive: true, mode: 0o700 });
		writeFileSync(join(rootDir, "swap-seq"), String(Date.now()), { encoding: "utf8", mode: 0o600 });
	} catch {}
}

function heartbeatFilePath(agentDir, paneId) {
	return join(agentDir, "mux", "heartbeats", `${paneId.replace(/[^a-zA-Z0-9_-]/g, "_")}.json`);
}

function cleanupOwnHeartbeat(agentDir, paneId, childPid) {
	if (!paneId) return false;
	const hbPath = heartbeatFilePath(agentDir, paneId);
	if (!existsSync(hbPath)) return false;
	try {
		const parsed = JSON.parse(readFileSync(hbPath, "utf8"));
		if (typeof parsed?.pid === "number" && (parsed.pid === childPid || !isPidAlive(parsed.pid))) {
			unlinkSync(hbPath);
			return true;
		}
	} catch {}
	return false;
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

function readLiveHeartbeats(agentDir) {
	const hbDir = join(agentDir, "mux", "heartbeats");
	if (!existsSync(hbDir)) return [];
	let names = [];
	try {
		names = readdirSync(hbDir);
	} catch {
		return [];
	}
	const out = [];
	for (const name of names) {
		if (!name.endsWith(".json")) continue;
		try {
			const raw = JSON.parse(readFileSync(join(hbDir, name), "utf8"));
			if (
				raw &&
				typeof raw === "object" &&
				typeof raw.paneId === "string" &&
				raw.paneId &&
				typeof raw.sessionFile === "string" &&
				raw.sessionFile &&
				typeof raw.pid === "number" &&
				isPidAlive(raw.pid)
			) {
				out.push(raw);
			}
		} catch {}
	}
	return out;
}

function parsePaneNumber(paneId) {
	const match = /^%(\d+)$/.exec(paneId.trim());
	return match?.[1] ? Number.parseInt(match[1], 10) : -1;
}

function normDirPath(dirPath) {
	if (!dirPath) return "";
	try {
		return realpathSync(dirPath);
	} catch {
		return resolve(dirPath);
	}
}

function rankPanes(heartbeats, allowedPaneIds, currentCwd) {
	const candidates = heartbeats.filter((hb) => allowedPaneIds.has(hb.paneId));
	if (candidates.length === 0) return [];
	const targetNormCwd = normDirPath(currentCwd);
	const ranked = candidates.map((hb) => {
		let mtimeMs = 0;
		let fileExists = false;
		if (hb.sessionFile) {
			try {
				const st = statSync(hb.sessionFile);
				if (st.isFile()) {
					fileExists = true;
					mtimeMs = st.mtimeMs;
				}
			} catch {}
		}
		const nonEmpty =
			(typeof hb.label === "string" && hb.label.trim().length > 0) ||
			Boolean(hb.busy) ||
			(fileExists && !isEmptyUnnamedSessionFile(hb.sessionFile));
		const sameCwd = Boolean(
			targetNormCwd && typeof hb.cwd === "string" && hb.cwd && normDirPath(hb.cwd) === targetNormCwd,
		);
		return { hb, nonEmpty, mtimeMs, sameCwd, paneNum: parsePaneNumber(hb.paneId) };
	});
	ranked.sort((a, b) => {
		if (a.nonEmpty !== b.nonEmpty) return a.nonEmpty ? -1 : 1;
		if (a.mtimeMs !== b.mtimeMs) return b.mtimeMs - a.mtimeMs;
		if (Boolean(a.hb.busy) !== Boolean(b.hb.busy)) return a.hb.busy ? -1 : 1;
		if (a.sameCwd !== b.sameCwd) return a.sameCwd ? -1 : 1;
		if (a.paneNum !== b.paneNum) return b.paneNum - a.paneNum;
		return a.hb.paneId.localeCompare(b.hb.paneId);
	});
	return ranked.map((entry) => entry.hb.paneId);
}

loadAndCleanEnvFile();

const muxAgentDir =
	process.env.PI_MUX_AGENT_DIR?.trim() || process.env.PI_CODING_AGENT_DIR?.trim() || join(homedir(), ".pi", "agent");
delete process.env.PI_MUX_AGENT_DIR;

const [, , cmd, ...args] = process.argv;
if (!cmd) {
	process.exit(1);
}

const ignoreSigint = () => {};
process.on("SIGINT", ignoreSigint);

let broadcastedExit = false;
let sighupExitTimer = null;

function broadcastPaneExit(agentDir, paneId, childPid) {
	if (!paneId) return;
	cleanupOwnHeartbeat(agentDir, paneId, childPid);
	if (!broadcastedExit) {
		broadcastedExit = true;
		notifyMuxSwap(agentDir);
	}
}

const child = spawn(cmd, args, {
	stdio: "inherit",
	env: { ...process.env, PI_MUX_RUNNER: "1" },
});
delete process.env.PI_MUX_READY_FILE;
delete process.env.PI_MUX_RUNNER;
delete process.env.PI_MUX_RESTORE_PANE_DRAFT;
delete process.env.PI_MUX_WORKSPACE_ALLOW_CUSTOM_SOCKET;

const onTermSignal = (sig) => {
	if (child.pid && child.exitCode === null && child.signalCode === null) {
		try {
			process.kill(child.pid, sig);
		} catch {}
	}
	if (sig === "SIGHUP" && !sighupExitTimer) {
		sighupExitTimer = setTimeout(() => {
			sighupExitTimer = null;
			if (process.env.TMUX_PANE) {
				broadcastPaneExit(muxAgentDir, process.env.TMUX_PANE, child.pid);
			}
			process.exit(129);
		}, 1500);
		sighupExitTimer.unref?.();
	}
};
const onSighup = () => onTermSignal("SIGHUP");
const onSigterm = () => onTermSignal("SIGTERM");
process.on("SIGHUP", onSighup);
process.on("SIGTERM", onSigterm);

const cleanupSignalListeners = () => {
	if (sighupExitTimer) {
		clearTimeout(sighupExitTimer);
		sighupExitTimer = null;
	}
	process.off("SIGHUP", onSighup);
	process.off("SIGTERM", onSigterm);
};

child.on("error", (err) => {
	cleanupSignalListeners();
	process.off("SIGINT", ignoreSigint);
	process.stderr.write(`session-mux runner failed to start ${cmd}: ${err.message}\n`);
	process.exit(1);
});

child.on("exit", (code, signal) => {
	cleanupSignalListeners();
	const exitCode = typeof code === "number" ? code : signal ? 1 : 0;
	const paneId = process.env.TMUX_PANE;
	if (!paneId) {
		process.off("SIGINT", ignoreSigint);
		process.exit(exitCode);
	}

	const currentSession = runTmuxOutput(["display-message", "-t", paneId, "-p", "#{session_name}"]);

	// If this pane is already parked in the hidden pool, just close cleanly.
	if (!currentSession || currentSession === POOL_SESSION) {
		broadcastPaneExit(muxAgentDir, paneId, child.pid);
		process.off("SIGINT", ignoreSigint);
		process.exit(exitCode);
	}

	// Otherwise this pane is visible in the user's window (e.g. /quit):
	// swap back to the best background pool session, focus another visible pane/window, or fall back to shell if sole pane.
	const poolPanes = readTmuxPaneIds(["list-panes", "-s", "-t", POOL_SESSION, "-F", "#{pane_id}"], paneId);
	const poolSet = new Set(poolPanes);
	const heartbeats = readLiveHeartbeats(muxAgentDir);
	const currentCwd = process.cwd();

	if (poolPanes.length > 0) {
		const rankedPool = rankPanes(heartbeats, poolSet, currentCwd);
		const poolOrder = [...new Set([...rankedPool, ...[...poolPanes].reverse()])];
		for (const targetPane of poolOrder) {
			if (runTmuxQuiet(["swap-pane", "-s", targetPane, "-t", paneId])) {
				broadcastPaneExit(muxAgentDir, paneId, child.pid);
				process.off("SIGINT", ignoreSigint);
				process.exit(0);
			}
		}
	}

	const visiblePanes = readTmuxPaneIds(["list-panes", "-a", "-F", "#{pane_id}"], paneId).filter(
		(id) => !poolSet.has(id),
	);
	const visibleTargets = rankPanes(heartbeats, new Set(visiblePanes), currentCwd);
	for (const visibleTarget of visibleTargets) {
		runTmuxQuiet(["switch-client", "-t", visibleTarget]);
		if (runTmuxQuiet(["select-window", "-t", visibleTarget]) && runTmuxQuiet(["select-pane", "-t", visibleTarget])) {
			broadcastPaneExit(muxAgentDir, paneId, child.pid);
			process.off("SIGINT", ignoreSigint);
			process.exit(exitCode);
		}
	}

	const otherSessionPanes = readTmuxPaneIds(["list-panes", "-s", "-t", currentSession, "-F", "#{pane_id}"], paneId);
	if (otherSessionPanes.length > 0) {
		broadcastPaneExit(muxAgentDir, paneId, child.pid);
		process.off("SIGINT", ignoreSigint);
		process.exit(exitCode);
	}

	broadcastPaneExit(muxAgentDir, paneId, child.pid);

	// Keep ignoreSigint registered so Ctrl+C inside the fallback shell doesn't kill the runner.
	const shell = process.env.SHELL || "/bin/sh";
	const res = spawnSync(shell, ["-i"], { stdio: "inherit" });
	process.off("SIGINT", ignoreSigint);
	process.exit(typeof res.status === "number" ? res.status : exitCode);
});
