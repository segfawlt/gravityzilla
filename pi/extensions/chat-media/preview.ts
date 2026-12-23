import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, statSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { basename, isAbsolute, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { ExtensionContext } from "@earendil-works/pi-coding-agent";
import { SAFE_RESET } from "../_shared/panel-theme.ts";
import { isImageFilePath, isProtectedMediaPath } from "./attachments.ts";

export type MediaKind = "image" | "mermaid" | "graphviz" | "svg";

export interface MediaItem {
	id: number;
	kind: MediaKind;
	label: string;
	filePath?: string;
	source?: string;
	createdAt: number;
}

export class MediaRegistry {
	#nextId = 1;
	#items: MediaItem[] = [];
	#byKey = new Map<string, MediaItem>();

	register(entry: Omit<MediaItem, "id" | "createdAt">): MediaItem {
		const key = `${entry.kind}:${entry.filePath ?? ""}:${entry.source ?? ""}`;
		const existing = this.#byKey.get(key);
		if (existing) return existing;
		const item: MediaItem = {
			id: this.#nextId++,
			...entry,
			createdAt: Date.now(),
		};
		this.#items.push(item);
		this.#byKey.set(key, item);
		return item;
	}

	get(id: number): MediaItem | undefined {
		return this.#items.find((i) => i.id === id);
	}

	list(): readonly MediaItem[] {
		return this.#items;
	}

	latest(): MediaItem | undefined {
		return this.#items.at(-1);
	}

	clear(): void {
		this.#nextId = 1;
		this.#items = [];
		this.#byKey.clear();
	}
}

export type PreviewCommandRunner = (
	cmd: string,
	args: readonly string[],
	opts?: { input?: string; timeout?: number },
) => { status: number | null; stdout: string };

const defaultPreviewRunner: PreviewCommandRunner = (cmd, args, opts) => {
	const res = spawnSync(cmd, [...args], {
		input: opts?.input,
		encoding: "utf8",
		stdio: [opts?.input !== undefined ? "pipe" : "ignore", "pipe", "pipe"],
		timeout: opts?.timeout ?? 2_000,
		maxBuffer: 4 * 1024 * 1024,
	});
	return {
		status: res.status,
		stdout: typeof res.stdout === "string" ? res.stdout : "",
	};
};

let cachedChafaBin: string | null | undefined;
let cachedDotBin: string | null | undefined;

function probeBinary(name: string): string | null {
	try {
		const res = spawnSync("which", [name], {
			encoding: "utf8",
			stdio: ["ignore", "pipe", "ignore"],
			timeout: 1_000,
		});
		if (res.status === 0) {
			const p = (res.stdout ?? "").trim().split("\n")[0]?.trim();
			if (p) return p;
		}
	} catch {}
	return null;
}

export function resolveChafaBinary(): string | null {
	if (cachedChafaBin === undefined) {
		cachedChafaBin = probeBinary("chafa");
	}
	return cachedChafaBin;
}

export function resolveDotBinary(): string | null {
	if (cachedDotBin === undefined) {
		cachedDotBin = probeBinary("dot");
	}
	return cachedDotBin;
}

const ESC = String.fromCharCode(0x1b);
const NON_SGR_ANSI_RE = new RegExp(
	`${ESC}(?:_[^${ESC}]*${ESC}\\\\|\\][^\\x07${ESC}]*(?:\\x07|${ESC}\\\\)|P[^${ESC}]*${ESC}\\\\|\\[[0-9;?]*[ -/]*[A-LN-Za-ln-z@~])`,
	"g",
);

export function sanitizeChafaOutput(raw: string): string[] {
	const cleaned = raw
		.replaceAll("\r", "")
		.replaceAll(NON_SGR_ANSI_RE, "")
		.replaceAll(`${ESC}[0m`, `${SAFE_RESET}\x1b[49m`);
	const lines = cleaned.split("\n");
	while (lines.length > 0 && (lines.at(-1) ?? "") === "") {
		lines.pop();
	}
	return lines;
}

const chafaCache = new Map<string, string[]>();
const CHAFA_CACHE_MAX = 64;
const dotCache = new Map<string, string>();
const DOT_CACHE_MAX = 32;

function lruSet<K, V>(map: Map<K, V>, key: K, value: V, max: number): void {
	if (map.has(key)) map.delete(key);
	map.set(key, value);
	if (map.size > max) {
		const oldest = map.keys().next().value;
		if (oldest !== undefined) map.delete(oldest);
	}
}

/**
 * Render an image file to safe Unicode/ANSI half-block rows using `chafa`.
 * Always passes `--probe=off` with ignored stdin so `chafa` never opens `/dev/tty` or hangs.
 */
export function renderChafaSymbols(
	filePath: string,
	opts?: {
		cols?: number;
		rows?: number;
		chafaBin?: string | null;
		runner?: PreviewCommandRunner;
		homeDir?: string;
	},
): string[] | null {
	if (isProtectedMediaPath(filePath, opts?.homeDir ?? homedir())) return null;
	const bin = opts?.chafaBin !== undefined ? opts.chafaBin : resolveChafaBinary();
	if (!bin) return null;

	const cols = Math.max(8, Math.min(80, Math.floor(opts?.cols ?? 40)));
	const rows = Math.max(2, Math.min(20, Math.floor(opts?.rows ?? 10)));
	let mtimeMs = 0;
	try {
		const st = statSync(filePath);
		if (!st.isFile()) return null;
		mtimeMs = st.mtimeMs;
	} catch {
		if (!opts?.runner) return null;
	}

	const cacheKey = `${filePath}:${mtimeMs}:${cols}x${rows}`;
	if (!opts?.runner) {
		const cached = chafaCache.get(cacheKey);
		if (cached) return cached;
	}

	const run = opts?.runner ?? defaultPreviewRunner;
	const res = run(
		bin,
		[
			"--probe=off",
			"-f",
			"symbols",
			"-c",
			"full",
			"--animate=off",
			"--polite=on",
			"--symbols=vhalf",
			"-s",
			`${cols}x${rows}`,
			filePath,
		],
		{ timeout: 2_000 },
	);
	if (res.status !== 0 || !res.stdout) return null;
	const lines = sanitizeChafaOutput(res.stdout);
	if (lines.length === 0) return null;
	if (!opts?.runner) {
		lruSet(chafaCache, cacheKey, lines, CHAFA_CACHE_MAX);
	}
	return lines;
}

export function renderGraphvizToPng(
	dotSource: string,
	opts?: {
		appearance?: "dark" | "light";
		dotBin?: string | null;
		runner?: PreviewCommandRunner;
		tmpDir?: string;
		trackTempFile?: (filePath: string) => void;
	},
): string | null {
	const bin = opts?.dotBin !== undefined ? opts.dotBin : resolveDotBinary();
	if (!bin) return null;
	const appearance = opts?.appearance === "light" ? "light" : "dark";
	const hash = createHash("sha1").update(`${appearance}:${dotSource}`).digest("hex").slice(0, 16);
	const cached = dotCache.get(hash);
	if (cached && existsSync(cached)) return cached;

	const outPath = join(opts?.tmpDir ?? tmpdir(), `pi-dot-${hash}.png`);
	const themeArgs =
		appearance === "light"
			? ["-Gbgcolor=#faf8f5", "-Nfontcolor=#27272a", "-Ncolor=#71717a", "-Ecolor=#71717a", "-Efontcolor=#3f3f46"]
			: ["-Gbgcolor=#18181b", "-Nfontcolor=#f4f4f5", "-Ncolor=#a1a1aa", "-Ecolor=#a1a1aa", "-Efontcolor=#e4e4e7"];
	const run = opts?.runner ?? defaultPreviewRunner;
	const res = run(bin, ["-Tpng", ...themeArgs, "-o", outPath], { input: dotSource, timeout: 3_000 });
	if (res.status !== 0) return null;
	if (!opts?.runner && !existsSync(outPath)) return null;
	opts?.trackTempFile?.(outPath);
	lruSet(dotCache, hash, outPath, DOT_CACHE_MAX);
	return outPath;
}

export function wrapAnsiLinesForMarkdown(lines: readonly string[]): string {
	const encode = (line: string) => {
		const content = line || "\u00a0";
		const longest = Math.max(0, ...Array.from(content.matchAll(/`+/g), (m) => m[0].length));
		const fence = "`".repeat(longest + 1);
		const pad = content.startsWith("`") || content.endsWith("`") ? " " : "";
		return `${fence}${pad}${content}${pad}${fence}`;
	};
	return `${lines.map(encode).join("  \n")}\n`;
}

export function sanitizeViewerLabel(label: string): string {
	let out = "";
	for (let i = 0; i < label.length; i++) {
		const code = label.charCodeAt(i);
		out += code < 0x20 || code === 0x7f ? " " : (label[i] ?? "");
	}
	return out.replace(/\s+/g, " ").trim();
}

export function extractAssistantText(content: unknown): string {
	if (typeof content === "string") return content.trim();
	if (!Array.isArray(content)) return "";
	const parts: string[] = [];
	for (const block of content) {
		if (
			block &&
			typeof block === "object" &&
			(block as { type?: unknown }).type === "text" &&
			typeof (block as { text?: unknown }).text === "string"
		) {
			const t = (block as { text: string }).text.trim();
			if (t) parts.push(t);
		}
	}
	return parts.join("\n\n").trim();
}

const POPUP_VIEWER_SCRIPT = [
	'const { spawn, spawnSync } = require("node:child_process");',
	"const [file, bin, useKittyFlag, label] = process.argv.slice(1);",
	'const useKitty = useKittyFlag === "1";',
	"const cols = Math.max(20, (process.stdout.columns || 80) - 2);",
	"const rows = Math.max(10, (process.stdout.rows || 24) - 3);",
	'const args = ["--probe=off", "-f", useKitty ? "kitty" : "symbols", ...(useKitty ? ["--passthrough=tmux"] : ["-c", "full", "--symbols=vhalf"]), "--animate=off", "--polite=on", "-s", cols + "x" + rows, file];',
	'const r = spawnSync(bin, args, { stdio: ["ignore", "inherit", "inherit"] });',
	'process.stdout.write("\\n" + label + " — press q/Enter/Esc to close, o to open externally\\n");',
	"process.stdin.setRawMode?.(true);",
	"process.stdin.resume();",
	'process.stdin.on("data", (buf) => {',
	'  const s = buf.toString("utf8");',
	'  if (s === "o" || s === "O") {',
	'    const cmd = process.platform === "darwin" ? "open" : process.platform === "win32" ? "explorer.exe" : "xdg-open";',
	'    const child = spawn(cmd, [file], { detached: true, stdio: "ignore" });',
	'    child.on("error", () => {});',
	"    child.unref();",
	"  }",
	'  if (s === "q" || s === "Q" || s === "\\r" || s === "\\n" || s === "\\x1b" || s === "\\x03") process.exit(r.status === 0 ? 0 : 1);',
	"});",
].join("\n");

function resolveLocalImageTarget(rawTarget: string, cwd: string, homeDir: string): string | null {
	let target = rawTarget.trim();
	if (!target || /^https?:\/\//i.test(target) || target.startsWith("data:")) return null;
	if (target.startsWith("<") && target.endsWith(">")) {
		target = target.slice(1, -1).trim();
	}
	if (target.startsWith("file://")) {
		try {
			target = fileURLToPath(target);
		} catch {
			return null;
		}
	}
	if (target.startsWith("~/")) {
		target = join(homeDir, target.slice(2));
	}
	const abs = isAbsolute(target) ? target : resolve(cwd, target);
	if (isProtectedMediaPath(abs, homeDir)) return null;
	if (!isImageFilePath(abs)) return null;
	try {
		return statSync(abs).isFile() ? abs : null;
	} catch {
		return null;
	}
}

function formatPreviewOrChip(caption: string, previewLines: string[] | null): string {
	if (previewLines && previewLines.length > 0) {
		return `${wrapAnsiLinesForMarkdown(previewLines)}\`${caption}\``;
	}
	return `\`${caption}\``;
}

export interface MarkdownSegment {
	type: "text" | "fence";
	raw: string;
	lang?: string;
	code?: string;
}

export function splitMarkdownFences(markdown: string): MarkdownSegment[] {
	const segments: MarkdownSegment[] = [];
	const lines = markdown.split("\n");
	let textBuf: string[] = [];
	let i = 0;

	const flushText = () => {
		if (textBuf.length > 0) {
			segments.push({ type: "text", raw: textBuf.join("\n") });
			textBuf = [];
		}
	};

	while (i < lines.length) {
		const line = lines[i] ?? "";
		const openMatch = /^[ \t]{0,3}(`{3,}|~{3,})([^\n]*)$/.exec(line);
		if (!openMatch?.[1]) {
			textBuf.push(line);
			i++;
			continue;
		}
		const fenceMarker = openMatch[1];
		const fenceChar = fenceMarker[0] ?? "`";
		const fenceLen = fenceMarker.length;
		const info = (openMatch[2] ?? "").trim();
		const lang = info.split(/\s+/)[0]?.toLowerCase() ?? "";
		const closeRe = new RegExp(`^[ \\t]{0,3}${fenceChar}{${fenceLen},}[ \\t]*$`);

		let j = i + 1;
		while (j < lines.length && !closeRe.test(lines[j] ?? "")) {
			j++;
		}
		if (j >= lines.length) {
			textBuf.push(line);
			i++;
			continue;
		}
		flushText();
		const codeLines = lines.slice(i + 1, j);
		const rawBlock = lines.slice(i, j + 1).join("\n");
		segments.push({ type: "fence", raw: rawBlock, lang, code: codeLines.join("\n") });
		i = j + 1;
	}
	flushText();
	return segments;
}

export function extractMermaidBlocks(markdown: string): string[] {
	const blocks: string[] = [];
	for (const seg of splitMarkdownFences(markdown)) {
		if (seg.type === "fence" && seg.lang === "mermaid" && seg.code?.trim()) {
			blocks.push(seg.code.trim());
		}
	}
	return blocks;
}

export interface MediaTransformDeps {
	registry: MediaRegistry;
	cwd: string;
	homeDir?: string;
	appearance?: "dark" | "light";
	availableWidth?: number;
	chafaBin?: string | null;
	dotBin?: string | null;
	runner?: PreviewCommandRunner;
	tmpDir?: string;
	trackTempFile?: (path: string) => void;
}

const MD_IMAGE_RE = /!\[([^\]]*)\]\(([^)\n]+)\)/g;
const ATTACHED_IMAGE_MARKER_RE = /^\[Attached Image #\d+: ([^\]]+)\]$/gm;

/**
 * Transform local markdown images, attached image markers, Graphviz/SVG blocks, and unrendered
 * Mermaid blocks into safe ANSI half-block previews plus `/view N` captions.
 * Always skips streaming frames to avoid layout churn.
 */
export function transformMediaMarkdown(
	markdown: string,
	context: { isStreaming?: boolean; availableWidth?: number },
	deps: MediaTransformDeps,
): string {
	if (context.isStreaming || !markdown) return markdown;
	const home = deps.homeDir ?? homedir();
	const cols = Math.min(48, Math.max(16, (context.availableWidth ?? deps.availableWidth ?? 60) - 4));
	const segments = splitMarkdownFences(markdown);

	return segments
		.map((seg) => {
			if (seg.type === "fence") {
				const code = (seg.code ?? "").trim();
				if (!code) return seg.raw;

				if (seg.lang === "dot" || seg.lang === "graphviz") {
					const pngPath = renderGraphvizToPng(code, {
						appearance: deps.appearance,
						dotBin: deps.dotBin,
						runner: deps.runner,
						tmpDir: deps.tmpDir,
						trackTempFile: deps.trackTempFile,
					});
					const item = deps.registry.register({
						kind: "graphviz",
						label: "Graphviz diagram",
						...(pngPath ? { filePath: pngPath } : {}),
						source: code,
					});
					if (pngPath) {
						const preview = renderChafaSymbols(pngPath, {
							cols,
							rows: 10,
							chafaBin: deps.chafaBin,
							runner: deps.runner,
							homeDir: home,
						});
						if (preview) {
							return formatPreviewOrChip(
								`[Diagram #${item.id} (Graphviz) — /view ${item.id} for full-res]`,
								preview,
							);
						}
					}
					return `${seg.raw}\n\`[Diagram #${item.id} (Graphviz) — /view ${item.id}]\``;
				}

				if (seg.lang === "svg") {
					const item = deps.registry.register({
						kind: "svg",
						label: "SVG diagram",
						source: code,
					});
					return `${seg.raw}\n\`[Diagram #${item.id} (SVG) — /view ${item.id}]\``;
				}

				if (seg.lang === "mermaid") {
					const item = deps.registry.register({
						kind: "mermaid",
						label: "Mermaid diagram",
						source: code,
					});
					return `${seg.raw}\n\`[Diagram #${item.id} — /view ${item.id}]\``;
				}

				return seg.raw;
			}

			let text = seg.raw.replace(ATTACHED_IMAGE_MARKER_RE, (full, rawPath: string) => {
				const resolved = resolveLocalImageTarget(rawPath, deps.cwd, home);
				if (!resolved) return full;
				const item = deps.registry.register({
					kind: "image",
					label: basename(resolved),
					filePath: resolved,
				});
				const preview = renderChafaSymbols(resolved, {
					cols,
					rows: 10,
					chafaBin: deps.chafaBin,
					runner: deps.runner,
					homeDir: home,
				});
				return formatPreviewOrChip(
					`[Image #${item.id}: ${basename(resolved)} — /view ${item.id} for full-res]`,
					preview,
				);
			});

			text = text.replace(MD_IMAGE_RE, (full, alt: string, rawTarget: string) => {
				const resolved = resolveLocalImageTarget(rawTarget, deps.cwd, home);
				if (!resolved) return full;
				const label = alt.trim() || basename(resolved);
				const item = deps.registry.register({
					kind: "image",
					label,
					filePath: resolved,
				});
				const preview = renderChafaSymbols(resolved, {
					cols,
					rows: 10,
					chafaBin: deps.chafaBin,
					runner: deps.runner,
					homeDir: home,
				});
				return formatPreviewOrChip(`[Image #${item.id}: ${label} — /view ${item.id} for full-res]`, preview);
			});

			return text;
		})
		.join("\n");
}

function escapeHtml(text: string): string {
	return text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;").replaceAll('"', "&quot;");
}

function launchSystemViewer(filePath: string): void {
	const cmd = process.platform === "darwin" ? "open" : process.platform === "win32" ? "explorer.exe" : "xdg-open";
	const child = spawn(cmd, [filePath], {
		detached: true,
		stdio: "ignore",
		windowsHide: true,
	});
	child.on("error", () => {});
	child.unref();
}

export function prepareMediaViewFile(
	item: MediaItem,
	opts?: { appearance?: "dark" | "light"; trackTempFile?: (p: string) => void; tmpDir?: string },
): string | null {
	const tmp = opts?.tmpDir ?? tmpdir();
	if (item.kind === "image") {
		if (!item.filePath || isProtectedMediaPath(item.filePath)) return null;
		return existsSync(item.filePath) ? item.filePath : null;
	}
	if (item.kind === "graphviz") {
		if (item.filePath && existsSync(item.filePath) && !isProtectedMediaPath(item.filePath)) {
			return item.filePath;
		}
		if (!item.source) return null;
		return renderGraphvizToPng(item.source, {
			appearance: opts?.appearance,
			tmpDir: tmp,
			trackTempFile: opts?.trackTempFile,
		});
	}
	if (item.kind === "svg" && item.source) {
		const outPath = join(tmp, `pi-svg-${item.id}.svg`);
		writeFileSync(outPath, item.source, { encoding: "utf8", mode: 0o600 });
		opts?.trackTempFile?.(outPath);
		return outPath;
	}
	if (item.kind === "mermaid" && item.source) {
		const outPath = join(tmp, `pi-mermaid-${item.id}.html`);
		const html = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<title>Diagram #${item.id}</title>
<style>
body { background: #18181b; color: #f4f4f5; font-family: ui-monospace, monospace; padding: 24px; margin: 0; }
h1 { font-size: 14px; font-weight: 600; color: #a1a1aa; margin: 0 0 12px; }
pre { background: #27272a; padding: 16px; border-radius: 6px; overflow: auto; white-space: pre-wrap; }
</style>
</head>
<body>
<h1>Mermaid Diagram #${item.id}</h1>
<pre>${escapeHtml(item.source)}</pre>
</body>
</html>
`;
		writeFileSync(outPath, html, { encoding: "utf8", mode: 0o600 });
		opts?.trackTempFile?.(outPath);
		return outPath;
	}
	return null;
}

export function openMediaViewer(
	item: MediaItem,
	ctx: ExtensionContext,
	opts?: {
		openExternal?: boolean;
		appearance?: "dark" | "light";
		tmpDir?: string;
		trackTempFile?: (p: string) => void;
	},
): void {
	const filePath = prepareMediaViewFile(item, {
		appearance: opts?.appearance,
		tmpDir: opts?.tmpDir,
		trackTempFile: opts?.trackTempFile,
	});
	const safeLabel = sanitizeViewerLabel(item.label) || item.kind;
	if (!filePath) {
		ctx.ui.notify(`Could not prepare viewer file for #${item.id} (${safeLabel}).`, "warning");
		return;
	}

	const hasDisplay = Boolean(process.env.DISPLAY || process.env.WAYLAND_DISPLAY || process.platform !== "linux");
	const openFallback = () => {
		if (hasDisplay) {
			try {
				launchSystemViewer(filePath);
				ctx.ui.notify(`Opened #${item.id} (${safeLabel}) in system viewer.`, "info");
			} catch (err) {
				ctx.ui.notify(`Failed to open viewer: ${err instanceof Error ? err.message : String(err)}`, "warning");
			}
		} else {
			ctx.ui.notify(`Media #${item.id} ready at ${filePath}`, "info");
		}
	};

	if (opts?.openExternal || !process.env.TMUX) {
		if (!hasDisplay) {
			ctx.ui.notify(`No graphical display found. Media saved at ${filePath}`, "info");
			return;
		}
		openFallback();
		return;
	}

	const chafaBin = resolveChafaBinary();
	if ((item.kind === "image" || item.kind === "graphviz") && chafaBin) {
		const useKitty = Boolean(process.env.GHOSTTY_RESOURCES_DIR || process.env.KITTY_WINDOW_ID);
		let fellBack = false;
		const fallbackOnce = () => {
			if (fellBack) return;
			fellBack = true;
			openFallback();
		};
		try {
			const child = spawn(
				"tmux",
				[
					"display-popup",
					"-E",
					"-w",
					"88%",
					"-h",
					"88%",
					process.execPath,
					"-e",
					POPUP_VIEWER_SCRIPT,
					filePath,
					chafaBin,
					useKitty ? "1" : "0",
					`#${item.id} ${safeLabel}`,
				],
				{ stdio: "ignore", detached: true },
			);
			child.on("error", fallbackOnce);
			child.on("exit", (code) => {
				if (code !== 0 && code !== null) fallbackOnce();
			});
			child.unref();
			return;
		} catch {
			fallbackOnce();
			return;
		}
	}

	openFallback();
}
