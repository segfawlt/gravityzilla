import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

import type { McpServer } from "@agentclientprotocol/sdk/unstable";
import { z } from "zod";

import { isRecord } from "./guards.ts";

type Env = Record<string, string | undefined>;

export function readPiMcpServers(options: { agentDir: string; cwd: string; projectTrusted: boolean; env: Env }): {
	servers: McpServer[];
	skipped: string[];
} {
	const user = entries(join(options.agentDir, "mcp.json"));
	const project = options.projectTrusted ? entries(join(options.cwd, ".pi", "mcp.json")) : {};
	const merged = new Map<string, { readonly entry: unknown; readonly env: Env }>();
	for (const [name, entry] of Object.entries(user)) merged.set(name, { entry, env: options.env });
	for (const [name, entry] of Object.entries(project)) {
		const base = Object.hasOwn(user, name) ? user[name] : undefined;
		const resolved = overlay(base, entry, options.env);
		merged.set(name, resolved);
	}
	const servers: McpServer[] = [];
	const skipped: string[] = [];
	for (const [name, { entry, env }] of merged) {
		const outcome = convert(name, entry, env);
		if (outcome.kind === "server") servers.push(outcome.server);
		else if (outcome.kind === "skip") skipped.push(`${name}: ${outcome.reason}`);
	}
	return { servers, skipped };
}

const OVERRIDE_KEYS: ReadonlySet<string> = new Set(["enabled", "exposure", "toolExposure"]);

function overlay(base: unknown, entry: unknown, userEnv: Env): { readonly entry: unknown; readonly env: Env } {
	const overridesOnly = isRecord(entry) && !("command" in entry || "url" in entry || "type" in entry);
	if (!overridesOnly || !isRecord(base)) return { entry, env: {} };
	const allowed = Object.keys(entry).every((key) => OVERRIDE_KEYS.has(key));
	return allowed ? { entry: { ...base, ...entry }, env: userEnv } : { entry: base, env: userEnv };
}

const fileSchema = z.object({ mcpServers: z.record(z.string(), z.unknown()) });

function entries(file: string): Record<string, unknown> {
	try {
		const parsed = fileSchema.safeParse(JSON.parse(readFileSync(file, "utf8")));
		return parsed.success ? parsed.data.mcpServers : {};
	} catch {
		return {};
	}
}

const NAME = /^[A-Za-z0-9_-]+$/;
const NOT_AN_ENTRY = "not a server entry";

const pairsSchema = z.record(z.string(), z.string()).default({});
const httpSchema = z.object({
	url: z.string().min(1),
	headers: pairsSchema,
	oauth: z.unknown().optional(),
	auth: z.unknown().optional(),
});
const stdioSchema = z.object({
	command: z.string().min(1),
	args: z.array(z.string()).default([]),
	env: pairsSchema,
	cwd: z.unknown().optional(),
});

type ConvertResult =
	| { readonly kind: "server"; readonly server: McpServer }
	| { readonly kind: "skip"; readonly reason: string }
	| { readonly kind: "disabled" };

const skip = (reason: string): ConvertResult => ({ kind: "skip", reason });

function convert(name: string, raw: unknown, env: Env): ConvertResult {
	if (!NAME.test(name)) return skip("the name has characters Pi does not allow");
	if (!isRecord(raw)) return skip(NOT_AN_ENTRY);
	const { enabled, exposure, toolExposure, type, url } = raw;
	if (enabled === false) return { kind: "disabled" };
	if (exposure === "hidden") return skip("Pi keeps it hidden");
	if (isRecord(toolExposure) && Object.values(toolExposure).includes("hidden"))
		return skip("Pi hides some of its tools, which ACP cannot pass on");
	if (type === "sse") return skip("the SSE transport is not supported");
	return typeof url === "string" ? httpServer(name, raw, env) : stdioServer(name, raw, env);
}

function httpServer(name: string, raw: Record<string, unknown>, env: Env): ConvertResult {
	const entry = httpSchema.safeParse(raw);
	if (!entry.success) return skip(NOT_AN_ENTRY);
	const headers = expandAll(entry.data.headers, env);
	if (!headers.ok) return skip(headers.reason);
	if (entry.data.oauth !== undefined || entry.data.auth !== undefined) return skip("Pi signs in to it with OAuth");
	return { kind: "server", server: { type: "http", name, url: entry.data.url, headers: headers.pairs } };
}

function stdioServer(name: string, raw: Record<string, unknown>, env: Env): ConvertResult {
	const entry = stdioSchema.safeParse(raw);
	if (!entry.success) return skip(NOT_AN_ENTRY);
	const values = expandAll(entry.data.env, env);
	if (!values.ok) return skip(values.reason);
	if (entry.data.cwd !== undefined) return skip("ACP cannot pass a working directory");
	const { command, args } = entry.data;
	return { kind: "server", server: { name, command: home(command), args: args.map(home), env: values.pairs } };
}

function home(value: string): string {
	const prefix = "~/";
	return value.startsWith(prefix) ? join(homedir(), value.slice(prefix.length)) : value;
}

const VARIABLE = /\$\{(\w+)\}/g;

type Expanded =
	| { readonly ok: true; readonly pairs: { name: string; value: string }[] }
	| { readonly ok: false; readonly reason: string };

function expandAll(pairs: Record<string, string>, env: Env): Expanded {
	const expanded: { name: string; value: string }[] = [];
	for (const [name, raw] of Object.entries(pairs)) {
		if (raw.startsWith("!")) return { ok: false, reason: "a value runs a command" };
		let missing: string | undefined;
		const value = raw.replaceAll(VARIABLE, (match, variable: string) => {
			const resolved = env[variable];
			if (resolved === undefined) {
				missing ??= variable;
				return match;
			}
			return resolved;
		});
		if (missing !== undefined) return { ok: false, reason: `${missing} is not set` };
		expanded.push({ name, value });
	}
	return { ok: true, pairs: expanded };
}
