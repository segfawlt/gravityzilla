import { basename } from "node:path";

import type { ToolCallStatus, ToolKind } from "@agentclientprotocol/sdk/unstable";

import { isRecord } from "./guards.ts";
import { uniqueLabels } from "./pick.ts";
import type { ToolView } from "./session.ts";

export const TOOL_NAME = "antigravity_tool";
const OUTPUT_LIMIT = 20_000;

export interface ToolDetails {
	kind: ToolKind;
	title: string;
	status: ToolCallStatus;
	declined: boolean;
	diffs: { path: string; oldText: string; newText: string }[];
	output: string;
	summary?: string;
	command?: string;
	path?: string;
	startLine?: number;
	endLine?: number;
	mcpTool?: string;
}

export interface ToolMeta {
	summary?: string;
	command?: string;
	path?: string;
	startLine?: number;
	endLine?: number;
	mcpTool?: string;
}

interface MirrorResult {
	content: { type: "text"; text: string }[];
	details: ToolDetails;
	isError: boolean;
}

function nonEmptyString(value: unknown): string | undefined {
	if (typeof value !== "string") return undefined;
	const trimmed = value.trim();
	return trimmed.length > 0 ? trimmed : undefined;
}

function positiveInt(value: unknown): number | undefined {
	return typeof value === "number" && Number.isInteger(value) && value > 0 ? value : undefined;
}

const PATH_KEYS = ["Path", "TargetFile", "AbsolutePath", "DirectoryPath"] as const;
const MCP_PREFIX = "MCP Tool ";

function field(raw: Record<string, unknown> | undefined, key: string): unknown {
	return raw ? raw[key] : undefined;
}

function extractMeta(tool: ToolView): ToolMeta {
	const raw = isRecord(tool.rawInput) ? tool.rawInput : undefined;
	const summary = nonEmptyString(field(raw, "toolSummary"));
	const command = nonEmptyString(field(raw, "CommandLine"));
	const rawPath = raw ? PATH_KEYS.map((key) => nonEmptyString(raw[key])).find((v) => v !== undefined) : undefined;
	const path = nonEmptyString(tool.paths[0]) ?? rawPath;
	const startLine = positiveInt(field(raw, "StartLine"));
	const endLine = positiveInt(field(raw, "EndLine"));
	const mcpFromTitle = tool.title.startsWith(MCP_PREFIX)
		? nonEmptyString(tool.title.slice(MCP_PREFIX.length))
		: undefined;
	const mcpTool = nonEmptyString(field(raw, "ToolName")) ?? mcpFromTitle;
	return {
		...(summary !== undefined ? { summary } : {}),
		...(command !== undefined ? { command } : {}),
		...(path !== undefined ? { path } : {}),
		...(startLine !== undefined ? { startLine } : {}),
		...(endLine !== undefined ? { endLine } : {}),
		...(mcpTool !== undefined ? { mcpTool } : {}),
	};
}

export function toolArguments(tool: ToolView) {
	const meta = extractMeta(tool);
	const title = tool.title || tool.kind;
	const named = meta.path === undefined || title.includes(basename(meta.path));
	return { kind: tool.kind, title: named ? title : `${title} ${meta.path}`, ...meta };
}

const OUTPUT_KEYS = ["output", "combinedOutput", "formatted_output"];

function rawParts(raw: unknown): string[] {
	if (typeof raw === "string") return [raw];
	const found = isRecord(raw)
		? OUTPUT_KEYS.map((key) => raw[key]).find((value) => typeof value === "string")
		: undefined;
	return typeof found === "string" ? [found] : [];
}

function outputOf(tool: ToolView): string {
	const texts = tool.content.flatMap((item) =>
		item.type === "content" && item.content.type === "text" ? [item.content.text] : [],
	);
	const shown = tool.terminalOutput ? [...texts, tool.terminalOutput] : texts;
	const parts = shown.length > 0 ? shown : rawParts(tool.rawOutput);
	const kept: string[] = [];
	let total = 0;
	let truncated = false;
	for (const part of parts) {
		if (kept.length > 0) {
			if (total >= OUTPUT_LIMIT) {
				truncated = true;
				break;
			}
			kept.push("\n");
			total += 1;
		}
		const remaining = OUTPUT_LIMIT - total;
		if (part.length > remaining) {
			const cut = part[remaining - 1] === "\r" && part[remaining] === "\n" ? remaining - 1 : remaining;
			kept.push(part.slice(0, cut));
			total = OUTPUT_LIMIT;
			truncated = true;
			break;
		}
		kept.push(part);
		total += part.length;
	}
	const text = kept.join("").replaceAll("\r\n", "\n");
	return truncated ? `${text}\n[output truncated]` : text;
}

export function toolResult(tool: ToolView | undefined, state: "running" | "done"): MirrorResult {
	if (!tool) {
		return {
			content: [
				{
					type: "text",
					text: "No Antigravity tool call matches this request. The agent's session may have ended; this tool only shows the agent's own calls.",
				},
			],
			details: {
				kind: "other",
				title: "",
				status: "failed",
				declined: false,
				diffs: [],
				output: "",
			},
			isError: true,
		};
	}
	const { kind, title, ...meta } = toolArguments(tool);
	const diffs = tool.content.flatMap((item) =>
		item.type === "diff" ? [{ path: item.path, oldText: item.oldText ?? "", newText: item.newText }] : [],
	);
	const output = outputOf(tool);
	const declined = tool.decision === "declined";
	const finished = tool.status === "completed" || tool.status === "failed";
	let text = output || diffs.map((diff) => `Edited ${diff.path}`).join("\n");
	if (declined) text = `Permission declined: ${title}`;
	else if (state === "done" && !finished) text = `${title}: stopped before it finished`;
	else if (!text) text = `${title}: ${tool.status}`;
	return {
		content: [{ type: "text", text }],
		details: { kind, title, status: tool.status, declined, diffs, output, ...meta },
		isError: state === "done" && (declined || tool.status !== "completed"),
	};
}

export function choiceLabels(options: readonly { name: string; kind: string }[]): string[] {
	const groups = Map.groupBy(options, ({ name }) => name);
	const labels = options.map((item) =>
		(groups.get(item.name)?.length ?? 0) > 1 ? `${item.name} [${item.kind.replaceAll("_", " ")}]` : item.name,
	);
	return uniqueLabels(labels, (label, n) => `${label} #${n}`);
}

type Watch = (signal: AbortSignal | undefined, onChange: (tool: ToolView) => void) => Promise<ToolView | undefined>;

export async function runMirror(
	watch: Watch,
	signal: AbortSignal | undefined,
	onUpdate: ((partial: MirrorResult) => void) | undefined,
): Promise<MirrorResult> {
	const tool = await watch(signal, (running) => onUpdate?.(toolResult(running, "running")));
	return toolResult(tool, "done");
}
