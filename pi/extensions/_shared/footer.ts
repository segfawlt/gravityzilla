import { truncateToWidth, visibleWidth } from "@earendil-works/pi-tui";
import { type AcpBridgeState, getAcpBridgeState } from "./acp-bridge.ts";

const FOOTER_SLOTS_SYM = Symbol.for("pi.extensions.footerSlots.v1");
const FOOTER_SNAPSHOT_SYM = Symbol.for("pi.extensions.footerSnapshot.v1");

export type FooterSlotSide = "left" | "right";

export interface FooterThemeLike {
	fg(color: string, text: string): string;
}

export interface FooterSnapshot {
	provider: string;
	modelId: string;
	modelName: string;
	modelReasoning: boolean;
	thinkingLevel: string;
	agyMode: string;
	wantedMode: string;
	cid: string | null;
	connected: boolean;
	gitBranch: string | null;
	piCtxText: string;
	compactThreshold: number;
	tokens: number | null;
	isPostCompactStale: boolean;
	updatedAt: number;
}

export interface FooterSlotRenderContext {
	width: number;
	snapshot: FooterSnapshot;
	theme: FooterThemeLike;
}

export interface FooterSlot {
	id: string;
	side: FooterSlotSide;
	priority: number;
	render: (ctx: FooterSlotRenderContext) => string;
}

interface StoredFooterSlot extends FooterSlot {
	order: number;
}

interface FooterSlotRegistry {
	seq: number;
	slots: Map<string, StoredFooterSlot>;
}

function getRegistry(): FooterSlotRegistry {
	const g = globalThis as Record<symbol, unknown>;
	let reg = g[FOOTER_SLOTS_SYM] as FooterSlotRegistry | undefined;
	if (!reg) {
		reg = { seq: 0, slots: new Map() };
		g[FOOTER_SLOTS_SYM] = reg;
	}
	return reg;
}

export function createDefaultFooterSnapshot(): FooterSnapshot {
	const acp = getAcpBridgeState();
	return {
		provider: "",
		modelId: "",
		modelName: "",
		modelReasoning: false,
		thinkingLevel: "",
		agyMode: acp.mode ?? "",
		wantedMode: acp.wantedMode ?? "",
		cid: acp.cid,
		connected: acp.connected,
		gitBranch: null,
		piCtxText: "",
		compactThreshold: acp.compactState.thresholdTokens,
		tokens: null,
		isPostCompactStale: acp.compactState.stale,
		updatedAt: 0,
	};
}

export function getFooterSnapshot(): FooterSnapshot {
	const g = globalThis as Record<symbol, unknown>;
	const existing = g[FOOTER_SNAPSHOT_SYM] as FooterSnapshot | undefined;
	if (existing) return existing;
	const fresh = createDefaultFooterSnapshot();
	g[FOOTER_SNAPSHOT_SYM] = fresh;
	return fresh;
}

export function updateFooterSnapshot(
	patch: Partial<FooterSnapshot>,
	acpState?: AcpBridgeState,
): { snapshot: FooterSnapshot; changed: boolean } {
	const prev = getFooterSnapshot();
	const acp = acpState ?? getAcpBridgeState();
	const next: FooterSnapshot = {
		...prev,
		agyMode: patch.agyMode !== undefined ? patch.agyMode : (acp.mode ?? prev.agyMode),
		wantedMode: patch.wantedMode !== undefined ? patch.wantedMode : (acp.wantedMode ?? prev.wantedMode),
		cid: patch.cid !== undefined ? patch.cid : acp.cid,
		connected: patch.connected !== undefined ? patch.connected : acp.connected,
		compactThreshold:
			patch.compactThreshold !== undefined ? patch.compactThreshold : acp.compactState.thresholdTokens,
		isPostCompactStale: patch.isPostCompactStale !== undefined ? patch.isPostCompactStale : acp.compactState.stale,
		...patch,
	};

	const changed =
		prev.provider !== next.provider ||
		prev.modelId !== next.modelId ||
		prev.modelName !== next.modelName ||
		prev.modelReasoning !== next.modelReasoning ||
		prev.thinkingLevel !== next.thinkingLevel ||
		prev.agyMode !== next.agyMode ||
		prev.wantedMode !== next.wantedMode ||
		prev.cid !== next.cid ||
		prev.connected !== next.connected ||
		prev.gitBranch !== next.gitBranch ||
		prev.piCtxText !== next.piCtxText ||
		prev.compactThreshold !== next.compactThreshold ||
		prev.tokens !== next.tokens ||
		prev.isPostCompactStale !== next.isPostCompactStale;

	if (changed) {
		next.updatedAt = patch.updatedAt ?? Date.now();
		(globalThis as Record<symbol, unknown>)[FOOTER_SNAPSHOT_SYM] = next;
	}
	return { snapshot: changed ? next : prev, changed };
}

export function resetFooterSnapshot(): FooterSnapshot {
	const fresh = createDefaultFooterSnapshot();
	(globalThis as Record<symbol, unknown>)[FOOTER_SNAPSHOT_SYM] = fresh;
	return fresh;
}

export function registerFooterSlot(slot: FooterSlot): () => void {
	const reg = getRegistry();
	const prev = reg.slots.get(slot.id);
	const order = prev ? prev.order : ++reg.seq;
	const entry: StoredFooterSlot = { ...slot, order };
	reg.slots.set(slot.id, entry);
	return () => {
		const current = reg.slots.get(slot.id);
		if (current === entry) {
			reg.slots.delete(slot.id);
		}
	};
}

export function unregisterFooterSlot(id: string): boolean {
	return getRegistry().slots.delete(id);
}

export function clearFooterSlots(): void {
	getRegistry().slots.clear();
}

export function getFooterSlots(side?: FooterSlotSide): readonly FooterSlot[] {
	const reg = getRegistry();
	const all = [...reg.slots.values()];
	const filtered = side ? all.filter((s) => s.side === side) : all;
	filtered.sort((a, b) => a.priority - b.priority || a.order - b.order);
	return filtered;
}

const IDENTITY_THEME: FooterThemeLike = {
	fg: (_color, text) => text,
};

function evalSide(slots: readonly FooterSlot[], ctx: FooterSlotRenderContext, separator: string): string {
	const parts: string[] = [];
	for (const slot of slots) {
		try {
			const rendered = slot.render(ctx);
			if (rendered) parts.push(rendered);
		} catch {
			// Skip throwing slots so footer rendering remains resilient.
		}
	}
	return parts.join(separator);
}

export interface RenderFooterOptions {
	width: number;
	snapshot?: FooterSnapshot;
	theme?: FooterThemeLike;
	separator?: string;
	leftFallback?: string;
	rightFallback?: string;
}

/**
 * Pure, read-only footer renderer reading cached `FooterSnapshot` + registered slots.
 */
export function renderFooterLine(opts: RenderFooterOptions): string {
	const barWidth = Math.max(0, Math.floor(opts.width));
	if (barWidth === 0) return "";
	const snapshot = opts.snapshot ?? getFooterSnapshot();
	const theme = opts.theme ?? IDENTITY_THEME;
	const separator = opts.separator ?? " · ";
	const ctx: FooterSlotRenderContext = { width: barWidth, snapshot, theme };

	const leftSlots = getFooterSlots("left");
	const rightSlots = getFooterSlots("right");

	const left = leftSlots.length > 0 ? evalSide(leftSlots, ctx, separator) : (opts.leftFallback ?? "");
	const right = rightSlots.length > 0 ? evalSide(rightSlots, ctx, separator) : (opts.rightFallback ?? "");

	if (left && right && visibleWidth(left) + 2 + visibleWidth(right) <= barWidth) {
		const gap = barWidth - visibleWidth(left) - visibleWidth(right);
		return truncateToWidth(`${left}${" ".repeat(gap)}${right}`, barWidth);
	}
	if (!left && right) {
		return truncateToWidth(right, barWidth);
	}
	return truncateToWidth(left, barWidth);
}
