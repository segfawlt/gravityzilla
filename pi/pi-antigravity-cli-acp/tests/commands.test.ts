import {
	CustomEditor,
	type ExtensionAPI,
	type ExtensionContext,
	type KeybindingsManager,
} from "@earendil-works/pi-coding-agent";
import type { EditorComponent, EditorTheme, TUI } from "@earendil-works/pi-tui";
import { expect, test, vi } from "vitest";

import type { Antigravity } from "../src/antigravity.ts";
import { createCompactForwarder, parseCompactInput, wrapEditorSubmit } from "../src/compact.ts";
import { fakeUi, said, start, texts } from "./support/pi.ts";

type EditorFactory = NonNullable<ReturnType<ExtensionContext["ui"]["getEditorComponent"]>>;

const completions = async (session: Awaited<ReturnType<typeof start>>["session"], prefix: string) =>
	session.extensionRunner.getCommand("agy")?.getArgumentCompletions?.(prefix);

test("the agent's own commands complete under /agy and run as an ordinary prompt", async () => {
	const { session, stop, assistants } = await start();
	await session.prompt("hello");
	expect(await completions(session, "go")).toStrictEqual([
		{ value: "goal", label: "goal", description: "Run until the goal is done. (the goal)" },
	]);
	await session.prompt("/agy goal ship it");
	await vi.waitFor(() => expect(said(assistants().at(-1))).toBe("echo: /goal ship it"));
	const log = await stop();
	expect(log.prompts.at(-1)).toStrictEqual([{ type: "text", text: "/goal ship it" }]);
});

test("the agent's commands are known in the next Pi session before any message", async () => {
	const first = await start();
	await first.session.prompt("hello");
	await first.stop();
	const { session } = await start({ home: first.home });
	expect(await completions(session, "comp")).toStrictEqual([
		{ value: "compact", label: "compact", description: "Compact the conversation now." },
	]);
});

test("an agent command needs an antigravity model selected", async () => {
	const { ui, notes } = fakeUi();
	const { session, stop } = await start({ ui });
	await session.prompt("hello");
	const other = session.modelRuntime.getModel("other", "other-model");
	expect.assert(other);
	await session.setModel(other);
	await session.prompt("/agy goal ship it");
	expect(notes().at(-1)).toBe(
		"warning: /agy goal runs in the Antigravity agent. Select an antigravity model with /model first.",
	);
	expect((await stop()).prompts.length).toBe(1);
});

test("an agent command named like an /agy subcommand is not offered under /agy", async () => {
	const { session } = await start();
	await session.prompt("hello");
	const offered = await completions(session, "");
	const statuses = offered?.filter((option) => option.value === "status") ?? [];
	expect(statuses, "only /agy's own status, without the agent's description").toStrictEqual([
		{ value: "status", label: "status" },
	]);
});

test("/agy with a name only an object has, like constructor, shows the usage", async () => {
	const { ui, notes } = fakeUi();
	const { session } = await start({ ui });
	for (const name of ["constructor", "__proto__", "toString"]) {
		await session.prompt(`/agy ${name}`);
		expect(notes().at(-1), name).toMatch(/^warning: Usage: \/agy status/);
	}
});

function createEditorHost() {
	let factory: EditorFactory | undefined;
	const setCalls: (EditorFactory | undefined)[] = [];
	const tui = { requestRender() {}, terminal: { rows: 24, columns: 80 } } as unknown as TUI;
	const theme: EditorTheme = {
		borderColor: (s) => s,
		selectList: {
			selectedPrefix: (s) => s,
			selectedText: (s) => s,
			description: (s) => s,
			scrollInfo: (s) => s,
			noMatch: (s) => s,
		},
	};
	const keybindings = { matches: () => false } as unknown as KeybindingsManager;
	return {
		setCalls,
		getFactory: () => factory,
		setFactory(next: EditorFactory | undefined) {
			factory = next;
		},
		ui: {
			getEditorComponent: () => factory,
			setEditorComponent(next: EditorFactory | undefined) {
				setCalls.push(next);
				factory = next;
			},
		},
		build() {
			expect.assert(factory);
			return factory(tui, theme, keybindings);
		},
	};
}

function fakeEditor(): EditorComponent & { history: string[] } {
	const history: string[] = [];
	return {
		history,
		getText: () => "",
		setText: () => {},
		handleInput: () => {},
		render: () => [],
		invalidate: () => {},
		addToHistory(text: string) {
			history.push(text);
		},
	};
}

test("parseCompactInput handles bare, spaced, focused, multiline, and non-compact inputs", () => {
	expect(parseCompactInput("/compact")).toBe("/compact");
	expect(parseCompactInput("  /compact   ")).toBe("/compact");
	expect(parseCompactInput("/compact focus on tests")).toBe("/compact focus on tests");
	expect(parseCompactInput("/compact   keep auth  ")).toBe("/compact keep auth");
	expect(parseCompactInput("/compact keep\nline 2")).toBe("/compact keep\nline 2");
	expect(parseCompactInput("/compact-foo")).toBeUndefined();
	expect(parseCompactInput("/agy compact")).toBeUndefined();
	expect(parseCompactInput("explain /compact")).toBeUndefined();
	expect(parseCompactInput("")).toBeUndefined();
});

test("wrapEditorSubmit chains both plain data properties and existing accessor descriptors", () => {
	const plain = fakeEditor();
	const plainDownstream = vi.fn<(text: string) => void>();
	wrapEditorSubmit(plain, (text) => text === "stop");
	plain.onSubmit?.("ignored-when-unset");
	plain.onSubmit = plainDownstream;
	plain.onSubmit?.("stop");
	plain.onSubmit?.("pass");
	expect(plainDownstream.mock.calls).toStrictEqual([["pass"]]);

	const chained = fakeEditor();
	const outer = vi.fn<(text: string) => void>();
	const innerIntercept = vi.fn((text: string) => text === "inner");
	const outerIntercept = vi.fn((text: string) => text === "outer");
	wrapEditorSubmit(chained, innerIntercept);
	wrapEditorSubmit(chained, outerIntercept);
	chained.onSubmit = outer;
	chained.onSubmit?.("outer");
	chained.onSubmit?.("inner");
	chained.onSubmit?.("both");
	expect(innerIntercept.mock.calls).toStrictEqual([["inner"], ["both"]]);
	expect(outerIntercept.mock.calls).toStrictEqual([["outer"], ["inner"], ["both"]]);
	expect(outer.mock.calls).toStrictEqual([["both"]]);
});

test("plain /compact and /compact <focus> forward to Antigravity through CustomEditor with embedWorkingStatus", async () => {
	const host = createEditorHost();
	const { ui } = fakeUi();
	const { session, stop, assistants } = await start({ ui: { ...ui, ...host.ui } });
	expect(host.setCalls.length).toBe(1);

	const editor = host.build();
	expect(editor).toBeInstanceOf(CustomEditor);
	expect((editor as CustomEditor).embedWorkingStatus).toBe(true);
	const addToHistory = vi.spyOn(editor, "addToHistory");
	const downstream = vi.fn<(text: string) => void>();
	editor.onSubmit = downstream;

	editor.onSubmit?.("/compact");
	await vi.waitFor(() => expect(said(assistants().at(-1))).toBe("echo: /compact"));

	editor.onSubmit?.("  /compact   focus on tests  ");
	await vi.waitFor(() => expect(said(assistants().at(-1))).toBe("echo: /compact focus on tests"));

	expect(addToHistory.mock.calls).toStrictEqual([["/compact"], ["/compact   focus on tests"]]);
	expect(downstream).not.toHaveBeenCalled();

	editor.onSubmit?.("hello");
	editor.onSubmit?.("/compact-foo");
	expect(downstream.mock.calls).toStrictEqual([["hello"], ["/compact-foo"]]);

	const other = session.modelRuntime.getModel("other", "other-model");
	expect.assert(other);
	await session.setModel(other);
	editor.onSubmit?.("/compact focus");
	expect(downstream.mock.calls).toStrictEqual([["hello"], ["/compact-foo"], ["/compact focus"]]);

	const original = session.modelRuntime.getModel("antigravity", "default");
	expect.assert(original);
	await session.setModel(original);
	expect(host.setCalls.length, "sync must not reinstall the same factory").toBe(1);

	const log = await stop();
	expect(log.prompts.map((prompt) => texts(prompt))).toStrictEqual([["/compact"], ["/compact focus on tests"]]);
});

test("plain /compact typed while Antigravity is busy queues as follow-up without aborting the turn", async () => {
	const host = createEditorHost();
	const { ui } = fakeUi();
	const gate = Promise.withResolvers<string | undefined>();
	const asked = Promise.withResolvers<void>();
	const { session, stop, assistants } = await start({
		ui: {
			...ui,
			...host.ui,
			select: () => {
				asked.resolve();
				return gate.promise;
			},
		},
	});
	const editor = host.build();
	const downstream = vi.fn<(text: string) => void>();
	editor.onSubmit = downstream;

	const firstTurn = session.prompt("gated title");
	await asked.promise;
	expect(session.isIdle).toBe(false);

	editor.onSubmit?.("/compact after turn");
	expect(downstream).not.toHaveBeenCalled();

	gate.resolve("Allow");
	await firstTurn;
	await vi.waitFor(() => expect(said(assistants().at(-1))).toBe("echo: /compact after turn"));

	const log = await stop();
	expect(log.cancels).toBe(0);
	expect(log.prompts.map((prompt) => texts(prompt))).toStrictEqual([["gated title"], ["/compact after turn"]]);
});

test("compact forwarder warns when compact is missing, wraps prior editors, and reinstalls after reload", () => {
	const host = createEditorHost();
	const priorEditor = fakeEditor();
	const priorFactory: EditorFactory = () => priorEditor;
	host.setFactory(priorFactory);

	const sendUserMessage = vi.fn();
	const notify = vi.fn();
	const pi = { sendUserMessage } as unknown as ExtensionAPI;
	const link = {
		live: { session: { commands: [{ name: "goal", description: "Goal" }] } },
	} as unknown as Antigravity;
	const ctx = {
		hasUI: true,
		model: { provider: "antigravity" },
		isIdle: () => true,
		ui: { ...host.ui, notify },
	} as unknown as ExtensionContext;

	const forwarder = createCompactForwarder(pi, link);
	forwarder.sync(ctx);
	const wrapped = host.build();
	expect(wrapped).toBe(priorEditor);

	const downstream = vi.fn<(text: string) => void>();
	wrapped.onSubmit = downstream;
	wrapped.onSubmit?.("/compact");
	expect(notify).toHaveBeenCalledWith("This Antigravity agent does not support /compact.", "warning");
	expect(sendUserMessage).not.toHaveBeenCalled();
	expect(downstream).not.toHaveBeenCalled();

	forwarder.reset();
	wrapped.onSubmit?.("/compact after reset");
	expect(downstream).toHaveBeenCalledWith("/compact after reset");

	host.setFactory(undefined);
	forwarder.sync(ctx);
	expect(host.getFactory()).toBeDefined();
	expect(host.setCalls.length).toBe(2);
});
