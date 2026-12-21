import { join } from "node:path";

import { type ExtensionAPI, getAgentDir } from "@earendil-works/pi-coding-agent";
import { type Component, Text } from "@earendil-works/pi-tui";
import { Type } from "typebox";

import { Antigravity, selected } from "./antigravity.ts";
import { registerAgyCommand } from "./command.ts";
import { createCompactForwarder } from "./compact.ts";
import { registerFlags } from "./flags.ts";
import { isRecord } from "./guards.ts";
import { callLine, resultLines } from "./render.ts";
import { runMirror, TOOL_NAME, type ToolDetails } from "./tool.ts";

const ACP_EVENT_SET_MODE = "acp:set-mode";

const EMPTY_COMPONENT: Component = { render: () => [], invalidate() {} };

function reused(lastComponent: unknown): Text {
	return lastComponent instanceof Text ? lastComponent : new Text("", 0, 0);
}

function registerMirrorTool(pi: ExtensionAPI, link: Antigravity) {
	const parameters = Type.Object({
		kind: Type.String(),
		title: Type.String(),
		summary: Type.Optional(Type.String()),
		command: Type.Optional(Type.String()),
		path: Type.Optional(Type.String()),
		startLine: Type.Optional(Type.Number()),
		endLine: Type.Optional(Type.Number()),
		mcpTool: Type.Optional(Type.String()),
	});
	pi.registerTool<typeof parameters, ToolDetails>({
		name: TOOL_NAME,
		label: "Antigravity",
		description:
			"Shows a tool call made by the Antigravity agent. The agent runs the tool itself; this cannot be called directly.",
		parameters,
		defaultActive: false,
		renderShell: "self",
		execute: (id, _params, signal, onUpdate) =>
			runMirror(
				(stop, onChange) => (link.live ? link.live.watch(id, stop, onChange) : Promise.resolve(undefined)),
				signal,
				onUpdate,
			),
		renderCall(args, theme, context) {
			const text = reused(context.lastComponent);
			text.setText(
				callLine(args, theme, {
					isPartial: context.isPartial,
					expanded: context.expanded,
					isError: context.isError,
				}),
			);
			return text;
		},
		renderResult(result, view, theme, context) {
			const lines = resultLines(result.details, view, theme);
			if (lines.length === 0) return EMPTY_COMPONENT;
			const text = reused(context.lastComponent);
			text.setText(lines.join("\n"));
			return text;
		},
	});
}

function registerEvents(pi: ExtensionAPI, link: Antigravity) {
	const compact = createCompactForwarder(pi, link);
	let unsubSetMode: (() => void) | undefined;
	const ensureSetModeSub = () => {
		if (unsubSetMode) return;
		unsubSetMode = pi.events.on(ACP_EVENT_SET_MODE, (data) => {
			if (!isRecord(data)) return;
			const { mode } = data;
			if (typeof mode === "string") link.setWantedMode(mode);
		});
	};
	ensureSetModeSub();
	pi.on("session_start", (_event, ctx) => {
		ensureSetModeSub();
		link.sessionStarted(ctx);
		compact.sync(ctx);
	});
	pi.on("model_select", (_event, ctx) => {
		link.modelSelected(ctx);
		compact.sync(ctx);
	});
	pi.on("agent_start", (_event, ctx) => link.runStarted(ctx));
	pi.on("agent_end", (_event, ctx) => link.runEnded(ctx));
	pi.on("session_before_compact", (event, ctx) => {
		if (!selected(ctx)) return undefined;
		if (event.reason === "manual")
			ctx.ui.notify("Antigravity manages its own context, so Pi's compaction is skipped for this model.", "info");
		return { cancel: true };
	});
	pi.on("session_shutdown", () => {
		unsubSetMode?.();
		unsubSetMode = undefined;
		compact.reset();
		link.shutdown();
	});
}

/**
 * Makes Pi an ACP client of the Antigravity agent: the agent's models appear in Pi's model picker,
 * and the agent, not Pi, runs the tools and keeps the conversation.
 */
export default function antigravityAcp(pi: ExtensionAPI) {
	registerFlags(pi);
	const link = new Antigravity(pi, join(getAgentDir(), "antigravity", "catalog.json"));
	link.publish();
	registerMirrorTool(pi, link);
	registerEvents(pi, link);
	registerAgyCommand(pi, link);
}
