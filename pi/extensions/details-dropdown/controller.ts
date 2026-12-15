import type { Component, TUI, TuiMouseEvent, TuiMouseEventResult } from "@earendil-works/pi-tui";
import {
	type DetailsBlock,
	findClickedDetailsBlock,
	parseDetailsBlocks,
	transformDetailsMarkdown,
} from "../_shared/details-parser.ts";
import { type ContainerLike, findChatContainer, readChildLines } from "../_shared/pi-tui-adapter.ts";

const HOOKED_SYM = Symbol.for("pi.extensions.detailsDropdown.hooked.v1");
const HANDLER_SYM = Symbol.for("pi.extensions.detailsDropdown.handler.v1");

interface HookedContainer extends ContainerLike {
	[HOOKED_SYM]?: boolean;
	[HANDLER_SYM]?: ((event: TuiMouseEvent) => TuiMouseEventResult | undefined) | null;
}

interface MarkdownLike extends Component {
	text: string;
	cachedLines?: string[];
}

function isMarkdownLike(value: unknown): value is MarkdownLike {
	return (
		typeof value === "object" &&
		value !== null &&
		typeof (value as MarkdownLike).text === "string" &&
		typeof (value as MarkdownLike).invalidate === "function" &&
		typeof (value as MarkdownLike).render === "function"
	);
}

interface HitLeaf {
	leaf: unknown;
	localY: number;
	ancestors: Component[];
}

function hitTestLeaf(component: unknown, y: number, ancestors: Component[]): HitLeaf | null {
	if (!component || typeof component !== "object") return null;
	const comp = component as ContainerLike & { child?: unknown };

	const layout = readChildLines(comp);
	if (layout) {
		let childY = 0;
		for (let i = 0; i < layout.children.length; i++) {
			const part = layout.parts[i];
			const childHeight = Array.isArray(part) ? part.length : 0;
			if (y >= childY && y < childY + childHeight) {
				return hitTestLeaf(layout.children[i], y - childY, [...ancestors, comp]);
			}
			childY += childHeight;
		}
		return null;
	}

	if (comp.child && typeof comp.child === "object") {
		return hitTestLeaf(comp.child, y, [...ancestors, comp]);
	}

	return { leaf: comp, localY: y, ancestors };
}

interface DetailsLeafEntry {
	leaf: MarkdownLike;
	ancestors: Component[];
	blocks: DetailsBlock[];
}

function collectDetailsLeaves(
	root: unknown,
	ancestors: Component[] = [],
	out: DetailsLeafEntry[] = [],
	includeSelf = false,
): DetailsLeafEntry[] {
	if (!root || typeof root !== "object") return out;
	if (isMarkdownLike(root)) {
		const blocks = parseDetailsBlocks(root.text, { allowUnclosed: false });
		if (blocks.length > 0) {
			out.push({ leaf: root, ancestors, blocks });
		}
		return out;
	}
	const container = root as ContainerLike & { child?: unknown };
	const nextAncestors = includeSelf ? [...ancestors, container] : ancestors;
	if (Array.isArray(container.children)) {
		for (const child of container.children) {
			collectDetailsLeaves(child, nextAncestors, out, true);
		}
	} else if (container.child && typeof container.child === "object") {
		collectDetailsLeaves(container.child, nextAncestors, out, true);
	}
	return out;
}

function invalidateBranch(leaf: Component, ancestors: readonly Component[]): void {
	leaf.invalidate?.();
	// Invalidate from inner-most ancestor outward so AssistantMessageComponent clears zoneLines
	// and Containers clear cached childLines.
	for (let i = ancestors.length - 1; i >= 0; i--) {
		ancestors[i]?.invalidate?.();
	}
}

export class DetailsDropdownController {
	#overrides = new Map<string, boolean>();
	#defaultExpanded = false;
	#chatContainer: HookedContainer | null = null;
	#tui: TUI | null = null;
	#hint: string;

	constructor(opts?: { hint?: string }) {
		this.#hint = opts?.hint ?? "click";
	}

	isExpanded(block: DetailsBlock): boolean {
		const override = this.#overrides.get(block.key);
		if (override !== undefined) return override;
		return this.#defaultExpanded || block.defaultOpen;
	}

	transform(markdown: string, isStreaming: boolean): string {
		const { markdown: transformed } = transformDetailsMarkdown(markdown, {
			isExpanded: (block) => this.isExpanded(block),
			isStreaming,
			hint: this.#hint,
		});
		return transformed;
	}

	attach(tui: TUI | null, explicitChatContainer?: ContainerLike | null): boolean {
		if (tui) this.#tui = tui;
		const chat = (explicitChatContainer ?? findChatContainer(tui)) as HookedContainer | null;
		if (!chat) return false;

		this.#chatContainer = chat;
		chat[HANDLER_SYM] = (event) => this.#onChatClick(chat, event);

		if (!chat[HOOKED_SYM]) {
			chat[HOOKED_SYM] = true;
			const origHandleMouse = chat.handleMouse?.bind(chat);
			chat.handleMouse = (event: TuiMouseEvent): TuiMouseEventResult | undefined => {
				const origResult = origHandleMouse?.(event);
				if (origResult) return origResult;
				if (event.type !== "click" || event.button !== "left") return undefined;
				return chat[HANDLER_SYM]?.(event);
			};
		}
		return true;
	}

	detach(): void {
		if (this.#chatContainer) {
			this.#chatContainer[HANDLER_SYM] = null;
		}
		this.#chatContainer = null;
		this.#tui = null;
	}

	reset(): void {
		this.#overrides.clear();
		this.#defaultExpanded = false;
	}

	#onChatClick(chat: HookedContainer, event: TuiMouseEvent): TuiMouseEventResult | undefined {
		if (!readChildLines(chat) && event.width > 0) {
			chat.render(event.width);
		}
		const hit = hitTestLeaf(chat, event.y, []);
		if (!hit || !isMarkdownLike(hit.leaf)) return undefined;
		const rendered = hit.leaf.cachedLines;
		if (!Array.isArray(rendered) || rendered.length === 0) return undefined;

		const clickedBlock = findClickedDetailsBlock(rendered, hit.leaf.text, hit.localY);
		if (!clickedBlock) return undefined;

		this.#overrides.set(clickedBlock.key, !this.isExpanded(clickedBlock));
		// Skip ancestors[0] (chatContainer itself) so only the clicked message branch invalidates.
		invalidateBranch(hit.leaf, hit.ancestors.slice(1));
		return { handled: true, render: true };
	}

	toggleLatest(): { toggled: boolean; summary?: string; expanded?: boolean } {
		const chat = this.#chatContainer ?? findChatContainer(this.#tui);
		if (!chat) return { toggled: false };
		const entries = collectDetailsLeaves(chat);
		if (entries.length === 0) return { toggled: false };

		const lastEntry = entries[entries.length - 1];
		const lastBlock = lastEntry?.blocks[lastEntry.blocks.length - 1];
		if (!lastEntry || !lastBlock) return { toggled: false };
		const next = !this.isExpanded(lastBlock);
		this.#overrides.set(lastBlock.key, next);
		invalidateBranch(lastEntry.leaf, lastEntry.ancestors);
		this.#tui?.requestRender();
		return { toggled: true, summary: lastBlock.summary, expanded: next };
	}

	setAll(expanded: boolean): number {
		this.#defaultExpanded = expanded;
		this.#overrides.clear();
		const chat = this.#chatContainer ?? findChatContainer(this.#tui);
		if (!chat) return 0;
		const entries = collectDetailsLeaves(chat);
		let count = 0;
		for (const entry of entries) {
			count += entry.blocks.length;
			invalidateBranch(entry.leaf, entry.ancestors);
		}
		this.#tui?.requestRender();
		return count;
	}
}
