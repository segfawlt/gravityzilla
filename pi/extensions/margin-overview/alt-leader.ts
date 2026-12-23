import {
	type Component,
	decodePrintableKey,
	isKittyProtocolActive,
	type TuiMouseEvent,
	type TuiMouseEventResult,
	visibleWidth,
	wrapTextWithAnsi,
} from "@earendil-works/pi-tui";
import { DEFAULT_KEYMAPS, type KeymapsConfig } from "../_shared/config.ts";
import { createPanelTheme, type PanelColorRole, type PanelTheme, paintLine } from "../_shared/panel-theme.ts";

export type AcpMode = "auto" | "plan" | "default";

export type AltLeaderGroup = "SESSIONS" | "ACP & MODEL" | "WEB TASK" | "PANELS";

export type AltLeaderAction =
	| { kind: "shortcut"; keyId: string; label: string; group: AltLeaderGroup }
	| { kind: "event"; event: string; payload?: unknown; label: string; group: AltLeaderGroup }
	| { kind: "acp-mode"; mode: AcpMode; label: string; group: "ACP & MODEL" }
	| { kind: "pin"; label: string; group: "PANELS" };

export function buildAltLeaderBindings(
	keymaps: KeymapsConfig = DEFAULT_KEYMAPS,
	opts?: { isGeminiWeb?: boolean },
): Readonly<Record<string, AltLeaderAction>> {
	const base: Record<string, AltLeaderAction> = {
		s: {
			kind: "shortcut",
			keyId: keymaps.switchSessions || DEFAULT_KEYMAPS.switchSessions,
			label: "Switch",
			group: "SESSIONS",
		},
		n: { kind: "shortcut", keyId: keymaps.newSession || DEFAULT_KEYMAPS.newSession, label: "New", group: "SESSIONS" },
		x: {
			kind: "shortcut",
			keyId: keymaps.closeSession || DEFAULT_KEYMAPS.closeSession,
			label: "Close",
			group: "SESSIONS",
		},
		d: {
			kind: "shortcut",
			keyId: keymaps.deleteSession || DEFAULT_KEYMAPS.deleteSession,
			label: "Delete",
			group: "SESSIONS",
		},
		j: {
			kind: "shortcut",
			keyId: keymaps.nextSession || DEFAULT_KEYMAPS.nextSession,
			label: "Next",
			group: "SESSIONS",
		},
		k: {
			kind: "shortcut",
			keyId: keymaps.prevSession || DEFAULT_KEYMAPS.prevSession,
			label: "Prev",
			group: "SESSIONS",
		},
		",": {
			kind: "shortcut",
			keyId: keymaps.toggleSessionsSidebar || DEFAULT_KEYMAPS.toggleSessionsSidebar,
			label: "Toggle L",
			group: "SESSIONS",
		},
		h: {
			kind: "shortcut",
			keyId: keymaps.focusSessionsSidebar || DEFAULT_KEYMAPS.focusSessionsSidebar,
			label: "Focus L",
			group: "SESSIONS",
		},
		p: {
			kind: "shortcut",
			keyId: keymaps.modelPicker || DEFAULT_KEYMAPS.modelPicker,
			label: "Model",
			group: "ACP & MODEL",
		},
		"[": {
			kind: "shortcut",
			keyId: keymaps.prevModel || DEFAULT_KEYMAPS.prevModel,
			label: "Prev model",
			group: "ACP & MODEL",
		},
		"]": {
			kind: "shortcut",
			keyId: keymaps.nextModel || DEFAULT_KEYMAPS.nextModel,
			label: "Next model",
			group: "ACP & MODEL",
		},
		m: {
			kind: "shortcut",
			keyId: keymaps.cycleEffort || DEFAULT_KEYMAPS.cycleEffort,
			label: "Effort",
			group: "ACP & MODEL",
		},
		b: { kind: "shortcut", keyId: keymaps.toggleBtw || DEFAULT_KEYMAPS.toggleBtw, label: "/btw", group: "PANELS" },
		f: { kind: "event", event: "btw:toggle-fullscreen", label: "Zoom /btw", group: "PANELS" },
		y: { kind: "event", event: "chat-media:clip", label: "Copy/Clip", group: "PANELS" },
		a: { kind: "event", event: "chat-media:attach", label: "Attach", group: "PANELS" },
		v: { kind: "event", event: "chat-media:view", label: "View media", group: "PANELS" },
		".": {
			kind: "shortcut",
			keyId: keymaps.toggleMarginSidebar || DEFAULT_KEYMAPS.toggleMarginSidebar,
			label: "Hide R",
			group: "PANELS",
		},
		l: {
			kind: "shortcut",
			keyId: keymaps.focusMarginSidebar || DEFAULT_KEYMAPS.focusMarginSidebar,
			label: "Overview",
			group: "PANELS",
		},
		"?": { kind: "pin", label: "Pin", group: "PANELS" },
	};

	if (opts?.isGeminiWeb) {
		return {
			...base,
			r: {
				kind: "event",
				event: "gemini-web:action",
				payload: { action: "reload" },
				label: "Reload",
				group: "WEB TASK",
			},
			t: {
				kind: "event",
				event: "gemini-web:action",
				payload: { action: "status" },
				label: "Status",
				group: "WEB TASK",
			},
			w: {
				kind: "event",
				event: "gemini-web:action",
				payload: { action: "chats" },
				label: "Chats",
				group: "WEB TASK",
			},
			o: {
				kind: "event",
				event: "gemini-web:action",
				payload: { action: "open" },
				label: "Open",
				group: "WEB TASK",
			},
			e: {
				kind: "event",
				event: "gemini-web:action",
				payload: { action: "save" },
				label: "Save",
				group: "WEB TASK",
			},
			g: {
				kind: "event",
				event: "gemini-web:action",
				payload: { action: "config" },
				label: "Config",
				group: "WEB TASK",
			},
		};
	}

	return {
		...base,
		"1": { kind: "acp-mode", mode: "auto", label: "auto", group: "ACP & MODEL" },
		"2": { kind: "acp-mode", mode: "plan", label: "plan", group: "ACP & MODEL" },
		"3": { kind: "acp-mode", mode: "default", label: "default", group: "ACP & MODEL" },
	};
}

export const ALT_LEADER_BINDINGS: Readonly<Record<string, AltLeaderAction>> = buildAltLeaderBindings();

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
	isArmed?: () => boolean;
	isFocused?: () => boolean;
	isBtwOpen?: () => boolean;
	isGeminiWeb?: () => boolean;
	getRows?: () => number;
	onKey?: (data: string) => void;
}

interface LeaderRowSeg {
	text: string;
	key?: string;
}

interface LeaderHitTarget {
	row: number;
	startCol: number;
	endCol: number;
	key: string;
}

export class AltLeaderComponent implements Component {
	#getTheme: () => unknown;
	#getAcpMode: () => string | null | undefined;
	#isPinned: () => boolean;
	#isArmed: () => boolean;
	#isFocused: () => boolean;
	#isBtwOpen: () => boolean;
	#isGeminiWeb: () => boolean;
	#getRows: () => number;
	#onKey?: (data: string) => void;
	#hitTargets: LeaderHitTarget[] = [];

	constructor(opts: AltLeaderComponentOptions) {
		this.#getTheme = opts.getTheme;
		this.#getAcpMode = opts.getAcpMode;
		this.#isPinned = opts.isPinned;
		this.#isArmed = opts.isArmed ?? (() => false);
		this.#isFocused = opts.isFocused ?? (() => false);
		this.#isBtwOpen = opts.isBtwOpen ?? (() => false);
		this.#isGeminiWeb = opts.isGeminiWeb ?? (() => false);
		this.#getRows = opts.getRows ?? (() => 24);
		this.#onKey = opts.onKey;
	}

	invalidate(): void {}

	handleInput(data: string): void {
		this.#onKey?.(data);
	}

	handleMouse(event: TuiMouseEvent): TuiMouseEventResult | undefined {
		if (event.type === "click" && event.button === "left" && (event.clickCount ?? 1) === 1) {
			const hit = this.#hitTargets.find((t) => t.row === event.y && event.x >= t.startCol && event.x < t.endCol);
			if (hit) {
				this.#onKey?.(hit.key);
				return { handled: true, render: true };
			}
			return { handled: true, render: false, focus: true };
		}
		return undefined;
	}

	render(width: number): string[] {
		const w = Math.max(12, Math.floor(width));
		const innerW = Math.max(8, w - 2);
		const targetRows = Math.max(8, Math.floor(this.#getRows()));
		const pt: PanelTheme = createPanelTheme(this.#getTheme() as Parameters<typeof createPanelTheme>[0]);
		const borderRole: PanelColorRole = this.#isFocused() ? "focusBorder" : "border";
		const pinned = this.#isPinned();
		const armed = this.#isArmed();
		const btwOpen = this.#isBtwOpen();
		const isGeminiWeb = this.#isGeminiWeb();
		const narrow = innerW < 25;
		const mode = (this.#getAcpMode() ?? "").toLowerCase();

		const hitTargets: LeaderHitTarget[] = [];
		const lines: string[] = [];

		const pushRow = (text: string): void => {
			lines.push(paintLine(text, w, pt, { borderRole }));
		};

		const pushSegRow = (segs: readonly LeaderRowSeg[]): void => {
			const rowIdx = lines.length;
			let col = 2; // "│ " prefix from paintLine
			const maxCol = Math.max(2, w);
			let joined = "";
			for (const seg of segs) {
				const segW = visibleWidth(seg.text);
				if (seg.key && col < maxCol && segW > 0) {
					hitTargets.push({
						row: rowIdx,
						startCol: col,
						endCol: Math.min(col + segW, maxCol),
						key: seg.key,
					});
				}
				joined += seg.text;
				col += segW;
			}
			lines.push(paintLine(joined, w, pt, { borderRole }));
		};

		const sepSeg = (): LeaderRowSeg => ({ text: pt.fg("faint", " · ") });
		const singleSegs = (k: string, l: string, key = k): LeaderRowSeg[] => [
			{ text: `${pt.fg("active", k, { bold: true })} ${pt.fg("text", l)}`, key },
		];
		const pairSegs = (k1: string, l1: string, k2: string, l2: string): LeaderRowSeg[] => [
			{ text: `${pt.fg("active", k1, { bold: true })} ${pt.fg("text", l1)}`, key: k1 },
			sepSeg(),
			{ text: `${pt.fg("active", k2, { bold: true })} ${pt.fg("text", l2)}`, key: k2 },
		];
		const modeSeg = (num: string, name: AcpMode): LeaderRowSeg => {
			const active = mode === name;
			const label = active ? `[${name}]` : name;
			return {
				text: `${pt.fg("active", num, { bold: true })} ${pt.fg(active ? "success" : "text", label, { bold: active })}`,
				key: num,
			};
		};
		const pushBtwRows = (): void => {
			pushRow(pt.fg("label", "/BTW", { bold: true }));
			pushRow(
				`${pt.fg("active", "^P", { bold: true })} ${pt.fg("text", "Model")}${pt.fg("faint", " · ")}${pt.fg("active", "^S", { bold: true })} ${pt.fg("text", innerW >= 21 ? "Promote" : "Prom")}`,
			);
			pushRow(
				`${pt.fg("active", "^T/W", { bold: true })} ${pt.fg("text", "Tab")}${pt.fg("faint", " · ")}${pt.fg("active", "^X", { bold: true })} ${pt.fg("text", "Copy")}`,
			);
		};

		const titleLeft = pinned
			? pt.fg("title", "KEYS · PINNED", { bold: true })
			: pt.fg("title", "KEYS", { bold: true });
		const armedTag = innerW < 24 ? "[?]·1x" : "[?] · 1-shot";
		const titleRight = pt.fg("faint", pinned ? (armed ? armedTag : "[?]") : "1-shot");
		const gap = Math.max(1, innerW - visibleWidth(titleLeft) - visibleWidth(titleRight));
		const header = `${titleLeft}${" ".repeat(gap)}${titleRight}`;

		if (targetRows < 23) {
			// Compact paired layout so SESSIONS, ACP/WEB, PANELS, and exit hint fit in <= 14 rows
			pushRow(header);
			pushRow(pt.fg("label", "SESSIONS", { bold: true }));
			pushSegRow(pairSegs("s", "Switch", "n", "New"));
			pushSegRow(pairSegs("x", "Close", "d", "Delete"));
			pushSegRow([
				{ text: pt.fg("active", "j", { bold: true }), key: "j" },
				{ text: pt.fg("active", "/", { bold: true }) },
				{ text: `${pt.fg("active", "k", { bold: true })} ${pt.fg("text", "Next/Prev")}`, key: "k" },
				sepSeg(),
				{ text: pt.fg("active", "h", { bold: true }), key: "h" },
				{ text: pt.fg("active", "/", { bold: true }) },
				{ text: `${pt.fg("active", ",", { bold: true })} ${pt.fg("text", "Left")}`, key: "," },
			]);
			if (isGeminiWeb) {
				pushRow(pt.fg("label", "WEB TASK", { bold: true }));
				pushSegRow(pairSegs("r", "Reload", "t", "Status"));
				pushSegRow(pairSegs("w", "Chats", "o", "Open"));
				pushSegRow(pairSegs("e", "Save", "g", "Config"));
			} else {
				pushRow(pt.fg("label", "ACP & MODEL", { bold: true }));
				pushSegRow(pairSegs("p", "Model", "m", "Effort"));
				pushSegRow([
					{ text: pt.fg("active", "[", { bold: true }), key: "[" },
					{ text: pt.fg("active", "/", { bold: true }) },
					{ text: `${pt.fg("active", "]", { bold: true })} ${pt.fg("text", "Prev/Next")}`, key: "]" },
				]);
				pushSegRow([modeSeg("1", "auto"), sepSeg(), modeSeg("2", "plan"), sepSeg(), modeSeg("3", "default")]);
			}
			pushRow(pt.fg("label", "PANELS", { bold: true }));
			pushSegRow(pairSegs("b", "/btw", ".", innerW < 21 ? "Hide" : "Hide R"));
			pushSegRow([
				{ text: `${pt.fg("active", "f", { bold: true })} ${pt.fg("text", "Zoom")}`, key: "f" },
				sepSeg(),
				{ text: pt.fg("active", "y", { bold: true }), key: "y" },
				{ text: pt.fg("active", "/", { bold: true }) },
				{ text: pt.fg("active", "a", { bold: true }), key: "a" },
				{ text: pt.fg("active", "/", { bold: true }) },
				{
					text: `${pt.fg("active", "v", { bold: true })} ${pt.fg("text", narrow ? "Media" : "Clip/Media")}`,
					key: "v",
				},
			]);
			pushSegRow(pairSegs("l", "Overview", "?", pinned ? "Unpin" : "Pin"));
			if (btwOpen && targetRows >= 17) {
				pushBtwRows();
			}
			pushRow(pt.fg("faint", "Tab · Esc"));
			this.#hitTargets = hitTargets.filter((t) => t.row < targetRows);
			return lines.slice(0, targetRows);
		}

		const compactFull = btwOpen && targetRows < 28;
		const rule = pt.fg("border", "─".repeat(Math.max(4, innerW)));
		pushRow(header);
		pushRow(rule);
		pushRow(pt.fg("label", "SESSIONS", { bold: true }));
		pushSegRow(pairSegs("s", "Switch", "n", "New"));
		pushSegRow(pairSegs("x", "Close", "d", "Delete"));
		pushSegRow(pairSegs("j", "Next", "k", "Prev"));
		pushSegRow(singleSegs(",", narrow ? "Toggle left" : "Toggle left sidebar"));
		pushSegRow(singleSegs("h", narrow ? "Focus left" : "Focus left sidebar"));
		if (!compactFull) pushRow("");

		if (isGeminiWeb) {
			pushRow(pt.fg("label", "MODEL", { bold: true }));
			pushSegRow(singleSegs("p", "Model picker"));
			pushSegRow(pairSegs("[", "Prev", "]", narrow ? "Next" : "Next model"));
			if (!compactFull) pushRow("");
			pushRow(pt.fg("label", "WEB TASK", { bold: true }));
			pushSegRow(pairSegs("r", "Reload", "t", "Status"));
			pushSegRow(pairSegs("w", "Chats", "o", "Open"));
			pushSegRow(pairSegs("e", "Save", "g", "Config"));
		} else {
			pushRow(pt.fg("label", "ACP & MODEL", { bold: true }));
			pushSegRow(singleSegs("p", "Model picker"));
			pushSegRow(singleSegs("m", "Cycle effort"));
			pushSegRow(pairSegs("[", "Prev", "]", narrow ? "Next" : "Next model"));
			if (compactFull) {
				if (innerW >= 29) {
					pushSegRow([modeSeg("1", "auto"), sepSeg(), modeSeg("2", "plan"), sepSeg(), modeSeg("3", "default")]);
				} else {
					pushSegRow([modeSeg("1", "auto"), sepSeg(), modeSeg("2", "plan")]);
					pushSegRow([modeSeg("3", "default")]);
				}
			} else {
				pushSegRow([modeSeg("1", "auto")]);
				pushSegRow([modeSeg("2", "plan")]);
				pushSegRow([modeSeg("3", "default")]);
			}
		}
		if (!compactFull) pushRow("");
		pushRow(pt.fg("label", "PANELS", { bold: true }));
		pushSegRow(pairSegs("b", narrow ? "/btw" : "/btw chat", "f", narrow ? "Zoom" : "Zoom /btw"));
		pushSegRow(pairSegs("l", "Overview", ".", narrow ? (innerW < 21 ? "Hide" : "Hide R") : "Hide right"));
		pushSegRow(pairSegs("y", narrow ? "Clip" : "Copy/Clip", "a", "Attach"));
		pushSegRow(pairSegs("v", narrow ? "View" : "View media", "?", pinned ? "Unpin" : "Pin"));
		if (btwOpen) {
			if (!compactFull) pushRow("");
			pushBtwRows();
		}

		const footerText = innerW < 23 ? "Tab · Esc" : "Tab cycle · Esc to exit";
		const footerLines = wrapTextWithAnsi(footerText, innerW).map((l) =>
			paintLine(pt.fg("faint", l), w, pt, { borderRole }),
		);
		while (lines.length < targetRows - footerLines.length - 1) {
			pushRow("");
		}
		if (lines.length < targetRows - footerLines.length) {
			pushRow(rule);
		}
		lines.push(...footerLines);
		this.#hitTargets = hitTargets.filter((t) => t.row < targetRows);
		return lines.slice(0, targetRows);
	}
}
