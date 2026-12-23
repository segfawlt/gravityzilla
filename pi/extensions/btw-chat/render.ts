import type { Theme } from "@earendil-works/pi-coding-agent";
import {
	type Component,
	decodePrintableKey,
	HStack,
	isKeyRelease,
	Markdown,
	matchesKey,
	type OverlayHandle,
	ScrollView,
	type TUI,
	type TuiMouseEvent,
	type TuiMouseEventResult,
	truncateToWidth,
	VStack,
	visibleWidth,
	wrapTextWithAnsi,
} from "@earendil-works/pi-tui";
import { locateDetailsHeaderRanges, transformDetailsMarkdown } from "../_shared/details-parser.ts";
import { createPanelTheme, type PanelColorRole, type PanelTheme, SAFE_RESET } from "../_shared/panel-theme.ts";
import { getLayoutNodeSymbol, readLayoutNode } from "../_shared/pi-tui-adapter.ts";
import {
	deleteWordBackward,
	deleteWordForward,
	findWordBoundaryLeft,
	findWordBoundaryRight,
} from "../_shared/word-edit.ts";
import type { BtwToolStep } from "./backend.ts";

const graphemeSegmenter = new Intl.Segmenter(undefined, { granularity: "grapheme" });
const MAX_HISTORY_ENTRIES = 50;
const BRACKETED_PASTE_START = "\x1b[200~";
const BRACKETED_PASTE_END = "\x1b[201~";

function isHighSurrogate(code: number): boolean {
	return code >= 0xd800 && code <= 0xdbff;
}

function isLowSurrogate(code: number): boolean {
	return code >= 0xdc00 && code <= 0xdfff;
}

function stripDisallowedControls(text: string): string {
	let out = "";
	for (let i = 0; i < text.length; i++) {
		const code = text.charCodeAt(i);
		if (code === 0x0a) {
			out += "\n";
		} else if (code === 0x09) {
			out += "  ";
		} else if (code >= 0x20 && code !== 0x7f) {
			out += text[i];
		}
	}
	return out;
}

function isPrintableText(data: string, allowNewline = false): boolean {
	if (!data) return false;
	for (let i = 0; i < data.length; i++) {
		const code = data.charCodeAt(i);
		if (allowNewline && code === 0x0a) continue;
		if (code < 0x20 || code === 0x7f) return false;
	}
	return true;
}

/**
 * Extract insertable text from raw input, supporting bracketed multiline pastes
 * while rejecting bare control sequences so Ctrl shortcuts never insert garbage.
 */
export function extractInsertableText(data: string): string | undefined {
	if (!data) return undefined;
	if (data.includes(BRACKETED_PASTE_START) || data.includes(BRACKETED_PASTE_END)) {
		const cleaned = stripDisallowedControls(
			data
				.replaceAll(BRACKETED_PASTE_START, "")
				.replaceAll(BRACKETED_PASTE_END, "")
				.replaceAll("\r\n", "\n")
				.replaceAll("\r", "\n"),
		);
		return cleaned || undefined;
	}
	const decoded = decodePrintableKey(data);
	if (decoded) return decoded;
	if (data.length > 1 && (data.includes("\n") || data.includes("\r"))) {
		const normalized = data.replaceAll("\r\n", "\n").replaceAll("\r", "\n").replaceAll("\t", "  ");
		return isPrintableText(normalized, true) ? normalized : undefined;
	}
	return isPrintableText(data, false) ? data : undefined;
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

function moveCursorVertical(input: string, cursor: number, delta: -1 | 1): number {
	const pos = clampCursorToCodePointBoundary(input, cursor);
	const lineStart = input.lastIndexOf("\n", Math.max(0, pos - 1)) + 1;
	const col = pos - (pos > 0 && input[pos - 1] === "\n" ? pos : lineStart);
	const effectiveLineStart = pos > 0 && input[pos - 1] === "\n" ? pos : lineStart;

	if (delta === -1) {
		if (effectiveLineStart === 0) return 0;
		const prevLineEnd = effectiveLineStart - 1;
		const prevLineStart = prevLineEnd > 0 ? input.lastIndexOf("\n", prevLineEnd - 1) + 1 : 0;
		return clampCursorToCodePointBoundary(input, Math.min(prevLineEnd, prevLineStart + col));
	}

	const lineEnd = input.indexOf("\n", pos);
	if (lineEnd < 0) return input.length;
	const nextLineStart = lineEnd + 1;
	const nextLineEndIdx = input.indexOf("\n", nextLineStart);
	const nextLineEnd = nextLineEndIdx < 0 ? input.length : nextLineEndIdx;
	return clampCursorToCodePointBoundary(input, Math.min(nextLineEnd, nextLineStart + col));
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
 * Wrap single- or multi-line input text cleanly across visual lines of at most `maxWidth` columns,
 * highlighting the cursor cell when focused and sliding a `maxLines` viewport window around it.
 */
export function wrapBtwInput(
	input: string,
	cursor: number,
	maxWidth: number,
	isFocused: boolean,
	maxLines = 6,
): string[] {
	const safeW = Math.max(4, Math.floor(maxWidth));
	const clampedCursor = clampCursorToCodePointBoundary(input, cursor);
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

	for (const seg of graphemeSegmenter.segment(input)) {
		const start = seg.index;
		const end = start + seg.segment.length;
		const raw = seg.segment;

		if (raw === "\n") {
			if (isFocused && clampedCursor === start) {
				curCells.push({
					text: "\x1b[7m \x1b[27m",
					width: 1,
					isSpace: false,
					isCursor: true,
				});
			}
			flushLine(curCells);
			curCells = [];
			curW = 0;
			continue;
		}

		const isCursorCell = isFocused && clampedCursor >= start && clampedCursor < end;
		const width = Math.max(0, visibleWidth(raw));
		const cell: InputCell = {
			text: isCursorCell ? `\x1b[7m${raw}\x1b[27m` : raw,
			width,
			isSpace: /^\s+$/.test(raw),
			isCursor: isCursorCell,
		};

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

	if (isFocused && clampedCursor === input.length) {
		curCells.push({
			text: "\x1b[7m \x1b[27m",
			width: 1,
			isSpace: false,
			isCursor: true,
		});
	}

	if (curCells.length > 0 || lines.length === 0) {
		flushLine(curCells);
	}

	if (lines.length <= maxLines) return lines;
	const start = Math.max(0, Math.min(lines.length - maxLines, cursorLine - maxLines + 1));
	return lines.slice(start, start + maxLines);
}

export type BtwTurnBlock = { type: "text"; stepIndex: number; text: string } | { type: "tool"; step: BtwToolStep };

export interface BtwMessage {
	role: "user" | "assistant" | "error";
	text: string;
	blocks?: BtwTurnBlock[];
}

export interface BtwModelOverride {
	provider: string;
	id: string;
	name?: string;
	reasoning?: boolean;
	thinkingLevelMap?: Record<string, string | null | undefined>;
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
	history: string[];
	historyIndex: number;
	savedDraft: string;
	queuedPrompts: string[];
	modelOverride?: BtwModelOverride | null;
	effortOverride?: string | null;
}

export interface BtwSidebarState {
	open: boolean;
	focused: boolean;
	fullscreen?: boolean;
	threads: BtwThreadState[];
	activeThreadIndex: number;
	modelLabel: string;
	resolveThreadModelLabel?: (thread: BtwThreadState) => string;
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
		history: [],
		historyIndex: -1,
		savedDraft: "",
		queuedPrompts: [],
		modelOverride: null,
		effortOverride: null,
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
	onFocus?: () => void;
	onToggleFullscreen?: () => void;
	onPickModel?: () => void;
	onPromoteThread?: () => void;
	onCopyText?: (text: string) => void;
	onNewThread?: () => void;
	onSelectThread?: (index: number) => void;
	onCycleThread?: (delta: 1 | -1) => void;
	onCloseThread?: (index?: number) => void;
}

type TabHitAction =
	| { type: "select"; index: number }
	| { type: "zoom" }
	| { type: "promote" }
	| { type: "new" }
	| { type: "close" };

interface ColHitTarget {
	startCol: number;
	endCol: number;
}

interface TabHitTarget extends ColHitTarget {
	action: TabHitAction;
}

interface SelectableTui extends TUI {
	hasActiveSelection?: () => boolean;
	copyActiveSelectionToClipboard?: () => Promise<boolean>;
	copyTextToClipboard?: (text: string) => Promise<boolean>;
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
	#fullscreenKey: string;
	#expandedDetails = new Map<string, boolean>();
	#detailsHeaderRows = new Map<number, { key: string; defaultOpen: boolean; cacheKey: object }>();
	#mdCache = new WeakMap<object, { themeSig: string; text: string; md: Markdown }>();
	#tabHitTargets: TabHitTarget[] = [];
	#tabRowIndex = 0;
	#lastTopRowsCount = 3;
	#lastBodyBudget = 0;
	#scrollView: ScrollView;
	#layoutRoot: VStack;
	#scrollThreadId: number | null = null;
	#pendingScrollSync = false;
	#inLayoutTree = false;

	constructor(
		state: BtwSidebarState,
		tui: TUI,
		getTheme: () => Theme | undefined,
		getHandle: () => OverlayHandle | null,
		callbacks: BtwSidebarCallbacks,
		opts?: { fullHeight?: boolean; getRows?: () => number; fullscreenKey?: string },
	) {
		this.#state = state;
		this.#tui = tui as SelectableTui;
		this.#getTheme = getTheme;
		this.#getHandle = getHandle;
		this.#callbacks = callbacks;
		this.#fullHeight = Boolean(opts?.fullHeight);
		this.#getRows = opts?.getRows;
		this.#fullscreenKey = opts?.fullscreenKey?.trim() || "alt+f";

		const transcriptLeaf: Component = {
			render: (width: number) => this.#renderTranscriptLeaf(width),
			invalidate: () => {},
			handleMouse: (event: TuiMouseEvent) => this.#handleTranscriptMouse(event),
		};

		this.#scrollView = new ScrollView(transcriptLeaf, {
			follow: "end",
			primary: false,
			overscroll: "contain",
			scrollbar: "auto",
		});

		const leftBorderComp: Component = {
			render: () => {
				const pt = createPanelTheme(this.#getTheme());
				const borderRole = this.#borderRole();
				const borderLine = `${pt.fg(borderRole, "│")} \x1b[0m`;
				const count = Math.max(24, (this.#tui?.terminal?.rows ?? 40) + 4);
				return Array.from({ length: count }, () => borderLine);
			},
			invalidate: () => {},
		};

		const topHeaderComp: Component = {
			render: (width: number) => {
				const active = this.#activeThread();
				const pt = createPanelTheme(this.#getTheme());
				const innerW = Math.max(4, width - 3);
				const borderRole = this.#borderRole();
				return this.#buildTopRows(active, innerW, pt).map((line) => paintLine(line, width, pt, borderRole));
			},
			invalidate: () => {},
			handleMouse: (event: TuiMouseEvent) => this.#handleHeaderMouse(event),
		};

		const bottomInputComp: Component = {
			render: (width: number) => {
				const active = this.#activeThread();
				const pt = createPanelTheme(this.#getTheme());
				const innerW = Math.max(4, width - 3);
				const isFocused = this.#isFocused();
				const borderRole = isFocused ? "focusBorder" : "border";
				return this.#buildBottomRows(active, innerW, pt, isFocused).map((line) =>
					paintLine(line, width, pt, borderRole),
				);
			},
			invalidate: () => {},
			handleMouse: (event: TuiMouseEvent) => {
				if (event.type === "wheel" && event.wheelDelta) {
					this.#scrollBy(event.wheelDelta);
					return { handled: true, render: true };
				}
				if (event.type === "click" && event.button === "left" && (event.clickCount ?? 1) === 1) {
					this.#callbacks.onFocus?.();
					return { handled: true, render: true };
				}
				return undefined;
			},
		};

		const bodyHStack = new HStack([
			{ component: leftBorderComp, basis: 2, grow: 0, shrink: 0 },
			{ component: this.#scrollView, basis: 0, grow: 1, shrink: 1, minSize: 1 },
		]);

		this.#layoutRoot = new VStack([
			{ component: topHeaderComp, basis: "auto", grow: 0, shrink: 0 },
			{ component: bodyHStack, basis: 0, grow: 1, shrink: 1, minSize: 1 },
			{ component: bottomInputComp, basis: "auto", grow: 0, shrink: 0 },
		]);

		Object.defineProperty(this, getLayoutNodeSymbol(), {
			enumerable: false,
			configurable: true,
			value: () => {
				if (!this.#fullHeight) return undefined;
				this.#inLayoutTree = true;
				return readLayoutNode(this.#layoutRoot);
			},
		});
	}

	get expandedDetailsCount(): number {
		return this.#expandedDetails.size;
	}

	getCachedMarkdown(msg: BtwMessage): Markdown | undefined {
		return this.#mdCache.get(msg)?.md;
	}

	/** Persist outgoing ScrollView position before switching the active thread index. */
	syncThreadScrollBeforeSwitch(): void {
		if (this.#scrollThreadId === null) return;
		const prev = this.#state.threads.find((t) => t.id === this.#scrollThreadId);
		if (prev) {
			prev.scrollOffset = this.#scrollView.scrollTop;
			prev.follow = this.#scrollView.isFollowingEnd;
		}
		this.#pendingScrollSync = true;
	}

	/** Force ScrollView to the bottom unconditionally (e.g. on submit or clear). */
	scrollToEnd(): void {
		const active = this.#activeThread();
		active.follow = true;
		if (this.#fullHeight) {
			this.#scrollView.scrollToEnd();
			active.scrollOffset = this.#scrollView.scrollTop;
		} else {
			active.scrollOffset = 0;
		}
	}

	/** Reset cached ScrollView thread tracking when threads are reset or recreated. */
	resetScrollState(): void {
		this.#scrollThreadId = null;
		this.#pendingScrollSync = true;
		if (this.#fullHeight) {
			this.#scrollView.scrollToEnd();
		}
	}

	/** Request that the ScrollView snap to the end only if it is currently following the end. */
	scrollToEndIfFollowing(threadId?: number): void {
		const active = this.#activeThread();
		if (threadId !== undefined && active.id !== threadId) return;
		if (this.#fullHeight) {
			if (this.#scrollView.isFollowingEnd) {
				this.#scrollView.scrollToEnd();
				active.scrollOffset = this.#scrollView.scrollTop;
				active.follow = true;
			} else {
				active.follow = false;
				active.scrollOffset = this.#scrollView.scrollTop;
			}
			return;
		}
		if (active.follow) {
			active.scrollOffset = Math.max(0, active.scrollOffset);
		}
	}

	#isFocused(): boolean {
		return Boolean(this.#getHandle()?.isFocused() ?? this.#state.focused);
	}

	#borderRole(): PanelColorRole {
		return this.#isFocused() ? "focusBorder" : "border";
	}

	#scrollBy(delta: number): void {
		const active = this.#activeThread();
		if (this.#fullHeight) {
			this.#scrollView.scrollBy(delta);
			active.scrollOffset = this.#scrollView.scrollTop;
			active.follow = this.#scrollView.isFollowingEnd;
			return;
		}
		if (delta < 0) active.follow = false;
		active.scrollOffset = Math.max(0, active.scrollOffset + delta);
	}

	#renderTranscriptLeaf(width: number): string[] {
		this.#pruneExpandedDetails();
		const active = this.#activeThread();
		const pt = createPanelTheme(this.#getTheme());
		const innerW = Math.max(4, width - 1);

		if (this.#scrollThreadId !== active.id || this.#pendingScrollSync) {
			this.#scrollThreadId = active.id;
			this.#pendingScrollSync = false;
			if (active.follow) {
				this.#scrollView.scrollToEnd();
			} else {
				const targetOffset = Math.max(0, active.scrollOffset);
				this.#scrollView.scrollTo(targetOffset, { disableFollow: true });
				if (targetOffset > 0 && this.#scrollView.scrollTop !== targetOffset) {
					const expectedId = active.id;
					queueMicrotask(() => {
						if (this.#scrollThreadId !== expectedId) return;
						if (this.#scrollView.scrollTop !== targetOffset) {
							this.#scrollView.scrollTo(targetOffset, { disableFollow: true });
							this.#tui.requestRender?.();
						}
					});
				}
			}
		}

		const rawLines = this.#buildTranscriptLines(active, innerW, pt);
		return rawLines.map((line) => {
			if (!line) return "";
			const safe = truncateToWidth(line, innerW, "…").replaceAll("\x1b[0m", `${SAFE_RESET}\x1b[49m`);
			return safe;
		});
	}

	#handleTranscriptMouse(event: TuiMouseEvent): TuiMouseEventResult | undefined {
		// Leave press/drag/release/wheel/multi-click unhandled so TuiAltScreen's native ScrollView
		// selection (pane-bounded drag, word/line selection, auto-scroll) and wheel routing work.
		if (event.type !== "click" || event.button !== "left" || (event.clickCount ?? 1) !== 1) {
			return undefined;
		}
		const hit = this.#detailsHeaderRows.get(event.y);
		if (hit) {
			const cur = this.#expandedDetails.get(hit.key) ?? hit.defaultOpen;
			this.#expandedDetails.set(hit.key, !cur);
			this.#mdCache.delete(hit.cacheKey);
			this.#callbacks.onFocus?.();
			return { handled: true, render: true };
		}
		return undefined;
	}

	#handleHeaderMouse(event: TuiMouseEvent): TuiMouseEventResult | undefined {
		if (event.type === "wheel" && event.wheelDelta) {
			this.#scrollBy(event.wheelDelta);
			return { handled: true, render: true };
		}
		if (event.type !== "click" || event.button !== "left" || (event.clickCount ?? 1) !== 1) {
			return undefined;
		}
		if (event.y === this.#tabRowIndex) {
			for (const target of this.#tabHitTargets) {
				if (event.x >= target.startCol && event.x < target.endCol) {
					this.#dispatchTabAction(target.action);
					this.#callbacks.onFocus?.();
					return { handled: true, render: true };
				}
			}
			this.#callbacks.onFocus?.();
			return { handled: true };
		}
		if (event.y === 1) {
			this.#callbacks.onFocus?.();
			this.#callbacks.onPickModel?.();
			return { handled: true, render: true };
		}
		this.#callbacks.onFocus?.();
		return { handled: true };
	}

	#dispatchTabAction(action: TabHitAction): void {
		if (action.type === "select") {
			this.#callbacks.onSelectThread?.(action.index);
		} else if (action.type === "zoom") {
			this.#callbacks.onToggleFullscreen?.();
		} else if (action.type === "promote") {
			this.#callbacks.onPromoteThread?.();
		} else if (action.type === "new") {
			this.#callbacks.onNewThread?.();
		} else if (action.type === "close") {
			this.#callbacks.onCloseThread?.();
		}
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
		if (this.#inLayoutTree) {
			return undefined;
		}
		if (event.type === "wheel" && event.wheelDelta) {
			this.#scrollBy(event.wheelDelta);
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
					this.#dispatchTabAction(target.action);
					return { handled: true, focus: true, render: true };
				}
			}
			return { handled: true, focus: true };
		}

		if (event.y === 1) {
			this.#callbacks.onFocus?.();
			this.#callbacks.onPickModel?.();
			return { handled: true, render: true };
		}

		const bodyTop = this.#lastTopRowsCount;
		if (event.y >= bodyTop && event.y < bodyTop + this.#lastBodyBudget) {
			const active = this.#activeThread();
			const transcriptRow = active.scrollOffset + (event.y - bodyTop);
			const hit = this.#detailsHeaderRows.get(transcriptRow);
			if (hit) {
				const cur = this.#expandedDetails.get(hit.key) ?? hit.defaultOpen;
				this.#expandedDetails.set(hit.key, !cur);
				this.#mdCache.delete(hit.cacheKey);
				return { handled: true, focus: true, render: true };
			}
		}

		return { handled: true, focus: true };
	}

	handleInput(data: string): void {
		if (isKeyRelease(data)) return;

		const active = this.#activeThread();
		active.history ??= [];
		active.historyIndex ??= -1;
		active.savedDraft ??= "";
		active.queuedPrompts ??= [];

		if (matchesKey(data, this.#fullscreenKey as Parameters<typeof matchesKey>[1])) {
			this.#callbacks.onToggleFullscreen?.();
			return;
		}

		if (matchesKey(data, "escape")) {
			if (active.busy) {
				this.#callbacks.onAbort();
			} else if (this.#state.fullscreen) {
				this.#callbacks.onToggleFullscreen?.();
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
				active.historyIndex = -1;
				active.savedDraft = "";
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "ctrl+x")) {
			if (this.#tui.hasActiveSelection?.()) {
				void this.#tui.copyActiveSelectionToClipboard?.();
				return;
			}
			for (let i = active.messages.length - 1; i >= 0; i--) {
				const msg = active.messages[i];
				if (msg?.role === "assistant" && msg.text.trim()) {
					const text = msg.text.trim();
					if (this.#callbacks.onCopyText) {
						this.#callbacks.onCopyText(text);
					} else {
						void this.#tui.copyTextToClipboard?.(text);
					}
					return;
				}
			}
			return;
		}

		if (matchesKey(data, "ctrl+p")) {
			this.#callbacks.onPickModel?.();
			return;
		}

		if (matchesKey(data, "ctrl+s")) {
			this.#callbacks.onPromoteThread?.();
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

		if (matchesKey(data, "shift+enter") || matchesKey(data, "ctrl+j")) {
			const next = editInputAtCursor(active.input, active.cursor, { type: "insert", text: "\n" });
			active.input = next.input;
			active.cursor = next.cursor;
			this.#tui.requestRender();
			return;
		}

		if (matchesKey(data, "enter") || matchesKey(data, "return")) {
			const trimmed = active.input.trim();
			if (!trimmed) return;
			if (active.history.at(-1) !== trimmed) {
				active.history.push(trimmed);
				if (active.history.length > MAX_HISTORY_ENTRIES) {
					active.history.splice(0, active.history.length - MAX_HISTORY_ENTRIES);
				}
			}
			active.historyIndex = -1;
			active.savedDraft = "";
			active.input = "";
			active.cursor = 0;
			active.follow = true;
			if (this.#fullHeight) {
				this.#scrollView.scrollToEnd();
			}
			this.#callbacks.onSubmit(trimmed);
			return;
		}

		if (matchesKey(data, "pageUp") || matchesKey(data, "ctrl+u")) {
			this.#scrollBy(-6);
			this.#tui.requestRender();
			return;
		}

		if (matchesKey(data, "pageDown") || matchesKey(data, "ctrl+d")) {
			this.#scrollBy(6);
			this.#tui.requestRender();
			return;
		}

		if (matchesKey(data, "up")) {
			const onFirstLine = !active.input.slice(0, active.cursor).includes("\n");
			if (active.history.length > 0 && (active.historyIndex >= 0 || onFirstLine)) {
				if (active.historyIndex < 0) {
					active.savedDraft = active.input;
					active.historyIndex = active.history.length - 1;
				} else {
					active.historyIndex = Math.max(0, active.historyIndex - 1);
				}
				const entry = active.history[active.historyIndex] ?? "";
				active.input = entry;
				active.cursor = entry.length;
				this.#tui.requestRender();
				return;
			}
			if (active.input.includes("\n")) {
				const nextCursor = moveCursorVertical(active.input, active.cursor, -1);
				if (nextCursor !== active.cursor) {
					active.cursor = nextCursor;
					this.#tui.requestRender();
				}
				return;
			}
			if (active.input.length === 0) {
				this.#scrollBy(-1);
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "down")) {
			const onLastLine = !active.input.slice(active.cursor).includes("\n");
			if (active.historyIndex >= 0 && onLastLine) {
				if (active.historyIndex >= active.history.length - 1) {
					active.historyIndex = -1;
					active.input = active.savedDraft;
					active.savedDraft = "";
				} else {
					active.historyIndex += 1;
					active.input = active.history[active.historyIndex] ?? "";
				}
				active.cursor = active.input.length;
				this.#tui.requestRender();
				return;
			}
			if (active.input.includes("\n")) {
				const nextCursor = moveCursorVertical(active.input, active.cursor, 1);
				if (nextCursor !== active.cursor) {
					active.cursor = nextCursor;
					this.#tui.requestRender();
				}
				return;
			}
			if (active.input.length === 0) {
				this.#scrollBy(1);
				this.#tui.requestRender();
			}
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

		const insertable = extractInsertableText(data);
		if (insertable) {
			const next = editInputAtCursor(active.input, active.cursor, { type: "insert", text: insertable });
			active.input = next.input;
			active.cursor = next.cursor;
			this.#tui.requestRender();
		}
	}

	#detailsKey(threadId: number, blockKey: string): string {
		return `${threadId}:${blockKey}`;
	}

	#getMarkdownComponent(threadId: number, cacheKey: object, rawText: string, pt: PanelTheme): Markdown {
		const cached = this.#mdCache.get(cacheKey);
		if (cached && cached.themeSig === pt.signature && cached.text === rawText) {
			return cached.md;
		}
		const mdTheme = pt.buildMarkdownTheme();
		const md = new Markdown(
			rawText.trim(),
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
		this.#mdCache.set(cacheKey, { themeSig: pt.signature, text: rawText, md });
		return md;
	}

	#buildTabLine(active: BtwThreadState, innerW: number, pt: PanelTheme): string {
		this.#tabHitTargets = [];
		const threads = this.#state.threads;
		const activeIdx = this.#state.activeThreadIndex;

		const zoomLabel = innerW >= 22 ? (this.#state.fullscreen ? "[100%]" : "[⤢]") : "";
		const promoteLabel = innerW >= 26 ? "[↗]" : "";
		const newLabel = "[+]";
		const closeLabel = "[×]";
		const rightItems: Array<{ label: string; role: PanelColorRole; action: TabHitAction }> = [];
		if (zoomLabel) {
			rightItems.push({
				label: zoomLabel,
				role: this.#state.fullscreen ? "active" : "faint",
				action: { type: "zoom" },
			});
		}
		if (promoteLabel) {
			rightItems.push({ label: promoteLabel, role: "muted", action: { type: "promote" } });
		}
		rightItems.push({ label: newLabel, role: "muted", action: { type: "new" } });
		rightItems.push({ label: closeLabel, role: "faint", action: { type: "close" } });
		const controlsPlain = rightItems.map((item) => item.label).join(" ");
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
		const qCount = active.queuedPrompts?.length ?? 0;
		const busyRaw = active.busy ? (qCount > 0 ? `thinking… (+${qCount})` : "thinking…") : "";
		const busyW = busyRaw ? visibleWidth(busyRaw) : 0;
		const showBusy = Boolean(busyRaw && innerW - leftW - controlsWidth >= busyW + 2);
		const busyReserve = showBusy ? busyW + 1 : 0;
		const gap = Math.max(1, innerW - leftW - busyReserve - controlsWidth);
		let controlCol = LEFT_GUTTER_COLS + leftW + gap + busyReserve;
		const rightParts: string[] = [];

		for (const item of rightItems) {
			const itemW = visibleWidth(item.label);
			this.#tabHitTargets.push({
				startCol: controlCol,
				endCol: controlCol + itemW,
				action: item.action,
			});
			rightParts.push(pt.fg(item.role, item.label));
			controlCol += itemW + 1;
		}

		const middle = showBusy ? `${pt.fg("active", busyRaw)} ` : "";
		return `${leftStr}${" ".repeat(gap)}${middle}${rightParts.join(" ")}`;
	}

	#buildTopRows(active: BtwThreadState, innerW: number, pt: PanelTheme): string[] {
		const rule = pt.fg("border", "─".repeat(innerW));
		const tabLine = this.#buildTabLine(active, innerW, pt);
		const effectiveModelLabel = this.#state.resolveThreadModelLabel?.(active) ?? this.#state.modelLabel;
		const modelLine = effectiveModelLabel ? pt.fg("faint", effectiveModelLabel) : pt.fg("faint", "agy default");

		this.#tabRowIndex = 0;
		return [tabLine, modelLine, rule];
	}

	#buildBottomRows(active: BtwThreadState, innerW: number, pt: PanelTheme, isFocused: boolean): string[] {
		const rule = pt.fg("border", "─".repeat(innerW));
		const qCount = active.queuedPrompts?.length ?? 0;
		const inputPrompt = pt.fg(isFocused ? "active" : "muted", "› ");
		const cursorChar = isFocused ? "\x1b[7m \x1b[27m" : "";
		const inputLines: string[] = [];
		const maxInputLines = this.#state.fullscreen ? 10 : 6;

		if (active.input.length === 0) {
			const placeholder = active.busy
				? qCount > 0
					? `queue next (${qCount} queued)…`
					: "type to queue next…"
				: "ask /btw question…";
			inputLines.push(`${inputPrompt}${cursorChar}${pt.fg("faint", placeholder)}`);
		} else {
			const wrappedInput = wrapBtwInput(
				active.input,
				active.cursor,
				Math.max(6, innerW - 2),
				isFocused,
				maxInputLines,
			);
			wrappedInput.forEach((line, idx) => {
				const lead = idx === 0 ? inputPrompt : "  ";
				inputLines.push(`${lead}${pt.fg("text", line)}`);
			});
		}

		return [rule, ...inputLines];
	}

	#renderToolStepLines(step: BtwToolStep, innerW: number, pt: PanelTheme): string[] {
		const isActive = step.state === "ACTIVE";
		const marker = step.isError ? pt.fg("error", "×") : pt.fg(isActive ? "active" : "muted", "·");
		const spaceIdx = step.summary.indexOf(" ");
		const verb = spaceIdx > 0 ? step.summary.slice(0, spaceIdx) : step.summary;
		const target = spaceIdx > 0 ? step.summary.slice(spaceIdx + 1) : "";
		const durationSuffix =
			!isActive && !step.isError && step.durationSeconds !== undefined && step.durationSeconds >= 1
				? ` ${pt.fg("faint", `${step.durationSeconds.toFixed(1)}s`)}`
				: "";
		const tail = isActive
			? ` ${pt.fg("faint", "…")}`
			: step.isError
				? ` ${pt.fg("error", "failed")}`
				: durationSuffix;
		const body = step.isError
			? pt.fg("error", step.summary)
			: target
				? `${pt.fg(isActive ? "active" : "muted", verb)} ${pt.fg(isActive ? "text" : "muted", target)}`
				: pt.fg(isActive ? "active" : "muted", verb);
		const wrapped = wrapTextWithAnsi(`${body}${tail}`, Math.max(8, innerW - 2));
		const lines = wrapped.map((chunk, idx) => `${idx === 0 ? `${marker} ` : "  "}${chunk}`);
		if (step.isError && step.detail) {
			for (const chunk of wrapTextWithAnsi(step.detail, Math.max(8, innerW - 2))) {
				lines.push(`  ${pt.fg("error", chunk)}`);
			}
		}
		return lines;
	}

	#renderMarkdownSegment(
		threadId: number,
		cacheKey: object,
		rawText: string,
		innerW: number,
		pt: PanelTheme,
		out: string[],
	): void {
		const md = this.#getMarkdownComponent(threadId, cacheKey, rawText, pt);
		const mdLines = md.render(innerW);
		const startRow = out.length;
		const headerRanges = locateDetailsHeaderRanges(mdLines, rawText);
		for (const range of headerRanges) {
			const scopedKey = this.#detailsKey(threadId, range.block.key);
			for (let lineIdx = range.startLine; lineIdx <= range.endLine; lineIdx++) {
				this.#detailsHeaderRows.set(startRow + lineIdx, {
					key: scopedKey,
					defaultOpen: range.block.defaultOpen,
					cacheKey,
				});
			}
		}
		for (const line of mdLines) {
			out.push(line);
		}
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
			];
		}

		const out: string[] = [];
		const lastMsg = active.messages.at(-1);
		for (const msg of active.messages) {
			if (msg.role === "assistant") {
				if (msg.blocks && msg.blocks.length > 0) {
					let prevType: "tool" | "text" | null = null;
					for (const block of msg.blocks) {
						if (block.type === "tool") {
							if (prevType === "text") out.push("");
							out.push(...this.#renderToolStepLines(block.step, innerW, pt));
							prevType = "tool";
						} else if (block.text.trim()) {
							if (prevType !== null) out.push("");
							this.#renderMarkdownSegment(active.id, block, block.text, innerW, pt, out);
							prevType = "text";
						}
					}
					const lastBlock = msg.blocks.at(-1);
					if (active.busy && msg === lastMsg && lastBlock?.type === "tool" && lastBlock.step.state === "DONE") {
						out.push(pt.fg("faint", "thinking…"));
					} else if (prevType === null && active.busy && msg === lastMsg) {
						out.push(pt.fg("muted", "thinking…"));
					}
					out.push("");
				} else if (msg.text.trim()) {
					this.#renderMarkdownSegment(active.id, msg, msg.text, innerW, pt, out);
					out.push("");
				} else if (active.busy && msg === lastMsg) {
					out.push(pt.fg("muted", "thinking…"));
					out.push("");
				}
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
			const hasStreamingAssistant = active.messages.at(-1)?.role === "assistant";
			if (!hasStreamingAssistant) {
				out.push(pt.fg("muted", "thinking…"));
			}
		}
		return out;
	}

	render(width: number): string[] {
		this.#pruneExpandedDetails();
		const active = this.#activeThread();
		const totalHeight = this.#visibleHeight();
		const pt = createPanelTheme(this.#getTheme());
		const innerW = Math.max(4, width - 3);
		const isFocused = this.#isFocused();
		const borderRole: PanelColorRole = isFocused ? "focusBorder" : "border";

		const topRows = this.#buildTopRows(active, innerW, pt);
		const bottomRows = this.#buildBottomRows(active, innerW, pt, isFocused);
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
