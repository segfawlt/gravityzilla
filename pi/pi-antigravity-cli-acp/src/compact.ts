import { CustomEditor, type ExtensionAPI, type ExtensionContext } from "@earendil-works/pi-coding-agent";
import type { EditorComponent } from "@earendil-works/pi-tui";

import { type Antigravity, selected } from "./antigravity.ts";

type EditorFactory = NonNullable<ReturnType<ExtensionContext["ui"]["getEditorComponent"]>>;
type SubmitHandler = ((text: string) => void) | undefined;

export function parseCompactInput(rawText: string): string | undefined {
	const text = rawText.trim();
	if (text === "/compact") return "/compact";
	if (!text.startsWith("/compact ")) return undefined;
	const focus = text.slice("/compact ".length).trim();
	return focus ? `/compact ${focus}` : "/compact";
}

const installedInterceptors = new WeakMap<EditorComponent, Set<(text: string) => boolean>>();

export function wrapEditorSubmit<T extends EditorComponent>(editor: T, intercept: (text: string) => boolean): T {
	let seen = installedInterceptors.get(editor);
	if (seen?.has(intercept)) return editor;
	if (!seen) {
		seen = new Set();
		installedInterceptors.set(editor, seen);
	}
	seen.add(intercept);
	const existing = Object.getOwnPropertyDescriptor(editor, "onSubmit");
	const hasAccessor = existing !== undefined && (existing.get !== undefined || existing.set !== undefined);
	let downstream: SubmitHandler = hasAccessor ? undefined : editor.onSubmit;
	const wrapped = (text: string) => {
		if (intercept(text)) return;
		const next = hasAccessor ? (existing.get?.call(editor) as SubmitHandler) : downstream;
		next?.(text);
	};
	Object.defineProperty(editor, "onSubmit", {
		configurable: true,
		enumerable: true,
		get: () => wrapped,
		set: (handler: SubmitHandler) => {
			if (hasAccessor) existing.set?.call(editor, handler);
			else downstream = handler;
		},
	});
	return editor;
}

export function createCompactForwarder(
	pi: ExtensionAPI,
	link: Antigravity,
): { sync(ctx: ExtensionContext): void; reset(): void } {
	let activeCtx: ExtensionContext | undefined;
	const wrappedFactories = new WeakSet<EditorFactory>();

	const tryForward = (editor: EditorComponent, rawText: string): boolean => {
		const message = parseCompactInput(rawText);
		if (message === undefined) return false;
		const ctx = activeCtx;
		if (!ctx || !selected(ctx)) return false;
		const liveCommands = link.live?.session.commands;
		if (liveCommands !== undefined && !liveCommands.some((command) => command.name === "compact")) {
			ctx.ui.notify("This Antigravity agent does not support /compact.", "warning");
			return true;
		}
		editor.addToHistory?.(rawText.trim());
		pi.sendUserMessage(message, ctx.isIdle() ? {} : { deliverAs: "followUp" });
		return true;
	};

	return {
		sync(ctx: ExtensionContext): void {
			activeCtx = ctx;
			if (!ctx.hasUI) return;
			const current = ctx.ui.getEditorComponent();
			if (current !== undefined && wrappedFactories.has(current)) return;
			const priorFactory = current;
			const factory: EditorFactory = (tui, theme, keybindings) => {
				const editor = priorFactory
					? priorFactory(tui, theme, keybindings)
					: new CustomEditor(tui, theme, keybindings, { embedWorkingStatus: true });
				return wrapEditorSubmit(editor, (text) => tryForward(editor, text));
			};
			wrappedFactories.add(factory);
			ctx.ui.setEditorComponent(factory);
		},
		reset(): void {
			activeCtx = undefined;
		},
	};
}
