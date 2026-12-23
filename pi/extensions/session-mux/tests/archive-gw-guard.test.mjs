import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { registerGeminiWebChatBridge, resetGeminiWebChatBridge } from "../../_shared/gemini-web-bridge.ts";
import { deleteSessionAndConversation } from "../archive.ts";

const execFileAsync = promisify(execFile);
const __dirname = dirname(fileURLToPath(import.meta.url));
const CLEANUP_WORKER_PATH = resolve(__dirname, "..", "cleanup-worker.mjs");

function makeSessionFile(filePath, cwd, responseId) {
	const lines = [
		JSON.stringify({ type: "session", version: 3, id: filePath, timestamp: "2026-12-20T00:00:00Z", cwd }),
	];
	if (responseId) {
		lines.push(
			JSON.stringify({
				type: "message",
				message: { role: "assistant", provider: "gemini-web", responseId },
			}),
		);
	}
	writeFileSync(filePath, `${lines.join("\n")}\n`);
}

test("deleteSessionAndConversation skips agy clean for c_<hex> cid and notifies gemini-web bridge best-effort", async () => {
	const dir = mkdtempSync(join(tmpdir(), "smux-gw-guard-"));
	const deletedNotified = [];
	try {
		registerGeminiWebChatBridge({
			async listChats() {
				return { items: [], accounts: [], errorsByAccount: {}, fromCache: false };
			},
			async openOrMaterializeChat(opts) {
				return {
					sessionFile: "",
					cwd: opts.targetCwd,
					sessionId: "",
					title: "",
					created: false,
					appendedTurns: 0,
					inProgress: false,
				};
			},
			async onLocalSessionDeleted(sessionFile) {
				deletedNotified.push(sessionFile);
			},
		});

		const gwFile = join(dir, "gw.jsonl");
		makeSessionFile(gwFile, dir, "c_9f8e7d6c5b4a3210/1.1");
		const resGw = await deleteSessionAndConversation({
			sessionFile: gwFile,
			otherSessionFiles: [],
			cid: "c_9f8e7d6c5b4a3210",
			trashFn: async (p) => {
				rmSync(p);
				return { ok: true };
			},
			cleanAgyFn: async () => {
				throw new Error("must not call cleanAgyFn for c_<hex> cid");
			},
		});
		assert.deepEqual(resGw, { ok: true, method: "trash", agyStatus: "skipped-non-agy-cid" });
		assert.equal(existsSync(gwFile), false);
		assert.deepEqual(deletedNotified, [gwFile]);

		const gwTailFile = join(dir, "gw-tail.jsonl");
		makeSessionFile(gwTailFile, dir, "c_abcdef0123456789/2.1");
		const resGwTail = await deleteSessionAndConversation({
			sessionFile: gwTailFile,
			otherSessionFiles: [],
			trashFn: async (p) => {
				rmSync(p);
				return { ok: true };
			},
			cleanAgyFn: async () => {
				throw new Error("must not call cleanAgyFn for extracted c_<hex> cid");
			},
		});
		assert.deepEqual(resGwTail, { ok: true, method: "trash", agyStatus: "skipped-no-cid" });
		assert.equal(existsSync(gwTailFile), false);
		assert.deepEqual(deletedNotified, [gwFile, gwTailFile]);

		const agyCid = "11111111-2222-4333-8444-555555555555";
		const agyFile = join(dir, "agy.jsonl");
		makeSessionFile(agyFile, dir, `${agyCid}/1.1`);
		const cleaned = [];
		const resAgy = await deleteSessionAndConversation({
			sessionFile: agyFile,
			otherSessionFiles: [],
			cid: agyCid,
			trashFn: async (p) => {
				rmSync(p);
				return { ok: true };
			},
			cleanAgyFn: async (cid) => {
				cleaned.push(cid);
				return { ok: true };
			},
		});
		assert.deepEqual(resAgy, { ok: true, method: "trash", agyStatus: "deleted" });
		assert.deepEqual(cleaned, [agyCid]);
		assert.deepEqual(deletedNotified, [gwFile, gwTailFile, agyFile]);

		resetGeminiWebChatBridge();
		registerGeminiWebChatBridge({
			async listChats() {
				return { items: [], accounts: [], errorsByAccount: {}, fromCache: false };
			},
			async openOrMaterializeChat(opts) {
				return {
					sessionFile: "",
					cwd: opts.targetCwd,
					sessionId: "",
					title: "",
					created: false,
					appendedTurns: 0,
					inProgress: false,
				};
			},
			async onLocalSessionDeleted() {
				throw new Error("bridge boom");
			},
		});
		const throwFile = join(dir, "throw.jsonl");
		makeSessionFile(throwFile, dir, "c_1234567890abcdef/1.1");
		const resThrow = await deleteSessionAndConversation({
			sessionFile: throwFile,
			otherSessionFiles: [],
			cid: "c_1234567890abcdef",
			trashFn: async (p) => {
				rmSync(p);
				return { ok: true };
			},
			cleanAgyFn: async () => {
				throw new Error("must not call cleanAgyFn");
			},
		});
		assert.deepEqual(resThrow, { ok: true, method: "trash", agyStatus: "skipped-non-agy-cid" });
		assert.equal(existsSync(throwFile), false);

		const calledAfterFail = [];
		resetGeminiWebChatBridge();
		registerGeminiWebChatBridge({
			async listChats() {
				return { items: [], accounts: [], errorsByAccount: {}, fromCache: false };
			},
			async openOrMaterializeChat(opts) {
				return {
					sessionFile: "",
					cwd: opts.targetCwd,
					sessionId: "",
					title: "",
					created: false,
					appendedTurns: 0,
					inProgress: false,
				};
			},
			async onLocalSessionDeleted(sf) {
				calledAfterFail.push(sf);
			},
		});
		const failFile = join(dir, "fail.jsonl");
		makeSessionFile(failFile, dir, "c_deadbeef00001111/1.1");
		const resFail = await deleteSessionAndConversation({
			sessionFile: failFile,
			otherSessionFiles: [],
			cid: "c_deadbeef00001111",
			trashFn: async () => ({ ok: false, error: "trash denied" }),
			unlinkFn: async () => {
				throw new Error("unlink denied");
			},
			cleanAgyFn: async () => {
				throw new Error("must not call cleanAgyFn");
			},
		});
		assert.equal(resFail.ok, false);
		assert.deepEqual(calledAfterFail, []);
	} finally {
		resetGeminiWebChatBridge();
		rmSync(dir, { recursive: true, force: true });
	}
});

test("cleanup-worker.mjs invokes agy only for UUID cids and skips c_<hex> while still deleting local file", async () => {
	const dir = mkdtempSync(join(tmpdir(), "smux-worker-gw-"));
	try {
		const logFile = join(dir, "agy-calls.log");
		const fakeAgy = join(dir, "fake-agy");
		writeFileSync(fakeAgy, `#!/bin/sh\nprintf '%s\\n' "$*" >> "${logFile}"\nexit 0\n`);
		chmodSync(fakeAgy, 0o755);

		const xdgHome = join(dir, "xdg");
		const env = { ...process.env, XDG_DATA_HOME: xdgHome, HOME: dir };

		const gwFile = join(dir, "gw-worker.jsonl");
		makeSessionFile(gwFile, dir, "c_9f8e7d6c5b4a3210/1.1");
		await execFileAsync(
			process.execPath,
			[
				CLEANUP_WORKER_PATH,
				JSON.stringify({
					op: "delete",
					oldPid: 0,
					sessionFile: gwFile,
					cid: "c_9f8e7d6c5b4a3210",
					sessionsRootDir: dir,
					agyBin: fakeAgy,
					skipIdentityCheck: true,
				}),
			],
			{ env },
		);
		assert.equal(existsSync(gwFile), false);
		assert.equal(existsSync(logFile), false);

		const agyCid = "11111111-2222-4333-8444-555555555555";
		const agyFile = join(dir, "agy-worker.jsonl");
		makeSessionFile(agyFile, dir, `${agyCid}/1.1`);
		await execFileAsync(
			process.execPath,
			[
				CLEANUP_WORKER_PATH,
				JSON.stringify({
					op: "delete",
					oldPid: 0,
					sessionFile: agyFile,
					cid: agyCid,
					sessionsRootDir: dir,
					agyBin: fakeAgy,
					skipIdentityCheck: true,
				}),
			],
			{ env },
		);
		assert.equal(existsSync(agyFile), false);
		assert.equal(existsSync(logFile), true);
		const lines = readFileSync(logFile, "utf8").trim().split("\n").filter(Boolean);
		assert.deepEqual(lines, [`conversations clean --yes ${agyCid}`]);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("deleteSessionAndConversation forwards pre-extracted gemini-web:run sessionIds and title on delete success only", async () => {
	const dir = mkdtempSync(join(tmpdir(), "smux-gw-meta-"));
	const calls = [];
	try {
		registerGeminiWebChatBridge({
			async listChats() {
				return { items: [], accounts: [], errorsByAccount: {}, fromCache: false };
			},
			async openOrMaterializeChat(opts) {
				return {
					sessionFile: "",
					cwd: opts.targetCwd,
					sessionId: "",
					title: "",
					created: false,
					appendedTurns: 0,
					inProgress: false,
				};
			},
			async onLocalSessionDeleted(sessionFile, meta) {
				calls.push({ sessionFile, meta });
			},
		});

		const runFile = join(dir, "gw-run.jsonl");
		writeFileSync(
			runFile,
			`${[
				JSON.stringify({ type: "session", version: 3, id: "s1", timestamp: "2026-12-20T00:00:00Z", cwd: dir }),
				JSON.stringify({ type: "session_info", name: "Fresh Web Chat" }),
				JSON.stringify({
					type: "custom",
					customType: "gemini-web:run",
					data: { version: 1, sessionId: "pi-gw-fresh-01", cid: "c_fresh123", updatedAt: 1 },
				}),
				JSON.stringify({
					type: "message",
					message: { role: "assistant", provider: "gemini-web", responseId: "pi-gw-anchor-02/1|fp" },
				}),
			].join("\n")}\n`,
		);

		const resOk = await deleteSessionAndConversation({
			sessionFile: runFile,
			otherSessionFiles: [],
			trashFn: async (p) => {
				rmSync(p);
				return { ok: true };
			},
			cleanAgyFn: async () => {
				throw new Error("must not call cleanAgyFn");
			},
		});
		assert.equal(resOk.ok, true);
		assert.deepEqual(calls, [
			{
				sessionFile: runFile,
				meta: {
					title: "Fresh Web Chat",
					sessionIds: ["pi-gw-fresh-01", "pi-gw-anchor-02"],
				},
			},
		]);

		const failFile = join(dir, "gw-run-fail.jsonl");
		writeFileSync(
			failFile,
			`${[
				JSON.stringify({ type: "session", version: 3, id: "s2", timestamp: "2026-12-20T00:00:00Z", cwd: dir }),
				JSON.stringify({
					type: "custom",
					customType: "gemini-web:run",
					data: { version: 1, sessionId: "pi-gw-fail-01", updatedAt: 1 },
				}),
			].join("\n")}\n`,
		);
		calls.length = 0;
		const resFail = await deleteSessionAndConversation({
			sessionFile: failFile,
			otherSessionFiles: [],
			title: "Keep Me",
			trashFn: async () => ({ ok: false, error: "trash failed" }),
			unlinkFn: async () => {
				throw new Error("unlink failed");
			},
			cleanAgyFn: async () => {
				throw new Error("must not call cleanAgyFn");
			},
		});
		assert.equal(resFail.ok, false);
		assert.deepEqual(calls, []);
	} finally {
		resetGeminiWebChatBridge();
		rmSync(dir, { recursive: true, force: true });
	}
});
