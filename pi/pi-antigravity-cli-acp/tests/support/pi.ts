import { randomUUID } from "node:crypto";
import { mkdir, readdir, readFile, writeFile } from "node:fs/promises";
import { basename, dirname, join } from "node:path";

import type { AssistantMessage } from "@earendil-works/pi-ai";
import {
	createAgentSession,
	createEventBus,
	DefaultResourceLoader,
	type EventBus,
	type ExtensionAPI,
	type ExtensionCommandContextActions,
	type ExtensionUIContext,
	SessionManager,
	SettingsManager,
} from "@earendil-works/pi-coding-agent";
import { expect, onTestFinished, vi } from "vitest";

import * as agent from "../../src/agent.ts";
import { emptyCatalog, piModels } from "../../src/catalog.ts";
import { isRecord } from "../../src/guards.ts";
import antigravityAcp from "../../src/index.ts";
import type { AgentLog } from "./fake-agent.ts";
import { answering, recorder } from "./record.ts";
import { scratchDir } from "./scratch.ts";

const fakeAgy = join(import.meta.dirname, "fake-agy.ts");
const launchAgent = agent.launch;
type ProcessLog = AgentLog & { argv: string[]; cwd: string };

function isProcessLog(value: unknown): value is ProcessLog {
	return isRecord(value) && "prompts" in value && "argv" in value;
}

export const said = (message: AssistantMessage | undefined) =>
	(message?.content ?? []).map((block) => (block.type === "text" ? block.text : "")).join("");

export async function agentStore(home: string): Promise<Record<string, unknown[]>> {
	const saved: unknown = JSON.parse(await readFile(join(home, "agy-sessions.json"), "utf8"));
	if (!isRecord(saved)) throw new Error("the scripted agents' store is not an object");
	const listed = Object.entries(saved).map(([id, prompts]): [string, unknown[]] => [
		id,
		Array.isArray(prompts) ? prompts : [],
	]);
	return Object.fromEntries(listed);
}

export const texts = (prompt: { type: string; text?: string }[] | undefined) =>
	(prompt ?? []).map((block) => (block.type === "text" ? block.text : `[${block.type}]`));

const refuse = () => {
	throw new Error("the other provider is not called in these tests");
};

function otherProvider(pi: ExtensionAPI) {
	const [model] = piModels(emptyCatalog);
	expect.assert(model);
	pi.registerProvider({
		id: "other",
		name: "Other",
		auth: {
			apiKey: { name: "none", resolve: () => Promise.resolve({ auth: {}, source: "test" }) },
		},
		getModels: () => [{ ...model, provider: "other", id: "other-model", name: "Other" }],
		stream: refuse,
		streamSimple: refuse,
	});
}

export function fakeUi(answers: readonly (string | undefined)[] = []) {
	const next = answering(answers);
	const notes = recorder<string>();
	const dialogs = recorder<{ title: string; options: string[] }>();
	const statuses = recorder<[key: string, text: string | undefined]>();
	const widgets = recorder<[key: string, lines: unknown]>();
	const ui: Partial<ExtensionUIContext> = {
		select(title, options) {
			dialogs.record({ title, options });
			return Promise.resolve(next());
		},
		notify: (message, type) => notes.record(`${type ?? "info"}: ${message}`),
		setStatus: (key, text) => statuses.record([key, text]),
		setWidget: (key: string, content: unknown) => widgets.record([key, content]),
	};
	const status = (key: string) => statuses.all().findLast(([shown]) => shown === key)?.[1];
	return { ui, notes: notes.all, dialogs: dialogs.all, status, widgets: widgets.all };
}

interface StartOptions {
	agy?: boolean;
	ui?: Partial<ExtensionUIContext>;
	flags?: Record<string, string | boolean>;
	settings?: Parameters<typeof SettingsManager.inMemory>[0];
	plain?: boolean;
	home?: string;
	newSession?: ExtensionCommandContextActions["newSession"];
	setup?: (home: string) => Promise<void>;
	ghost?: string;
	loadTitle?: string;
	signedOut?: boolean;
	restore?: boolean;
}

export async function installAgy(home: string) {
	const name = process.platform === "win32" ? "agy.exe" : "agy";
	await writeFile(join(home, "bin", name), "", { mode: 0o755 });
}

async function scratchHome(options: StartOptions) {
	const dir = options.home ?? (await scratchDir("ext"));
	const [work, bin, agentDir] = [join(dir, "work"), join(dir, "bin"), join(dir, "pi")];
	const logFile = join(dir, `agent-log-${randomUUID()}.json`);
	await Promise.all([mkdir(work, { recursive: true }), mkdir(bin, { recursive: true })]);
	await options.setup?.(dir);
	if (options.agy ?? true) await installAgy(dir);
	const launcher = vi.spyOn(agent, "launch").mockImplementation((spec, cwd, env) => {
		expect(spec.command).toBe(join(bin, process.platform === "win32" ? "agy.exe" : "agy"));
		return launchAgent({ command: process.execPath, args: [fakeAgy, ...spec.args] }, cwd, env);
	});
	onTestFinished(() => launcher.mockRestore());
	vi.stubEnv("PATH", bin);
	vi.stubEnv("HOME", dir);
	vi.stubEnv("XDG_DATA_HOME", join(dir, ".local", "share"));
	vi.stubEnv("USERPROFILE", dir);
	vi.stubEnv("LOCALAPPDATA", join(dir, "AppData", "Local"));
	vi.stubEnv("PI_CODING_AGENT_DIR", agentDir);
	vi.stubEnv("FAKE_AGY_LOG", logFile);
	vi.stubEnv("FAKE_AGY_PLAIN", options.plain ? "1" : "0");
	vi.stubEnv("FAKE_AGY_SIGNED_OUT", options.signedOut ? "1" : "0");
	vi.stubEnv("FAKE_AGY_RESTORE", options.restore === false ? "0" : "1");
	vi.stubEnv("FAKE_AGY_STORE", join(dir, "agy-sessions.json"));
	vi.stubEnv("FAKE_AGY_GHOST", options.ghost ?? "");
	vi.stubEnv("FAKE_AGY_LOAD_TITLE", options.loadTitle ?? "");
	onTestFinished(() => {
		vi.unstubAllEnvs();
	});
	const fetch = vi.spyOn(globalThis, "fetch").mockRejectedValue(new Error("offline test"));
	onTestFinished(() => fetch.mockRestore());
	return { dir, work, agentDir, logFile };
}

const unsupported = () => Promise.reject(new Error("not used by these tests"));

function commandActions(newSession: ExtensionCommandContextActions["newSession"]): ExtensionCommandContextActions {
	return {
		waitForIdle: () => Promise.resolve(),
		newSession,
		fork: unsupported,
		navigateTree: unsupported,
		switchSession: unsupported,
		reload: unsupported,
	};
}

async function piSession(home: { dir: string; work: string; agentDir: string }, options: StartOptions) {
	const { work, agentDir } = home;
	const eventBus = createEventBus();
	const settingsManager = SettingsManager.inMemory(options.settings);
	const resourceLoader = new DefaultResourceLoader({
		cwd: work,
		agentDir,
		settingsManager,
		eventBus,
		noExtensions: true,
		noSkills: true,
		noPromptTemplates: true,
		noThemes: true,
		noContextFiles: true,
		extensionFactories: [antigravityAcp, otherProvider],
	});
	await resourceLoader.reload();
	const [model] = piModels(emptyCatalog);
	expect.assert(model);
	const { session } = await createAgentSession({
		cwd: work,
		agentDir,
		settingsManager,
		sessionManager: SessionManager.continueRecent(work, join(home.dir, "sessions")),
		resourceLoader,
		model,
	});
	for (const [name, value] of Object.entries(options.flags ?? {})) session.extensionRunner.setFlagValue(name, value);
	await session.bindExtensions({
		...(options.ui ? { uiContext: { ...session.extensionRunner.getUIContext(), ...options.ui } } : {}),
		...(options.newSession ? { commandContextActions: commandActions(options.newSession) } : {}),
	});
	return { session, events: eventBus };
}

async function agentsExited(logFile: string) {
	const marker = `${basename(logFile)}.running.`;
	await vi.waitFor(
		async () => {
			const names = await readdir(dirname(logFile));
			if (names.some((name) => name.startsWith(marker))) throw new Error("an agent process has not exited");
		},
		{ timeout: 5000, interval: 20 },
	);
}

async function agentLog(logFile: string): Promise<ProcessLog> {
	await agentsExited(logFile);
	const recorded: unknown = JSON.parse(await readFile(logFile, "utf8"));
	if (!isProcessLog(recorded)) throw new Error(`the agent log is incomplete: ${logFile}`);
	return recorded;
}

export async function start(options: StartOptions = {}) {
	const home = await scratchHome(options);
	const { dir, work, agentDir, logFile } = home;
	const { session, events } = await piSession(home, options);
	let stopped = false;
	const shutdown = async () => {
		if (stopped) return;
		stopped = true;
		await session.extensionRunner.emit({ type: "session_shutdown", reason: "quit" });
		session.dispose();
	};
	const stop = async (): Promise<ProcessLog> => {
		await shutdown();
		return agentLog(logFile);
	};
	onTestFinished(async () => {
		await shutdown();
		await agentsExited(logFile);
	});
	const assistants = () => session.messages.filter((m): m is AssistantMessage => m.role === "assistant");
	return { session, events: events as EventBus, home: dir, work, agentDir, stop, assistants };
}
