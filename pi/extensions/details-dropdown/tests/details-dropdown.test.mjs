import assert from "node:assert/strict";
import test from "node:test";
import { AssistantMessageComponent, getMarkdownTheme, initTheme } from "@earendil-works/pi-coding-agent";
import { Container, Markdown, MouseRegion } from "@earendil-works/pi-tui";
import { parseDetailsBlocks, stripTerminalAnsi, transformDetailsMarkdown } from "../../_shared/details-parser.ts";
import { getLayoutNodeSymbol } from "../../_shared/pi-tui-adapter.ts";
import { DetailsDropdownController } from "../controller.ts";
import detailsDropdownExtension from "../index.ts";

initTheme("dark");

test("parseDetailsBlocks handles standard, open, nested, streaming, and ignores code fences", () => {
	const sample = [
		"Intro text.",
		"",
		"```html",
		"<details>",
		"<summary>Literal in code fence</summary>",
		"body",
		"</details>",
		"```",
		"",
		"<details>",
		"<summary>Tech proof</summary>",
		"",
		"- **Observed:** works",
		"</details>",
		"",
		"<details open>",
		"<summary>Expanded by default</summary>",
		"Details body",
		"</details>",
	].join("\n");

	const blocks = parseDetailsBlocks(sample);
	assert.equal(blocks.length, 2);
	assert.equal(blocks[0].summary, "Tech proof");
	assert.equal(blocks[0].defaultOpen, false);
	assert.match(blocks[0].body, /\*\*Observed:\*\*/);
	assert.equal(blocks[1].summary, "Expanded by default");
	assert.equal(blocks[1].defaultOpen, true);

	// Streaming unclosed <details> collapses cleanly instead of flashing raw HTML
	const streaming = "Answer.\n\n<details>\n<summary>Tech proof</summary>\n\n- partial bullet";
	assert.equal(parseDetailsBlocks(streaming, { allowUnclosed: false }).length, 0);
	const { markdown: streamedMd } = transformDetailsMarkdown(streaming, {
		isExpanded: () => false,
		isStreaming: true,
		hint: "click",
	});
	assert.doesNotMatch(streamedMd, /<details>|<summary>/);
	assert.match(streamedMd, /> ▸ \*\*Tech proof\*\* \*\(streaming…\)\*/);
});

test("parseDetailsBlocks and AssistantMessageComponent ignore inline backtick details tags", () => {
	const sample = [
		"`<details>` is inline code outside any block.",
		"",
		"<details>",
		"<summary>Tech proof</summary>",
		"",
		"- Added `<details>` and `<details open>` handling plus `</details>` guard.",
		"- Also double backticks: `` `<details>` `` and stray ` tick.",
		"</details>",
	].join("\n");

	const blocks = parseDetailsBlocks(sample, { allowUnclosed: false });
	assert.equal(blocks.length, 1);
	assert.equal(blocks[0].summary, "Tech proof");
	assert.match(blocks[0].body, /`<details>`/);
	assert.match(blocks[0].body, /`\/?details>`|<\/details>`/);
	assert.match(blocks[0].body, /stray ` tick/);

	const controller = new DetailsDropdownController({ hint: "click" });
	const msg = {
		role: "assistant",
		content: [{ type: "text", text: sample }],
		stopReason: "stop",
	};
	const comp = new AssistantMessageComponent(msg, false, getMarkdownTheme(), "Thinking...", 1, [
		(md, ctx) => controller.transform(md, ctx.isStreaming),
	]);
	const rendered = comp.render(80).map(stripTerminalAnsi).join("\n");
	assert.match(rendered, /▸ Tech proof \(click\)/);
	assert.doesNotMatch(rendered, /<summary>Tech proof<\/summary>/);

	// Streaming mid-inline-code `</details> must not poison closedPrefixCache for the final parse
	const partialStream = "Answer.\n\n<details>\n<summary>Streamed proof</summary>\n\n- Mentions `</details>";
	parseDetailsBlocks(partialStream, { allowUnclosed: true });
	const completeStream = `${partialStream}\` safely.\n- Tail line\n</details>`;
	const finalBlocks = parseDetailsBlocks(completeStream, { allowUnclosed: false });
	assert.equal(finalBlocks.length, 1);
	assert.equal(finalBlocks[0].summary, "Streamed proof");
	assert.match(finalBlocks[0].body, /Tail line/);
});

test("distinct messages with identical Tech proof summaries get distinct block keys", () => {
	const msg1 = "First reply.\n\n<details>\n<summary>Tech proof</summary>\n\n- A\n</details>";
	const msg2 = "Second reply.\n\n<details>\n<summary>Tech proof</summary>\n\n- B\n</details>";
	const [b1] = parseDetailsBlocks(msg1);
	const [b2] = parseDetailsBlocks(msg2);
	assert.ok(b1 && b2);
	assert.notEqual(b1.key, b2.key);
});

test("DetailsDropdownController toggles real AssistantMessageComponent on click, ignores body clicks, and survives reload", () => {
	const controller = new DetailsDropdownController({ hint: "click" });
	const transformer = (markdown, ctx) => controller.transform(markdown, ctx.isStreaming);

	const headerContainer = new Container();
	const resourcesContainer = new Container();
	const chatContainer = new Container();
	const documentContainer = new Container();
	documentContainer.addChild(headerContainer);
	documentContainer.addChild(resourcesContainer);
	documentContainer.addChild(chatContainer);

	let renderRequests = 0;
	const fakeTui = {
		children: [documentContainer],
		requestRender() {
			renderRequests++;
		},
	};

	const msgText = [
		"Main verdict.",
		"",
		"<details>",
		"<summary>Tech proof</summary>",
		"",
		"- **Observed:** verified proof item",
		"</details>",
	].join("\n");

	const assistantMsg = {
		role: "assistant",
		content: [{ type: "text", text: msgText }],
		stopReason: "stop",
	};

	const assistantComp = new AssistantMessageComponent(assistantMsg, false, getMarkdownTheme(), "Thinking...", 1, [
		transformer,
	]);
	chatContainer.addChild(assistantComp);

	assert.equal(controller.attach(fakeTui), true);

	// Initial render: collapsed by default, no raw HTML tags
	const collapsedLines = chatContainer.render(80).map(stripTerminalAnsi);
	const collapsedText = collapsedLines.join("\n");
	assert.doesNotMatch(collapsedText, /<details>|<summary>|<\/details>/);
	assert.match(collapsedText, /▸ Tech proof/);
	assert.doesNotMatch(collapsedText, /verified proof item/);

	const headerRow = collapsedLines.findIndex((line) => line.includes("▸ Tech proof"));
	assert.ok(headerRow >= 0, "expected collapsed header line");

	// Left-click on the collapsed header expands the dropdown
	const clickOpen = chatContainer.handleMouse({
		type: "click",
		button: "left",
		x: 5,
		y: headerRow,
		screenX: 5,
		screenY: headerRow,
		width: 80,
		height: collapsedLines.length,
	});
	assert.deepEqual(clickOpen, { handled: true, render: true });

	const expandedLines = chatContainer.render(80).map(stripTerminalAnsi);
	const expandedText = expandedLines.join("\n");
	assert.match(expandedText, /▾ Tech proof/);
	assert.match(expandedText, /verified proof item/);

	// Clicking inside the expanded body must NOT collapse it
	const bodyRow = expandedLines.findIndex((line) => line.includes("verified proof item"));
	assert.ok(bodyRow > headerRow);
	const clickBody = chatContainer.handleMouse({
		type: "click",
		button: "left",
		x: 5,
		y: bodyRow,
		screenX: 5,
		screenY: bodyRow,
		width: 80,
		height: expandedLines.length,
	});
	assert.equal(clickBody, undefined);

	// Clicking the expanded header collapses it back
	const expandedHeaderRow = expandedLines.findIndex((line) => line.includes("▾ Tech proof"));
	const clickClose = chatContainer.handleMouse({
		type: "click",
		button: "left",
		x: 5,
		y: expandedHeaderRow,
		screenX: 5,
		screenY: expandedHeaderRow,
		width: 80,
		height: expandedLines.length,
	});
	assert.deepEqual(clickClose, { handled: true, render: true });

	const reCollapsedText = chatContainer.render(80).map(stripTerminalAnsi).join("\n");
	assert.match(reCollapsedText, /▸ Tech proof/);
	assert.doesNotMatch(reCollapsedText, /verified proof item/);

	// /details latest (toggleLatest) expands the latest block and requests a render
	const toggled = controller.toggleLatest();
	assert.deepEqual(toggled, { toggled: true, summary: "Tech proof", expanded: true });
	assert.equal(renderRequests, 1);
	assert.match(chatContainer.render(80).map(stripTerminalAnsi).join("\n"), /verified proof item/);

	// /details collapse collapses all blocks
	assert.equal(controller.setAll(false), 1);
	assert.doesNotMatch(chatContainer.render(80).map(stripTerminalAnsi).join("\n"), /verified proof item/);

	// Reload safety: re-attaching a new controller replaces handler without double-toggling
	const controller2 = new DetailsDropdownController({ hint: "click" });
	controller.detach();
	assert.equal(controller2.attach(fakeTui), true);
	// Swap transformer on a fresh markdown component to verify single-toggle behavior and formatted summaries
	const formattedMsg = "Intro.\n\n<details>\n<summary>**Tech** `proof`</summary>\n\n- Hidden detail\n</details>";
	const md2 = new Markdown(formattedMsg, 1, 0, getMarkdownTheme(), undefined, {
		transform: (raw) => controller2.transform(raw, false),
	});
	chatContainer.clear();
	chatContainer.addChild(new MouseRegion(md2, () => undefined));
	const reloadLines = chatContainer.render(80).map(stripTerminalAnsi);
	const reloadRow = reloadLines.findIndex((line) => line.includes("▸ Tech proof"));
	assert.ok(reloadRow >= 0, "expected formatted summary header line");
	assert.deepEqual(
		chatContainer.handleMouse({
			type: "click",
			button: "left",
			x: 4,
			y: reloadRow,
			screenX: 4,
			screenY: reloadRow,
			width: 80,
			height: reloadLines.length,
		}),
		{ handled: true, render: true },
	);
	const afterFormatted = chatContainer.render(80).map(stripTerminalAnsi).join("\n");
	assert.match(afterFormatted, /▾ Tech proof/);
	assert.match(afterFormatted, /Hidden detail/);
});

test("detailsDropdownExtension registers no shortcuts, keeps /details command, and renders click hint", () => {
	const shortcuts = new Map();
	const commands = new Map();
	let transformer;
	detailsDropdownExtension({
		on() {},
		registerShortcut(key, opts) {
			shortcuts.set(key, opts);
		},
		registerCommand(name, opts) {
			commands.set(name, opts);
		},
		registerMarkdownTransformer(fn) {
			transformer = fn;
		},
	});

	assert.equal(shortcuts.size, 0);
	assert.equal(shortcuts.has("alt+t"), false);
	assert.ok(commands.has("details"));
	assert.equal(typeof transformer, "function");

	const rendered = transformer("Summary.\n\n<details>\n<summary>Tech proof</summary>\n\n- Proof\n</details>", {
		isStreaming: false,
	});
	assert.match(rendered, /\*\(click\)\*/);
	assert.equal(rendered.includes("Alt+T"), false);
});

test("DetailsDropdownController degrades gracefully when Pi layout internals are missing or changed", () => {
	const controller = new DetailsDropdownController({ hint: "click" });

	// Missing or reshaped TUI layout internals must cleanly return false instead of throwing
	assert.equal(controller.attach(null), false);
	assert.equal(controller.attach({}), false);
	assert.equal(controller.attach({ children: [] }), false);
	assert.equal(controller.attach({ children: [new Container()] }), false);
	assert.equal(
		controller.attach({
			layoutRoot: {
				[getLayoutNodeSymbol()]() {
					throw new Error("broken layout node");
				},
			},
		}),
		false,
	);
	assert.deepEqual(controller.toggleLatest(), { toggled: false });
	assert.equal(controller.setAll(true), 0);

	// Transform still collapses/expands markdown without a live chat container
	const md = "Verdict.\n\n<details>\n<summary>Tech proof</summary>\n\n- Detail\n</details>";
	assert.match(controller.transform(md, false), /▾ \*\*Tech proof\*\*/);
	assert.equal(controller.setAll(false), 0);
	assert.match(controller.transform(md, false), /▸ \*\*Tech proof\*\*/);

	// Attached chat container whose render() omits or alters `childLines` internals must ignore clicks cleanly
	const opaqueChat = {
		children: [],
		childLines: { width: "changed", children: [], parts: [] },
		render() {
			return ["▸ Tech proof (click)"];
		},
		invalidate() {},
	};
	assert.equal(controller.attach(null, opaqueChat), true);
	const clickResult = opaqueChat.handleMouse({
		type: "click",
		button: "left",
		x: 2,
		y: 0,
		screenX: 2,
		screenY: 0,
		width: 80,
		height: 24,
	});
	assert.equal(clickResult, undefined);

	// LayoutRoot ScrollView fallback still resolves chatContainer through pi-tui-adapter
	const doc = new Container();
	doc.addChild(new Container());
	doc.addChild(new Container());
	const chatViaLayout = new Container();
	doc.addChild(chatViaLayout);
	const scrollRoot = {
		[getLayoutNodeSymbol()]() {
			return { type: "scroll", component: doc };
		},
		render() {
			return [];
		},
		invalidate() {},
	};
	const controller2 = new DetailsDropdownController({ hint: "click" });
	assert.equal(controller2.attach({ layoutRoot: scrollRoot }), true);
});
