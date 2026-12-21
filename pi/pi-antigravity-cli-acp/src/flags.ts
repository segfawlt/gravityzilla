import { delimiter } from "node:path";

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

type AgentChoice = "auto" | "cli" | "registry";

interface Flags {
	agent: AgentChoice;
	mode: string | undefined;
	directories: string[];
	mcp: boolean;
}

function parseAgent(raw: unknown): AgentChoice {
	return raw === "auto" || raw === "cli" || raw === "registry" ? raw : "auto";
}

function parseMode(raw: unknown): string | undefined {
	if (typeof raw !== "string") return undefined;
	const trimmed = raw.trim();
	return trimmed.length > 0 ? trimmed : undefined;
}

function parseDirectories(raw: unknown): string[] {
	if (typeof raw !== "string") return [];
	return raw.split(delimiter).filter((entry) => entry.trim() !== "");
}

export function registerFlags(pi: ExtensionAPI) {
	pi.registerFlag("agy-agent", {
		type: "string",
		description: "Antigravity ACP agent to run: auto, cli (agy acp) or registry (installed by Zed)",
	});
	pi.registerFlag("agy-mode", {
		type: "string",
		description: "Antigravity permission mode to start in, for example default, auto or yolo",
	});
	pi.registerFlag("agy-dir", {
		type: "string",
		description: `More directories the Antigravity agent may work in, separated by "${delimiter}"`,
	});
	pi.registerFlag("agy-mcp", {
		type: "boolean",
		description: "Give the Antigravity agent Pi's configured MCP servers, besides its own",
	});
}

export function readFlags(pi: Pick<ExtensionAPI, "getFlag">): Flags {
	const rawMcp = pi.getFlag("agy-mcp");
	return {
		agent: parseAgent(pi.getFlag("agy-agent")),
		mode: parseMode(pi.getFlag("agy-mode")),
		directories: parseDirectories(pi.getFlag("agy-dir")),
		mcp: typeof rawMcp === "boolean" ? rawMcp : false,
	};
}
