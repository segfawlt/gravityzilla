import { delimiter } from "node:path";

import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { z } from "zod";

const flagsSchema = z.object({
	agent: z.enum(["auto", "cli", "registry"]).catch("auto"),
	mode: z.string().min(1).optional().catch(undefined),
	directories: z
		.string()
		.optional()
		.catch(undefined)
		.transform((listed) => (listed ?? "").split(delimiter).filter((entry) => entry.trim() !== "")),
	mcp: z.boolean().catch(false),
});

type Flags = z.output<typeof flagsSchema>;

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
	return flagsSchema.parse({
		agent: pi.getFlag("agy-agent"),
		mode: pi.getFlag("agy-mode"),
		directories: pi.getFlag("agy-dir"),
		mcp: pi.getFlag("agy-mcp"),
	});
}
