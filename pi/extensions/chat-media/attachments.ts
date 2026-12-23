import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { readdirSync, readFileSync, realpathSync, statSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { basename, extname, isAbsolute, join, normalize, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { convertToPng, detectSupportedImageMimeTypeFromFile } from "@earendil-works/pi-coding-agent";
import type { TUI } from "@earendil-works/pi-tui";
import { getFocusedComponent } from "../_shared/pi-tui-adapter.ts";

export const IMAGE_EXTENSIONS = new Set([".png", ".jpg", ".jpeg", ".webp", ".gif"]);
export const MAX_IMAGE_ATTACHMENT_BYTES = 20 * 1024 * 1024;
const ALLOWED_ENV_BASENAMES = new Set([".env.example", ".env.sample", ".env.template"]);
const BLOCKED_PATH_SEGMENTS = new Set([
	".ssh",
	".gnupg",
	".aws",
	".azure",
	".kube",
	".docker",
	".git-credentials",
	".env",
	"credentials",
]);
const BLOCKED_HOME_DIRS = [
	["Downloads"],
	[".ssh"],
	[".gnupg"],
	[".aws"],
	[".azure"],
	[".kube"],
	[".docker"],
	[".config", "gcloud"],
];

const BRACKETED_PASTE_START = "\x1b[200~";
const BRACKETED_PASTE_END = "\x1b[201~";
const MAX_CLIPBOARD_BYTES = 16 * 1024 * 1024;
const CLIPBOARD_TIMEOUT_MS = 2_000;

export interface QueuedAttachment {
	kind: "image" | "file";
	path: string;
	mimeType?: string;
	isTemp?: boolean;
}

export interface ParsedDropResult {
	paths: string[];
	rejectedProtected: string[];
}

export interface CommandRunnerResult {
	status: number | null;
	stdout: Buffer;
}

export type ClipboardCommandRunner = (cmd: string, args: readonly string[], timeoutMs: number) => CommandRunnerResult;

const defaultRunner: ClipboardCommandRunner = (cmd, args, timeoutMs) => {
	const res = spawnSync(cmd, [...args], {
		stdio: ["ignore", "pipe", "pipe"],
		timeout: timeoutMs,
		maxBuffer: MAX_CLIPBOARD_BYTES,
	});
	return {
		status: res.status,
		stdout: Buffer.isBuffer(res.stdout) ? res.stdout : Buffer.from(res.stdout ?? ""),
	};
};

function expandHome(rawPath: string, homeDir: string): string {
	if (rawPath === "~") return homeDir;
	if (rawPath.startsWith("~/") || rawPath.startsWith("~\\")) {
		return join(homeDir, rawPath.slice(2));
	}
	return rawPath;
}

function normalizeCandidatePath(rawPath: string, homeDir: string): string {
	const trimmed = rawPath.trim();
	if (trimmed.startsWith("file://")) {
		try {
			return normalize(fileURLToPath(trimmed));
		} catch {
			return "";
		}
	}
	return normalize(expandHome(trimmed, homeDir));
}

function foldForPlatform(p: string): string {
	return process.platform === "darwin" || process.platform === "win32" ? p.toLowerCase() : p;
}

function isProtectedPathString(candidate: string, homeDir: string): boolean {
	if (!candidate) return true;
	const resolved = isAbsolute(candidate) ? normalize(candidate) : resolve(candidate);
	const cmpResolved = foldForPlatform(resolved);
	const cmpHome = foldForPlatform(normalize(homeDir));
	for (const parts of BLOCKED_HOME_DIRS) {
		const dir = foldForPlatform(normalize(join(cmpHome, ...parts)));
		if (cmpResolved === dir || cmpResolved.startsWith(`${dir}${sep}`)) {
			return true;
		}
	}
	for (const seg of resolved.split(/[\\/]+/)) {
		if (BLOCKED_PATH_SEGMENTS.has(seg.toLowerCase())) return true;
	}
	const base = basename(resolved).toLowerCase();
	if (base === ".git-credentials") return true;
	if (/^\.env($|[._-]|rc$)/.test(base) && !ALLOWED_ENV_BASENAMES.has(base)) return true;
	if (/\.(pem|key|p12|jks)$/.test(base)) return true;
	if (base.includes("credentials")) return true;
	return false;
}

/**
 * Guard against reading, listing, stat-scanning, or attaching secret or blocked user paths.
 * Checks the normalized lexical path before any filesystem call so blocked directories are never touched.
 */
export function isProtectedMediaPath(rawPath: string, homeDir = homedir()): boolean {
	if (!rawPath?.trim()) return true;
	const candidate = normalizeCandidatePath(rawPath, homeDir);
	if (isProtectedPathString(candidate, homeDir)) return true;
	try {
		const real = realpathSync(candidate);
		if (real !== candidate && isProtectedPathString(real, homeDir)) return true;
	} catch {
		// Path does not exist or cannot be resolved; lexical guard already ran.
	}
	return false;
}

function looksLikePathToken(token: string): boolean {
	return (
		token.startsWith("/") ||
		token.startsWith("~/") ||
		token.startsWith("./") ||
		token.startsWith("../") ||
		token.startsWith("file://") ||
		/^[A-Za-z]:[\\/]/.test(token)
	);
}

function tokenizeDropInput(raw: string): string[] {
	const tokens: string[] = [];
	const lines = raw
		.replaceAll("\r\n", "\n")
		.replaceAll("\r", "\n")
		.split("\n")
		.map((l) => l.trim())
		.filter((l) => l.length > 0 && !l.startsWith("#"));

	if (lines.length === 0) return [];
	if (lines.every((l) => l.startsWith("file://"))) {
		return lines;
	}

	for (const line of lines) {
		// If the whole line is a single unquoted existing path with spaces, keep it intact inside parseDroppedPaths.
		let i = 0;
		while (i < line.length) {
			while (i < line.length && /\s/.test(line[i] ?? "")) i++;
			if (i >= line.length) break;
			const ch = line[i];
			if (ch === "'" || ch === '"') {
				const quote = ch;
				i++;
				let buf = "";
				while (i < line.length && line[i] !== quote) {
					if (quote === '"' && line[i] === "\\" && i + 1 < line.length) {
						const next = line[i + 1];
						if (next === '"' || next === "\\") {
							i++;
						}
					}
					buf += line[i] ?? "";
					i++;
				}
				if (i < line.length) i++;
				if (buf) tokens.push(buf);
				continue;
			}
			let buf = "";
			while (i < line.length && !/\s/.test(line[i] ?? "")) {
				if (line[i] === "\\" && i + 1 < line.length) {
					i++;
					buf += line[i] ?? "";
				} else {
					buf += line[i] ?? "";
				}
				i++;
			}
			if (buf) tokens.push(buf);
		}
	}
	return tokens;
}

function defaultIsFile(filePath: string): boolean {
	try {
		return statSync(filePath).isFile();
	} catch {
		return false;
	}
}

/**
 * Parse a bracketed paste or clipboard payload as 1+ local file paths.
 * Returns `null` if any token is not a protected path token or an existing regular file on disk,
 * so normal pasted code or prose with `/` characters is never hijacked.
 */
export function parseDroppedPaths(
	rawText: string,
	cwd: string,
	homeDir = homedir(),
	isFileFn: (p: string) => boolean = defaultIsFile,
): ParsedDropResult | null {
	const cleaned = rawText.replaceAll(BRACKETED_PASTE_START, "").replaceAll(BRACKETED_PASTE_END, "").trim();
	if (!cleaned) return null;

	const lines = cleaned
		.replaceAll("\r\n", "\n")
		.replaceAll("\r", "\n")
		.split("\n")
		.map((l) => l.trim())
		.filter(Boolean);

	const candidates =
		lines.length > 0 &&
		lines.every((l) => looksLikePathToken(l)) &&
		lines.every((l) => !l.includes('"') && !l.includes("'"))
			? (() => {
					// Support unescaped paths with spaces when each line is a distinct existing/protected path.
					const singleLineValid = lines.every((l) => {
						const expanded = normalizeCandidatePath(l, homeDir);
						const abs = isAbsolute(expanded) ? expanded : resolve(cwd, expanded);
						if (isProtectedMediaPath(abs, homeDir)) return true;
						return isFileFn(abs);
					});
					return singleLineValid ? lines : tokenizeDropInput(cleaned);
				})()
			: tokenizeDropInput(cleaned);

	if (candidates.length === 0) return null;

	const paths: string[] = [];
	const rejectedProtected: string[] = [];
	const seen = new Set<string>();

	for (const token of candidates) {
		const isFileUri = token.startsWith("file://");
		let expanded: string;
		if (isFileUri) {
			try {
				expanded = normalize(fileURLToPath(token));
			} catch {
				return null;
			}
		} else {
			expanded = normalizeCandidatePath(token, homeDir);
		}
		const abs = isAbsolute(expanded) ? expanded : resolve(cwd, expanded);

		// Check lexical AND symlink protection BEFORE calling isFileFn so blocked targets are never statted.
		if (isProtectedPathString(abs, homeDir)) {
			if (!looksLikePathToken(token)) return null;
			if (!seen.has(abs)) {
				seen.add(abs);
				rejectedProtected.push(abs);
			}
			continue;
		}
		if (isProtectedMediaPath(abs, homeDir)) {
			if (!seen.has(abs)) {
				seen.add(abs);
				rejectedProtected.push(abs);
			}
			continue;
		}
		if (!isFileFn(abs)) return null;
		if (!seen.has(abs)) {
			seen.add(abs);
			paths.push(abs);
		}
	}

	if (paths.length === 0 && rejectedProtected.length === 0) return null;
	return { paths, rejectedProtected };
}

export function isImageFilePath(filePath: string): boolean {
	return IMAGE_EXTENSIONS.has(extname(filePath).toLowerCase());
}

export function classifyAttachment(filePath: string, isTemp = false): QueuedAttachment {
	return isImageFilePath(filePath)
		? { kind: "image", path: filePath, isTemp }
		: { kind: "file", path: filePath, isTemp };
}

export async function readImageAttachmentBase64(
	filePath: string,
	homeDir = homedir(),
): Promise<{ type: "image"; data: string; mimeType: string } | null> {
	if (isProtectedMediaPath(filePath, homeDir)) return null;
	try {
		const st = statSync(filePath);
		if (!st.isFile() || st.size > MAX_IMAGE_ATTACHMENT_BYTES) return null;
		const mimeType = await detectSupportedImageMimeTypeFromFile(filePath);
		if (!mimeType) {
			if (extname(filePath).toLowerCase() === ".bmp") {
				const raw = readFileSync(filePath);
				const converted = await convertToPng(raw.toString("base64"), "image/bmp");
				if (converted) {
					return { type: "image", data: converted.data, mimeType: converted.mimeType };
				}
			}
			return null;
		}
		const raw = readFileSync(filePath);
		return { type: "image", data: Buffer.from(raw).toString("base64"), mimeType };
	} catch {
		return null;
	}
}

const MIME_PRIORITY: ReadonlyArray<{ mime: string; ext: string }> = [
	{ mime: "image/png", ext: "png" },
	{ mime: "image/webp", ext: "webp" },
	{ mime: "image/jpeg", ext: "jpg" },
	{ mime: "image/gif", ext: "gif" },
];

export function probeClipboardAttachments(opts?: {
	runner?: ClipboardCommandRunner;
	platform?: NodeJS.Platform;
	env?: NodeJS.ProcessEnv;
	tmpDir?: string;
	homeDir?: string;
	cwd?: string;
	trackTempFile?: (path: string) => void;
}): { paths: string[]; rejectedProtected: string[]; isTemp: boolean } | null {
	const run = opts?.runner ?? defaultRunner;
	const plat = opts?.platform ?? process.platform;
	const env = opts?.env ?? process.env;
	const tmp = opts?.tmpDir ?? tmpdir();
	const home = opts?.homeDir ?? homedir();
	const cwd = opts?.cwd ?? process.cwd();

	const tryUriList = (cmd: string, args: readonly string[]) => {
		const res = run(cmd, args, CLIPBOARD_TIMEOUT_MS);
		if (res.status !== 0 || res.stdout.length === 0) return null;
		const parsed = parseDroppedPaths(res.stdout.toString("utf8"), cwd, home);
		if (parsed && (parsed.paths.length > 0 || parsed.rejectedProtected.length > 0)) {
			return { ...parsed, isTemp: false };
		}
		return null;
	};

	const saveTempImage = (data: Buffer, ext: string) => {
		if (data.length === 0) return null;
		const filePath = join(tmp, `pi-attach-${randomUUID()}.${ext}`);
		writeFileSync(filePath, data, { mode: 0o600 });
		opts?.trackTempFile?.(filePath);
		return { paths: [filePath], rejectedProtected: [], isTemp: true };
	};

	if (plat === "linux") {
		if (env.WAYLAND_DISPLAY) {
			const uris = tryUriList("wl-paste", ["--type", "text/uri-list", "--no-newline"]);
			if (uris) return uris;
			const listRes = run("wl-paste", ["--list-types"], 1_000);
			if (listRes.status === 0) {
				const types = new Set(
					listRes.stdout
						.toString("utf8")
						.split(/\r?\n/)
						.map((t) => t.trim().toLowerCase())
						.filter(Boolean),
				);
				for (const { mime, ext } of MIME_PRIORITY) {
					if (!types.has(mime)) continue;
					const imgRes = run("wl-paste", ["--type", mime], CLIPBOARD_TIMEOUT_MS);
					if (imgRes.status === 0 && imgRes.stdout.length > 0) {
						return saveTempImage(imgRes.stdout, ext);
					}
				}
			}
		}
		if (env.DISPLAY) {
			const uris = tryUriList("xclip", ["-selection", "clipboard", "-t", "text/uri-list", "-o"]);
			if (uris) return uris;
			const imgRes = run("xclip", ["-selection", "clipboard", "-t", "image/png", "-o"], CLIPBOARD_TIMEOUT_MS);
			if (imgRes.status === 0 && imgRes.stdout.length > 0) {
				return saveTempImage(imgRes.stdout, "png");
			}
		}
		return null;
	}

	if (plat === "darwin") {
		const osaRes = run(
			"osascript",
			["-e", 'try\nset f to (the clipboard as «class furl»)\nreturn POSIX path of f\non error\nreturn ""\nend try'],
			CLIPBOARD_TIMEOUT_MS,
		);
		if (osaRes.status === 0) {
			const parsed = parseDroppedPaths(osaRes.stdout.toString("utf8"), cwd, home);
			if (parsed && (parsed.paths.length > 0 || parsed.rejectedProtected.length > 0)) {
				return { ...parsed, isTemp: false };
			}
		}
		const pngRes = run("pngpaste", ["-"], CLIPBOARD_TIMEOUT_MS);
		if (pngRes.status === 0 && pngRes.stdout.length > 0) {
			return saveTempImage(pngRes.stdout, "png");
		}
		return null;
	}

	if (plat === "win32") {
		const psRes = run(
			"powershell.exe",
			["-NoProfile", "-Command", "Get-Clipboard -Format FileDropList | ForEach-Object { $_.FullName }"],
			CLIPBOARD_TIMEOUT_MS,
		);
		if (psRes.status === 0) {
			const parsed = parseDroppedPaths(psRes.stdout.toString("utf8"), cwd, home);
			if (parsed && (parsed.paths.length > 0 || parsed.rejectedProtected.length > 0)) {
				return { ...parsed, isTemp: false };
			}
		}
		return null;
	}

	return null;
}

/**
 * Scan standard screenshot locations (never ~/Downloads or blocked secret directories)
 * and return up to `limit` newest image paths sorted by mtime descending.
 */
export function findRecentScreenshots(homeDir = homedir(), limit = 15, extraTmpDir = tmpdir()): string[] {
	const dirs: Array<{ dir: string; tmpFilter: boolean }> = [
		{ dir: join(homeDir, "Pictures", "Screenshots"), tmpFilter: false },
		{ dir: join(homeDir, "Pictures"), tmpFilter: false },
		{ dir: join(homeDir, "Desktop"), tmpFilter: false },
		...(process.env.XDG_PICTURES_DIR ? [{ dir: process.env.XDG_PICTURES_DIR, tmpFilter: false }] : []),
		{ dir: extraTmpDir, tmpFilter: true },
	];

	const found = new Map<string, number>();
	for (const { dir, tmpFilter } of dirs) {
		if (!dir || isProtectedPathString(dir, homeDir)) continue;
		let realDir: string;
		try {
			realDir = realpathSync(dir);
		} catch {
			continue;
		}
		if (isProtectedPathString(realDir, homeDir)) continue;
		let entries: string[];
		try {
			entries = readdirSync(realDir);
		} catch {
			continue;
		}
		for (const name of entries) {
			if (!IMAGE_EXTENSIONS.has(extname(name).toLowerCase())) continue;
			if (tmpFilter && !/^pi-(clipboard|attach)-|screenshot/i.test(name)) continue;
			const fullPath = join(realDir, name);
			if (isProtectedPathString(fullPath, homeDir)) continue;
			try {
				const st = statSync(fullPath);
				if (!st.isFile()) continue;
				if (isProtectedMediaPath(fullPath, homeDir)) continue;
				const prev = found.get(fullPath);
				if (prev === undefined || st.mtimeMs > prev) {
					found.set(fullPath, st.mtimeMs);
				}
			} catch {
				// Ignore vanishing or unreadable files.
			}
		}
	}

	return [...found.entries()]
		.sort((a, b) => b[1] - a[1])
		.slice(0, Math.max(1, limit))
		.map(([p]) => p);
}

/**
 * Only treat Pi's main prompt editor as paste owner so sidebars, /btw, and modals keep their own paste handling.
 */
export function isMainEditorFocused(tui: TUI | null | undefined): boolean {
	const focused = getFocusedComponent(tui);
	if (!focused) return false;
	return typeof (focused as { onExtensionShortcut?: unknown }).onExtensionShortcut === "function";
}
