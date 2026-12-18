import { relative } from "node:path";
import { truncateToWidth, visibleWidth, wrapTextWithAnsi } from "@earendil-works/pi-tui";
import { type PanelColorRole, type PanelTheme, resolveAgentRole } from "./palette.ts";
import type { OverviewUsedCategory, OverviewUsedItem } from "./store.ts";

export const USED_CATEGORIES = ["files", "memory", "learnings", "skills", "shell", "web", "agents"] as const;

export interface UsedFlatEntry {
	kind: "header" | "item";
	reader?: string;
	text: string;
	pastePath?: string;
	summary?: string;
}

export function shortUsedName(kind: string, item: OverviewUsedItem | null | undefined): string {
	const raw = String(item?.short || item?.name || "");
	if (kind === "memory") return raw.replace(/\.md$/i, "");
	if (kind === "web" && item?.source !== "search") {
		try {
			return new URL(String(item?.name || raw)).host || raw;
		} catch {
			return raw;
		}
	}
	return raw;
}

export function buildUsedEntries(
	category: string,
	detail: OverviewUsedCategory | null | undefined,
	cwd: string,
): UsedFlatEntry[] {
	const items = Array.isArray(detail?.items) ? detail.items : [];
	const groups = new Map<string, OverviewUsedItem[]>();
	for (const item of items) {
		const reader = String(item?.reader || "main");
		let list = groups.get(reader);
		if (!list) {
			list = [];
			groups.set(reader, list);
		}
		list.push(item);
	}

	// Put Main first, then agents in insertion order
	const orderedReaders = [...groups.keys()].sort((a, b) => (a === "main" ? -1 : b === "main" ? 1 : 0));
	const entries: UsedFlatEntry[] = [];

	for (const reader of orderedReaders) {
		const list = groups.get(reader) ?? [];
		const totalUses = list.reduce((sum, it) => sum + (Number(it?.count) || 1), 0);
		entries.push({
			kind: "header",
			reader,
			text: reader === "main" ? `Main (${totalUses})` : `@${reader} (${totalUses})`,
		});

		for (const item of list) {
			const name = shortUsedName(category, item);
			const cnt = Number(item?.count) || 1;
			const repeat = cnt > 1 ? ` ×${cnt}` : "";
			const src = item?.source ? ` [${item.source}]` : "";
			const abs =
				typeof item?.filePath === "string" && item.filePath
					? item.filePath
					: typeof item?.name === "string" && item.name.startsWith("/")
						? item.name
						: "";
			let pastePath: string | undefined;
			if (abs) {
				const rel = cwd ? relative(cwd, abs) : abs;
				pastePath = rel && !rel.startsWith("..") ? rel : abs;
			} else if (category === "files" && item?.name) {
				pastePath = String(item.name);
			}
			const summary =
				typeof item?.summary === "string" && item.summary.trim()
					? item.summary.trim().replace(/\s+/g, " ")
					: undefined;
			entries.push({
				kind: "item",
				reader,
				text: `${name}${repeat}${src}`,
				pastePath,
				summary,
			});
		}
	}

	return entries;
}

function frameModalBox(
	title: string,
	bodyLines: string[],
	footerHint: string,
	innerWidth: number,
	maxHeight: number,
	pt: PanelTheme,
): string[] {
	const boxW = Math.max(20, innerWidth - 2);
	const contentW = Math.max(10, boxW - 4);
	const maxBody = Math.max(2, maxHeight - 3);

	const border = (ch: string) => pt.fg("border", ch);

	const wrapBoxLine = (styledText: string): string => {
		const trunc = truncateToWidth(styledText, contentW, "");
		const pad = Math.max(0, contentW - visibleWidth(trunc));
		return pt.paintSurface("modal", `${border("│")} ${trunc}${" ".repeat(pad)} ${border("│")}`);
	};

	const safeTitle = truncateToWidth(title, Math.max(4, boxW - 4), "…").replaceAll("\x1b[0m", "");
	const titlePad = Math.max(0, boxW - 4 - visibleWidth(safeTitle));
	const top = pt.paintSurface(
		"modal",
		`${border("╭─ ")}${pt.fg("label", safeTitle, { bold: true })}${border(`${"─".repeat(titlePad)}╮`)}`,
	);
	const bottom = pt.paintSurface("modal", border(`╰${"─".repeat(Math.max(1, boxW - 2))}╯`));
	const hintLine = wrapBoxLine(pt.fg("faint", footerHint));

	const visibleBody = bodyLines.slice(0, maxBody).map(wrapBoxLine);
	return [top, ...visibleBody, hintLine, bottom];
}

export function renderTopicsModal(
	topics: string[],
	scroll: number,
	innerWidth: number,
	maxHeight: number,
	pt: PanelTheme,
): { lines: string[]; maxScroll: number } {
	const boxW = Math.max(20, innerWidth - 2);
	const contentW = Math.max(10, boxW - 4);
	const allRows: string[] = [];

	if (topics.length === 0) {
		allRows.push(pt.fg("faint", "No topics recorded yet."));
	} else {
		topics.forEach((topic, idx) => {
			const num = `${idx + 1}. `;
			const wrapped = wrapTextWithAnsi(topic, Math.max(8, contentW - num.length));
			wrapped.forEach((part, lineIdx) => {
				const prefix = lineIdx === 0 ? pt.fg("label", num) : " ".repeat(num.length);
				const role: PanelColorRole = idx === 0 ? "text" : "muted";
				allRows.push(`${prefix}${pt.fg(role, part)}`);
			});
		});
	}

	const maxBody = Math.max(3, maxHeight - 4);
	const maxScroll = Math.max(0, allRows.length - maxBody);
	const start = Math.min(Math.max(0, scroll), maxScroll);
	const slice = allRows.slice(start, start + maxBody);
	const hint =
		maxScroll > 0 ? `j/k scroll (${start + 1}-${start + slice.length}/${allRows.length}) · Esc close` : "Esc close";

	return {
		lines: frameModalBox(`Topics (${topics.length})`, slice, hint, innerWidth, maxHeight, pt),
		maxScroll,
	};
}

export function renderUsedModal(
	category: string,
	detail: OverviewUsedCategory | null | undefined,
	cwd: string,
	selected: number,
	scroll: number,
	innerWidth: number,
	maxHeight: number,
	pt: PanelTheme,
): { lines: string[]; entries: UsedFlatEntry[]; selectedIndex: number; scroll: number } {
	const entries = buildUsedEntries(category, detail, cwd);
	const boxW = Math.max(20, innerWidth - 2);
	const contentW = Math.max(10, boxW - 4);

	const selectableIndices = entries.map((e, idx) => (e.kind === "item" ? idx : -1)).filter((idx) => idx >= 0);

	const clampedSel =
		selectableIndices.length === 0
			? -1
			: (selectableIndices[Math.min(Math.max(0, selected), selectableIndices.length - 1)] ??
				selectableIndices[0] ??
				-1);

	const rowLines: string[] = [];
	const entryToLine: number[] = [];

	entries.forEach((entry, idx) => {
		entryToLine.push(rowLines.length);
		if (entry.kind === "header") {
			const hdrRole: PanelColorRole = entry.reader === "main" ? "label" : resolveAgentRole(entry.reader);
			rowLines.push(pt.fg(hdrRole, entry.text, { bold: true }));
			return;
		}
		const isSel = idx === clampedSel;
		const marker = isSel ? pt.fg("active", "▸ ", { bold: true }) : "  ";
		const textRole: PanelColorRole = isSel ? "active" : "text";
		const wrappedEntry = wrapTextWithAnsi(entry.text, Math.max(8, contentW - 2));
		wrappedEntry.forEach((chunk, lineIdx) => {
			const lead = lineIdx === 0 ? marker : "  ";
			const rawLine = `${lead}${pt.fg(textRole, chunk, { bold: isSel })}`;
			if (isSel && pt.hasSelectedBg()) {
				const pad = Math.max(0, contentW - visibleWidth(rawLine));
				rowLines.push(pt.bgSelected(`${rawLine}${" ".repeat(pad)}`));
			} else {
				rowLines.push(rawLine);
			}
		});
		if (isSel && entry.summary) {
			const wrapped = wrapTextWithAnsi(entry.summary, Math.max(8, contentW - 4));
			for (const wline of wrapped.slice(0, 4)) {
				rowLines.push(`    ${pt.fg("faint", wline)}`);
			}
		}
	});

	if (rowLines.length === 0) {
		rowLines.push(pt.fg("faint", `No ${category} recorded this turn.`));
	}

	const maxBody = Math.max(4, maxHeight - 4);
	const maxScroll = Math.max(0, rowLines.length - maxBody);
	let nextScroll = Math.min(Math.max(0, scroll), maxScroll);
	if (clampedSel >= 0) {
		const selLine = entryToLine[clampedSel] ?? 0;
		if (selLine < nextScroll) nextScroll = selLine;
		else if (selLine >= nextScroll + maxBody) nextScroll = Math.min(maxScroll, selLine - maxBody + 1);
	}

	const slice = rowLines.slice(nextScroll, nextScroll + maxBody);
	const selEntry = clampedSel >= 0 ? entries[clampedSel] : undefined;
	const hint = selEntry?.pastePath ? "j/k pick · @ paste path · Esc close" : "j/k pick · Esc close";

	const total = Number(detail?.main ?? 0) + Number(detail?.agents ?? 0);
	return {
		lines: frameModalBox(`Used: ${category} (${total})`, slice, hint, innerWidth, maxHeight, pt),
		entries,
		selectedIndex: clampedSel,
		scroll: nextScroll,
	};
}
