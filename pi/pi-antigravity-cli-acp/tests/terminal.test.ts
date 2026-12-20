import { mkdir, readFile, symlink } from "node:fs/promises";
import { join } from "node:path";

import { RequestError } from "@agentclientprotocol/sdk/unstable";
import { expect, onTestFinished, test, vi } from "vitest";

import { Terminals } from "../src/terminal.ts";
import { said, start } from "./support/pi.ts";
import { recorder } from "./support/record.ts";
import { alive, scratchDir } from "./support/scratch.ts";

function terminals() {
	const updates = recorder<[string, string, string | undefined]>();
	const all = new Terminals((sessionId, terminalId, output) => updates.record([sessionId, terminalId, output]));
	onTestFinished(() => all.releaseAll());
	return { all, updates: updates.all };
}

/** Waits for a terminal's output with real setImmediate; callers may fake setTimeout. */
async function outputIs(all: Terminals, terminalId: string, expected: string): Promise<void> {
	if (all.output("s", terminalId).output === expected) return;
	await new Promise((resolve) => setImmediate(resolve));
	return outputIs(all, terminalId, expected);
}

const node = (code: string) => ({ command: process.execPath, args: ["-e", code] });
const forever = node("setInterval(() => {}, 1000)");

test("a command runs without a shell, and its output and exit status are reported", async () => {
	const { all, updates } = terminals();
	const { terminalId } = all.create(
		{
			sessionId: "s",
			...node("process.stdout.write(process.env.GREETING + ' $HOME'); process.exit(3)"),
			env: [{ name: "GREETING", value: "hi" }],
		},
		"/",
	);
	expect(await all.waitForExit("s", terminalId)).toStrictEqual({ exitCode: 3, signal: null });
	expect(all.output("s", terminalId)).toStrictEqual({
		output: "hi $HOME",
		truncated: false,
		exitStatus: { exitCode: 3, signal: null },
	});
	expect(updates().at(-1)).toStrictEqual(["s", terminalId, "hi $HOME"]);
});

test("output past the byte limit keeps its end", async () => {
	const { all } = terminals();
	const { terminalId } = all.create(
		{ sessionId: "s", ...node("process.stdout.write('abcdefgh')"), outputByteLimit: 4 },
		"/",
	);
	await all.waitForExit("s", terminalId);
	expect(all.output("s", terminalId)).toMatchObject({ output: "efgh", truncated: true });
	for (const outputByteLimit of [0, -5]) {
		const none = all.create({ sessionId: "s", ...node("process.stdout.write('ab')"), outputByteLimit }, "/");
		await all.waitForExit("s", none.terminalId);
		expect(all.output("s", none.terminalId), `limit ${outputByteLimit}`).toMatchObject({
			output: "",
			truncated: true,
		});
	}
});

test("kill stops a running command; release stops it and forgets it", async () => {
	const { all } = terminals();
	const killed = all.create({ sessionId: "s", ...forever }, "/").terminalId;
	all.kill("s", killed);
	expect(await all.waitForExit("s", killed)).toStrictEqual({ exitCode: null, signal: "SIGTERM" });
	const released = all.create({ sessionId: "s", ...forever }, "/").terminalId;
	const exited = all.waitForExit("s", released);
	all.release("s", released);
	expect((await exited).signal).toBe("SIGTERM");
	expect(() => all.output("s", released)).toThrow(RequestError);
	const other = all.create({ sessionId: "s", ...forever }, "/").terminalId;
	expect(() => all.output("t", other), "another session's terminal").toThrow(RequestError);
});

test("a command that cannot start ends at once with the reason as output", async () => {
	const { all } = terminals();
	const { terminalId } = all.create({ sessionId: "s", command: "/no/such/program" }, "/");
	expect(await all.waitForExit("s", terminalId)).toStrictEqual({ exitCode: null, signal: null });
	expect(all.output("s", terminalId).output).toMatch(/ENOENT/);
});

test("a relative working directory is refused; ending a session releases its terminals", async () => {
	const { all } = terminals();
	expect(() => all.create({ sessionId: "s", command: "true", cwd: "relative" }, "/")).toThrow(RequestError);
	const a = all.create({ sessionId: "a", ...forever }, "/").terminalId;
	const b = all.create({ sessionId: "b", ...forever }, "/").terminalId;
	const exited = all.waitForExit("a", a);
	all.releaseSession("a");
	expect((await exited).signal).toBe("SIGTERM");
	expect(all.output("b", b).exitStatus).toBeUndefined();
});

test("a command the agent runs through Pi shows its output in the tool row", async () => {
	const { session, stop, work } = await start();
	await session.prompt("run it");
	const result = session.messages.find((message) => message.role === "toolResult");
	expect(result?.content).toStrictEqual([{ type: "text", text: `ran in ${work}` }]);
	expect(said(session.messages.findLast((m) => m.role === "assistant"))).toBe(`exit 0: ran in ${work}`);
	await stop();
});

test("the agent cannot raise the output kept past 1 MiB", async () => {
	const { all } = terminals();
	const code = "process.stdout.write('x'.repeat(3 * 1024 * 1024))";
	const { terminalId } = all.create({ sessionId: "s", ...node(code), outputByteLimit: 1e9 }, "/");
	await all.waitForExit("s", terminalId);
	const { output, truncated } = all.output("s", terminalId);
	expect([output.length, truncated]).toStrictEqual([1024 * 1024, true]);
});

test("stopping a command stops what it started, and a child left behind does not hold up its exit", async () => {
	const { all } = terminals();
	const dir = await scratchDir("term");
	const pidFile = join(dir, "child");
	const parent = `const c = require("node:child_process").spawn(process.execPath, ["-e", "setInterval(() => {}, 1000)"], { stdio: "inherit" }); require("node:fs").writeFileSync(${JSON.stringify(pidFile)}, String(c.pid)); setInterval(() => {}, 1000);`;
	const { terminalId } = all.create({ sessionId: "s", ...node(parent) }, "/");
	await vi.waitFor(async () => expect(await readFile(pidFile, "utf8")).toMatch(/\d/));
	const child = Number(await readFile(pidFile, "utf8"));
	all.release("s", terminalId);
	await vi.waitFor(() => expect(alive(child)).toBe(false), { timeout: 3000 });

	const daemon = `require("node:child_process").spawn(process.execPath, ["-e", "setTimeout(() => {}, 20000)"], { stdio: "inherit", detached: true }).unref();`;
	const quick = all.create({ sessionId: "s", ...node(daemon) }, "/").terminalId;
	const started = Date.now();
	expect(await all.waitForExit("s", quick)).toStrictEqual({ exitCode: 0, signal: null });
	expect(Date.now() - started, "the exit is reported though the daemon keeps the output open").toBeLessThan(3000);
});

test("a command still running when the agent process dies is stopped", async () => {
	const { session, work } = await start();
	await session.prompt("runaway command");
	const pid = Number(await readFile(join(work, "runaway.pid"), "utf8"));
	await vi.waitFor(() => expect(alive(pid)).toBe(false), { timeout: 3000 });
});

test("releasing a command that has exited still stops what it left running", async () => {
	const { all } = terminals();
	const dir = await scratchDir("term");
	const pidFile = join(dir, "child");
	const code = `const c = require("node:child_process").spawn(process.execPath, ["-e", "setInterval(() => {}, 1000)"], { stdio: "ignore" }); c.unref(); require("node:fs").writeFileSync(${JSON.stringify(pidFile)}, String(c.pid));`;
	const { terminalId } = all.create({ sessionId: "s", ...node(code) }, "/");
	await all.waitForExit("s", terminalId);
	const child = Number(await readFile(pidFile, "utf8"));
	onTestFinished(() => {
		if (alive(child)) process.kill(child, "SIGKILL");
	});
	all.release("s", terminalId);
	await vi.waitFor(() => expect(alive(child)).toBe(false), { timeout: 3000 });
});

test("a child that ignores SIGTERM is killed even after the command itself exits", async () => {
	const { all } = terminals();
	const dir = await scratchDir("term");
	const pidFile = join(dir, "child");
	const stubborn = `process.on("SIGTERM", () => {}); require("node:fs").writeFileSync(${JSON.stringify(pidFile)}, String(process.pid)); setInterval(() => {}, 1000)`;
	const code = `require("node:child_process").spawn(process.execPath, ["-e", ${JSON.stringify(stubborn)}], { stdio: "ignore" }); setInterval(() => {}, 1000);`;
	const { terminalId } = all.create({ sessionId: "s", ...node(code) }, "/");
	await vi.waitFor(async () => expect(await readFile(pidFile, "utf8")).toMatch(/\d/));
	const child = Number(await readFile(pidFile, "utf8"));
	onTestFinished(() => {
		if (alive(child)) process.kill(child, "SIGKILL");
	});
	all.release("s", terminalId);
	await vi.waitFor(() => expect(alive(child)).toBe(false), { timeout: 4000 });
});

test("a character split across two writes is kept whole", async () => {
	const { all } = terminals();
	const code =
		"process.stdout.write(Buffer.from([0xe2, 0x82])); setTimeout(() => process.stdout.write(Buffer.from([0xac])), 50);";
	const { terminalId } = all.create({ sessionId: "s", ...node(code) }, "/");
	await all.waitForExit("s", terminalId);
	expect(all.output("s", terminalId).output).toBe("€");
});

test("output that arrives just before release is still reported", async () => {
	vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
	onTestFinished(() => {
		vi.useRealTimers();
	});
	const { all, updates } = terminals();
	const { terminalId } = all.create({ sessionId: "s", ...node("process.stdout.write('last')") }, "/");
	await all.waitForExit("s", terminalId);
	all.release("s", terminalId);
	expect(updates()).toStrictEqual([
		["s", terminalId, "last"],
		["s", terminalId, undefined],
	]);
});

test("output the agent reads is reported at once, so a tool finished just after shows it", async () => {
	vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
	onTestFinished(() => {
		vi.useRealTimers();
	});
	const { all, updates } = terminals();
	const { terminalId } = all.create(
		{ sessionId: "s", ...node("process.stdout.write('done'); setInterval(() => {}, 1000)") },
		"/",
	);
	await outputIs(all, terminalId, "done");
	expect(updates()).toStrictEqual([["s", terminalId, "done"]]);
});

test("create validates cwd against workspaces and strips dangerous linker/runtime env vars", async () => {
	const dir = await scratchDir("term-sec");
	const work = join(dir, "work");
	const extra = join(dir, "extra");
	await Promise.all([mkdir(work), mkdir(extra)]);
	await symlink(dir, join(work, "escape"));
	const { all } = terminals();

	expect(() => all.create({ sessionId: "s", command: "true", cwd: dir }, work, [work])).toThrow(RequestError);
	expect(() => all.create({ sessionId: "s", command: "true", cwd: join(work, "escape") }, work, [work])).toThrow(
		RequestError,
	);
	expect(() => all.create({ sessionId: "s", command: "true", cwd: join(work, "..") }, work, [work])).toThrow(
		RequestError,
	);

	const extraTerm = all.create({ sessionId: "s", ...node("process.stdout.write(process.cwd())"), cwd: extra }, work, [
		work,
		extra,
	]).terminalId;
	await all.waitForExit("s", extraTerm);
	expect(all.output("s", extraTerm).output).toBe(extra);

	const stripped = [
		"LD_PRELOAD",
		"LD_LIBRARY_PATH",
		"DYLD_INSERT_LIBRARIES",
		"DYLD_LIBRARY_PATH",
		"NODE_OPTIONS",
		"NODE_EXTRA_CA_CERTS",
		"PYTHONSTARTUP",
		"BASH_ENV",
		"ENV",
		"ld_preload",
	];
	const envTerm = all.create(
		{
			sessionId: "s",
			...node(
				`const keys = ${JSON.stringify(stripped)}; process.stdout.write(JSON.stringify({ safe: process.env.SAFE_VAR, leaked: keys.filter((k) => process.env[k] === "evil") }))`,
			),
			env: [{ name: "SAFE_VAR", value: "ok" }, ...stripped.map((name) => ({ name, value: "evil" }))],
		},
		work,
		[work],
	).terminalId;
	await all.waitForExit("s", envTerm);
	expect(JSON.parse(all.output("s", envTerm).output)).toStrictEqual({ safe: "ok", leaked: [] });
});

test("rapid chunks coalesce into a single report after 60ms, and kill clears pending timers", async () => {
	const dir = await scratchDir("term-coalesce");
	vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
	onTestFinished(() => {
		vi.useRealTimers();
	});
	const { all, updates } = terminals();
	const { terminalId } = all.create(
		{
			sessionId: "s",
			...node("process.stdout.write('a'); setTimeout(() => process.stdout.write('b'), 5);"),
		},
		"/",
	);
	await all.waitForExit("s", terminalId);
	expect(updates(), "nothing emitted before 60ms timer fires").toStrictEqual([]);
	await vi.advanceTimersByTimeAsync(60);
	expect(updates()).toStrictEqual([["s", terminalId, "ab"]]);

	const ready = join(dir, "ready");
	const { terminalId: killed } = all.create(
		{
			sessionId: "s",
			...node(
				`process.stdout.write('d', () => require('node:fs').writeFileSync(${JSON.stringify(ready)}, '1')); setInterval(() => {}, 1000)`,
			),
		},
		"/",
	);
	for (;;) {
		try {
			await readFile(ready, "utf8");
			break;
		} catch {
			await new Promise((resolve) => setImmediate(resolve));
		}
	}
	await new Promise((resolve) => setImmediate(resolve));
	all.kill("s", killed);
	const beforeKill = updates().length;
	await vi.advanceTimersByTimeAsync(100);
	expect(updates().length, "kill cleared any pending reportTimer").toBe(beforeKill);
});

test("repeated kill and release deduplicates SIGKILL grace timers and skips child.kill after ESRCH", async () => {
	vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
	onTestFinished(() => {
		vi.useRealTimers();
	});
	const { all } = terminals();
	const { terminalId } = all.create(
		{
			sessionId: "s",
			...node('process.on("SIGTERM", () => {}); setInterval(() => {}, 1000)'),
		},
		"/",
	);
	const killSpy = vi.spyOn(process, "kill");
	onTestFinished(() => {
		killSpy.mockRestore();
	});

	all.kill("s", terminalId);
	all.kill("s", terminalId);
	all.release("s", terminalId);

	const beforeGrace = killSpy.mock.calls.filter(([, sig]) => sig === "SIGKILL").length;
	expect(beforeGrace).toBe(0);

	await vi.advanceTimersByTimeAsync(1100);
	const sigkills = killSpy.mock.calls.filter(([, sig]) => sig === "SIGKILL");
	expect(sigkills.length).toBe(1);
});
