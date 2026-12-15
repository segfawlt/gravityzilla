import { existsSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { Readable, Writable } from "node:stream";

import { type ContentBlock, ndJsonStream } from "@agentclientprotocol/sdk/unstable";

import { isRecord } from "../../src/guards.ts";
import { defaultCommands, serveAgent } from "./fake-agent.ts";
import type { Step } from "./playback.ts";

const entry = (content: string, status: "pending" | "in_progress" | "completed") => ({
	content,
	status,
	priority: "medium" as const,
});

function dieOnceWritten(file: string) {
	const poll = setInterval(() => {
		if (existsSync(file)) process.exit(3);
	}, 10);
	poll.unref();
}

const never = new Promise(() => {});

const colorQuestion = {
	sessionId: "",
	mode: "form" as const,
	message: "Which color?",
	requestedSchema: {
		type: "object" as const,
		properties: { color: { type: "string" as const, enum: ["red", "blue"] } },
		required: ["color"],
	},
};

const SCRIPTS: [keyword: string, steps: () => Step[]][] = [
	[
		"die planning",
		() => {
			dieOnceWritten("planned");
			const code = "require('fs').writeFileSync('planned', '')";
			return [
				{ plan: [entry("Look around", "in_progress")] },
				{ run: [process.execPath, "-e", code] },
				{ hold: never },
			];
		},
	],
	["rename twice", () => [{ title: "First" }, { title: "Second" }, { say: "Renamed." }]],
	["blank title", () => [{ title: "   \n  " }, { say: "Blank." }]],
	[
		"gated title",
		() => [
			{ tool: { toolCallId: "e1", kind: "edit", title: "File notes.txt", status: "pending" } },
			{
				ask: "e1",
				allowed: [{ title: "Late Title" }, { say: "Done." }],
				declined: [{ update: { toolCallId: "e1", status: "failed" } }],
			},
		],
	],
	[
		"edit",
		() => [
			{ tool: { toolCallId: "e1", kind: "edit", title: "File notes.txt", status: "pending" } },
			{
				ask: "e1",
				allowed: [{ update: { toolCallId: "e1", status: "completed" } }, { say: "Edited." }],
				declined: [{ update: { toolCallId: "e1", status: "failed" } }],
			},
		],
	],
	[
		"read",
		() => [
			{ say: "Reading." },
			{ tool: { toolCallId: "r1", kind: "read", title: "File notes.txt", status: "in_progress" } },
			{
				update: {
					toolCallId: "r1",
					status: "completed",
					content: [{ type: "content", content: { type: "text", text: "alpha" } }],
				},
			},
			{ say: "It says alpha." },
		],
	],
	[
		"markdown plan",
		() => [
			{
				raw: {
					sessionUpdate: "plan_update",
					plan: { type: "markdown", planId: "m1", content: "1. Look\n2. Write" },
				},
			},
			{ raw: { sessionUpdate: "plan_removed", planId: "m1" } },
			{ say: "Done." },
		],
	],
	[
		"plan",
		() => [
			{ plan: [entry("Look around", "in_progress"), entry("Write it", "pending")] },
			{ plan: [entry("Look around", "completed"), entry("Write it", "in_progress")] },
			{ plan: [entry("Look around", "completed"), entry("Write it", "completed")] },
			{ say: "Planned and done." },
		],
	],
	[
		"crash",
		() => {
			setTimeout(() => process.exit(3), 0);
			return [{ say: "Working." }, { hold: never }];
		},
	],
	["question", () => [{ elicit: colorQuestion }]],
	[
		"runaway",
		() => {
			dieOnceWritten("runaway.pid");
			const code = "require('fs').writeFileSync('runaway.pid', String(process.pid)); setInterval(() => {}, 1000)";
			return [{ run: [process.execPath, "-e", code] }];
		},
	],
	["run", () => [{ run: [process.execPath, "-e", "process.stdout.write('ran in ' + process.cwd())"] }]],
	["name", () => [{ title: "Named" }, { say: "Named it." }]],
	["wait", () => [{ say: "Waiting." }, { hold: "cancel" }]],
];

function script(prompt: ContentBlock[]): Step[] {
	const text = prompt.map((block) => (block.type === "text" ? block.text : "")).join(" ");
	const found = SCRIPTS.find(([keyword]) => text.includes(keyword));
	if (found) return found[1]();
	return [{ think: "hm" }, { usage: [2048, 1_000_000] }, { say: `echo: ${text}` }];
}

const {
	FAKE_AGY_STORE: store,
	FAKE_AGY_PLAIN: plain,
	FAKE_AGY_RESTORE: restore,
	FAKE_AGY_SIGNED_OUT: signedOut,
	FAKE_AGY_GHOST: ghost,
	FAKE_AGY_LOAD_TITLE: loadTitle,
	FAKE_AGY_LOG: logFile,
} = process.env;
const saved: unknown = store ? JSON.parse(readFileSync(store, { encoding: "utf8", flag: "a+" }) || "{}") : {};

function isBlock(item: unknown): boolean {
	if (!isRecord(item)) return false;
	const { type } = item;
	return typeof type === "string";
}

const isPrompt = (item: unknown) => Array.isArray(item) && item.every(isBlock);
const isPrompts = (item: unknown) => Array.isArray(item) && item.every(isPrompt);

function isHistory(value: unknown): value is Record<string, ContentBlock[][]> {
	return isRecord(value) && Object.values(value).every(isPrompts);
}

const { log, history } = serveAgent(ndJsonStream(Writable.toWeb(process.stdout), Readable.toWeb(process.stdin)), {
	script,
	commands: [...defaultCommands, { name: "status", description: "The agent's own status." }],
	plain: plain === "1",
	restore: restore !== "0",
	signedOut: signedOut === "1",
	ghosts: ghost ? [ghost] : [],
	...(loadTitle ? { loadTitle } : {}),
	history: isHistory(saved) ? saved : {},
	idPrefix: `p${process.pid}-`,
});
const startedAt = process.hrtime.bigint();
const running = `${logFile}.running.${process.pid}`;
if (logFile) writeFileSync(running, "");
function writeAtomic(target: string, data: string) {
	const temp = `${target}.${process.pid}.tmp`;
	writeFileSync(temp, data);
	renameSync(temp, target);
}

const save = () => {
	try {
		if (!logFile) {
			if (store) writeAtomic(store, JSON.stringify(history()));
			return;
		}
		let previous: unknown = {};
		try {
			previous = JSON.parse(readFileSync(logFile, "utf8"));
		} catch {}
		const { startedAt: recorded } = isRecord(previous) ? previous : { startedAt: undefined };
		const earlier = typeof recorded === "string" ? recorded : "0";
		const newer = !/^\d+$/.test(earlier) || BigInt(earlier) < startedAt;
		if (store && newer) writeAtomic(store, JSON.stringify(history()));
		const record = {
			...log,
			argv: process.argv.slice(2),
			cwd: process.cwd(),
			startedAt: String(startedAt),
		};
		if (newer) writeAtomic(logFile, JSON.stringify(record));
	} finally {
		if (logFile) rmSync(running, { force: true });
	}
};
const quit = () => process.exit(0);
process.on("exit", save);
process.on("SIGTERM", quit);
process.stdin.on("end", quit);
