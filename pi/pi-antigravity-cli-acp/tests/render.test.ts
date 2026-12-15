import { expect, test, vi } from "vitest";

import { callLine, changedLines, resultLines } from "../src/render.ts";
import { details } from "./support/views.ts";

const plain = { fg: (_color: string, text: string) => text, bold: (text: string) => text };

test("mirrored calls render in compact Antigravity format", () => {
	expect(callLine({ kind: "execute", title: "ls -la" }, plain)).toBe("Ran ls -la ›");
	expect(callLine({ kind: "execute", title: "ls -1", summary: "List current directory" }, plain)).toBe(
		"Ran List current directory ›",
	);
	expect(
		callLine({ kind: "execute", title: "ls -1", summary: "List current directory" }, plain, { isPartial: true }),
	).toBe("Running List current directory …");
	expect(
		callLine({ kind: "execute", title: "ls -1", summary: "List current directory" }, plain, { expanded: true }),
	).toBe("Ran List current directory ⌄");
	expect(callLine({ kind: "execute", title: "MCP Tool margin_intent", mcpTool: "margin_intent" }, plain)).toBe(
		"Ran margin_intent ›",
	);

	expect(callLine({ kind: "read", title: "File a.txt" }, plain)).toBe("Analyzed ≡ a.txt");
	expect(
		callLine(
			{
				kind: "read",
				title: "File .pi/agent/settings.json",
				path: "/home/u/.pi/agent/settings.json",
				startLine: 1,
				endLine: 10,
			},
			plain,
		),
	).toBe("Analyzed {} settings.json #L1-10");
	expect(callLine({ kind: "read", title: "File notes.md", startLine: 42 }, plain, { isPartial: true })).toBe(
		"Analyzing M↓ notes.md #L42 …",
	);
	expect(callLine({ kind: "edit", title: "File index.ts" }, plain, { isError: true })).toBe(
		"Edited TS index.ts failed",
	);
	expect(callLine({ kind: "execute", title: `echo   ${"x".repeat(90)}` }, plain)).toMatch(/^Ran echo .{66}… ›$/);
});

test("resultLines stays silent when collapsed and shows full details when expanded", () => {
	const closed = { expanded: false, isPartial: false };
	const open = { expanded: true, isPartial: false };

	expect(resultLines(details({ status: "pending" }), { ...closed, isPartial: true }, plain)).toStrictEqual([
		"  waiting for approval…",
	]);
	expect(resultLines(details({ status: "in_progress" }), { ...closed, isPartial: true }, plain)).toStrictEqual([]);
	expect(resultLines(details({ declined: true }), closed, plain)).toStrictEqual(["  declined"]);
	expect(resultLines(details({}), closed, plain)).toStrictEqual([]);
	expect(resultLines(details({ status: "failed" }), closed, plain)).toStrictEqual([]);
	expect(resultLines(details({ status: "failed", output: "\nboom\nmore" }), closed, plain)).toStrictEqual(["  boom"]);

	expect(resultLines(details({}), open, plain)).toStrictEqual(["  done"]);
	expect(resultLines(details({ status: "failed" }), open, plain)).toStrictEqual(["  failed"]);
	expect(resultLines(details({ status: "in_progress" }), open, plain)).toStrictEqual(["  stopped"]);
	expect(resultLines(details({ status: "in_progress" }), { ...open, isPartial: true }, plain)).toStrictEqual([
		"  running…",
	]);

	const diff = details({ diffs: [{ path: "/w/a.txt", oldText: "a\nb\n", newText: "a\nc\n" }] });
	expect(resultLines(diff, closed, plain)).toStrictEqual(["  a.txt +1 -1"]);
	expect(resultLines(diff, open, plain)).toStrictEqual(["  /w/a.txt +1 -1", "  - b", "  + c"]);

	const cmdOutput = details({
		kind: "execute",
		command: "ls -1",
		output: Array.from({ length: 12 }, (_, i) => `line ${i}`).join("\n"),
	});
	expect(resultLines(cmdOutput, closed, plain)).toStrictEqual([]);
	const expandedCmd = resultLines(cmdOutput, open, plain);
	expect(expandedCmd[0]).toBe("  $ ls -1");
	expect(expandedCmd.length).toBe(13);

	const fileRead = details({
		kind: "read",
		path: "/w/settings.json",
		output: "{\n}",
	});
	expect(resultLines(fileRead, closed, plain)).toStrictEqual([]);
	expect(resultLines(fileRead, open, plain)).toStrictEqual(["  /w/settings.json", "  {", "  }"]);
});

test("a tool kind that names an object property is shown as it is", () => {
	expect(callLine({ kind: "constructor", title: "x" }, plain)).toBe("Ran x ›");
	expect(callLine({ kind: "toString", title: "x" }, plain)).toBe("Ran x ›");
});

test("changedLines computes added and removed lines accurately", () => {
	expect(changedLines("a\nb\nc\n", "a\nB\nB2\nc\n")).toStrictEqual({
		removed: ["b"],
		added: ["B", "B2"],
	});
	expect(changedLines("", "x\n")).toStrictEqual({ removed: [], added: ["x"] });
	expect(changedLines("same\n", "same\n")).toStrictEqual({ removed: [], added: [] });
	expect(changedLines("x\ny\n", "")).toStrictEqual({ removed: ["x", "y"], added: [] });
	expect(changedLines("a\nb\nc\n", "A\nb\nC\n")).toStrictEqual({
		removed: ["a", "c"],
		added: ["A", "C"],
	});
});

test("adding or removing only the final newline still shows as a change", () => {
	const marker = "\\ No newline at end of file";
	expect(changedLines("hello", "hello\n")).toStrictEqual({ removed: [marker], added: [] });
	expect(changedLines("hello\n", "hello")).toStrictEqual({ removed: [], added: [marker] });
	expect(changedLines("", "")).toStrictEqual({ removed: [], added: [] });
});

test("resultLines WeakMap-memoizes formatted diffs per ToolDetails and expanded flag", () => {
	const fg = vi.fn((_color: string, text: string) => text);
	const spyTheme = { fg, bold: (text: string) => text };
	const item = details({ diffs: [{ path: "/w/a.txt", oldText: "a\nb\n", newText: "a\nc\n" }] });

	const collapsed1 = resultLines(item, { expanded: false, isPartial: false }, spyTheme);
	const callsAfterCollapsed = fg.mock.calls.length;
	const collapsed2 = resultLines(item, { expanded: false, isPartial: false }, spyTheme);
	expect(collapsed2).toStrictEqual(collapsed1);
	expect(fg.mock.calls.length).toBe(callsAfterCollapsed);

	const expanded1 = resultLines(item, { expanded: true, isPartial: false }, spyTheme);
	const callsAfterExpanded = fg.mock.calls.length;
	expect(callsAfterExpanded).toBeGreaterThan(callsAfterCollapsed);
	const expanded2 = resultLines(item, { expanded: true, isPartial: false }, spyTheme);
	expect(expanded2).toStrictEqual(expanded1);
	expect(fg.mock.calls.length).toBe(callsAfterExpanded);
});
