import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import registerSharedMemory from "./shared-memory.ts";

function makeFakePi() {
	const handlers = new Map();
	const commands = new Map();
	return {
		handlers,
		commands,
		pi: {
			on(name, fn) {
				handlers.set(name, fn);
			},
			registerCommand(name, opts) {
				commands.set(name, opts.handler);
			},
		},
	};
}

test("shared-memory fetches context asynchronously on session_start, awaits in before_agent_start, and runs /memory async", async () => {
	const execCalls = [];
	const spawnCalls = [];
	let resolveContext;
	const contextPromise = new Promise((resolve) => {
		resolveContext = resolve;
	});

	const { handlers, commands, pi } = makeFakePi();
	registerSharedMemory(pi, {
		resolveBinary: () => "/mock/bin/agent-memory",
		isEnabled: async () => true,
		execFile: async (file, args) => {
			execCalls.push({ file, args: [...args] });
			if (args[0] === "context") {
				return await contextPromise;
			}
			if (args[0] === "status") {
				return { stdout: "status: ok (3 memories)\n", stderr: "" };
			}
			return { stdout: "done\n", stderr: "" };
		},
		spawn: (file, args, opts) => {
			spawnCalls.push({ file, args: [...args], opts });
			const child = new EventEmitter();
			child.unref = () => {};
			return child;
		},
	});

	const ctx = { cwd: "/tmp/proj-a", model: { provider: "openai", id: "gpt-5" } };

	// session_start starts context fetch and detached sync without blocking
	handlers.get("session_start")({}, ctx);
	await new Promise((r) => setTimeout(r, 10));
	assert.equal(execCalls.length, 1);
	assert.deepEqual(execCalls[0].args, ["context", "--cwd", "/tmp/proj-a"]);
	assert.equal(spawnCalls.length, 1);
	assert.deepEqual(spawnCalls[0].args, ["sync", "--quiet"]);

	// before_agent_start awaits the in-flight context promise
	const beforePromise = handlers.get("before_agent_start")({ systemPrompt: "BASE_PROMPT" }, ctx);
	resolveContext({ stdout: "MEMORY_GUIDANCE\n", stderr: "" });
	const patched = await beforePromise;
	assert.deepEqual(patched, { systemPrompt: "BASE_PROMPT\n\nMEMORY_GUIDANCE" });

	// Subsequent turn reuses cachedGuidance without re-spawning context
	const secondTurn = await handlers.get("before_agent_start")({ systemPrompt: "BASE_PROMPT" }, ctx);
	assert.deepEqual(secondTurn, { systemPrompt: "BASE_PROMPT\n\nMEMORY_GUIDANCE" });
	assert.equal(execCalls.length, 1);

	// /memory runs subcommands asynchronously
	const notices = [];
	await commands.get("memory")("status", {
		cwd: "/tmp/proj-a",
		ui: {
			notify(msg, level) {
				notices.push([msg, level]);
			},
		},
	});
	assert.deepEqual(execCalls[1].args, ["status", "--cwd", "/tmp/proj-a"]);
	assert.deepEqual(notices, [["status: ok (3 memories)", "info"]]);

	handlers.get("session_shutdown")({}, ctx);
	await new Promise((r) => setTimeout(r, 10));
	assert.equal(spawnCalls.length, 2);
});

test("shared-memory skips systemPrompt injection and sync on antigravity ACP sessions", async () => {
	const execCalls = [];
	const spawnCalls = [];
	const { handlers, pi } = makeFakePi();
	registerSharedMemory(pi, {
		resolveBinary: () => "/mock/bin/agent-memory",
		isEnabled: async () => true,
		execFile: async (file, args) => {
			execCalls.push({ file, args: [...args] });
			return { stdout: "SHOULD_NOT_INJECT", stderr: "" };
		},
		spawn: (file, args) => {
			spawnCalls.push({ file, args: [...args] });
			const child = new EventEmitter();
			child.unref = () => {};
			return child;
		},
	});

	const agyCtx = { cwd: "/tmp/proj-agy", model: { provider: "antigravity", id: "gemini-4-hydrogen" } };
	handlers.get("session_start")({}, agyCtx);
	const res = await handlers.get("before_agent_start")({ systemPrompt: "BASE" }, agyCtx);
	handlers.get("session_shutdown")({}, agyCtx);
	await new Promise((r) => setTimeout(r, 10));

	assert.equal(res, undefined);
	assert.equal(execCalls.length, 0);
	assert.equal(spawnCalls.length, 0);
});

test("shared-memory skips systemPrompt injection and sync on gemini-web sessions", async () => {
	const execCalls = [];
	const spawnCalls = [];
	const { handlers, pi } = makeFakePi();
	registerSharedMemory(pi, {
		resolveBinary: () => "/mock/bin/agent-memory",
		isEnabled: async () => true,
		execFile: async (file, args) => {
			execCalls.push({ file, args: [...args] });
			return { stdout: "SHOULD_NOT_INJECT", stderr: "" };
		},
		spawn: (file, args) => {
			spawnCalls.push({ file, args: [...args] });
			const child = new EventEmitter();
			child.unref = () => {};
			return child;
		},
	});

	const gwCtx = { cwd: "/tmp/proj-gw", model: { provider: "gemini-web", id: "carbon:tasks" } };
	handlers.get("session_start")({}, gwCtx);
	const res = await handlers.get("before_agent_start")({ systemPrompt: "BASE" }, gwCtx);
	handlers.get("session_shutdown")({}, gwCtx);
	await new Promise((r) => setTimeout(r, 10));

	assert.equal(res, undefined);
	assert.equal(execCalls.length, 0);
	assert.equal(spawnCalls.length, 0);
});

test("shared-memory degrades gracefully when agent-memory binary is missing", async () => {
	const { handlers, commands, pi } = makeFakePi();
	registerSharedMemory(pi, {
		resolveBinary: () => null,
	});

	const ctx = { cwd: "/tmp/proj", model: { provider: "anthropic", id: "claude-sonnet-4" } };
	handlers.get("session_start")({}, ctx);
	const res = await handlers.get("before_agent_start")({ systemPrompt: "BASE" }, ctx);
	assert.equal(res, undefined);
	handlers.get("session_shutdown")({}, ctx);

	const notices = [];
	await commands.get("memory")("status", {
		cwd: "/tmp/proj",
		ui: {
			notify(msg, level) {
				notices.push([msg, level]);
			},
		},
	});
	assert.equal(notices.length, 1);
	assert.match(notices[0][0], /agent-memory binary not found/i);
	assert.equal(notices[0][1], "info");
});

test("shared-memory attaches error handler on detached sync child and works hermetically with AGENT_MEMORY_BIN", async () => {
	const root = mkdtempSync(join(tmpdir(), "shared-mem-test-"));
	const origHome = process.env.HOME;
	const origAgentMemBin = process.env.AGENT_MEMORY_BIN;
	try {
		const home = join(root, "home");
		const logFile = join(root, "calls.log");
		mkdirSync(join(home, ".agents", "memories"), { recursive: true });
		writeFileSync(join(home, ".agents", "memories", "state.json"), JSON.stringify({ enabled: true }));

		const fakeBin = join(root, "agent-memory");
		writeFileSync(
			fakeBin,
			[
				`#!${process.execPath}`,
				`import { appendFileSync } from "node:fs";`,
				`const args = process.argv.slice(2);`,
				`appendFileSync(${JSON.stringify(logFile)}, JSON.stringify(args) + "\\n");`,
				`if (args[0] === "context") process.stdout.write("HERMETIC_MEMORY_CONTEXT\\n");`,
				`else if (args[0] === "status") process.stdout.write("HERMETIC_STATUS\\n");`,
			].join("\n"),
		);
		chmodSync(fakeBin, 0o755);

		process.env.HOME = home;
		process.env.AGENT_MEMORY_BIN = fakeBin;

		// 1. Verify error listener is attached to detached spawn child so emitted errors never crash.
		let spawnedChild = null;
		const { handlers: h1, pi: pi1 } = makeFakePi();
		registerSharedMemory(pi1, {
			spawn: () => {
				spawnedChild = new EventEmitter();
				spawnedChild.unref = () => {};
				return spawnedChild;
			},
		});
		h1.get("session_start")({}, { cwd: root, model: { provider: "openai", id: "gpt-5" } });
		await new Promise((r) => setTimeout(r, 15));
		assert.ok(spawnedChild);
		assert.ok(spawnedChild.listenerCount("error") >= 1);
		assert.doesNotThrow(() => spawnedChild.emit("error", new Error("ENOENT")));

		// 2. Verify full hermetic subprocess roundtrip via AGENT_MEMORY_BIN.
		const { handlers: h2, commands: c2, pi: pi2 } = makeFakePi();
		registerSharedMemory(pi2);
		const ctx = { cwd: root, model: { provider: "openai", id: "gpt-5" } };
		h2.get("session_start")({}, ctx);
		const patched = await h2.get("before_agent_start")({ systemPrompt: "SYS" }, ctx);
		assert.deepEqual(patched, { systemPrompt: "SYS\n\nHERMETIC_MEMORY_CONTEXT" });

		const notices = [];
		await c2.get("memory")("status", {
			cwd: root,
			ui: { notify: (m, l) => notices.push([m, l]) },
		});
		assert.deepEqual(notices, [["HERMETIC_STATUS", "info"]]);
		h2.get("session_shutdown")({}, ctx);
		await new Promise((r) => setTimeout(r, 40));

		const logLines = readFileSync(logFile, "utf8")
			.trim()
			.split("\n")
			.map((l) => JSON.parse(l));
		assert.ok(logLines.some((a) => a[0] === "context" && a[2] === root));
		assert.ok(logLines.some((a) => a[0] === "status" && a[2] === root));
		assert.ok(logLines.some((a) => a[0] === "sync" && a[1] === "--quiet"));
	} finally {
		if (origHome === undefined) delete process.env.HOME;
		else process.env.HOME = origHome;
		if (origAgentMemBin === undefined) delete process.env.AGENT_MEMORY_BIN;
		else process.env.AGENT_MEMORY_BIN = origAgentMemBin;
		rmSync(root, { recursive: true, force: true });
	}
});
