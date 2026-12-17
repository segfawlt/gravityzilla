import type { ExtensionAPI, ExtensionContext, Theme } from "@earendil-works/pi-coding-agent";
import {
	type Component,
	decodePrintableKey,
	Editor,
	isKeyRelease,
	type TUI,
	truncateToWidth,
} from "@earendil-works/pi-tui";
import { getFocusedComponent } from "../_shared/pi-tui-adapter.ts";
import {
	type BallotActionItem,
	type BallotOffer,
	buildActionItems,
	extractPureAssistantText,
	parseBallotOffer,
} from "./parser.ts";

const WIDGET_KEY = "ballot";

interface OverlayCapableTui {
	hasOverlay?: () => boolean;
}

function isMainEditorFocused(tui: TUI | null): boolean {
	if (!tui) return true;
	const withOverlay = tui as unknown as OverlayCapableTui;
	if (typeof withOverlay.hasOverlay === "function" && withOverlay.hasOverlay()) {
		return false;
	}
	const focused = getFocusedComponent(tui);
	if (!focused) return true;
	if (focused instanceof Editor) {
		return !focused.capturesViewportInput;
	}
	if (focused.capturesViewportInput) {
		return false;
	}
	const maybeEditor = focused as { setText?: unknown; getText?: unknown };
	return typeof maybeEditor.setText === "function" && typeof maybeEditor.getText === "function";
}

function renderBallotLines(
	offer: BallotOffer,
	actions: readonly BallotActionItem[],
	theme: Theme,
	width: number,
): string[] {
	const safeWidth = Math.max(24, width);
	const lines: string[] = [];

	const titleHeader = `${theme.fg("accent", "◆")} ${theme.bold(offer.title)} ${theme.fg("dim", `(1-${String(actions.length)} when prompt empty · /ballot dismiss)`)}`;
	lines.push(truncateToWidth(titleHeader, safeWidth));

	if (offer.why) {
		lines.push(truncateToWidth(`  ${theme.fg("muted", `Why: ${offer.why}`)}`, safeWidth));
	}

	for (const item of actions) {
		const keyTag = item.picked
			? theme.fg("accent", `[${item.keyDigit}] ★`)
			: theme.fg("muted", `[${item.keyDigit}]  `);
		const body =
			item.kind === "prefill" ? theme.fg("dim", item.label) : item.picked ? theme.bold(item.label) : item.label;
		lines.push(truncateToWidth(`  ${keyTag} ${body}`, safeWidth));
	}

	return lines;
}

function resolveOfferFromBranchEntries(entries: readonly unknown[]): BallotOffer | null {
	const assistantTexts: string[] = [];
	for (let i = entries.length - 1; i >= 0; i--) {
		const entry = entries[i] as { type?: unknown; message?: unknown } | undefined;
		if (entry?.type !== "message" || !entry.message || typeof entry.message !== "object") {
			continue;
		}
		const msg = entry.message as { role?: unknown };
		if (msg.role !== "assistant") {
			break;
		}
		const { text, hasToolCalls } = extractPureAssistantText(entry.message);
		if (hasToolCalls) {
			break;
		}
		if (text.trim()) {
			assistantTexts.push(text);
		}
		if (assistantTexts.length >= 2) break;
	}

	for (const candidate of assistantTexts) {
		const parsed = parseBallotOffer(candidate);
		if (parsed) return parsed;
	}
	return null;
}

export default function ballotExtension(pi: ExtensionAPI): void {
	let enabled = true;
	let activeOffer: BallotOffer | null = null;
	let activeActions: BallotActionItem[] = [];
	let lastSentOffer: BallotOffer | null = null;
	let latestCtx: ExtensionContext | null = null;
	let attachedTui: TUI | null = null;
	let unsubscribeInput: (() => void) | null = null;

	const syncWidget = (ctx: ExtensionContext): void => {
		if (!ctx.hasUI || ctx.mode !== "tui") return;
		if (!enabled || !activeOffer || activeActions.length === 0) {
			ctx.ui.setWidget(WIDGET_KEY, undefined);
			return;
		}
		const snapshotOffer = activeOffer;
		const snapshotActions = activeActions;
		ctx.ui.setWidget(
			WIDGET_KEY,
			(tui, theme): Component => {
				attachedTui = tui;
				return {
					render(width: number): readonly string[] {
						return renderBallotLines(snapshotOffer, snapshotActions, theme, width);
					},
					invalidate(): void {},
				};
			},
			{ placement: "aboveEditor" },
		);
	};

	const setOffer = (ctx: ExtensionContext, next: BallotOffer | null): void => {
		activeOffer = next;
		activeActions = next ? buildActionItems(next) : [];
		syncWidget(ctx);
	};

	const applyAction = (ctx: ExtensionContext, item: BallotActionItem): void => {
		const prev = activeOffer;
		setOffer(ctx, null);
		if (item.kind === "prefill") {
			ctx.ui.setEditorText(item.payload);
			return;
		}
		lastSentOffer = prev;
		pi.sendUserMessage(item.payload);
	};

	const ensureInputSubscription = (ctx: ExtensionContext): void => {
		if (unsubscribeInput || ctx.mode !== "tui" || !ctx.hasUI) return;
		if (typeof ctx.ui.onTerminalInput !== "function") return;

		unsubscribeInput = ctx.ui.onTerminalInput((data: string) => {
			const curCtx = latestCtx ?? ctx;
			if (!enabled || !activeOffer || activeActions.length === 0) return undefined;
			if (curCtx.mode !== "tui" || !curCtx.hasUI || !curCtx.isIdle()) return undefined;
			if (!isMainEditorFocused(attachedTui)) return undefined;
			if (curCtx.ui.getEditorText() !== "") return undefined;
			if (isKeyRelease(data)) return undefined;

			const printable = decodePrintableKey(data) ?? (data.length === 1 ? data : undefined);
			if (printable?.length !== 1 || printable < "1" || printable > "9") {
				return undefined;
			}
			const matched = activeActions.find((item) => item.keyDigit === printable);
			if (!matched) return undefined;

			applyAction(curCtx, matched);
			return { consume: true };
		});
	};

	const syncFromBranch = (ctx: ExtensionContext): void => {
		const branch = ctx.sessionManager.getBranch();
		const restored = resolveOfferFromBranchEntries(branch);
		setOffer(ctx, restored);
	};

	pi.registerCommand("ballot", {
		description: "Pick or toggle Ballot decision card (/ballot [dismiss | on | off | 1-9])",
		handler: async (args, ctx) => {
			latestCtx = ctx;
			const sub = (args ?? "").trim().toLowerCase();
			if (sub === "off" || sub === "disable") {
				enabled = false;
				syncWidget(ctx);
				ctx.ui.notify("Ballot decision cards disabled for this session.", "info");
				return;
			}
			if (sub === "on" || sub === "enable") {
				enabled = true;
				syncFromBranch(ctx);
				ctx.ui.notify("Ballot decision cards enabled.", "info");
				return;
			}
			if (sub === "dismiss" || sub === "hide" || sub === "clear") {
				setOffer(ctx, null);
				return;
			}
			if (/^[1-9]$/.test(sub) && activeOffer) {
				const hit = activeActions.find((a) => a.keyDigit === sub);
				if (hit) {
					applyAction(ctx, hit);
					return;
				}
			}
			if (!activeOffer || activeActions.length === 0) {
				ctx.ui.notify("No active Decision or Next offer in the latest reply.", "info");
				return;
			}
			const labels = activeActions.map((item) => `[${item.keyDigit}] ${item.picked ? "★ " : ""}${item.label}`);
			const chosen = await ctx.ui.select(activeOffer.title, labels);
			if (!chosen) return;
			const idx = labels.indexOf(chosen);
			const pickedAction = idx >= 0 ? activeActions[idx] : undefined;
			if (pickedAction) {
				applyAction(ctx, pickedAction);
			}
		},
	});

	pi.on("session_start", (_event, ctx) => {
		latestCtx = ctx;
		lastSentOffer = null;
		ensureInputSubscription(ctx);
		syncFromBranch(ctx);
	});

	pi.on("session_tree", (_event, ctx) => {
		latestCtx = ctx;
		lastSentOffer = null;
		ensureInputSubscription(ctx);
		syncFromBranch(ctx);
	});

	pi.on("input", (event, ctx) => {
		latestCtx = ctx;
		if (event.source === "interactive" && activeOffer) {
			lastSentOffer = activeOffer;
			setOffer(ctx, null);
		}
		return { action: "continue" };
	});

	pi.on("agent_end", (event, ctx) => {
		latestCtx = ctx;
		ensureInputSubscription(ctx);

		const turnMessages = Array.isArray(event?.messages) ? event.messages : [];
		let offer: BallotOffer | null = null;
		let sawAssistantReply = false;

		for (let i = turnMessages.length - 1; i >= 0; i--) {
			const msg = turnMessages[i];
			const { text, hasToolCalls } = extractPureAssistantText(msg);
			if (hasToolCalls) break;
			if (text.trim()) {
				sawAssistantReply = true;
				offer = parseBallotOffer(text);
				if (offer) break;
			}
		}

		if (!offer) {
			offer = resolveOfferFromBranchEntries(ctx.sessionManager.getBranch());
		}

		if (!offer && !sawAssistantReply && lastSentOffer) {
			setOffer(ctx, lastSentOffer);
			return;
		}

		lastSentOffer = null;
		setOffer(ctx, offer);
	});

	pi.on("session_shutdown", () => {
		if (unsubscribeInput) {
			unsubscribeInput();
			unsubscribeInput = null;
		}
		activeOffer = null;
		activeActions = [];
		lastSentOffer = null;
		latestCtx = null;
		attachedTui = null;
	});
}
