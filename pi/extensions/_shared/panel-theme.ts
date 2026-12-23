import { highlightCode, type Theme, type ThemeColor } from "@earendil-works/pi-coding-agent";
import { type MarkdownTheme, truncateToWidth, visibleWidth } from "@earendil-works/pi-tui";

export const FULL_RESET = "\x1b[0m";
export const SAFE_RESET = "\x1b[39;22;23;24;27;29m";

export type PanelColorRole =
	| "border"
	| "divider"
	| "focusBorder"
	| "title"
	| "label"
	| "active"
	| "text"
	| "muted"
	| "faint"
	| "success"
	| "warning"
	| "error"
	| "waiting";

const ROLE_TO_THEME_COLOR: Record<PanelColorRole, ThemeColor> = {
	border: "borderMuted",
	divider: "scrollbarTrack",
	focusBorder: "borderAccent",
	title: "accent",
	label: "customMessageLabel",
	active: "accent",
	text: "text",
	muted: "muted",
	faint: "dim",
	success: "success",
	warning: "warning",
	error: "error",
	waiting: "mdLink",
};

const SIGNATURE_FG_TOKENS: readonly ThemeColor[] = [
	"borderMuted",
	"scrollbarTrack",
	"borderAccent",
	"accent",
	"customMessageLabel",
	"text",
	"muted",
	"dim",
	"success",
	"warning",
	"error",
	"mdLink",
	"mdHeading",
	"mdLinkUrl",
	"mdCode",
	"mdCodeBlock",
	"mdCodeBlockBorder",
	"mdQuote",
	"mdQuoteBorder",
	"mdHr",
	"mdListBullet",
	"toolDiffAdded",
	"toolDiffRemoved",
	"syntaxComment",
	"syntaxKeyword",
	"syntaxFunction",
	"syntaxVariable",
	"syntaxString",
	"syntaxNumber",
	"syntaxType",
	"syntaxOperator",
	"syntaxPunctuation",
];

const AGENT_ROLE_FIXED: Record<string, PanelColorRole> = {
	"general-purpose": "label",
	research: "success",
	reviewer: "active",
	builder: "warning",
	swarm: "waiting",
};

const AGENT_ROLE_HASHED: readonly PanelColorRole[] = ["waiting", "label", "active", "success", "warning"];

export function resolveAgentRole(type?: string): PanelColorRole {
	const clean = String(type ?? "")
		.replace(/^[^:]+:/, "")
		.trim()
		.toLowerCase();
	const fixed = clean ? AGENT_ROLE_FIXED[clean] : undefined;
	if (fixed) return fixed;
	if (!clean) return "muted";
	let h = 0;
	for (let i = 0; i < clean.length; i++) {
		h = (h * 31 + clean.charCodeAt(i)) >>> 0;
	}
	return AGENT_ROLE_HASHED[h % AGENT_ROLE_HASHED.length] ?? "waiting";
}

interface StubPalette extends Record<PanelColorRole, string> {
	modalBg: string;
	selectedBg: string;
}

const STUB_DARK: StubPalette = {
	border: "#58534a",
	divider: "#2a251c",
	focusBorder: "#fdce6d",
	title: "#fdce6d",
	label: "#ffb786",
	active: "#fdce6d",
	text: "#fff7ee",
	muted: "#b5ada3",
	faint: "#827b72",
	success: "#82fd6d",
	warning: "#ffe45f",
	error: "#ff6c5f",
	waiting: "#f0ba4c",
	modalBg: "#1d1911",
	selectedBg: "#241f17",
};

const STUB_LIGHT: StubPalette = {
	border: "#a49d93",
	divider: "#e6dbcd",
	focusBorder: "#6d5000",
	title: "#6d5000",
	label: "#7f461b",
	active: "#6d5000",
	text: "#2f2b24",
	muted: "#59544c",
	faint: "#766f66",
	success: "#0d5f00",
	warning: "#826b00",
	error: "#790a00",
	waiting: "#725400",
	modalBg: "#efe6da",
	selectedBg: "#ebe1d4",
};

function parseHex(hex: string): [number, number, number] {
	const clean = hex.startsWith("#") ? hex.slice(1) : hex;
	const n = Number.parseInt(clean, 16);
	return [(n >> 16) & 0xff, (n >> 8) & 0xff, n & 0xff];
}

function fgHex(hex: string, text: string, opts?: { bold?: boolean; dim?: boolean }): string {
	if (!text) return "";
	const [r, g, b] = parseHex(hex);
	let prefix = `\x1b[38;2;${r};${g};${b}m`;
	if (opts?.bold) prefix += "\x1b[1m";
	if (opts?.dim) prefix += "\x1b[2m";
	const suffix = `${opts?.bold || opts?.dim ? "\x1b[22m" : ""}\x1b[39m`;
	return `${prefix}${text}${suffix}`;
}

export type PanelSurface = "modal";
export type PanelTintRole = "warning" | "success" | "error";

const TINT_ROLES: readonly PanelTintRole[] = ["warning", "success", "error"];

function normalizeBgAnsi(ansi: string | undefined): string {
	return !ansi || ansi === "\x1b[49m" ? "" : ansi;
}

const ANSI_RGB_RE = new RegExp(`${String.fromCharCode(27)}\\[(?:38|48);2;(\\d+);(\\d+);(\\d+)m`);

function parseAnsiRgb(ansi: string | undefined): [number, number, number] | null {
	if (!ansi) return null;
	const match = ANSI_RGB_RE.exec(ansi);
	if (!match?.[1] || !match[2] || !match[3]) return null;
	const clamp = (v: string): number => Math.max(0, Math.min(255, Number.parseInt(v, 10)));
	return [clamp(match[1]), clamp(match[2]), clamp(match[3])];
}

function mixRgb(
	base: [number, number, number],
	tint: [number, number, number],
	weight: number,
): [number, number, number] {
	const w = Math.max(0, Math.min(1, weight));
	const mix = (a: number, b: number): number => Math.max(0, Math.min(255, Math.round(a * (1 - w) + b * w)));
	return [mix(base[0], tint[0]), mix(base[1], tint[1]), mix(base[2], tint[2])];
}

function rgbToBgAnsi([r, g, b]: [number, number, number]): string {
	return `\x1b[48;2;${r};${g};${b}m`;
}

function hexToBgAnsi(hex: string): string {
	return rgbToBgAnsi(parseHex(hex));
}

function applySurfaceBg(bgAnsi: string, text: string): string {
	if (!bgAnsi) {
		return `${text.replaceAll(FULL_RESET, `${SAFE_RESET}\x1b[49m`)}${FULL_RESET}`;
	}
	const safe = text.replaceAll(FULL_RESET, `${SAFE_RESET}${bgAnsi}`).replaceAll("\x1b[49m", bgAnsi);
	return `${bgAnsi}${safe}${FULL_RESET}`;
}

function applyTintBg(bgAnsi: string, text: string): string {
	if (!bgAnsi || !text) return text;
	const safe = text.replaceAll(FULL_RESET, `${SAFE_RESET}${bgAnsi}`).replaceAll("\x1b[49m", bgAnsi);
	return `${bgAnsi}${safe}\x1b[49m`;
}

function bgHex(hex: string, text: string): string {
	const ansi = hexToBgAnsi(hex);
	const safe = text.replaceAll(FULL_RESET, "\x1b[39;22m").replaceAll("\x1b[49m", ansi);
	return `${ansi}${safe}\x1b[49m`;
}

export interface PanelTheme {
	appearance: "dark" | "light";
	signature: string;
	fg(role: PanelColorRole, text: string, opts?: { bold?: boolean; dim?: boolean }): string;
	bgSelected(text: string): string;
	bgTint(role: PanelTintRole, text: string): string;
	hasSelectedBg(): boolean;
	paintSurface(surface: PanelSurface, text: string): string;
	buildMarkdownTheme(): MarkdownTheme;
}

function isLivePiTheme(value: unknown): value is Theme {
	if (!value || typeof value !== "object") return false;
	const candidate = value as Partial<Theme>;
	return (
		typeof candidate.fg === "function" &&
		typeof candidate.getFgAnsi === "function" &&
		typeof candidate.getBgAnsi === "function"
	);
}

function resolveLiveToken(role: PanelColorRole, t: Theme): ThemeColor {
	const mapped = ROLE_TO_THEME_COLOR[role];
	if (role === "divider" && t.getFgAnsi("scrollbarTrack") === "\x1b[39m") {
		return "borderMuted";
	}
	return mapped;
}

export function createPanelTheme(theme?: unknown): PanelTheme {
	if (isLivePiTheme(theme)) {
		const appearance: "dark" | "light" = theme.appearance === "light" ? "light" : "dark";
		const selectedBgAnsi = normalizeBgAnsi(theme.getBgAnsi("selectedBg"));
		const fallbackModalBgAnsi = normalizeBgAnsi(theme.getBgAnsi("toolPendingBg"));
		const userBgAnsi = normalizeBgAnsi(theme.getBgAnsi("userMessageBg"));
		// Built-in dark/light themes set userMessageBg === selectedBg (blueBg) and customMessageBg to purple,
		// so fall back to neutral toolPendingBg when userMessageBg would collide with selected row highlights.
		const modalBgAnsi = userBgAnsi && userBgAnsi !== selectedBgAnsi ? userBgAnsi : fallbackModalBgAnsi;
		const stubFallback = appearance === "light" ? STUB_LIGHT : STUB_DARK;
		const tintBaseRgb: [number, number, number] =
			parseAnsiRgb(modalBgAnsi) ??
			parseAnsiRgb(fallbackModalBgAnsi) ??
			parseAnsiRgb(selectedBgAnsi) ??
			(appearance === "light" ? [245, 240, 232] : [17, 19, 23]);
		const tintWeight = appearance === "light" ? 0.14 : 0.16;
		const tintBgMap: Record<PanelTintRole, string> = { warning: "", success: "", error: "" };
		if (selectedBgAnsi) {
			for (const role of TINT_ROLES) {
				const fgRgb = parseAnsiRgb(theme.getFgAnsi(resolveLiveToken(role, theme))) ?? parseHex(stubFallback[role]);
				tintBgMap[role] = rgbToBgAnsi(mixRgb(tintBaseRgb, fgRgb, tintWeight));
			}
		}
		const signature = [
			"live",
			appearance,
			theme.name ?? "",
			...SIGNATURE_FG_TOKENS.map((tok) => theme.getFgAnsi(tok)),
			selectedBgAnsi,
			modalBgAnsi,
			tintBgMap.warning,
			tintBgMap.success,
			tintBgMap.error,
		].join("|");

		const fg = (role: PanelColorRole, text: string, opts?: { bold?: boolean; dim?: boolean }): string => {
			if (!text) return "";
			const token = resolveLiveToken(role, theme);
			if (!opts?.bold && !opts?.dim) {
				return theme.fg(token, text);
			}
			const fgAnsi = theme.getFgAnsi(token);
			const boldSeq = opts.bold ? "\x1b[1m" : "";
			const dimSeq = opts.dim && !fgAnsi.includes("\x1b[2m") ? "\x1b[2m" : "";
			return `${fgAnsi}${boldSeq}${dimSeq}${text}\x1b[22;39m`;
		};

		const bgSelected = (text: string): string => {
			if (selectedBgAnsi) {
				const safe = text.replaceAll(FULL_RESET, "\x1b[39;22m").replaceAll("\x1b[49m", selectedBgAnsi);
				return `${selectedBgAnsi}${safe}\x1b[49m`;
			}
			const safe = text
				.replaceAll(FULL_RESET, "\x1b[39;22m")
				.replaceAll(SAFE_RESET, "\x1b[39;22;23;24;29m")
				.replaceAll("\x1b[27m", "");
			return `\x1b[7m${safe}\x1b[27m`;
		};

		const bgTint = (role: PanelTintRole, text: string): string => applyTintBg(tintBgMap[role], text);

		const hasSelectedBg = (): boolean => Boolean(selectedBgAnsi);

		const paintSurface = (_surface: PanelSurface, text: string): string => applySurfaceBg(modalBgAnsi, text);

		const buildMarkdownTheme = (): MarkdownTheme => ({
			heading: (text) => theme.fg("mdHeading", text),
			link: (text) => theme.fg("mdLink", text),
			linkUrl: (text) => theme.fg("mdLinkUrl", text),
			code: (text) => theme.fg("mdCode", text),
			codeBlock: (text) => theme.fg("mdCodeBlock", text),
			codeBlockBorder: (text) => theme.fg("mdCodeBlockBorder", text),
			quote: (text) => theme.fg("mdQuote", text),
			quoteBorder: (text) => theme.fg("mdQuoteBorder", text),
			hr: (text) => theme.fg("mdHr", text),
			listBullet: (text) => theme.fg("mdListBullet", text),
			bold: (text) => `\x1b[1m${text}\x1b[22m`,
			italic: (text) => `\x1b[3m${text}\x1b[23m`,
			underline: (text) => `\x1b[4m${text}\x1b[24m`,
			strikethrough: (text) => `\x1b[9m${text}\x1b[29m`,
			codeBlockIndent: "  ",
			highlightCode: (code, lang) => {
				try {
					return highlightCode(code, lang);
				} catch {
					return code.split("\n").map((line) => theme.fg("mdCodeBlock", line));
				}
			},
		});

		return {
			appearance,
			signature,
			fg,
			bgSelected,
			bgTint,
			hasSelectedBg,
			paintSurface,
			buildMarkdownTheme,
		};
	}

	const rawAppearance = (theme as { appearance?: unknown } | undefined)?.appearance;
	const appearance: "dark" | "light" = rawAppearance === "light" ? "light" : "dark";
	const palette = appearance === "light" ? STUB_LIGHT : STUB_DARK;
	const modalBgAnsi = hexToBgAnsi(palette.modalBg);
	const tintBaseRgb = parseHex(palette.modalBg);
	const tintWeight = appearance === "light" ? 0.14 : 0.16;
	const tintBgMap: Record<PanelTintRole, string> = {
		warning: rgbToBgAnsi(mixRgb(tintBaseRgb, parseHex(palette.warning), tintWeight)),
		success: rgbToBgAnsi(mixRgb(tintBaseRgb, parseHex(palette.success), tintWeight)),
		error: rgbToBgAnsi(mixRgb(tintBaseRgb, parseHex(palette.error), tintWeight)),
	};
	const signature = `stub:${appearance}`;

	const fg = (role: PanelColorRole, text: string, opts?: { bold?: boolean; dim?: boolean }): string =>
		fgHex(palette[role], text, opts);

	const bgSelected = (text: string): string => bgHex(palette.selectedBg, text);

	const bgTint = (role: PanelTintRole, text: string): string => applyTintBg(tintBgMap[role], text);

	const hasSelectedBg = (): boolean => true;

	const paintSurface = (_surface: PanelSurface, text: string): string => applySurfaceBg(modalBgAnsi, text);

	const buildMarkdownTheme = (): MarkdownTheme => ({
		heading: (text) => fg("warning", text),
		link: (text) => fg("waiting", text),
		linkUrl: (text) => fg("muted", text),
		code: (text) => fg("label", text),
		codeBlock: (text) => fg("success", text),
		codeBlockBorder: (text) => fg("faint", text),
		quote: (text) => fg("muted", text),
		quoteBorder: (text) => fg("faint", text),
		hr: (text) => fg("border", text),
		listBullet: (text) => fg("label", text),
		bold: (text) => `\x1b[1m${text}\x1b[22m`,
		italic: (text) => `\x1b[3m${text}\x1b[23m`,
		underline: (text) => `\x1b[4m${text}\x1b[24m`,
		strikethrough: (text) => `\x1b[9m${text}\x1b[29m`,
		codeBlockIndent: "  ",
		highlightCode: (code, lang) => {
			try {
				return highlightCode(code, lang);
			} catch {
				return code.split("\n").map((line) => fg("success", line));
			}
		},
	});

	return {
		appearance,
		signature,
		fg,
		bgSelected,
		bgTint,
		hasSelectedBg,
		paintSurface,
		buildMarkdownTheme,
	};
}

/**
 * Paint a sidebar row of exact visible terminal width on the terminal
 * default background, keeping the left hairline border.
 */
export function paintLine(
	content: string,
	width: number,
	pt: PanelTheme,
	opts?: { borderRole?: PanelColorRole; leftChar?: string; rightPad?: number },
): string {
	const w = Math.max(1, Math.floor(width));
	const leftChar = opts?.leftChar ?? "│";
	const border = leftChar ? pt.fg(opts?.borderRole ?? "border", leftChar) : "";
	if (w <= 1 && leftChar) {
		return `${border}${FULL_RESET}`;
	}
	const prefix = leftChar ? `${border} ` : "";
	const prefixWidth = leftChar ? 2 : 0;
	const rightPad = Math.max(0, opts?.rightPad ?? 0);
	const innerWidth = Math.max(0, w - prefixWidth - rightPad);

	const truncated =
		innerWidth > 0 ? truncateToWidth(content, innerWidth, "").replaceAll(FULL_RESET, `${SAFE_RESET}\x1b[49m`) : "";
	const usedWidth = visibleWidth(truncated);
	const trailing = Math.max(0, w - prefixWidth - usedWidth);

	return `${prefix}${truncated}${" ".repeat(trailing)}${FULL_RESET}`;
}
