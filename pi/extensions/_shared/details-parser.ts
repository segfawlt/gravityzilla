export interface DetailsBlock {
	key: string;
	index: number;
	startOffset: number;
	endOffset: number;
	summary: string;
	body: string;
	defaultOpen: boolean;
	unclosed: boolean;
}

export interface TransformDetailsOptions {
	isExpanded: (block: DetailsBlock) => boolean;
	isStreaming?: boolean;
	hint?: string;
}

const ESC = "\x1b";
const BEL = "\x07";
const ANSI_STRIP_RE = new RegExp(`${ESC}(?:\\][^${BEL}${ESC}]*(?:${BEL}|${ESC}\\\\)|\\[[0-9;?]*[ -/]*[@-~])`, "g");

export function stripTerminalAnsi(text: string): string {
	return text.replace(ANSI_STRIP_RE, "");
}

export function fnv1aHash(input: string): string {
	let hash = 0x811c9dc5;
	for (let i = 0; i < input.length; i++) {
		hash ^= input.charCodeAt(i);
		hash = Math.imul(hash, 0x01000193);
	}
	return (hash >>> 0).toString(16).padStart(8, "0");
}

function cleanSummary(raw: string): string {
	const cleaned = raw
		.replace(/<[^>]+>/g, "")
		.replace(/\s+/g, " ")
		.trim();
	return cleaned || "Details";
}

function parseDetailsInner(inner: string): { summary: string; body: string } {
	const summaryMatch = /^\s*<summary\b[^>]*>([\s\S]*?)<\/summary>/i.exec(inner);
	if (summaryMatch) {
		const summary = cleanSummary(summaryMatch[1] ?? "");
		const body = inner
			.slice(summaryMatch[0].length)
			.replace(/^\r?\n/, "")
			.trimEnd();
		return { summary, body };
	}
	const partialSummary = /^\s*<summary\b[^>]*>([^\r\n<]*)$/i.exec(inner);
	if (partialSummary) {
		return { summary: cleanSummary(partialSummary[1] ?? ""), body: "" };
	}
	return { summary: "Details", body: inner.trim() };
}

function hasOpenAttribute(openTag: string): boolean {
	return /\sopen(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+))?(?=[\s>])/i.test(openTag);
}

interface LineSpan {
	text: string;
	start: number;
	end: number;
}

function splitLineSpansFrom(source: string, startOffset: number): LineSpan[] {
	const spans: LineSpan[] = [];
	let pos = startOffset;
	const len = source.length;
	while (pos <= len) {
		const nl = source.indexOf("\n", pos);
		if (nl === -1) {
			const end = len > pos && source.charCodeAt(len - 1) === 13 ? len - 1 : len;
			spans.push({ text: source.slice(pos, end), start: pos, end: len });
			break;
		}
		const end = nl > pos && source.charCodeAt(nl - 1) === 13 ? nl - 1 : nl;
		spans.push({ text: source.slice(pos, end), start: pos, end: nl });
		pos = nl + 1;
	}
	return spans;
}

/**
 * Zero-allocation CommonMark closing fence check: up to 3 spaces, at least `fenceLen`
 * repetitions of `fenceCode`, and optional trailing horizontal whitespace only.
 */
function isClosingFenceLine(line: string, fenceCode: number, fenceLen: number): boolean {
	const len = line.length;
	let i = 0;
	while (i < len && i < 3 && line.charCodeAt(i) === 32) {
		i++;
	}
	let count = 0;
	while (i < len && line.charCodeAt(i) === fenceCode) {
		count++;
		i++;
	}
	if (count < fenceLen) return false;
	while (i < len) {
		const ch = line.charCodeAt(i);
		if (ch !== 32 && ch !== 9 && ch !== 13) return false;
		i++;
	}
	return true;
}

const FENCE_OPEN_RE = /^ {0,3}(`{3,}|~{3,})/;
const DETAILS_OPEN_LINE_RE = /^ {0,3}(<details(?:\s[^>]*)?>)/i;
const DETAILS_TAG_RE = /<(\/?)details(?:\s[^>]*)?>/gi;

interface CachedParseEntry {
	prefixEnd: number;
	prefixSlice: string;
	closedBlocks: readonly DetailsBlock[];
}

const CLOSED_PREFIX_CACHE_MAX = 16;
const closedPrefixCache: CachedParseEntry[] = [];

function findCachedClosedPrefix(markdown: string): CachedParseEntry | null {
	for (let i = closedPrefixCache.length - 1; i >= 0; i--) {
		const entry = closedPrefixCache[i];
		if (entry && markdown.length >= entry.prefixEnd && markdown.startsWith(entry.prefixSlice)) {
			return entry;
		}
	}
	return null;
}

function storeCachedClosedPrefix(markdown: string, prefixEnd: number, closedBlocks: readonly DetailsBlock[]): void {
	if (prefixEnd <= 0 || closedBlocks.length === 0) return;
	const prefixSlice = markdown.slice(0, prefixEnd);
	const existingIdx = closedPrefixCache.findIndex((e) => e.prefixEnd === prefixEnd && e.prefixSlice === prefixSlice);
	if (existingIdx >= 0) {
		closedPrefixCache.splice(existingIdx, 1);
	} else if (closedPrefixCache.length >= CLOSED_PREFIX_CACHE_MAX) {
		closedPrefixCache.shift();
	}
	closedPrefixCache.push({
		prefixEnd,
		prefixSlice,
		closedBlocks: closedBlocks.slice(),
	});
}

/**
 * Parse top-level `<details>...</details>` blocks in Markdown while skipping fenced code blocks.
 * When `allowUnclosed` is true (streaming), an unclosed `<details>` running to EOF is included.
 */
interface ClosedDetailsCandidate {
	startLine: number;
	endLine: number;
	startOffset: number;
	innerStart: number;
	closeTagStart: number;
	endOffset: number;
	defaultOpen: boolean;
}

interface OpenDetailsFrame {
	startLine: number;
	canBeBlock: boolean;
	startOffset: number;
	innerStart: number;
	defaultOpen: boolean;
	candidates: ClosedDetailsCandidate[];
}

/**
 * Replace CommonMark inline backtick code spans on a single line with equal-length spaces so
 * literal `<details>` / `</details>` mentions inside backticks never perturb tag offsets.
 */
function maskInlineCodeSpans(line: string): string {
	if (!line.includes("`")) return line;
	const len = line.length;
	let out = "";
	let pos = 0;
	let i = 0;
	while (i < len) {
		if (line.charCodeAt(i) !== 96) {
			i++;
			continue;
		}
		const openStart = i;
		while (i < len && line.charCodeAt(i) === 96) {
			i++;
		}
		const runLen = i - openStart;
		let j = i;
		let closeStart = -1;
		while (j < len) {
			const next = line.indexOf("`", j);
			if (next < 0) break;
			let k = next;
			while (k < len && line.charCodeAt(k) === 96) {
				k++;
			}
			if (k - next === runLen) {
				closeStart = next;
				break;
			}
			j = k;
		}
		if (closeStart >= 0) {
			const spanEnd = closeStart + runLen;
			out += line.slice(pos, openStart);
			out += " ".repeat(spanEnd - openStart);
			pos = spanEnd;
			i = spanEnd;
		}
	}
	if (pos === 0) return line;
	return out + line.slice(pos);
}

export function parseDetailsBlocks(markdown: string, opts?: { allowUnclosed?: boolean }): DetailsBlock[] {
	if (!markdown || !/<details\b/i.test(markdown)) return [];

	const allowUnclosed = Boolean(opts?.allowUnclosed);
	const cached = findCachedClosedPrefix(markdown);
	const blocks: DetailsBlock[] = cached ? cached.closedBlocks.slice() : [];
	const startOffsetPos = cached ? cached.prefixEnd : 0;
	const lines = splitLineSpansFrom(markdown, startOffsetPos);

	let fenceCode = 0;
	let fenceLen = 0;
	let lastTopClosedResumeOffset = cached ? cached.prefixEnd : 0;
	let topClosedCount = blocks.length;
	const stack: OpenDetailsFrame[] = [];

	const pushClosedBlock = (
		startOffset: number,
		innerStart: number,
		closeTagStart: number,
		endOffset: number,
		defaultOpen: boolean,
	): void => {
		const inner = markdown.slice(innerStart, closeTagStart);
		const { summary, body } = parseDetailsInner(inner);
		const blockIndex = blocks.length;
		const key = fnv1aHash(`${startOffset}\0${blockIndex}\0${summary}`);
		blocks.push({
			key,
			index: blockIndex,
			startOffset,
			endOffset,
			summary,
			body,
			defaultOpen,
			unclosed: false,
		});
	};

	for (let lineIdx = 0; lineIdx < lines.length; lineIdx++) {
		const line = lines[lineIdx];
		if (!line) continue;
		const trimmedLine = line.text;

		if (fenceCode !== 0) {
			if (isClosingFenceLine(trimmedLine, fenceCode, fenceLen)) {
				fenceCode = 0;
				fenceLen = 0;
			}
			continue;
		}

		const fenceMatch = FENCE_OPEN_RE.exec(trimmedLine);
		const fenceMarker = fenceMatch?.[1];
		if (fenceMatch && fenceMarker) {
			const markerCode = fenceMarker.charCodeAt(0);
			// Backtick info strings cannot contain backticks in CommonMark
			if (markerCode !== 96 || !trimmedLine.includes("`", fenceMatch[0].length)) {
				fenceCode = markerCode;
				fenceLen = fenceMarker.length;
				continue;
			}
		}

		if (!/details/i.test(trimmedLine)) {
			continue;
		}
		const scanLine = maskInlineCodeSpans(trimmedLine);

		const openMatch = DETAILS_OPEN_LINE_RE.exec(scanLine);
		const openTag = openMatch?.[1];
		if (stack.length === 0 && (!openMatch || !openTag)) {
			continue;
		}

		const leadTagIndex = openMatch && openTag ? openMatch[0].length - openTag.length : -1;
		DETAILS_TAG_RE.lastIndex = 0;
		while (true) {
			const tagMatch = DETAILS_TAG_RE.exec(scanLine);
			if (tagMatch === null) break;
			const isClose = tagMatch[1] === "/";
			if (!isClose) {
				const isLead = tagMatch.index === leadTagIndex && openMatch !== null && openTag !== undefined;
				if (stack.length === 0 && !isLead) {
					continue;
				}
				stack.push({
					startLine: lineIdx,
					canBeBlock: isLead,
					startOffset: line.start + tagMatch.index,
					innerStart: isLead ? line.start + openMatch[0].length : line.start + tagMatch.index + tagMatch[0].length,
					defaultOpen: hasOpenAttribute(tagMatch[0]),
					candidates: [],
				});
				continue;
			}

			const frame = stack.pop();
			if (!frame) continue;
			const closeTagStart = line.start + tagMatch.index;
			const endOffset = closeTagStart + tagMatch[0].length;

			if (stack.length === 0) {
				pushClosedBlock(frame.startOffset, frame.innerStart, closeTagStart, endOffset, frame.defaultOpen);
				// Only cache once a newline follows `</details>`; an EOF line may still be mid-inline-code while streaming.
				const nextLine = lines[lineIdx + 1];
				if (nextLine) {
					topClosedCount = blocks.length;
					lastTopClosedResumeOffset = nextLine.start;
				}
				break;
			}

			const parent = stack[stack.length - 1];
			if (!parent) continue;
			if (frame.canBeBlock) {
				parent.candidates.push({
					startLine: frame.startLine,
					endLine: lineIdx,
					startOffset: frame.startOffset,
					innerStart: frame.innerStart,
					closeTagStart,
					endOffset,
					defaultOpen: frame.defaultOpen,
				});
			} else if (frame.candidates.length > 0) {
				parent.candidates.push(...frame.candidates);
			}
		}
	}

	if (stack.length > 0) {
		const outer = stack[0];
		if (allowUnclosed && outer) {
			const inner = markdown.slice(outer.innerStart);
			const { summary, body } = parseDetailsInner(inner);
			const blockIndex = blocks.length;
			const key = fnv1aHash(`${outer.startOffset}\0${blockIndex}\0${summary}`);
			blocks.push({
				key,
				index: blockIndex,
				startOffset: outer.startOffset,
				endOffset: markdown.length,
				summary,
				body,
				defaultOpen: outer.defaultOpen,
				unclosed: true,
			});
		} else {
			let lastEmittedEndLine = -1;
			for (const frame of stack) {
				for (const cand of frame.candidates) {
					if (cand.startLine <= lastEmittedEndLine) continue;
					pushClosedBlock(cand.startOffset, cand.innerStart, cand.closeTagStart, cand.endOffset, cand.defaultOpen);
					lastEmittedEndLine = cand.endLine;
				}
			}
		}
	}

	if (topClosedCount > 0 && lastTopClosedResumeOffset > (cached?.prefixEnd ?? 0)) {
		storeCachedClosedPrefix(markdown, lastTopClosedResumeOffset, blocks.slice(0, topClosedCount));
	}

	return blocks;
}

function prefixBlockquoteLines(body: string): string {
	return body
		.split(/\r?\n/)
		.map((line) => (line.trim() === "" ? ">" : `> ${line}`))
		.join("\n");
}

function formatDetailsBlock(
	block: DetailsBlock,
	expanded: boolean,
	opts: { isStreaming: boolean; hint?: string | undefined },
): string {
	const icon = expanded ? "▾" : "▸";
	const note = block.unclosed && opts.isStreaming ? "streaming…" : opts.hint;
	const noteSuffix = note ? ` *(${note})*` : "";
	const header = `> ${icon} **${block.summary}**${noteSuffix}`;
	if (!expanded) return header;
	const trimmedBody = block.body.trim();
	if (!trimmedBody) return header;
	return `${header}\n>\n${prefixBlockquoteLines(trimmedBody)}`;
}

/**
 * Transform `<details>` blocks in Markdown into clean collapsible blockquote sections.
 */
export function transformDetailsMarkdown(
	markdown: string,
	opts: TransformDetailsOptions,
): { markdown: string; blocks: DetailsBlock[] } {
	const isStreaming = Boolean(opts.isStreaming);
	const blocks = parseDetailsBlocks(markdown, { allowUnclosed: isStreaming });
	if (blocks.length === 0) {
		return { markdown, blocks };
	}

	const parts: string[] = [];
	let outEndsNlCount = 0;
	let hasOut = false;
	let cursor = 0;

	const pushPart = (seg: string) => {
		if (!seg) return;
		parts.push(seg);
		hasOut = true;
		const len = seg.length;
		if (seg.charCodeAt(len - 1) === 10) {
			if (len >= 2 && seg.charCodeAt(len - 2) === 10) {
				outEndsNlCount = 2;
			} else if (outEndsNlCount >= 1 && len === 1) {
				outEndsNlCount = 2;
			} else {
				outEndsNlCount = 1;
			}
		} else {
			outEndsNlCount = 0;
		}
	};

	for (const block of blocks) {
		if (block.startOffset > cursor) {
			pushPart(markdown.slice(cursor, block.startOffset));
		}
		if (hasOut && outEndsNlCount < 2) {
			pushPart(outEndsNlCount === 1 ? "\n" : "\n\n");
		}

		const expanded = opts.isExpanded(block);
		pushPart(formatDetailsBlock(block, expanded, { isStreaming, hint: opts.hint }));
		cursor = block.endOffset;

		if (cursor < markdown.length) {
			const c0 = markdown.charCodeAt(cursor);
			const c1 = cursor + 1 < markdown.length ? markdown.charCodeAt(cursor + 1) : -1;
			if (!(c0 === 10 && c1 === 10)) {
				pushPart(c0 === 10 ? "\n" : "\n\n");
			}
		}
	}

	if (cursor < markdown.length) {
		pushPart(markdown.slice(cursor));
	}

	return { markdown: parts.join(""), blocks };
}

export interface RenderedDetailsHeader {
	block: DetailsBlock;
	startLine: number;
	endLine: number;
}

const HEADER_LINE_RE = /^\s*│\s*([▸▾])\s+(.+)$/;
const QUOTE_CONTINUATION_RE = /^\s*│\s+\S/;

function normalizeSummaryForMatch(summary: string): string {
	return summary
		.replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
		.replace(/(\*\*|__|~~|`)/g, "")
		.replace(/(^|[\s(])[*_](?=\S)|(?<=\S)[*_](?=[\s).,!?:;]|$)/g, "$1")
		.replace(/\s+/g, " ")
		.trim();
}

/**
 * Map rendered `Markdown` lines back to the summary header line ranges of each `<details>` block.
 * Clicking any line in `[startLine, endLine]` toggles that block without triggering on body clicks.
 */
export function locateDetailsHeaderRanges(renderedLines: readonly string[], rawText: string): RenderedDetailsHeader[] {
	let blocks = parseDetailsBlocks(rawText, { allowUnclosed: false });
	if (blocks.length === 0) {
		blocks = parseDetailsBlocks(rawText, { allowUnclosed: true });
	}
	if (blocks.length === 0) return [];

	const ranges: RenderedDetailsHeader[] = [];
	let blockCursor = 0;

	for (let lineIdx = 0; lineIdx < renderedLines.length && blockCursor < blocks.length; lineIdx++) {
		const plain = stripTerminalAnsi(renderedLines[lineIdx] ?? "").trimEnd();
		const match = HEADER_LINE_RE.exec(plain);
		if (!match) continue;

		const icon = match[1];
		const rest = match[2]?.trim() ?? "";
		const block = blocks[blockCursor];
		if (!icon || !block) continue;

		const normalizedSummary = normalizeSummaryForMatch(block.summary);
		const expectedStart = normalizedSummary.slice(0, Math.min(normalizedSummary.length, rest.length));
		if (expectedStart && !rest.startsWith(expectedStart)) {
			continue;
		}

		let endLine = lineIdx;
		while (endLine + 1 < renderedLines.length) {
			const nextPlain = stripTerminalAnsi(renderedLines[endLine + 1] ?? "").trimEnd();
			if (!QUOTE_CONTINUATION_RE.test(nextPlain)) break;
			if (HEADER_LINE_RE.test(nextPlain)) break;
			endLine++;
			if (icon === "▾" && endLine - lineIdx >= 3) break;
		}

		ranges.push({ block, startLine: lineIdx, endLine });
		blockCursor++;
		lineIdx = endLine;
	}

	return ranges;
}

export function findClickedDetailsBlock(
	renderedLines: readonly string[],
	rawText: string,
	clickedY: number,
): DetailsBlock | null {
	if (clickedY < 0 || clickedY >= renderedLines.length) return null;
	const ranges = locateDetailsHeaderRanges(renderedLines, rawText);
	for (const range of ranges) {
		if (clickedY >= range.startLine && clickedY <= range.endLine) {
			return range.block;
		}
	}
	return null;
}
