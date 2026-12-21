import {
	type Component,
	decodePrintableKey,
	isKittyProtocolActive,
	visibleWidth,
	wrapTextWithAnsi,
} from "@earendil-works/pi-tui";
import { createPanelTheme, type PanelColorRole, type PanelTheme, paintLine } from "../_shared/panel-theme.ts";

export type AcpMode = "auto" | "plan" | "default";

export type AltLeaderAction =
	| { kind: "shortcut"; keyId: string; label: string; group: "SESSIONS" | "ACP & MODEL" | "PANELS" }
	| { kind: "acp-mode"; mode: AcpMode; label: string; group: "ACP & MODEL" }
	| { kind: "pin"; label: string; group: "PANELS" };

export const ALT_LEADER_BINDINGS: Readonly<Record<string, AltLeaderAction>> = {
	s: { kind: "shortcut", keyId: "alt+s", label: "Switch", group: "SESSIONS" },
	n: { kind: "shortcut", keyId: "alt+n", label: "New", group: "SESSIONS" },
	j: { kind: "shortcut", keyId: "alt+j", label: "Next", group: "SESSIONS" },
	k: { kind: "shortcut", keyId: "alt+k", label: "Prev", group: "SESSIONS" },
	",": { kind: "shortcut", keyId: "alt+,", label: "Toggle L", group: "SESSIONS" },
	h: { kind: "shortcut", keyId: "alt+h", label: "Focus L", group: "SESSIONS" },
	p: { kind: "shortcut", keyId: "alt+p", label: "Model", group: "ACP & MODEL" },
	"[": { kind: "shortcut", keyId: "alt+[", label: "Prev model", group: "ACP & MODEL" },
	"]": { kind: "shortcut", keyId: "alt+]", label: "Next model", group: "ACP & MODEL" },
	m: { kind: "shortcut", keyId: "alt+m", label: "Effort", group: "ACP & MODEL" },
	"1": { kind: "acp-mode", mode: "auto", label: "auto", group: "ACP & MODEL" },
	"2": { kind: "acp-mode", mode: "plan", label: "plan", group: "ACP & MODEL" },
	"3": { kind: "acp-mode", mode: "default", label: "default", group: "ACP & MODEL" },
	b: { kind: "shortcut", keyId: "alt+b", label: "/btw", group: "PANELS" },
	".": { kind: "shortcut", keyId: "alt+.", label: "Hide R", group: "PANELS" },
	l: { kind: "shortcut", keyId: "alt+l", label: "Overview", group: "PANELS" },
	"?": { kind: "pin", label: "Pin", group: "PANELS" },
};

/**
 * Encode an `alt+<char>` shortcut keyId into the terminal byte sequence
 * expected by `matchesKey` under the active protocol (Kitty CSI-u vs legacy ESC).
 */
export function encodeShortcutSequence(keyId: string, kittyActive = isKittyProtocolActive()): string | null {
	const match = /^alt\+(.)$/i.exec(keyId.trim());
	if (!match) return null;
	const ch = match[1]?.toLowerCase() ?? "";
	if (!ch) return null;
	const codepoint = ch.codePointAt(0);
	if (codepoint === undefined) return null;
	if (kittyActive) {
		return `\x1b[${codepoint};3u`;
	}
	return `\x1b${ch}`;
}

/**
 * Parse a passive Kitty CSI-u bare Left/Right Alt press or release event
 * (codepoints 57443 = Left Alt, 57449 = Right Alt).
 * Never requires Kitty flag 8 (report-all-keys) when the terminal emits it natively.
 */
const ESC = String.fromCharCode(0x1b);
const BARE_ALT_KITTY_RE = new RegExp(`^${ESC}\\[(57443|57449)(?:;(\\d*)(?::(\\d+))?)?u$`);

export function parseBareAltKittyEvent(data: string): "press" | "release" | null {
	const match = BARE_ALT_KITTY_RE.exec(data);
	if (!match) return null;
	const eventType = match[3] ? Number(match[3]) : 1;
	if (eventType === 3) return "release";
	if (eventType === 1) return "press";
	return null;
}

export function normalizeLeaderPrintableKey(data: string): string {
	return decodePrintableKey(data) ?? data;
}

export interface AltLeaderComponentOptions {
	getTheme: () => unknown;
	getAcpMode: () => string | null | undefined;
	isPinned: () => boolean;
	isFocused?: () => boolean;
	getRows?: () => number;
	onKey?: (data: string) => void;
}

export class AltLeaderComponent implements Component {
	#getTheme: () => unknown;
	#getAcpMode: () => string | null | undefined;
	#isPinned: () => boolean;
	#isFocused: () => boolean;
	#getRows: () => number;
	#onKey?: (data: string) => void;

	constructor(opts: AltLeaderComponentOptions) {
		this.#getTheme = opts.getTheme;
		this.#getAcpMode = opts.getAcpMode;
		this.#isPinned = opts.isPinned;
		this.#isFocused = opts.isFocused ?? (() => false);
		this.#getRows = opts.getRows ?? (() => 24);
		this.#onKey = opts.onKey;
	}

	invalidate(): void {}

	handleInput(data: string): void {
		this.#onKey?.(data);
	}

	render(width: number): string[] {
		const w = Math.max(12, Math.floor(width));
		const innerW = Math.max(8, w - 2);
		const targetRows = Math.max(8, Math.floor(this.#getRows()));
		const pt: PanelTheme = createPanelTheme(this.#getTheme() as Parameters<typeof createPanelTheme>[0]);
		const borderRole: PanelColorRole = this.#isFocused() ? "focusBorder" : "border";
		const pinned = this.#isPinned();
		const mode = (this.#getAcpMode() ?? "").toLowerCase();

		const row = (text: string) => paintLine(text, w, pt, { borderRole });
		const pair = (k1: string, l1: string, k2: string, l2: string) =>
			`${pt.fg("active", k1, { bold: true })} ${pt.fg("text", l1)}${pt.fg("faint", " · ")}${pt.fg("active", k2, { bold: true })} ${pt.fg("text", l2)}`;
		const single = (k: string, l: string) => `${pt.fg("active", k, { bold: true })} ${pt.fg("text", l)}`;
		const modeTag = (num: string, name: AcpMode) => {
			const active = mode === name;
			const label = active ? `[${name}]` : name;
			return `${pt.fg("active", num, { bold: true })} ${pt.fg(active ? "success" : "text", label, { bold: active })}`;
		};

		const titleLeft = pinned
			? pt.fg("title", "KEYS · PINNED", { bold: true })
			: pt.fg("title", "KEYS", { bold: true });
		const titleRight = pt.fg("faint", pinned ? "[?]" : "1-shot");
		const gap = Math.max(1, innerW - visibleWidth(titleLeft) - visibleWidth(titleRight));
		const header = `${titleLeft}${" ".repeat(gap)}${titleRight}`;

		if (targetRows < 23) {
			// Compact paired layout so SESSIONS, ACP & MODEL, PANELS, and exit hint fit in <= 14 rows
			const compact: string[] = [
				row(header),
				row(pt.fg("label", "SESSIONS", { bold: true })),
				row(pair("s", "Switch", "n", "New")),
				row(pair("j/k", "Next/Prev", ",", "Left")),
				row(single("h", "Focus L")),
				row(pt.fg("label", "ACP & MODEL", { bold: true })),
				row(pair("p", "Model", "m", "Effort")),
				row(
					pair("[/]", "Prev/Next", "", "")
						.replace(/\s*·\s*$/, "")
						.trim(),
				),
				row(
					`${modeTag("1", "auto")} ${pt.fg("faint", "·")} ${modeTag("2", "plan")} ${pt.fg("faint", "·")} ${modeTag("3", "default")}`,
				),
				row(pt.fg("label", "PANELS", { bold: true })),
				row(pair("b", "/btw", ".", "Hide R")),
				row(pair("l", "Overview", "?", pinned ? "Unpin" : "Pin")),
				row(pt.fg("faint", "Tab · Esc")),
			];
			return compact.slice(0, targetRows);
		}

		const rule = pt.fg("border", "─".repeat(Math.max(4, innerW)));
		const lines: string[] = [
			row(header),
			row(rule),
			row(pt.fg("label", "SESSIONS", { bold: true })),
			row(single("s", "Switch sessions")),
			row(single("n", "New session")),
			row(pair("j", "Next", "k", "Prev")),
			row(single(",", "Toggle left sidebar")),
			row(single("h", "Focus left sidebar")),
			row(""),
			row(pt.fg("label", "ACP & MODEL", { bold: true })),
			row(single("p", "Model picker")),
			row(single("m", "Cycle effort")),
			row(pair("[", "Prev", "]", "Next model")),
			row(modeTag("1", "auto")),
			row(modeTag("2", "plan")),
			row(modeTag("3", "default")),
			row(""),
			row(pt.fg("label", "PANELS", { bold: true })),
			row(single("b", "/btw side chat")),
			row(single("l", "Overview sidebar")),
			row(single(".", "Hide right sidebar")),
			row(single("?", pinned ? "Unpin cheat sheet" : "Pin cheat sheet")),
		];

		const footerText = "Tab cycle · Esc to exit";
		const footerLines = wrapTextWithAnsi(footerText, innerW).map((l) => row(pt.fg("faint", l)));
		while (lines.length < targetRows - footerLines.length - 1) {
			lines.push(row(""));
		}
		if (lines.length < targetRows - footerLines.length) {
			lines.push(row(rule));
		}
		lines.push(...footerLines);
		return lines.slice(0, targetRows);
	}
}
