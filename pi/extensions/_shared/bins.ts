import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import {
	accessSync,
	chmodSync,
	closeSync,
	constants,
	copyFileSync,
	existsSync,
	mkdirSync,
	openSync,
	readdirSync,
	readFileSync,
	realpathSync,
	renameSync,
	statSync,
	unlinkSync,
	writeFileSync,
	writeSync,
} from "node:fs";
import { unlink } from "node:fs/promises";
import { homedir } from "node:os";
import { basename, delimiter, isAbsolute, join, relative, resolve, sep } from "node:path";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);

const REGISTRY_ID = "antigravity-acp";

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

export interface BinaryLaunch {
	command: string;
	args: string[];
	source: "env" | "path" | "local" | "registry" | "argv" | "fallback";
}

function isExecutableFile(filePath: string): boolean {
	try {
		accessSync(filePath, constants.X_OK);
		return statSync(filePath).isFile();
	} catch {
		return false;
	}
}

function isExistingFile(filePath: string): boolean {
	try {
		return statSync(filePath).isFile();
	} catch {
		return false;
	}
}

function findOnPath(
	name: string,
	env: NodeJS.ProcessEnv = process.env,
	platform: string = process.platform,
): string | undefined {
	const names = platform === "win32" ? [name, `${name}.exe`] : [name];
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

export function registryRoot(
	env: NodeJS.ProcessEnv = process.env,
	platform: string = process.platform,
	home: string = env.HOME ?? env.USERPROFILE ?? homedir(),
): string {
	let data = env.XDG_DATA_HOME ?? join(home, ".local", "share");
	if (platform === "darwin") data = join(home, "Library", "Application Support");
	else if (platform === "win32") data = env.LOCALAPPDATA ?? join(home, "AppData", "Local");
	return join(data, platform === "linux" ? "zed" : "Zed", "external_agents", "registry");
}

function platformKey(platform: string, arch: string): string {
	const os = platform === "win32" ? "windows" : platform;
	return `${os}-${arch === "arm64" ? "aarch64" : "x86_64"}`;
}

function readRegistryCommand(root: string, platKey: string): { cmd: string; args: string[] } | undefined {
	try {
		const raw = JSON.parse(readFileSync(join(root, "registry.json"), "utf8")) as {
			agents?: unknown[];
		};
		if (!Array.isArray(raw?.agents)) return undefined;
		const entry = raw.agents.find(
			(agent): agent is { id: string; distribution?: { binary?: Record<string, unknown> } } =>
				Boolean(agent && typeof agent === "object" && (agent as { id?: unknown }).id === REGISTRY_ID),
		);
		const binaries = entry?.distribution?.binary;
		if (!binaries || typeof binaries !== "object" || !Object.hasOwn(binaries, platKey)) {
			return undefined;
		}
		const bin = binaries[platKey] as { cmd?: unknown; args?: unknown } | undefined;
		if (!bin || typeof bin.cmd !== "string" || !bin.cmd.trim()) return undefined;
		const args = Array.isArray(bin.args) ? bin.args.filter((a): a is string => typeof a === "string") : [];
		return { cmd: bin.cmd, args };
	} catch {
		return undefined;
	}
}

type VersionTuple = readonly [number, number, number];

function parseVersionDir(directory: string): VersionTuple | undefined {
	const match = /^v_(\d+)\.(\d+)\.(\d+)/.exec(directory);
	return match ? [Number(match[1]), Number(match[2]), Number(match[3])] : undefined;
}

function isInsideRoot(dirRoot: string, targetPath: string): boolean {
	const rel = relative(dirRoot, targetPath);
	return rel !== "" && rel !== ".." && !rel.startsWith(`..${sep}`) && !isAbsolute(rel);
}

export function findRegistryAgent(root: string, platKey: string): { command: string; args: string[] } | undefined {
	const agentRoot = resolve(root, REGISTRY_ID);
	let installed: string[];
	try {
		installed = readdirSync(agentRoot);
	} catch {
		return undefined;
	}

	const listed = readRegistryCommand(root, platKey);
	const fallback = platKey.startsWith("windows") ? "agy_acp_server.exe" : "agy_acp_server.par";
	const relCmd = listed?.cmd ?? fallback;

	let best: { directory: string; version: VersionTuple; command: string } | undefined;
	for (const directory of installed) {
		const version = parseVersionDir(directory);
		if (!version) continue;
		const versionDir = resolve(agentRoot, directory);
		if (!isInsideRoot(agentRoot, versionDir)) continue;
		const cmdPath = resolve(versionDir, relCmd);
		if (!isInsideRoot(versionDir, cmdPath)) continue;
		try {
			const realVersionDir = realpathSync(versionDir);
			const realCmdPath = realpathSync(cmdPath);
			if (!isInsideRoot(realVersionDir, realCmdPath)) continue;
		} catch {
			continue;
		}
		if (!isExecutableFile(cmdPath)) continue;

		if (!best || (version[0] - best.version[0] || version[1] - best.version[1] || version[2] - best.version[2]) > 0) {
			best = { directory, version, command: cmdPath };
		}
	}

	if (!best) return undefined;
	return { command: best.command, args: listed?.args ?? [] };
}

export interface ResolveAgyBinaryOptions {
	env?: NodeJS.ProcessEnv;
	home?: string;
	platform?: string;
	arch?: string;
	choice?: "auto" | "cli" | "registry";
}

/**
 * Resolve `agy` binary cleanly: `AGY_BIN` env -> `PATH` -> `~/.local/bin/agy` -> Zed ACP registry.
 */
export function resolveAgyBinary(opts?: ResolveAgyBinaryOptions): BinaryLaunch | null {
	const env = opts?.env ?? process.env;
	const platform = opts?.platform ?? process.platform;
	const arch = opts?.arch ?? process.arch;
	const home = opts?.home ?? env.HOME ?? env.USERPROFILE ?? homedir();
	const choice = opts?.choice ?? "auto";

	if (choice !== "registry") {
		const envBin = env.AGY_BIN?.trim();
		if (envBin && isExecutableFile(envBin)) {
			return { command: envBin, args: ["acp"], source: "env" };
		}

		const pathBin = findOnPath("agy", env, platform);
		if (pathBin) {
			return { command: pathBin, args: ["acp"], source: "path" };
		}

		const localName = platform === "win32" ? "agy.exe" : "agy";
		const localBin = join(home, ".local", "bin", localName);
		if (isExecutableFile(localBin)) {
			return { command: localBin, args: ["acp"], source: "local" };
		}
	}

	if (choice !== "cli") {
		const reg = findRegistryAgent(registryRoot(env, platform, home), platformKey(platform, arch));
		if (reg) {
			return { command: reg.command, args: reg.args, source: "registry" };
		}
	}

	return null;
}

export interface ResolvePiLaunchOptions {
	env?: NodeJS.ProcessEnv;
	execPath?: string;
	argv1?: string;
	platform?: string;
}

/**
 * Resolve Pi launch command + args across npm/pnpm/nvm/fnm/mise/global installs.
 */
export function resolvePiLaunch(opts?: ResolvePiLaunchOptions): BinaryLaunch {
	const env = opts?.env ?? process.env;
	const execPath = opts?.execPath ?? process.execPath;
	const argv1 = opts?.argv1 !== undefined ? opts.argv1 : process.argv[1];
	const platform = opts?.platform ?? process.platform;

	if (argv1) {
		const resolved = resolve(argv1);
		if (isExistingFile(resolved)) {
			return { command: execPath, args: [resolved], source: "argv" };
		}
	}

	const piBin = env.PI_BIN?.trim();
	if (piBin) {
		return { command: piBin, args: [], source: "env" };
	}

	const onPath = findOnPath("pi", env, platform);
	if (onPath) {
		return { command: onPath, args: [], source: "path" };
	}

	return { command: "pi", args: [], source: "fallback" };
}

export interface ResolveAgentMemoryOptions {
	env?: NodeJS.ProcessEnv;
	home?: string;
	platform?: string;
}

/**
 * Resolve `agent-memory`: `AGENT_MEMORY_BIN` -> `PATH` -> `~/.local/bin/agent-memory`.
 */
export function resolveAgentMemoryBinary(opts?: ResolveAgentMemoryOptions): string | null {
	const env = opts?.env ?? process.env;
	const platform = opts?.platform ?? process.platform;
	const home = opts?.home ?? env.HOME ?? env.USERPROFILE ?? homedir();

	const envBin = env.AGENT_MEMORY_BIN?.trim();
	if (envBin) {
		return isExecutableFile(envBin) ? envBin : null;
	}

	const pathBin = findOnPath("agent-memory", env, platform);
	if (pathBin) return pathBin;

	const localName = platform === "win32" ? "agent-memory.exe" : "agent-memory";
	const localBin = join(home, ".local", "bin", localName);
	if (isExecutableFile(localBin)) return localBin;

	return null;
}

export interface TrashOrUnlinkOptions {
	home?: string;
	platform?: string;
	env?: NodeJS.ProcessEnv;
	execFileFn?: (file: string, args: readonly string[], options?: { timeout?: number }) => Promise<unknown>;
}

export interface TrashOrUnlinkResult {
	ok: boolean;
	method: "trash" | "unlink" | "missing";
	fallbackUsed?: boolean;
	error?: string;
}

function moveIntoDirUnique(filePath: string, destDir: string, writeTrashInfo: boolean, infoDir?: string): void {
	mkdirSync(destDir, { recursive: true, mode: 0o700 });
	if (writeTrashInfo && infoDir) {
		mkdirSync(infoDir, { recursive: true, mode: 0o700 });
	}
	const base = basename(filePath);
	const uniqueName = `${base}.${process.pid}.${randomUUID().slice(0, 8)}`;
	const destPath = join(destDir, uniqueName);
	if (writeTrashInfo && infoDir) {
		const d = new Date();
		const stamp = d.toISOString().slice(0, 19);
		const infoContent = `[Trash Info]\nPath=${encodeURI(resolve(filePath))}\nDeletionDate=${stamp}\n`;
		writeFileSync(join(infoDir, `${uniqueName}.trashinfo`), infoContent, { encoding: "utf8", mode: 0o600 });
	}
	try {
		renameSync(filePath, destPath);
	} catch (err) {
		const code = (err as NodeJS.ErrnoException | undefined)?.code;
		if (code !== "EXDEV") throw err;
		copyFileSync(filePath, destPath);
		unlinkSync(filePath);
	}
}

/**
 * Move file to OS Trash (`gio trash` -> XDG `~/.local/share/Trash` on Linux; `trash` -> `~/.Trash` on macOS),
 * falling back to `unlink` only as last resort.
 */
export async function trashOrUnlink(filePath: string, opts?: TrashOrUnlinkOptions): Promise<TrashOrUnlinkResult> {
	if (!filePath || !existsSync(filePath)) {
		return { ok: true, method: "missing" };
	}

	const platform = opts?.platform ?? process.platform;
	const env = opts?.env ?? process.env;
	const home = opts?.home ?? env.HOME ?? homedir();
	const runCmd =
		opts?.execFileFn ??
		((file: string, args: readonly string[], options?: { timeout?: number }) =>
			execFileAsync(file, [...args], { timeout: options?.timeout ?? 5000 }));

	if (platform === "linux") {
		try {
			await runCmd("gio", ["trash", "--", filePath], { timeout: 5000 });
			if (!existsSync(filePath)) {
				return { ok: true, method: "trash" };
			}
		} catch {
			// Fall through to XDG Trash dir.
		}

		try {
			const dataHome = env.XDG_DATA_HOME?.trim() || join(home, ".local", "share");
			const trashRoot = join(dataHome, "Trash");
			moveIntoDirUnique(filePath, join(trashRoot, "files"), true, join(trashRoot, "info"));
			return { ok: true, method: "trash", fallbackUsed: true };
		} catch {
			// Fall through to unlink.
		}
	} else if (platform === "darwin") {
		try {
			await runCmd("trash", [filePath], { timeout: 5000 });
			if (!existsSync(filePath)) {
				return { ok: true, method: "trash" };
			}
		} catch {
			// Fall through to ~/.Trash.
		}

		try {
			moveIntoDirUnique(filePath, join(home, ".Trash"), false);
			return { ok: true, method: "trash", fallbackUsed: true };
		} catch {
			// Fall through to unlink.
		}
	}

	try {
		await unlink(filePath);
		return { ok: true, method: "unlink", fallbackUsed: true };
	} catch (err) {
		const msg = err instanceof Error ? err.message : String(err);
		return { ok: false, method: "unlink", fallbackUsed: true, error: msg };
	}
}

export interface MuxRuntimePaths {
	root: string;
	heartbeatsDir: string;
	readyDir: string;
	envDir: string;
	draftsDir: string;
	uiStatePath: string;
	workspacePath: string;
	dormantSessionsPath: string;
}

function ensurePrivateDir(dirPath: string): void {
	mkdirSync(dirPath, { recursive: true, mode: 0o700 });
	try {
		chmodSync(dirPath, 0o700);
	} catch {}
}

/**
 * Create and return `0o700` mux runtime directories scoped under `agentDir`.
 */
export function muxRuntimePaths(
	agentDir: string = process.env.PI_CODING_AGENT_DIR?.trim() || join(homedir(), ".pi", "agent"),
): MuxRuntimePaths {
	const root = join(agentDir, "mux");
	const heartbeatsDir = join(root, "heartbeats");
	const readyDir = join(root, "ready");
	const envDir = join(root, "env");
	const draftsDir = join(root, "drafts");
	const uiStatePath = join(root, "ui-state.json");
	const workspacePath = join(root, "workspace.json");
	const dormantSessionsPath = join(root, "dormant-sessions.json");

	ensurePrivateDir(root);
	ensurePrivateDir(heartbeatsDir);
	ensurePrivateDir(readyDir);
	ensurePrivateDir(envDir);
	ensurePrivateDir(draftsDir);

	return { root, heartbeatsDir, readyDir, envDir, draftsDir, uiStatePath, workspacePath, dormantSessionsPath };
}

export function isSensitiveEnvKey(key: string): boolean {
	if (SENSITIVE_ENV_SUFFIX_RE.test(key)) return true;
	return SENSITIVE_ENV_PREFIXES.some((prefix) => key.startsWith(prefix));
}

export function shouldForwardMuxEnvKey(key: string): boolean {
	if (key.startsWith("PI_MUX_")) return false;
	if (FORWARDED_ENV_EXACT.has(key)) return true;
	if (FORWARDED_ENV_PREFIXES.some((prefix) => key.startsWith(prefix))) return true;
	return SENSITIVE_ENV_SUFFIX_RE.test(key);
}

export function collectMuxEnvVars(env: NodeJS.ProcessEnv = process.env): Record<string, string> {
	const out: Record<string, string> = {};
	for (const [key, val] of Object.entries(env)) {
		if (typeof val === "string" && shouldForwardMuxEnvKey(key)) {
			out[key] = val;
		}
	}
	return out;
}

/**
 * Return only non-sensitive `-e KEY=VALUE` args safe to place on a `tmux` command line.
 */
export function collectSafeMuxEnvArgs(env: NodeJS.ProcessEnv = process.env): string[] {
	const out: string[] = [];
	for (const [key, val] of Object.entries(env)) {
		if (typeof val === "string" && shouldForwardMuxEnvKey(key) && !isSensitiveEnvKey(key)) {
			out.push("-e", `${key}=${val}`);
		}
	}
	return out;
}

/**
 * Write mux environment variables to a `0o600` (`O_CREAT | O_EXCL`) JSON handoff file.
 * Filters out `PI_MUX_*` keys cleanly; callers pass `PI_MUX_ENV_FILE=<path>` instead of secrets in argv.
 */
export function writeMuxEnvFile(envDir: string, vars: Record<string, string | undefined>): string {
	ensurePrivateDir(envDir);
	const clean: Record<string, string> = {};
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
