import {
	type Component,
	Container,
	Markdown,
	Spacer,
	Text,
	type TuiMouseEvent,
	type TuiMouseEventResult,
	visibleWidth,
} from "@earendil-works/pi-tui";
import { transformDetailsMarkdown } from "../_shared/details-parser.ts";
import { createPanelTheme } from "../_shared/panel-theme.ts";
import { isActionCardConfirmationStub } from "./recovery.ts";

export type GeminiWebActionId = "reload" | "status" | "chats" | "open" | "save" | "config";

export interface GeminiWebActionBarState {
	running: boolean;
	syncing: boolean;
	hasChat: boolean;
}

export interface GeminiWebActionBarOptions {
	getTheme: () => unknown;
	getState: () => GeminiWebActionBarState;
	onAction: (action: GeminiWebActionId) => void;
}

export interface RecoveredMessageLike {
	content?: unknown;
	details?: unknown;
}

export interface RecoveredMessageRenderOptions {
	expanded?: boolean;
	outputPad?: number;
}

export interface RecoveredThemeLike {
	fg(color: string, text: string): string;
	bg(color: string, text: string): string;
	bold?(text: string): string;
}

interface ActionHitTarget {
	startCol: number;
	endCol: number;
	action: GeminiWebActionId;
}

export function extractRecoveredContentText(content: unknown): string {
	if (typeof content === "string") return content;
	if (!Array.isArray(content)) return "";
	const parts: string[] = [];
	for (const block of content) {
		if (!block || typeof block !== "object") continue;
		const rec = block as Record<string, unknown>;
		if (rec.type === "text" && typeof rec.text === "string" && rec.text.length > 0) {
			parts.push(rec.text);
		}
	}
	return parts.join("\n");
}

export function renderRecoveredGeminiWebMessage(
	message: RecoveredMessageLike,
	options: RecoveredMessageRenderOptions | undefined,
	theme: RecoveredThemeLike,
): Container {
	const details =
		message.details && typeof message.details === "object" && !Array.isArray(message.details)
			? (message.details as Record<string, unknown>)
			: {};
	const isUser = details.role === "user";
	const fromTracker = details.source === "tracker";
	const outputPad =
		typeof options?.outputPad === "number" && Number.isFinite(options.outputPad)
			? Math.max(0, Math.floor(options.outputPad))
			: 1;
	const body = extractRecoveredContentText(message.content);
	const mdTheme = createPanelTheme(theme).buildMarkdownTheme();
	const container = new Container();

	if (!isUser && isActionCardConfirmationStub(body)) {
		container.addChild(new Text(theme.fg("dim", "· Gemini Web auto-allowed action"), outputPad, 0));
		return container;
	}

	const cidPart = typeof details.cid === "string" && details.cid.trim() ? ` · ${details.cid.trim()}` : "";

	if (isUser) {
		const header = `${theme.fg("dim", "Gemini Web user prompt")}${cidPart ? theme.fg("dim", cidPart) : ""}`;
		container.addChild(new Text(header, outputPad, 0));
		if (body) {
			container.addChild(
				new Markdown(
					body,
					outputPad,
					1,
					mdTheme,
					{
						color: (text) => theme.fg("userMessageText", text),
						bgColor: (text) => theme.bg("userMessageBg", text),
					},
					{
						preserveOrderedListMarkers: true,
						preserveBackslashEscapes: true,
					},
				),
			);
		}
		return container;
	}

	const label = fromTracker ? "Gemini Web recovered output (local tracker — partial)" : "Gemini Web recovered turn";
	const header = `${theme.fg("muted", label)}${cidPart ? theme.fg("dim", cidPart) : ""}`;
	container.addChild(new Text(header, outputPad, 0));
	if (body) {
		const expanded = Boolean(options?.expanded);
		container.addChild(new Spacer(1));
		container.addChild(
			new Markdown(body, outputPad, 0, mdTheme, undefined, {
				transform: (raw) =>
					transformDetailsMarkdown(raw, {
						isExpanded: () => expanded,
						hint: "",
					}).markdown,
			}),
		);
	}
	return container;
}

export class GeminiWebActionBar implements Component {
	#getTheme: () => unknown;
	#getState: () => GeminiWebActionBarState;
	#onAction: (action: GeminiWebActionId) => void;
	#hitTargets: ActionHitTarget[] = [];

	constructor(opts: GeminiWebActionBarOptions) {
		this.#getTheme = opts.getTheme;
		this.#getState = opts.getState;
		this.#onAction = opts.onAction;
	}

	invalidate(): void {}

	handleMouse(event: TuiMouseEvent): TuiMouseEventResult | undefined {
		if (event.type !== "click" || event.button !== "left" || (event.clickCount ?? 1) !== 1 || event.y !== 0) {
			return undefined;
		}
		const hit = this.#hitTargets.find((target) => event.x >= target.startCol && event.x < target.endCol);
		if (!hit) return undefined;
		this.#onAction(hit.action);
		return { handled: true, render: true };
	}

	render(width: number): string[] {
		const maxW = Math.max(1, Math.floor(width));
		const pt = createPanelTheme(this.#getTheme());
		const state = this.#getState();
		const hitTargets: ActionHitTarget[] = [];

		const prefix = state.syncing
			? pt.fg("active", "Web · syncing", { bold: true })
			: state.running
				? pt.fg("warning", "Web · running", { bold: true })
				: pt.fg("muted", "Web");

		let line = " ";
		let col = 1;
		const prefixW = visibleWidth(prefix);
		if (col + prefixW <= maxW) {
			line += prefix;
			col += prefixW;
		}

		const chips: ReadonlyArray<{ id: GeminiWebActionId; key: string; label: string; dim?: boolean }> = [
			{ id: "reload", key: "r", label: state.syncing ? "Syncing…" : "Reload" },
			{ id: "status", key: "t", label: state.running ? "Status ●" : "Status" },
			{ id: "chats", key: "w", label: "Chats" },
			{ id: "open", key: "o", label: "Open", dim: !state.hasChat },
			{ id: "save", key: "e", label: "Save", dim: !state.hasChat },
			{ id: "config", key: "g", label: "Config" },
		];

		const sep = pt.fg("faint", " · ");
		const sepW = visibleWidth(sep);

		for (const chip of chips) {
			const chipText = `${pt.fg("active", `[${chip.key}]`, { bold: true })} ${pt.fg(chip.dim ? "muted" : "text", chip.label)}`;
			const chipW = visibleWidth(chipText);
			if (col + sepW + chipW > maxW) {
				break;
			}
			line += sep;
			col += sepW;
			hitTargets.push({ startCol: col, endCol: col + chipW, action: chip.id });
			line += chipText;
			col += chipW;
		}

		const hintText = "Alt+Space";
		const hintW = hintText.length;
		if (maxW - col >= hintW + 2) {
			line += " ".repeat(maxW - col - hintW);
			line += pt.fg("faint", hintText);
		}

		this.#hitTargets = hitTargets;
		return [line];
	}
}
