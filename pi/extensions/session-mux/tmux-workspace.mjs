import { execFileSync, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import {
	accessSync,
	chmodSync,
	closeSync,
	constants,
	existsSync,
	mkdirSync,
	openSync,
	readdirSync,
	readFileSync,
	realpathSync,
	renameSync,
	rmSync,
	statSync,
	unlinkSync,
	writeFileSync,
	writeSync,
} from "node:fs";
import { homedir } from "node:os";
import { basename, delimiter, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const POOL_SESSION = "_pi-mux";
const DEFAULT_DEBOUNCE_MS = 750;
const MAX_DEBOUNCE_WAIT_MS = 2500;
const RESTORE_LOCK_STALE_MS = 30_000;
const SAVE_PID_PENDING_STALE_MS = 10_000;
const ORPHAN_ENV_TTL_MS = 10 * 60 * 1000;
const RESTORE_GRACE_MS = 3000;
const MAX_EMPTY_SESSION_BYTES = 65_536;
const EMPTY_SESSION_SETUP_TYPES = new Set(["model_change", "thinking_level_change"]);
const TMUX_SOCKET_RE = /^[a-zA-Z0-9][a-zA-Z0-9._-]*$/;

const SCRIPT_PATH = fileURLToPath(import.meta.url);
const SCRIPT_DIR = dirname(SCRIPT_PATH);
const DEFAULT_RUNNER_PATH = join(SCRIPT_DIR, "runner.mjs");

export const WORKSPACE_FILENAME = "workspace.json";
export const DORMANT_SESSIONS_FILENAME = "dormant-sessions.json";
export const TMUX_CONF_START_MARKER = "# >>> gravityzilla tmux-workspace >>>";
export const TMUX_CONF_END_MARKER = "# <<< gravityzilla tmux-workspace <<<";

export const WORKSPACE_HOOK_EVENTS = [
	"after-new-session",
	"after-new-window",
	"after-split-window",
	"after-select-layout",
	"after-resize-pane",
	"after-select-window",
	"after-select-pane",
	"after-rename-window",
	"after-rename-session",
	"after-kill-pane",
	"window-layout-changed",
	"window-unlinked",
	"pane-exited",
	"client-session-changed",
];

const FORWARDED_ENV_EXACT = new Set([
	"PATH",
	"HOME",
	"SHELL",
	"TERM",
	"COLORTERM",
	"LANG",
	"SSH_AUTH_SOCK",
	"DISPLAY",
	"WAYLAND_DISPLAY",
]);

const FORWARDED_ENV_PREFIXES = [
	"LC_",
	"XDG_",
	"PI_",
	"ANTIGRAVITY_",
	"AGY_",
	"NODE_",
	"ANTHROPIC_",
	"OPENAI_",
	"GEMINI_",
	"GOOGLE_",
	"AZURE_",
	"AWS_",
	"VERTEX_",
];

const SENSITIVE_ENV_PREFIXES = [
	"ANTHROPIC_",
	"OPENAI_",
	"GEMINI_",
	"GOOGLE_",
	"AZURE_",
	"AWS_",
	"VERTEX_",
	"GH_",
	"GITHUB_",
	"OPENROUTER_",
];

const SENSITIVE_ENV_SUFFIX_RE = /(?:_API_KEY|_TOKEN|_SECRET|_PASSWORD|_CREDENTIAL|_BASE_URL)$/i;

const NEW_SESSION_GUARD_EXPR =
	"#{&&:#{!=:#{@pi_mux_workspace_restoring},1},#{&&:#{!=:#{@pi_mux_workspace_skip_save},1},#{||:#{==:#{b:socket_path},default},#{==:#{@pi_mux_workspace_allow_socket},1}}}}";
const SAVE_HOOK_GUARD_EXPR =
	"#{&&:#{==:#{@pi_mux_workspace_restored},1},#{&&:#{!=:#{@pi_mux_workspace_restoring},1},#{&&:#{!=:#{@pi_mux_workspace_skip_save},1},#{||:#{==:#{b:socket_path},default},#{==:#{@pi_mux_workspace_allow_socket},1}}}}}";

function resolveAgentDir(agentDir) {
	const clean = typeof agentDir === "string" ? agentDir.trim() : "";
	if (clean) return clean;
	const fromEnv = process.env.PI_CODING_AGENT_DIR?.trim();
	if (fromEnv) return fromEnv;
	return join(homedir(), ".pi", "agent");
}

function getPaths(agentDir, tmuxSocket) {
	const resolved = resolveAgentDir(agentDir);
	const root = join(resolved, "mux");
	const sockKey = sanitizePaneId((typeof tmuxSocket === "string" ? tmuxSocket.trim() : "") || "default");
	return {
		agentDir: resolved,
		root,
		heartbeatsDir: join(root, "heartbeats"),
		envDir: join(root, "env"),
		draftsDir: join(root, "drafts"),
		workspacePath: join(root, WORKSPACE_FILENAME),
		dormantSessionsPath: join(root, DORMANT_SESSIONS_FILENAME),
		swapSeqPath: join(root, "swap-seq"),
		saveSeqPath: join(root, `workspace-save-${sockKey}.seq`),
		savePidPath: join(root, `workspace-save-${sockKey}.pid`),
		restoreLockPath: join(root, "workspace-restoring.lock"),
		piAgyConfigPath: join(resolved, "pi-agy.json"),
		legacyArchivePath: join(resolved, "session-mux-archive.json"),
	};
}

function ensurePrivateDir(dirPath) {
	mkdirSync(dirPath, { recursive: true, mode: 0o700 });
	try {
		chmodSync(dirPath, 0o700);
	} catch {}
}

function writeFileAtomic0600(targetPath, content) {
	ensurePrivateDir(dirname(targetPath));
	const tmpPath = `${targetPath}.${process.pid}.${randomUUID().slice(0, 8)}.tmp`;
	try {
		writeFileSync(tmpPath, content, { encoding: "utf8", mode: 0o600 });
		chmodSync(tmpPath, 0o600);
		renameSync(tmpPath, targetPath);
	} catch (err) {
		try {
			unlinkSync(tmpPath);
		} catch {}
		throw err;
	}
}

function notifySwapSeq(paths) {
	try {
		writeFileAtomic0600(paths.swapSeqPath, String(Date.now()));
	} catch {}
}

function canonicalizePath(targetPath) {
	const trimmed = typeof targetPath === "string" ? targetPath.trim() : "";
	if (!trimmed) return "";
	try {
		return realpathSync(trimmed);
	} catch {
		return resolve(trimmed);
	}
}

export function sanitizePaneId(paneId) {
	return String(paneId ?? "").replace(/[^a-zA-Z0-9_-]/g, "_");
}

export function isValidTmuxSocket(tmuxSocket) {
	if (typeof tmuxSocket !== "string") return false;
	const socket = tmuxSocket.trim();
	return Boolean(socket) && !socket.includes("..") && TMUX_SOCKET_RE.test(socket);
}

function normalizeValidatedSocket(tmuxSocket) {
	if (typeof tmuxSocket !== "string") return undefined;
	const socket = tmuxSocket.trim();
	if (!socket) return undefined;
	return isValidTmuxSocket(socket) ? socket : undefined;
}

function tryAcquireLockAtomic(lockPath, content, isStaleFn) {
	ensurePrivateDir(dirname(lockPath));
	for (let attempt = 0; attempt < 2; attempt++) {
		try {
			const fd = openSync(lockPath, "wx", 0o600);
			try {
				writeSync(fd, content, undefined, "utf8");
			} finally {
				closeSync(fd);
			}
			return true;
		} catch (err) {
			if (err?.code !== "EEXIST") return false;
			if (attempt === 1) return false;
			let st;
			try {
				st = statSync(lockPath);
			} catch {
				continue;
			}
			if (!isStaleFn(st, lockPath)) return false;
			try {
				const st2 = statSync(lockPath);
				if (st2.ino === st.ino && st2.mtimeMs === st.mtimeMs) {
					unlinkSync(lockPath);
				}
			} catch {}
		}
	}
	return false;
}

function pruneOrphanEnvFiles(envDir, ttlMs = ORPHAN_ENV_TTL_MS) {
	if (!existsSync(envDir)) return;
	const now = Date.now();
	let entries = [];
	try {
		entries = readdirSync(envDir);
	} catch {
		return;
	}
	for (const name of entries) {
		if (!name.endsWith(".json")) continue;
		const fullPath = join(envDir, name);
		try {
			const st = statSync(fullPath);
			if (st.isFile() && now - st.mtimeMs >= ttlMs) {
				unlinkSync(fullPath);
			}
		} catch {}
	}
}

function tmuxArgs(args, tmuxSocket) {
	const socket = normalizeValidatedSocket(tmuxSocket);
	return socket ? ["-L", socket, ...args] : args;
}

function runTmux(args, tmuxSocket, timeout = 5000) {
	return execFileSync("tmux", tmuxArgs(args, tmuxSocket), {
		encoding: "utf8",
		stdio: ["ignore", "pipe", "pipe"],
		timeout,
	}).trim();
}

function runTmuxQuiet(args, tmuxSocket, timeout = 5000) {
	try {
		execFileSync("tmux", tmuxArgs(args, tmuxSocket), {
			stdio: ["ignore", "ignore", "ignore"],
			timeout,
		});
		return true;
	} catch {
		return false;
	}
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

function readProcessArgs(pid) {
	if (!Number.isInteger(pid) || pid <= 0) return [];
	const procCmdline = `/proc/${pid}/cmdline`;
	if (existsSync(procCmdline)) {
		try {
			return readFileSync(procCmdline, "utf8").split("\0").filter(Boolean);
		} catch {
			return [];
		}
	}
	try {
		const raw = execFileSync("ps", ["-p", String(pid), "-o", "args="], {
			encoding: "utf8",
			stdio: ["ignore", "pipe", "ignore"],
			timeout: 1500,
		}).trim();
		return raw ? raw.split(/\s+/).filter(Boolean) : [];
	} catch {
		return [];
	}
}

function isNodeProcess(pid) {
	const args = readProcessArgs(pid);
	if (args.length === 0) return false;
	const exe = basename(args[0] ?? "").toLowerCase();
	return exe === "node" || exe.startsWith("node");
}

function isSensitiveEnvKey(key) {
	if (SENSITIVE_ENV_SUFFIX_RE.test(key)) return true;
	return SENSITIVE_ENV_PREFIXES.some((prefix) => key.startsWith(prefix));
}

function shouldForwardMuxEnvKey(key) {
	if (key.startsWith("PI_MUX_")) return false;
	if (FORWARDED_ENV_EXACT.has(key)) return true;
	if (FORWARDED_ENV_PREFIXES.some((prefix) => key.startsWith(prefix))) return true;
	return SENSITIVE_ENV_SUFFIX_RE.test(key);
}

const SAFE_ENV_SKIP_KEYS = new Set([
	"PI_CODING_AGENT",
	"PI_BIN",
	"SSH_AUTH_SOCK",
	"DISPLAY",
	"WAYLAND_DISPLAY",
	"XDG_SESSION_ID",
	"XDG_VTNR",
	"ANTIGRAVITY_SOURCE_METADATA",
	"ANTIGRAVITY_CONVERSATION_ID",
	"ANTIGRAVITY_ROOT_CONVERSATION_ID",
	"ANTIGRAVITY_TRAJECTORY_ID",
	"ANTIGRAVITY_LS_ADDRESS",
	"ANTIGRAVITY_LS_VERSION",
	"ANTIGRAVITY_AGENT",
	"ANTIGRAVITY_AGENTAPI_EXE",
	"ANTIGRAVITY_PROJECT_ID",
	"ANTIGRAVITY_APP_DATA_DIR",
]);

function isSkippedEnvEntry(key, val) {
	return SAFE_ENV_SKIP_KEYS.has(key) || (key === "TERM" && val === "dumb");
}

function collectSafeEnv(env = process.env) {
	const out = {};
	for (const [key, val] of Object.entries(env)) {
		if (typeof val !== "string" || !shouldForwardMuxEnvKey(key) || isSensitiveEnvKey(key)) continue;
		if (isSkippedEnvEntry(key, val)) continue;
		out[key] = val;
	}
	return out;
}

function collectMuxEnvVars(env = process.env) {
	const out = {};
	for (const [key, val] of Object.entries(env)) {
		if (typeof val !== "string" || !shouldForwardMuxEnvKey(key)) continue;
		if (isSkippedEnvEntry(key, val)) continue;
		out[key] = val;
	}
	return out;
}

function collectSafeMuxEnvArgs(env = process.env) {
	const out = [];
	for (const [key, val] of Object.entries(env)) {
		if (typeof val !== "string" || !shouldForwardMuxEnvKey(key) || isSensitiveEnvKey(key)) continue;
		if (isSkippedEnvEntry(key, val)) continue;
		out.push("-e", `${key}=${val}`);
	}
	return out;
}

function writeMuxEnvFile(envDir, vars) {
	ensurePrivateDir(envDir);
	const clean = {};
	for (const [key, val] of Object.entries(vars)) {
		if (typeof val !== "string" || key.startsWith("PI_MUX_")) continue;
		clean[key] = val;
	}
	const filePath = join(envDir, `${randomUUID()}.json`);
	const fd = openSync(filePath, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL, 0o600);
	try {
		writeSync(fd, JSON.stringify(clean), undefined, "utf8");
	} finally {
		closeSync(fd);
	}
	try {
		chmodSync(filePath, 0o600);
	} catch {}
	return filePath;
}

function isExecutableFile(filePath) {
	try {
		accessSync(filePath, constants.X_OK);
		return statSync(filePath).isFile();
	} catch {
		return false;
	}
}

function findOnPath(name, env = process.env) {
	const names = process.platform === "win32" ? [name, `${name}.exe`] : [name];
	const pathValue = env.PATH ?? "";
	for (const dir of pathValue.split(delimiter)) {
		if (!dir) continue;
		for (const file of names) {
			const candidate = resolve(dir, file);
			if (isExecutableFile(candidate)) return candidate;
		}
	}
	return undefined;
}

function resolveSafeCwd(preferredCwd) {
	if (typeof preferredCwd === "string" && preferredCwd && existsSync(preferredCwd)) {
		return preferredCwd;
	}
	return homedir();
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

function isRestorableSessionFile(filePath) {
	if (typeof filePath !== "string" || !filePath.trim()) return false;
	return existsSync(filePath) && !isEmptyUnnamedSessionFile(filePath);
}

function addArchivedPaths(out, list) {
	if (!Array.isArray(list)) return;
	for (const item of list) {
		if (typeof item !== "string" || !item.trim()) continue;
		const clean = item.trim();
		out.add(clean);
		const norm = canonicalizePath(clean);
		if (norm) out.add(norm);
	}
}

function readArchivedSessionsSet(agentDir) {
	const paths = getPaths(agentDir);
	const out = new Set();
	if (existsSync(paths.piAgyConfigPath)) {
		try {
			const parsed = JSON.parse(readFileSync(paths.piAgyConfigPath, "utf8"));
			addArchivedPaths(out, parsed?.sessionMux?.archivedSessions);
			if (out.size > 0) return out;
		} catch {}
	}
	if (existsSync(paths.legacyArchivePath)) {
		try {
			const parsed = JSON.parse(readFileSync(paths.legacyArchivePath, "utf8"));
			addArchivedPaths(out, parsed?.archivedSessions);
		} catch {}
	}
	return out;
}

function isArchived(archivedSet, sessionFile) {
	if (!sessionFile || archivedSet.size === 0) return false;
	return archivedSet.has(sessionFile) || archivedSet.has(canonicalizePath(sessionFile));
}

function normalizeDormantList(rawList, archivedSet) {
	if (!Array.isArray(rawList)) return [];
	const seen = new Set();
	const out = [];
	for (const entry of rawList) {
		if (!entry || typeof entry !== "object") continue;
		const sessionFile = typeof entry.sessionFile === "string" ? entry.sessionFile.trim() : "";
		if (!isRestorableSessionFile(sessionFile)) continue;
		if (archivedSet && isArchived(archivedSet, sessionFile)) continue;
		const norm = canonicalizePath(sessionFile) || sessionFile;
		if (seen.has(norm)) continue;
		seen.add(norm);
		const cwd = typeof entry.cwd === "string" && entry.cwd.trim() ? entry.cwd.trim() : homedir();
		const label = typeof entry.label === "string" && entry.label.trim() ? entry.label.trim() : undefined;
		const parentSessionFile =
			typeof entry.parentSessionFile === "string" && entry.parentSessionFile.trim()
				? entry.parentSessionFile.trim()
				: undefined;
		const unreadDone = entry.unreadDone === true ? true : undefined;
		out.push({
			sessionFile,
			cwd,
			...(label ? { label } : {}),
			...(parentSessionFile ? { parentSessionFile } : {}),
			...(unreadDone ? { unreadDone } : {}),
		});
	}
	return out;
}

export function readDormantSessions(agentDir) {
	const paths = getPaths(agentDir);
	if (!existsSync(paths.dormantSessionsPath)) return [];
	try {
		const raw = JSON.parse(readFileSync(paths.dormantSessionsPath, "utf8"));
		return normalizeDormantList(raw, readArchivedSessionsSet(paths.agentDir));
	} catch {
		return [];
	}
}

export function writeDormantSessions(agentDir, entries) {
	const paths = getPaths(agentDir);
	const clean = normalizeDormantList(entries, null);
	writeFileAtomic0600(paths.dormantSessionsPath, `${JSON.stringify(clean, null, 2)}\n`);
	notifySwapSeq(paths);
}

export function readTmuxWorkspaceSnapshot(agentDir) {
	const paths = getPaths(agentDir);
	if (!existsSync(paths.workspacePath)) return null;
	try {
		const parsed = JSON.parse(readFileSync(paths.workspacePath, "utf8"));
		if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
		if (!Array.isArray(parsed.sessions)) return null;
		return parsed;
	} catch {
		return null;
	}
}

export function updateDormantSessionLabel(agentDir, sessionFile, label) {
	const targetNorm = canonicalizePath(sessionFile);
	if (!targetNorm) return;
	const cleanLabel = typeof label === "string" && label.trim() ? label.trim() : undefined;
	const paths = getPaths(agentDir);

	if (existsSync(paths.dormantSessionsPath)) {
		try {
			const raw = JSON.parse(readFileSync(paths.dormantSessionsPath, "utf8"));
			if (Array.isArray(raw)) {
				let changed = false;
				const next = raw.map((entry) => {
					if (!entry || typeof entry !== "object" || typeof entry.sessionFile !== "string") return entry;
					if (canonicalizePath(entry.sessionFile) !== targetNorm) return entry;
					if (entry.label === cleanLabel) return entry;
					changed = true;
					const copy = { ...entry };
					if (cleanLabel) copy.label = cleanLabel;
					else delete copy.label;
					return copy;
				});
				if (changed) {
					writeFileAtomic0600(paths.dormantSessionsPath, `${JSON.stringify(next, null, 2)}\n`);
					notifySwapSeq(paths);
				}
			}
		} catch {}
	}

	const snap = readTmuxWorkspaceSnapshot(paths.agentDir);
	if (!snap) return;
	let snapChanged = false;
	for (const parked of snap.parkedSessions ?? []) {
		if (typeof parked?.sessionFile === "string" && canonicalizePath(parked.sessionFile) === targetNorm) {
			if (parked.label !== cleanLabel) {
				if (cleanLabel) parked.label = cleanLabel;
				else delete parked.label;
				snapChanged = true;
			}
		}
	}
	for (const sess of snap.sessions ?? []) {
		for (const win of sess.windows ?? []) {
			for (const pane of win.panes ?? []) {
				if (typeof pane?.sessionFile === "string" && canonicalizePath(pane.sessionFile) === targetNorm) {
					if (pane.label !== cleanLabel) {
						if (cleanLabel) pane.label = cleanLabel;
						else delete pane.label;
						snapChanged = true;
					}
				}
			}
		}
	}
	if (snapChanged) {
		writeFileAtomic0600(paths.workspacePath, `${JSON.stringify(snap, null, 2)}\n`);
	}
}

export function removeDormantSession(agentDir, sessionFile) {
	const targetNorm = canonicalizePath(sessionFile);
	if (!targetNorm) return;
	const paths = getPaths(agentDir);
	if (!existsSync(paths.dormantSessionsPath)) return;
	try {
		const raw = JSON.parse(readFileSync(paths.dormantSessionsPath, "utf8"));
		if (!Array.isArray(raw)) return;
		const next = raw.filter(
			(entry) =>
				entry &&
				typeof entry === "object" &&
				typeof entry.sessionFile === "string" &&
				canonicalizePath(entry.sessionFile) !== targetNorm,
		);
		if (next.length !== raw.length) {
			writeFileAtomic0600(paths.dormantSessionsPath, `${JSON.stringify(next, null, 2)}\n`);
			notifySwapSeq(paths);
		}
	} catch {}
}

export function removeSessionFromWorkspaceSnapshot(agentDir, sessionFile) {
	const targetNorm = canonicalizePath(sessionFile);
	if (!targetNorm) return;
	const paths = getPaths(agentDir);
	removeDormantSession(paths.agentDir, sessionFile);
	const snap = readTmuxWorkspaceSnapshot(paths.agentDir);
	if (!snap) return;
	let changed = false;
	if (Array.isArray(snap.parkedSessions)) {
		const nextParked = snap.parkedSessions.filter(
			(entry) =>
				entry &&
				typeof entry === "object" &&
				typeof entry.sessionFile === "string" &&
				canonicalizePath(entry.sessionFile) !== targetNorm,
		);
		if (nextParked.length !== snap.parkedSessions.length) {
			snap.parkedSessions = nextParked;
			changed = true;
		}
	}
	for (const sess of snap.sessions ?? []) {
		for (const win of sess.windows ?? []) {
			for (const pane of win.panes ?? []) {
				if (typeof pane?.sessionFile === "string" && canonicalizePath(pane.sessionFile) === targetNorm) {
					pane.sessionFile = null;
					delete pane.label;
					delete pane.parentSessionFile;
					delete pane.unreadDone;
					changed = true;
				}
			}
		}
	}
	if (changed) {
		writeFileAtomic0600(paths.workspacePath, `${JSON.stringify(snap, null, 2)}\n`);
	}
}

function readLiveHeartbeats(heartbeatsDir) {
	if (!existsSync(heartbeatsDir)) return [];
	let names = [];
	try {
		names = readdirSync(heartbeatsDir);
	} catch {
		return [];
	}
	const out = [];
	for (const name of names) {
		if (!name.endsWith(".json")) continue;
		try {
			const raw = JSON.parse(readFileSync(join(heartbeatsDir, name), "utf8"));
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
				out.push({
					paneId: raw.paneId,
					sessionFile: raw.sessionFile,
					cwd: typeof raw.cwd === "string" ? raw.cwd : "",
					pid: raw.pid,
					label: typeof raw.label === "string" && raw.label.trim() ? raw.label.trim() : undefined,
					parentSessionFile:
						typeof raw.parentSessionFile === "string" && raw.parentSessionFile.trim()
							? raw.parentSessionFile.trim()
							: undefined,
					unreadDone: raw.unreadDone === true && raw.busy !== true ? true : undefined,
				});
			}
		} catch {}
	}
	return out;
}

function stripSessionArgs(args) {
	const cleaned = [];
	let sessionFile = null;
	for (let i = 0; i < args.length; i++) {
		const token = args[i];
		if (token === "--session") {
			const next = args[i + 1];
			if (typeof next === "string" && next) {
				sessionFile = next;
				i += 1;
			}
			continue;
		}
		if (typeof token === "string" && token.startsWith("--session=")) {
			sessionFile = token.slice("--session=".length) || null;
			continue;
		}
		if (token === "--session-dir") {
			i += 1;
			continue;
		}
		if (typeof token === "string" && token.startsWith("--session-dir=")) {
			continue;
		}
		cleaned.push(token);
	}
	return { cleaned, sessionFile };
}

function inspectPiProcess(pid) {
	const args = readProcessArgs(pid);
	if (args.length === 0) return null;

	const runnerIdx = args.findIndex((arg) => basename(arg) === "runner.mjs");
	if (runnerIdx >= 0 && runnerIdx + 1 < args.length) {
		const command = args[runnerIdx + 1];
		const rawRest = args.slice(runnerIdx + 2);
		const { cleaned, sessionFile } = stripSessionArgs(rawRest);
		return {
			isPi: true,
			sessionFile,
			launch: command ? { command, args: cleaned } : null,
		};
	}

	const firstBase = basename(args[0] ?? "").toLowerCase();
	if (firstBase === "pi") {
		const { cleaned, sessionFile } = stripSessionArgs(args.slice(1));
		return {
			isPi: true,
			sessionFile,
			launch: { command: args[0], args: cleaned },
		};
	}

	const piArgIdx = args.findIndex((arg) => {
		const base = basename(arg).toLowerCase();
		return base === "pi" || (arg.includes("pi-coding-agent") && base === "cli.js");
	});
	if (piArgIdx > 0) {
		const { cleaned, sessionFile } = stripSessionArgs(args.slice(piArgIdx + 1));
		return {
			isPi: true,
			sessionFile,
			launch: { command: args[0], args: [args[piArgIdx], ...cleaned] },
		};
	}

	return null;
}

function resolvePiLaunchFallback(prevLaunch) {
	if (prevLaunch && typeof prevLaunch.command === "string" && prevLaunch.command.trim()) {
		return {
			command: prevLaunch.command.trim(),
			args: Array.isArray(prevLaunch.args) ? prevLaunch.args.filter((a) => typeof a === "string") : [],
		};
	}
	const envBin = process.env.PI_BIN?.trim();
	if (envBin) return { command: envBin, args: [] };
	const onPath = findOnPath("pi");
	if (onPath) return { command: onPath, args: [] };
	return { command: "pi", args: [] };
}

function isRestoringGuardActive(tmuxSocket, paths) {
	if (existsSync(paths.restoreLockPath)) {
		try {
			const ageMs = Date.now() - statSync(paths.restoreLockPath).mtimeMs;
			if (ageMs < RESTORE_LOCK_STALE_MS) return true;
		} catch {}
	}
	try {
		const flag = runTmux(["show-option", "-gqv", "@pi_mux_workspace_restoring"], tmuxSocket, 2000);
		if (flag === "1") return true;
	} catch {}
	try {
		const skip = runTmux(["show-option", "-gqv", "@pi_mux_workspace_skip_save"], tmuxSocket, 2000);
		if (skip === "1") return true;
	} catch {}
	try {
		const graceRaw = runTmux(["show-option", "-gqv", "@pi_mux_workspace_grace_until"], tmuxSocket, 2000);
		const graceMs = Number.parseInt(graceRaw, 10);
		if (Number.isFinite(graceMs) && graceMs > Date.now()) return true;
	} catch {}
	return false;
}

function listTmuxSessionsRaw(tmuxSocket) {
	const raw = runTmux(["list-sessions", "-F", "#{session_name}\t#{session_attached}"], tmuxSocket);
	if (!raw) return [];
	const out = [];
	for (const line of raw.split("\n")) {
		const trimmed = line.trim();
		if (!trimmed) continue;
		const tab = trimmed.indexOf("\t");
		if (tab < 0) continue;
		const name = trimmed.slice(0, tab);
		const attached = Number.parseInt(trimmed.slice(tab + 1), 10);
		if (name) out.push({ name, attached: Number.isFinite(attached) ? attached : 0 });
	}
	return out;
}

function listTmuxWindowsRaw(tmuxSocket) {
	const raw = runTmux(
		[
			"list-windows",
			"-a",
			"-F",
			"#{session_name}\t#{window_index}\t#{window_active}\t#{automatic-rename}\t#{window_width}\t#{window_height}\t#{window_layout}\t#{window_name}",
		],
		tmuxSocket,
	);
	if (!raw) return [];
	const out = [];
	for (const line of raw.split("\n")) {
		if (!line) continue;
		const parts = line.split("\t");
		if (parts.length < 8) continue;
		const sessionName = parts[0] ?? "";
		const index = Number.parseInt(parts[1] ?? "", 10);
		const active = parts[2] === "1";
		const automaticRename = parts[3] !== "0";
		const width = Number.parseInt(parts[4] ?? "", 10);
		const height = Number.parseInt(parts[5] ?? "", 10);
		const layout = parts[6] ?? "";
		const name = parts.slice(7).join("\t");
		if (!sessionName || !Number.isFinite(index)) continue;
		out.push({
			sessionName,
			index,
			active,
			automaticRename,
			width: Number.isFinite(width) && width > 0 ? width : 160,
			height: Number.isFinite(height) && height > 0 ? height : 40,
			layout,
			name,
		});
	}
	return out;
}

function listTmuxPanesRaw(tmuxSocket) {
	const raw = runTmux(
		[
			"list-panes",
			"-a",
			"-F",
			"#{session_name}\t#{window_index}\t#{pane_index}\t#{pane_id}\t#{pane_pid}\t#{pane_active}\t#{pane_current_path}",
		],
		tmuxSocket,
	);
	if (!raw) return [];
	const out = [];
	for (const line of raw.split("\n")) {
		if (!line) continue;
		const parts = line.split("\t");
		if (parts.length < 7) continue;
		const sessionName = parts[0] ?? "";
		const windowIndex = Number.parseInt(parts[1] ?? "", 10);
		const index = Number.parseInt(parts[2] ?? "", 10);
		const paneId = parts[3] ?? "";
		const pid = Number.parseInt(parts[4] ?? "", 10);
		const active = parts[5] === "1";
		const cwd = parts.slice(6).join("\t");
		if (!sessionName || !Number.isFinite(windowIndex) || !Number.isFinite(index) || !paneId) continue;
		out.push({
			sessionName,
			windowIndex,
			index,
			paneId,
			pid: Number.isFinite(pid) ? pid : 0,
			active,
			cwd,
		});
	}
	return out;
}

function pickActiveSessionName(userSessions, tmuxSocket) {
	const valid = new Set(userSessions.map((s) => s.name));
	try {
		const raw = runTmux(["list-clients", "-F", "#{session_name}\t#{client_activity}"], tmuxSocket, 2000);
		let bestName = "";
		let bestActivity = -1;
		for (const line of raw.split("\n")) {
			const parts = line.trim().split("\t");
			const name = parts[0] ?? "";
			const activity = Number.parseInt(parts[1] ?? "0", 10);
			if (!valid.has(name)) continue;
			const score = Number.isFinite(activity) ? activity : 0;
			if (score >= bestActivity) {
				bestActivity = score;
				bestName = name;
			}
		}
		if (bestName) return bestName;
	} catch {}
	const attached = userSessions.find((s) => s.attached > 0);
	return attached?.name ?? userSessions[0]?.name ?? "0";
}

function listPoolPaneIds(tmuxSocket) {
	try {
		const raw = runTmux(["list-panes", "-s", "-t", `=${POOL_SESSION}`, "-F", "#{pane_id}"], tmuxSocket, 2000);
		return new Set(
			raw
				.split("\n")
				.map((s) => s.trim())
				.filter(Boolean),
		);
	} catch {
		return new Set();
	}
}

function readTmuxServerPid(tmuxSocket) {
	try {
		return runTmux(["display-message", "-p", "#{pid}"], tmuxSocket, 2000);
	} catch {
		return "";
	}
}

export function saveTmuxWorkspaceSnapshot(opts = {}) {
	const rawSocket = typeof opts.tmuxSocket === "string" ? opts.tmuxSocket.trim() : "";
	if (rawSocket && !isValidTmuxSocket(rawSocket)) {
		return { saved: false, reason: "invalid-socket" };
	}
	const tmuxSocket = rawSocket || undefined;
	const paths = getPaths(opts.agentDir, tmuxSocket);
	pruneOrphanEnvFiles(paths.envDir);

	if (opts.force) {
		runTmuxQuiet(["set-option", "-gu", "@pi_mux_workspace_skip_save"], tmuxSocket, 2000);
	} else {
		if (isRestoringGuardActive(tmuxSocket, paths)) {
			return { saved: false, reason: "restoring" };
		}
		try {
			const socketBase = runTmux(["display-message", "-p", "#{b:socket_path}"], tmuxSocket, 2000);
			if (socketBase && socketBase !== "default") {
				const allowEnv = process.env.PI_MUX_WORKSPACE_ALLOW_CUSTOM_SOCKET === "1";
				let allowOpt = false;
				if (!allowEnv) {
					try {
						allowOpt =
							runTmux(["show-option", "-gqv", "@pi_mux_workspace_allow_socket"], tmuxSocket, 2000) === "1";
					} catch {}
				}
				if (!allowEnv && !allowOpt) {
					return { saved: false, reason: "disallowed-socket" };
				}
			}
		} catch {}
	}

	let rawSessions;
	let rawWindows;
	let rawPanes;
	try {
		rawSessions = listTmuxSessionsRaw(tmuxSocket);
		rawWindows = listTmuxWindowsRaw(tmuxSocket);
		rawPanes = listTmuxPanesRaw(tmuxSocket);
	} catch {
		return { saved: false, reason: "no-tmux" };
	}

	const userSessions = rawSessions.filter((s) => s.name !== POOL_SESSION);
	const userWindows = rawWindows.filter((w) => w.sessionName !== POOL_SESSION);
	if (userSessions.length === 0 || userWindows.length === 0) {
		return { saved: false, reason: "no-windows" };
	}

	const prevSnapshot = readTmuxWorkspaceSnapshot(paths.agentDir);
	const liveHeartbeats = readLiveHeartbeats(paths.heartbeatsDir);
	const hbByPane = new Map(liveHeartbeats.map((hb) => [hb.paneId, hb]));
	const poolPaneIds = listPoolPaneIds(tmuxSocket);
	const archivedSet = readArchivedSessionsSet(paths.agentDir);
	const visibleSessionNorms = new Set();

	let detectedPiLaunch = null;
	const windowsBySession = new Map();
	for (const win of userWindows) {
		const list = windowsBySession.get(win.sessionName) ?? [];
		list.push(win);
		windowsBySession.set(win.sessionName, list);
	}

	const panesByWindow = new Map();
	for (const pane of rawPanes) {
		if (pane.sessionName === POOL_SESSION) continue;
		const key = `${pane.sessionName}\0${pane.windowIndex}`;
		const list = panesByWindow.get(key) ?? [];
		list.push(pane);
		panesByWindow.set(key, list);
	}

	const sessionSnapshots = [];
	for (const sess of userSessions) {
		const wins = (windowsBySession.get(sess.name) ?? []).sort((a, b) => a.index - b.index);
		if (wins.length === 0) continue;
		let activeWindowIndex = wins[0].index;
		const windowSnapshots = [];
		for (const win of wins) {
			if (win.active) activeWindowIndex = win.index;
			const panes = (panesByWindow.get(`${sess.name}\0${win.index}`) ?? []).sort((a, b) => a.index - b.index);
			let activePaneIndex = panes[0]?.index ?? 0;
			const paneSnapshots = [];
			for (const pane of panes) {
				if (pane.active) activePaneIndex = pane.index;
				const hb = hbByPane.get(pane.paneId);
				const procInfo = !hb || !detectedPiLaunch ? inspectPiProcess(pane.pid) : null;
				if (!detectedPiLaunch && procInfo?.launch) {
					detectedPiLaunch = procInfo.launch;
				}
				if (hb || procInfo?.isPi) {
					const candidateFile = hb?.sessionFile ?? procInfo?.sessionFile ?? null;
					const hasRealFile = Boolean(candidateFile && isRestorableSessionFile(candidateFile));
					if (hasRealFile && candidateFile) {
						const norm = canonicalizePath(candidateFile);
						if (norm) visibleSessionNorms.add(norm);
					}
					const preferredCwd = hb?.cwd && existsSync(hb.cwd) ? hb.cwd : pane.cwd;
					paneSnapshots.push({
						index: pane.index,
						kind: "pi",
						cwd: resolveSafeCwd(preferredCwd),
						oldPaneId: pane.paneId,
						sessionFile: hasRealFile ? candidateFile : null,
						...(hb?.label ? { label: hb.label } : {}),
						...(hb?.parentSessionFile ? { parentSessionFile: hb.parentSessionFile } : {}),
						...(hb?.unreadDone ? { unreadDone: true } : {}),
					});
				} else {
					paneSnapshots.push({
						index: pane.index,
						kind: "shell",
						cwd: resolveSafeCwd(pane.cwd),
						oldPaneId: pane.paneId,
						sessionFile: null,
					});
				}
			}
			windowSnapshots.push({
				index: win.index,
				name: win.name,
				automaticRename: win.automaticRename,
				active: win.active,
				activePaneIndex,
				width: win.width,
				height: win.height,
				layout: win.layout,
				panes: paneSnapshots,
			});
		}
		sessionSnapshots.push({
			name: sess.name,
			activeWindowIndex,
			windows: windowSnapshots,
		});
	}

	if (sessionSnapshots.length === 0) {
		return { saved: false, reason: "no-windows" };
	}

	if (!detectedPiLaunch) {
		for (const hb of liveHeartbeats) {
			const procInfo = inspectPiProcess(hb.pid);
			if (procInfo?.launch) {
				detectedPiLaunch = procInfo.launch;
				break;
			}
		}
	}

	const parkedSessions = [];
	const seenParked = new Set();
	const addParked = (entry) => {
		if (!entry || typeof entry.sessionFile !== "string") return;
		if (!isRestorableSessionFile(entry.sessionFile)) return;
		if (isArchived(archivedSet, entry.sessionFile)) return;
		const norm = canonicalizePath(entry.sessionFile) || entry.sessionFile;
		if (visibleSessionNorms.has(norm) || seenParked.has(norm)) return;
		seenParked.add(norm);
		parkedSessions.push({
			sessionFile: entry.sessionFile,
			cwd: resolveSafeCwd(entry.cwd),
			...(entry.label ? { label: entry.label } : {}),
			...(entry.parentSessionFile ? { parentSessionFile: entry.parentSessionFile } : {}),
			...(entry.unreadDone ? { unreadDone: true } : {}),
		});
	};

	for (const hb of liveHeartbeats) {
		if (!poolPaneIds.has(hb.paneId)) continue;
		addParked(hb);
	}
	for (const dormant of readDormantSessions(paths.agentDir)) {
		addParked(dormant);
	}

	const prevSafeEnv =
		prevSnapshot?.safeEnv && typeof prevSnapshot.safeEnv === "object" ? collectSafeEnv(prevSnapshot.safeEnv) : {};
	const mergedSafeEnv = { ...prevSafeEnv, ...collectSafeEnv(process.env) };
	const piLaunch = opts.piLaunch ?? detectedPiLaunch ?? resolvePiLaunchFallback(prevSnapshot?.piLaunch);

	const snapshot = {
		version: 1,
		savedAt: Date.now(),
		activeSessionName: pickActiveSessionName(userSessions, tmuxSocket),
		piLaunch,
		safeEnv: mergedSafeEnv,
		sessions: sessionSnapshots,
		parkedSessions,
	};

	if (
		!opts.force &&
		prevSnapshot &&
		JSON.stringify({ ...prevSnapshot, savedAt: 0 }) === JSON.stringify({ ...snapshot, savedAt: 0 })
	) {
		return { saved: true, snapshot: prevSnapshot };
	}

	writeFileAtomic0600(paths.workspacePath, `${JSON.stringify(snapshot, null, 2)}\n`);
	return { saved: true, snapshot };
}

export function scheduleTmuxWorkspaceSave(opts = {}) {
	const rawSocket = typeof opts.tmuxSocket === "string" ? opts.tmuxSocket.trim() : "";
	if (rawSocket && !isValidTmuxSocket(rawSocket)) {
		return { scheduled: false, reason: "invalid-socket" };
	}
	const tmuxSocket = rawSocket || undefined;
	const paths = getPaths(opts.agentDir, tmuxSocket);
	const debounceMs =
		typeof opts.debounceMs === "number" && Number.isFinite(opts.debounceMs) && opts.debounceMs >= 0
			? Math.floor(opts.debounceMs)
			: DEFAULT_DEBOUNCE_MS;

	ensurePrivateDir(paths.root);
	try {
		writeFileAtomic0600(paths.saveSeqPath, String(Date.now()));
	} catch {}

	const pendingMarker = `${process.pid} pending`;
	const acquired = tryAcquireLockAtomic(paths.savePidPath, pendingMarker, (st, lockPath) => {
		try {
			const recorded = readFileSync(lockPath, "utf8").trim();
			if (recorded.endsWith(" pending")) {
				return Date.now() - st.mtimeMs >= SAVE_PID_PENDING_STALE_MS;
			}
			const pid = Number.parseInt(recorded, 10);
			return !(isPidAlive(pid) && isNodeProcess(pid));
		} catch {
			return true;
		}
	});
	if (!acquired) {
		return { scheduled: false, reason: "already-scheduled" };
	}

	const args = [
		SCRIPT_PATH,
		"save-worker",
		"--agent-dir",
		paths.agentDir,
		"--debounce-ms",
		String(debounceMs),
		"--launcher-pid",
		String(process.pid),
	];
	if (tmuxSocket) {
		args.push("--tmux-socket", tmuxSocket);
	}
	if (opts.piLaunch?.command) {
		args.push("--pi-cmd", opts.piLaunch.command);
		if (Array.isArray(opts.piLaunch.args) && opts.piLaunch.args.length > 0) {
			args.push("--pi-args-json", JSON.stringify(opts.piLaunch.args));
		}
	}

	let child;
	try {
		child = spawn(process.execPath, args, {
			detached: true,
			stdio: "ignore",
		});
	} catch {
		try {
			unlinkSync(paths.savePidPath);
		} catch {}
		return { scheduled: false, reason: "spawn-failed" };
	}
	if (!child.pid) {
		try {
			unlinkSync(paths.savePidPath);
		} catch {}
		return { scheduled: false, reason: "spawn-failed" };
	}
	try {
		writeFileAtomic0600(paths.savePidPath, String(child.pid));
	} catch {}
	child.unref();
	return { scheduled: true };
}

function readSaveSeqMs(saveSeqPath, fallback) {
	try {
		const parsed = Number.parseInt(readFileSync(saveSeqPath, "utf8").trim(), 10);
		if (Number.isFinite(parsed) && parsed > 0) return parsed;
	} catch {}
	return fallback;
}

async function runSaveWorker(opts) {
	const paths = getPaths(opts.agentDir, opts.tmuxSocket);
	const debounceMs = opts.debounceMs ?? DEFAULT_DEBOUNCE_MS;
	const initialServerPid = readTmuxServerPid(opts.tmuxSocket);
	try {
		if (!initialServerPid) return;
		for (let pass = 0; pass < 2; pass++) {
			const startedAt = Date.now();
			while (true) {
				const seqMs = readSaveSeqMs(paths.saveSeqPath, startedAt);
				const now = Date.now();
				const quietFor = now - seqMs;
				const elapsed = now - startedAt;
				if (quietFor >= debounceMs || elapsed >= MAX_DEBOUNCE_WAIT_MS) break;
				const remainingQuiet = debounceMs - quietFor;
				const remainingMax = MAX_DEBOUNCE_WAIT_MS - elapsed;
				const sleepMs = Math.max(40, Math.min(remainingQuiet, remainingMax));
				await new Promise((r) => setTimeout(r, sleepMs));
			}
			const currentServerPid = readTmuxServerPid(opts.tmuxSocket);
			if (!currentServerPid || currentServerPid !== initialServerPid) break;
			const handledSeq = readSaveSeqMs(paths.saveSeqPath, startedAt);
			saveTmuxWorkspaceSnapshot({
				agentDir: paths.agentDir,
				tmuxSocket: opts.tmuxSocket,
				piLaunch: opts.piLaunch,
			});
			const latestSeq = readSaveSeqMs(paths.saveSeqPath, handledSeq);
			if (latestSeq <= handledSeq) break;
		}
	} finally {
		try {
			const recorded = readFileSync(paths.savePidPath, "utf8").trim();
			const pendingOwner = opts.launcherPid ? `${opts.launcherPid} pending` : "";
			if (recorded === String(process.pid) || (pendingOwner && recorded === pendingOwner)) {
				unlinkSync(paths.savePidPath);
			}
		} catch {}
	}
}

function selectPaneByLogicalIndex(winId, targetIndex, tmuxSocket) {
	try {
		const out = runTmux(["list-panes", "-t", winId, "-F", "#{pane_index}\t#{pane_id}"], tmuxSocket, 2000);
		const lines = out
			.split("\n")
			.map((line) => line.trim())
			.filter(Boolean);
		const match = lines.find((line) => {
			const tab = line.indexOf("\t");
			return tab > 0 && Number.parseInt(line.slice(0, tab), 10) === targetIndex;
		});
		if (match) {
			const paneId = match.slice(match.indexOf("\t") + 1).trim();
			if (paneId) runTmuxQuiet(["select-pane", "-t", paneId], tmuxSocket, 2000);
		}
	} catch {}
}

function buildPaneSpawnSpec(pane, ctx) {
	const safeCwd = resolveSafeCwd(pane.cwd);
	if (pane.kind !== "pi") {
		return { cwd: safeCwd, envArgs: [], argv: [], envFile: null, oldDraftPath: null, handoffPath: null };
	}

	const mergedEnv = {
		...collectMuxEnvVars(ctx.safeEnv),
		...collectMuxEnvVars(process.env),
	};
	const envFile = writeMuxEnvFile(ctx.paths.envDir, mergedEnv);
	const envArgs = ["-e", `PI_MUX_ENV_FILE=${envFile}`, "-e", `PI_MUX_AGENT_DIR=${ctx.paths.agentDir}`];
	if (ctx.tmuxSocket) {
		envArgs.push("-e", `PI_MUX_TMUX_SOCKET=${ctx.tmuxSocket}`);
	}
	if (ctx.allowCustomSocket) {
		envArgs.push("-e", "PI_MUX_WORKSPACE_ALLOW_CUSTOM_SOCKET=1");
	}
	envArgs.push(...collectSafeMuxEnvArgs(mergedEnv));

	let sessionArgs = [];
	let oldDraftPath = null;
	let handoffPath = null;
	if (pane.sessionFile && isRestorableSessionFile(pane.sessionFile)) {
		sessionArgs = ["--session", pane.sessionFile];
	} else if (pane.oldPaneId) {
		const candidatePath = join(ctx.paths.draftsDir, `pane_${sanitizePaneId(pane.oldPaneId)}.json`);
		if (existsSync(candidatePath)) {
			try {
				const raw = readFileSync(candidatePath, "utf8");
				const parsed = JSON.parse(raw);
				const hasRestorableSession =
					typeof parsed?.sessionFile === "string" && isRestorableSessionFile(parsed.sessionFile);
				const hasText = typeof parsed?.text === "string" && parsed.text.length > 0;
				const cwdMatches =
					typeof parsed?.cwd === "string" && canonicalizePath(parsed.cwd) === canonicalizePath(safeCwd);
				if (!hasRestorableSession && hasText && cwdMatches) {
					ensurePrivateDir(ctx.paths.draftsDir);
					const nextHandoff = join(ctx.paths.draftsDir, `handoff_${randomUUID()}.json`);
					writeFileAtomic0600(nextHandoff, raw);
					oldDraftPath = candidatePath;
					handoffPath = nextHandoff;
					envArgs.push("-e", `PI_MUX_RESTORE_PANE_DRAFT=${nextHandoff}`);
				}
			} catch {}
		}
	}

	const argv = [process.execPath, ctx.runnerPath, ctx.piLaunch.command, ...(ctx.piLaunch.args ?? []), ...sessionArgs];
	return { cwd: safeCwd, envArgs, argv, envFile, oldDraftPath, handoffPath };
}

function runTmuxWithCleanup(baseArgs, spec, tmuxSocket) {
	try {
		const out = runTmux(buildTmuxPaneCommandArgs(baseArgs, spec), tmuxSocket, 5000);
		if (spec.oldDraftPath) {
			try {
				unlinkSync(spec.oldDraftPath);
			} catch {}
		}
		return out;
	} catch (err) {
		if (spec.envFile) {
			try {
				unlinkSync(spec.envFile);
			} catch {}
		}
		if (spec.handoffPath) {
			try {
				unlinkSync(spec.handoffPath);
			} catch {}
		}
		throw err;
	}
}

function finalizeWindow(winId, win, tmuxSocket) {
	if (Array.isArray(win.panes) && win.panes.length > 1 && typeof win.layout === "string" && win.layout.trim()) {
		runTmuxQuiet(["select-layout", "-t", winId, win.layout.trim()], tmuxSocket, 3000);
	}
	if (win.automaticRename === false && typeof win.name === "string" && win.name.length > 0) {
		runTmuxQuiet(["rename-window", "-t", winId, win.name], tmuxSocket, 2000);
		runTmuxQuiet(["set-window-option", "-t", winId, "automatic-rename", "off"], tmuxSocket, 2000);
	}
	if (Number.isFinite(win.activePaneIndex)) {
		selectPaneByLogicalIndex(winId, win.activePaneIndex, tmuxSocket);
	}
}

function populateWindowPanes(winId, restPanes, win, spawnCtx) {
	let count = 0;
	let prevPaneId = winId;
	if (restPanes.length > 0) {
		try {
			const panesOut = runTmux(["list-panes", "-t", winId, "-F", "#{pane_id}"], spawnCtx.tmuxSocket, 2000);
			const last = panesOut
				.split("\n")
				.map((s) => s.trim())
				.filter(Boolean)
				.pop();
			if (last) prevPaneId = last;
		} catch {}
	}
	for (const pane of restPanes) {
		const spec = buildPaneSpawnSpec(pane, spawnCtx);
		const createdPaneId = runTmuxWithCleanup(
			["split-window", "-d", "-P", "-F", "#{pane_id}", "-t", prevPaneId],
			spec,
			spawnCtx.tmuxSocket,
		);
		if (createdPaneId) prevPaneId = createdPaneId;
		count += 1;
	}
	finalizeWindow(winId, win, spawnCtx.tmuxSocket);
	return count;
}

function buildTmuxPaneCommandArgs(baseArgs, spec) {
	if (spec.argv.length === 0) {
		return [...baseArgs, "-c", spec.cwd];
	}
	return [...baseArgs, "-c", spec.cwd, ...spec.envArgs, "--", ...spec.argv];
}

function filterLivePaneCopies(panes, liveSessionNorms, skipLive) {
	if (!skipLive || liveSessionNorms.size === 0) return panes;
	return panes.filter((pane) => {
		if (pane?.kind !== "pi" || !pane.sessionFile || !isRestorableSessionFile(pane.sessionFile)) return true;
		return !liveSessionNorms.has(canonicalizePath(pane.sessionFile));
	});
}

function fallbackShellPane() {
	return { index: 0, kind: "shell", cwd: homedir(), oldPaneId: "", sessionFile: null };
}

export function restoreTmuxWorkspaceSnapshot(opts = {}) {
	const tmuxSocket = opts.tmuxSocket?.trim() || undefined;
	const paths = getPaths(opts.agentDir, tmuxSocket);
	const snapshot = readTmuxWorkspaceSnapshot(paths.agentDir);
	if (!snapshot || !Array.isArray(snapshot.sessions) || snapshot.sessions.length === 0) {
		return { restored: false, reason: "no-snapshot" };
	}

	const validSessions = snapshot.sessions.filter((s) => s?.name && Array.isArray(s.windows) && s.windows.length > 0);
	if (validSessions.length === 0) {
		return { restored: false, reason: "no-snapshot" };
	}

	const acquiredRestoreLock = tryAcquireLockAtomic(
		paths.restoreLockPath,
		String(Date.now()),
		(st) => Date.now() - st.mtimeMs >= RESTORE_LOCK_STALE_MS,
	);
	if (!acquiredRestoreLock) {
		return { restored: false, reason: "already-restoring" };
	}

	let existingSessions = [];
	try {
		existingSessions = listTmuxSessionsRaw(tmuxSocket).filter((s) => s.name !== POOL_SESSION);
	} catch {
		try {
			rmSync(paths.restoreLockPath, { force: true });
		} catch {}
		return { restored: false, reason: "no-tmux" };
	}

	const existingWindowIndicesBySession = new Map();
	if (!opts.replaceBootSession) {
		try {
			for (const w of listTmuxWindowsRaw(tmuxSocket)) {
				if (w.sessionName === POOL_SESSION) continue;
				const set = existingWindowIndicesBySession.get(w.sessionName) ?? new Set();
				set.add(w.index);
				existingWindowIndicesBySession.set(w.sessionName, set);
			}
		} catch {}
	}

	runTmuxQuiet(["set-option", "-gu", "@pi_mux_workspace_skip_save"], tmuxSocket, 2000);
	runTmuxQuiet(["set-option", "-g", "@pi_mux_workspace_restoring", "1"], tmuxSocket, 2000);
	runTmuxQuiet(["set-option", "-g", "@pi_mux_workspace_restored", "1"], tmuxSocket, 2000);
	runTmuxQuiet(
		["set-option", "-g", "@pi_mux_workspace_grace_until", String(Date.now() + RESTORE_GRACE_MS)],
		tmuxSocket,
		2000,
	);

	let sessionsRestored = 0;
	let windowsRestored = 0;
	let panesRestored = 0;
	let dormantCount = 0;

	try {
		const archivedSet = readArchivedSessionsSet(paths.agentDir);
		const liveSessionNorms = new Set(
			readLiveHeartbeats(paths.heartbeatsDir)
				.map((hb) => canonicalizePath(hb.sessionFile))
				.filter(Boolean),
		);
		const visibleSessionNorms = new Set();
		for (const sess of validSessions) {
			for (const win of sess.windows) {
				for (const pane of win.panes ?? []) {
					if (pane?.sessionFile && isRestorableSessionFile(pane.sessionFile)) {
						visibleSessionNorms.add(canonicalizePath(pane.sessionFile));
					}
				}
			}
		}

		const dormantEntries = normalizeDormantList(snapshot.parkedSessions ?? [], archivedSet).filter((entry) => {
			const norm = canonicalizePath(entry.sessionFile);
			return !visibleSessionNorms.has(norm) && (opts.replaceBootSession || !liveSessionNorms.has(norm));
		});
		writeDormantSessions(paths.agentDir, dormantEntries);
		dormantCount = dormantEntries.length;

		const spawnCtx = {
			paths,
			tmuxSocket,
			runnerPath: opts.runnerPath ?? DEFAULT_RUNNER_PATH,
			piLaunch: opts.piLaunch ?? resolvePiLaunchFallback(snapshot.piLaunch),
			safeEnv: snapshot.safeEnv && typeof snapshot.safeEnv === "object" ? collectSafeEnv(snapshot.safeEnv) : {},
			allowCustomSocket: Boolean(opts.allowCustomSocket || process.env.PI_MUX_WORKSPACE_ALLOW_CUSTOM_SOCKET === "1"),
		};

		const existingNames = new Set(existingSessions.map((s) => s.name));
		const skipLivePanes = !opts.replaceBootSession;

		let reusedSession = null;
		let primarySnap = null;
		if (opts.replaceBootSession && existingSessions.length > 0) {
			reusedSession = existingSessions[0];
			primarySnap =
				validSessions.find((s) => s.name === reusedSession.name) ??
				validSessions.find((s) => s.name === "0") ??
				validSessions[0];
		}

		if (reusedSession && primarySnap) {
			const targetName = primarySnap.name;
			if (targetName !== reusedSession.name && !existingNames.has(targetName)) {
				runTmuxQuiet(["rename-session", "-t", `=${reusedSession.name}`, targetName], tmuxSocket, 2000);
				existingNames.delete(reusedSession.name);
				existingNames.add(targetName);
			}
			const sessionRef = existingNames.has(targetName) ? targetName : reusedSession.name;
			const bootWinId = runTmux(
				["display-message", "-t", `=${sessionRef}:`, "-p", "#{window_id}"],
				tmuxSocket,
				2000,
			);
			const bootWinIdxRaw = runTmux(["display-message", "-t", bootWinId, "-p", "#{window_index}"], tmuxSocket, 2000);
			runTmuxQuiet(["move-window", "-s", bootWinId, "-t", `=${sessionRef}:9999`], tmuxSocket, 2000);
			let createdInPrimary = 0;
			try {
				const sortedWins = [...primarySnap.windows].sort((a, b) => a.index - b.index);
				for (const win of sortedWins) {
					const sortedPanes = [...(win.panes ?? [])].sort((a, b) => a.index - b.index);
					const firstPane = sortedPanes[0] ?? fallbackShellPane();
					const winId = runTmuxWithCleanup(
						["new-window", "-d", "-P", "-F", "#{window_id}", "-t", `=${sessionRef}:${win.index}`],
						buildPaneSpawnSpec(firstPane, spawnCtx),
						tmuxSocket,
					);
					createdInPrimary += 1;
					panesRestored += 1 + populateWindowPanes(winId, sortedPanes.slice(1), win, spawnCtx);
					windowsRestored += 1;
				}
				runTmuxQuiet(["select-window", "-t", `=${sessionRef}:${primarySnap.activeWindowIndex}`], tmuxSocket, 2000);
			} finally {
				if (createdInPrimary > 0) {
					runTmuxQuiet(["kill-window", "-t", bootWinId], tmuxSocket, 2000);
				} else {
					runTmuxQuiet(
						["move-window", "-s", bootWinId, "-t", `=${sessionRef}:${bootWinIdxRaw || "0"}`],
						tmuxSocket,
						2000,
					);
				}
			}
			sessionsRestored += 1;
		}

		for (const sess of validSessions) {
			if (primarySnap && sess.name === primarySnap.name) continue;
			const sortedWins = [...sess.windows].sort((a, b) => a.index - b.index);

			if (existingNames.has(sess.name)) {
				if (opts.replaceBootSession) continue;
				const usedIndices = existingWindowIndicesBySession.get(sess.name) ?? new Set();
				let addedWin = false;
				for (const win of sortedWins) {
					if (usedIndices.has(win.index)) continue;
					const sortedPanes = filterLivePaneCopies(
						[...(win.panes ?? [])].sort((a, b) => a.index - b.index),
						liveSessionNorms,
						skipLivePanes,
					);
					if (sortedPanes.length === 0) continue;
					const winId = runTmuxWithCleanup(
						["new-window", "-d", "-P", "-F", "#{window_id}", "-t", `=${sess.name}:${win.index}`],
						buildPaneSpawnSpec(sortedPanes[0], spawnCtx),
						tmuxSocket,
					);
					panesRestored += 1 + populateWindowPanes(winId, sortedPanes.slice(1), win, spawnCtx);
					windowsRestored += 1;
					addedWin = true;
				}
				if (addedWin) sessionsRestored += 1;
				continue;
			}

			const preparedWins = sortedWins
				.map((win) => ({
					win,
					panes: filterLivePaneCopies(
						[...(win.panes ?? [])].sort((a, b) => a.index - b.index),
						liveSessionNorms,
						skipLivePanes,
					),
				}))
				.filter((item) => item.panes.length > 0 || !skipLivePanes);
			if (preparedWins.length === 0) continue;

			const firstItem = preparedWins[0];
			const firstWin = firstItem.win;
			const firstPanes = firstItem.panes.length > 0 ? firstItem.panes : [fallbackShellPane()];
			const width = Math.max(40, Number.isFinite(firstWin.width) && firstWin.width > 0 ? firstWin.width : 160);
			const height = Math.max(12, Number.isFinite(firstWin.height) && firstWin.height > 0 ? firstWin.height : 40);
			const firstWinId = runTmuxWithCleanup(
				[
					"new-session",
					"-d",
					"-P",
					"-F",
					"#{window_id}",
					"-s",
					sess.name,
					"-x",
					String(width),
					"-y",
					String(height),
				],
				buildPaneSpawnSpec(firstPanes[0], spawnCtx),
				tmuxSocket,
			);
			const curIdxRaw = runTmux(["display-message", "-t", firstWinId, "-p", "#{window_index}"], tmuxSocket, 2000);
			if (curIdxRaw !== String(firstWin.index)) {
				runTmuxQuiet(["move-window", "-s", firstWinId, "-t", `=${sess.name}:${firstWin.index}`], tmuxSocket, 2000);
			}
			panesRestored += 1 + populateWindowPanes(firstWinId, firstPanes.slice(1), firstWin, spawnCtx);
			windowsRestored += 1;

			for (let w = 1; w < preparedWins.length; w++) {
				const { win, panes } = preparedWins[w];
				const safePanes = panes.length > 0 ? panes : [fallbackShellPane()];
				const winId = runTmuxWithCleanup(
					["new-window", "-d", "-P", "-F", "#{window_id}", "-t", `=${sess.name}:${win.index}`],
					buildPaneSpawnSpec(safePanes[0], spawnCtx),
					tmuxSocket,
				);
				panesRestored += 1 + populateWindowPanes(winId, safePanes.slice(1), win, spawnCtx);
				windowsRestored += 1;
			}

			runTmuxQuiet(["select-window", "-t", `=${sess.name}:${sess.activeWindowIndex}`], tmuxSocket, 2000);
			existingNames.add(sess.name);
			sessionsRestored += 1;
		}

		if (opts.replaceBootSession && snapshot.activeSessionName && existingNames.has(snapshot.activeSessionName)) {
			runTmuxQuiet(["switch-client", "-t", `=${snapshot.activeSessionName}`], tmuxSocket, 2000);
		}
		return { restored: true, sessionsRestored, windowsRestored, panesRestored, dormantCount };
	} finally {
		try {
			rmSync(paths.restoreLockPath, { force: true });
		} catch {}
		runTmuxQuiet(["set-option", "-gu", "@pi_mux_workspace_restoring"], tmuxSocket, 2000);
	}
}

export function clearTmuxWorkspaceSnapshot(agentDir) {
	const paths = getPaths(agentDir);
	try {
		rmSync(paths.workspacePath, { force: true });
	} catch {}
	try {
		rmSync(paths.dormantSessionsPath, { force: true });
	} catch {}
	notifySwapSeq(paths);
}

function handleOnNewSession(opts = {}) {
	const tmuxSocket = opts.tmuxSocket?.trim() || undefined;
	const paths = getPaths(opts.agentDir);

	let socketBase = "";
	try {
		socketBase = runTmux(["display-message", "-p", "#{b:socket_path}"], tmuxSocket, 2000);
	} catch {
		return;
	}
	let allowCustom = process.env.PI_MUX_WORKSPACE_ALLOW_CUSTOM_SOCKET === "1" || Boolean(opts.allowCustomSocket);
	if (!allowCustom) {
		try {
			allowCustom = runTmux(["show-option", "-gqv", "@pi_mux_workspace_allow_socket"], tmuxSocket, 2000) === "1";
		} catch {}
	}
	if (socketBase !== "default" && !allowCustom) {
		return;
	}

	let alreadyRestored = false;
	try {
		alreadyRestored = runTmux(["show-option", "-gqv", "@pi_mux_workspace_restored"], tmuxSocket, 2000) === "1";
	} catch {}
	if (alreadyRestored) {
		scheduleTmuxWorkspaceSave({ agentDir: paths.agentDir, tmuxSocket });
		return;
	}

	let userSessions = [];
	try {
		userSessions = listTmuxSessionsRaw(tmuxSocket).filter((s) => s.name !== POOL_SESSION);
	} catch {
		return;
	}
	if (userSessions.length === 1 && userSessions[0].name === "0" && userSessions[0].attached >= 1) {
		let winCount = 0;
		let paneCount = 0;
		let startCmd = "nonempty";
		try {
			const meta = runTmux(
				["display-message", "-t", "=0:", "-p", "#{session_windows}\t#{window_panes}\t#{pane_start_command}"],
				tmuxSocket,
				2000,
			);
			const parts = meta.split("\t");
			winCount = Number.parseInt(parts[0] ?? "0", 10);
			paneCount = Number.parseInt(parts[1] ?? "0", 10);
			startCmd = parts.slice(2).join("\t").trim();
		} catch {}
		if (winCount === 1 && paneCount === 1 && startCmd === "") {
			restoreTmuxWorkspaceSnapshot({
				agentDir: paths.agentDir,
				tmuxSocket,
				allowCustomSocket: allowCustom,
				replaceBootSession: true,
			});
			runTmuxQuiet(["set-option", "-g", "@pi_mux_workspace_restored", "1"], tmuxSocket, 2000);
			return;
		}
	}

	runTmuxQuiet(["set-option", "-g", "@pi_mux_workspace_restored", "1"], tmuxSocket, 2000);
	if (readTmuxWorkspaceSnapshot(paths.agentDir)) {
		runTmuxQuiet(["set-option", "-g", "@pi_mux_workspace_skip_save", "1"], tmuxSocket, 2000);
		return;
	}
	scheduleTmuxWorkspaceSave({ agentDir: paths.agentDir, tmuxSocket });
}

function shSingleQuote(str) {
	return `'${String(str).replaceAll("'", "'\\''")}'`;
}

export function tmuxDoubleQuote(str, escapeHash = true) {
	let escaped = String(str).replace(/\\/g, "\\\\").replace(/"/g, '\\"').replace(/\$/g, "\\$");
	if (escapeHash) {
		escaped = escaped.replace(/#/g, "##");
	}
	return `"${escaped}"`;
}

function buildHookAction(event, opts = {}) {
	const nodeExec = opts.nodeExec ?? process.execPath;
	const scriptPath = opts.scriptPath ?? SCRIPT_PATH;
	const subArgs = event === "after-new-session" ? ["on-new-session"] : ["save", "--debounced"];
	if (opts.agentDir) subArgs.push("--agent-dir", opts.agentDir);
	if (opts.tmuxSocket) subArgs.push("--tmux-socket", opts.tmuxSocket);
	const shCmd = [nodeExec, scriptPath, ...subArgs].map(shSingleQuote).join(" ");
	const innerCmd = `run-shell -b ${tmuxDoubleQuote(shCmd, true)}`;
	const guardExpr = event === "after-new-session" ? NEW_SESSION_GUARD_EXPR : SAVE_HOOK_GUARD_EXPR;
	return `if-shell -F ${tmuxDoubleQuote(guardExpr, false)} ${tmuxDoubleQuote(innerCmd, false)}`;
}

function renderTmuxConfBlock(opts = {}) {
	const lines = [TMUX_CONF_START_MARKER];
	if (opts.allowCustomSocket) {
		lines.push("set-option -g @pi_mux_workspace_allow_socket 1");
	}
	for (const event of WORKSPACE_HOOK_EVENTS) {
		const action = buildHookAction(event, opts);
		lines.push(`set-hook -g ${event} ${tmuxDoubleQuote(action, false)}`);
	}
	lines.push(TMUX_CONF_END_MARKER);
	return lines.join("\n");
}

export function resolveTmuxConfPath(homeDir = homedir()) {
	const dotTmuxConf = join(homeDir, ".tmux.conf");
	if (existsSync(dotTmuxConf)) return dotTmuxConf;
	return join(homeDir, ".config", "tmux", "tmux.conf");
}

function hasInstalledBlock(content) {
	return content.includes(TMUX_CONF_START_MARKER) && content.includes(TMUX_CONF_END_MARKER);
}

export function installTmuxConfBlock(opts = {}) {
	const confPath = resolveTmuxConfPath(opts.homeDir);
	mkdirSync(dirname(confPath), { recursive: true, mode: 0o755 });
	const block = renderTmuxConfBlock(opts);
	const existing = existsSync(confPath) ? readFileSync(confPath, "utf8") : "";
	let next = "";
	if (hasInstalledBlock(existing)) {
		const start = existing.indexOf(TMUX_CONF_START_MARKER);
		const end = existing.indexOf(TMUX_CONF_END_MARKER);
		if (end >= start) {
			next = `${existing.slice(0, start)}${block}${existing.slice(end + TMUX_CONF_END_MARKER.length)}`;
		} else {
			next = `${existing.trimEnd()}\n\n${block}\n`;
		}
	} else if (existing.trim().length > 0) {
		next = `${existing.trimEnd()}\n\n${block}\n`;
	} else {
		next = `${block}\n`;
	}
	if (next === existing) {
		return { path: confPath, updated: false };
	}
	writeFileSync(confPath, next, { encoding: "utf8", mode: 0o644 });
	return { path: confPath, updated: true };
}

export function uninstallTmuxConfBlock(opts = {}) {
	const confPath = resolveTmuxConfPath(opts.homeDir);
	if (!existsSync(confPath)) return { path: confPath, removed: false };
	const existing = readFileSync(confPath, "utf8");
	if (!hasInstalledBlock(existing)) return { path: confPath, removed: false };
	const start = existing.indexOf(TMUX_CONF_START_MARKER);
	const end = existing.indexOf(TMUX_CONF_END_MARKER);
	if (end < start) return { path: confPath, removed: false };
	const before = existing.slice(0, start).replace(/\n+$/, "");
	const after = existing.slice(end + TMUX_CONF_END_MARKER.length).replace(/^\n+/, "");
	const next = before && after ? `${before}\n\n${after}` : before ? `${before}\n` : after;
	writeFileSync(confPath, next, { encoding: "utf8", mode: 0o644 });
	return { path: confPath, removed: true };
}

export function installLiveTmuxHooks(opts = {}) {
	const tmuxSocket = opts.tmuxSocket?.trim() || undefined;
	try {
		runTmux(["list-sessions"], tmuxSocket, 2000);
	} catch {
		return { installed: false, reason: "no-tmux" };
	}
	if (opts.allowCustomSocket) {
		runTmuxQuiet(["set-option", "-g", "@pi_mux_workspace_allow_socket", "1"], tmuxSocket, 2000);
	}
	for (const event of WORKSPACE_HOOK_EVENTS) {
		const action = buildHookAction(event, opts);
		runTmuxQuiet(["set-hook", "-g", event, action], tmuxSocket, 2000);
	}
	return { installed: true };
}

export function getTmuxWorkspaceStatus(opts = {}) {
	const paths = getPaths(opts.agentDir);
	const tmuxConfPath = resolveTmuxConfPath(opts.homeDir);
	const tmuxConfInstalled = existsSync(tmuxConfPath) && hasInstalledBlock(readFileSync(tmuxConfPath, "utf8"));
	const snapshot = readTmuxWorkspaceSnapshot(paths.agentDir);
	const dormant = readDormantSessions(paths.agentDir);
	const sessions = (snapshot?.sessions ?? []).map((s) => ({
		name: s.name,
		windows: Array.isArray(s.windows) ? s.windows.length : 0,
		panes: Array.isArray(s.windows)
			? s.windows.reduce((sum, w) => sum + (Array.isArray(w.panes) ? w.panes.length : 0), 0)
			: 0,
	}));
	return {
		tmuxConfPath,
		tmuxConfInstalled,
		workspacePath: paths.workspacePath,
		hasSnapshot: Boolean(snapshot),
		savedAt: snapshot?.savedAt ?? null,
		sessionCount: sessions.length,
		windowCount: sessions.reduce((sum, s) => sum + s.windows, 0),
		paneCount: sessions.reduce((sum, s) => sum + s.panes, 0),
		parkedCount: Array.isArray(snapshot?.parkedSessions) ? snapshot.parkedSessions.length : 0,
		dormantCount: dormant.length,
		sessions,
	};
}

function parseCliFlags(argv) {
	const out = {
		debounced: false,
		force: false,
		json: false,
		allowCustomSocket: false,
		agentDir: undefined,
		tmuxSocket: undefined,
		homeDir: undefined,
		debounceMs: DEFAULT_DEBOUNCE_MS,
		launcherPid: undefined,
		piCmd: undefined,
		piArgs: [],
	};
	for (let i = 0; i < argv.length; i++) {
		const arg = argv[i];
		if (arg === "--debounced") out.debounced = true;
		else if (arg === "--force") out.force = true;
		else if (arg === "--json") out.json = true;
		else if (arg === "--allow-custom-socket") out.allowCustomSocket = true;
		else if (arg === "--agent-dir" && argv[i + 1]) out.agentDir = argv[++i];
		else if (arg === "--tmux-socket" && argv[i + 1]) out.tmuxSocket = argv[++i];
		else if (arg === "--home-dir" && argv[i + 1]) out.homeDir = argv[++i];
		else if (arg === "--debounce-ms" && argv[i + 1]) {
			const parsed = Number.parseInt(argv[++i], 10);
			if (Number.isFinite(parsed) && parsed >= 0) out.debounceMs = parsed;
		} else if (arg === "--launcher-pid" && argv[i + 1]) {
			const parsed = Number.parseInt(argv[++i], 10);
			if (Number.isInteger(parsed) && parsed > 0) out.launcherPid = parsed;
		} else if (arg === "--pi-cmd" && argv[i + 1]) out.piCmd = argv[++i];
		else if (arg === "--pi-args-json" && argv[i + 1]) {
			try {
				const parsed = JSON.parse(argv[++i]);
				if (Array.isArray(parsed)) out.piArgs = parsed.filter((x) => typeof x === "string");
			} catch {}
		}
	}
	return out;
}

async function runCli() {
	const [cmd = "status", ...rest] = process.argv.slice(2);
	const flags = parseCliFlags(rest);
	const piLaunch = flags.piCmd ? { command: flags.piCmd, args: flags.piArgs } : undefined;
	const tmuxSocket = flags.tmuxSocket ?? (process.env.PI_MUX_TMUX_SOCKET?.trim() || undefined);

	if (cmd === "save") {
		if (flags.debounced) {
			const res = scheduleTmuxWorkspaceSave({
				agentDir: flags.agentDir,
				tmuxSocket,
				debounceMs: flags.debounceMs,
				piLaunch,
			});
			if (flags.json) process.stdout.write(`${JSON.stringify(res)}\n`);
			return;
		}
		const res = saveTmuxWorkspaceSnapshot({
			agentDir: flags.agentDir,
			tmuxSocket,
			force: flags.force,
			piLaunch,
		});
		if (flags.json) {
			process.stdout.write(`${JSON.stringify({ saved: res.saved, reason: res.reason })}\n`);
		} else if (res.saved && res.snapshot) {
			const wins = res.snapshot.sessions.reduce((sum, s) => sum + s.windows.length, 0);
			const panes = res.snapshot.sessions.reduce(
				(sum, s) => sum + s.windows.reduce((wSum, w) => wSum + w.panes.length, 0),
				0,
			);
			process.stdout.write(
				`Saved tmux workspace (${res.snapshot.sessions.length} sessions, ${wins} windows, ${panes} panes, ${res.snapshot.parkedSessions.length} parked)\n`,
			);
		} else {
			process.stdout.write(`Skipped workspace save (${res.reason ?? "unknown"})\n`);
		}
		return;
	}

	if (cmd === "save-worker") {
		await runSaveWorker({
			agentDir: flags.agentDir,
			tmuxSocket,
			debounceMs: flags.debounceMs,
			launcherPid: flags.launcherPid,
			piLaunch,
		});
		return;
	}

	if (cmd === "on-new-session") {
		handleOnNewSession({
			agentDir: flags.agentDir,
			tmuxSocket,
			allowCustomSocket: flags.allowCustomSocket,
		});
		return;
	}

	if (cmd === "restore") {
		const res = restoreTmuxWorkspaceSnapshot({
			agentDir: flags.agentDir,
			tmuxSocket,
			piLaunch,
			allowCustomSocket: flags.allowCustomSocket,
		});
		if (flags.json) process.stdout.write(`${JSON.stringify(res)}\n`);
		else if (res.restored) {
			process.stdout.write(
				`Restored tmux workspace (${res.sessionsRestored} sessions, ${res.windowsRestored} windows, ${res.panesRestored} panes, ${res.dormantCount} dormant)\n`,
			);
		} else {
			process.stdout.write(`Skipped workspace restore (${res.reason ?? "unknown"})\n`);
		}
		return;
	}

	if (cmd === "clear") {
		clearTmuxWorkspaceSnapshot(flags.agentDir);
		if (flags.json) process.stdout.write(`${JSON.stringify({ cleared: true })}\n`);
		else process.stdout.write("Cleared saved tmux workspace snapshot.\n");
		return;
	}

	if (cmd === "setup") {
		const confRes = installTmuxConfBlock({
			homeDir: flags.homeDir,
			agentDir: flags.agentDir,
			tmuxSocket,
			allowCustomSocket: flags.allowCustomSocket,
		});
		const hookRes = installLiveTmuxHooks({
			agentDir: flags.agentDir,
			tmuxSocket,
			allowCustomSocket: flags.allowCustomSocket,
		});
		if (hookRes.installed) {
			runTmuxQuiet(["set-option", "-g", "@pi_mux_workspace_restored", "1"], tmuxSocket, 2000);
		}
		const saveRes = saveTmuxWorkspaceSnapshot({
			agentDir: flags.agentDir,
			tmuxSocket,
			force: true,
			piLaunch,
		});
		const payload = {
			tmuxConfPath: confRes.path,
			tmuxConfUpdated: confRes.updated,
			hooksInstalled: hookRes.installed,
			saved: saveRes.saved,
			reason: saveRes.reason,
		};
		if (flags.json) process.stdout.write(`${JSON.stringify(payload)}\n`);
		else {
			process.stdout.write(
				`Configured ${confRes.path} (${confRes.updated ? "updated" : "unchanged"}), live hooks: ${hookRes.installed ? "installed" : (hookRes.reason ?? "skipped")}, snapshot: ${saveRes.saved ? "saved" : (saveRes.reason ?? "skipped")}\n`,
			);
		}
		return;
	}

	if (cmd === "uninstall") {
		const res = uninstallTmuxConfBlock({ homeDir: flags.homeDir });
		if (flags.json) process.stdout.write(`${JSON.stringify(res)}\n`);
		else process.stdout.write(`${res.removed ? "Removed" : "No block found in"} ${res.path}\n`);
		return;
	}

	if (cmd === "status") {
		const status = getTmuxWorkspaceStatus({ agentDir: flags.agentDir, homeDir: flags.homeDir });
		if (flags.json) process.stdout.write(`${JSON.stringify(status, null, 2)}\n`);
		else {
			process.stdout.write(
				`tmux.conf: ${status.tmuxConfPath} (${status.tmuxConfInstalled ? "installed" : "not installed"})\nsnapshot: ${status.hasSnapshot ? `${status.sessionCount} sessions, ${status.windowCount} windows, ${status.paneCount} panes, ${status.parkedCount} parked` : "none"}\ndormant: ${status.dormantCount}\n`,
			);
		}
		return;
	}

	process.stderr.write(`Unknown command: ${cmd}\n`);
	process.exit(1);
}

function isMainModule() {
	const entry = process.argv[1];
	if (!entry) return false;
	try {
		return realpathSync(entry) === realpathSync(SCRIPT_PATH);
	} catch {
		return false;
	}
}

if (isMainModule()) {
	runCli().catch((err) => {
		process.stderr.write(`${err instanceof Error ? err.message : String(err)}\n`);
		process.exit(1);
	});
}
