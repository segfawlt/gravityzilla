import assert from "node:assert/strict";
import test from "node:test";
import { Editor, stripTerminalSequences } from "@earendil-works/pi-tui";
import ballotExtension from "../index.ts";
import { buildActionItems, formatBallotRowAnswer, parseBallotOffer, swapVoice } from "../parser.ts";

test("swapVoice flips first and second person pronouns while preserving code, quotes, and Roman numerals", () => {
	assert.equal(
		swapVoice("I'll update your config and show you the diff"),
		"You'll update my config and show me the diff",
	);
	assert.equal(
		swapVoice('keep `my.config` and "I/O" in Phase I as you requested'),
		'keep `my.config` and "I/O" in Phase I as I requested',
	);
	assert.equal(swapVoice("run the suite in Wave I, then I commit"), "run the suite in Wave I, then you commit");
});

test("parseBallotOffer parses single GEMINI.md Decision table, ignores fenced/Tech-proof tables, and builds actions", () => {
	const reply = [
		"**TL;DR** — Split wave tasks by file ownership.",
		"",
		"## Decision 1 — Queue persistence layout",
		"",
		"| **#** | **option** | **tradeoff** |",
		"| --- | --- | --- |",
		"| **A** | Keep everything in memory | Fast, lost on crash |",
		"| **B** | Write SQLite WAL checkpoints for your workers | Durable, +40 lines |",
		"| **C** | Append NDJSON per wave | Simple, slower replay |",
		"",
		"**Recommend: B**",
		"- **Why:** Crash recovery matters on 15-minute runs.",
		"- **Gives up:** 40 extra lines.",
		"",
		'**Next:** say "go" and I\'ll implement the WAL store.',
		"",
		"<details>",
		"<summary>Tech proof</summary>",
		"",
		"## Decision 99 — Ignored internal proof table",
		"| **#** | **option** | **tradeoff** |",
		"| --- | --- | --- |",
		"| **Z** | Should never appear | Proof block |",
		"</details>",
	].join("\n");

	const offer = parseBallotOffer(reply);
	assert.ok(offer);
	assert.equal(offer.title, "Queue persistence layout?");
	assert.equal(offer.rows.length, 3);
	assert.deepEqual(
		offer.rows.map((r) => ({ id: r.id, picked: r.picked })),
		[
			{ id: "A", picked: false },
			{ id: "B", picked: true },
			{ id: "C", picked: false },
		],
	);
	assert.equal(offer.why, "Crash recovery matters on 15-minute runs.");
	assert.equal(offer.overridePrefix, "B");
	assert.equal(formatBallotRowAnswer(offer.rows[1]), "B: Write SQLite WAL checkpoints for my workers");

	const actions = buildActionItems(offer);
	assert.equal(actions.length, 4);
	assert.equal(actions[0].keyDigit, "1");
	assert.equal(actions[0].payload, "A: Keep everything in memory");
	assert.equal(actions[1].keyDigit, "2");
	assert.equal(actions[1].picked, true);
	assert.equal(actions[1].payload, "B: Write SQLite WAL checkpoints for my workers");
	assert.equal(actions[3].keyDigit, "4");
	assert.equal(actions[3].kind, "prefill");
	assert.equal(actions[3].payload, "B, but ");
});

test("parseBallotOffer handles multi-decision Picks + Next offers with 2 quick actions", () => {
	const reply = [
		"**TL;DR** — Two design forks before spec.",
		"",
		"## Decision 1 — Transport",
		"| **#** | **option** | **tradeoff** |",
		"| --- | --- | --- |",
		"| **A** | Unix socket | Linux only |",
		"| **B** | Stdio JSON-RPC | Portable |",
		"**Recommend: B**",
		"",
		"## Decision 2 — Retry cap",
		"| **#** | **option** | **tradeoff** |",
		"| --- | --- | --- |",
		"| **A** | 2 fix rounds | Lean |",
		"| **B** | 5 fix rounds | Costly |",
		"**Recommend: A**",
		"",
		"**Picks:** 1B, 2A",
		'**Next:** say "go" and I\'ll write `spec.md` for your repo.',
	].join("\n");

	const offer = parseBallotOffer(reply);
	assert.ok(offer);
	assert.equal(offer.rows.length, 0);
	assert.equal(offer.overridePrefix, "1B, 2A");
	assert.equal(offer.go, "1B, 2A, then write spec.md for my repo");

	const actions = buildActionItems(offer);
	assert.equal(actions.length, 2);
	assert.equal(actions[0].kind, "send");
	assert.equal(actions[0].payload, "1B, 2A, then write spec.md for my repo");
	assert.equal(actions[1].kind, "prefill");
	assert.equal(actions[1].payload, "1B, 2A, but ");
});

test("ballotExtension mounts aboveEditor widget, sends on digit 1..N when idle & empty, prefills override, and yields when editor non-empty or overlay active", async () => {
	const events = new Map();
	const commands = new Map();
	const sentMessages = [];
	let editorText = "";
	let widgetFactory = null;
	let widgetPlacement = null;
	let inputHandler = null;
	const idle = true;
	let overlayOpen = false;

	const fakeTheme = {
		fg: (_color, s) => s,
		bold: (s) => s,
	};
	const fakeEditor = Object.create(Editor.prototype);
	Object.defineProperty(fakeEditor, "capturesViewportInput", { get: () => false });
	let focusedComp = fakeEditor;

	const fakeTui = {
		hasOverlay: () => overlayOpen,
		getFocusedComponent: () => focusedComp,
		requestRender() {},
	};

	const branch = [];
	const ctx = {
		mode: "tui",
		hasUI: true,
		cwd: "/tmp/demo",
		isIdle: () => idle,
		sessionManager: {
			getBranch: () => branch,
		},
		ui: {
			theme: fakeTheme,
			getEditorText: () => editorText,
			setEditorText: (txt) => {
				editorText = txt;
			},
			onTerminalInput: (fn) => {
				inputHandler = fn;
				return () => {
					if (inputHandler === fn) inputHandler = null;
				};
			},
			setWidget: (_key, content, opts) => {
				widgetFactory = content ?? null;
				widgetPlacement = opts?.placement ?? null;
			},
			notify() {},
			select: async (_title, options) => options[0],
		},
	};

	const pi = {
		on(name, handler) {
			events.set(name, handler);
		},
		registerCommand(name, def) {
			commands.set(name, def);
		},
		sendUserMessage(content) {
			sentMessages.push(content);
		},
	};

	ballotExtension(pi);
	events.get("session_start")({}, ctx);
	assert.ok(inputHandler, "Expected terminal input listener registered");

	const assistantMsg = {
		role: "assistant",
		content: [
			{
				type: "text",
				text: [
					"## Decision 1 — Subagent mode",
					"| **#** | **option** | **tradeoff** |",
					"| --- | --- | --- |",
					"| **A** | Inline edits | Pollutes context |",
					"| **B** | Thin Controller with fresh workers | Clean main thread |",
					"**Recommend: B**",
					"- **Why:** Preserves main context.",
					'**Next:** say "go" and I\'ll dispatch Wave 1.',
				].join("\n"),
			},
		],
	};
	branch.push({ type: "message", message: assistantMsg });
	events.get("agent_end")({ messages: [assistantMsg] }, ctx);

	assert.equal(typeof widgetFactory, "function");
	assert.equal(widgetPlacement, "aboveEditor");
	const comp = widgetFactory(fakeTui, fakeTheme);
	const rendered = comp
		.render(90)
		.map((ln) => stripTerminalSequences(ln))
		.join("\n");
	assert.match(rendered, /Subagent mode\?/);
	assert.match(rendered, /\[1\].*A\./);
	assert.match(rendered, /\[2\].*B\./);
	assert.match(rendered, /\[3\].*B, but/);

	// 1. Overlay open -> digit not consumed
	overlayOpen = true;
	assert.equal(inputHandler("2"), undefined);
	assert.equal(sentMessages.length, 0);
	overlayOpen = false;

	// 2. Non-empty editor -> digit not consumed
	editorText = "draft";
	assert.equal(inputHandler("2"), undefined);
	assert.equal(sentMessages.length, 0);
	editorText = "";

	// 3. Sidebar dock host focused -> digit not consumed
	focusedComp = { capturesViewportInput: true, render: () => [], invalidate() {} };
	assert.equal(inputHandler("2"), undefined);
	assert.equal(sentMessages.length, 0);
	focusedComp = fakeEditor;

	// 4. Digit 3 ("B, but …") prefills editor and clears widget
	const rPrefill = inputHandler("3");
	assert.deepEqual(rPrefill, { consume: true });
	assert.equal(editorText, "B, but ");
	assert.equal(widgetFactory, null);

	// 5. Re-emit reply, then press Digit 2 to send voice-swapped option B directly
	editorText = "";
	events.get("agent_end")({ messages: [assistantMsg] }, ctx);
	assert.equal(typeof widgetFactory, "function");
	widgetFactory(fakeTui, fakeTheme);

	const rSend = inputHandler("2");
	assert.deepEqual(rSend, { consume: true });
	assert.deepEqual(sentMessages, ["B: Thin Controller with fresh workers"]);
	assert.equal(widgetFactory, null);
});
