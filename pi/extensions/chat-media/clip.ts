import { copyToClipboard, type ExtensionContext } from "@earendil-works/pi-coding-agent";
import { extractAssistantText, splitMarkdownFences } from "./preview.ts";

export interface CopyTarget {
	index: number;
	kind: "code" | "reply";
	lang?: string;
	lines: number;
	preview: string;
	text: string;
}

interface BranchEntryLike {
	type?: unknown;
	message?: {
		role?: unknown;
		content?: unknown;
	};
}

function oneLinePreview(text: string, maxLen = 64): string {
	const flat = text.replace(/\s+/g, " ").trim();
	if (flat.length <= maxLen) return flat;
	return `${flat.slice(0, maxLen - 1)}…`;
}

function extractCodeBlocksFromMarkdown(markdown: string): Array<{ lang: string; text: string }> {
	const blocks: Array<{ lang: string; text: string }> = [];
	for (const seg of splitMarkdownFences(markdown)) {
		if (seg.type === "fence" && seg.code?.trim()) {
			blocks.push({ lang: seg.lang || "text", text: seg.code });
		}
	}
	return blocks;
}

/**
 * Extract fenced code blocks and full assistant replies in newest-first order.
 * Code blocks are indexed first so `/clip` lists quick snippet copies at the top.
 */
export function extractCopyTargets(branch: readonly unknown[]): CopyTarget[] {
	const codeEntries: Array<{ lang: string; text: string }> = [];
	const replyEntries: string[] = [];

	for (let i = branch.length - 1; i >= 0; i--) {
		const entry = branch[i] as BranchEntryLike | null | undefined;
		if (entry?.type !== "message" || entry.message?.role !== "assistant") continue;
		const text = extractAssistantText(entry.message.content);
		if (!text) continue;
		replyEntries.push(text);
		const blocks = extractCodeBlocksFromMarkdown(text);
		for (let b = blocks.length - 1; b >= 0; b--) {
			const block = blocks[b];
			if (block) codeEntries.push(block);
		}
	}

	const targets: CopyTarget[] = [];
	let idx = 1;
	for (const block of codeEntries) {
		targets.push({
			index: idx++,
			kind: "code",
			lang: block.lang,
			lines: block.text.split("\n").length,
			preview: oneLinePreview(block.text),
			text: block.text,
		});
	}
	for (const reply of replyEntries) {
		targets.push({
			index: idx++,
			kind: "reply",
			lines: reply.split("\n").length,
			preview: oneLinePreview(reply),
			text: reply,
		});
	}
	return targets;
}

function formatTargetLabel(target: CopyTarget): string {
	if (target.kind === "code") {
		return `[${target.index}] code (${target.lang}, ${target.lines}L) — ${target.preview}`;
	}
	return `[${target.index}] reply (${target.lines}L) — ${target.preview}`;
}

export async function runClipCommand(
	args: string,
	ctx: ExtensionContext,
	deps?: { copyFn?: (text: string) => Promise<void> },
): Promise<void> {
	const copy = deps?.copyFn ?? copyToClipboard;
	const targets = extractCopyTargets(ctx.sessionManager.getBranch());
	if (targets.length === 0) {
		ctx.ui.notify("Nothing to copy yet.", "info");
		return;
	}

	const trimmed = args.trim().toLowerCase();
	let chosen: CopyTarget | undefined;
	if (trimmed === "code") {
		chosen = targets.find((t) => t.kind === "code");
		if (!chosen) {
			ctx.ui.notify("No fenced code blocks in this chat yet.", "info");
			return;
		}
	} else if (trimmed === "latest" || trimmed === "reply") {
		chosen = targets.find((t) => t.kind === "reply");
	} else if (/^\d+$/.test(trimmed)) {
		const id = Number.parseInt(trimmed, 10);
		chosen = targets.find((t) => t.index === id);
		if (!chosen) {
			ctx.ui.notify(`No copy target #${id} found.`, "warning");
			return;
		}
	} else {
		const labels = targets.map(formatTargetLabel);
		const picked = await ctx.ui.select("Copy to clipboard (/clip)", labels);
		if (!picked) return;
		const pickIdx = labels.indexOf(picked);
		chosen = pickIdx >= 0 ? targets[pickIdx] : undefined;
	}

	if (!chosen) return;
	try {
		await copy(chosen.text);
		const noun = chosen.kind === "code" ? `code block (${chosen.lang})` : "assistant reply";
		ctx.ui.notify(`Copied #${chosen.index} ${noun} to clipboard.`, "info");
	} catch (err) {
		ctx.ui.notify(`Failed to copy: ${err instanceof Error ? err.message : String(err)}`, "warning");
	}
}
