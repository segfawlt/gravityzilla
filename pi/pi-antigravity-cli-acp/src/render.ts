import { basename, extname } from "node:path";
import { diff as lineDiff } from "node:util";

import type { Theme, ThemeColor } from "@earendil-works/pi-coding-agent";

import type { ToolDetails, ToolMeta } from "./tool.ts";

type Paint = Pick<Theme, "fg" | "bold">;

const TITLE_MAX = 72;
const ERROR_PREVIEW_MAX = 100;
const NO_NEWLINE = "\\ No newline at end of file";

const VERBS: Record<string, readonly [done: string, active: string]> = {
	read: ["Analyzed", "Analyzing"],
	edit: ["Edited", "Editing"],
	delete: ["Deleted", "Deleting"],
	move: ["Moved", "Moving"],
	search: ["Searched", "Searching"],
	fetch: ["Fetched", "Fetching"],
	execute: ["Ran", "Running"],
	think: ["Thought", "Thinking"],
	switch_mode: ["Switched", "Switching"],
};

const FILE_KINDS = new Set(["read", "edit", "delete"]);

const BADGES: Record<string, readonly [glyph: string, color: ThemeColor]> = {
	".md": ["M↓", "accent"],
	".mdx": ["M↓", "accent"],
	".json": ["{}", "warning"],
	".jsonc": ["{}", "warning"],
	".ts": ["TS", "accent"],
	".tsx": ["TS", "accent"],
	".mts": ["TS", "accent"],
	".cts": ["TS", "accent"],
	".js": ["JS", "warning"],
	".jsx": ["JS", "warning"],
	".mjs": ["JS", "warning"],
	".cjs": ["JS", "warning"],
	".py": ["PY", "accent"],
	".sh": ["SH", "success"],
	".bash": ["SH", "success"],
	".zsh": ["SH", "success"],
	".css": ["#", "accent"],
	".scss": ["#", "accent"],
	".html": ["<>", "warning"],
	".rs": ["RS", "error"],
	".go": ["GO", "accent"],
	".yml": ["CFG", "muted"],
	".yaml": ["CFG", "muted"],
	".toml": ["CFG", "muted"],
};

function linesOf(text: string): string[] {
	if (text === "") return [];
	const lines = text.replace(/\n$/, "").split("\n");
	return text.endsWith("\n") ? lines : [...lines, NO_NEWLINE];
}

export function changedLines(oldText: string, newText: string) {
	const before = linesOf(oldText);
	const after = linesOf(newText);
	// util.diff marks a line only in the first text 1 and a line only in the second -1.
	// util.diff throws when both lists are empty, as for an empty file written empty.
	const steps = before.length === 0 && after.length === 0 ? [] : lineDiff(before, after);
	return {
		removed: steps.flatMap(([op, line]) => (op === 1 ? [line] : [])),
		added: steps.flatMap(([op, line]) => (op === -1 ? [line] : [])),
	};
}

function fileBadge(filePath: string, theme: Paint): string {
	const ext = extname(filePath).toLowerCase();
	const entry = Object.hasOwn(BADGES, ext) ? BADGES[ext] : undefined;
	const [glyph, color] = entry ?? ["≡", "muted"];
	return theme.fg(color, glyph);
}

function lineRange(startLine: number | undefined, endLine: number | undefined): string {
	if (startLine === undefined) return "";
	if (endLine !== undefined && endLine !== startLine) return `#L${startLine}-${endLine}`;
	return `#L${startLine}`;
}

function resolveFilePath(args: { title: string; path?: string }): string {
	if (args.path) return args.path;
	return args.title.startsWith("File ") ? args.title.slice("File ".length).trim() : args.title;
}

function truncate(text: string, limit: number): string {
	const single = text.replace(/\s+/g, " ").trim();
	return single.length > limit ? `${single.slice(0, limit - 1)}…` : single;
}

function commandLabel(args: { title: string; summary?: string; mcpTool?: string }): string {
	if (args.summary) return truncate(args.summary, TITLE_MAX);
	if (args.mcpTool) return truncate(args.mcpTool, TITLE_MAX);
	const raw = args.title.startsWith("MCP Tool ") ? args.title.slice("MCP Tool ".length) : args.title;
	return truncate(raw, TITLE_MAX);
}

export function callLine(
	args: { kind: string; title: string } & ToolMeta,
	theme: Paint,
	state?: { isPartial?: boolean; expanded?: boolean; isError?: boolean },
): string {
	const isPartial = state?.isPartial ?? false;
	const expanded = state?.expanded ?? false;
	const isError = state?.isError ?? false;
	const pair = Object.hasOwn(VERBS, args.kind) ? VERBS[args.kind] : undefined;
	const [doneVerb, activeVerb] = pair ?? ["Ran", "Running"];
	const verb = theme.fg("muted", isPartial ? activeVerb : doneVerb);
	const errorSuffix = !isPartial && isError ? ` ${theme.fg("error", "failed")}` : "";

	if (FILE_KINDS.has(args.kind)) {
		const filePath = resolveFilePath(args);
		const name = basename(filePath) || filePath;
		const badge = fileBadge(filePath, theme);
		const range = lineRange(args.startLine, args.endLine);
		const rangeSuffix = range ? ` ${theme.fg("muted", range)}` : "";
		const partialSuffix = isPartial ? ` ${theme.fg("muted", "…")}` : "";
		return `${verb} ${badge} ${theme.fg("toolTitle", name)}${rangeSuffix}${partialSuffix}${errorSuffix}`;
	}

	const label = commandLabel(args);
	const indicator = isPartial ? "…" : expanded ? "⌄" : "›";
	return `${verb} ${theme.fg("toolTitle", label)} ${theme.fg("muted", indicator)}${errorSuffix}`;
}

type DiffCounts = ReturnType<typeof changedLines>;

const diffLinesCache = new WeakMap<
	ToolDetails["diffs"][number],
	{ readonly oldText: string; readonly newText: string; readonly counts: DiffCounts }
>();

const formattedDiffsCache = new WeakMap<
	ToolDetails,
	{
		readonly diffs: ToolDetails["diffs"];
		collapsed?: { readonly theme: Paint; readonly lines: string[] };
		expanded?: { readonly theme: Paint; readonly lines: string[] };
	}
>();

function cachedChangedLines(diff: ToolDetails["diffs"][number]): DiffCounts {
	const cached = diffLinesCache.get(diff);
	if (cached && cached.oldText === diff.oldText && cached.newText === diff.newText) return cached.counts;
	const counts = changedLines(diff.oldText, diff.newText);
	diffLinesCache.set(diff, { oldText: diff.oldText, newText: diff.newText, counts });
	return counts;
}

function formatDiffLines(diffs: ToolDetails["diffs"], expanded: boolean, theme: Paint): string[] {
	return diffs.flatMap((diff) => {
		const { added, removed } = cachedChangedLines(diff);
		const name = expanded ? diff.path : basename(diff.path);
		const header = `  ${theme.fg("muted", name)} ${theme.fg("toolDiffAdded", `+${added.length}`)} ${theme.fg("toolDiffRemoved", `-${removed.length}`)}`;
		if (!expanded) return [header];
		return [
			header,
			...removed.map((line) => theme.fg("toolDiffRemoved", `  - ${line}`)),
			...added.map((line) => theme.fg("toolDiffAdded", `  + ${line}`)),
		];
	});
}

function cachedFormatDiffLines(details: ToolDetails, expanded: boolean, theme: Paint): string[] {
	let entry = formattedDiffsCache.get(details);
	if (!entry || entry.diffs !== details.diffs) {
		entry = { diffs: details.diffs };
		formattedDiffsCache.set(details, entry);
	}
	const slot = expanded ? entry.expanded : entry.collapsed;
	if (slot && slot.theme === theme) return [...slot.lines];
	const lines = formatDiffLines(details.diffs, expanded, theme);
	const saved = { theme, lines };
	if (expanded) entry.expanded = saved;
	else entry.collapsed = saved;
	return [...lines];
}

export function resultLines(
	details: ToolDetails,
	view: { expanded: boolean; isPartial: boolean },
	theme: Paint,
): string[] {
	const failed = details.status === "failed";
	if (!view.expanded) {
		if (view.isPartial) {
			return details.status === "pending" ? [theme.fg("muted", "  waiting for approval…")] : [];
		}
		if (details.declined) return [theme.fg("warning", "  declined")];
		if (details.diffs.length > 0) return cachedFormatDiffLines(details, false, theme);
		if (failed) {
			const first = details.output
				.split("\n")
				.map((line) => line.trim())
				.find((line) => line.length > 0);
			return first ? [theme.fg("error", `  ${truncate(first, ERROR_PREVIEW_MAX)}`)] : [];
		}
		return [];
	}

	const lines: string[] = [];
	if (details.command) lines.push(theme.fg("muted", `  $ ${details.command}`));
	else if (details.path && details.diffs.length === 0) lines.push(theme.fg("muted", `  ${details.path}`));
	lines.push(...cachedFormatDiffLines(details, true, theme));
	const trimmed = details.output.trimEnd();
	if (trimmed !== "") {
		for (const line of trimmed.split("\n")) {
			lines.push(theme.fg(failed ? "error" : "toolOutput", `  ${line}`));
		}
	}
	if (lines.length > 0) return lines;
	if (view.isPartial) {
		return [theme.fg("muted", details.status === "pending" ? "  waiting for approval…" : "  running…")];
	}
	if (details.declined) return [theme.fg("warning", "  declined")];
	if (failed) return [theme.fg("error", "  failed")];
	return [details.status === "completed" ? theme.fg("muted", "  done") : theme.fg("warning", "  stopped")];
}
