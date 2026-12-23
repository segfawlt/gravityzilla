import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import {
	classifyAttachment,
	findRecentScreenshots,
	isMainEditorFocused,
	isProtectedMediaPath,
	parseDroppedPaths,
	probeClipboardAttachments,
} from "../attachments.ts";
import { extractCopyTargets, runClipCommand } from "../clip.ts";
import chatMediaExtension from "../index.ts";
import {
	MediaRegistry,
	renderChafaSymbols,
	resolveChafaBinary,
	resolveDotBinary,
	sanitizeChafaOutput,
	sanitizeViewerLabel,
	transformMediaMarkdown,
	wrapAnsiLinesForMarkdown,
} from "../preview.ts";

const ESC = "\x1b";

test("isProtectedMediaPath blocks secret dirs and credentials while allowing .env.example and normal files", () => {
	const home = "/tmp/fake-home-user";
	assert.equal(isProtectedMediaPath(`${home}/Downloads/shot.png`, home), true);
	assert.equal(isProtectedMediaPath("~/Downloads/shot.png", home), true);
	assert.equal(isProtectedMediaPath(`${home}/.ssh/id_rsa`, home), true);
	assert.equal(isProtectedMediaPath("~/.gnupg/secring.gpg", home), true);
	assert.equal(isProtectedMediaPath("~/.aws/credentials", home), true);
	assert.equal(isProtectedMediaPath("/proj/.env", home), true);
	assert.equal(isProtectedMediaPath("/proj/.env.local", home), true);
	assert.equal(isProtectedMediaPath("/proj/tls/server.pem", home), true);
	assert.equal(isProtectedMediaPath("/proj/private.key", home), true);
	assert.equal(isProtectedMediaPath("/proj/google-credentials.json", home), true);
	assert.equal(isProtectedMediaPath("~/.git-credentials", home), true);

	assert.equal(isProtectedMediaPath("/proj/.env.example", home), false);
	assert.equal(isProtectedMediaPath("/proj/.env.sample", home), false);
	assert.equal(isProtectedMediaPath("/proj/.env.template", home), false);
	assert.equal(isProtectedMediaPath(`${home}/Pictures/Screenshots/a.png`, home), false);
	assert.equal(isProtectedMediaPath("/proj/src/index.ts", home), false);
});

test("parseDroppedPaths accepts dropped files, rejects protected paths without statting, and ignores normal prose/code", () => {
	const dir = mkdtempSync(join(tmpdir(), "chat-media-drop-"));
	const home = join(dir, "home");
	try {
		const img = join(dir, "screen.png");
		const doc = join(dir, "notes.md");
		writeFileSync(img, Buffer.from("png"));
		writeFileSync(doc, "hello");

		// Normal prose/code with slashes must return null
		assert.equal(parseDroppedPaths("check /api/v1/users and foo/bar", dir, home), null);
		assert.equal(parseDroppedPaths("const x = a / b;\nconsole.log(x);", dir, home), null);

		// Existing dropped files (bracketed + file:// URI)
		const res = parseDroppedPaths(`${ESC}[200~${img}\n${doc}${ESC}[201~`, dir, home);
		assert.deepEqual(res, { paths: [img, doc], rejectedProtected: [] });
		const uriRes = parseDroppedPaths(`file://${img}`, dir, home);
		assert.deepEqual(uriRes, { paths: [img], rejectedProtected: [] });

		// Protected path rejected WITHOUT calling isFileFn
		let statCalled = false;
		const protRes = parseDroppedPaths("~/Downloads/secret.png", dir, home, () => {
			statCalled = true;
			return true;
		});
		assert.equal(statCalled, false);
		assert.equal(protRes?.paths.length, 0);
		assert.equal(protRes?.rejectedProtected.length, 1);

		// Mixed dropped valid file + protected path
		const mixed = parseDroppedPaths(`${img}\n${home}/.ssh/id_rsa`, dir, home);
		assert.deepEqual(mixed?.paths, [img]);
		assert.equal(mixed?.rejectedProtected.length, 1);

		// Classify
		assert.equal(classifyAttachment(img).kind, "image");
		assert.equal(classifyAttachment(doc).kind, "file");
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("findRecentScreenshots excludes ~/Downloads and sorts newest first", () => {
	const dir = mkdtempSync(join(tmpdir(), "chat-media-shots-"));
	const home = join(dir, "home");
	const dlDir = join(home, "Downloads");
	const shotsDir = join(home, "Pictures", "Screenshots");
	const tmpDir = join(dir, "tmp");
	try {
		mkdirSync(dlDir, { recursive: true });
		mkdirSync(shotsDir, { recursive: true });
		mkdirSync(tmpDir, { recursive: true });

		const dlImg = join(dlDir, "blocked.png");
		const oldShot = join(shotsDir, "old.png");
		const newShot = join(tmpDir, "pi-clipboard-new.png");
		const unrelatedTmp = join(tmpDir, "random.png");
		writeFileSync(dlImg, "x");
		writeFileSync(oldShot, "x");
		writeFileSync(newShot, "x");
		writeFileSync(unrelatedTmp, "x");

		utimesSync(oldShot, 1000, 1000);
		utimesSync(newShot, 2000, 2000);
		utimesSync(dlImg, 9000, 9000);
		utimesSync(unrelatedTmp, 8000, 8000);

		const found = findRecentScreenshots(home, 10, tmpDir);
		assert.deepEqual(found, [newShot, oldShot]);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("probeClipboardAttachments reads Linux image bytes into tracked temp file and isMainEditorFocused guards sidebars", () => {
	const dir = mkdtempSync(join(tmpdir(), "chat-media-clip-"));
	const tracked = [];
	try {
		const res = probeClipboardAttachments({
			platform: "linux",
			env: { WAYLAND_DISPLAY: "wayland-0" },
			tmpDir: dir,
			homeDir: join(dir, "home"),
			cwd: dir,
			trackTempFile: (p) => tracked.push(p),
			runner: (cmd, args) => {
				if (cmd === "wl-paste" && args.includes("text/uri-list")) {
					return { status: 1, stdout: Buffer.alloc(0) };
				}
				if (cmd === "wl-paste" && args.includes("--list-types")) {
					return { status: 0, stdout: Buffer.from("text/plain\nimage/png\n") };
				}
				if (cmd === "wl-paste" && args.includes("image/png")) {
					return { status: 0, stdout: Buffer.from([0x89, 0x50, 0x4e, 0x47]) };
				}
				return { status: 1, stdout: Buffer.alloc(0) };
			},
		});
		assert.ok(res);
		assert.equal(res.isTemp, true);
		assert.equal(res.paths.length, 1);
		assert.deepEqual(tracked, res.paths);

		// Main editor has onExtensionShortcut (and render); sidebars/modals do not
		assert.equal(
			isMainEditorFocused({ getFocusedComponent: () => ({ render: () => [], onExtensionShortcut: () => false }) }),
			true,
		);
		assert.equal(isMainEditorFocused({ getFocusedComponent: () => ({ render: () => [] }) }), false);
		assert.equal(isMainEditorFocused(null), false);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("renderChafaSymbols passes --probe=off, sanitizes resets, and transformMediaMarkdown skips streaming", () => {
	const calls = [];
	const lines = renderChafaSymbols("/tmp/sample.png", {
		cols: 20,
		rows: 6,
		chafaBin: "/usr/bin/chafa",
		homeDir: "/tmp/other-home",
		runner: (cmd, args) => {
			calls.push({ cmd, args });
			return { status: 0, stdout: `${ESC}[0m${ESC}[38;2;255;0;0m▄${ESC}[0m\r\n${ESC}[2Jline2\n` };
		},
	});
	assert.equal(calls.length, 1);
	assert.ok(calls[0].args.includes("--probe=off"));
	assert.ok(calls[0].args.includes("/tmp/sample.png"));
	assert.deepEqual(sanitizeChafaOutput(`${ESC}[0mhi${ESC}[0m\n${ESC}[2Jok\n`), [
		`${ESC}[39;22;23;24;27;29m${ESC}[49mhi${ESC}[39;22;23;24;27;29m${ESC}[49m`,
		"ok",
	]);
	assert.ok(lines && lines.length === 2);

	const wrapped = wrapAnsiLinesForMarkdown(["a`b", "c"]);
	assert.match(wrapped, /``a`b`` {2}\n`c`/);

	const dir = mkdtempSync(join(tmpdir(), "chat-media-md-"));
	try {
		const img = join(dir, "pic.png");
		writeFileSync(img, "fake");
		const registry = new MediaRegistry();
		const src = `See ![pic](${img})\n\n\`\`\`mermaid\ngraph LR\n  A-->B\n\`\`\`\n\n\`\`\`dot\ndigraph G { A -> B; }\n\`\`\``;

		// Streaming skips transformation completely
		assert.equal(transformMediaMarkdown(src, { isStreaming: true, availableWidth: 60 }, { registry, cwd: dir }), src);
		assert.equal(registry.list().length, 0);

		const out = transformMediaMarkdown(
			src,
			{ isStreaming: false, availableWidth: 60 },
			{
				registry,
				cwd: dir,
				homeDir: join(dir, "home"),
				chafaBin: "/usr/bin/chafa",
				dotBin: "/usr/bin/dot",
				tmpDir: dir,
				runner: (cmd) => {
					if (cmd === "/usr/bin/dot") return { status: 0, stdout: "" };
					return { status: 0, stdout: "▄▀\n" };
				},
			},
		);
		assert.match(out, /\[Image #1: pic — \/view 1 for full-res\]/);
		assert.match(out, /\[Diagram #2 — \/view 2\]/);
		assert.equal(out.includes("Alt+,"), false);
		assert.match(out, /\[Diagram #3 \(Graphviz\) — \/view 3 for full-res\]/);
		assert.equal(registry.list().length, 3);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("real dot -> chafa preview pipeline works when installed", () => {
	const dot = resolveDotBinary();
	const chafa = resolveChafaBinary();
	if (!dot || !chafa) return;
	const dir = mkdtempSync(join(tmpdir(), "chat-media-real-"));
	try {
		const registry = new MediaRegistry();
		const out = transformMediaMarkdown(
			"```dot\ndigraph G { A -> B; }\n```",
			{ isStreaming: false, availableWidth: 48 },
			{ registry, cwd: dir, tmpDir: dir, appearance: "dark" },
		);
		assert.match(out, /\[Diagram #1 \(Graphviz\) — \/view 1 for full-res\]/);
		assert.match(out, /▄|▀|█/);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("extractCopyTargets and runClipCommand return newest code blocks then replies", async () => {
	const branch = [
		{
			type: "message",
			message: { role: "assistant", content: "First reply\n\n```js\nconsole.log(1)\n```" },
		},
		{
			type: "message",
			message: {
				role: "assistant",
				content: [{ type: "text", text: "Second reply\n\n```ts\nconst a = 1;\nconst b = 2;\n```" }],
			},
		},
	];
	const targets = extractCopyTargets(branch);
	assert.equal(targets.length, 4);
	assert.equal(targets[0].kind, "code");
	assert.equal(targets[0].lang, "ts");
	assert.equal(targets[1].kind, "code");
	assert.equal(targets[1].lang, "js");
	assert.equal(targets[2].kind, "reply");
	assert.match(targets[2].text, /Second reply/);

	const copied = [];
	const notices = [];
	const ctx = {
		sessionManager: { getBranch: () => branch },
		ui: {
			notify: (msg) => notices.push(msg),
			select: async (_title, labels) => labels[0],
		},
	};
	await runClipCommand("code", ctx, { copyFn: async (t) => copied.push(t) });
	assert.equal(copied[0], "const a = 1;\nconst b = 2;");
	await runClipCommand("latest", ctx, { copyFn: async (t) => copied.push(t) });
	assert.match(copied[1], /Second reply/);
	await runClipCommand("", ctx, { copyFn: async (t) => copied.push(t) });
	assert.equal(copied[2], "const a = 1;\nconst b = 2;");
	assert.equal(notices.length, 3);
});

test("chatMediaExtension skips slash commands and transforms vision vs text-only payloads", async () => {
	const dir = mkdtempSync(join(tmpdir(), "chat-media-ext-"));
	try {
		const validPng = Buffer.from(
			"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
			"base64",
		);
		const imgPath = join(dir, "tiny.png");
		writeFileSync(imgPath, validPng);

		const handlers = new Map();
		const commands = new Map();
		const widgets = new Map();
		const notices = [];
		const pi = {
			events: {
				on: () => () => {},
				emit: () => {},
			},
			on: (name, fn) => {
				if (!handlers.has(name)) handlers.set(name, []);
				handlers.get(name).push(fn);
			},
			registerMarkdownTransformer: () => {},
			registerCommand: (name, def) => commands.set(name, def),
			sendUserMessage: () => {},
		};
		const ctxVision = {
			mode: "tui",
			hasUI: true,
			cwd: dir,
			model: { provider: "antigravity", id: "gemini-4-neon", input: ["text", "image"] },
			sessionManager: { getBranch: () => [] },
			ui: {
				theme: { appearance: "dark", fg: (_c, t) => t },
				notify: (m) => notices.push(m),
				setWidget: (k, v) => widgets.set(k, v),
				onTerminalInput: () => () => {},
			},
		};

		chatMediaExtension(pi);
		for (const fn of handlers.get("session_start") ?? []) fn({}, ctxVision);

		// Queue image via /attach <path>
		await commands.get("attach").handler(imgPath, ctxVision);
		assert.ok(widgets.get("chat-media-attachments"));

		// Slash command MUST NOT drain queued attachments
		const inputFn = handlers.get("input")[0];
		const slashRes = await inputFn({ text: "/compact", source: "interactive" }, ctxVision);
		assert.deepEqual(slashRes, { action: "continue" });
		assert.ok(widgets.get("chat-media-attachments"));

		// Vision prompt attaches base64 ImageContent
		const visionRes = await inputFn({ text: "look at this", source: "interactive" }, ctxVision);
		assert.equal(visionRes.action, "transform");
		assert.match(visionRes.text, /\[Attached Image #1:/);
		assert.equal(visionRes.images?.length, 1);
		assert.equal(visionRes.images[0].type, "image");
		assert.equal(widgets.get("chat-media-attachments"), undefined);

		// Text-only model (gemini-web) falls back to <attached_file> + warning
		const ctxText = {
			...ctxVision,
			model: { provider: "gemini-web", id: "carbon:tasks", input: ["text"] },
		};
		await commands.get("attach").handler(imgPath, ctxText);
		const textRes = await inputFn({ text: "describe", source: "interactive" }, ctxText);
		assert.equal(textRes.action, "transform");
		assert.match(textRes.text, /<attached_file path="/);
		assert.equal(textRes.images, undefined);
		assert.ok(notices.some((m) => /text-only/i.test(m)));

		for (const fn of handlers.get("session_shutdown") ?? []) fn({}, ctxText);
		assert.equal(widgets.get("chat-media-attachments"), undefined);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("review regressions: secret symlinks, .envrc/.env-prod, label sanitization, chunked paste, /attach send, /view latest, and marker recovery", async () => {
	const dir = mkdtempSync(join(tmpdir(), "chat-media-reg-"));
	const home = join(dir, "home");
	const dlDir = join(home, "Downloads");
	const shotsLink = join(home, "Pictures");
	try {
		mkdirSync(dlDir, { recursive: true });
		writeFileSync(join(dlDir, "secret.png"), "x");
		symlinkSync(dlDir, shotsLink);
		assert.equal(isProtectedMediaPath("/proj/.envrc", home), true);
		assert.equal(isProtectedMediaPath("/proj/.env-prod", home), true);
		assert.equal(isProtectedMediaPath("/proj/credentials/token.png", home), true);
		assert.equal(isProtectedMediaPath("file://invalid/%zz", home), true);
		assert.deepEqual(findRecentScreenshots(home, 10, join(dir, "empty-tmp")), []);

		const linkToSecret = join(dir, "link-secret.png");
		symlinkSync(join(dlDir, "secret.png"), linkToSecret);
		let statted = false;
		const dropSym = parseDroppedPaths(linkToSecret, dir, home, () => {
			statted = true;
			return true;
		});
		assert.equal(statted, false);
		assert.equal(dropSym?.paths.length, 0);
		assert.equal(dropSym?.rejectedProtected.length, 1);

		// Viewer label strips raw ESC and control chars
		assert.equal(sanitizeViewerLabel(`pic${ESC}[31m\n\tname`), "pic [31m name");

		// Multi-chunk bracketed paste + /attach send + /view latest + marker re-hydration
		const validPng = Buffer.from(
			"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
			"base64",
		);
		const imgPath = join(dir, "chunk.png");
		writeFileSync(imgPath, validPng);
		const { setActiveTui } = await import("../../_shared/right-dock.ts");
		setActiveTui({
			getFocusedComponent: () => ({ render: () => [], onExtensionShortcut: () => false }),
		});

		const handlers = new Map();
		const commands = new Map();
		const sent = [];
		const notices = [];
		let termInput = null;
		const pi = {
			events: { on: () => () => {}, emit() {} },
			on: (n, fn) => {
				if (!handlers.has(n)) handlers.set(n, []);
				handlers.get(n).push(fn);
			},
			registerMarkdownTransformer() {},
			registerCommand: (n, d) => commands.set(n, d),
			sendUserMessage: (content, opts) => sent.push({ content, opts }),
		};
		const ctx = {
			mode: "tui",
			hasUI: true,
			isIdle: () => true,
			cwd: dir,
			model: { provider: "antigravity", id: "gemini-4-neon", input: ["text", "image"] },
			sessionManager: { getBranch: () => [] },
			ui: {
				theme: { appearance: "dark", fg: (_c, t) => t },
				notify: (m) => notices.push(m),
				setWidget() {},
				onTerminalInput: (fn) => {
					termInput = fn;
					return () => {};
				},
				select: async () => undefined,
			},
		};
		chatMediaExtension(pi);
		for (const fn of handlers.get("session_start") ?? []) fn({}, ctx);

		// 3-chunk dropped image path
		assert.deepEqual(termInput(`${ESC}[200~${imgPath.slice(0, 6)}`), { consume: true });
		assert.deepEqual(termInput(imgPath.slice(6, 12)), { consume: true });
		assert.deepEqual(termInput(`${imgPath.slice(12)}${ESC}[201~`), { consume: true });

		// 3-chunk normal code paste re-emitted intact via { data }
		assert.deepEqual(termInput(`${ESC}[200~const x`), { consume: true });
		assert.deepEqual(termInput(" = "), { consume: true });
		assert.deepEqual(termInput(`1;${ESC}[201~`), { data: `${ESC}[200~const x = 1;${ESC}[201~` });

		// /attach send <caption...> drains queue and sends multimodal payload
		await commands.get("attach").handler("send check this", ctx);
		assert.equal(sent.length, 1);
		assert.ok(Array.isArray(sent[0].content));
		assert.equal(sent[0].content[1].type, "image");

		// /view latest finds #1 instead of failing silently (disable live TMUX/DISPLAY popups in test)
		const prevTmux = process.env.TMUX;
		const prevDisplay = process.env.DISPLAY;
		const prevWayland = process.env.WAYLAND_DISPLAY;
		delete process.env.TMUX;
		delete process.env.DISPLAY;
		delete process.env.WAYLAND_DISPLAY;
		try {
			await commands.get("view").handler("latest", ctx);
		} finally {
			if (prevTmux !== undefined) process.env.TMUX = prevTmux;
			if (prevDisplay !== undefined) process.env.DISPLAY = prevDisplay;
			if (prevWayland !== undefined) process.env.WAYLAND_DISPLAY = prevWayland;
		}
		assert.ok(!notices.some((m) => /not found/i.test(m)));
		assert.ok(notices.some((m) => /No graphical display/i.test(m)));

		// Restored marker from failed /compact re-hydrates image bytes on re-send
		const inputFn = handlers.get("input")[0];
		const rehydrated = await inputFn(
			{ text: `please look\n\n[Attached Image #1: ${imgPath}]`, source: "interactive" },
			ctx,
		);
		assert.equal(rehydrated.action, "transform");
		assert.equal(rehydrated.images?.length, 1);

		for (const fn of handlers.get("session_shutdown") ?? []) fn({}, ctx);
		setActiveTui(null);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});
