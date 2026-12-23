import assert from "node:assert/strict";
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { Theme } from "@earendil-works/pi-coding-agent";
import { visibleWidth } from "@earendil-works/pi-tui";
import {
	buildAgyArgs,
	buildBtwPrompt,
	buildMainContextSnapshot,
	formatAgyToolStep,
	getActiveBtwProcessCount,
	mapEffortToAgy,
	parseAgyJsonOutput,
	parseAgyStreamLine,
	runAgyBtwTurn,
	shutdownActiveBtwProcesses,
} from "../backend.ts";
import btwChatExtension from "../index.ts";
import {
	BtwSidebarComponent,
	createBtwThread,
	editInputAtCursor,
	nextCodePointOffset,
	prevCodePointOffset,
	wrapBtwInput,
} from "../render.ts";

const ESC = "\x1b";
const ANSI_SGR_RE = new RegExp(`${ESC}\\[[0-9;]*m`, "g");
const BG_TRUECOLOR_RE = new RegExp(`${ESC}\\[48;2;`);

function stripAnsi(s) {
	return s.replace(ANSI_SGR_RE, "");
}

function makeState(overrides = {}) {
	const thread = {
		...createBtwThread(1),
		...(overrides.thread ?? {}),
	};
	return {
		open: true,
		focused: true,
		threads: overrides.threads ?? [thread],
		activeThreadIndex: overrides.activeThreadIndex ?? 0,
		modelLabel: overrides.modelLabel ?? "Gemini 4 Neon (medium)",
	};
}

test("buildMainContextSnapshot extracts recent user/assistant turns and caps length", () => {
	const branch = [
		{ type: "model_change", provider: "antigravity", modelId: "gemini-4-neon" },
		{ type: "message", message: { role: "user", content: "First question" } },
		{
			type: "message",
			message: {
				role: "assistant",
				content: [
					{ type: "thinking", text: "secret" },
					{ type: "text", text: "First answer" },
				],
			},
		},
		{ type: "message", message: { role: "toolResult", content: "ignored" } },
		{ type: "message", message: { role: "user", content: "Second question" } },
	];

	const snap = buildMainContextSnapshot(branch, 12, 8000);
	assert.match(snap, /\[user\]: First question/);
	assert.match(snap, /\[assistant\]: First answer/);
	assert.match(snap, /\[user\]: Second question/);
	assert.doesNotMatch(snap, /secret/);
	assert.doesNotMatch(snap, /ignored/);

	const capped = buildMainContextSnapshot(branch, 2, 35);
	assert.match(capped, /Second question/);
});

test("buildBtwPrompt includes snapshot only on turn 1", () => {
	const t1 = buildBtwPrompt("why?", "[user]: hi", true);
	assert.match(t1, /read-only \/btw side question/);
	assert.match(t1, /<main_session_context>/);
	assert.match(t1, /Question: why\?/);

	const t2 = buildBtwPrompt("follow up", "[user]: hi", false);
	assert.equal(t2, "follow up");
});

test("buildAgyArgs uses attached -p= and maps model, effort, and conversation", () => {
	assert.equal(mapEffortToAgy("off"), "none");
	assert.equal(mapEffortToAgy("minimal"), "low");
	assert.equal(mapEffortToAgy("xhigh"), "xhigh");

	const args = buildAgyArgs({
		prompt: "hello",
		conversationId: "cid-123",
		model: {
			provider: "antigravity",
			id: "gemini-4-neon",
			reasoning: true,
			thinkingLevelMap: { low: "low", medium: "medium", off: null },
		},
		effort: "medium",
	});

	assert.deepEqual(args, [
		"--output-format",
		"stream-json",
		"--disable-slash-commands",
		"--mode",
		"plan",
		"--model",
		"gemini-4-neon",
		"--effort",
		"medium",
		"--conversation",
		"cid-123",
		"-p=hello",
	]);

	const defaultArgs = buildAgyArgs({
		prompt: "hi",
		model: { provider: "antigravity", id: "default", reasoning: false },
		effort: "high",
	});
	assert.ok(!defaultArgs.includes("--model"));
	assert.ok(!defaultArgs.includes("--effort"));
	assert.ok(defaultArgs.includes("-p=hi"));
});

test("parseAgyJsonOutput handles warning lines before JSON", () => {
	const raw = [
		"warning: --mode plan has no effect while slash command expansion is disabled.",
		'{"conversation_id":"abc-123","status":"SUCCESS","response":"Done\\n"}',
	].join("\n");

	const parsed = parseAgyJsonOutput(raw);
	assert.equal(parsed.conversationId, "abc-123");
	assert.equal(parsed.response, "Done");
	assert.equal(parsed.status, "SUCCESS");
});

test("BtwSidebarComponent handles input, submit, Esc interrupt vs close, Ctrl+C copy/clear, and exact-width rendering", () => {
	const submitted = [];
	let closedCount = 0;
	let clearedCount = 0;
	let abortedCount = 0;
	let copiedCount = 0;
	let hasSelection = false;

	const state = makeState({
		thread: {
			conversationId: "cid-1",
			messages: [
				{ role: "user", text: "What does this file do?" },
				{ role: "assistant", text: "It manages the sidebar state and tests CJK 日本語." },
			],
		},
	});
	const tui = {
		terminal: { rows: 24, columns: 120 },
		requestRender() {},
		hasActiveSelection: () => hasSelection,
		copyActiveSelectionToClipboard: async () => {
			copiedCount += 1;
			return true;
		},
	};
	const handle = { isFocused: () => true };

	const comp = new BtwSidebarComponent(
		state,
		tui,
		() => ({ appearance: "dark" }),
		() => handle,
		{
			onSubmit: (text) => submitted.push(text),
			onClose: () => {
				closedCount += 1;
			},
			onClear: () => {
				clearedCount += 1;
			},
			onAbort: () => {
				abortedCount += 1;
			},
		},
	);

	for (const w of [34, 48]) {
		const lines = comp.render(w);
		assert.equal(lines.length, 23);
		for (const line of lines) {
			assert.equal(visibleWidth(line), w);
			assert.doesNotMatch(line, BG_TRUECOLOR_RE);
		}
		const plain = lines.map(stripAnsi).join("\n");
		assert.equal(plain.includes("BTW side chat"), false);
		assert.equal(/\bready\b/.test(plain), false);
		assert.doesNotMatch(plain, /^│ BTW\s*│?$/m);
		assert.match(plain, /It manages the sidebar state/);
		assert.match(plain, /What does this file do/);
		assert.match(plain, /\[1\]/);
		assert.match(plain, /\[\+\] \[×\]/);
	}

	// Submit text
	comp.handleInput("h");
	comp.handleInput("i");
	comp.handleInput("\r");
	assert.deepEqual(submitted, ["hi"]);
	assert.equal(state.threads[0].input, "");

	// Busy: Ctrl+C must NOT abort; Esc MUST abort (not close)
	state.threads[0].busy = true;
	comp.handleInput("\x03"); // Ctrl+C
	assert.equal(abortedCount, 0);
	assert.equal(closedCount, 0);

	// Busy with active selection: Ctrl+C copies selection
	hasSelection = true;
	comp.handleInput("\x03");
	assert.equal(copiedCount, 1);
	assert.equal(abortedCount, 0);
	hasSelection = false;

	comp.handleInput("\x1b"); // Esc interrupts while busy
	assert.equal(abortedCount, 1);
	assert.equal(closedCount, 0);

	// Idle: Ctrl+C clears draft input, does not close when empty
	state.threads[0].busy = false;
	state.threads[0].input = "draft";
	state.threads[0].cursor = 5;
	comp.handleInput("\x03");
	assert.equal(state.threads[0].input, "");
	assert.equal(closedCount, 0);
	comp.handleInput("\x03");
	assert.equal(closedCount, 0);

	comp.handleInput("\x0c"); // Ctrl+L
	assert.equal(clearedCount, 1);

	comp.handleInput("\x1b"); // Esc closes when idle
	assert.equal(closedCount, 1);
});

test("BtwSidebarComponent multi-chat shortcuts, tab clicks, and narrow overflow width", () => {
	const events = [];
	const threads = Array.from({ length: 12 }, (_, idx) => ({
		...createBtwThread(idx + 1),
		busy: idx === 1,
	}));
	const state = makeState({ threads, activeThreadIndex: 5 });
	const tui = { terminal: { rows: 22, columns: 100 }, requestRender() {} };

	const comp = new BtwSidebarComponent(
		state,
		tui,
		() => ({ appearance: "dark" }),
		() => ({ isFocused: () => true }),
		{
			onSubmit: () => {},
			onClose: () => events.push("close-sidebar"),
			onClear: () => {},
			onAbort: () => {},
			onNewThread: () => events.push("new"),
			onSelectThread: (idx) => events.push(`select:${idx}`),
			onCycleThread: (delta) => events.push(`cycle:${delta}`),
			onCloseThread: () => events.push("close-thread"),
		},
		{ fullHeight: true },
	);

	// Narrow width with 12 tabs stays exact width
	const narrowLines = comp.render(34);
	assert.equal(narrowLines.length, 22);
	for (const line of narrowLines) {
		assert.equal(visibleWidth(line), 34);
	}
	const tabPlain = stripAnsi(narrowLines[0]);
	assert.match(tabPlain, /\[6\]/);
	assert.match(tabPlain, /\[\+\] \[×\]/);

	// Keyboard shortcuts
	comp.handleInput("\x14"); // Ctrl+T
	comp.handleInput("\t"); // Tab
	comp.handleInput("\x1b[Z"); // Shift+Tab
	comp.handleInput("\x17"); // Ctrl+W
	assert.deepEqual(events, ["new", "cycle:1", "cycle:-1", "close-thread"]);

	// Clickable tabs, [+], and [×]
	events.length = 0;
	const newX = tabPlain.indexOf("[+]");
	const closeX = tabPlain.indexOf("[×]");
	const tab7X = tabPlain.indexOf(" 7 ") + 1;
	assert.ok(newX >= 2 && closeX > newX && tab7X >= 2);

	comp.handleMouse({
		type: "click",
		button: "left",
		clickCount: 1,
		x: tab7X,
		y: 0,
		screenX: tab7X,
		screenY: 0,
		width: 34,
		height: 22,
	});
	comp.handleMouse({
		type: "click",
		button: "left",
		clickCount: 1,
		x: newX,
		y: 0,
		screenX: newX,
		screenY: 0,
		width: 34,
		height: 22,
	});
	comp.handleMouse({
		type: "click",
		button: "left",
		clickCount: 1,
		x: closeX,
		y: 0,
		screenX: closeX,
		screenY: 0,
		width: 34,
		height: 22,
	});
	assert.deepEqual(events, ["select:6", "new", "close-thread"]);
});

test("BtwSidebarComponent leaves press/drag/release and multi-click unhandled so screen text selection works", () => {
	const state = makeState({
		thread: {
			messages: [{ role: "assistant", text: "Selectable response text." }],
		},
	});
	const tui = { terminal: { rows: 20, columns: 90 }, requestRender() {} };
	const comp = new BtwSidebarComponent(
		state,
		tui,
		() => ({ appearance: "dark" }),
		() => ({ isFocused: () => true }),
		{ onSubmit: () => {}, onClose: () => {}, onClear: () => {}, onAbort: () => {} },
		{ fullHeight: true },
	);
	comp.render(40);

	// press, drag, release must return undefined for TuiAltScreen selection
	for (const type of ["press", "drag", "release"]) {
		const res = comp.handleMouse({
			type,
			button: "left",
			x: 6,
			y: 6,
			screenX: 6,
			screenY: 6,
			width: 40,
			height: 20,
		});
		assert.equal(res, undefined, `expected ${type} to be unhandled for text selection`);
	}

	// double-click and triple-click must stay unhandled so word/line selection isn't cleared
	for (const clickCount of [2, 3]) {
		const res = comp.handleMouse({
			type: "click",
			button: "left",
			clickCount,
			x: 6,
			y: 6,
			screenX: 6,
			screenY: 6,
			width: 40,
			height: 20,
		});
		assert.equal(res, undefined);
	}

	// Single click on body focuses sidebar
	const singleClick = comp.handleMouse({
		type: "click",
		button: "left",
		clickCount: 1,
		x: 6,
		y: 6,
		screenX: 6,
		screenY: 6,
		width: 40,
		height: 20,
	});
	assert.deepEqual(singleClick, { handled: true, focus: true });
});

test("BtwSidebarComponent wraps empty hints, supports fullHeight, and wrapBtwInput wraps input cleanly", () => {
	const longInput = "please summarize why the right sidebar text kept overflowing without wrapping to the next line";
	const wrapped = wrapBtwInput(longInput, longInput.length, 24, true, 4);
	assert.ok(wrapped.length >= 3 && wrapped.length <= 4);
	for (const line of wrapped) {
		assert.ok(visibleWidth(line) <= 24, `expected line width <= 24, got ${visibleWidth(line)}: ${line}`);
	}
	assert.match(wrapped[wrapped.length - 1], new RegExp(`${ESC}\\[7m ${ESC}\\[27m$`));

	const state = makeState({
		thread: {
			input: "long question text that wraps cleanly inside the narrow sidebar input box",
			cursor: 10,
		},
		modelLabel: "Orchestrator (Neon)",
	});
	const tui = { terminal: { rows: 20, columns: 90 }, requestRender() {} };
	const comp = new BtwSidebarComponent(
		state,
		tui,
		() => ({ appearance: "dark" }),
		() => ({ isFocused: () => true }),
		{ onSubmit: () => {}, onClose: () => {}, onClear: () => {}, onAbort: () => {} },
		{ fullHeight: true },
	);

	const lines = comp.render(34);
	assert.equal(lines.length, 20);
	for (const line of lines) {
		assert.equal(visibleWidth(line), 34);
	}
	const plain = lines.map(stripAnsi).join("\n");
	assert.match(plain, /snapshot/);
	assert.equal(plain.includes("Ctrl+T new"), false);
	assert.equal(plain.includes("BTW side chat"), false);
	assert.equal(/\bready\b/.test(plain), false);
	assert.match(plain, /input box/);
});

test("BtwSidebarComponent renders assistant Markdown and interactive details dropdowns with exact width", () => {
	const mdReply = [
		"## Overview",
		"",
		"Use **bold** and `inlineCode` cleanly.",
		"",
		"- First item",
		"- Second item",
		"",
		"```ts",
		"const n = 42;",
		"```",
		"",
		"<details>",
		"<summary>Tech proof</summary>",
		"",
		"- Observed: hidden until clicked",
		"</details>",
	].join("\n");

	const state = makeState({
		thread: {
			conversationId: "cid-md",
			messages: [
				{ role: "user", text: "Show markdown" },
				{ role: "assistant", text: mdReply },
			],
			follow: false,
		},
		modelLabel: "Gemini 4 Neon",
	});
	const tui = { terminal: { rows: 32, columns: 120 }, requestRender() {} };
	const comp = new BtwSidebarComponent(
		state,
		tui,
		() => ({ appearance: "dark" }),
		() => ({ isFocused: () => true }),
		{ onSubmit: () => {}, onClose: () => {}, onClear: () => {}, onAbort: () => {} },
		{ fullHeight: true },
	);

	const rawLines = comp.render(44);
	assert.equal(rawLines.length, 32);
	for (const line of rawLines) {
		assert.equal(visibleWidth(line), 44);
		assert.doesNotMatch(line, BG_TRUECOLOR_RE);
	}

	const joinedRaw = rawLines.join("\n");
	assert.match(joinedRaw, new RegExp(`${ESC}\\[1m(?:${ESC}\\[[0-9;]*m)*bold(?:${ESC}\\[[0-9;]*m)*${ESC}\\[22m`));

	const plainLines = rawLines.map(stripAnsi);
	const plain = plainLines.join("\n");
	assert.match(plain, /Overview/);
	assert.doesNotMatch(plain, /## Overview/);
	assert.doesNotMatch(plain, /\*\*bold\*\*/);
	assert.doesNotMatch(plain, /`inlineCode`/);
	assert.match(plain, /const n = 42;/);
	assert.match(plain, /▸ Tech proof/);
	assert.doesNotMatch(plain, /hidden until clicked/);

	const detailsRow = plainLines.findIndex((line) => line.includes("▸ Tech proof"));
	assert.ok(detailsRow >= 3, "expected collapsed details row inside body");

	const clickResult = comp.handleMouse({
		type: "click",
		button: "left",
		clickCount: 1,
		x: 5,
		y: detailsRow,
		screenX: 5,
		screenY: detailsRow,
		width: 44,
		height: 32,
	});
	assert.deepEqual(clickResult, { handled: true, focus: true, render: true });

	const expandedLines = comp.render(44);
	for (const line of expandedLines) {
		assert.equal(visibleWidth(line), 44);
		assert.doesNotMatch(line, BG_TRUECOLOR_RE);
	}
	const expandedPlain = expandedLines.map(stripAnsi).join("\n");
	assert.match(expandedPlain, /▾ Tech proof/);
	assert.match(expandedPlain, /hidden until clicked/);
});

async function waitForFile(path, timeoutMs = 2000) {
	const deadline = Date.now() + timeoutMs;
	while (!existsSync(path)) {
		if (Date.now() >= deadline) throw new Error(`Timed out waiting for ${path}`);
		await new Promise((r) => setTimeout(r, 15));
	}
}

async function waitForExit(pid, timeoutMs = 2000) {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		try {
			process.kill(pid, 0);
			await new Promise((r) => setTimeout(r, 15));
		} catch (err) {
			if (err && err.code === "ESRCH") return;
			throw err;
		}
	}
	throw new Error(`Process ${pid} still alive after ${timeoutMs}ms`);
}

test("runAgyBtwTurn spawns detached without controlling tty and terminates child on abort", async () => {
	const dir = mkdtempSync(join(tmpdir(), "btw-exec-"));
	try {
		const statScript = join(dir, "fake-agy-btw.mjs");
		writeFileSync(
			statScript,
			[
				`#!${process.execPath}`,
				`import { readFileSync } from "node:fs";`,
				`const stat = readFileSync("/proc/self/stat", "utf8");`,
				`const parts = stat.slice(stat.lastIndexOf(")") + 2).trim().split(/\\s+/);`,
				`const info = { pid: process.pid, pgrp: Number(parts[2]), sid: Number(parts[3]), ttyNr: Number(parts[4]) };`,
				`process.stdout.write(JSON.stringify({ conversation_id: "cid-detached", status: "SUCCESS", response: JSON.stringify(info) }) + "\\n");`,
			].join("\n"),
		);
		chmodSync(statScript, 0o755);

		if (process.platform === "linux") {
			const res = await runAgyBtwTurn({
				cwd: dir,
				prompt: "hi",
				bin: statScript,
			});
			assert.equal(res.conversationId, "cid-detached");
			assert.equal(res.status, "SUCCESS");
			const info = JSON.parse(res.response);
			assert.equal(info.sid, info.pid);
			assert.equal(info.pgrp, info.pid);
			assert.equal(info.ttyNr, 0);
		}

		// Abort kills detached child (including SIGTERM-ignoring children via SIGKILL fallback)
		const pidFile = join(dir, "abort.pid");
		const hangScript = join(dir, "fake-agy-btw-hang.mjs");
		writeFileSync(
			hangScript,
			[
				`#!${process.execPath}`,
				`import { writeFileSync } from "node:fs";`,
				`process.on("SIGTERM", () => {});`,
				`writeFileSync(${JSON.stringify(pidFile)}, String(process.pid));`,
				`setInterval(() => {}, 1000);`,
			].join("\n"),
		);
		chmodSync(hangScript, 0o755);

		const ac = new AbortController();
		const abortPromise = runAgyBtwTurn({
			cwd: dir,
			prompt: "hi",
			bin: hangScript,
			signal: ac.signal,
		});
		await waitForFile(pidFile);
		const abortPid = Number(readFileSync(pidFile, "utf8"));
		ac.abort();
		await assert.rejects(
			() => abortPromise,
			(err) => err && err.message === "Aborted",
		);
		await waitForExit(abortPid, 3000);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("btwChatExtension manages multi-chat open, cycle, close, and last-tab hide", async () => {
	const shortcuts = new Map();
	const commands = new Map();
	const emitted = [];
	const events = {
		on: () => () => {},
		emit: (name, payload) => emitted.push([name, payload]),
	};
	const pi = {
		events,
		on: () => {},
		getThinkingLevel: () => "medium",
		registerShortcut: (key, def) => shortcuts.set(key, def),
		registerCommand: (name, def) => commands.set(name, def),
	};

	btwChatExtension(pi);
	assert.ok(shortcuts.has("alt+b"));
	assert.ok(commands.has("btw"));

	let overlayComp = null;
	let overlayHidden = true;
	let overlayFocused = false;
	const overlayHandle = {
		hide: () => {
			overlayHidden = true;
			overlayFocused = false;
		},
		setHidden: (h) => {
			overlayHidden = h;
		},
		isHidden: () => overlayHidden,
		focus: () => {
			overlayFocused = true;
		},
		unfocus: () => {
			overlayFocused = false;
		},
		isFocused: () => overlayFocused,
		getBounds: () => undefined,
	};
	const fakeTui = { terminal: { rows: 24, columns: 120 }, requestRender() {} };
	const ctx = {
		mode: "tui",
		cwd: process.cwd(),
		model: { id: "gemini-4-neon", name: "Gemini 4 Neon", reasoning: true },
		sessionManager: { getBranch: () => [] },
		ui: {
			theme: { appearance: "dark" },
			notify: () => {},
			custom: async (factory, opts) => {
				if (opts?.overlayOptions?.visible?.() === false) {
					// Initial probe to get TUI
					let captured = null;
					factory(fakeTui, { appearance: "dark" }, null, (v) => {
						captured = v;
					});
					return captured;
				}
				overlayComp = factory(fakeTui, { appearance: "dark" }, null, () => {});
				opts?.onHandle?.(overlayHandle);
				return undefined;
			},
		},
	};

	// Open with Alt+B
	shortcuts.get("alt+b").handler(ctx);
	await new Promise((r) => setTimeout(r, 20));
	assert.ok(overlayComp, "expected sidebar component to mount");
	assert.equal(overlayHidden, false);

	const tabLine = () => stripAnsi(overlayComp.render(44)[0]);
	assert.match(tabLine(), /\[1\]/);

	// Ctrl+T opens chat #2 and switches to it
	overlayComp.handleInput("\x14");
	assert.match(tabLine(), /1 \[2\]/);

	// /btw new opens chat #3
	await commands.get("btw").handler("new", ctx);
	assert.match(tabLine(), /1 2 \[3\]/);

	// Tab cycles 3 -> 1, Shift+Tab cycles 1 -> 3
	overlayComp.handleInput("\t");
	assert.match(tabLine(), /\[1\] 2 3/);
	overlayComp.handleInput("\x1b[Z");
	assert.match(tabLine(), /1 2 \[3\]/);

	// Ctrl+W closes chat #3, switches to #2 (sidebar stays open)
	overlayComp.handleInput("\x17");
	assert.equal(overlayHidden, false);
	assert.match(tabLine(), /1 \[2\]/);

	// Ctrl+W closes chat #2, switches to #1 (sidebar stays open)
	overlayComp.handleInput("\x17");
	assert.equal(overlayHidden, false);
	assert.match(tabLine(), /\[1\]/);

	// Ctrl+W on last remaining chat resets to fresh #1 and hides sidebar
	overlayComp.handleInput("\x17");
	assert.equal(overlayHidden, true);
	assert.ok(emitted.some(([name]) => name === "margin:resume"));
});

test("BtwSidebarComponent follows live Pi Theme and invalidates markdown cache on theme switch", () => {
	const buildTheme = (accentHex, borderMutedHex, mdHeadingHex, appearance) =>
		new Theme(
			{
				accent: accentHex,
				border: borderMutedHex,
				borderAccent: accentHex,
				borderMuted: borderMutedHex,
				success: "#82fd6d",
				error: "#ff6c5f",
				warning: "#ffe45f",
				muted: "#b5ada3",
				dim: "#827b72",
				text: "",
				thinkingText: "#827b72",
				scrollbarTrack: "#2a251c",
				scrollbarThumb: "#827b72",
				searchMatchText: "",
				userMessageText: "",
				customMessageText: "#b5ada3",
				customMessageLabel: "#ffb786",
				toolTitle: "",
				toolOutput: "#b5ada3",
				mdHeading: mdHeadingHex,
				mdLink: "#f0ba4c",
				mdLinkUrl: "#827b72",
				mdCode: "#ffb786",
				mdCodeBlock: "#82fd6d",
				mdCodeBlockBorder: borderMutedHex,
				mdQuote: "#b5ada3",
				mdQuoteBorder: borderMutedHex,
				mdHr: borderMutedHex,
				mdListBullet: accentHex,
				toolDiffAdded: "#82fd6d",
				toolDiffRemoved: "#ff6c5f",
				toolDiffContext: "#b5ada3",
				syntaxComment: "#827b72",
				syntaxKeyword: accentHex,
				syntaxFunction: "#f0ba4c",
				syntaxVariable: "#ffb786",
				syntaxString: "#82fd6d",
				syntaxNumber: "#ffe45f",
				syntaxType: "#fedb98",
				syntaxOperator: "#b5ada3",
				syntaxPunctuation: "#b5ada3",
				thinkingOff: borderMutedHex,
				thinkingMinimal: "#827b72",
				thinkingLow: "#b5ada3",
				thinkingMedium: "#f0ba4c",
				thinkingHigh: accentHex,
				thinkingXhigh: "#ffb786",
				thinkingMax: "#ff6c5f",
				bashMode: "#82fd6d",
			},
			{
				selectedBg: "#241f17",
				searchMatchBg: "#3d2f18",
				userMessageBg: "#1d1911",
				customMessageBg: "#1d1911",
				toolPendingBg: "#17130c",
				toolSuccessBg: "#1d1911",
				toolErrorBg: "#40221d",
			},
			"truecolor",
			{ name: `btw-${appearance}`, appearance },
		);

	const state = makeState({
		thread: {
			id: 1,
			messages: [{ role: "assistant", text: "## Heading\n\nBody text" }],
		},
	});
	let activeTheme = buildTheme("#fdce6d", "#58534a", "#fdce6d", "dark");
	const comp = new BtwSidebarComponent(
		state,
		{ terminal: { rows: 24, columns: 120 }, requestRender() {} },
		() => activeTheme,
		() => ({ isFocused: () => false }),
		{ onSubmit: () => {}, onClose: () => {}, onClear: () => {}, onAbort: () => {} },
		{ fullHeight: true },
	);

	const darkLines = comp.render(44);
	for (const line of darkLines) assert.doesNotMatch(line, BG_TRUECOLOR_RE);
	assert.match(darkLines.join("\n"), new RegExp(`${ESC}\\[38;2;88;83;74m│`));
	assert.match(darkLines.join("\n"), new RegExp(`${ESC}\\[38;2;253;206;109m.*Heading`));

	activeTheme = buildTheme("#6d5000", "#a49d93", "#0969da", "light");
	const lightLines = comp.render(44);
	for (const line of lightLines) assert.doesNotMatch(line, BG_TRUECOLOR_RE);
	assert.match(lightLines.join("\n"), new RegExp(`${ESC}\\[38;2;164;157;147m│`));
	assert.match(lightLines.join("\n"), new RegExp(`${ESC}\\[38;2;9;105;218m.*Heading`));
});

test("L3: runAgyBtwTurn enforces timeoutMs, maxBuffer, and synchronous session_shutdown cleanup", async () => {
	const dir = mkdtempSync(join(tmpdir(), "btw-l3-"));
	try {
		// 1. timeoutMs kills process and rejects
		const sleepPidFile = join(dir, "timeout.pid");
		const slowScript = join(dir, "slow.mjs");
		writeFileSync(
			slowScript,
			[
				`#!${process.execPath}`,
				`import { writeFileSync } from "node:fs";`,
				`writeFileSync(${JSON.stringify(sleepPidFile)}, String(process.pid));`,
				`setInterval(() => {}, 1000);`,
			].join("\n"),
		);
		chmodSync(slowScript, 0o755);

		const slowPromise = runAgyBtwTurn({
			cwd: dir,
			prompt: "hi",
			bin: slowScript,
			timeoutMs: 80,
		});
		await waitForFile(sleepPidFile);
		const slowPid = Number(readFileSync(sleepPidFile, "utf8"));
		await assert.rejects(() => slowPromise, /timed out/i);
		await waitForExit(slowPid, 2000);

		// 2. maxBuffer kills noisy process and rejects
		const noisyScript = join(dir, "noisy.mjs");
		writeFileSync(
			noisyScript,
			[
				`#!${process.execPath}`,
				`const chunk = "x".repeat(4096);`,
				`setInterval(() => { process.stdout.write(chunk); }, 5);`,
			].join("\n"),
		);
		chmodSync(noisyScript, 0o755);

		await assert.rejects(
			() =>
				runAgyBtwTurn({
					cwd: dir,
					prompt: "hi",
					bin: noisyScript,
					maxBuffer: 8192,
				}),
			/exceeded 8192 bytes/i,
		);

		// 3. shutdownActiveBtwProcesses synchronously kills SIGTERM-ignoring process groups
		const shutdownPidFile = join(dir, "shutdown.pid");
		const stubbornScript = join(dir, "stubborn.mjs");
		writeFileSync(
			stubbornScript,
			[
				`#!${process.execPath}`,
				`import { writeFileSync } from "node:fs";`,
				`process.on("SIGTERM", () => {});`,
				`writeFileSync(${JSON.stringify(shutdownPidFile)}, String(process.pid));`,
				`setInterval(() => {}, 1000);`,
			].join("\n"),
		);
		chmodSync(stubbornScript, 0o755);

		const p = runAgyBtwTurn({
			cwd: dir,
			prompt: "hi",
			bin: stubbornScript,
			timeoutMs: 30_000,
		});
		await waitForFile(shutdownPidFile);
		const stubbornPid = Number(readFileSync(shutdownPidFile, "utf8"));
		assert.equal(getActiveBtwProcessCount(), 1);
		shutdownActiveBtwProcesses();
		assert.equal(getActiveBtwProcessCount(), 0);
		await assert.rejects(() => p, /Aborted/);
		await waitForExit(stubbornPid, 2000);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("L3: BtwSidebarComponent edits Unicode surrogate pairs / emojis by code point without corruption", () => {
	// Direct helper checks
	const text = "a😀b";
	assert.equal(prevCodePointOffset(text, text.length), 3); // before 'b'
	assert.equal(prevCodePointOffset(text, 3), 1); // skips whole '😀' surrogate pair
	assert.equal(nextCodePointOffset(text, 1), 3); // skips whole '😀' surrogate pair
	assert.deepEqual(editInputAtCursor(text, 3, { type: "backspace" }), { input: "ab", cursor: 1 });
	assert.deepEqual(editInputAtCursor(text, 1, { type: "delete" }), { input: "ab", cursor: 1 });
	assert.deepEqual(editInputAtCursor("ab", 1, { type: "insert", text: "🚀" }), { input: "a🚀b", cursor: 3 });

	// Component keyboard handling with emojis
	const state = makeState({ thread: { input: "hi 🌍!", cursor: 5 } }); // "hi 🌍" is length 5, '!' is at index 5
	const comp = new BtwSidebarComponent(
		state,
		{ terminal: { rows: 20, columns: 90 }, requestRender() {} },
		() => ({ appearance: "dark" }),
		() => ({ isFocused: () => true }),
		{ onSubmit: () => {}, onClose: () => {}, onClear: () => {}, onAbort: () => {} },
		{ fullHeight: true },
	);

	// Left skips full surrogate pair of 🌍 (index 5 -> 3)
	comp.handleInput("\x1b[D");
	assert.equal(state.threads[0].cursor, 3);

	// Insert 🚀 before 🌍
	comp.handleInput("🚀");
	assert.equal(state.threads[0].input, "hi 🚀🌍!");
	assert.equal(state.threads[0].cursor, 5);

	// Backspace deletes 🚀 cleanly without leaving orphan surrogate
	comp.handleInput("\x7f");
	assert.equal(state.threads[0].input, "hi 🌍!");
	assert.equal(state.threads[0].cursor, 3);

	// Delete deletes 🌍 cleanly without leaving orphan surrogate
	comp.handleInput("\x1b[3~");
	assert.equal(state.threads[0].input, "hi !");
	assert.equal(state.threads[0].cursor, 3);
	assert.ok(!/\p{Cs}/u.test(state.threads[0].input), "must not contain lone surrogates");

	const wrapped = wrapBtwInput("hi 🌍!", 3, 20, true, 4);
	assert.match(wrapped[0], new RegExp(`${ESC}\\[7m🌍${ESC}\\[27m`));
});

test("R3: BtwSidebarComponent preserves #mdCache across invalidate() and prunes #expandedDetails for closed/cleared threads", () => {
	const msg1 = {
		role: "assistant",
		text: "<details>\n<summary>Proof 1</summary>\n\nHidden 1\n</details>",
	};
	const msg2 = {
		role: "assistant",
		text: "<details>\n<summary>Proof 2</summary>\n\nHidden 2\n</details>",
	};
	const t1 = { ...createBtwThread(1), messages: [msg1] };
	const t2 = { ...createBtwThread(2), messages: [msg2] };
	const state = makeState({ threads: [t1, t2], activeThreadIndex: 0 });
	const comp = new BtwSidebarComponent(
		state,
		{ terminal: { rows: 24, columns: 100 }, requestRender() {} },
		() => ({ appearance: "dark" }),
		() => ({ isFocused: () => true }),
		{ onSubmit: () => {}, onClose: () => {}, onClear: () => {}, onAbort: () => {} },
		{ fullHeight: true },
	);

	const lines1 = comp.render(44);
	const cachedBeforeInvalidate = comp.getCachedMarkdown(msg1);
	assert.ok(cachedBeforeInvalidate);

	// invalidate() must preserve #mdCache when theme/text are unchanged
	comp.invalidate();
	assert.equal(comp.getCachedMarkdown(msg1), cachedBeforeInvalidate);
	comp.render(44);
	assert.equal(comp.getCachedMarkdown(msg1), cachedBeforeInvalidate);

	// Toggle details on thread 1 and thread 2
	const row1 = lines1.map(stripAnsi).findIndex((l) => l.includes("▸ Proof 1"));
	assert.ok(row1 >= 3);
	comp.handleMouse({
		type: "click",
		button: "left",
		clickCount: 1,
		x: 5,
		y: row1,
		screenX: 5,
		screenY: row1,
		width: 44,
		height: 24,
	});
	assert.equal(comp.expandedDetailsCount, 1);

	state.activeThreadIndex = 1;
	const lines2 = comp.render(44);
	const row2 = lines2.map(stripAnsi).findIndex((l) => l.includes("▸ Proof 2"));
	assert.ok(row2 >= 3);
	comp.handleMouse({
		type: "click",
		button: "left",
		clickCount: 1,
		x: 5,
		y: row2,
		screenX: 5,
		screenY: row2,
		width: 44,
		height: 24,
	});
	assert.equal(comp.expandedDetailsCount, 2);

	// Clear thread 1 and close thread 2 -> #expandedDetails prunes both stale thread entries
	t1.messages = [];
	state.threads = [t1];
	state.activeThreadIndex = 0;
	comp.invalidate();
	assert.equal(comp.expandedDetailsCount, 0);
});

test("R4: btwChatExtension honors configurable keymap and cleanModelName", () => {
	const dir = mkdtempSync(join(tmpdir(), "btw-cfg-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	try {
		process.env.PI_CODING_AGENT_DIR = dir;
		writeFileSync(join(dir, "pi-agy.json"), JSON.stringify({ keymaps: { toggleBtw: "alt+x" } }), "utf8");
		const shortcuts = new Map();
		const handlers = new Map();
		const pi = {
			events: { on: () => () => {}, emit() {} },
			on(event, fn) {
				if (!handlers.has(event)) handlers.set(event, []);
				handlers.get(event).push(fn);
			},
			getThinkingLevel: () => "medium",
			registerShortcut: (key, def) => shortcuts.set(key, def),
			registerCommand: () => {},
		};
		btwChatExtension(pi);
		assert.equal(shortcuts.has("alt+x"), true);
		assert.equal(shortcuts.has("alt+b"), false);
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		rmSync(dir, { recursive: true, force: true });
	}
});

test("BtwSidebarComponent handles word jump, ctrl/alt word delete, and keeps ctrl+w closing thread", () => {
	assert.deepEqual(editInputAtCursor("foo/bar baz", 11, { type: "deleteWordBackward" }), {
		input: "foo/bar ",
		cursor: 8,
	});
	assert.deepEqual(editInputAtCursor("foo/bar baz", 0, { type: "deleteWordForward" }), {
		input: "/bar baz",
		cursor: 0,
	});

	const state = makeState({ thread: { input: "alpha beta gamma", cursor: 16 } });
	let closeCalls = 0;
	const comp = new BtwSidebarComponent(
		state,
		{ terminal: { rows: 20, columns: 90 }, requestRender() {} },
		() => ({ appearance: "dark" }),
		() => ({ isFocused: () => true }),
		{
			onSubmit: () => {},
			onClose: () => {},
			onClear: () => {},
			onAbort: () => {},
			onCloseThread: () => {
				closeCalls += 1;
			},
		},
		{ fullHeight: true },
	);

	// CSI-u Ctrl+Backspace deletes "gamma"
	comp.handleInput("\x1b[127;5u");
	assert.equal(state.threads[0].input, "alpha beta ");
	assert.equal(state.threads[0].cursor, 11);

	// Alt+Backspace deletes "beta "
	comp.handleInput("\x1b\x7f");
	assert.equal(state.threads[0].input, "alpha ");
	assert.equal(state.threads[0].cursor, 6);

	// Word jump left/right (Ctrl+Left, Ctrl+Right)
	state.threads[0].input = "one two three";
	state.threads[0].cursor = 13;
	comp.handleInput("\x1b[1;5D");
	assert.equal(state.threads[0].cursor, 8);
	comp.handleInput("\x1b[1;5D");
	assert.equal(state.threads[0].cursor, 4);
	comp.handleInput("\x1b[1;5C");
	assert.equal(state.threads[0].cursor, 7);

	// Ctrl+Delete deletes forward word (" three")
	comp.handleInput("\x1b[3;5~");
	assert.equal(state.threads[0].input, "one two");
	assert.equal(state.threads[0].cursor, 7);

	// Alt+Delete from start deletes "one"
	comp.handleInput("\x01");
	comp.handleInput("\x1b[3;3~");
	assert.equal(state.threads[0].input, " two");
	assert.equal(state.threads[0].cursor, 0);

	// Ctrl+W still closes the active thread
	comp.handleInput("\x17");
	assert.equal(closeCalls, 1);
	assert.equal(state.threads[0].input, " two");

	// CSI-u ctrl+h (\x1b[104;5u) and raw 0x08 delete previous word while plain Backspace (\x7f) deletes one char
	state.threads[0].input = "foo bar baz";
	state.threads[0].cursor = 11;
	comp.handleInput("\x1b[104;5u");
	assert.equal(state.threads[0].input, "foo bar ");
	assert.equal(state.threads[0].cursor, 8);
	comp.handleInput("\x08");
	assert.equal(state.threads[0].input, "foo ");
	assert.equal(state.threads[0].cursor, 4);
	comp.handleInput("\x7f");
	assert.equal(state.threads[0].input, "foo");
	assert.equal(state.threads[0].cursor, 3);
});

test("btwChatExtension handles right-dock:select-tab focus:false vs default focus and unsubscribes on shutdown", async () => {
	const listeners = new Map();
	const handlers = new Map();
	const pi = {
		events: {
			on: (name, fn) => {
				if (!listeners.has(name)) listeners.set(name, new Set());
				listeners.get(name).add(fn);
				return () => listeners.get(name)?.delete(fn);
			},
			emit: (name, payload) => {
				for (const fn of listeners.get(name) ?? []) fn(payload);
			},
		},
		on: (name, fn) => {
			if (!handlers.has(name)) handlers.set(name, []);
			handlers.get(name).push(fn);
		},
		getThinkingLevel: () => "medium",
		registerShortcut: () => {},
		registerCommand: () => {},
	};

	let focusCalls = 0;
	let hidden = true;
	const fakeTui = { terminal: { rows: 24, columns: 120 }, requestRender() {} };
	const ctx = {
		mode: "tui",
		cwd: process.cwd(),
		model: { id: "gemini-4-neon", name: "Gemini 4 Neon", reasoning: false },
		sessionManager: { getBranch: () => [] },
		ui: {
			theme: { appearance: "dark" },
			notify: () => {},
			custom: async (factory, opts) => {
				if (opts?.overlayOptions?.visible?.() === false) {
					let captured = null;
					factory(fakeTui, { appearance: "dark" }, null, (v) => {
						captured = v;
					});
					return captured;
				}
				factory(fakeTui, { appearance: "dark" }, null, () => {});
				opts?.onHandle?.({
					hide: () => {
						hidden = true;
					},
					setHidden: (h) => {
						hidden = h;
					},
					isHidden: () => hidden,
					focus: () => {
						focusCalls += 1;
					},
					unfocus: () => {},
					isFocused: () => false,
					getBounds: () => undefined,
				});
				return undefined;
			},
		},
	};

	btwChatExtension(pi);
	for (const fn of handlers.get("session_start") ?? []) fn({}, ctx);

	// Select /btw with focus: false -> opens without calling focus()
	pi.events.emit("right-dock:select-tab", { id: "btw-chat", focus: false });
	await new Promise((r) => setTimeout(r, 20));
	assert.equal(hidden, false);
	assert.equal(focusCalls, 0);

	// Switching away closes /btw
	pi.events.emit("right-dock:select-tab", { id: "margin-overview" });
	assert.equal(hidden, true);

	// Default focus -> calls focus()
	pi.events.emit("right-dock:select-tab", { id: "btw-chat" });
	await new Promise((r) => setTimeout(r, 10));
	assert.equal(hidden, false);
	assert.equal(focusCalls, 1);

	// Shutdown unsubscribes right-dock:select-tab
	assert.equal(listeners.get("right-dock:select-tab")?.size, 1);
	for (const fn of handlers.get("session_shutdown") ?? []) fn({}, ctx);
	assert.equal(listeners.get("right-dock:select-tab")?.size, 0);
});

test("BtwSidebarComponent bounds multi-line drag selection inside RightDock ScrollView (no left/main/gutter text)", async () => {
	const { ScrollView, TuiAltScreen } = await import("@earendil-works/pi-tui");
	const { getOrCreateRightDock } = await import("../../_shared/right-dock.ts");
	const terminal = {
		columns: 120,
		rows: 20,
		kittyProtocolActive: false,
		start() {},
		stop() {},
		async drainInput() {},
		write() {},
		moveBy() {},
		hideCursor() {},
		showCursor() {},
		clearLine() {},
		clearFromCursor() {},
		clearScreen() {},
		setTitle() {},
		setProgress() {},
		setProgramStatus() {},
	};
	const copiedTexts = [];
	const mainScroll = new ScrollView(
		{ render: () => Array.from({ length: 20 }, (_, i) => `MAIN_CHAT_LINE_${i}`), invalidate() {} },
		{ primary: true, follow: "end" },
	);
	const tui = new TuiAltScreen(terminal, false, undefined, {
		copyOnSelect: true,
		copySelection: async (text) => {
			copiedTexts.push(text);
			return true;
		},
	});
	tui.setLayoutRoot(mainScroll);
	tui.start();
	try {
		const dock = getOrCreateRightDock(tui);
		assert.ok(dock);
		const leftPane = dock.register({
			id: "left-marker",
			side: "left",
			priority: 10,
			isVisible: () => true,
			component: { render: () => Array.from({ length: 20 }, (_, i) => `LEFT_SIDEBAR_${i}`), invalidate() {} },
		});
		const state = makeState({
			thread: {
				messages: [
					{ role: "user", text: "BTW_USER_ALPHA" },
					{ role: "assistant", text: "BTW_REPLY_BRAVO\nBTW_REPLY_CHARLIE" },
				],
			},
		});
		const comp = new BtwSidebarComponent(
			state,
			tui,
			() => ({ appearance: "dark" }),
			() => ({
				hide() {},
				setHidden() {},
				isHidden: () => false,
				focus() {},
				unfocus() {},
				isFocused: () => true,
				getBounds: () => undefined,
			}),
			{ onSubmit() {}, onClose() {}, onClear() {}, onAbort() {} },
			{ fullHeight: true, getRows: () => 19 },
		);
		const rightPane = dock.register({
			id: "btw-chat",
			side: "right",
			priority: 20,
			isVisible: () => true,
			component: comp,
		});
		const unsubTab = dock.registerTab({ id: "btw-chat", label: "/btw", order: 20, onSelect: () => {} });
		tui.renderNow?.();

		const rightBox = tui.currentLayout?.root?.children?.[2];
		assert.ok(rightBox);
		// Drag inside the btw transcript area (below right tab header + 3 top rows, past "│ " gutter)
		const xStart = rightBox.rect.x + 2 + 1; // 1-indexed SGR column inside text column
		const xEnd = rightBox.rect.x + rightBox.rect.width - 2;
		const yStart = 4 + 1; // 1-indexed SGR row over transcript
		const yEnd = 8 + 1;
		tui.handleMouseEvent({ button: 0, x: xStart - 1, y: yStart - 1, release: false });
		tui.handleMouseEvent({ button: 32, x: xEnd - 1, y: yEnd - 1, release: false });
		tui.handleMouseEvent({ button: 0, x: xEnd - 1, y: yEnd - 1, release: true });
		await new Promise((r) => setTimeout(r, 10));

		assert.ok(copiedTexts.length >= 1, "Expected drag release to copy selection");
		const selected = copiedTexts.at(-1);
		assert.match(selected, /BTW_/);
		assert.doesNotMatch(selected, /LEFT_SIDEBAR/);
		assert.doesNotMatch(selected, /MAIN_CHAT_LINE/);
		assert.doesNotMatch(selected, /│/);

		unsubTab();
		leftPane.dispose();
		rightPane.dispose();
	} finally {
		tui.stop({ preserveScreen: true });
	}
});

test("BtwSidebarComponent handles multiline paste, Shift+Enter, history, busy queue, Ctrl+X copy, Alt+F, Ctrl+P, and Ctrl+S", () => {
	const events = [];
	const copied = [];
	const state = makeState({
		thread: {
			messages: [{ role: "assistant", text: "Last side reply" }],
		},
	});
	const comp = new BtwSidebarComponent(
		state,
		{ terminal: { columns: 80, rows: 24 }, requestRender() {}, hasActiveSelection: () => false },
		() => ({ appearance: "dark" }),
		() => ({
			hide() {},
			setHidden() {},
			isHidden: () => false,
			focus() {},
			unfocus() {},
			isFocused: () => true,
			getBounds: () => undefined,
		}),
		{
			onSubmit: (t) => events.push(["submit", t]),
			onClose: () => events.push(["close"]),
			onClear: () => events.push(["clear"]),
			onAbort: () => events.push(["abort"]),
			onToggleFullscreen: () => events.push(["fullscreen"]),
			onPickModel: () => events.push(["pickModel"]),
			onPromoteThread: () => events.push(["promote"]),
			onCopyText: (t) => copied.push(t),
		},
		{ fullHeight: false },
	);

	// Multiline bracketed paste + Shift+Enter/Ctrl+J
	comp.handleInput(`${ESC}[200~line one\r\nline two${ESC}[201~`);
	assert.equal(state.threads[0].input, "line one\nline two");
	comp.handleInput("\x0a"); // ctrl+j newline
	assert.equal(state.threads[0].input, "line one\nline two\n");
	const wrapped = wrapBtwInput("a\nb\nc", 3, 20, true, 6);
	assert.equal(wrapped.length, 3);

	// Enter submits even when busy (queueing handled by index.ts)
	state.threads[0].busy = true;
	comp.handleInput("\r");
	assert.deepEqual(events.at(-1), ["submit", "line one\nline two"]);
	assert.equal(state.threads[0].input, "");

	// Up recalls history; Down restores saved draft
	state.threads[0].input = "draft";
	state.threads[0].cursor = 5;
	comp.handleInput(`${ESC}[A`); // up
	assert.equal(state.threads[0].input, "line one\nline two");
	comp.handleInput(`${ESC}[B`); // down
	assert.equal(state.threads[0].input, "draft");

	// Ctrl+X copies last assistant reply when no active selection
	comp.handleInput("\x18");
	assert.deepEqual(copied, ["Last side reply"]);

	// Alt+F toggles fullscreen; Esc exits fullscreen before closing
	state.threads[0].busy = false;
	comp.handleInput(`${ESC}f`);
	assert.deepEqual(events.at(-1), ["fullscreen"]);
	state.fullscreen = true;
	comp.handleInput(`${ESC}`);
	assert.deepEqual(events.at(-1), ["fullscreen"]);
	state.fullscreen = false;
	comp.handleInput(`${ESC}`);
	assert.deepEqual(events.at(-1), ["close"]);

	// Ctrl+P picks model, Ctrl+S promotes
	comp.handleInput("\x10");
	assert.deepEqual(events.at(-1), ["pickModel"]);
	comp.handleInput("\x13");
	assert.deepEqual(events.at(-1), ["promote"]);

	// Clean header uses clickable [⤢] / [100%] badge without footer or empty-state key legends
	const emptyState = makeState({ thread: { messages: [] } });
	const emptyComp = new BtwSidebarComponent(
		emptyState,
		{ terminal: { columns: 80, rows: 24 }, requestRender() {} },
		() => ({ appearance: "dark" }),
		() => ({
			hide() {},
			setHidden() {},
			isHidden: () => false,
			focus() {},
			unfocus() {},
			isFocused: () => true,
			getBounds: () => undefined,
		}),
		{
			onSubmit() {},
			onClose() {},
			onClear() {},
			onAbort() {},
			onToggleFullscreen: () => events.push(["headerZoom"]),
		},
		{ fullHeight: false },
	);
	const emptyLines = emptyComp.render(34).map(stripAnsi);
	const emptyPlain = emptyLines.join("\n");
	assert.match(emptyLines[0], /\[⤢\]/);
	assert.equal(emptyPlain.includes("[Alt+F]"), false);
	assert.equal(emptyPlain.includes("[Esc]"), false);
	assert.equal(emptyPlain.includes("Enter send"), false);
	assert.equal(emptyPlain.includes("Keys: Alt+B"), false);
	const zoomCol = emptyLines[0].indexOf("[⤢]");
	assert.ok(zoomCol >= 2);
	emptyComp.handleMouse({ type: "click", button: "left", clickCount: 1, x: zoomCol, y: 0, width: 34, height: 24 });
	assert.deepEqual(events.at(-1), ["headerZoom"]);
	emptyState.fullscreen = true;
	assert.match(stripAnsi(emptyComp.render(34)[0]), /\[100%\]/);
});

test("btwChatExtension gates Alt+F on state.open, streams non-agy models via streamSimple, queues busy turns, and promotes session", async () => {
	const dir = mkdtempSync(join(tmpdir(), "btw-promote-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	try {
		process.env.PI_CODING_AGENT_DIR = dir;
		const listeners = new Map();
		const handlers = new Map();
		const commands = new Map();
		const inputHandlers = [];
		const switched = [];
		let hidden = true;
		let streamCalls = 0;

		const pi = {
			events: {
				on: (n, fn) => {
					if (!listeners.has(n)) listeners.set(n, new Set());
					listeners.get(n).add(fn);
					return () => listeners.get(n)?.delete(fn);
				},
				emit: (n, p) => {
					for (const fn of listeners.get(n) ?? []) fn(p);
				},
			},
			on: (n, fn) => {
				if (!handlers.has(n)) handlers.set(n, []);
				handlers.get(n).push(fn);
			},
			getThinkingLevel: () => "medium",
			registerShortcut: () => {},
			registerCommand: (n, d) => commands.set(n, d),
			sendUserMessage: () => {},
		};
		const customModel = {
			provider: "openrouter",
			id: "test/model",
			name: "Test Model",
			api: "openai-completions",
			baseUrl: "https://example.com",
			reasoning: false,
			input: ["text"],
			cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
			contextWindow: 128000,
			maxTokens: 4096,
		};
		const fakeTui = { terminal: { columns: 100, rows: 28 }, requestRender() {} };
		const ctx = {
			mode: "tui",
			hasUI: true,
			cwd: dir,
			model: customModel,
			sessionManager: {
				getBranch: () => [],
				getSessionDir: () => dir,
			},
			modelRegistry: {
				getAvailable: () => [customModel],
				streamSimple: () => {
					streamCalls += 1;
					const call = streamCalls;
					return (async function* () {
						yield { type: "text_delta", delta: `stream-${call}-` };
						yield { type: "text_delta", delta: "done" };
						yield { type: "done", reason: "stop" };
					})();
				},
			},
			switchSession: async (file) => {
				switched.push(file);
				return { cancelled: false };
			},
			ui: {
				theme: { appearance: "dark" },
				notify() {},
				onTerminalInput: (fn) => {
					inputHandlers.push(fn);
					return () => {};
				},
				custom: async (factory, opts) => {
					if (opts?.overlayOptions?.visible?.() === false) {
						let captured = null;
						factory(fakeTui, { appearance: "dark" }, null, (v) => {
							captured = v;
						});
						return captured;
					}
					factory(fakeTui, { appearance: "dark" }, null, () => {});
					opts?.onHandle?.({
						hide: () => {
							hidden = true;
						},
						setHidden: (h) => {
							hidden = h;
						},
						isHidden: () => hidden,
						focus() {},
						unfocus() {},
						isFocused: () => true,
						getBounds: () => undefined,
					});
					return undefined;
				},
			},
		};

		btwChatExtension(pi);
		for (const fn of handlers.get("session_start") ?? []) fn({}, ctx);

		// Alt+F ignored while /btw is closed (main editor keeps word-forward)
		assert.equal(inputHandlers[0](`${ESC}f`), undefined);

		// Open /btw with a question -> streams via modelRegistry.streamSimple
		await commands.get("btw").handler("hello world", ctx);
		await new Promise((r) => setTimeout(r, 30));
		assert.equal(hidden, false);
		assert.equal(streamCalls, 1);

		// Alt+F consumed while /btw is open
		assert.deepEqual(inputHandlers[0](`${ESC}f`), { consume: true });

		// Promote creates a real session file and calls switchSession
		await commands.get("btw").handler("promote", ctx);
		assert.equal(switched.length, 1);
		assert.ok(existsSync(switched[0]));
		const jsonl = readFileSync(switched[0], "utf8");
		assert.match(jsonl, /hello world/);
		assert.match(jsonl, /stream-1-done/);
		assert.match(jsonl, /\[btw\] hello world/);

		for (const fn of handlers.get("session_shutdown") ?? []) fn({}, ctx);
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		rmSync(dir, { recursive: true, force: true });
	}
});

test("docked BtwSidebarComponent keeps focus on rightHost across header/model/body clicks and syncs fullscreen on mount/tab switch", async () => {
	const { ScrollView, TuiAltScreen } = await import("@earendil-works/pi-tui");
	const { getOrCreateRightDock } = await import("../../_shared/right-dock.ts");
	const terminal = {
		columns: 120,
		rows: 22,
		kittyProtocolActive: false,
		start() {},
		stop() {},
		async drainInput() {},
		write() {},
		moveBy() {},
		hideCursor() {},
		showCursor() {},
		clearLine() {},
		clearFromCursor() {},
		clearScreen() {},
		setTitle() {},
		setProgress() {},
		setProgramStatus() {},
	};
	const mainScroll = new ScrollView(
		{ render: () => Array.from({ length: 22 }, (_, i) => `MAIN_${i}`), invalidate() {} },
		{ primary: true, follow: "end" },
	);
	const tui = new TuiAltScreen(terminal, false);
	tui.setLayoutRoot(mainScroll);
	tui.start();
	const dir = mkdtempSync(join(tmpdir(), "btw-focus-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	try {
		process.env.PI_CODING_AGENT_DIR = dir;
		const dock = getOrCreateRightDock(tui);
		assert.ok(dock);
		const rightHost = dock.splitRoot.entries?.[2]?.component;
		assert.ok(rightHost);

		const state = makeState({
			thread: {
				messages: [
					{ role: "user", text: "Hello" },
					{ role: "assistant", text: "World reply" },
				],
			},
		});
		let fsState = false;
		let dockSlot = null;
		let modelPickCalls = 0;
		const callOrder = [];
		const comp = new BtwSidebarComponent(
			state,
			tui,
			() => ({ appearance: "dark" }),
			() => ({
				hide() {},
				setHidden() {},
				isHidden: () => false,
				focus: () => {
					callOrder.push("focus");
					dockSlot?.focus();
				},
				unfocus: () => dockSlot?.unfocus(),
				isFocused: () => dockSlot?.isFocused() ?? false,
				getBounds: () => undefined,
			}),
			{
				onSubmit() {},
				onClose() {},
				onClear() {},
				onAbort() {},
				onFocus: () => {
					callOrder.push("focus");
					dockSlot?.focus();
				},
				onToggleFullscreen: () => dockSlot?.toggleFullscreen(),
				onPickModel: () => {
					callOrder.push("pickModel");
					modelPickCalls += 1;
				},
			},
			{ fullHeight: true, getRows: () => 21 },
		);
		dockSlot = dock.register({
			id: "btw-chat",
			side: "right",
			priority: 20,
			isVisible: () => true,
			component: comp,
			onFullscreenChange: (fs) => {
				fsState = fs;
				state.fullscreen = fs;
			},
		});
		const unsubTab = dock.registerTab({ id: "btw-chat", label: "/btw", order: 20, onSelect: () => {} });
		tui.renderNow?.();
		const rb = tui.currentLayout?.root?.children?.at(-1);
		assert.ok(rb);

		// Click tab row (y=1), model row (y=2), and plain transcript row (y=5) — focus must stay on rightHost
		for (const y of [1, 2, 5]) {
			tui.handleMouseEvent({ button: 0, x: rb.rect.x + 3, y, release: false });
			tui.handleMouseEvent({ button: 0, x: rb.rect.x + 3, y, release: true });
			assert.equal(dockSlot.isFocused(), true, `Expected focus on rightHost after click at y=${y}`);
			assert.equal(tui.getFocusedComponent(), rightHost, `TUI focus leaked from rightHost at y=${y}`);
		}
		assert.equal(modelPickCalls, 1);
		const pickIdx = callOrder.indexOf("pickModel");
		assert.ok(pickIdx > 0 && callOrder[pickIdx - 1] === "focus", `Expected focus before pickModel: ${callOrder}`);

		// Typing routes through rightHost into /btw input
		rightHost.handleInput("x");
		assert.equal(state.threads[0].input, "x");

		// Fullscreen clears when higher-priority tab takes over and fires onFullscreenChange(false)
		dockSlot.setFullscreen(true);
		assert.equal(fsState, true);
		const leaderSlot = dock.register({
			id: "alt-leader",
			side: "right",
			priority: 100,
			isVisible: () => true,
			component: { render: () => ["KEYS"], invalidate() {} },
		});
		assert.equal(fsState, false);
		assert.equal(state.fullscreen, false);

		leaderSlot.dispose();
		unsubTab();
		dockSlot.dispose();

		// First-ever /btw fullscreen applies dock fullscreen once async mount finishes
		const handlers = new Map();
		const commands = new Map();
		const pi = {
			events: { on: () => () => {}, emit() {} },
			on: (n, fn) => {
				if (!handlers.has(n)) handlers.set(n, []);
				handlers.get(n).push(fn);
			},
			getThinkingLevel: () => "medium",
			registerShortcut() {},
			registerCommand: (n, d) => commands.set(n, d),
			sendUserMessage() {},
		};
		const ctx = {
			mode: "tui",
			hasUI: true,
			cwd: dir,
			model: { provider: "antigravity", id: "gemini-4-neon", name: "Gemini 4 Neon", reasoning: true },
			sessionManager: { getBranch: () => [], getSessionDir: () => dir },
			ui: {
				theme: { appearance: "dark" },
				notify() {},
				onTerminalInput: () => () => {},
				custom: async (factory, opts) => {
					if (opts?.overlayOptions?.visible?.() === false) {
						let captured = null;
						factory(tui, { appearance: "dark" }, null, (v) => {
							captured = v;
						});
						return captured;
					}
					return undefined;
				},
			},
		};
		btwChatExtension(pi);
		for (const fn of handlers.get("session_start") ?? []) fn({}, ctx);
		await commands.get("btw").handler("fullscreen", ctx);
		await new Promise((r) => setTimeout(r, 30));
		const activeRight = tui.currentLayout?.root?.children?.[0];
		assert.equal(activeRight?.rect?.width, 120, "First-ever /btw fullscreen must expand to full 120 cols");
		for (const fn of handlers.get("session_shutdown") ?? []) fn({}, ctx);
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		tui.stop({ preserveScreen: true });
		rmSync(dir, { recursive: true, force: true });
	}
});

test("docked /btw shifted into middle slot by far-right Keys bounds ScrollView drag-selection cleanly", async () => {
	const { ScrollView, TuiAltScreen } = await import("@earendil-works/pi-tui");
	const { computeCompactLeftWidth, getOrCreateRightDock } = await import("../../_shared/right-dock.ts");
	const copiedTexts = [];
	const terminal = {
		columns: 160,
		rows: 24,
		kittyProtocolActive: false,
		start() {},
		stop() {},
		async drainInput() {},
		write() {},
		moveBy() {},
		hideCursor() {},
		showCursor() {},
		clearLine() {},
		clearFromCursor() {},
		clearScreen() {},
		setTitle() {},
		setProgress() {},
		setProgramStatus() {},
	};
	const mainScroll = new ScrollView(
		{ render: () => Array.from({ length: 24 }, (_, i) => `MAIN_COL_ROW_${i}`), invalidate() {} },
		{ primary: true, follow: "end" },
	);
	const tui = new TuiAltScreen(terminal, false, undefined, {
		copyOnSelect: true,
		copySelection: async (text) => {
			copiedTexts.push(text);
			return true;
		},
	});
	tui.setLayoutRoot(mainScroll);
	tui.start();
	try {
		const dock = getOrCreateRightDock(tui);
		assert.ok(dock);
		const leftPane = dock.register({
			id: "left-rail",
			side: "left",
			priority: 10,
			isVisible: () => true,
			preferredWidth: (cols) => computeCompactLeftWidth(cols),
			component: { render: (w) => Array.from({ length: 24 }, () => "L".repeat(w)), invalidate() {} },
		});
		const state = makeState({
			thread: {
				messages: [
					{ role: "user", text: "BTW_MIDDLE_ASK" },
					{ role: "assistant", text: "BTW_MIDDLE_ONE\nBTW_MIDDLE_TWO" },
				],
			},
		});
		const comp = new BtwSidebarComponent(
			state,
			tui,
			() => ({ appearance: "dark" }),
			() => ({
				hide() {},
				setHidden() {},
				isHidden: () => false,
				focus() {},
				unfocus() {},
				isFocused: () => true,
				getBounds: () => undefined,
			}),
			{ onSubmit() {}, onClose() {}, onClear() {}, onAbort() {} },
			{ fullHeight: true, getRows: () => 24 },
		);
		const btwPane = dock.register({
			id: "btw-chat",
			side: "right",
			priority: 20,
			equalCenterSplit: true,
			isVisible: () => true,
			preferredWidth: (cols, _rows, both, ctx) => {
				const rail = both || ctx?.farRightVisible ? computeCompactLeftWidth(cols) : 0;
				return Math.max(24, Math.floor((cols - rail) / 2));
			},
			component: comp,
		});
		const keysPane = dock.register({
			id: "alt-leader-aux",
			side: "far-right",
			priority: 30,
			suppressLeft: true,
			isVisible: () => true,
			preferredWidth: (cols) => computeCompactLeftWidth(cols),
			component: { render: (w) => Array.from({ length: 24 }, () => `KEYS_${"X".repeat(w - 5)}`), invalidate() {} },
		});
		tui.renderNow?.();

		const children = tui.currentLayout?.root?.children ?? [];
		assert.deepEqual(
			children.map((c) => c.rect.width),
			[68, 67, 25],
		);
		const middleBox = children[1];
		assert.ok(middleBox);
		const xStart = middleBox.rect.x + 2;
		const xEnd = middleBox.rect.x + middleBox.rect.width - 2;
		tui.handleMouseEvent({ button: 0, x: xStart, y: 3, release: false });
		tui.handleMouseEvent({ button: 32, x: xEnd, y: 7, release: false });
		tui.handleMouseEvent({ button: 0, x: xEnd, y: 7, release: true });
		await new Promise((r) => setTimeout(r, 10));

		assert.ok(copiedTexts.length >= 1, "Expected drag release inside shifted /btw to copy selection");
		const selected = copiedTexts.at(-1);
		assert.match(selected, /BTW_MIDDLE/);
		assert.doesNotMatch(selected, /MAIN_COL_ROW/);
		assert.doesNotMatch(selected, /KEYS_/);
		assert.doesNotMatch(selected, /│/);

		keysPane.dispose();
		btwPane.dispose();
		leftPane.dispose();
	} finally {
		tui.stop({ preserveScreen: true });
	}
});

test("parseAgyStreamLine, formatAgyToolStep, and parseAgyJsonOutput handle NDJSON events, errors, subagents, and legacy JSON", () => {
	assert.equal(parseAgyStreamLine("warning: banner line"), null);
	assert.equal(parseAgyStreamLine(""), null);

	assert.deepEqual(parseAgyStreamLine(JSON.stringify({ event: "init", conversation_id: "cid-init", init: {} })), {
		kind: "init",
		conversationId: "cid-init",
	});

	assert.equal(
		parseAgyStreamLine(JSON.stringify({ event: "step_update", step_update: { step_type: "user_input" } })),
		null,
	);
	assert.equal(
		parseAgyStreamLine(JSON.stringify({ event: "step_update", step_update: { step_type: "checkpoint" } })),
		null,
	);

	assert.deepEqual(
		parseAgyStreamLine(
			JSON.stringify({
				event: "step_update",
				step_update: { step_index: 2, state: "ACTIVE", step_type: "agent_response", text_delta: "Hello " },
			}),
		),
		{ kind: "text_delta", stepIndex: 2, state: "ACTIVE", delta: "Hello " },
	);

	const readStep = formatAgyToolStep({
		step_index: 3,
		state: "DONE",
		step_type: "tool",
		tool_name: "read_file",
		duration_seconds: 1.4,
		tool_info: {
			name: "read_file",
			parameters: { Path: "/repo/src/backend.ts", StartLine: 10, EndLine: 25 },
		},
	});
	assert.deepEqual(readStep, {
		stepIndex: 3,
		state: "DONE",
		toolName: "read_file",
		summary: "Analyzed backend.ts #L10-25",
		durationSeconds: 1.4,
	});

	const searchStep = parseAgyStreamLine(
		JSON.stringify({
			event: "step_update",
			step_update: {
				step_index: 4,
				state: "ACTIVE",
				step_type: "tool",
				tool_name: "grep_search",
				tool_info: { name: "grep_search", parameters: JSON.stringify({ Query: "registerTab" }) },
			},
		}),
	);
	assert.equal(searchStep?.kind, "tool_step");
	assert.equal(searchStep?.step.summary, "Searching registerTab");

	const errCmdStep = formatAgyToolStep({
		step_index: 5,
		state: "DONE",
		step_type: "tool",
		tool_name: "run_command",
		tool_info: {
			name: "run_command",
			parameters: { CommandLine: "npm test", toolSummary: "Run tests" },
			error: "\nCommand failed with exit code 1\nstack trace",
		},
	});
	assert.equal(errCmdStep?.summary, "Ran Run tests");
	assert.equal(errCmdStep?.isError, true);
	assert.equal(errCmdStep?.detail, "Command failed with exit code 1");

	const subStep = formatAgyToolStep({
		step_index: 6,
		state: "ACTIVE",
		step_type: "tool",
		tool_name: "invoke_subagent",
		subagent_info: { subagents: [{ type_name: "research", role: "Code Scout" }] },
	});
	assert.equal(subStep?.summary, "Delegating Code Scout");

	const resultEv = parseAgyStreamLine(
		JSON.stringify({
			event: "result",
			conversation_id: "cid-top",
			result: { status: "SUCCESS", response: "Final answer" },
		}),
	);
	assert.deepEqual(resultEv, {
		kind: "result",
		result: { conversationId: "cid-top", response: "Final answer", status: "SUCCESS", error: undefined },
	});

	const unwrapped = parseAgyJsonOutput(
		JSON.stringify({
			event: "result",
			result: { conversation_id: "cid-wrap", status: "SUCCESS", response: "Wrapped" },
		}),
	);
	assert.deepEqual(unwrapped, {
		conversationId: "cid-wrap",
		response: "Wrapped",
		status: "SUCCESS",
		error: undefined,
	});

	const legacyEv = parseAgyStreamLine(
		JSON.stringify({ conversation_id: "cid-leg", status: "SUCCESS", response: "Legacy" }),
	);
	assert.deepEqual(legacyEv, {
		kind: "legacy_result",
		result: { conversationId: "cid-leg", response: "Legacy", status: "SUCCESS", error: undefined },
	});

	const flatResultEv = parseAgyStreamLine(
		JSON.stringify({ event: "result", conversation_id: "cid-flat", status: "ERROR", error: "boom" }),
	);
	assert.deepEqual(flatResultEv, {
		kind: "result",
		result: { conversationId: "cid-flat", response: "", status: "ERROR", error: "boom" },
	});
});

test("runAgyBtwTurn streams NDJSON deltas and tool steps incrementally across chunk and UTF-8 splits and dedups final result", async () => {
	const dir = mkdtempSync(join(tmpdir(), "btw-stream-"));
	try {
		const streamScript = join(dir, "fake-agy-stream.mjs");
		writeFileSync(
			streamScript,
			[
				`#!${process.execPath}`,
				`const write = (obj) => process.stdout.write(JSON.stringify(obj) + "\\n");`,
				`const wait = (ms) => new Promise((r) => setTimeout(r, ms));`,
				`process.stdout.write("warning: noisy banner\\n");`,
				`write({ event: "init", conversation_id: "cid-stream-1", init: {} });`,
				`await wait(15);`,
				`write({ event: "step_update", step_update: { step_index: 1, state: "ACTIVE", step_type: "tool", tool_name: "read_file", tool_info: { name: "read_file", parameters: { Path: "/repo/a.ts", StartLine: 1, EndLine: 5 } } } });`,
				`await wait(15);`,
				`write({ event: "step_update", step_update: { step_index: 1, state: "DONE", step_type: "tool", tool_name: "read_file", duration_seconds: 1.2, tool_info: { name: "read_file", parameters: { Path: "/repo/a.ts", StartLine: 1, EndLine: 5 } } } });`,
				// Split a multi-byte UTF-8 character across two stdout chunks
				`const lineBuf = Buffer.from(JSON.stringify({ event: "step_update", step_update: { step_index: 2, state: "ACTIVE", step_type: "agent_response", text_delta: "Hello 🚀 " } }) + "\\n", "utf8");`,
				`const emojiIdx = lineBuf.indexOf(Buffer.from("🚀"));`,
				`process.stdout.write(lineBuf.subarray(0, emojiIdx + 2));`,
				`await wait(15);`,
				`process.stdout.write(lineBuf.subarray(emojiIdx + 2));`,
				`await wait(15);`,
				`write({ event: "step_update", step_update: { step_index: 2, state: "DONE", step_type: "agent_response", text_delta: "world" } });`,
				`await wait(15);`,
				`write({ event: "result", result: { conversation_id: "cid-stream-1", status: "SUCCESS", response: "Hello 🚀 world" } });`,
			].join("\n"),
		);
		chmodSync(streamScript, 0o755);

		const seen = [];
		const res = await runAgyBtwTurn({
			cwd: dir,
			prompt: "explain",
			bin: streamScript,
			onConversationId: (cid) => seen.push(["init", cid]),
			onToolStep: (step) => seen.push(["tool", step.state, step.summary]),
			onTextDelta: (stepIndex, delta) => seen.push(["delta", stepIndex, delta]),
		});

		assert.deepEqual(res, {
			conversationId: "cid-stream-1",
			response: "Hello 🚀 world",
			status: "SUCCESS",
			error: undefined,
		});
		assert.deepEqual(seen, [
			["init", "cid-stream-1"],
			["tool", "ACTIVE", "Analyzing a.ts #L1-5"],
			["tool", "DONE", "Analyzed a.ts #L1-5"],
			["delta", 2, "Hello 🚀 "],
			["delta", 2, "world"],
		]);

		// Mid-stream crash (non-zero exit after partial text without result event) must reject
		const crashScript = join(dir, "fake-agy-crash.mjs");
		writeFileSync(
			crashScript,
			[
				`#!${process.execPath}`,
				`process.stdout.write(JSON.stringify({ event: "step_update", step_update: { step_index: 1, state: "ACTIVE", step_type: "agent_response", text_delta: "partial" } }) + "\\n");`,
				`process.stderr.write("fatal crash\\n");`,
				`process.exit(1);`,
			].join("\n"),
		);
		chmodSync(crashScript, 0o755);
		await assert.rejects(() => runAgyBtwTurn({ cwd: dir, prompt: "boom", bin: crashScript }), /fatal crash/);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("BtwSidebarComponent renders interleaved tool steps, error details, block details toggle, Ctrl+X clean copy, and row-0/row-1 hitboxes", () => {
	const events = [];
	const copied = [];
	const state = makeState({
		thread: {
			id: 1,
			busy: true,
			messages: [
				{ role: "user", text: "Check backend" },
				{
					role: "assistant",
					text: "Clean final answer",
					blocks: [
						{
							type: "tool",
							step: {
								stepIndex: 1,
								state: "DONE",
								toolName: "read_file",
								summary: "Analyzed backend.ts #L1-20",
								durationSeconds: 1.4,
							},
						},
						{
							type: "tool",
							step: {
								stepIndex: 2,
								state: "DONE",
								toolName: "run_command",
								summary: "Ran unit tests",
								isError: true,
								detail: "exit status 1",
							},
						},
						{
							type: "text",
							stepIndex: 3,
							text: "Clean final answer\n\n<details>\n<summary>Trace</summary>\n\n- Hidden note\n</details>",
						},
					],
				},
			],
		},
	});
	const comp = new BtwSidebarComponent(
		state,
		{ terminal: { columns: 100, rows: 24 }, requestRender() {}, hasActiveSelection: () => false },
		() => ({ appearance: "dark" }),
		() => ({ isFocused: () => true }),
		{
			onSubmit() {},
			onClose() {},
			onClear() {},
			onAbort() {},
			onToggleFullscreen: () => events.push("zoom"),
			onPromoteThread: () => events.push("promote"),
			onNewThread: () => events.push("new"),
			onCloseThread: () => events.push("close"),
			onPickModel: () => events.push("model"),
			onCopyText: (t) => copied.push(t),
		},
		{ fullHeight: true },
	);

	const rawLines = comp.render(48);
	assert.equal(rawLines.length, 24);
	for (const line of rawLines) {
		assert.equal(visibleWidth(line), 48);
		assert.doesNotMatch(line, BG_TRUECOLOR_RE);
	}
	const plainLines = rawLines.map(stripAnsi);
	const plain = plainLines.join("\n");
	assert.match(plainLines[0], /thinking…/);
	assert.match(plainLines[0], /\[⤢\] \[↗\] \[\+\] \[×\]/);
	assert.equal(plain.includes("BTW side chat"), false);
	assert.equal(/\bready\b/.test(plain), false);
	assert.doesNotMatch(plain, /^│ BTW\s*│?$/m);
	assert.match(plain, /· Analyzed backend\.ts #L1-20 1\.4s/);
	assert.match(plain, /× Ran unit tests failed/);
	assert.match(plain, /exit status 1/);
	assert.match(plain, /▸ Trace/);
	assert.doesNotMatch(plain, /Hidden note/);

	// Click details header inside a block message
	const traceRow = plainLines.findIndex((l) => l.includes("▸ Trace"));
	assert.ok(traceRow >= 3);
	comp.handleMouse({ type: "click", button: "left", clickCount: 1, x: 5, y: traceRow, width: 48, height: 24 });
	assert.match(comp.render(48).map(stripAnsi).join("\n"), /Hidden note/);

	// Ctrl+X copies clean msg.text without tool steps
	comp.handleInput("\x18");
	assert.deepEqual(copied, ["Clean final answer"]);

	// Row-0 controls ([⤢], [↗], [+], [×]) and row-1 model hitbox
	const row0 = plainLines[0];
	for (const [label, expected] of [
		["[⤢]", "zoom"],
		["[↗]", "promote"],
		["[+]", "new"],
		["[×]", "close"],
	]) {
		const col = row0.indexOf(label);
		assert.ok(col >= 2, `expected ${label} on row 0: ${row0}`);
		comp.handleMouse({ type: "click", button: "left", clickCount: 1, x: col, y: 0, width: 48, height: 24 });
		assert.equal(events.at(-1), expected);
	}
	comp.handleMouse({ type: "click", button: "left", clickCount: 1, x: 4, y: 1, width: 48, height: 24 });
	assert.equal(events.at(-1), "model");
});
