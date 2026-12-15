import { statSync } from "node:fs";
import { resolve } from "node:path";

import { type ExtensionAPI, getAgentDir } from "@earendil-works/pi-coding-agent";

import type { Workspace } from "./client.ts";
import { readFlags } from "./flags.ts";
import { readPiMcpServers } from "./mcp.ts";

function isDirectory(path: string) {
	try {
		return statSync(path, { throwIfNoEntry: false })?.isDirectory() === true;
	} catch {
		return false;
	}
}

export function workspaceFor(pi: Pick<ExtensionAPI, "getFlag">, cwd: string, projectTrusted: boolean) {
	const flags = readFlags(pi);
	const directories = flags.directories.map((entry) => resolve(cwd, entry));
	const found = directories.filter(isDirectory);
	const notes = directories
		.filter((dir) => !found.includes(dir))
		.map((missing) => `--agy-dir ${missing} is not a directory, so the agent does not get it.`);
	const where: Workspace = { cwd, directories: found };
	if (!flags.mcp) return { where, notes };
	const mcp = readPiMcpServers({
		agentDir: getAgentDir(),
		cwd,
		projectTrusted,
		env: process.env,
	});
	const skipped = mcp.skipped.map((reason) => `MCP server ${reason}; the agent does not get it.`);
	return { where: { ...where, mcpServers: mcp.servers }, notes: [...notes, ...skipped] };
}
