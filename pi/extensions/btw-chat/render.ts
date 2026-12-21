import type { Theme } from "@earendil-works/pi-coding-agent";
import {
	type Component,
	decodePrintableKey,
	isKeyRelease,
	Markdown,
	matchesKey,
	type OverlayHandle,
	type TUI,
	type TuiMouseEvent,
	type TuiMouseEventResult,
	truncateToWidth,
	visibleWidth,
	wrapTextWithAnsi,
} from "@earendil-works/pi-tui";
import { locateDetailsHeaderRanges, transformDetailsMarkdown } from "../_shared/details-parser.ts";
import { createPanelTheme, type PanelColorRole, type PanelTheme, SAFE_RESET } from "../_shared/panel-theme.ts";
import {
	deleteWordBackward,
	deleteWordForward,
	findWordBoundaryLeft,
	findWordBoundaryRight,
} from "../_shared/word-edit.ts";

const graphemeSegmenter = new Intl.Segmenter(undefined, { granularity: "grapheme" });

function isHighSurrogate(code: number): boolean {
	return code >= 0xd800 && code <= 0xdbff;
}

function isLowSurrogate(code: number): boolean {
	return code >= 0xdc00 && code <= 0xdfff;
}

function isPrintableText(data: string): boolean {
	if (!data) return false;
	for (let i = 0; i < data.length; i++) {
		const code = data.charCodeAt(i);
		if (code < 0x20 || code === 0x7f) return false;
	}
	return true;
}

export function clampCursorToCodePointBoundary(str: string, cursor: number): number {
	const clamped = Math.max(0, Math.min(str.length, cursor));
	if (clamped > 0 && clamped < str.length) {
		if (isHighSurrogate(str.charCodeAt(clamped - 1)) && isLowSurrogate(str.charCodeAt(clamped))) {
			return clamped - 1;
		}
	}
	return clamped;
}

export function prevCodePointOffset(str: string, cursor: number): number {
	const pos = clampCursorToCodePointBoundary(str, cursor);
	if (pos <= 0) return 0;
	if (pos >= 2 && isLowSurrogate(str.charCodeAt(pos - 1)) && isHighSurrogate(str.charCodeAt(pos - 2))) {
		return pos - 2;
	}
	return pos - 1;
}

export function nextCodePointOffset(str: string, cursor: number): number {
	const pos = clampCursorToCodePointBoundary(str, cursor);
	if (pos >= str.length) return str.length;
	if (pos + 1 < str.length && isHighSurrogate(str.charCodeAt(pos)) && isLowSurrogate(str.charCodeAt(pos + 1))) {
		return pos + 2;
	}
	return pos + 1;
}

export function editInputAtCursor(
	input: string,
	cursor: number,
	action:
		| { type: "insert"; text: string }
		| { type: "backspace" }
		| { type: "delete" }
		| { type: "deleteWordBackward" }
		| { type: "deleteWordForward" },
): { input: string; cursor: number } {
	const pos = clampCursorToCodePointBoundary(input, cursor);
	if (action.type === "insert") {
		return {
			input: input.slice(0, pos) + action.text + input.slice(pos),
			cursor: pos + action.text.length,
		};
	}
	if (action.type === "backspace") {
		if (pos <= 0) return { input, cursor: 0 };
		const prev = prevCodePointOffset(input, pos);
		return {
			input: input.slice(0, prev) + input.slice(pos),
			cursor: prev,
		};
	}
	if (action.type === "deleteWordBackward") {
		return deleteWordBackward(input, pos);
	}
	if (action.type === "deleteWordForward") {
		return deleteWordForward(input, pos);
	}
	if (pos >= input.length) return { input, cursor: input.length };
	const next = nextCodePointOffset(input, pos);
	return {
		input: input.slice(0, pos) + input.slice(next),
		cursor: pos,
	};
}

interface InputCell {
	text: string;
	width: number;
	isSpace: boolean;
	isCursor: boolean;
}

/**
 * Wrap single-line input text cleanly across multiple visual lines of at most `maxWidth` columns,
 * highlighting the cursor cell when focused and sliding a `maxLines` viewport window around it.
 */
export function wrapBtwInput(
	input: string,
	cursor: number,
	maxWidth: number,
	isFocused: boolean,
	maxLines = 4,
): string[] {
	const safeW = Math.max(4, Math.floor(maxWidth));
	const clampedCursor = clampCursorToCodePointBoundary(input, cursor);
	const cells: InputCell[] = [];

	for (const seg of graphemeSegmenter.segment(input)) {
		const start = seg.index;
		const end = start + seg.segment.length;
		const isCursorCell = isFocused && clampedCursor >= start && clampedCursor < end;
		const raw = seg.segment;
		const width = Math.max(0, visibleWidth(raw));
		cells.push({
			text: isCursorCell ? `\x1b[7m${raw}\x1b[27m` : raw,
			width,
			isSpace: /^\s+$/.test(raw),
			isCursor: isCursorCell,
		});
	}

	if (isFocused && clampedCursor === input.length) {
		cells.push({
			text: "\x1b[7m \x1b[27m",
			width: 1,
			isSpace: false,
			isCursor: true,
		});
	}

	if (cells.length === 0) return [""];

	const lines: string[] = [];
	let curCells: InputCell[] = [];
	let curW = 0;
	let cursorLine = 0;

	const flushLine = (chunk: InputCell[]) => {
		const lineIdx = lines.length;
		if (chunk.some((c) => c.isCursor)) {
			cursorLine = lineIdx;
		}
		lines.push(chunk.map((c) => c.text).join(""));
	};

	for (const cell of cells) {
		if (curW + cell.width > safeW && curCells.length > 0) {
			// Prefer breaking right after the last space on the current line unless current cell is space
			let breakAt = -1;
			if (!cell.isSpace) {
				for (let i = curCells.length - 1; i >= 0; i--) {
					if (curCells[i]?.isSpace) {
						breakAt = i + 1;
						break;
					}
				}
			}
			if (breakAt > 0 && breakAt < curCells.length) {
				const head = curCells.slice(0, breakAt);
				const tail = curCells.slice(breakAt);
				flushLine(head);
				curCells = tail;
				curW = tail.reduce((sum, c) => sum + c.width, 0);
			} else {
				flushLine(curCells);
				curCells = [];
				curW = 0;
			}
		}
		curCells.push(cell);
		curW += cell.width;
	}
	if (curCells.length > 0) {
		flushLine(curCells);
	}

	if (lines.length <= maxLines) return lines;
	const start = Math.max(0, Math.min(lines.length - maxLines, cursorLine - maxLines + 1));
	return lines.slice(start, start + maxLines);
}

export interface BtwMessage {
	role: "user" | "assistant" | "error";
	text: string;
}

export interface BtwThreadState {
	id: number;
	conversationId: string | null;
	messages: BtwMessage[];
	busy: boolean;
	input: string;
	cursor: number;
	scrollOffset: number;
	follow: boolean;
}

export interface BtwSidebarState {
	open: boolean;
	focused: boolean;
	threads: BtwThreadState[];
	activeThreadIndex: number;
	modelLabel: string;
}

export function createBtwThread(id: number): BtwThreadState {
	return {
		id,
		conversationId: null,
		messages: [],
		busy: false,
		input: "",
		cursor: 0,
		scrollOffset: 0,
		follow: true,
	};
}

export function getActiveBtwThread(state: BtwSidebarState): BtwThreadState {
	if (state.threads.length === 0) {
		state.threads.push(createBtwThread(1));
		state.activeThreadIndex = 0;
	}
	const clamped = Math.max(0, Math.min(state.threads.length - 1, state.activeThreadIndex));
	state.activeThreadIndex = clamped;
	return state.threads[clamped] ?? state.threads[0] ?? createBtwThread(1);
}

function paintLine(content: string, width: number, pt: PanelTheme, borderRole: PanelColorRole): string {
	const innerW = Math.max(4, width - 3);
	const safe = truncateToWidth(content, innerW, "…").replaceAll("\x1b[0m", SAFE_RESET);
	const pad = Math.max(0, innerW - visibleWidth(safe));
	const border = pt.fg(borderRole, "│");
	return `${border} ${safe}${" ".repeat(pad)} \x1b[0m`;
}

export interface BtwSidebarCallbacks {
	onSubmit: (text: string) => void;
	onClose: () => void;
	onClear: () => void;
	onAbort: () => void;
	onNewThread?: () => void;
	onSelectThread?: (index: number) => void;
	onCycleThread?: (delta: 1 | -1) => void;
	onCloseThread?: (index?: number) => void;
}

type TabHitAction = { type: "select"; index: number } | { type: "new" } | { type: "close" };

interface TabHitTarget {
	startCol: number;
	endCol: number;
	action: TabHitAction;
}

interface SelectableTui extends TUI {
	hasActiveSelection?: () => boolean;
	copyActiveSelectionToClipboard?: () => Promise<boolean>;
}

const LEFT_GUTTER_COLS = 2; // "│ " prefix added by paintLine

export class BtwSidebarComponent implements Component {
	#state: BtwSidebarState;
	#tui: SelectableTui;
	#getTheme: () => Theme | undefined;
	#getHandle: () => OverlayHandle | null;
	#callbacks: BtwSidebarCallbacks;
	#fullHeight: boolean;
	#getRows?: () => number;
	#expandedDetails = new Map<string, boolean>();
	#detailsHeaderRows = new Map<number, { key: string; defaultOpen: boolean; msg: BtwMessage }>();
	#mdCache = new WeakMap<BtwMessage, { themeSig: string; text: string; md: Markdown }>();
	#tabHitTargets: TabHitTarget[] = [];
	#tabRowIndex = 1;
	#lastTopRowsCount = 4;
	#lastBodyBudget = 0;

	constructor(
		state: BtwSidebarState,
		tui: TUI,
		getTheme: () => Theme | undefined,
		getHandle: () => OverlayHandle | null,
		callbacks: BtwSidebarCallbacks,
		opts?: { fullHeight?: boolean; getRows?: () => number },
	) {
		this.#state = state;
		this.#tui = tui as SelectableTui;
		this.#getTheme = getTheme;
		this.#getHandle = getHandle;
		this.#callbacks = callbacks;
		this.#fullHeight = Boolean(opts?.fullHeight);
		this.#getRows = opts?.getRows;
	}

	get expandedDetailsCount(): number {
		return this.#expandedDetails.size;
	}

	getCachedMarkdown(msg: BtwMessage): Markdown | undefined {
		return this.#mdCache.get(msg)?.md;
	}

	#pruneExpandedDetails(): void {
		if (this.#expandedDetails.size === 0) return;
		const liveThreadIds = new Set<number>();
		for (const thread of this.#state.threads) {
			if (thread.messages.length > 0) {
				liveThreadIds.add(thread.id);
			}
		}
		for (const key of this.#expandedDetails.keys()) {
			const colon = key.indexOf(":");
			const threadId = colon > 0 ? Number(key.slice(0, colon)) : Number.NaN;
			if (!Number.isInteger(threadId) || !liveThreadIds.has(threadId)) {
				this.#expandedDetails.delete(key);
			}
		}
	}

	invalidate(): void {
		// Preserve #mdCache WeakMap across invalidate() calls; entries are keyed by msg + themeSig + text.
		this.#pruneExpandedDetails();
	}

	#activeThread(): BtwThreadState {
		return getActiveBtwThread(this.#state);
	}

	#visibleHeight(): number {
		const rows = this.#getRows ? this.#getRows() : (this.#tui?.terminal?.rows ?? 30);
		return this.#fullHeight ? Math.max(10, rows) : Math.max(10, rows - 1);
	}

	handleMouse(event: TuiMouseEvent): TuiMouseEventResult | undefined {
		if (event.type === "wheel" && event.wheelDelta) {
			const active = this.#activeThread();
			active.follow = false;
			active.scrollOffset = Math.max(0, active.scrollOffset + event.wheelDelta);
			return { handled: true, render: true };
		}

		// Leave press/drag/release unhandled so TuiAltScreen's screen-level text
		// selection (drag to select, double/triple-click, release to copy) works.
		if (event.type !== "click" || event.button !== "left") {
			return undefined;
		}

		// Keep double/triple-click word and line selection intact.
		if ((event.clickCount ?? 1) > 1) {
			return undefined;
		}

		if (event.y === this.#tabRowIndex) {
			for (const target of this.#tabHitTargets) {
				if (event.x >= target.startCol && event.x < target.endCol) {
					if (target.action.type === "select") {
						this.#callbacks.onSelectThread?.(target.action.index);
					} else if (target.action.type === "new") {
						this.#callbacks.onNewThread?.();
					} else if (target.action.type === "close") {
						this.#callbacks.onCloseThread?.();
					}
					return { handled: true, focus: true, render: true };
				}
			}
			return { handled: true, focus: true };
		}

		const bodyTop = this.#lastTopRowsCount;
		if (event.y >= bodyTop && event.y < bodyTop + this.#lastBodyBudget) {
			const active = this.#activeThread();
			const transcriptRow = active.scrollOffset + (event.y - bodyTop);
			const hit = this.#detailsHeaderRows.get(transcriptRow);
			if (hit) {
				const cur = this.#expandedDetails.get(hit.key) ?? hit.defaultOpen;
				this.#expandedDetails.set(hit.key, !cur);
				this.#mdCache.delete(hit.msg);
				return { handled: true, focus: true, render: true };
			}
		}

		return { handled: true, focus: true };
	}

	handleInput(data: string): void {
		if (isKeyRelease(data)) return;

		const active = this.#activeThread();

		if (matchesKey(data, "escape")) {
			if (active.busy) {
				this.#callbacks.onAbort();
			} else {
				this.#callbacks.onClose();
			}
			return;
		}

		if (matchesKey(data, "ctrl+c")) {
			if (this.#tui.hasActiveSelection?.()) {
				void this.#tui.copyActiveSelectionToClipboard?.();
				return;
			}
			if (!active.busy && active.input.length > 0) {
				active.input = "";
				active.cursor = 0;
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "ctrl+t")) {
			this.#callbacks.onNewThread?.();
			return;
		}

		if (matchesKey(data, "ctrl+w")) {
			this.#callbacks.onCloseThread?.();
			return;
		}

		if (matchesKey(data, "shift+tab")) {
			this.#callbacks.onCycleThread?.(-1);
			return;
		}

		if (matchesKey(data, "tab")) {
			this.#callbacks.onCycleThread?.(1);
			return;
		}

		if (matchesKey(data, "ctrl+l")) {
			this.#callbacks.onClear();
			return;
		}

		if (matchesKey(data, "enter") || matchesKey(data, "return")) {
			const trimmed = active.input.trim();
			if (!trimmed || active.busy) return;
			active.input = "";
			active.cursor = 0;
			active.follow = true;
			this.#callbacks.onSubmit(trimmed);
			return;
		}

		if (matchesKey(data, "pageUp") || matchesKey(data, "ctrl+u")) {
			active.follow = false;
			active.scrollOffset = Math.max(0, active.scrollOffset - 6);
			this.#tui.requestRender();
			return;
		}

		if (matchesKey(data, "pageDown") || matchesKey(data, "ctrl+d")) {
			active.scrollOffset += 6;
			this.#tui.requestRender();
			return;
		}

		if (matchesKey(data, "up") && active.input.length === 0) {
			active.follow = false;
			active.scrollOffset = Math.max(0, active.scrollOffset - 1);
			this.#tui.requestRender();
			return;
		}

		if (matchesKey(data, "down") && active.input.length === 0) {
			active.scrollOffset += 1;
			this.#tui.requestRender();
			return;
		}

		if (matchesKey(data, "ctrl+left") || matchesKey(data, "alt+left")) {
			const nextCursor = findWordBoundaryLeft(active.input, active.cursor);
			if (nextCursor !== active.cursor) {
				active.cursor = nextCursor;
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "ctrl+right") || matchesKey(data, "alt+right")) {
			const nextCursor = findWordBoundaryRight(active.input, active.cursor);
			if (nextCursor !== active.cursor) {
				active.cursor = nextCursor;
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "left")) {
			const nextCursor = prevCodePointOffset(active.input, active.cursor);
			if (nextCursor !== active.cursor) {
				active.cursor = nextCursor;
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "right")) {
			const nextCursor = nextCodePointOffset(active.input, active.cursor);
			if (nextCursor !== active.cursor) {
				active.cursor = nextCursor;
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "home") || matchesKey(data, "ctrl+a")) {
			active.cursor = 0;
			this.#tui.requestRender();
			return;
		}

		if (matchesKey(data, "end") || matchesKey(data, "ctrl+e")) {
			active.cursor = active.input.length;
			this.#tui.requestRender();
			return;
		}

		if (matchesKey(data, "ctrl+backspace") || matchesKey(data, "ctrl+h") || matchesKey(data, "alt+backspace")) {
			const next = editInputAtCursor(active.input, active.cursor, { type: "deleteWordBackward" });
			if (next.input !== active.input || next.cursor !== active.cursor) {
				active.input = next.input;
				active.cursor = next.cursor;
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "backspace")) {
			const next = editInputAtCursor(active.input, active.cursor, { type: "backspace" });
			if (next.input !== active.input || next.cursor !== active.cursor) {
				active.input = next.input;
				active.cursor = next.cursor;
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "ctrl+delete") || matchesKey(data, "alt+delete")) {
			const next = editInputAtCursor(active.input, active.cursor, { type: "deleteWordForward" });
			if (next.input !== active.input || next.cursor !== active.cursor) {
				active.input = next.input;
				active.cursor = next.cursor;
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "delete")) {
			const next = editInputAtCursor(active.input, active.cursor, { type: "delete" });
			if (next.input !== active.input || next.cursor !== active.cursor) {
				active.input = next.input;
				active.cursor = next.cursor;
				this.#tui.requestRender();
			}
			return;
		}

		const printable = decodePrintableKey(data) ?? (isPrintableText(data) ? data : undefined);
		if (printable) {
			const next = editInputAtCursor(active.input, active.cursor, { type: "insert", text: printable });
			active.input = next.input;
			active.cursor = next.cursor;
			this.#tui.requestRender();
		}
	}

	#detailsKey(threadId: number, blockKey: string): string {
		return `${threadId}:${blockKey}`;
	}

	#getMarkdownComponent(threadId: number, msg: BtwMessage, pt: PanelTheme): Markdown {
		const cached = this.#mdCache.get(msg);
		if (cached && cached.themeSig === pt.signature && cached.text === msg.text) {
			return cached.md;
		}
		const mdTheme = pt.buildMarkdownTheme();
		const md = new Markdown(
			msg.text.trim(),
			0,
			0,
			mdTheme,
			{ color: (text) => pt.fg("text", text) },
			{
				transform: (raw) =>
					transformDetailsMarkdown(raw, {
						isExpanded: (block) =>
							this.#expandedDetails.get(this.#detailsKey(threadId, block.key)) ?? block.defaultOpen,
						hint: "click",
					}).markdown,
			},
		);
		this.#mdCache.set(msg, { themeSig: pt.signature, text: msg.text, md });
		return md;
	}

	#buildTabLine(innerW: number, pt: PanelTheme): string {
		this.#tabHitTargets = [];
		const threads = this.#state.threads;
		const activeIdx = this.#state.activeThreadIndex;

		const newLabel = "[+]";
		const closeLabel = "[×]";
		const controlsPlain = `${newLabel} ${closeLabel}`;
		const controlsWidth = visibleWidth(controlsPlain);
		const maxTabsWidth = Math.max(4, innerW - controlsWidth - 1);

		const items = threads.map((t, idx) => {
			const isActive = idx === activeIdx;
			const busyDot = t.busy ? "•" : "";
			const raw = isActive ? `[${t.id}${busyDot}]` : `${t.id}${busyDot}`;
			const styled = isActive ? pt.fg("active", raw, { bold: true }) : pt.fg(t.busy ? "label" : "muted", raw);
			return { idx, raw, styled, width: visibleWidth(raw) };
		});

		// Fit as many tabs as possible centered around the active tab
		let start = activeIdx;
		let end = activeIdx;
		let used = items[activeIdx]?.width ?? 0;

		while (start > 0 || end < items.length - 1) {
			let expanded = false;
			const needLeftEllipsis = start > 0;
			const needRightEllipsis = end < items.length - 1;
			const reserveLeft = needLeftEllipsis ? 2 : 0;
			const reserveRight = needRightEllipsis ? 2 : 0;

			if (end < items.length - 1) {
				const next = items[end + 1];
				const nextRightReserve = end + 1 < items.length - 1 ? 2 : 0;
				if (next && used + 1 + next.width + reserveLeft + nextRightReserve <= maxTabsWidth) {
					end += 1;
					used += 1 + next.width;
					expanded = true;
				}
			}
			if (start > 0) {
				const prev = items[start - 1];
				const nextLeftReserve = start - 1 > 0 ? 2 : 0;
				if (prev && used + 1 + prev.width + nextLeftReserve + reserveRight <= maxTabsWidth) {
					start -= 1;
					used += 1 + prev.width;
					expanded = true;
				}
			}
			if (!expanded) break;
		}

		const parts: string[] = [];
		let col = LEFT_GUTTER_COLS;

		if (start > 0) {
			parts.push(pt.fg("faint", "‹"));
			col += 2; // "‹ "
		}

		for (let i = start; i <= end; i++) {
			const item = items[i];
			if (!item) continue;
			parts.push(item.styled);
			this.#tabHitTargets.push({
				startCol: col,
				endCol: col + item.width,
				action: { type: "select", index: item.idx },
			});
			col += item.width + 1;
		}

		if (end < items.length - 1) {
			parts.push(pt.fg("faint", "›"));
			col += 2;
		}

		const leftStr = parts.join(" ");
		const leftW = visibleWidth(leftStr);
		const gap = Math.max(1, innerW - leftW - controlsWidth);
		const controlsStartCol = LEFT_GUTTER_COLS + leftW + gap;

		const newW = visibleWidth(newLabel);
		const closeW = visibleWidth(closeLabel);
		this.#tabHitTargets.push({
			startCol: controlsStartCol,
			endCol: controlsStartCol + newW,
			action: { type: "new" },
		});
		this.#tabHitTargets.push({
			startCol: controlsStartCol + newW + 1,
			endCol: controlsStartCol + newW + 1 + closeW,
			action: { type: "close" },
		});

		const rightStr = `${pt.fg("muted", newLabel)} ${pt.fg("faint", closeLabel)}`;
		return `${leftStr}${" ".repeat(gap)}${rightStr}`;
	}

	#buildTranscriptLines(active: BtwThreadState, innerW: number, pt: PanelTheme): string[] {
		this.#detailsHeaderRows.clear();

		if (active.messages.length === 0 && !active.busy) {
			return [
				...wrapTextWithAnsi("Ask a side question without cluttering your main chat.", innerW).map((l) =>
					pt.fg("muted", l),
				),
				"",
				...wrapTextWithAnsi("Context: read-only main chat snapshot", innerW).map((l) => pt.fg("faint", l)),
				...wrapTextWithAnsi(
					"Keys: Alt+B toggle · Ctrl+T new · Tab cycle · Ctrl+W close · Esc stop/hide",
					innerW,
				).map((l) => pt.fg("faint", l)),
			];
		}

		const out: string[] = [];
		for (const msg of active.messages) {
			if (msg.role === "assistant") {
				out.push(pt.fg("label", "BTW", { bold: true }));
				const md = this.#getMarkdownComponent(active.id, msg, pt);
				const mdLines = md.render(innerW);
				const startRow = out.length;
				const headerRanges = locateDetailsHeaderRanges(mdLines, msg.text);
				for (const range of headerRanges) {
					const scopedKey = this.#detailsKey(active.id, range.block.key);
					for (let lineIdx = range.startLine; lineIdx <= range.endLine; lineIdx++) {
						this.#detailsHeaderRows.set(startRow + lineIdx, {
							key: scopedKey,
							defaultOpen: range.block.defaultOpen,
							msg,
						});
					}
				}
				for (const line of mdLines) {
					out.push(line);
				}
				out.push("");
				continue;
			}

			const badge =
				msg.role === "user" ? pt.fg("active", "You", { bold: true }) : pt.fg("error", "Err", { bold: true });
			const textRole: PanelColorRole = msg.role === "error" ? "error" : "text";
			const paragraphs = msg.text.split(/\r?\n/);
			let first = true;
			for (const para of paragraphs) {
				const wrapped = wrapTextWithAnsi(para || " ", Math.max(8, innerW - 5));
				for (const chunk of wrapped) {
					const lead = first ? `${badge}  ` : "     ";
					first = false;
					out.push(`${lead}${pt.fg(textRole, chunk)}`);
				}
			}
			out.push("");
		}

		if (active.busy) {
			out.push(`${pt.fg("label", "BTW", { bold: true })}  ${pt.fg("muted", "thinking…")}`);
		}
		return out;
	}

	render(width: number): string[] {
		this.#pruneExpandedDetails();
		const active = this.#activeThread();
		const totalHeight = this.#visibleHeight();
		const pt = createPanelTheme(this.#getTheme());
		const innerW = Math.max(4, width - 3);
		const isFocused = Boolean(this.#getHandle()?.isFocused() ?? this.#state.focused);
		const borderRole: PanelColorRole = isFocused ? "focusBorder" : "border";
		const rule = pt.fg("border", "─".repeat(innerW));

		const statusStr = active.busy
			? pt.fg("active", "thinking…")
			: active.conversationId
				? pt.fg("muted", `${Math.ceil(active.messages.length / 2)}t`)
				: pt.fg("faint", "ready");
		const headerLeft = `${pt.fg("label", "BTW", { bold: true })} ${pt.fg("muted", "side chat")}`;
		const escTag = pt.fg("faint", active.busy ? "[Esc stop]" : "[Esc]");
		const headerRight = `${statusStr} ${escTag}`;
		const headerGap = Math.max(1, innerW - visibleWidth(headerLeft) - visibleWidth(headerRight));
		const headerLine = `${headerLeft}${" ".repeat(headerGap)}${headerRight}`;

		const tabLine = this.#buildTabLine(innerW, pt);

		const modelLine = this.#state.modelLabel
			? pt.fg("faint", `model: ${this.#state.modelLabel}`)
			: pt.fg("faint", "model: agy default");

		// Bottom input + footer block: rule(1) + input(1..4) + hint(1..2)
		const inputPrompt = pt.fg(isFocused ? "active" : "muted", "› ");
		const cursorChar = isFocused ? "\x1b[7m \x1b[27m" : "";
		const inputLines: string[] = [];
		if (active.input.length === 0) {
			const placeholder = active.busy ? "waiting for reply…" : "ask /btw question…";
			inputLines.push(`${inputPrompt}${cursorChar}${pt.fg("faint", placeholder)}`);
		} else {
			const wrappedInput = wrapBtwInput(active.input, active.cursor, Math.max(6, innerW - 2), isFocused, 4);
			wrappedInput.forEach((line, idx) => {
				const lead = idx === 0 ? inputPrompt : "  ";
				inputLines.push(`${lead}${pt.fg("text", line)}`);
			});
		}

		const rawHint = isFocused
			? active.busy
				? "Esc stop · Tab switch · Ctrl+T new · Ctrl+W close"
				: "Enter send · Tab switch · Ctrl+T new · Ctrl+W close · Esc hide"
			: "Alt+B focus/close";
		const hintLines = wrapTextWithAnsi(rawHint, innerW).map((l) => pt.fg("faint", l));

		const topRows = [headerLine, tabLine, modelLine, rule];
		this.#tabRowIndex = 1;
		const bottomRows = [rule, ...inputLines, ...hintLines];
		const bodyBudget = Math.max(1, totalHeight - topRows.length - bottomRows.length);
		this.#lastTopRowsCount = topRows.length;
		this.#lastBodyBudget = bodyBudget;

		const allTranscript = this.#buildTranscriptLines(active, innerW, pt);
		let bodySlice: string[] = [];
		if (allTranscript.length <= bodyBudget) {
			active.scrollOffset = 0;
			bodySlice = [...allTranscript];
			while (bodySlice.length < bodyBudget) bodySlice.push("");
		} else {
			const maxStart = Math.max(0, allTranscript.length - bodyBudget);
			if (active.follow) {
				active.scrollOffset = maxStart;
			} else {
				active.scrollOffset = Math.max(0, Math.min(maxStart, active.scrollOffset));
				if (active.scrollOffset >= maxStart) {
					active.follow = true;
				}
			}
			bodySlice = allTranscript.slice(active.scrollOffset, active.scrollOffset + bodyBudget);
		}

		const out: string[] = [];
		for (const line of topRows) out.push(paintLine(line, width, pt, borderRole));
		for (const line of bodySlice) out.push(paintLine(line, width, pt, borderRole));
		for (const line of bottomRows) out.push(paintLine(line, width, pt, borderRole));
		return out;
	}
}
