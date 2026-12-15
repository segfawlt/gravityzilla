import { readdir, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";

import { expect, test, vi } from "vitest";

import { DEFAULT_IDLE_TIMEOUT_MS } from "../src/antigravity.ts";

import { parseAnchor } from "../src/conversation.ts";
import { isRecord } from "../src/guards.ts";
import { NOT_RESENT } from "../src/stream.ts";
import { agentStore, fakeUi, said, start, texts } from "./support/pi.ts";

function sessionOf(anchor: string) {
	const at = parseAnchor(anchor);
	expect.assert(at, `not an anchor: ${anchor}`);
	return at.sessionId;
}

async function earlierRun(prompts: string[]) {
	const first = await start();
	for (const prompt of prompts) await first.session.prompt(prompt);
	const anchor = first.assistants().at(-1)?.responseId ?? "";
	await first.stop();
	return { home: first.home, agentSession: sessionOf(anchor) };
}

test("reopening a Pi session continues its agent conversation instead of replaying it", async () => {
	const { home, agentSession } = await earlierRun(["hello", "how are you"]);
	const { session, stop, assistants } = await start({ home });
	expect(session.messages.length, "Pi reopened the saved session").toBeGreaterThan(0);
	await session.prompt("again");
	expect(said(assistants().at(-1))).toBe("echo: again");
	const log = await stop();
	expect(log.loads).toStrictEqual([agentSession]);
	expect(log.sessions.length, "no new agent session").toBe(0);
	expect(log.prompts.map(texts)).toStrictEqual([["again"]]);
});

test("when the agent no longer has the conversation, a new one starts with Pi's history", async () => {
	const { home, agentSession } = await earlierRun(["hello"]);
	await rm(join(home, "agy-sessions.json"));
	const { session, stop } = await start({ home });
	await session.prompt("again");
	const log = await stop();
	expect(log.loads).toStrictEqual([agentSession]);
	expect(log.sessions.length).toBe(1);
	expect(log.prompts.map(texts)).toStrictEqual([["[resource]", "again"]]);
});

test("when the agent's conversation went past Pi's transcript, it is closed and a new one starts", async () => {
	const { home, agentSession } = await earlierRun(["hello"]);
	const store = join(home, "agy-sessions.json");
	const saved = await agentStore(home);
	const other = [{ type: "text", text: "a prompt Pi never saw" }];
	const prompts = [...(saved[agentSession] ?? []), other];
	await writeFile(store, JSON.stringify({ ...saved, [agentSession]: prompts }));

	const { session, stop } = await start({ home });
	await session.prompt("again");
	const log = await stop();
	expect(log.loads).toStrictEqual([agentSession]);
	expect(log.closes).toStrictEqual([agentSession]);
	expect(log.sessions.length).toBe(1);
	expect(log.prompts.map(texts)).toStrictEqual([["[resource]", "again"]]);
});

test("an agent that cannot load sessions gets a new one with Pi's history", async () => {
	const { home } = await earlierRun(["hello"]);
	const { session, stop } = await start({ home, restore: false });
	await session.prompt("again");
	const log = await stop();
	expect(log.loads).toStrictEqual([]);
	expect(log.sessions.length).toBe(1);
	expect(log.prompts.map(texts)).toStrictEqual([["[resource]", "again"]]);
});

test("changing the mode before the first message still reopens the saved conversation", async () => {
	const { home, agentSession } = await earlierRun(["hello"]);
	const { session, stop } = await start({ home });
	await session.prompt("/agy mode auto");
	await session.prompt("again");
	const log = await stop();
	expect(log.loads).toStrictEqual([agentSession]);
	expect(log.sessions.length, "no new agent session").toBe(0);
	expect(log.prompts.map(texts)).toStrictEqual([["again"]]);
});

test("a fresh Pi session never loads an agent conversation", async () => {
	const { session, stop } = await start();
	await session.prompt("hello");
	const log = await stop();
	expect(log.loads).toStrictEqual([]);
	expect(log.sessions.length).toBe(1);
});

test("after Pi reloads its extensions, the agent conversation continues in a new agent process", async () => {
	const { session, stop, assistants } = await start();
	await session.prompt("hello");
	const before = assistants().at(-1)?.responseId ?? "";
	await session.reload();
	await session.prompt("again");
	const after = assistants().at(-1)?.responseId ?? "";
	const log = await stop();
	const agentSession = sessionOf(before);
	expect(after).toBe(`${agentSession}/2.1`);
	expect(log.loads, "the reloaded extension started its own agent").toStrictEqual([agentSession]);
	expect(log.prompts.map(texts)).toStrictEqual([["again"]]);
});

test("when the agent process dies mid-turn, the message is not sent again and the next one works", async () => {
	const { session, stop, assistants, home } = await start({
		settings: { retry: { baseDelayMs: 1 } },
	});
	await session.prompt("hello");
	await session.prompt("crash now");
	const failed = assistants().at(-1);
	expect(failed?.stopReason).toBe("error");
	expect(failed?.errorMessage).toBe(NOT_RESENT);
	await session.prompt("after");
	expect(said(assistants().at(-1))).toMatch(/after$/);
	const log = await stop();
	const prompts = Object.values(await agentStore(home)).flat();
	const crashes = prompts.filter(
		(prompt) =>
			Array.isArray(prompt) &&
			prompt.some((block: unknown) => {
				if (!isRecord(block)) return false;
				const { text } = block;
				return text === "crash now";
			}),
	);
	expect(crashes.length, "the agent got the crashing message once").toBe(1);
	expect(log.closes.length, "the reopened session went past Pi's transcript").toBe(1);
	expect(log.sessions.length).toBe(1);
	expect(log.prompts.map(texts)).toStrictEqual([["[resource]", "after"]]);
});

test("tool calls after reopening an agent session get ids the transcript has not used", async () => {
	const { home } = await earlierRun(["please read it"]);
	const { session, stop } = await start({ home });
	await session.prompt("read it again");
	await stop();
	const ids = session.messages.flatMap((message) =>
		message.role === "assistant"
			? message.content.flatMap((block) => (block.type === "toolCall" ? [block.id] : []))
			: [],
	);
	expect(ids.length).toBe(2);
	expect(new Set(ids).size, JSON.stringify(ids)).toBe(2);
});

test("reopening an unnamed Pi session syncs the loaded agent session title", async () => {
	const { home } = await earlierRun(["hello"]);
	const { session, stop } = await start({ home, loadTitle: "Restored Title" });
	await session.prompt("again");
	expect(session.sessionManager.getSessionName()).toBe("Restored Title");
	await stop();
});

test("a rejected reopen does not bleed its agent title into the replacement session", async () => {
	const { home, agentSession } = await earlierRun(["hello"]);
	const store = join(home, "agy-sessions.json");
	const saved = await agentStore(home);
	const other = [{ type: "text", text: "a prompt Pi never saw" }];
	const prompts = [...(saved[agentSession] ?? []), other];
	await writeFile(store, JSON.stringify({ ...saved, [agentSession]: prompts }));

	const { session, stop } = await start({ home, loadTitle: "Stale Title" });
	await session.prompt("again");
	expect(session.sessionManager.getSessionName()).toBeUndefined();
	const log = await stop();
	expect(log.loads).toStrictEqual([agentSession]);
	expect(log.closes).toStrictEqual([agentSession]);
	expect(log.sessions.length).toBe(1);
});

test("reopening a manually named Pi session preserves its manual name over the loaded agent title", async () => {
	const { home } = await earlierRun(["hello"]);
	const { ui, notes } = fakeUi();
	const { session, stop } = await start({ home, ui, loadTitle: "Restored Title" });
	session.setSessionName("Manual");
	await session.prompt("again");
	await session.prompt("/agy status");
	expect(notes().at(-1)).toMatch(/^Agent session: p\d+-s1 \(Restored Title\)$/m);
	expect(session.sessionManager.getSessionName()).toBe("Manual");
	await stop();
});

test("idle auto-disconnect stops agy after 5 minutes, keeps mode status, and resumes seamlessly on the next prompt", async () => {
	vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"], shouldAdvanceTime: true });
	try {
		const { ui, status } = fakeUi();
		const { session, home, stop, assistants } = await start({ ui });
		await session.prompt("first");
		expect(said(assistants().at(-1))).toBe("echo: first");
		expect(status("antigravity")).toBe("agy mode: default");

		const firstAnchor = assistants().at(-1)?.responseId;
		expect(firstAnchor).toBeTruthy();
		const firstSessionId = firstAnchor?.split("/")[0];

		await vi.advanceTimersByTimeAsync(DEFAULT_IDLE_TIMEOUT_MS);

		await vi.waitFor(
			async () => {
				const files = await readdir(home);
				expect(files.some((name) => name.includes(".running."))).toBe(false);
			},
			{ timeout: 3000, interval: 20 },
		);
		expect(status("antigravity")).toBe("agy mode: default");

		await session.prompt("second");
		expect(said(assistants().at(-1))).toBe("echo: second");
		const log = await stop();
		expect(log.loads).toStrictEqual([firstSessionId]);
	} finally {
		vi.useRealTimers();
	}
});

test("idle auto-disconnect stays blocked while a permission dialog is open", async () => {
	vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"], shouldAdvanceTime: true });
	try {
		let releaseDialog: (() => void) | undefined;
		let dialogShown!: () => void;
		const waited = new Promise<void>((resolve) => {
			dialogShown = resolve;
		});
		const { ui } = fakeUi();
		const blockingUi = {
			...ui,
			select: () => {
				dialogShown();
				return new Promise<string | undefined>((resolve) => {
					releaseDialog = () => resolve("Allow");
				});
			},
		};
		const { session, home, stop, assistants } = await start({ ui: blockingUi });
		const turn = session.prompt("now edit it");
		await waited;

		await vi.advanceTimersByTimeAsync(DEFAULT_IDLE_TIMEOUT_MS + 1000);

		const files = await readdir(home);
		expect(files.some((name) => name.includes(".running."))).toBe(true);

		releaseDialog?.();
		await turn;
		expect(said(assistants().at(-1))).toBe("Edited.");
		await stop();
	} finally {
		vi.useRealTimers();
	}
});
