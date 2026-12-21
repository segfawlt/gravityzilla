import {
	type Component,
	type Focusable,
	HStack,
	type TUI,
	type TuiMouseEvent,
	type TuiMouseEventResult,
	visibleWidth,
} from "@earendil-works/pi-tui";
import { createPanelTheme, paintLine } from "./panel-theme.ts";
import {
	getFocusedComponent,
	getLayoutRoot,
	hasViewportLayout,
	readLayoutNode,
	setLayoutRoot,
	setStackEntryBasis,
	type TuiInternals,
} from "./pi-tui-adapter.ts";

const ACTIVE_TUI_SYM = Symbol.for("pi.extensions.activeTui.v1");
const DOCK_SYM = Symbol.for("pi.extensions.rightDock.v1");
export const DOCK_VERSION = 4;

export function setActiveTui(tui: TUI | null): void {
	(globalThis as Record<symbol, unknown>)[ACTIVE_TUI_SYM] = tui ?? undefined;
}

export function getActiveTui(): TUI | null {
	const value = (globalThis as Record<symbol, unknown>)[ACTIVE_TUI_SYM];
	return (value as TUI | undefined) ?? null;
}

export type DockSide = "left" | "right";

export interface DockTabItem {
	id: string;
	label: string;
	order: number;
	onSelect: () => void;
}

export interface DockPane {
	id: string;
	side?: DockSide;
	priority: number;
	component: Component;
	isVisible: (cols: number, rows: number) => boolean;
	preferredWidth?: (cols: number, rows: number, bothSidesVisible: boolean) => number;
	onFocusChange?: (focused: boolean) => void;
	tabLabel?: string;
	tabOrder?: number;
	getTheme?: () => unknown;
}

export interface DockSlotHandle {
	sync(): void;
	focus(): void;
	unfocus(): void;
	isFocused(): boolean;
	isDocked(): boolean;
	dispose(): void;
}

type HostComponent = Component &
	Focusable & {
		capturesViewportInput: boolean;
	};

interface RightTabHitTarget {
	startCol: number;
	endCol: number;
	onSelect: () => void;
}

export class RightDock {
	readonly version = DOCK_VERSION;
	#tui: TuiInternals;
	#originalRoot: Component;
	#splitRoot: HStack;
	#leftHost: HostComponent;
	#rightHost: HostComponent;
	#panes = new Map<string, DockPane>();
	#tabs = new Map<string, DockTabItem>();
	#rightTabHitTargets: RightTabHitTarget[] = [];
	#focusedSide: DockSide | null = null;
	#focusedPaneId: string | null = null;
	#previousFocus: Component | null = null;
	#lastActiveLeftId: string | null = null;
	#lastActiveRightId: string | null = null;
	#lastViewportCols = 0;
	#lastViewportRows = 0;
	#disposed = false;

	constructor(tui: TuiInternals, originalRoot: Component) {
		this.#tui = tui;
		this.#originalRoot = originalRoot;
		this.#leftHost = this.#createHost("left");
		this.#rightHost = this.#createHost("right");
		this.#splitRoot = this.#buildSplitRoot();
		this.#installSplitRoot();
	}

	#isOwnHost(comp: Component | null): boolean {
		return comp === this.#leftHost || comp === this.#rightHost;
	}

	#findDefaultEditor(): Component | null {
		const isEditor = (candidate: unknown): candidate is Component => {
			if (!candidate || typeof candidate !== "object") return false;
			return typeof (candidate as { onExtensionShortcut?: unknown }).onExtensionShortcut === "function";
		};

		if (this.#previousFocus && !this.#isOwnHost(this.#previousFocus) && isEditor(this.#previousFocus)) {
			return this.#previousFocus;
		}

		const visited = new Set<unknown>();
		const queue: unknown[] = [this.#originalRoot];
		while (queue.length > 0) {
			const cur = queue.shift();
			if (!cur || typeof cur !== "object" || visited.has(cur)) continue;
			visited.add(cur);

			if (isEditor(cur)) return cur;

			const children = (cur as { children?: unknown }).children;
			if (Array.isArray(children)) {
				for (const child of children) {
					if (child && typeof child === "object" && !visited.has(child)) {
						queue.push(child);
					}
				}
			}

			const node = readLayoutNode(cur);
			if (node?.component && typeof node.component === "object" && !visited.has(node.component)) {
				queue.push(node.component);
			}
			if (Array.isArray(node?.entries)) {
				for (const entry of node.entries) {
					if (entry?.component && typeof entry.component === "object" && !visited.has(entry.component)) {
						queue.push(entry.component);
					}
				}
			}
		}

		return null;
	}

	#findExtensionShortcutHandler(): ((data: string) => boolean) | null {
		const editor = this.#findDefaultEditor();
		if (!editor) return null;
		const handler = (editor as { onExtensionShortcut?: unknown }).onExtensionShortcut;
		if (typeof handler !== "function") return null;
		return (data: string) => Boolean((handler as (data: string) => unknown).call(editor, data));
	}

	#createHost(side: DockSide): HostComponent {
		const dock = this;
		return {
			capturesViewportInput: true,
			get focused(): boolean {
				return dock.#focusedSide === side && dock.#focusedPaneId !== null;
			},
			set focused(val: boolean) {
				if (!val) {
					if (dock.#focusedSide !== side) return;
					const prevId = dock.#focusedPaneId;
					dock.#focusedSide = null;
					dock.#focusedPaneId = null;
					const prevPane = prevId ? dock.#panes.get(prevId) : dock.#getActivePane(side);
					prevPane?.onFocusChange?.(false);
					prevPane?.component.invalidate();
				} else {
					const active = dock.#getActivePane(side);
					if (active) {
						dock.#setFocusedPane(side, active.id);
					}
				}
			},
			render(width: number): readonly string[] {
				const active = dock.#getActivePane(side);
				if (!active) return [];
				if (side === "right" && dock.getHeaderRows("right") === 1) {
					return [dock.#renderRightTabHeader(width, active), ...active.component.render(width)];
				}
				return active.component.render(width);
			},
			invalidate(): void {
				for (const pane of dock.#panes.values()) {
					if ((pane.side ?? "right") === side) {
						pane.component.invalidate();
					}
				}
			},
			handleInput(data: string): void {
				const onShortcut = dock.#findExtensionShortcutHandler();
				if (onShortcut?.(data)) {
					return;
				}
				const pane =
					(dock.#focusedSide === side && dock.#focusedPaneId ? dock.#panes.get(dock.#focusedPaneId) : undefined) ??
					dock.#getActivePane(side);
				pane?.component.handleInput?.(data);
			},
			handleMouse(event: TuiMouseEvent): TuiMouseEventResult | undefined {
				const active = dock.#getActivePane(side);
				const headerRows = side === "right" ? dock.getHeaderRows("right") : 0;
				if (side === "right" && headerRows === 1 && event.y === 0) {
					if (event.type !== "click" || event.button !== "left" || (event.clickCount ?? 1) !== 1) {
						return undefined;
					}
					for (const target of dock.#rightTabHitTargets) {
						if (event.x >= target.startCol && event.x < target.endCol) {
							target.onSelect();
							return { handled: true, render: true };
						}
					}
					return { handled: true, render: false };
				}
				if (!active?.component.handleMouse) return undefined;
				const bodyEvent = headerRows > 0 ? { ...event, y: event.y - headerRows } : event;
				const result = active.component.handleMouse(bodyEvent);
				if (!result) return undefined;
				if (result.focus) {
					const currentFocus = getFocusedComponent(dock.#tui);
					if (!dock.#isOwnHost(currentFocus)) {
						dock.#previousFocus = currentFocus;
					}
					dock.#setFocusedPane(side, active.id);
				} else if (
					event.type === "press" &&
					event.button === "left" &&
					dock.#focusedSide !== null &&
					dock.#focusedSide !== side
				) {
					dock.#releaseHostFocus();
				}
				return result;
			},
		};
	}

	#renderRightTabHeader(width: number, active: DockPane): string {
		const w = Math.max(2, Math.floor(width));
		const pt = createPanelTheme(active.getTheme?.() as Parameters<typeof createPanelTheme>[0]);
		const borderRole = this.#focusedSide === "right" ? "focusBorder" : "border";
		const tabs = Array.from(this.#tabs.values()).sort((a, b) => a.order - b.order);
		this.#rightTabHitTargets = [];

		const sep = " · ";
		const sepW = visibleWidth(sep);
		let col = 2; // "│ " prefix from paintLine
		const maxCol = w;
		const parts: string[] = [];

		for (let i = 0; i < tabs.length; i++) {
			const tab = tabs[i];
			if (!tab) continue;
			if (i > 0) {
				parts.push(pt.fg("faint", sep));
				col += sepW;
			}
			const isActive = tab.id === active.id;
			const rawLabel = isActive ? `[${tab.label}]` : tab.label;
			const labelW = visibleWidth(rawLabel);
			parts.push(isActive ? pt.fg("active", rawLabel, { bold: true }) : pt.fg("muted", rawLabel));
			const startCol = Math.min(col, maxCol);
			const endCol = Math.min(col + labelW, maxCol);
			if (endCol > startCol) {
				this.#rightTabHitTargets.push({ startCol, endCol, onSelect: tab.onSelect });
			}
			col += labelW;
		}

		return paintLine(parts.join(""), w, pt, { borderRole });
	}

	#computeSideWidths(
		width: number,
		height: number,
	): { leftVisible: boolean; rightVisible: boolean; leftBasis: number; rightBasis: number } {
		if (width > 0) this.#lastViewportCols = width;
		if (height > 0) this.#lastViewportRows = height;
		const leftPane = this.#getActivePane("left", width, height);
		const rightPane = this.#getActivePane("right", width, height);
		const both = leftPane !== null && rightPane !== null;

		let leftBasis = leftPane
			? leftPane.preferredWidth
				? leftPane.preferredWidth(width, height, both)
				: both
					? Math.min(28, Math.max(22, Math.floor(width * 0.18)))
					: Math.min(32, Math.max(22, Math.floor(width * 0.19)))
			: 25;

		let rightBasis = rightPane
			? rightPane.preferredWidth
				? rightPane.preferredWidth(width, height, both)
				: both
					? Math.min(44, Math.max(28, Math.floor(width * 0.3)))
					: Math.min(64, Math.max(27, Math.floor(width * 0.34)))
			: 40;

		if (both) {
			const minCenter = Math.min(56, Math.floor(width * 0.45));
			const maxSideBudget = Math.max(0, width - minCenter);
			if (leftBasis + rightBasis > maxSideBudget) {
				const trimRight = Math.min(Math.max(0, rightBasis - 22), leftBasis + rightBasis - maxSideBudget);
				rightBasis -= trimRight;
				if (leftBasis + rightBasis > maxSideBudget) {
					const trimLeft = Math.min(Math.max(0, leftBasis - 16), leftBasis + rightBasis - maxSideBudget);
					leftBasis -= trimLeft;
				}
			}
		}

		return {
			leftVisible: leftPane !== null,
			rightVisible: rightPane !== null,
			leftBasis,
			rightBasis,
		};
	}

	#buildSplitRoot(): HStack {
		const stack = new HStack([
			{
				component: this.#leftHost,
				basis: 25,
				grow: 0,
				shrink: 1,
				minSize: 0,
				maxSize: 36,
				visible: ({ width, height }) => {
					const dims = this.#computeSideWidths(width, height);
					if (dims.leftVisible) {
						setStackEntryBasis(stack, 0, dims.leftBasis);
					} else if (this.#focusedSide === "left") {
						queueMicrotask(() => {
							if (this.#focusedSide === "left" && !this.#getActivePane("left")) {
								this.#releaseHostFocus();
							}
						});
					}
					return dims.leftVisible;
				},
			},
			{ component: this.#originalRoot, basis: 0, grow: 1, shrink: 1, minSize: 0 },
			{
				component: this.#rightHost,
				basis: 40,
				grow: 0,
				shrink: 1,
				minSize: 0,
				maxSize: 64,
				visible: ({ width, height }) => {
					const dims = this.#computeSideWidths(width, height);
					if (dims.rightVisible) {
						setStackEntryBasis(stack, 2, dims.rightBasis);
					} else if (this.#focusedSide === "right") {
						queueMicrotask(() => {
							if (this.#focusedSide === "right" && !this.#getActivePane("right")) {
								this.#releaseHostFocus();
							}
						});
					}
					return dims.rightVisible;
				},
			},
		]);
		stack.handleMouse = (event: TuiMouseEvent): undefined => {
			if (event.type === "press" && event.button === "left" && this.#focusedSide !== null) {
				const dims = this.#computeSideWidths(event.width, event.height);
				const leftEnd = dims.leftVisible ? dims.leftBasis : 0;
				const rightStart = dims.rightVisible ? Math.max(leftEnd, event.width - dims.rightBasis) : event.width;
				if (event.x >= leftEnd && event.x < rightStart) {
					this.#releaseHostFocus();
				}
			}
			return undefined;
		};
		return stack;
	}

	#installSplitRoot(): void {
		setLayoutRoot(this.#tui, this.#splitRoot);
		this.#tui.invalidate();
		this.#tui.requestRender();
	}

	get disposed(): boolean {
		return this.#disposed;
	}

	get splitRoot(): HStack {
		return this.#splitRoot;
	}

	reattach(newOriginalRoot: Component): void {
		if (newOriginalRoot === this.#splitRoot) return;
		this.#disposed = false;
		this.#originalRoot = newOriginalRoot;
		this.#splitRoot = this.#buildSplitRoot();
		this.#installSplitRoot();
	}

	#dims(cols?: number, rows?: number): { cols: number; rows: number } {
		return {
			cols: cols ?? (this.#tui.terminal?.columns || this.#lastViewportCols),
			rows: rows ?? (this.#tui.terminal?.rows || this.#lastViewportRows),
		};
	}

	registerTab(item: DockTabItem): () => void {
		this.#tabs.set(item.id, item);
		this.#rightHost.invalidate();
		this.#tui.requestRender();
		return () => {
			if (this.#tabs.get(item.id) === item) {
				this.#tabs.delete(item.id);
				this.#rightHost.invalidate();
				this.#tui.requestRender();
			}
		};
	}

	getHeaderRows(side: DockSide, cols?: number, rows?: number): number {
		if (side !== "right" || this.#disposed) return 0;
		if (this.#tabs.size === 0) return 0;
		return this.#getActivePane("right", cols, rows) ? 1 : 0;
	}

	dispatchExtensionShortcut(data: string): boolean {
		const onShortcut = this.#findExtensionShortcutHandler();
		return onShortcut ? onShortcut(data) : false;
	}

	#getActivePane(side: DockSide, cols?: number, rows?: number): DockPane | null {
		if (this.#disposed) return null;
		const d = this.#dims(cols, rows);
		let best: DockPane | null = null;
		for (const pane of this.#panes.values()) {
			if ((pane.side ?? "right") !== side) continue;
			if (!pane.isVisible(d.cols, d.rows)) continue;
			if (!best || pane.priority > best.priority) {
				best = pane;
			}
		}
		return best;
	}

	#setFocusedPane(side: DockSide, paneId: string): void {
		if (this.#focusedSide === side && this.#focusedPaneId === paneId) return;
		const prevId = this.#focusedPaneId;
		this.#focusedSide = side;
		this.#focusedPaneId = paneId;
		if (prevId && prevId !== paneId) {
			const prev = this.#panes.get(prevId);
			prev?.onFocusChange?.(false);
			prev?.component.invalidate();
		}
		const next = this.#panes.get(paneId);
		next?.onFocusChange?.(true);
		next?.component.invalidate();
	}

	#releaseHostFocus(): void {
		const prevId = this.#focusedPaneId;
		const currentFocus = getFocusedComponent(this.#tui);
		const isOwnFocused = this.#isOwnHost(currentFocus);
		if (!prevId && !this.#focusedSide && !isOwnFocused) return;

		const fallbackEditor = this.#findDefaultEditor();
		const target =
			(this.#previousFocus && !this.#isOwnHost(this.#previousFocus) ? this.#previousFocus : null) ?? fallbackEditor;
		this.#focusedSide = null;
		this.#focusedPaneId = null;
		this.#previousFocus = null;
		if (prevId) {
			const prevPane = this.#panes.get(prevId);
			prevPane?.onFocusChange?.(false);
			prevPane?.component.invalidate();
		}
		if (isOwnFocused) {
			this.#tui.setFocus(target);
		}
		this.#tui.requestRender();
	}

	unfocus(): void {
		this.#releaseHostFocus();
		if (this.#isOwnHost(getFocusedComponent(this.#tui))) {
			this.#tui.setFocus(this.#findDefaultEditor());
			this.#tui.requestRender();
		}
	}

	register(pane: DockPane): DockSlotHandle {
		if (this.#disposed) {
			this.#disposed = false;
			const currentRoot = getLayoutRoot(this.#tui);
			if (currentRoot && currentRoot !== this.#splitRoot) {
				this.#originalRoot = currentRoot;
				this.#splitRoot = this.#buildSplitRoot();
			}
			this.#installSplitRoot();
		}

		const side: DockSide = pane.side ?? "right";
		const host = side === "left" ? this.#leftHost : this.#rightHost;
		this.#panes.set(pane.id, pane);
		let disposed = false;

		const sync = () => {
			if (disposed || this.#disposed) return;
			const activeLeft = this.#getActivePane("left");
			const activeRight = this.#getActivePane("right");

			if (this.#focusedPaneId && this.#focusedSide) {
				const activeOnFocused = this.#focusedSide === "left" ? activeLeft : activeRight;
				if (!activeOnFocused || activeOnFocused.id !== this.#focusedPaneId) {
					this.#releaseHostFocus();
				}
			}

			const leftId = activeLeft?.id ?? null;
			const rightId = activeRight?.id ?? null;
			const visibilityChanged = leftId !== this.#lastActiveLeftId || rightId !== this.#lastActiveRightId;
			this.#lastActiveLeftId = leftId;
			this.#lastActiveRightId = rightId;
			if (visibilityChanged) {
				this.#originalRoot.invalidate();
				this.#tui.invalidate();
			}
			this.#leftHost.invalidate();
			this.#rightHost.invalidate();
			this.#tui.requestRender();
		};

		const focus = () => {
			if (disposed || this.#disposed) return;
			const active = this.#getActivePane(side);
			if (!active || active.id !== pane.id) return;
			const currentFocus = getFocusedComponent(this.#tui);
			if (!this.#isOwnHost(currentFocus)) {
				this.#previousFocus = currentFocus;
			}
			this.#setFocusedPane(side, pane.id);
			if (currentFocus !== host) {
				this.#tui.setFocus(host);
			} else if (this.#focusedSide === side) {
				pane.onFocusChange?.(true);
			}
			this.#tui.requestRender();
		};

		const unfocus = () => {
			if (disposed) return;
			const currentFocus = getFocusedComponent(this.#tui);
			if (this.#focusedPaneId !== pane.id && currentFocus !== host) return;
			this.#releaseHostFocus();
		};

		const isFocused = () => {
			if (disposed || this.#disposed) return false;
			return this.#focusedSide === side && this.#focusedPaneId === pane.id;
		};

		const isDocked = () => {
			return !disposed && !this.#disposed && getLayoutRoot(this.#tui) === this.#splitRoot;
		};

		const dispose = () => {
			if (disposed) return;
			unfocus();
			disposed = true;
			if (this.#panes.get(pane.id) === pane) {
				this.#panes.delete(pane.id);
			}
			if (this.#panes.size === 0) {
				this.#disposed = true;
				this.#lastActiveLeftId = null;
				this.#lastActiveRightId = null;
				if (getLayoutRoot(this.#tui) === this.#splitRoot) {
					setLayoutRoot(this.#tui, this.#originalRoot);
				}
				const store = this.#tui as unknown as Record<symbol, unknown>;
				if (store[DOCK_SYM] === this) {
					store[DOCK_SYM] = undefined;
				}
				this.#originalRoot.invalidate();
				this.#tui.invalidate();
				this.#tui.requestRender();
			} else {
				sync();
			}
		};

		sync();
		return { sync, focus, unfocus, isFocused, isDocked, dispose };
	}
}

export function getExistingRightDock(tui: TUI | null | undefined): RightDock | null {
	if (!hasViewportLayout(tui)) return null;
	const store = tui as unknown as Record<symbol, unknown>;
	const existing = store[DOCK_SYM] as (RightDock & { version?: unknown; disposed?: unknown }) | undefined;
	if (existing && existing.version === DOCK_VERSION && existing.disposed !== true) {
		return existing;
	}
	return null;
}

export function getOrCreateRightDock(tui: TUI | null | undefined): RightDock | null {
	if (!hasViewportLayout(tui)) return null;

	const store = tui as unknown as Record<symbol, unknown>;
	const existing = store[DOCK_SYM] as
		| (RightDock & { version?: unknown; disposed?: unknown; splitRoot?: unknown })
		| undefined;
	if (existing && existing.version === DOCK_VERSION && existing.disposed !== true) {
		const currentRoot = getLayoutRoot(tui);
		if (currentRoot && currentRoot !== existing.splitRoot) {
			existing.reattach(currentRoot);
		}
		return existing;
	}

	let originalRoot = getLayoutRoot(tui);
	if (existing && originalRoot && originalRoot === existing.splitRoot) {
		const center = readLayoutNode(existing.splitRoot)?.entries?.[1]?.component;
		if (center && typeof center === "object" && typeof (center as Partial<Component>).render === "function") {
			originalRoot = center as Component;
			setLayoutRoot(tui, originalRoot);
		}
	}
	if (!originalRoot) return null;

	const dock = new RightDock(tui, originalRoot);
	store[DOCK_SYM] = dock;
	return dock;
}
