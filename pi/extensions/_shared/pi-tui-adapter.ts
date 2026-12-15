import {
	type Component,
	isViewportTUI,
	type TUI,
	type TuiMouseEvent,
	type TuiMouseEventResult,
	type ViewportTUI,
} from "@earendil-works/pi-tui";

export interface ChildLinesLayout {
	readonly width: number;
	readonly children: readonly Component[];
	readonly parts: readonly (readonly string[])[];
	readonly lines: string[];
}

const LAYOUT_NODE_SYM = Symbol.for("@earendil-works/pi-tui/layout-node");

export interface LayoutNodeEntryLike {
	component?: unknown;
	basis?: number | "auto";
}

export interface LayoutNodeLike {
	type?: string;
	component?: unknown;
	entries?: LayoutNodeEntryLike[];
}

export interface TuiInternals extends ViewportTUI {
	layoutRoot?: Component;
	setLayoutRoot(component: Component | undefined): void;
	getFocusedComponent?(): Component | null;
}

export interface ContainerLike extends Component {
	children?: unknown[];
	childLines?: ChildLinesLayout;
	handleMouse?: (event: TuiMouseEvent) => TuiMouseEventResult | undefined;
}

export interface HitLeaf {
	leaf: unknown;
	localY: number;
	ancestors: Component[];
}

export function getLayoutNodeSymbol(): symbol {
	return LAYOUT_NODE_SYM;
}

export function hasViewportLayout(tui: unknown): tui is TuiInternals {
	if (!tui || typeof tui !== "object") return false;
	try {
		if (!isViewportTUI(tui as TUI)) return false;
	} catch {
		return false;
	}
	return typeof (tui as Partial<TuiInternals>).setLayoutRoot === "function";
}

export function getLayoutRoot(tui: unknown): Component | null {
	if (!tui || typeof tui !== "object") return null;
	const root = (tui as { layoutRoot?: unknown }).layoutRoot;
	if (!root || typeof root !== "object") return null;
	if (typeof (root as Partial<Component>).render !== "function") return null;
	return root as Component;
}

export function setLayoutRoot(tui: unknown, component: Component | undefined): boolean {
	if (!hasViewportLayout(tui)) return false;
	try {
		tui.setLayoutRoot(component);
		return true;
	} catch {
		return false;
	}
}

export function getFocusedComponent(tui: unknown): Component | null {
	if (!tui || typeof tui !== "object") return null;
	const getter = (tui as { getFocusedComponent?: unknown }).getFocusedComponent;
	if (typeof getter !== "function") return null;
	try {
		const comp = (getter as () => unknown).call(tui);
		if (comp && typeof comp === "object" && typeof (comp as Partial<Component>).render === "function") {
			return comp as Component;
		}
		return null;
	} catch {
		return null;
	}
}

export function readLayoutNode(component: unknown): LayoutNodeLike | null {
	if (!component || typeof component !== "object") return null;
	const getter = (component as Record<symbol, unknown>)[LAYOUT_NODE_SYM];
	if (typeof getter !== "function") return null;
	try {
		const node = (getter as () => unknown).call(component);
		if (!node || typeof node !== "object") return null;
		return node as LayoutNodeLike;
	} catch {
		return null;
	}
}

export function setStackEntryBasis(stack: unknown, entryIndex: number, basis: number): boolean {
	if (!Number.isInteger(entryIndex) || entryIndex < 0) return false;
	const node = readLayoutNode(stack);
	const entry = node?.entries?.[entryIndex];
	if (!entry || typeof entry !== "object") return false;
	entry.basis = basis;
	return true;
}

function isContainerLike(value: unknown): value is ContainerLike {
	return (
		typeof value === "object" &&
		value !== null &&
		Array.isArray((value as ContainerLike).children) &&
		typeof (value as ContainerLike).render === "function"
	);
}

/**
 * Locate Pi's interactive `chatContainer` from the live TUI instance, degrading cleanly to `null`.
 */
export function findChatContainer(tui: unknown): ContainerLike | null {
	if (!tui || typeof tui !== "object") return null;

	try {
		const children = (tui as { children?: unknown[] }).children;
		const doc = Array.isArray(children) ? children[0] : undefined;
		if (isContainerLike(doc)) {
			const chat = doc.children?.[2];
			if (isContainerLike(chat)) return chat;
		}

		const root = (tui as { layoutRoot?: unknown }).layoutRoot;
		const visited = new Set<unknown>();
		const queue: unknown[] = root ? [root] : [];

		while (queue.length > 0) {
			const cur = queue.shift();
			if (!cur || typeof cur !== "object" || visited.has(cur)) continue;
			visited.add(cur);

			const node = readLayoutNode(cur);
			if (node?.type === "scroll" && isContainerLike(node.component)) {
				const chat = node.component.children?.[2];
				if (isContainerLike(chat)) return chat;
			}
			if (Array.isArray(node?.entries)) {
				for (const entry of node.entries) {
					if (entry?.component) queue.push(entry.component);
				}
			}

			if (isContainerLike(cur)) {
				for (const child of cur.children ?? []) queue.push(child);
			}
		}
	} catch {
		return null;
	}

	return null;
}

export function readChildLines(comp: unknown): ChildLinesLayout | null {
	if (!comp || typeof comp !== "object") return null;
	const layout = (comp as { childLines?: unknown }).childLines;
	if (!layout || typeof layout !== "object") return null;
	const candidate = layout as Partial<ChildLinesLayout>;
	if (
		typeof candidate.width !== "number" ||
		!Array.isArray(candidate.children) ||
		!Array.isArray(candidate.parts) ||
		!Array.isArray(candidate.lines)
	) {
		return null;
	}
	return candidate as ChildLinesLayout;
}

export function hitTestChildLines(component: unknown, y: number, ancestors: Component[] = []): HitLeaf | null {
	if (!component || typeof component !== "object") return null;
	const comp = component as ContainerLike & { child?: unknown };
	const layout = readChildLines(comp);
	if (layout) {
		let childY = 0;
		for (let i = 0; i < layout.children.length; i++) {
			const part = layout.parts[i];
			const childHeight = Array.isArray(part) ? part.length : 0;
			if (y >= childY && y < childY + childHeight) {
				return hitTestChildLines(layout.children[i], y - childY, [...ancestors, comp]);
			}
			childY += childHeight;
		}
		return null;
	}

	if (comp.child && typeof comp.child === "object") {
		return hitTestChildLines(comp.child, y, [...ancestors, comp]);
	}

	return { leaf: comp, localY: y, ancestors };
}
