import assert from "node:assert/strict";
import {
	existsSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	statSync,
	symlinkSync,
	writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { initTheme, SessionManager } from "@earendil-works/pi-coding-agent";
import { visibleWidth } from "@earendil-works/pi-tui";
import { stripTerminalAnsi } from "../../_shared/details-parser.ts";

import { getFooterSlots } from "../../_shared/footer.ts";
import { getGeminiWebChatBridge, resetGeminiWebChatBridge } from "../../_shared/gemini-web-bridge.ts";
import registerSharedMemory from "../../shared-memory.ts";
import { createTasksStreamHandler, PiDraftSink } from "../adapter.ts";
import {
	CONFIG_FILENAME,
	configFingerprint,
	DEFAULT_CONFIG,
	DEFAULT_SERVER_URL,
	DEFAULT_TIMEOUT_MS,
	MIN_TIMEOUT_MS,
	normalizeBaseUrl,
	normalizeConfig,
	readConfig,
	resolveServerUrl,
	resolveTurnSystemPrompt,
	writeConfig,
} from "../config.ts";
import geminiWebExtension from "../index.ts";
import {
	FALLBACK_TASKS_MODELS,
	fetchServerHealth,
	fetchTasksModels,
	formatHealthSummary,
	PROVIDER,
	parseTasksModelsResponse,
} from "../models.ts";
import { isActionCardConfirmationStub, planTranscriptRecovery } from "../recovery.ts";
import { formatAnchor, parseAnchor, planTasksTurn } from "../session.ts";
import {
	applyRemoteStatus,
	createIdleUiState,
	formatFooterBadge,
	formatStatusWidgetLines,
	formatWorkingLine,
	normalizeLiveStatus,
} from "../status.ts";
import { streamGeminiWebTasks } from "../stream.ts";
import { GeminiWebActionBar, renderRecoveredGeminiWebMessage } from "../ui.ts";
import {
	advanceBindingAfterPiTurn,
	BINDINGS_FILENAME,
	createGeminiWebChatBridge,
	deriveWebChatSessionId,
	findBindingBySessionFile,
	findBindingBySessionId,
	readWebChatBindings,
	removeBindingBySessionFile,
	WEB_CHAT_BINDING_CUSTOM_TYPE,
	writeWebChatBindings,
} from "../web-chats.ts";

async function withHttpServer(handler, fn) {
	const server = createServer(handler);
	await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
	const address = server.address();
	const baseUrl = `http://127.0.0.1:${address.port}`;
	try {
		return await fn(baseUrl, server);
	} finally {
		await new Promise((resolve) => server.close(resolve));
	}
}

async function getUnusedPortUrl() {
	const server = createServer();
	await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
	const { port } = server.address();
	await new Promise((resolve) => server.close(resolve));
	return `http://127.0.0.1:${port}`;
}

function makeRecorderSink() {
	const events = [];
	let thinking = "";
	let text = "";
	let responseId;
	let finishReason;
	let failure;

	return {
		sink: {
			begin() {
				events.push("begin");
			},
			append(kind, delta) {
				events.push(`${kind}:${delta}`);
				if (kind === "thinking") thinking += delta;
				else text += delta;
			},
			stamp(id) {
				responseId = id;
			},
			finish(reason) {
				finishReason = reason;
			},
			fail(reason, message) {
				failure = { reason, message };
			},
		},
		result: () => ({ events, thinking, text, responseId, finishReason, failure }),
	};
}

// ============================================================================
// config.ts tests
// ============================================================================

test("config normalization, atomic persistence, and URL resolution", () => {
	assert.deepEqual(DEFAULT_CONFIG, {
		serverUrl: "",
		includeSystemPrompt: false,
		includeProjectContext: false,
		customPrompt: "",
		timeoutMs: DEFAULT_TIMEOUT_MS,
	});

	const dir = mkdtempSync(join(tmpdir(), "gw-cfg-"));
	try {
		assert.deepEqual(readConfig(dir), DEFAULT_CONFIG);

		writeFileSync(join(dir, CONFIG_FILENAME), "{bad json", "utf8");
		assert.deepEqual(readConfig(dir), DEFAULT_CONFIG);

		const saved = writeConfig(dir, {
			serverUrl: " http://127.0.0.1:9999/v1/ ",
			includeSystemPrompt: true,
			includeProjectContext: false,
			customPrompt: "Answer in Vietnamese",
			timeoutMs: 100,
		});
		assert.equal(saved.timeoutMs, MIN_TIMEOUT_MS);
		assert.deepEqual(readConfig(dir), saved);

		assert.equal(resolveServerUrl(saved, { GEMINI_SERVER_URL: "http://127.0.0.1:7777" }), "http://127.0.0.1:9999");
		assert.equal(
			resolveServerUrl({ serverUrl: "" }, { GEMINI_SERVER_URL: "http://127.0.0.1:7777/v1/" }),
			"http://127.0.0.1:7777",
		);
		assert.equal(resolveServerUrl({ serverUrl: "" }, {}), DEFAULT_SERVER_URL);
		assert.equal(normalizeConfig([]).timeoutMs, DEFAULT_TIMEOUT_MS);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("resolveTurnSystemPrompt handles all combinations and never mutates options permanently", () => {
	const makeOptions = () => ({
		selectedTools: ["read", "bash"],
		hiddenTools: ["secret"],
		skills: [{ name: "skill-a" }],
		contextFiles: [{ path: "/repo/AGENTS.md", content: "Rule A" }],
		appendSystemPrompt: "Base addendum",
		forceSystemPrompt: "pre-existing",
	});

	// 1. All OFF -> empty string, callback not called, options untouched
	const opts1 = makeOptions();
	let called1 = false;
	const p1 = resolveTurnSystemPrompt(
		opts1,
		{ includeSystemPrompt: false, includeProjectContext: false, customPrompt: "   " },
		() => {
			called1 = true;
			return "should not run";
		},
	);
	assert.equal(p1, "");
	assert.equal(called1, false);
	assert.deepEqual(opts1, makeOptions());

	// 2. Base OFF + Project ON
	const opts2 = makeOptions();
	const p2 = resolveTurnSystemPrompt(
		opts2,
		{ includeSystemPrompt: false, includeProjectContext: true, customPrompt: "" },
		() => "unused",
	);
	assert.match(p2, /Project-specific instructions and guidelines:/);
	assert.match(p2, /<project_instructions path="\/repo\/AGENTS\.md">\nRule A\n<\/project_instructions>/);
	assert.deepEqual(opts2, makeOptions());

	// 3. Base OFF + Custom only
	const opts3 = makeOptions();
	const p3 = resolveTurnSystemPrompt(
		opts3,
		{ includeSystemPrompt: false, includeProjectContext: false, customPrompt: "Cite URLs." },
		() => "unused",
	);
	assert.equal(p3, "Cite URLs.");
	assert.deepEqual(opts3, makeOptions());

	// 4. Base OFF + Project ON + Custom ON
	const opts4 = makeOptions();
	const p4 = resolveTurnSystemPrompt(
		opts4,
		{ includeSystemPrompt: false, includeProjectContext: true, customPrompt: "Cite URLs." },
		() => "unused",
	);
	assert.equal(
		p4,
		'Project-specific instructions and guidelines:\n\n<project_instructions path="/repo/AGENTS.md">\nRule A\n</project_instructions>\n\nCite URLs.',
	);
	assert.deepEqual(opts4, makeOptions());

	// 5. Base ON strips tools/skills/project-context during render and restores all fields after
	const opts5 = makeOptions();
	let seenDuringRender;
	const p5 = resolveTurnSystemPrompt(
		opts5,
		{ includeSystemPrompt: true, includeProjectContext: false, customPrompt: "Research mode" },
		() => {
			seenDuringRender = {
				selectedTools: [...opts5.selectedTools],
				hiddenTools: [...opts5.hiddenTools],
				skills: [...opts5.skills],
				contextFiles: [...opts5.contextFiles],
				appendSystemPrompt: opts5.appendSystemPrompt,
				forceSystemPrompt: opts5.forceSystemPrompt,
			};
			return "Rendered Base Prompt";
		},
	);
	assert.equal(p5, "Rendered Base Prompt");
	assert.deepEqual(seenDuringRender, {
		selectedTools: [],
		hiddenTools: [],
		skills: [],
		contextFiles: [],
		appendSystemPrompt: "Base addendum\n\nResearch mode",
		forceSystemPrompt: undefined,
	});
	assert.deepEqual(opts5, makeOptions());

	// 6. Base ON restores options even if readRenderedPrompt throws
	const opts6 = makeOptions();
	assert.throws(
		() =>
			resolveTurnSystemPrompt(
				opts6,
				{ includeSystemPrompt: true, includeProjectContext: true, customPrompt: "" },
				() => {
					throw new Error("boom");
				},
			),
		/boom/,
	);
	assert.deepEqual(opts6, makeOptions());
});

// ============================================================================
// models.ts tests
// ============================================================================

test("parseTasksModelsResponse filters :tasks, avoids double suffix, and falls back", () => {
	assert.equal(FALLBACK_TASKS_MODELS.length, 3);
	assert.ok(
		FALLBACK_TASKS_MODELS.every((m) => m.provider === PROVIDER && m.id.endsWith(":tasks") && m.reasoning === false),
	);
	assert.ok(FALLBACK_TASKS_MODELS.some((m) => m.id === "helium:tasks"));
	assert.ok(!FALLBACK_TASKS_MODELS.some((m) => m.id === "4-hydrogen:tasks"));

	const parsed = parseTasksModelsResponse(
		{
			data: [
				{ id: "carbon", display_name: "Gemini 4 Carbon" },
				{ id: "carbon:tasks", display_name: "Gemini 4 Carbon" },
				{ id: "carbon:tasks", display_name: "Duplicate" },
				{ id: "neon:tasks", display_name: "Gemini 4 Neon (Tasks)" },
				{ id: "helium:tasks", display_name: "Heli" },
				{ id: "u2/auto:tasks" },
			],
		},
		"http://127.0.0.1:8788/v1",
	);
	assert.deepEqual(
		parsed.map((m) => ({ id: m.id, name: m.name, baseUrl: m.baseUrl, reasoning: m.reasoning })),
		[
			{ id: "carbon:tasks", name: "Gemini 4 Carbon (Tasks)", baseUrl: "http://127.0.0.1:8788", reasoning: false },
			{ id: "neon:tasks", name: "Gemini 4 Neon (Tasks)", baseUrl: "http://127.0.0.1:8788", reasoning: false },
			{ id: "helium:tasks", name: "Helium (Tasks)", baseUrl: "http://127.0.0.1:8788", reasoning: false },
			{ id: "u2/auto:tasks", name: "u2/auto (Tasks)", baseUrl: "http://127.0.0.1:8788", reasoning: false },
		],
	);

	assert.deepEqual(
		parseTasksModelsResponse({ data: [{ id: "helium:tasks" }] }, "http://127.0.0.1:8788/v1").map((m) => ({
			id: m.id,
			name: m.name,
		})),
		[{ id: "helium:tasks", name: "Gemini Helium (Tasks)" }],
	);

	assert.deepEqual(
		parseTasksModelsResponse({ data: [{ id: "carbon" }] }).map((m) => m.id),
		FALLBACK_TASKS_MODELS.map((m) => m.id),
	);
});

test("fetchTasksModels and fetchServerHealth handle live and offline servers", async () => {
	await withHttpServer(
		(req, res) => {
			if (req.url === "/v1/models") {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({ data: [{ id: "carbon:tasks", display_name: "Gemini 4 Carbon" }, { id: "carbon" }] }),
				);
				return;
			}
			if (req.url === "/health") {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(JSON.stringify({ status: "ok", default_account: 4, email: "u4@example.com" }));
				return;
			}
			res.writeHead(404).end();
		},
		async (baseUrl) => {
			const modelsRes = await fetchTasksModels(baseUrl);
			assert.equal(modelsRes.live, true);
			assert.deepEqual(
				modelsRes.models.map((m) => m.id),
				["carbon:tasks"],
			);

			const healthRes = await fetchServerHealth(baseUrl);
			assert.equal(healthRes.ok, true);
			assert.equal(healthRes.data?.default_account, 4);
		},
	);

	const deadUrl = await getUnusedPortUrl();
	const offlineModels = await fetchTasksModels(deadUrl, { timeoutMs: 1000 });
	assert.equal(offlineModels.live, false);
	assert.equal(offlineModels.models.length, FALLBACK_TASKS_MODELS.length);

	// 200 payload with zero :tasks models reports live: false and uses fallback
	await withHttpServer(
		(_req, res) => {
			res.writeHead(200, { "Content-Type": "application/json" });
			res.end(JSON.stringify({ data: [{ id: "carbon" }] }));
		},
		async (baseUrl) => {
			const noTasks = await fetchTasksModels(baseUrl);
			assert.equal(noTasks.live, false);
			assert.equal(noTasks.models.length, FALLBACK_TASKS_MODELS.length);
		},
	);

	const offlineHealth = await fetchServerHealth(deadUrl, { timeoutMs: 1000 });
	assert.equal(offlineHealth.ok, false);
});

// ============================================================================
// session.ts tests
// ============================================================================

test("planTasksTurn handles Turn 1, Turn 2 reuse, trailing user coalescing, rewinds, and config resets", () => {
	const fp1 = configFingerprint(DEFAULT_CONFIG, 0);
	const fp2 = configFingerprint({ ...DEFAULT_CONFIG, customPrompt: "Be brief" }, 0);

	// Turn 1: fresh session, blank system prompt omitted
	const t1 = planTasksTurn({
		messages: [{ role: "user", content: "Hello Tasks" }],
		piSessionId: "sess-1234",
		configFingerprint: fp1,
		systemPrompt: "",
		mintId: () => "gw-thread-1",
	});
	assert.equal(t1.reused, false);
	assert.equal(t1.sessionId, "gw-thread-1");
	assert.equal(t1.nextAnchor, formatAnchor("gw-thread-1", 1, fp1));
	assert.deepEqual(t1.requestMessages, [{ role: "user", content: "Hello Tasks" }]);
	assert.deepEqual(parseAnchor(t1.nextAnchor), { sessionId: "gw-thread-1", turn: 1, configFingerprint: fp1 });

	// Turn 2 with queued consecutive user messages: reuses sessionId, increments turn, coalesces user messages
	const t2 = planTasksTurn({
		messages: [
			{ role: "user", content: "Hello Tasks" },
			{
				role: "assistant",
				provider: PROVIDER,
				responseId: t1.nextAnchor,
				content: [
					{ type: "thinking", thinking: "internal" },
					{ type: "text", text: "Hi there" },
				],
			},
			{ role: "user", content: "First follow-up" },
			{
				role: "user",
				content: [
					{ type: "text", text: "Second follow-up" },
					{ type: "image", data: "x" },
				],
			},
		],
		piSessionId: "sess-1234",
		configFingerprint: fp1,
		systemPrompt: "   ",
		mintId: () => "gw-thread-should-not-mint",
	});
	assert.equal(t2.reused, true);
	assert.equal(t2.sessionId, "gw-thread-1");
	assert.equal(t2.nextAnchor, formatAnchor("gw-thread-1", 2, fp1));
	assert.deepEqual(t2.requestMessages, [
		{ role: "user", content: "Hello Tasks" },
		{ role: "assistant", content: "Hi there" },
		{ role: "user", content: "First follow-up\n\nSecond follow-up\n[image omitted: HTTP Tasks mode is text-only]" },
	]);

	// Config change or /gemini-web-config reset mints a fresh thread and includes system prompt
	const tReset = planTasksTurn({
		messages: [
			{ role: "user", content: "Hello Tasks" },
			{
				role: "assistant",
				provider: PROVIDER,
				responseId: t1.nextAnchor,
				content: [{ type: "text", text: "Hi there" }],
			},
			{ role: "user", content: "After toggle" },
		],
		configFingerprint: fp2,
		systemPrompt: "Be brief",
		mintId: () => "gw-thread-2",
	});
	assert.equal(tReset.reused, false);
	assert.equal(tReset.sessionId, "gw-thread-2");
	assert.deepEqual(tReset.requestMessages[0], { role: "system", content: "Be brief" });

	// /tree rewind before the previous anchor produces no matching anchor -> mints fresh thread
	const tRewind = planTasksTurn({
		messages: [{ role: "user", content: "Rewound prompt" }],
		configFingerprint: fp1,
		mintId: () => "gw-thread-rewind",
	});
	assert.equal(tRewind.reused, false);
	assert.equal(tRewind.sessionId, "gw-thread-rewind");

	// Switching mid-session from Antigravity after a previous gemini-web anchor mints a fresh thread
	const tSwitch = planTasksTurn({
		messages: [
			{ role: "user", content: "Earlier gw turn" },
			{
				role: "assistant",
				provider: PROVIDER,
				responseId: t1.nextAnchor,
				content: [{ type: "text", text: "Gw reply" }],
			},
			{ role: "user", content: "Check repo" },
			{ role: "assistant", provider: "antigravity", content: [{ type: "toolCall", name: "read" }] },
			{ role: "toolResult", toolName: "read", content: [{ type: "text", text: "package.json contents" }] },
			{ role: "user", content: "Now research online" },
		],
		configFingerprint: fp1,
		mintId: () => "gw-thread-3",
	});
	assert.equal(tSwitch.reused, false);
	assert.equal(tSwitch.sessionId, "gw-thread-3");
	assert.deepEqual(tSwitch.requestMessages.at(-1), {
		role: "user",
		content: "[tool result read]: package.json contents\n\nNow research online",
	});

	// Intervening system message after anchor still reuses thread; aborted/error assistant turns are omitted
	const tSys = planTasksTurn({
		messages: [
			{ role: "user", content: "Hello Tasks" },
			{
				role: "assistant",
				provider: PROVIDER,
				responseId: t1.nextAnchor,
				content: [{ type: "text", text: "Hi there" }],
			},
			{ role: "system", content: "updated system diff" },
			{ role: "user", content: "Still same thread" },
		],
		configFingerprint: fp1,
		mintId: () => "unused",
	});
	assert.equal(tSys.reused, true);
	assert.equal(tSys.sessionId, "gw-thread-1");

	const tAfterErr = planTasksTurn({
		messages: [
			{ role: "user", content: "First" },
			{
				role: "assistant",
				provider: PROVIDER,
				stopReason: "aborted",
				content: [{ type: "text", text: "stale partial" }],
			},
			{ role: "user", content: "Retry cleanly" },
		],
		configFingerprint: fp1,
		mintId: () => "gw-thread-retry",
	});
	assert.equal(tAfterErr.reused, false);
	assert.deepEqual(tAfterErr.requestMessages, [{ role: "user", content: "First\n\nRetry cleanly" }]);
});

// ============================================================================
// stream.ts loopback HTTP tests
// ============================================================================

test("streamGeminiWebTasks streams UTF-8 split thinking + text chunks and omits disallowed fields", async () => {
	let receivedBody;
	let receivedAuth;

	await withHttpServer(
		(req, res) => {
			receivedAuth = req.headers.authorization;
			let raw = "";
			req.on("data", (chunk) => {
				raw += chunk;
			});
			req.on("end", () => {
				receivedBody = JSON.parse(raw);
				res.writeHead(200, {
					"Content-Type": "text/event-stream",
					"Cache-Control": "no-cache",
				});

				const chunkPayload = (delta, finishReason = null) =>
					`data: ${JSON.stringify({
						id: "chatcmpl-1",
						object: "chat.completion.chunk",
						created: 1,
						model: "u4/carbon:tasks",
						choices: [{ index: 0, delta, finish_reason: finishReason }],
					})}\n\n`;

				res.write(': stream-open {"req_id":"r1"}\n\n');
				res.write(chunkPayload({ role: "assistant" }));
				res.write(': keep-alive {"phase":"thinking"}\n\n');
				res.write(chunkPayload({ reasoning_content: "Step 1\n" }));

				// Split a multi-byte UTF-8 sequence ("Xin chào 🌍") across TCP writes
				const utf8Line = Buffer.from(chunkPayload({ content: "Xin chào 🌍" }), "utf8");
				const splitAt = utf8Line.indexOf(0xf0) + 2; // middle of 4-byte earth emoji
				res.write(utf8Line.subarray(0, splitAt));
				setTimeout(() => {
					res.write(utf8Line.subarray(splitAt));
					res.write(chunkPayload({}, "stop"));
					res.end("data: [DONE]\n\n");
				}, 15);
			});
		},
		async (baseUrl) => {
			const rec = makeRecorderSink();
			await streamGeminiWebTasks(
				{
					baseUrl,
					modelId: "carbon:tasks",
					sessionId: "gw-1",
					nextAnchor: "gw-1/1|abc",
					messages: [{ role: "user", content: "hello" }],
				},
				rec.sink,
			);

			const out = rec.result();
			assert.equal(out.failure, undefined);
			assert.equal(out.thinking, "Step 1\n");
			assert.equal(out.text, "Xin chào 🌍");
			assert.equal(out.responseId, "gw-1/1|abc");
			assert.equal(out.finishReason, "stop");

			assert.equal(receivedAuth, undefined);
			assert.deepEqual(Object.keys(receivedBody).sort(), ["messages", "model", "session_id", "stream"]);
			assert.equal("tools" in receivedBody, false);
			assert.equal("tool_choice" in receivedBody, false);
			assert.equal("temporary" in receivedBody, false);
			assert.equal("auto_allow" in receivedBody, false);
			assert.equal("reasoning_effort" in receivedBody, false);
		},
	);
});

test("streamGeminiWebTasks handles SSE :error, 409 conflict, 503, ECONNREFUSED, and user abort cleanly", async () => {
	// 1. SSE : error stops before fallback [Gemini Web error: ...] text
	await withHttpServer(
		(_req, res) => {
			res.writeHead(200, { "Content-Type": "text/event-stream" });
			res.write('data: {"choices":[{"index":0,"delta":{"content":"partial "},"finish_reason":null}]}\n\n');
			res.write(': error {"error":"Safety filter triggered"}\n\n');
			res.write(
				'data: {"choices":[{"index":0,"delta":{"content":"\\n[Gemini Web error: Safety filter triggered]"},"finish_reason":"stop"}]}\n\n',
			);
			res.end("data: [DONE]\n\n");
		},
		async (baseUrl) => {
			const rec = makeRecorderSink();
			await streamGeminiWebTasks(
				{
					baseUrl,
					modelId: "carbon:tasks",
					sessionId: "gw-1",
					nextAnchor: "gw-1/1|abc",
					messages: [{ role: "user", content: "hi" }],
				},
				rec.sink,
			);
			const out = rec.result();
			assert.equal(out.text, "partial ");
			assert.equal(out.responseId, undefined);
			assert.equal(out.failure?.reason, "error");
			assert.match(out.failure?.message ?? "", /Safety filter triggered/);
		},
	);

	// 2. HTTP 409 conflict includes X-Active-Request-Id and jobs wait hint
	await withHttpServer(
		(_req, res) => {
			res.writeHead(409, {
				"Content-Type": "application/json",
				"X-Active-Request-Id": "req-42",
				"X-Active-Cid": "c_abc",
			});
			res.end(JSON.stringify({ detail: "Generation is still in progress." }));
		},
		async (baseUrl) => {
			const rec = makeRecorderSink();
			await streamGeminiWebTasks(
				{
					baseUrl,
					modelId: "carbon:tasks",
					sessionId: "gw-1",
					nextAnchor: "gw-1/1|abc",
					messages: [{ role: "user", content: "hi" }],
				},
				rec.sink,
			);
			const out = rec.result();
			assert.equal(out.responseId, undefined);
			assert.equal(out.failure?.reason, "error");
			assert.match(out.failure?.message ?? "", /geminiweb2api jobs wait req-42/);
		},
	);

	// 3. HTTP 503 bridge/account error
	await withHttpServer(
		(_req, res) => {
			res.writeHead(503, { "Content-Type": "application/json" });
			res.end(JSON.stringify({ detail: "Extension bridge disconnected." }));
		},
		async (baseUrl) => {
			const rec = makeRecorderSink();
			await streamGeminiWebTasks(
				{
					baseUrl,
					modelId: "carbon:tasks",
					sessionId: "gw-1",
					nextAnchor: "gw-1/1|abc",
					messages: [{ role: "user", content: "hi" }],
				},
				rec.sink,
			);
			const out = rec.result();
			assert.equal(out.responseId, undefined);
			assert.match(out.failure?.message ?? "", /Extension bridge disconnected/);
			assert.match(out.failure?.message ?? "", /geminiweb2api doctor/);
		},
	);

	// 4. Connection refused
	const deadUrl = await getUnusedPortUrl();
	{
		const rec = makeRecorderSink();
		await streamGeminiWebTasks(
			{
				baseUrl: deadUrl,
				modelId: "carbon:tasks",
				sessionId: "gw-1",
				nextAnchor: "gw-1/1|abc",
				messages: [{ role: "user", content: "hi" }],
			},
			rec.sink,
		);
		const out = rec.result();
		assert.equal(out.failure?.reason, "error");
		assert.match(out.failure?.message ?? "", /Cannot reach geminiweb2api/);
	}

	// 5. User abort mid-stream closes socket and stamps no anchor
	let serverSawClose = false;
	await withHttpServer(
		(req, res) => {
			res.writeHead(200, { "Content-Type": "text/event-stream" });
			res.write('data: {"choices":[{"index":0,"delta":{"content":"started"},"finish_reason":null}]}\n\n');
			req.on("close", () => {
				serverSawClose = true;
			});
		},
		async (baseUrl) => {
			const ac = new AbortController();
			const rec = makeRecorderSink();
			const runPromise = streamGeminiWebTasks(
				{
					baseUrl,
					modelId: "carbon:tasks",
					sessionId: "gw-1",
					nextAnchor: "gw-1/1|abc",
					messages: [{ role: "user", content: "hi" }],
					signal: ac.signal,
				},
				rec.sink,
			);
			setTimeout(() => ac.abort(), 25);
			await runPromise;
			const out = rec.result();
			assert.equal(out.failure?.reason, "aborted");
			assert.equal(out.responseId, undefined);
			await new Promise((r) => setTimeout(r, 20));
			assert.equal(serverSawClose, true);
		},
	);

	// 6. SSE JSON data.error payload + case-insensitive header override
	let capturedHeaders;
	await withHttpServer(
		(req, res) => {
			capturedHeaders = req.headers;
			res.writeHead(200, { "Content-Type": "text/event-stream" });
			res.write('data: {"error":{"message":"Rate limit hit"}}\n\n');
			res.end("data: [DONE]\n\n");
		},
		async (baseUrl) => {
			const rec = makeRecorderSink();
			await streamGeminiWebTasks(
				{
					baseUrl,
					modelId: "carbon:tasks",
					sessionId: "gw-1",
					nextAnchor: "gw-1/1|abc",
					messages: [{ role: "user", content: "hi" }],
					apiKey: "secret-1",
					headers: { authorization: "Bearer override-2", "x-custom": "yes" },
				},
				rec.sink,
			);
			const out = rec.result();
			assert.equal(out.responseId, undefined);
			assert.equal(out.failure?.reason, "error");
			assert.match(out.failure?.message ?? "", /Rate limit hit/);
			assert.equal(capturedHeaders.authorization, "Bearer override-2");
			assert.equal(capturedHeaders["x-custom"], "yes");
		},
	);
});

test("S3/S4: pi-agy.json 0o600 persistence, legacy gemini-web.json fallback, and non-loopback http rejection", async () => {
	const dir = mkdtempSync(join(tmpdir(), "gw-s4-"));
	try {
		// Legacy gemini-web.json fallback works non-destructively
		const legacy = { serverUrl: "http://localhost:8788", includeSystemPrompt: true };
		writeFileSync(join(dir, CONFIG_FILENAME), JSON.stringify(legacy), "utf8");
		assert.equal(readConfig(dir).serverUrl, "http://localhost:8788");
		assert.equal(readConfig(dir).includeSystemPrompt, true);

		// writeConfig writes pi-agy.json with 0o600 permissions without clobbering legacy file
		writeConfig(dir, {
			serverUrl: "https://gw.example.com/v1/",
			includeSystemPrompt: false,
			includeProjectContext: true,
			customPrompt: "Concise",
			timeoutMs: 30_000,
		});
		assert.equal(statSync(join(dir, "pi-agy.json")).mode & 0o777, 0o600);
		assert.equal(JSON.parse(readFileSync(join(dir, CONFIG_FILENAME), "utf8")).serverUrl, "http://localhost:8788");

		// Loopback http:// and remote https:// allowed
		assert.equal(normalizeBaseUrl("http://127.0.0.1:8787/v1/"), "http://127.0.0.1:8787");
		assert.equal(normalizeBaseUrl("http://localhost:8787/"), "http://localhost:8787");
		assert.equal(normalizeBaseUrl("http://[::1]:8787/v1"), "http://[::1]:8787");
		assert.equal(normalizeBaseUrl("https://gw.example.com/v1/"), "https://gw.example.com");

		// Non-loopback http:// and non-http(s) schemes rejected without calling fetch
		assert.throws(() => normalizeBaseUrl("http://remote.example.com:8787"), /Disallowed insecure http:\/\//);
		assert.throws(() => normalizeBaseUrl("http://10.0.0.5:8787"), /Disallowed insecure http:\/\//);
		assert.throws(() => normalizeBaseUrl("ftp://127.0.0.1:8787"), /Unsupported URL scheme/);

		let fetchCalled = false;
		const spyFetch = async () => {
			fetchCalled = true;
			throw new Error("should not be called");
		};
		const badModels = await fetchTasksModels("http://remote.example.com:8787", { fetchImpl: spyFetch });
		assert.equal(badModels.live, false);
		assert.match(badModels.error ?? "", /Disallowed insecure http:\/\//);
		assert.equal(fetchCalled, false);

		const badHealth = await fetchServerHealth("http://remote.example.com:8787", { fetchImpl: spyFetch });
		assert.equal(badHealth.ok, false);
		assert.match(badHealth.error ?? "", /Disallowed insecure http:\/\//);
		assert.equal(fetchCalled, false);

		const rec = makeRecorderSink();
		await streamGeminiWebTasks(
			{
				baseUrl: "http://remote.example.com:8787",
				modelId: "carbon:tasks",
				sessionId: "gw-1",
				nextAnchor: "gw-1/1|abc",
				messages: [{ role: "user", content: "hi" }],
				fetchImpl: spyFetch,
			},
			rec.sink,
		);
		assert.equal(fetchCalled, false);
		assert.match(rec.result().failure?.message ?? "", /Disallowed insecure http:\/\//);

		// Redirects are rejected with redirect: "error"
		let seenRedirectMode;
		await fetchTasksModels("http://127.0.0.1:8787", {
			fetchImpl: async (_url, init) => {
				seenRedirectMode = init?.redirect;
				return new Response(JSON.stringify({ data: [] }), { status: 200 });
			},
		});
		assert.equal(seenRedirectMode, "error");
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("S4: uses GEMINI_WEB_API_KEY (not GEMINI_API_KEY), skips eager session_start probe, and redacts email", async () => {
	const dir = mkdtempSync(join(tmpdir(), "gw-ext-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	const prevOffline = process.env.PI_OFFLINE;
	const prevWebKey = process.env.GEMINI_WEB_API_KEY;
	const prevGenericKey = process.env.GEMINI_API_KEY;
	const prevServerUrl = process.env.GEMINI_SERVER_URL;
	const prevFetch = globalThis.fetch;

	try {
		process.env.PI_CODING_AGENT_DIR = dir;
		delete process.env.PI_OFFLINE;
		delete process.env.GEMINI_SERVER_URL;
		process.env.GEMINI_API_KEY = "wrong-generic-key";
		process.env.GEMINI_WEB_API_KEY = "dedicated-gw-key";

		const fetchCalls = [];
		globalThis.fetch = async (url, init) => {
			fetchCalls.push({ url: String(url), headers: init?.headers, redirect: init?.redirect });
			return new Response(JSON.stringify({ data: [{ id: "carbon:tasks" }] }), {
				status: 200,
				headers: { "Content-Type": "application/json" },
			});
		};

		let registeredProvider = null;
		const handlers = new Map();
		const commands = new Map();
		const pi = {
			registerProvider(def) {
				registeredProvider = def;
			},
			on(event, fn) {
				if (!handlers.has(event)) handlers.set(event, []);
				handlers.get(event).push(fn);
			},
			registerCommand(name, def) {
				commands.set(name, def);
			},
		};

		geminiWebExtension(pi);
		assert.ok(registeredProvider);

		// Auth resolve uses GEMINI_WEB_API_KEY only
		const envRequests = [];
		const resolvedAuth = await registeredProvider.auth.apiKey.resolve({
			ctx: {
				env: async (name) => {
					envRequests.push(name);
					return name === "GEMINI_WEB_API_KEY" ? "from-auth-ctx" : "wrong";
				},
			},
		});
		assert.deepEqual(envRequests, ["GEMINI_WEB_API_KEY"]);
		assert.deepEqual(resolvedAuth, { auth: { apiKey: "from-auth-ctx" }, source: "GEMINI_WEB_API_KEY" });

		// session_start with non-gemini-web model and no explicit serverUrl does NOT probe server
		const nonGwCtx = {
			hasUI: false,
			model: { provider: "antigravity", id: "gemini-4-neon" },
			ui: { setStatus() {} },
		};
		for (const fn of handlers.get("session_start") ?? []) {
			await fn({}, nonGwCtx);
		}
		await new Promise((r) => setTimeout(r, 15));
		assert.equal(fetchCalls.length, 0);

		// session_start when gemini-web IS selected probes with GEMINI_WEB_API_KEY and redirect: "error"
		const gwCtx = {
			hasUI: false,
			model: { provider: PROVIDER, id: "carbon:tasks" },
			modelRegistry: {
				getApiKeyForProvider: async (prov) => (prov === PROVIDER ? "registry-gw-key" : undefined),
			},
			ui: { setStatus() {} },
		};
		for (const fn of handlers.get("session_start") ?? []) {
			await fn({}, gwCtx);
		}
		await new Promise((r) => setTimeout(r, 15));
		assert.equal(fetchCalls.length, 1);
		assert.equal(fetchCalls[0].headers.Authorization, "Bearer registry-gw-key");
		assert.equal(fetchCalls[0].redirect, "error");

		// Email redaction in health notification summary
		const summary = formatHealthSummary(
			{ ok: true, data: { default_account: 2, email: "secret.user@example.com" } },
			"carbon:tasks",
		);
		assert.doesNotMatch(summary, /secret\.user@example\.com/);
		assert.match(summary, /account \/u\/2 \(signed in\)/);

		// Restore global fetch so adapter streams against local HTTP test server
		globalThis.fetch = prevFetch;

		// Adapter uses GEMINI_WEB_API_KEY, not GEMINI_API_KEY
		await withHttpServer(
			(req, res) => {
				assert.equal(req.headers.authorization, "Bearer dedicated-gw-key");
				res.writeHead(200, { "Content-Type": "text/event-stream" });
				res.write('data: {"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\n');
				res.end("data: [DONE]\n\n");
			},
			async (baseUrl) => {
				const streamFn = createTasksStreamHandler({
					getConfig: () => ({ ...DEFAULT_CONFIG, serverUrl: baseUrl }),
					getFingerprint: () => "fp1",
				});
				const evStream = streamFn(
					{ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER },
					{ messages: [{ role: "user", content: "hi" }] },
				);
				const events = [];
				for await (const ev of evStream) {
					events.push(ev);
				}
				assert.ok(events.some((e) => e.type === "done" && e.reason === "stop"));
			},
		);
	} finally {
		globalThis.fetch = prevFetch;
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		if (prevOffline === undefined) delete process.env.PI_OFFLINE;
		else process.env.PI_OFFLINE = prevOffline;
		if (prevWebKey === undefined) delete process.env.GEMINI_WEB_API_KEY;
		else process.env.GEMINI_WEB_API_KEY = prevWebKey;
		if (prevGenericKey === undefined) delete process.env.GEMINI_API_KEY;
		else process.env.GEMINI_API_KEY = prevGenericKey;
		if (prevServerUrl === undefined) delete process.env.GEMINI_SERVER_URL;
		else process.env.GEMINI_SERVER_URL = prevServerUrl;
		rmSync(dir, { recursive: true, force: true });
	}
});

test("R3: PiDraftSink and streamGeminiWebTasks handle many deltas and multi-line chunks cleanly", async () => {
	const sink = new PiDraftSink({ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER });
	sink.begin();
	for (let i = 0; i < 500; i++) {
		sink.append("thinking", `t${i} `);
	}
	for (let i = 0; i < 500; i++) {
		sink.append("text", `w${i} `);
	}
	sink.stamp("gw-1/1|fp");
	sink.finish("stop");
	sink.end();

	const events = [];
	for await (const ev of sink.events) {
		events.push(ev);
	}
	const doneEv = events.find((e) => e.type === "done");
	assert.ok(doneEv);
	assert.equal(doneEv.message.content.length, 2);
	assert.equal(doneEv.message.content[0].type, "thinking");
	assert.ok(doneEv.message.content[0].thinking.startsWith("t0 t1 "));
	assert.equal(doneEv.message.content[1].type, "text");
	assert.ok(doneEv.message.content[1].text.endsWith("w499 "));

	// Multi-line SSE burst inside a single read chunk with cursor-based scanning
	await withHttpServer(
		(_req, res) => {
			res.writeHead(200, { "Content-Type": "text/event-stream" });
			const lines = [];
			for (let i = 0; i < 50; i++) {
				lines.push(
					`data: ${JSON.stringify({ choices: [{ index: 0, delta: { content: `${i},` }, finish_reason: null }] })}\n\n`,
				);
			}
			lines.push('data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\n');
			lines.push("data: [DONE]\n\n");
			res.end(lines.join(""));
		},
		async (baseUrl) => {
			const rec = makeRecorderSink();
			await streamGeminiWebTasks(
				{
					baseUrl,
					modelId: "carbon:tasks",
					sessionId: "gw-burst",
					nextAnchor: "gw-burst/1|fp",
					messages: [{ role: "user", content: "count" }],
				},
				rec.sink,
			);
			const out = rec.result();
			assert.equal(out.finishReason, "stop");
			assert.ok(out.text.startsWith("0,1,2,"));
			assert.ok(out.text.endsWith("48,49,"));
		},
	);
});

test("createTasksStreamHandler enforces pure pass-through when prompt toggles are off and blocks shared-memory leak", async () => {
	// 1. Even if a stray system message enters context.messages, all-OFF config drops it outbound
	const capturedRequests = [];
	await withHttpServer(
		(req, res) => {
			let raw = "";
			req.on("data", (chunk) => {
				raw += chunk;
			});
			req.on("end", () => {
				capturedRequests.push(JSON.parse(raw));
				res.writeHead(200, { "Content-Type": "text/event-stream" });
				res.write('data: {"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\n');
				res.end("data: [DONE]\n\n");
			});
		},
		async (baseUrl) => {
			const offHandler = createTasksStreamHandler({
				getConfig: () => ({ ...DEFAULT_CONFIG, serverUrl: baseUrl }),
				getFingerprint: () => "fp-off",
			});
			for await (const _ev of offHandler(
				{ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER },
				{
					messages: [
						{ role: "system", content: "LEAKED_BY_OTHER_EXT", timestamp: 1 },
						{ role: "user", content: "hi", timestamp: 2 },
					],
				},
			)) {
				// drain stream
			}

			const customHandler = createTasksStreamHandler({
				getConfig: () => ({ ...DEFAULT_CONFIG, serverUrl: baseUrl, customPrompt: "Be brief." }),
				getFingerprint: () => "fp-custom",
			});
			for await (const _ev of customHandler(
				{ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER },
				{
					messages: [
						{ role: "system", content: "Be brief.", timestamp: 1 },
						{ role: "user", content: "hi", timestamp: 2 },
					],
				},
			)) {
				// drain stream
			}

			const projHandler = createTasksStreamHandler({
				getConfig: () => ({ ...DEFAULT_CONFIG, serverUrl: baseUrl, includeProjectContext: true }),
				getFingerprint: () => "fp-proj",
			});
			for await (const _ev of projHandler(
				{ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER },
				{
					messages: [
						{ role: "system", content: "Project rules", timestamp: 1 },
						{ role: "user", content: "hi", timestamp: 2 },
					],
				},
			)) {
				// drain stream
			}
		},
	);

	assert.equal(capturedRequests.length, 3);
	assert.deepEqual(capturedRequests[0].messages, [{ role: "user", content: "hi" }]);
	assert.deepEqual(capturedRequests[1].messages, [
		{ role: "system", content: "Be brief." },
		{ role: "user", content: "hi" },
	]);
	assert.deepEqual(capturedRequests[2].messages, [
		{ role: "system", content: "Project rules" },
		{ role: "user", content: "hi" },
	]);

	// 2. Integration: geminiWebExtension followed by registerSharedMemory in a project cwd yields empty systemPrompt
	const dir = mkdtempSync(join(tmpdir(), "gw-mem-chain-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	const prevOffline = process.env.PI_OFFLINE;
	try {
		process.env.PI_CODING_AGENT_DIR = dir;
		process.env.PI_OFFLINE = "1";

		const handlers = new Map();
		const pi = {
			registerProvider() {},
			on(event, fn) {
				if (!handlers.has(event)) handlers.set(event, []);
				handlers.get(event).push(fn);
			},
			registerCommand() {},
		};

		let memoryExecCalls = 0;
		geminiWebExtension(pi);
		registerSharedMemory(pi, {
			resolveBinary: () => "/mock/bin/agent-memory",
			isEnabled: async () => true,
			execFile: async () => {
				memoryExecCalls += 1;
				return { stdout: "LEAKED_MEMORY\n", stderr: "" };
			},
			spawn: () => {
				throw new Error("should not spawn memory sync for gemini-web");
			},
		});

		const ctx = {
			cwd: "/tmp/non-home-project",
			hasUI: false,
			model: { provider: PROVIDER, id: "carbon:tasks" },
		};
		for (const fn of handlers.get("session_start") ?? []) {
			await fn({}, ctx);
		}

		let currentSystemPrompt = "BASE_PI_SYSTEM_PROMPT";
		const promptOpts = {
			selectedTools: ["read", "bash"],
			hiddenTools: [],
			skills: [{ name: "audit" }],
			contextFiles: [{ path: "/tmp/non-home-project/AGENTS.md", content: "Repo rules" }],
			appendSystemPrompt: "",
			forceSystemPrompt: undefined,
		};
		for (const fn of handlers.get("before_agent_start") ?? []) {
			const res = await fn(
				{
					type: "before_agent_start",
					systemPrompt: currentSystemPrompt,
					systemPromptOptions: promptOpts,
				},
				ctx,
			);
			if (res && res.systemPrompt !== undefined) {
				currentSystemPrompt = res.systemPrompt;
			}
		}

		assert.equal(currentSystemPrompt, "");
		assert.equal(memoryExecCalls, 0);
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		if (prevOffline === undefined) delete process.env.PI_OFFLINE;
		else process.env.PI_OFFLINE = prevOffline;
		rmSync(dir, { recursive: true, force: true });
	}
});

test("status formatters, SSE status comments, and adapter lifecycle hooks", async () => {
	// 1. status.ts normalization & formatting
	assert.equal(formatStatusWidgetLines(createIdleUiState()), undefined);
	assert.equal(formatFooterBadge(createIdleUiState()), "gw: tasks");

	const remote = normalizeLiveStatus({
		cid: "c_live",
		running: true,
		phase: "subagents",
		headline: "Auditing PR",
		latest_thought: "Line 1\nTracing drag states\n",
		latest_step: "Checking slider control",
		steps_count: 132,
		main_steps_count: 12,
		subagents_running: 2,
		subagents_total: 3,
		subagents: [
			{ title: "Done Subagent", cid: "c_s0", running: false, done: true, steps_count: 20 },
			{
				title: "Settings UI Diff",
				cid: "c_s1",
				running: true,
				done: false,
				steps_count: 71,
				latest_thought: "Scanning workflow files",
			},
			{
				title: "Wallpaper Review",
				cid: "c_s2",
				running: true,
				done: false,
				steps_count: 41,
				latest_step: "Inspecting WallpaperPosition.js",
			},
			{ title: "Extra Agent", cid: "c_s3", running: false, done: true, steps_count: 5 },
		],
		turns_count: 2,
		latest_rid: "r_2",
	});
	assert.ok(remote);
	const merged = applyRemoteStatus({ ...createIdleUiState(), streamActive: true, startedAtMs: 1_000 }, remote, 16_000);
	assert.match(formatWorkingLine(merged, 16_000), /^2\/3 subagents running · 132 steps · Checking slider control/);
	assert.equal(formatFooterBadge(merged), "gw: tasks · 2/3 subagents · 132 steps");

	const widgetLines = formatStatusWidgetLines(merged, 90, 16_000);
	assert.ok(widgetLines);
	assert.match(widgetLines[0], /^Gemini Web · Running subagents · 2\/3 subagents · 132 steps · 15s$/);
	assert.equal(widgetLines[1], "  › Checking slider control");
	// Running subagents sorted first, capped at 3 visible + overflow count
	assert.match(widgetLines[2], /^ {2}● Settings UI Diff \(71 steps\) — Scanning workflow files/);
	assert.match(widgetLines[3], /^ {2}● Wallpaper Review \(41 steps\) — Inspecting WallpaperPosition\.js/);
	assert.match(widgetLines[4], /^ {2}✓ Done Subagent \(20 steps\)/);
	assert.equal(widgetLines[5], "  +1 more subagents");

	// Starting subagent (steps_count=0, running=true) renders "(starting)"
	const startingRemote = normalizeLiveStatus({
		cid: "c_start",
		running: true,
		phase: "subagents",
		subagents_running: 1,
		subagents_total: 1,
		subagents: [{ title: "Wave 2 Implementer", cid: "c_sa_new", running: true, done: false, steps_count: 0 }],
	});
	assert.ok(startingRemote);
	const startingLines = formatStatusWidgetLines(
		applyRemoteStatus(createIdleUiState(), startingRemote, 2_000),
		90,
		2_000,
	);
	assert.ok(startingLines?.some((line) => line.includes("● Wave 2 Implementer (starting)")));

	// 2. stream.ts parses : stream-open, : status, : keep-alive comments without breaking bad JSON
	const seenComments = [];
	await withHttpServer(
		(_req, res) => {
			res.writeHead(200, { "Content-Type": "text/event-stream" });
			res.write(': stream-open {"req_id":"req-1","account":1}\n\n');
			res.write(": status {malformed-json\n\n");
			res.write(
				'data: {"choices":[{"index":0,"delta":{"reasoning_content":"Thinking step\\n"},"finish_reason":null}]}\n\n: status {"cid":"c_123","phase":"thinking","request_id":"req-1"}\n\n',
			);
			res.write(': keep-alive {"phase":"streaming","cid":"c_123"}\n\n');
			res.write('data: {"choices":[{"index":0,"delta":{"content":"Plan ready"},"finish_reason":"stop"}]}\n\n');
			res.end("data: [DONE]\n\n");
		},
		async (baseUrl) => {
			const rec = makeRecorderSink();
			await streamGeminiWebTasks(
				{
					baseUrl,
					modelId: "carbon:tasks",
					sessionId: "gw-comments",
					nextAnchor: "gw-comments/1|fp",
					messages: [{ role: "user", content: "hi" }],
					onStatusComment: (c) => seenComments.push(c),
				},
				rec.sink,
			);
			assert.equal(rec.result().finishReason, "stop");
			assert.equal(rec.result().text, "Plan ready");
			assert.deepEqual(seenComments, [
				{ kind: "stream-open", requestId: "req-1", account: 1 },
				{ kind: "status", cid: "c_123", phase: "thinking", requestId: "req-1" },
				{ kind: "keep-alive", cid: "c_123", phase: "streaming" },
			]);

			// 3. adapter.ts fires lifecycle hooks
			const hookTrace = [];
			const adapter = createTasksStreamHandler({
				getConfig: () => ({ ...DEFAULT_CONFIG, serverUrl: baseUrl }),
				getFingerprint: () => "fp-hook",
				onTurnStart: (info) => hookTrace.push(`start:${info.sessionId}`),
				onStatusComment: (c) => hookTrace.push(`comment:${c.kind}:${c.cid ?? ""}`),
				onThinkingDelta: (d) => hookTrace.push(`think:${d.trim()}`),
				onTextDelta: (d) => hookTrace.push(`text:${d}`),
				onTurnEnd: (info) => hookTrace.push(`end:${info.outcome}`),
			});
			for await (const _ev of adapter(
				{ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER },
				{ messages: [{ role: "user", content: "hi" }] },
			)) {
				// drain
			}
			assert.equal(hookTrace[0].startsWith("start:"), true);
			assert.ok(hookTrace.includes("comment:status:c_123"));
			assert.ok(hookTrace.includes("think:Thinking step"));
			assert.ok(hookTrace.includes("text:Plan ready"));
			assert.equal(hookTrace.at(-1), "end:done");
		},
	);
});

test("geminiWebExtension tracks live status across post-stream subagents, mux:parked, errors, and /gemini-web-status", async () => {
	const dir = mkdtempSync(join(tmpdir(), "gw-live-ext-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	const prevOffline = process.env.PI_OFFLINE;
	try {
		process.env.PI_CODING_AGENT_DIR = dir;
		process.env.PI_OFFLINE = "1";

		let statusStep = 0;
		let statusHits = 0;
		let failStatus = false;

		await withHttpServer(
			(req, res) => {
				if (req.url?.startsWith("/v1/chat/completions")) {
					res.writeHead(200, { "Content-Type": "text/event-stream" });
					res.write(': stream-open {"req_id":"req-9"}\n\n');
					res.write(
						'data: {"choices":[{"index":0,"delta":{"reasoning_content":"Launching subagents\\n"},"finish_reason":null}]}\n\n: status {"cid":"c_run","phase":"thinking","request_id":"req-9"}\n\n',
					);
					res.write(
						'data: {"choices":[{"index":0,"delta":{"content":"Plan posted."},"finish_reason":"stop"}]}\n\n',
					);
					res.end("data: [DONE]\n\n");
					return;
				}
				if (req.url?.startsWith("/v1/chats/status")) {
					statusHits += 1;
					if (failStatus) {
						res.writeHead(503, { "Content-Type": "application/json" });
						res.end(JSON.stringify({ detail: "bridge offline" }));
						return;
					}
					statusStep += 1;
					res.writeHead(200, { "Content-Type": "application/json" });
					if (statusStep <= 2) {
						res.end(
							JSON.stringify({
								cid: "c_run",
								running: true,
								phase: "subagents",
								headline: "Auditing wallpaper PR",
								latest_step: "Checking QML diff",
								steps_count: 10 + statusStep,
								subagents_running: 1,
								subagents_total: 2,
								subagents: [
									{ title: "UI Diff", cid: "c_sa1", running: true, done: false, steps_count: 8 + statusStep },
									{ title: "Drift Trace", cid: "c_sa2", running: false, done: true, steps_count: 2 },
								],
								turns_count: 1,
								latest_rid: "r_1",
							}),
						);
					} else {
						res.end(
							JSON.stringify({
								cid: "c_run",
								running: false,
								phase: "idle",
								headline: "Audit complete",
								steps_count: 15,
								subagents_running: 0,
								subagents_total: 2,
								turns_count: 2,
								latest_rid: "r_2",
							}),
						);
					}
					return;
				}
				res.writeHead(404);
				res.end();
			},
			async (baseUrl) => {
				writeConfig(dir, { ...DEFAULT_CONFIG, serverUrl: baseUrl });

				let providerDef = null;
				const handlers = new Map();
				const commands = new Map();
				const busListeners = new Map();
				const emittedBus = [];

				const pi = {
					registerProvider(def) {
						providerDef = def;
					},
					on(ev, fn) {
						if (!handlers.has(ev)) handlers.set(ev, []);
						handlers.get(ev).push(fn);
					},
					registerCommand(name, def) {
						commands.set(name, def);
					},
					events: {
						on(ev, fn) {
							if (!busListeners.has(ev)) busListeners.set(ev, new Set());
							busListeners.get(ev).add(fn);
							return () => busListeners.get(ev)?.delete(fn);
						},
						emit(ev, data) {
							emittedBus.push({ ev, data });
							for (const fn of busListeners.get(ev) ?? []) fn(data);
						},
					},
				};

				const widgetCalls = [];
				const workingCalls = [];
				const notifyCalls = [];
				const statusCalls = [];

				const ctx = {
					hasUI: true,
					model: { provider: PROVIDER, id: "carbon:tasks" },
					sessionManager: { getBranch: () => [] },
					ui: {
						setStatus(key, text) {
							statusCalls.push({ key, text });
						},
						setWorkingMessage(msg) {
							workingCalls.push(msg);
						},
						setWidget(key, lines, opts) {
							widgetCalls.push({ key, lines, opts });
						},
						notify(msg, type) {
							notifyCalls.push({ msg, type });
						},
					},
				};

				geminiWebExtension(pi, { pollIntervalMs: 35, firstPollDelayMs: 15 });
				assert.ok(providerDef);
				for (const fn of handlers.get("session_start") ?? []) await fn({}, ctx);

				const gwSlot = getFooterSlots("left").find((s) => s.id === "gemini-web:status");
				assert.ok(gwSlot);
				const idTheme = { fg: (_c, t) => t };
				assert.equal(gwSlot.render({ width: 80, snapshot: { provider: "antigravity" }, theme: idTheme }), "");
				assert.equal(gwSlot.render({ width: 80, snapshot: { provider: PROVIDER }, theme: idTheme }), "gw: tasks");

				// Stream turn -> initial subagent state persists post-stream -> settles on turn 2
				const evStream = providerDef.stream(
					{ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER },
					{ messages: [{ role: "user", content: "audit all" }] },
				);
				for await (const _ev of evStream) {
					// drain
				}

				for (let i = 0; i < 40; i++) {
					if (emittedBus.some((e) => e.ev === "gemini-web:busy" && e.data?.settled === true)) break;
					await new Promise((r) => setTimeout(r, 20));
				}

				assert.ok(workingCalls.some((m) => typeof m === "string" && m.includes("Thinking")));
				assert.equal(workingCalls.at(-1), undefined);
				assert.ok(widgetCalls.some((w) => Array.isArray(w.lines) && w.lines[0].includes("1/2 subagents")));
				assert.equal(widgetCalls.at(-1)?.lines, undefined);
				assert.ok(
					emittedBus.some((e) => e.ev === "gemini-web:busy" && e.data?.busy === true),
					"expected remote busy=true event",
				);
				assert.ok(
					emittedBus.some((e) => e.ev === "gemini-web:busy" && e.data?.busy === false && e.data?.settled === true),
					"expected remote settled event",
				);
				assert.ok(notifyCalls.some((n) => n.msg.includes("Gemini Web background task finished")));

				// /gemini-web-status attaches watch, mux:parked pauses polling, /gemini-web-status off stops
				statusStep = 0;
				const statusCmd = commands.get("gemini-web-status");
				assert.ok(statusCmd);
				await statusCmd.handler("https://gemini.google.com/u/1/app/run", ctx);
				assert.ok(notifyCalls.some((n) => n.msg.includes("1/2 subagents")));

				pi.events.emit("mux:parked", { parked: true });
				const hitsWhileParked = statusHits;
				await new Promise((r) => setTimeout(r, 90));
				assert.equal(statusHits, hitsWhileParked);

				await statusCmd.handler("off", ctx);
				assert.equal(widgetCalls.at(-1)?.lines, undefined);

				// Bounded error backoff stops cleanly on repeated 503s (unpark first so polling runs)
				pi.events.emit("mux:parked", { parked: false });
				statusStep = 0;
				await statusCmd.handler("c_run", ctx);
				const hitsBeforeBackoff = statusHits;
				failStatus = true;
				for (let i = 0; i < 80; i++) {
					if (widgetCalls.at(-1)?.lines === undefined) break;
					await new Promise((r) => setTimeout(r, 35));
				}
				assert.ok(
					statusHits >= hitsBeforeBackoff + 5,
					`expected backoff retries >= 5, got ${statusHits - hitsBeforeBackoff}`,
				);
				assert.equal(widgetCalls.at(-1)?.lines, undefined);

				for (const fn of handlers.get("session_shutdown") ?? []) await fn({}, ctx);
				assert.equal(
					getFooterSlots("left").some((s) => s.id === "gemini-web:status"),
					false,
				);
			},
		);
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		if (prevOffline === undefined) delete process.env.PI_OFFLINE;
		else process.env.PI_OFFLINE = prevOffline;
		rmSync(dir, { recursive: true, force: true });
	}
});

async function waitForCondition(predicate, timeoutMs = 2_000, stepMs = 15) {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		if (await predicate()) return true;
		await new Promise((resolve) => setTimeout(resolve, stepMs));
	}
	return Boolean(await predicate());
}

function createRecoveryTestHarness(serverUrl, extOpts = {}) {
	const dir = mkdtempSync(join(tmpdir(), "gw-recovery-ext-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	const prevOffline = process.env.PI_OFFLINE;
	process.env.PI_CODING_AGENT_DIR = dir;
	process.env.PI_OFFLINE = "1";
	writeConfig(dir, { ...DEFAULT_CONFIG, serverUrl });

	let providerDef = null;
	const handlers = new Map();
	const commands = new Map();
	const messageRenderers = new Map();
	const entryRenderers = new Map();
	const shortcuts = new Map();
	const busListeners = new Map();
	const emittedBus = [];

	let activeBranch = [];
	const sentMessages = [];
	const appendedEntries = [];
	const notifyCalls = [];
	const widgetCalls = [];
	const workingCalls = [];
	const statusCalls = [];

	const pi = {
		registerProvider(def) {
			providerDef = def;
		},
		on(ev, fn) {
			if (!handlers.has(ev)) handlers.set(ev, []);
			handlers.get(ev).push(fn);
		},
		registerCommand(name, def) {
			commands.set(name, def);
		},
		registerShortcut(key, def) {
			shortcuts.set(key, def);
		},
		registerMessageRenderer(customType, fn) {
			messageRenderers.set(customType, fn);
		},
		registerEntryRenderer(customType, fn) {
			entryRenderers.set(customType, fn);
		},
		appendEntry(customType, data) {
			const entry = { type: "custom", customType, data };
			appendedEntries.push(entry);
			activeBranch.push(entry);
		},
		sendMessage(msg, opts) {
			sentMessages.push({ msg, opts });
			activeBranch.push({
				type: "custom_message",
				customType: msg.customType,
				content: msg.content,
				display: msg.display,
				details: msg.details,
			});
		},
		events: {
			on(ev, fn) {
				if (!busListeners.has(ev)) busListeners.set(ev, new Set());
				busListeners.get(ev).add(fn);
				return () => busListeners.get(ev)?.delete(fn);
			},
			emit(ev, data) {
				emittedBus.push({ ev, data });
				for (const fn of busListeners.get(ev) ?? []) fn(data);
			},
		},
	};

	let getEntriesCalled = 0;
	const ctx = {
		hasUI: true,
		model: { provider: PROVIDER, id: "carbon:tasks", api: "gemini-web-tasks" },
		sessionManager: {
			getBranch: () => activeBranch,
			getEntries: () => {
				getEntriesCalled += 1;
				throw new Error("getEntries must not be called when getBranch is present");
			},
		},
		ui: {
			setStatus(key, text) {
				statusCalls.push({ key, text });
			},
			setWorkingMessage(msg) {
				workingCalls.push(msg);
			},
			setWidget(key, lines, opts) {
				widgetCalls.push({ key, lines, opts });
			},
			notify(msg, type) {
				notifyCalls.push({ msg, type });
			},
		},
	};

	geminiWebExtension(pi, {
		pollIntervalMs: 30,
		firstPollDelayMs: 15,
		parkedPollIntervalMs: 75,
		...extOpts,
	});

	const emitEvent = async (name, event = {}, customCtx = ctx) => {
		let lastResult;
		for (const fn of handlers.get(name) ?? []) {
			lastResult = await fn(event, customCtx);
		}
		return lastResult;
	};

	const cleanup = async () => {
		try {
			await emitEvent("session_shutdown", {}, ctx);
		} catch {}
		resetGeminiWebChatBridge();
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		if (prevOffline === undefined) delete process.env.PI_OFFLINE;
		else process.env.PI_OFFLINE = prevOffline;
		rmSync(dir, { recursive: true, force: true });
	};

	return {
		dir,
		pi,
		ctx,
		getProvider: () => providerDef,
		commands,
		shortcuts,
		messageRenderers,
		entryRenderers,
		emittedBus,
		sentMessages,
		appendedEntries,
		notifyCalls,
		widgetCalls,
		workingCalls,
		statusCalls,
		getBranch: () => activeBranch,
		setBranch: (next) => {
			activeBranch = next;
		},
		getEntriesCalled: () => getEntriesCalled,
		emitEvent,
		cleanup,
	};
}

test("stream detach header, X-Request-Id + SSE metadata capture, and strict request body keys", async () => {
	const capturedRequests = [];
	await withHttpServer(
		async (req, res) => {
			if (req.url === "/v1/chat/completions") {
				let rawBody = "";
				for await (const chunk of req) rawBody += chunk;
				capturedRequests.push({
					headers: req.headers,
					body: JSON.parse(rawBody),
				});
				res.writeHead(200, {
					"Content-Type": "text/event-stream",
					"X-Request-Id": "req-hdr-42",
					"X-Active-Cid": "c_hdr_42",
				});
				res.write(': stream-open {"req_id":"req-hdr-42","account":1}\n\n');
				res.write(': status {"cid":"c_hdr_42","phase":"streaming","request_id":"req-hdr-42"}\n\n');
				res.write('data: {"choices":[{"index":0,"delta":{"content":"Captured ok."},"finish_reason":"stop"}]}\n\n');
				res.end("data: [DONE]\n\n");
				return;
			}
			if (req.url?.startsWith("/v1/chats/status")) {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_hdr_42",
						running: false,
						phase: "idle",
						turns_count: 1,
						latest_rid: "r_hdr_1",
					}),
				);
				return;
			}
			if (req.url?.startsWith("/v1/chats/c_hdr_42")) {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_hdr_42",
						total_turns: 1,
						turns: [{ ordinal: 0, role: "assistant", text: "Captured ok.", rid: "r_hdr_1", rcid: "rc_hdr_1" }],
					}),
				);
				return;
			}
			res.writeHead(404);
			res.end();
		},
		async (baseUrl) => {
			// Caller override of X-Detach-On-Disconnect is honored when explicitly supplied
			const recOverride = makeRecorderSink();
			await streamGeminiWebTasks(
				{
					baseUrl,
					modelId: "carbon:tasks",
					sessionId: "gw-override",
					nextAnchor: "gw-override/1|fp",
					messages: [{ role: "user", content: "test override" }],
					headers: { "X-Detach-On-Disconnect": "0" },
				},
				recOverride.sink,
			);
			assert.equal(capturedRequests[0].headers["x-detach-on-disconnect"], "0");
			assert.deepEqual(Object.keys(capturedRequests[0].body).sort(), ["messages", "model", "session_id", "stream"]);

			const h = createRecoveryTestHarness(baseUrl);
			try {
				await h.emitEvent("session_start");
				const stream = h
					.getProvider()
					.stream(
						{ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER },
						{ messages: [{ role: "user", content: "run detach turn" }] },
					);
				let finalMsg = null;
				for await (const ev of stream) {
					if (ev.type === "done") finalMsg = ev.message;
				}
				assert.ok(finalMsg);
				h.getBranch().push({ type: "message", message: finalMsg });

				assert.equal(capturedRequests[1].headers["x-detach-on-disconnect"], "1");
				assert.deepEqual(Object.keys(capturedRequests[1].body).sort(), [
					"messages",
					"model",
					"session_id",
					"stream",
				]);

				const settled = await waitForCondition(() => {
					const runs = h.appendedEntries.filter((e) => e.customType === "gemini-web:run");
					return runs.some((e) => e.data.awaitingReconcile === false && e.data.lastReconciledRid === "r_hdr_1");
				});
				assert.equal(settled, true);
				const runAnchors = h.appendedEntries.filter((e) => e.customType === "gemini-web:run").map((e) => e.data);
				assert.ok(runAnchors.some((a) => a.requestId === "req-hdr-42" && a.cid === "c_hdr_42"));
				assert.equal(h.sentMessages.length, 0);
			} finally {
				await h.cleanup();
			}
		},
	);
});

test("saved reopen recovery on session_start, idempotent dedupe on repeat reopen, and no-identity zero-fetch", async () => {
	let httpHits = 0;
	await withHttpServer(
		(req, res) => {
			httpHits += 1;
			if (req.url?.startsWith("/v1/chats/status")) {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_saved",
						running: false,
						phase: "idle",
						turns_count: 2,
						latest_rid: "r_saved_2",
					}),
				);
				return;
			}
			if (req.url?.startsWith("/v1/chats/c_saved")) {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_saved",
						total_turns: 2,
						turns: [
							{ ordinal: 0, role: "assistant", text: "Turn 1 local reply.", rid: "r_saved_1", rcid: "rc_1" },
							{
								ordinal: 1,
								role: "assistant",
								text: "Turn 2 completed while Pi was closed.",
								rid: "r_saved_2",
								rcid: "rc_2",
							},
						],
					}),
				);
				return;
			}
			res.writeHead(404);
			res.end();
		},
		async (baseUrl) => {
			const h = createRecoveryTestHarness(baseUrl);
			try {
				// 1. Empty branch -> zero network fetches on session_start
				await h.emitEvent("session_start");
				await new Promise((r) => setTimeout(r, 50));
				assert.equal(httpHits, 0);
				assert.equal(h.sentMessages.length, 0);

				// 2. Saved branch with Turn 1 local message + awaitingReconcile anchor -> recovers Turn 2 once
				h.setBranch([
					{ type: "message", message: { role: "user", content: "start task" } },
					{
						type: "message",
						message: {
							role: "assistant",
							provider: PROVIDER,
							stopReason: "stop",
							responseId: "gw-saved/1|fp-saved",
							content: [{ type: "text", text: "Turn 1 local reply." }],
						},
					},
					{ type: "message", message: { role: "user", content: "continue while closed" } },
					{
						type: "custom",
						customType: "gemini-web:run",
						data: {
							version: 1,
							sessionId: "gw-saved",
							turn: 2,
							configFingerprint: "fp-saved",
							cid: "c_saved",
							streamUnfinished: true,
							awaitingReconcile: true,
							lastReconciledRid: "r_saved_1",
							reconciledRids: ["r_saved_1"],
							updatedAt: 100,
						},
					},
				]);

				await h.emitEvent("session_start");
				const recovered = await waitForCondition(() => h.sentMessages.length === 1);
				assert.equal(recovered, true);
				assert.equal(h.sentMessages[0].msg.customType, "gemini-web:recovered");
				assert.equal(h.sentMessages[0].msg.content, "Turn 2 completed while Pi was closed.");
				assert.equal(h.sentMessages[0].opts?.triggerTurn, false);
				assert.equal(h.sentMessages[0].msg.details?.source, "chat");
				assert.equal(h.sentMessages[0].msg.details?.rid, "r_saved_2");
				assert.equal(h.sentMessages[0].msg.details?.anchor, "gw-saved/2|fp-saved");

				// 3. Second session_start on the reconciled branch must NOT duplicate the turn
				const anchorCountAfterFirst = h.appendedEntries.filter((e) => e.customType === "gemini-web:run").length;
				await h.emitEvent("session_start");
				await new Promise((r) => setTimeout(r, 80));
				assert.equal(h.sentMessages.length, 1);
				const anchorCountAfterSecond = h.appendedEntries.filter((e) => e.customType === "gemini-web:run").length;
				assert.equal(anchorCountAfterSecond, anchorCountAfterFirst);
				assert.equal(h.getEntriesCalled(), 0);
			} finally {
				await h.cleanup();
			}
		},
	);
});

test("post-stream settle recovery and parked slow-poll + unpark recovery without duplication", async () => {
	let phaseMode = "settle";
	let pollHits = 0;

	await withHttpServer(
		(req, res) => {
			if (req.url === "/v1/chat/completions") {
				res.writeHead(200, {
					"Content-Type": "text/event-stream",
					"X-Request-Id": phaseMode === "settle" ? "req-settle" : "req-parked",
				});
				const cid = phaseMode === "settle" ? "c_settle" : "c_parked";
				res.write(`: status {"cid":"${cid}","phase":"subagents"}\n\n`);
				res.write(
					'data: {"choices":[{"index":0,"delta":{"content":"Dispatched background wave."},"finish_reason":"stop"}]}\n\n',
				);
				res.end("data: [DONE]\n\n");
				return;
			}
			if (req.url?.startsWith("/v1/chats/status")) {
				pollHits += 1;
				const cid = req.url.includes("c_parked") ? "c_parked" : "c_settle";
				const stillRunning = pollHits < 3;
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid,
						running: stillRunning,
						phase: stillRunning ? "subagents" : "idle",
						headline: stillRunning ? "Running subagents" : "Wave merged",
						subagents_running: stillRunning ? 1 : 0,
						subagents_total: 1,
						turns_count: stillRunning ? 1 : 2,
						latest_rid: stillRunning ? "r_init" : "r_final",
					}),
				);
				return;
			}
			if (req.url?.startsWith("/v1/chats/c_settle") || req.url?.startsWith("/v1/chats/c_parked")) {
				const cid = req.url.includes("c_parked") ? "c_parked" : "c_settle";
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid,
						total_turns: 2,
						turns: [
							{ ordinal: 0, role: "assistant", text: "Dispatched background wave.", rid: "r_init" },
							{ ordinal: 1, role: "assistant", text: `Final synthesis for ${cid}.`, rid: "r_final" },
						],
					}),
				);
				return;
			}
			res.writeHead(404);
			res.end();
		},
		async (baseUrl) => {
			// Part A: Post-stream settle recovery
			const h1 = createRecoveryTestHarness(baseUrl, { pollIntervalMs: 25, firstPollDelayMs: 10 });
			try {
				await h1.emitEvent("session_start");
				let assistantMsg = null;
				for await (const ev of h1
					.getProvider()
					.stream(
						{ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER },
						{ messages: [{ role: "user", content: "launch wave" }] },
					)) {
					if (ev.type === "done") assistantMsg = ev.message;
				}
				h1.getBranch().push({ type: "message", message: assistantMsg });

				const done = await waitForCondition(() => h1.sentMessages.length === 1);
				assert.equal(done, true);
				assert.equal(h1.sentMessages[0].msg.content, "Final synthesis for c_settle.");
				assert.ok(h1.notifyCalls.some((n) => n.msg.includes("Gemini Web background task finished")));
			} finally {
				await h1.cleanup();
			}

			// Part B: Parked slow-poll continues at parkedPollIntervalMs and unpark does not duplicate
			phaseMode = "parked";
			pollHits = 0;
			const h2 = createRecoveryTestHarness(baseUrl, {
				pollIntervalMs: 20,
				parkedPollIntervalMs: 70,
				firstPollDelayMs: 10,
			});
			try {
				await h2.emitEvent("session_start");
				h2.pi.events.emit("mux:parked", { parked: true });

				let assistantMsg = null;
				for await (const ev of h2
					.getProvider()
					.stream(
						{ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER },
						{ messages: [{ role: "user", content: "launch parked wave" }] },
					)) {
					if (ev.type === "done") assistantMsg = ev.message;
				}
				h2.getBranch().push({ type: "message", message: assistantMsg });

				const settledWhileParked = await waitForCondition(() => h2.sentMessages.length === 1, 2_500);
				assert.equal(settledWhileParked, true);
				assert.equal(h2.sentMessages[0].msg.content, "Final synthesis for c_parked.");

				// Unparking after parked recovery must not inject a second copy
				h2.pi.events.emit("mux:parked", { parked: false });
				await new Promise((r) => setTimeout(r, 80));
				assert.equal(h2.sentMessages.length, 1);
			} finally {
				await h2.cleanup();
			}
		},
	);
});

test("temporary chat falls back to local request tracker and emits partial-tracker warning", async () => {
	await withHttpServer(
		(req, res) => {
			if (req.url?.startsWith("/v1/chats/status")) {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({ cid: "c_temp", running: false, phase: "idle", turns_count: 1, latest_rid: "r_t1" }),
				);
				return;
			}
			if (req.url?.startsWith("/v1/chats/c_temp")) {
				res.writeHead(404, { "Content-Type": "application/json" });
				res.end(JSON.stringify({ detail: "temporary chat transcript not persisted" }));
				return;
			}
			if (req.url?.startsWith("/v1/requests/resolve")) {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						request: {
							request_id: "req-temp-7",
							status: "done",
							cid: "c_temp",
							session_id: "gw-temp",
							temporary: true,
							rid: "r_t1",
						},
					}),
				);
				return;
			}
			if (req.url?.startsWith("/v1/requests/req-temp-7")) {
				assert.ok(req.url.includes("include_output=true"));
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						request: {
							request_id: "req-temp-7",
							status: "done",
							cid: "c_temp",
							session_id: "gw-temp",
							temporary: true,
							rid: "r_t1",
							text: "Recovered from local tracker for temporary chat.",
						},
					}),
				);
				return;
			}
			res.writeHead(404);
			res.end();
		},
		async (baseUrl) => {
			const h = createRecoveryTestHarness(baseUrl);
			try {
				h.setBranch([
					{ type: "message", message: { role: "user", content: "incognito task" } },
					{
						type: "custom",
						customType: "gemini-web:run",
						data: {
							version: 1,
							sessionId: "gw-temp",
							turn: 1,
							configFingerprint: "fp-temp",
							cid: "c_temp",
							temporary: true,
							streamUnfinished: true,
							awaitingReconcile: true,
							updatedAt: 50,
						},
					},
				]);

				await h.emitEvent("session_start");
				const ok = await waitForCondition(
					() =>
						h.sentMessages.length === 1 &&
						h.appendedEntries.some((e) => e.customType === "gemini-web:recovery-warning"),
				);
				assert.equal(ok, true);
				assert.equal(h.sentMessages[0].msg.content, "Recovered from local tracker for temporary chat.");
				assert.equal(h.sentMessages[0].msg.details?.source, "tracker");

				const warnEntry = h.appendedEntries.find((e) => e.customType === "gemini-web:recovery-warning");
				assert.equal(warnEntry.data.reason, "partial-tracker");
				assert.ok(h.notifyCalls.some((n) => n.type === "warning" && n.msg.includes("local request tracker")));
			} finally {
				await h.cleanup();
			}
		},
	);
});

test("unrecoverable run dedupes warnings, /gemini-web-status forces warning, isolates foreign cid, and guards hasUI=false", async () => {
	await withHttpServer(
		(req, res) => {
			if (req.url?.startsWith("/v1/chats/status")) {
				const isForeign = req.url.includes("c_foreign");
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: isForeign ? "c_foreign" : "c_lost",
						running: false,
						phase: "idle",
						turns_count: 2,
						latest_rid: isForeign ? "r_foreign_1" : "r_lost_2",
					}),
				);
				return;
			}
			if (req.url?.startsWith("/v1/chats/c_foreign")) {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_foreign",
						total_turns: 1,
						turns: [{ ordinal: 0, role: "assistant", text: "Foreign chat secret output", rid: "r_foreign_1" }],
					}),
				);
				return;
			}
			res.writeHead(404, { "Content-Type": "application/json" });
			res.end(JSON.stringify({ detail: "not found" }));
		},
		async (baseUrl) => {
			const h = createRecoveryTestHarness(baseUrl);
			try {
				h.setBranch([
					{ type: "message", message: { role: "user", content: "lost run" } },
					{
						type: "custom",
						customType: "gemini-web:run",
						data: {
							version: 1,
							sessionId: "gw-lost",
							turn: 1,
							configFingerprint: "fp-lost",
							cid: "c_lost",
							streamUnfinished: true,
							awaitingReconcile: true,
							updatedAt: 50,
						},
					},
				]);

				await h.emitEvent("session_start");
				const firstWarned = await waitForCondition(
					() => h.appendedEntries.filter((e) => e.customType === "gemini-web:recovery-warning").length === 1,
				);
				assert.equal(firstWarned, true);

				// Automatic repeat reopen is deduped by warnedKeys
				await h.emitEvent("session_start");
				await new Promise((r) => setTimeout(r, 70));
				assert.equal(h.appendedEntries.filter((e) => e.customType === "gemini-web:recovery-warning").length, 1);

				// Manual /gemini-web-status forces warning re-emission
				const statusCmd = h.commands.get("gemini-web-status");
				assert.ok(statusCmd);
				await statusCmd.handler("", h.ctx);
				assert.equal(h.appendedEntries.filter((e) => e.customType === "gemini-web:recovery-warning").length, 2);

				// Foreign /gemini-web-status <cid> must NOT overwrite activeAnchor.cid or inject foreign chat turns
				await statusCmd.handler("c_foreign", h.ctx);
				await new Promise((r) => setTimeout(r, 50));
				assert.equal(h.sentMessages.length, 0);
				const latestRunAnchor = h.appendedEntries.filter((e) => e.customType === "gemini-web:run").at(-1)?.data;
				assert.equal(latestRunAnchor?.cid, "c_lost");

				// Headless ctx (hasUI: false) must never invoke ctx.ui.notify
				const headlessCtx = {
					...h.ctx,
					hasUI: false,
					ui: {
						notify() {
							throw new Error("notify called when hasUI is false");
						},
					},
				};
				await statusCmd.handler("c_foreign", headlessCtx);
				await statusCmd.handler("", headlessCtx);
			} finally {
				await h.cleanup();
			}
		},
	);
});

test("server-unreachable emits honest could-not-verify warning without claiming finished or tight-looping", async () => {
	const deadUrl = await getUnusedPortUrl();
	const h = createRecoveryTestHarness(deadUrl, { pollIntervalMs: 25 });
	try {
		h.setBranch([
			{ type: "message", message: { role: "user", content: "offline check" } },
			{
				type: "custom",
				customType: "gemini-web:run",
				data: {
					version: 1,
					sessionId: "gw-offline",
					turn: 1,
					configFingerprint: "fp-off",
					cid: "c_offline",
					streamUnfinished: true,
					awaitingReconcile: true,
					updatedAt: 10,
				},
			},
		]);

		await h.emitEvent("session_start");
		const warned = await waitForCondition(
			() => h.appendedEntries.filter((e) => e.customType === "gemini-web:recovery-warning").length === 1,
		);
		assert.equal(warned, true);

		const warnEntry = h.appendedEntries.find((e) => e.customType === "gemini-web:recovery-warning");
		assert.equal(warnEntry.data.reason, "server-unreachable");
		assert.match(warnEntry.data.message, /could not verify/i);
		assert.equal(/\bfinished\b/i.test(warnEntry.data.message), false);

		// Confirm no tight retry loop emits extra warnings or entries
		const entriesSnapshot = h.appendedEntries.length;
		await new Promise((r) => setTimeout(r, 100));
		assert.equal(h.appendedEntries.length, entriesSnapshot);
	} finally {
		await h.cleanup();
	}
});

test("mid-stream stopReason=error prefix slicing, turn=2 stale-transcript tracker fallthrough, and user-abort non-resurrection", async () => {
	let mode = "midstream-drop";

	await withHttpServer(
		(req, res) => {
			if (req.url === "/v1/chat/completions") {
				if (mode === "midstream-drop") {
					res.writeHead(200, {
						"Content-Type": "text/event-stream",
						"X-Request-Id": "req-drop-1",
						"X-Active-Cid": "c_drop_1",
					});
					res.write('data: {"choices":[{"index":0,"delta":{"content":"Alpha beta "},"finish_reason":null}]}\n\n');
					res.write(': error {"error":"upstream socket reset"}\n\n');
					res.end();
					return;
				}
				if (mode === "turn2-drop") {
					res.writeHead(200, {
						"Content-Type": "text/event-stream",
						"X-Request-Id": "req-turn2",
						"X-Active-Cid": "c_turn2",
					});
					res.write(
						'data: {"choices":[{"index":0,"delta":{"content":"Turn2 prefix "},"finish_reason":null}]}\n\n',
					);
					res.write(': error {"error":"proxy dropped mid-turn2"}\n\n');
					res.end();
					return;
				}
				if (mode === "user-abort") {
					res.writeHead(200, {
						"Content-Type": "text/event-stream",
						"X-Request-Id": "req-abort",
						"X-Active-Cid": "c_abort",
					});
					res.write(
						'data: {"choices":[{"index":0,"delta":{"content":"Partial before Ctrl-C"},"finish_reason":null}]}\n\n',
					);
					// Keep stream open until caller aborts signal
					req.on("close", () => {
						try {
							res.end();
						} catch {}
					});
					return;
				}
			}

			if (req.url?.startsWith("/v1/chats/status")) {
				const cid = req.url.includes("c_turn2") ? "c_turn2" : req.url.includes("c_abort") ? "c_abort" : "c_drop_1";
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid,
						running: false,
						phase: "idle",
						turns_count: cid === "c_turn2" ? 1 : 1,
						latest_rid: cid === "c_turn2" ? "r_t1" : "r_drop_1",
					}),
				);
				return;
			}

			if (req.url?.startsWith("/v1/chats/c_drop_1")) {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_drop_1",
						total_turns: 1,
						turns: [{ ordinal: 0, role: "assistant", text: "Alpha beta gamma delta.", rid: "r_drop_1" }],
					}),
				);
				return;
			}

			if (req.url?.startsWith("/v1/chats/c_turn2")) {
				// Stale chat transcript: still only shows Turn 1 (r_t1), while Turn 2 finished in local request tracker!
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_turn2",
						total_turns: 1,
						turns: [{ ordinal: 0, role: "assistant", text: "Turn 1 already reconciled.", rid: "r_t1" }],
					}),
				);
				return;
			}

			if (req.url?.startsWith("/v1/requests/req-turn2")) {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						request: {
							request_id: "req-turn2",
							status: "done",
							cid: "c_turn2",
							session_id: "gw-t2",
							rid: "r_t2",
							text: "Turn2 prefix and tracker suffix!",
						},
					}),
				);
				return;
			}

			if (req.url?.startsWith("/v1/chats/c_abort")) {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_abort",
						total_turns: 1,
						turns: [{ ordinal: 0, role: "assistant", text: "Detached completion after abort", rid: "r_ab_1" }],
					}),
				);
				return;
			}

			res.writeHead(404);
			res.end();
		},
		async (baseUrl) => {
			// 1. Mid-stream stopReason="error" slices prefix ("Alpha beta ") and injects only "gamma delta."
			const h1 = createRecoveryTestHarness(baseUrl, { pollIntervalMs: 20, firstPollDelayMs: 10 });
			try {
				await h1.emitEvent("session_start");
				h1.getBranch().push({ type: "message", message: { role: "user", content: "say alphabet" } });
				let errMsg = null;
				for await (const ev of h1
					.getProvider()
					.stream(
						{ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER },
						{ messages: [{ role: "user", content: "say alphabet" }] },
					)) {
					if (ev.type === "error") errMsg = ev.error;
				}
				assert.equal(errMsg?.stopReason, "error");
				h1.getBranch().push({ type: "message", message: errMsg });

				const sliced = await waitForCondition(() => h1.sentMessages.length === 1);
				assert.equal(sliced, true);
				assert.equal(h1.sentMessages[0].msg.content, "gamma delta.");
			} finally {
				await h1.cleanup();
			}

			// 2. Turn 2 streamUnfinished=true with stale Turn-1 transcript falls through to tracker and slices prefix
			mode = "turn2-drop";
			const h2 = createRecoveryTestHarness(baseUrl, { pollIntervalMs: 20, firstPollDelayMs: 10 });
			try {
				const fp = configFingerprint(readConfig(h2.dir), 0);
				h2.setBranch([
					{ type: "message", message: { role: "user", content: "turn 1" } },
					{
						type: "message",
						message: {
							role: "assistant",
							provider: PROVIDER,
							stopReason: "stop",
							responseId: `gw-t2/1|${fp}`,
							content: [{ type: "text", text: "Turn 1 already reconciled." }],
						},
					},
					{
						type: "custom",
						customType: "gemini-web:run",
						data: {
							version: 1,
							sessionId: "gw-t2",
							turn: 1,
							configFingerprint: fp,
							cid: "c_turn2",
							streamUnfinished: false,
							awaitingReconcile: false,
							lastReconciledRid: "r_t1",
							reconciledRids: ["r_t1"],
							updatedAt: 10,
						},
					},
				]);
				await h2.emitEvent("session_start");
				await new Promise((r) => setTimeout(r, 40));
				assert.equal(h2.sentMessages.length, 0);

				h2.getBranch().push({ type: "message", message: { role: "user", content: "turn 2" } });
				let errMsg2 = null;
				for await (const ev of h2.getProvider().stream(
					{ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER },
					{
						messages: [
							{ role: "user", content: "turn 1" },
							{
								role: "assistant",
								provider: PROVIDER,
								stopReason: "stop",
								responseId: `gw-t2/1|${fp}`,
								content: [{ type: "text", text: "Turn 1 already reconciled." }],
							},
							{ role: "user", content: "turn 2" },
						],
					},
				)) {
					if (ev.type === "error") errMsg2 = ev.error;
				}
				assert.equal(errMsg2?.stopReason, "error");
				h2.getBranch().push({ type: "message", message: errMsg2 });

				const recoveredT2 = await waitForCondition(() => h2.sentMessages.length === 1);
				assert.equal(recoveredT2, true);
				assert.equal(h2.sentMessages[0].msg.content, "and tracker suffix!");
				assert.equal(h2.sentMessages[0].msg.details?.source, "tracker");
			} finally {
				await h2.cleanup();
			}

			// 3. User-aborted turn marks aborted=true and does NOT resurrect on automatic session_start / unpark
			mode = "user-abort";
			const h3 = createRecoveryTestHarness(baseUrl, { pollIntervalMs: 20, firstPollDelayMs: 10 });
			try {
				await h3.emitEvent("session_start");
				const ac = new AbortController();
				const stream3 = h3
					.getProvider()
					.stream(
						{ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER },
						{ messages: [{ role: "user", content: "abort me" }] },
						{ signal: ac.signal },
					);
				let abortedMsg = null;
				for await (const ev of stream3) {
					if (ev.type === "text_delta") {
						ac.abort();
					}
					if (ev.type === "error") {
						abortedMsg = ev.error;
					}
				}
				assert.equal(abortedMsg?.stopReason, "aborted");
				h3.getBranch().push({ type: "message", message: abortedMsg });

				const lastRun = h3.appendedEntries.filter((e) => e.customType === "gemini-web:run").at(-1)?.data;
				assert.equal(lastRun?.aborted, true);
				assert.equal(lastRun?.awaitingReconcile, false);

				await h3.emitEvent("session_start");
				h3.pi.events.emit("mux:parked", { parked: true });
				h3.pi.events.emit("mux:parked", { parked: false });
				await new Promise((r) => setTimeout(r, 80));
				assert.equal(h3.sentMessages.length, 0);
			} finally {
				await h3.cleanup();
			}
		},
	);
});

test("branch isolation on session_tree, context projection + sessionId reuse, and TUI renderers", async () => {
	let statusQueries = [];
	await withHttpServer(
		(req, res) => {
			if (req.url?.startsWith("/v1/chats/status")) {
				statusQueries.push(req.url);
				const isBranchA = req.url.includes("c_branch_a");
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: isBranchA ? "c_branch_a" : "c_branch_b",
						running: false,
						phase: "idle",
						turns_count: 1,
						latest_rid: isBranchA ? "r_a1" : "r_b1",
					}),
				);
				return;
			}
			if (req.url?.startsWith("/v1/chats/c_branch_a")) {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_branch_a",
						total_turns: 1,
						turns: [{ ordinal: 0, role: "assistant", text: "Branch A recovered output.", rid: "r_a1" }],
					}),
				);
				return;
			}
			res.writeHead(404);
			res.end();
		},
		async (baseUrl) => {
			const h = createRecoveryTestHarness(baseUrl);
			try {
				// 1. Switching to an empty forked branch via session_tree must NOT read getEntries() or leak sibling branch
				h.setBranch([]);
				await h.emitEvent("session_tree");
				await new Promise((r) => setTimeout(r, 50));
				assert.equal(h.getEntriesCalled(), 0);
				assert.equal(statusQueries.length, 0);

				// Switching to Branch A reconciles only Branch A
				const branchA = [
					{ type: "message", message: { role: "user", content: "branch A prompt" } },
					{
						type: "custom",
						customType: "gemini-web:run",
						data: {
							version: 1,
							sessionId: "gw-branch-a",
							turn: 1,
							configFingerprint: "fp-a",
							cid: "c_branch_a",
							streamUnfinished: true,
							awaitingReconcile: true,
							updatedAt: 25,
						},
					},
				];
				h.setBranch(branchA);
				await h.emitEvent("session_tree");
				const gotA = await waitForCondition(() => h.sentMessages.length === 1);
				assert.equal(gotA, true);
				assert.equal(h.sentMessages[0].msg.content, "Branch A recovered output.");
				assert.equal(h.getEntriesCalled(), 0);

				// Switching back to empty sibling branch stops Branch A state and makes zero fetches
				statusQueries = [];
				h.setBranch([]);
				await h.emitEvent("session_tree");
				await new Promise((r) => setTimeout(r, 50));
				assert.equal(statusQueries.length, 0);
				assert.equal(h.sentMessages.length, 1);

				// 2. pi.on("context") projects gemini-web:recovered into AssistantMessage and preserves planTasksTurn sessionId reuse
				const inputMessages = [
					{ role: "user", content: "first prompt" },
					{
						role: "custom",
						customType: "gemini-web:recovered",
						content: "Recovered Turn 1 answer.",
						details: {
							cid: "c_proj",
							sessionId: "gw-proj",
							anchor: "gw-proj/1|fp-proj",
							source: "chat",
							rid: "r_proj_1",
						},
					},
					{ role: "user", content: "follow-up prompt" },
				];

				// Direct planTasksTurn (before projection) reuses gw-proj and maps custom message to assistant role
				const directPlan = planTasksTurn({
					messages: inputMessages,
					configFingerprint: "fp-proj",
				});
				assert.equal(directPlan.reused, true);
				assert.equal(directPlan.sessionId, "gw-proj");
				assert.equal(directPlan.nextAnchor, "gw-proj/2|fp-proj");
				assert.deepEqual(directPlan.requestMessages, [
					{ role: "user", content: "first prompt" },
					{ role: "assistant", content: "Recovered Turn 1 answer." },
					{ role: "user", content: "follow-up prompt" },
				]);

				// Projected via pi.on("context") -> AssistantMessage with responseId -> planTasksTurn still reuses gw-proj
				const contextRes = await h.emitEvent("context", { messages: inputMessages });
				assert.ok(contextRes?.messages);
				assert.equal(contextRes.messages[1].role, "assistant");
				assert.equal(contextRes.messages[1].provider, PROVIDER);
				assert.equal(contextRes.messages[1].stopReason, "stop");
				assert.equal(contextRes.messages[1].responseId, "gw-proj/1|fp-proj");

				const projectedPlan = planTasksTurn({
					messages: contextRes.messages,
					configFingerprint: "fp-proj",
				});
				assert.equal(projectedPlan.reused, true);
				assert.equal(projectedPlan.sessionId, "gw-proj");
				assert.equal(projectedPlan.nextAnchor, "gw-proj/2|fp-proj");

				// 3. TUI renderers for gemini-web:recovered and gemini-web:recovery-warning render non-empty output cleanly
				const mockTheme = {
					fg: (_color, text) => text,
					bg: (_color, text) => text,
					bold: (text) => text,
				};
				const msgRenderer = h.messageRenderers.get("gemini-web:recovered");
				const entryRenderer = h.entryRenderers.get("gemini-web:recovery-warning");
				assert.equal(typeof msgRenderer, "function");
				assert.equal(typeof entryRenderer, "function");

				const renderedChatTurn = msgRenderer(
					{
						customType: "gemini-web:recovered",
						content: "Recovered body line",
						details: { cid: "c_tui", source: "chat" },
					},
					{ expanded: true },
					mockTheme,
				).render(80);
				assert.ok(renderedChatTurn.some((line) => line.includes("Gemini Web recovered turn")));
				assert.ok(renderedChatTurn.some((line) => line.includes("Recovered body line")));

				const renderedTrackerTurn = msgRenderer(
					{
						customType: "gemini-web:recovered",
						content: "Partial tracker line",
						details: { cid: "c_tui", source: "tracker" },
					},
					{ expanded: true },
					mockTheme,
				).render(80);
				assert.ok(renderedTrackerTurn.some((line) => line.includes("local tracker")));

				const renderedWarning = entryRenderer(
					{
						type: "custom",
						customType: "gemini-web:recovery-warning",
						data: {
							reason: "server-unreachable",
							cid: "c_tui",
							message: "Gemini Web server could not verify c_tui.",
						},
					},
					{ expanded: true },
					mockTheme,
				).render(80);
				assert.ok(renderedWarning.some((line) => line.includes("Gemini Web recovery warning")));
				assert.ok(renderedWarning.some((line) => line.includes("could not verify")));
			} finally {
				await h.cleanup();
			}
		},
	);
});

test("Audit Fix 1: canReuseSessionTail skips error and aborted assistant turns and reuses Turn-1 fallbackAnchor", () => {
	const fp = "fp-retry";
	const anchor = formatAnchor("pi-gw-retry-1", 1, fp);

	// After Turn 1 succeeded, Turn 2 failed with unstamped stopReason: "error" (and an aborted attempt)
	const plan = planTasksTurn({
		messages: [
			{ role: "user", content: "turn 1" },
			{ role: "assistant", provider: PROVIDER, responseId: anchor, stopReason: "stop", content: "ok 1" },
			{ role: "user", content: "turn 2" },
			{ role: "assistant", provider: PROVIDER, stopReason: "error", content: "partial" },
			{ role: "user", content: "turn 2 retry" },
			{ role: "assistant", provider: PROVIDER, stopReason: "aborted", content: "cut" },
			{ role: "user", content: "turn 2 final retry" },
		],
		configFingerprint: fp,
		mintId: () => "should-not-mint",
	});
	assert.equal(plan.reused, true);
	assert.equal(plan.sessionId, "pi-gw-retry-1");
	assert.equal(plan.nextAnchor, formatAnchor("pi-gw-retry-1", 2, fp));

	// Turn 1 failed mid-stream after persisting a gemini-web:run anchor with remote cid/sessionId
	const retryTurn1 = planTasksTurn({
		messages: [
			{ role: "user", content: "initial prompt" },
			{ role: "assistant", provider: PROVIDER, stopReason: "error", content: "half output" },
			{ role: "user", content: "retry prompt" },
		],
		configFingerprint: fp,
		fallbackAnchor: {
			sessionId: "pi-gw-turn1-abc",
			turn: 1,
			configFingerprint: fp,
			cid: "c_turn1",
		},
		mintId: () => "fresh-wrong-id",
	});
	assert.equal(retryTurn1.reused, true);
	assert.equal(retryTurn1.sessionId, "pi-gw-turn1-abc");
	assert.equal(retryTurn1.nextAnchor, formatAnchor("pi-gw-turn1-abc", 1, fp));
});

test("Thin Display Mode 1B: gemini-web models report contextWindow 0", () => {
	assert.ok(FALLBACK_TASKS_MODELS.length > 0);
	for (const model of FALLBACK_TASKS_MODELS) {
		assert.equal(model.contextWindow, 0);
	}
	const parsed = parseTasksModelsResponse({ data: [{ id: "carbon:tasks", display_name: "Carbon" }] });
	assert.equal(parsed[0].contextWindow, 0);
});

test("Dedicated Session Lock 2A: blocks crossing provider on non-empty branch but allows empty branch and same-provider switch", async () => {
	const h = createRecoveryTestHarness("http://127.0.0.1:8787");
	try {
		const geminiCarbon = { provider: PROVIDER, id: "carbon:tasks", name: "Carbon (Tasks)" };
		const geminiNeon = { provider: PROVIDER, id: "neon:tasks", name: "Neon (Tasks)" };
		const normalModel = { provider: "antigravity", id: "claude-opus", name: "Claude Opus" };

		const setModelCalls = [];
		h.pi.setModel = async (m) => {
			setModelCalls.push(m);
		};

		// Empty branch: crossing allowed freely
		h.setBranch([]);
		h.ctx.model = geminiCarbon;
		await h.emitEvent("model_select", { source: "set", previousModel: normalModel, model: geminiCarbon });
		assert.equal(setModelCalls.length, 0);

		// Non-empty branch: crossing from gemini-web to normal reverts
		h.setBranch([{ type: "message", message: { role: "user", content: "hello" } }]);
		h.ctx.model = normalModel;
		await h.emitEvent("model_select", { source: "set", previousModel: geminiCarbon, model: normalModel });
		assert.equal(setModelCalls.length, 1);
		assert.equal(setModelCalls[0], geminiCarbon);
		assert.match(h.notifyCalls.at(-1)?.msg ?? "", /dedicated display chats/i);

		// Non-empty branch: switching between gemini-web models allowed
		h.ctx.model = geminiNeon;
		await h.emitEvent("model_select", { source: "set", previousModel: geminiCarbon, model: geminiNeon });
		assert.equal(setModelCalls.length, 1);

		// Non-empty branch: restore event allowed
		h.ctx.model = normalModel;
		await h.emitEvent("model_select", { source: "restore", previousModel: geminiCarbon, model: normalModel });
		assert.equal(setModelCalls.length, 1);

		// Non-empty branch: suppressed warning when setModel returns false
		const notifyCountBeforeFail = h.notifyCalls.length;
		h.pi.setModel = async (m) => {
			setModelCalls.push(m);
			return false;
		};
		h.ctx.model = normalModel;
		await h.emitEvent("model_select", { source: "set", previousModel: geminiCarbon, model: normalModel });
		assert.equal(setModelCalls.length, 2);
		assert.equal(h.notifyCalls.length, notifyCountBeforeFail);
	} finally {
		await h.cleanup();
	}
});

test("/gw commands: status, chats, open, and save", async () => {
	await withHttpServer(
		(req, res) => {
			const url = new URL(req.url ?? "/", "http://127.0.0.1");
			if (url.pathname === "/v1/chats") {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						chats: [
							{ cid: "c_abc123", title: "Alpha research" },
							{ cid: "c_def456", title: "Beta review" },
						],
					}),
				);
				return;
			}
			if (url.pathname === "/v1/chats/status") {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(JSON.stringify({ cid: "c_abc123", running: false, turns_count: 1, latest_rid: "r_1" }));
				return;
			}
			res.writeHead(404);
			res.end("not found");
		},
		async (baseUrl) => {
			const h = createRecoveryTestHarness(baseUrl);
			const saveDir = mkdtempSync(join(tmpdir(), "gw-save-"));
			try {
				const gwCmd = h.commands.get("gw");
				assert.equal(typeof gwCmd?.handler, "function");

				h.ctx.cwd = saveDir;
				h.setBranch([
					{
						type: "custom",
						customType: "gemini-web:run",
						data: { version: 1, sessionId: "gw-sess-1", cid: "c_abc123", updatedAt: Date.now() },
					},
					{
						type: "message",
						message: {
							role: "assistant",
							provider: PROVIDER,
							stopReason: "stop",
							content: [{ type: "text", text: "Latest reply markdown body." }],
						},
					},
				]);

				// /gw open strips leading c_
				await gwCmd.handler("open", h.ctx);
				assert.match(h.notifyCalls.at(-1)?.msg ?? "", /https:\/\/gemini\.google\.com\/app\/abc123/);

				// /gw save writes latest reply to path resolved against ctx.cwd
				await gwCmd.handler("save out/reply.md", h.ctx);
				const savedPath = join(saveDir, "out/reply.md");
				assert.equal(readFileSync(savedPath, "utf8"), "Latest reply markdown body.");
				assert.ok((h.notifyCalls.at(-1)?.msg ?? "").includes(savedPath));

				// /gw chats lists chats when no interactive select is available
				await gwCmd.handler("chats", h.ctx);
				assert.match(h.notifyCalls.at(-1)?.msg ?? "", /Alpha research/);
				assert.match(h.notifyCalls.at(-1)?.msg ?? "", /c_abc123/);

				// /gw chats opens selection when ctx.ui.select exists
				let newSessionCalled = false;
				h.ctx.ui.select = async (_title, items) => items[1];
				h.ctx.newSession = async () => {
					newSessionCalled = true;
					h.setBranch([]);
					await h.emitEvent("session_start", {});
				};
				await gwCmd.handler("chats", h.ctx);
				assert.equal(newSessionCalled, true);
				assert.match(h.notifyCalls.at(-1)?.msg ?? "", /https:\/\/gemini\.google\.com\/app\/def456/);

				// /gw open immediately resolves the selected chat ID
				await gwCmd.handler("open", h.ctx);
				assert.match(h.notifyCalls.at(-1)?.msg ?? "", /https:\/\/gemini\.google\.com\/app\/def456/);
			} finally {
				rmSync(saveDir, { recursive: true, force: true });
				await h.cleanup();
			}
		},
	);
});

test("BUG-1: materialized chat bridge uses configFingerprint(config, resetNonce) so planTasksTurn reuses sessionId and advances binding", async () => {
	const completionBodies = [];
	await withHttpServer(
		async (req, res) => {
			const url = new URL(req.url ?? "/", "http://127.0.0.1");
			if (req.method === "GET" && url.pathname === "/v1/chats/c_bug1") {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_bug1",
						account: 0,
						title: "Materialized Bug 1",
						model: "carbon",
						is_pinned: false,
						in_progress: false,
						live_status: {},
						web_url: "https://gemini.google.com/u/0/app/bug1",
						turns: [
							{
								user: "Initial prompt",
								assistant: "Initial reply.",
								thought: "",
								rid: "r_b1_1",
								rcid: "rc_b1_1",
								timestamp: 1700004000,
							},
						],
					}),
				);
				return;
			}
			if (req.method === "PUT" && url.pathname.startsWith("/v1/sessions/")) {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(JSON.stringify({ ok: true }));
				return;
			}
			if (req.method === "POST" && url.pathname === "/v1/chat/completions") {
				let raw = "";
				for await (const chunk of req) raw += chunk;
				completionBodies.push(JSON.parse(raw));
				res.writeHead(200, {
					"Content-Type": "text/event-stream",
					"X-Request-Id": "req-bug1",
					"X-Active-Cid": "c_bug1",
				});
				res.write(
					'data: {"choices":[{"index":0,"delta":{"content":"Follow-up reply."},"finish_reason":"stop"}]}\n\n',
				);
				res.end("data: [DONE]\n\n");
				return;
			}
			if (req.method === "GET" && url.pathname === "/v1/chats/status") {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_bug1",
						running: false,
						phase: "idle",
						turns_count: 2,
						latest_rid: "r_b1_2",
					}),
				);
				return;
			}
			res.writeHead(404);
			res.end();
		},
		async (baseUrl) => {
			const h = createRecoveryTestHarness(baseUrl);
			try {
				const bridge = getGeminiWebChatBridge();
				assert.ok(bridge);
				const mat = await bridge.openOrMaterializeChat({
					cid: "c_bug1",
					account: 0,
					targetCwd: h.dir,
				});
				const expectedFp = configFingerprint(readConfig(h.dir), 0);
				const opened = SessionManager.open(mat.sessionFile);
				const branch = opened.getBranch();
				const assistantEntry = branch.find((e) => e.type === "message" && e.message.role === "assistant");
				assert.equal(assistantEntry?.message?.responseId, formatAnchor(mat.sessionId, 1, expectedFp));

				const followUpMessages = [
					...branch.filter((e) => e.type === "message").map((e) => e.message),
					{ role: "user", content: "Follow-up prompt", timestamp: Date.now() },
				];
				const directPlan = planTasksTurn({
					messages: followUpMessages,
					seedSessionId: mat.sessionId,
					configFingerprint: expectedFp,
					mintId: () => "should-not-mint",
				});
				assert.equal(directPlan.reused, true);
				assert.equal(directPlan.sessionId, mat.sessionId);
				assert.equal(directPlan.nextAnchor, formatAnchor(mat.sessionId, 2, expectedFp));

				h.setBranch([...branch, { type: "message", message: { role: "user", content: "Follow-up prompt" } }]);
				await h.emitEvent("session_start");

				let doneMsg = null;
				for await (const ev of h
					.getProvider()
					.stream(
						{ id: "carbon:tasks", api: "gemini-web-tasks", provider: PROVIDER },
						{ messages: followUpMessages },
					)) {
					if (ev.type === "done") doneMsg = ev.message;
				}
				assert.equal(completionBodies.length, 1);
				assert.equal(completionBodies[0].session_id, mat.sessionId);
				assert.equal(doneMsg?.responseId, formatAnchor(mat.sessionId, 2, expectedFp));

				const bindingAfter = findBindingBySessionId(h.dir, mat.sessionId);
				assert.equal(bindingAfter?.lastRemoteOrdinal, 2);
			} finally {
				await h.cleanup();
			}
		},
	);
});

test("BUG-2: in-progress web binding with 0 assistant turns and assistant anchor lacking cid both reconcile cleanly without duplication", async () => {
	let statusHits = 0;
	const statusUrls = [];
	let mode = "inprog";

	await withHttpServer(
		(req, res) => {
			const url = new URL(req.url ?? "/", "http://127.0.0.1");
			if (url.pathname === "/v1/chats/status") {
				statusHits += 1;
				statusUrls.push(req.url ?? "");
				if (mode === "inprog") {
					const running = statusHits < 2;
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(
						JSON.stringify({
							cid: "c_inprog_0",
							running,
							phase: running ? "subagents" : "idle",
							subagents_running: running ? 1 : 0,
							subagents_total: 1,
							turns_count: running ? 0 : 1,
							latest_rid: running ? "" : "r_inprog_1",
						}),
					);
					return;
				}
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_bound_1",
						running: false,
						phase: "idle",
						turns_count: 2,
						latest_rid: "r_bound_2",
					}),
				);
				return;
			}
			if (url.pathname === "/v1/chats/c_inprog_0") {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_inprog_0",
						total_turns: 1,
						turns: [{ ordinal: 0, role: "assistant", text: "Research completed cleanly.", rid: "r_inprog_1" }],
					}),
				);
				return;
			}
			if (url.pathname === "/v1/chats/c_bound_1") {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_bound_1",
						total_turns: 2,
						turns: [
							{ ordinal: 0, role: "assistant", text: "Turn 1 materialized.", rid: "r_bound_1" },
							{ ordinal: 1, role: "assistant", text: "Turn 2 added on web.", rid: "r_bound_2" },
						],
					}),
				);
				return;
			}
			res.writeHead(404);
			res.end();
		},
		async (baseUrl) => {
			// Part A: Newly opened inProgressOnOpen branch with 0 assistant turns and no gemini-web:run entry
			const h1 = createRecoveryTestHarness(baseUrl, { pollIntervalMs: 25, firstPollDelayMs: 10 });
			try {
				h1.ctx.model = { provider: "antigravity", id: "gemini-4-hydrogen" };
				h1.setBranch([
					{ type: "message", message: { role: "user", content: "Deep research task" } },
					{
						type: "custom",
						customType: WEB_CHAT_BINDING_CUSTOM_TYPE,
						data: {
							cid: "c_inprog_0",
							account: 0,
							sessionId: "pi-gw-inprog-0",
							inProgressOnOpen: true,
						},
					},
				]);

				await h1.emitEvent("session_start");
				const recovered = await waitForCondition(() => h1.sentMessages.length === 1);
				assert.equal(recovered, true);
				assert.equal(h1.sentMessages[0].msg.customType, "gemini-web:recovered");
				assert.equal(h1.sentMessages[0].msg.content, "Research completed cleanly.");
				assert.equal(h1.sentMessages[0].msg.details?.cid, "c_inprog_0");
				assert.equal(h1.sentMessages[0].msg.details?.sessionId, "pi-gw-inprog-0");
				assert.ok(h1.emittedBus.some((e) => e.ev === "gemini-web:busy" && e.data?.busy === true));
				assert.ok(h1.emittedBus.some((e) => e.ev === "gemini-web:busy" && e.data?.settled === true));

				// Re-open must not duplicate the recovered message
				await h1.emitEvent("session_start");
				await new Promise((r) => setTimeout(r, 70));
				assert.equal(h1.sentMessages.length, 1);
			} finally {
				await h1.cleanup();
			}

			// Part B: Materialized branch with assistant responseId anchor lacking cid + newer remote turn
			mode = "bound";
			statusUrls.length = 0;
			const h2 = createRecoveryTestHarness(baseUrl);
			try {
				h2.setBranch([
					{ type: "message", message: { role: "user", content: "Turn 1" } },
					{
						type: "message",
						message: {
							role: "assistant",
							provider: PROVIDER,
							stopReason: "stop",
							responseId: "pi-gw-bound-1/1|fp-bound",
							content: [{ type: "text", text: "Turn 1 materialized." }],
						},
					},
					{
						type: "custom",
						customType: WEB_CHAT_BINDING_CUSTOM_TYPE,
						data: {
							cid: "c_bound_1",
							account: 0,
							sessionId: "pi-gw-bound-1",
							inProgressOnOpen: false,
						},
					},
				]);

				await h2.emitEvent("session_start");
				const recovered2 = await waitForCondition(() => h2.sentMessages.length === 1);
				assert.equal(recovered2, true);
				assert.ok(statusUrls.some((u) => u.includes("cid=c_bound_1")));
				assert.equal(h2.sentMessages[0].msg.content, "Turn 2 added on web.");

				await h2.emitEvent("session_start");
				await new Promise((r) => setTimeout(r, 70));
				assert.equal(h2.sentMessages.length, 1);
			} finally {
				await h2.cleanup();
			}
		},
	);
});

test("web-chats listChats handles allAccounts, cold-cache fallback, query filter, and materializedSessionFile enrichment", async () => {
	const dir = mkdtempSync(join(tmpdir(), "gw-wc-list-"));
	const sessionDir = join(dir, "sessions");
	const hits = [];
	let cacheWarm = false;

	try {
		await withHttpServer(
			(req, res) => {
				const url = new URL(req.url ?? "/", "http://127.0.0.1");
				hits.push({ method: req.method, pathname: url.pathname, search: url.search });

				if (req.method === "GET" && url.pathname === "/v1/chats") {
					const cached = url.searchParams.get("cached") === "true";
					if (cached && !cacheWarm) {
						res.writeHead(200, { "Content-Type": "application/json" });
						res.end(JSON.stringify({ account: 0, accounts: [0, 1], cached: true, chats: [] }));
						return;
					}
					cacheWarm = true;
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(
						JSON.stringify({
							account: 0,
							accounts: [0, 1],
							cached,
							chats: [
								{
									cid: "c_alpha",
									title: "Alpha Architecture Review",
									account: 0,
									model: "carbon",
									timestamp: 1700000100,
									is_pinned: true,
									in_progress: false,
									source: "web",
									web_url: "https://gemini.google.com/u/0/app/alpha",
								},
								{
									cid: "c_beta",
									title: "Beta Billing Notes",
									account: 1,
									model: "neon",
									timestamp: 1700000200,
									is_pinned: false,
									in_progress: true,
									source: "web",
									web_url: "https://gemini.google.com/u/1/app/beta",
								},
							],
							errors_by_account: { 2: "cookie expired" },
						}),
					);
					return;
				}

				if (req.method === "GET" && url.pathname === "/v1/chats/c_alpha") {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(
						JSON.stringify({
							cid: "c_alpha",
							account: 0,
							title: "Alpha Architecture Review",
							model: "carbon",
							is_pinned: true,
							in_progress: false,
							live_status: {},
							web_url: "https://gemini.google.com/u/0/app/alpha",
							turns: [
								{
									user: "Summarize alpha",
									assistant: "Alpha is ready.",
									thought: "Checking notes.",
									rid: "r_1",
									rcid: "rc_1",
									timestamp: 1700000100,
								},
							],
						}),
					);
					return;
				}

				if (req.method === "PUT" && url.pathname.startsWith("/v1/sessions/")) {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(JSON.stringify({ ok: true }));
					return;
				}

				res.writeHead(404);
				res.end();
			},
			async (baseUrl) => {
				const bridge = createGeminiWebChatBridge({
					getAgentDir: () => dir,
					getBaseUrl: () => baseUrl,
					getApiKey: async () => undefined,
					getFingerprint: () => "fp-test",
					sessionDirOverride: sessionDir,
				});

				const cold = await bridge.listChats({ allAccounts: true });
				assert.equal(cold.fromCache, false);
				assert.equal(cold.items.length, 2);
				assert.deepEqual(cold.accounts, [0, 1]);
				assert.deepEqual(cold.errorsByAccount, { 2: "cookie expired" });
				assert.equal(cold.items[0].isPinned, true);
				assert.equal(cold.items[1].inProgress, true);
				assert.equal(cold.items[0].webUrl, "https://gemini.google.com/u/0/app/alpha");
				assert.equal(cold.items[0].materializedSessionFile, undefined);
				assert.equal(hits.filter((h) => h.pathname === "/v1/chats").length, 2);
				assert.match(hits[0].search, /cached=true/);
				assert.match(hits[0].search, /all_accounts=true/);
				assert.match(hits[1].search, /cached=false/);

				const mat = await bridge.openOrMaterializeChat({
					cid: "c_alpha",
					account: 0,
					targetCwd: dir,
				});
				assert.equal(mat.created, true);

				const filtered = await bridge.listChats({ allAccounts: true, query: "alpha" });
				assert.equal(filtered.items.length, 1);
				assert.equal(filtered.items[0].cid, "c_alpha");
				assert.equal(filtered.items[0].materializedSessionFile, mat.sessionFile);
			},
		);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("web-chats openOrMaterializeChat creates .jsonl with model_change, thinking/text, anchors, session_info, 0600 index, and PUT payload", async () => {
	const dir = mkdtempSync(join(tmpdir(), "gw-wc-mat-"));
	const sessionDir = join(dir, "sessions");
	const cwd = join(dir, "workspace");
	const putCalls = [];

	try {
		await withHttpServer(
			(req, res) => {
				const url = new URL(req.url ?? "/", "http://127.0.0.1");
				if (req.method === "GET" && url.pathname === "/v1/chats/c_design") {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(
						JSON.stringify({
							cid: "c_design",
							account: 2,
							title: "Design Doc Draft",
							model: "carbon",
							is_pinned: false,
							in_progress: false,
							live_status: {},
							web_url: "https://gemini.google.com/u/2/app/design",
							turns: [
								{
									user: "Draft section 1",
									assistant: "Here is section 1.",
									thought: "Structuring the draft.",
									rid: "r_10",
									rcid: "rc_10",
									timestamp: 1700001000,
								},
								{
									user: "",
									assistant: "Attached diagram reviewed.",
									thought: "",
									rid: "r_11",
									rcid: "rc_11",
									timestamp: 1700001060,
								},
							],
						}),
					);
					return;
				}
				if (req.method === "PUT" && url.pathname.startsWith("/v1/sessions/")) {
					let body = "";
					req.on("data", (chunk) => {
						body += chunk;
					});
					req.on("end", () => {
						putCalls.push({ pathname: url.pathname, body: JSON.parse(body) });
						res.writeHead(200, { "Content-Type": "application/json" });
						res.end(JSON.stringify({ ok: true }));
					});
					return;
				}
				res.writeHead(404);
				res.end();
			},
			async (baseUrl) => {
				const bridge = createGeminiWebChatBridge({
					getAgentDir: () => dir,
					getBaseUrl: () => baseUrl,
					getApiKey: async () => "secret-key",
					getFingerprint: () => "fp-mat",
					sessionDirOverride: sessionDir,
				});

				const expectedSessionId = deriveWebChatSessionId(2, "c_design");
				const result = await bridge.openOrMaterializeChat({
					cid: "c_design",
					account: 2,
					targetCwd: cwd,
				});

				assert.equal(result.created, true);
				assert.equal(result.sessionId, expectedSessionId);
				assert.equal(result.cwd, cwd);
				assert.equal(result.title, "Design Doc Draft");
				assert.equal(result.appendedTurns, 2);
				assert.equal(result.inProgress, false);
				assert.ok(existsSync(result.sessionFile));

				assert.equal(putCalls.length, 1);
				assert.equal(putCalls[0].pathname, `/v1/sessions/${expectedSessionId}`);
				assert.deepEqual(putCalls[0].body, {
					cid: "c_design",
					rid: "r_11",
					rcid: "rc_11",
					account: 2,
					model: "carbon",
					mode: "tasks",
					temporary: false,
					last_remote_ordinal: 2,
				});

				const bindingsPath = join(dir, BINDINGS_FILENAME);
				assert.ok(existsSync(bindingsPath));
				assert.equal(statSync(bindingsPath).mode & 0o777, 0o600);
				const bindings = readWebChatBindings(dir);
				assert.equal(bindings["2:c_design"].sessionFile, result.sessionFile);
				assert.equal(bindings["2:c_design"].lastRemoteOrdinal, 2);
				assert.equal(findBindingBySessionFile(dir, result.sessionFile)?.cid, "c_design");
				assert.equal(findBindingBySessionId(dir, expectedSessionId)?.account, 2);

				const opened = SessionManager.open(result.sessionFile, sessionDir, cwd);
				const entries = opened.getEntries();
				const modelChange = entries.find((e) => e.type === "model_change");
				assert.equal(modelChange?.provider, PROVIDER);
				assert.equal(modelChange?.modelId, "carbon:tasks");

				const msgEntries = entries.filter((e) => e.type === "message");
				assert.equal(msgEntries.length, 4);
				assert.equal(msgEntries[0].message.content, "Draft section 1");
				assert.equal(msgEntries[1].message.responseId, formatAnchor(expectedSessionId, 1, "fp-mat"));
				assert.deepEqual(msgEntries[1].message.content, [
					{ type: "thinking", thinking: "Structuring the draft." },
					{ type: "text", text: "Here is section 1." },
				]);
				assert.equal(msgEntries[2].message.content, "(attachment)");
				assert.equal(msgEntries[3].message.responseId, formatAnchor(expectedSessionId, 2, "fp-mat"));

				const infoEntry = entries.find((e) => e.type === "session_info");
				assert.equal(infoEntry?.name, "Design Doc Draft");

				const bindingEntry = entries.find(
					(e) => e.type === "custom" && e.customType === WEB_CHAT_BINDING_CUSTOM_TYPE,
				);
				assert.deepEqual(bindingEntry?.data, {
					cid: "c_design",
					account: 2,
					sessionId: expectedSessionId,
					inProgressOnOpen: false,
				});
			},
		);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("web-chats re-open appends only delta turns without duplicates across Pi follow-up and shifted windows", async () => {
	const dir = mkdtempSync(join(tmpdir(), "gw-wc-delta-"));
	const sessionDir = join(dir, "sessions");
	let remoteTurns = [
		{ user: "Q1", assistant: "A1", thought: "", rid: "r_1", rcid: "rc_1", timestamp: 1700002000 },
		{ user: "Q2", assistant: "A2", thought: "", rid: "r_2", rcid: "rc_2", timestamp: 1700002060 },
	];

	try {
		await withHttpServer(
			(req, res) => {
				const url = new URL(req.url ?? "/", "http://127.0.0.1");
				if (req.method === "GET" && url.pathname === "/v1/chats/c_sync") {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(
						JSON.stringify({
							cid: "c_sync",
							account: 0,
							title: "Sync Test",
							model: "neon",
							is_pinned: false,
							in_progress: false,
							live_status: {},
							web_url: "https://gemini.google.com/u/0/app/sync",
							turns: remoteTurns,
						}),
					);
					return;
				}
				if (req.method === "PUT" && url.pathname.startsWith("/v1/sessions/")) {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(JSON.stringify({ ok: true }));
					return;
				}
				res.writeHead(404);
				res.end();
			},
			async (baseUrl) => {
				const bridge = createGeminiWebChatBridge({
					getAgentDir: () => dir,
					getBaseUrl: () => baseUrl,
					getApiKey: async () => undefined,
					getFingerprint: () => "fp-sync",
					sessionDirOverride: sessionDir,
				});

				const first = await bridge.openOrMaterializeChat({ cid: "c_sync", account: 0, targetCwd: dir });
				assert.equal(first.created, true);
				assert.equal(first.appendedTurns, 2);

				const advanced = advanceBindingAfterPiTurn(dir, first.sessionId, {
					latestRid: "r_pi",
					latestRcid: "rc_pi",
				});
				assert.equal(advanced?.lastRemoteOrdinal, 3);
				assert.equal(advanced?.lastRid, "r_pi");

				remoteTurns = [
					...remoteTurns,
					{ user: "Q_pi", assistant: "A_pi", thought: "", rid: "r_pi", rcid: "rc_pi", timestamp: 1700002120 },
					{ user: "Q_web", assistant: "A_web", thought: "", rid: "r_web", rcid: "rc_web", timestamp: 1700002180 },
				];

				const second = await bridge.openOrMaterializeChat({ cid: "c_sync", account: 0, targetCwd: dir });
				assert.equal(second.created, false);
				assert.equal(second.sessionFile, first.sessionFile);
				assert.equal(second.appendedTurns, 1);

				let opened = SessionManager.open(first.sessionFile, sessionDir, dir);
				let users = opened
					.getEntries()
					.filter((e) => e.type === "message" && e.message.role === "user")
					.map((e) => e.message.content);
				assert.deepEqual(users, ["Q1", "Q2", "Q_web"]);

				remoteTurns = [
					{ user: "Q_web", assistant: "A_web", thought: "", rid: "r_web", rcid: "rc_web", timestamp: 1700002180 },
					{
						user: "Q_after",
						assistant: "A_after",
						thought: "",
						rid: "r_after",
						rcid: "rc_after",
						timestamp: 1700002240,
					},
				];

				const third = await bridge.openOrMaterializeChat({ cid: "c_sync", account: 0, targetCwd: dir });
				assert.equal(third.created, false);
				assert.equal(third.appendedTurns, 1);

				opened = SessionManager.open(first.sessionFile, sessionDir, dir);
				users = opened
					.getEntries()
					.filter((e) => e.type === "message" && e.message.role === "user")
					.map((e) => e.message.content);
				assert.deepEqual(users, ["Q1", "Q2", "Q_web", "Q_after"]);
			},
		);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("web-chats handles in_progress zero-assistant turn, seedSessionId reuse, and settled assistant-only append", async () => {
	const dir = mkdtempSync(join(tmpdir(), "gw-wc-inprog-"));
	const sessionDir = join(dir, "sessions");
	let inProgress = true;
	let remoteTurns = [
		{ user: "Long research task", assistant: "", thought: "", rid: "", rcid: "", timestamp: 1700003000 },
	];

	try {
		await withHttpServer(
			(req, res) => {
				const url = new URL(req.url ?? "/", "http://127.0.0.1");
				if (req.method === "GET" && url.pathname === "/v1/chats/c_run") {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(
						JSON.stringify({
							cid: "c_run",
							account: 0,
							title: "Deep Research",
							model: "carbon",
							is_pinned: false,
							in_progress: inProgress,
							live_status: {},
							web_url: "https://gemini.google.com/u/0/app/run",
							turns: remoteTurns,
						}),
					);
					return;
				}
				if (req.method === "PUT" && url.pathname.startsWith("/v1/sessions/")) {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(JSON.stringify({ ok: true }));
					return;
				}
				res.writeHead(404);
				res.end();
			},
			async (baseUrl) => {
				const bridge = createGeminiWebChatBridge({
					getAgentDir: () => dir,
					getBaseUrl: () => baseUrl,
					getApiKey: async () => undefined,
					getFingerprint: () => "fp-run",
					sessionDirOverride: sessionDir,
				});

				const first = await bridge.openOrMaterializeChat({ cid: "c_run", account: 0, targetCwd: dir });
				assert.equal(first.created, true);
				assert.equal(first.inProgress, true);

				const openedFirst = SessionManager.open(first.sessionFile, sessionDir, dir);
				const firstMsgs = openedFirst.getEntries().filter((e) => e.type === "message");
				assert.equal(firstMsgs.length, 1);
				assert.equal(firstMsgs[0].message.role, "user");
				assert.equal(firstMsgs[0].message.content, "Long research task");

				const bindingEntry = openedFirst
					.getEntries()
					.find((e) => e.type === "custom" && e.customType === WEB_CHAT_BINDING_CUSTOM_TYPE);
				assert.equal(bindingEntry?.data?.sessionId, first.sessionId);
				assert.equal(bindingEntry?.data?.inProgressOnOpen, true);

				const plan = planTasksTurn({
					messages: [{ role: "user", content: "Long research task" }],
					seedSessionId: first.sessionId,
					configFingerprint: "fp-run",
				});
				assert.equal(plan.reused, true);
				assert.equal(plan.sessionId, first.sessionId);
				assert.equal(plan.nextAnchor, formatAnchor(first.sessionId, 1, "fp-run"));

				inProgress = false;
				remoteTurns = [
					{
						user: "Long research task",
						assistant: "Final research report.",
						thought: "Synthesizing sources.",
						rid: "r_done",
						rcid: "rc_done",
						timestamp: 1700003060,
					},
				];

				const second = await bridge.openOrMaterializeChat({ cid: "c_run", account: 0, targetCwd: dir });
				assert.equal(second.created, false);
				assert.equal(second.inProgress, false);
				assert.equal(second.appendedTurns, 1);

				const openedSecond = SessionManager.open(first.sessionFile, sessionDir, dir);
				const secondMsgs = openedSecond.getEntries().filter((e) => e.type === "message");
				assert.equal(secondMsgs.length, 2);
				assert.equal(secondMsgs[0].message.role, "user");
				assert.equal(secondMsgs[0].message.content, "Long research task");
				assert.equal(secondMsgs[1].message.role, "assistant");
				assert.deepEqual(secondMsgs[1].message.content, [
					{ type: "thinking", thinking: "Synthesizing sources." },
					{ type: "text", text: "Final research report." },
				]);
			},
		);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("web-chats onLocalSessionDeleted prunes index immediately and tolerates offline server within 1.5s", async () => {
	const dir = mkdtempSync(join(tmpdir(), "gw-wc-del-"));
	const sessionDir = join(dir, "sessions");
	const deletedPaths = [];
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	const prevOffline = process.env.PI_OFFLINE;

	try {
		process.env.PI_CODING_AGENT_DIR = dir;
		process.env.PI_OFFLINE = "1";
		resetGeminiWebChatBridge();

		await withHttpServer(
			(req, res) => {
				const url = new URL(req.url ?? "/", "http://127.0.0.1");
				if (req.method === "GET" && url.pathname === "/v1/chats/c_del") {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(
						JSON.stringify({
							cid: "c_del",
							account: 0,
							title: "Delete Me",
							model: "carbon",
							is_pinned: false,
							in_progress: false,
							live_status: {},
							web_url: "",
							turns: [{ user: "hi", assistant: "hello", thought: "", rid: "r1", rcid: "rc1", timestamp: 1 }],
						}),
					);
					return;
				}
				if (req.method === "PUT" && url.pathname.startsWith("/v1/sessions/")) {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(JSON.stringify({ ok: true }));
					return;
				}
				if (req.method === "DELETE" && url.pathname.startsWith("/v1/sessions/")) {
					deletedPaths.push(url.pathname);
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(JSON.stringify({ ok: true }));
					return;
				}
				res.writeHead(404);
				res.end();
			},
			async (baseUrl) => {
				const bridge = createGeminiWebChatBridge({
					getAgentDir: () => dir,
					getBaseUrl: () => baseUrl,
					getApiKey: async () => undefined,
					getFingerprint: () => "fp-del",
					sessionDirOverride: sessionDir,
				});

				const mat = await bridge.openOrMaterializeChat({ cid: "c_del", account: 0, targetCwd: dir });
				assert.ok(findBindingBySessionFile(dir, mat.sessionFile));
				await bridge.onLocalSessionDeleted(mat.sessionFile);
				assert.equal(findBindingBySessionFile(dir, mat.sessionFile), null);
				assert.deepEqual(deletedPaths, [`/v1/sessions/${mat.sessionId}`]);

				const offlineUrl = await getUnusedPortUrl();
				const offlineBridge = createGeminiWebChatBridge({
					getAgentDir: () => dir,
					getBaseUrl: () => offlineUrl,
					getApiKey: async () => undefined,
					getFingerprint: () => "fp-del",
					sessionDirOverride: sessionDir,
				});
				const mat2 = await bridge.openOrMaterializeChat({ cid: "c_del", account: 0, targetCwd: dir });
				assert.ok(findBindingBySessionFile(dir, mat2.sessionFile));

				const started = Date.now();
				await offlineBridge.onLocalSessionDeleted(mat2.sessionFile);
				const elapsed = Date.now() - started;
				assert.equal(findBindingBySessionFile(dir, mat2.sessionFile), null);
				assert.ok(elapsed < 2_000, `expected fast offline delete, took ${elapsed}ms`);
				assert.equal(removeBindingBySessionFile(dir, mat2.sessionFile).length, 0);

				const handlers = new Map();
				geminiWebExtension({
					on(name, fn) {
						const list = handlers.get(name) ?? [];
						list.push(fn);
						handlers.set(name, list);
					},
					registerProvider() {},
					registerCommand() {},
					events: { on: () => () => {}, emit: () => {} },
				});
				assert.ok(getGeminiWebChatBridge());
				for (const fn of handlers.get("session_shutdown") ?? []) await fn({}, undefined);
				assert.equal(getGeminiWebChatBridge(), null);
			},
		);
	} finally {
		resetGeminiWebChatBridge();
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		if (prevOffline === undefined) delete process.env.PI_OFFLINE;
		else process.env.PI_OFFLINE = prevOffline;
		rmSync(dir, { recursive: true, force: true });
	}
});

test("web-chats hydrates real role-tagged turns[], title fallback, repeated text turns without rid, stale Rid advance, and symlinked sessionFile removal", async () => {
	const dir = mkdtempSync(join(tmpdir(), "gw-wc-role-"));
	const realSessionDir = join(dir, "real-sessions");
	mkdirSync(realSessionDir, { recursive: true });
	const linkSessionDir = join(dir, "link-sessions");
	symlinkSync(realSessionDir, linkSessionDir);
	let roleTurns = [
		{ role: "user", text: "ok", ordinal: 1 },
		{ role: "assistant", text: "done", thoughts: "step 1", rid: "", rcid: "", ordinal: 2 },
		{ role: "user", text: "ok", ordinal: 3 },
		{ role: "assistant", text: "done", thoughts: "", rid: "", rcid: "", ordinal: 4 },
	];

	try {
		await withHttpServer(
			(req, res) => {
				const url = new URL(req.url ?? "/", "http://127.0.0.1");
				if (req.method === "GET" && url.pathname === "/v1/chats/c_flat") {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(
						JSON.stringify({
							cid: "c_flat",
							account: 0,
							title: "",
							model: "\u001b[31mgemini-2.5-pro\u001b[0m",
							in_progress: false,
							web_url: "https://gemini.google.com/u/0/app/c_flat",
							turns: roleTurns,
						}),
					);
					return;
				}
				if (req.method === "PUT" && url.pathname.startsWith("/v1/sessions/")) {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(JSON.stringify({ ok: true }));
					return;
				}
				if (req.method === "DELETE" && url.pathname.startsWith("/v1/sessions/")) {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(JSON.stringify({ ok: true }));
					return;
				}
				res.writeHead(404);
				res.end();
			},
			async (baseUrl) => {
				const bridge = createGeminiWebChatBridge({
					getAgentDir: () => dir,
					getBaseUrl: () => baseUrl,
					getApiKey: async () => undefined,
					getFingerprint: () => "fp-flat",
					sessionDirOverride: linkSessionDir,
				});

				const first = await bridge.openOrMaterializeChat({
					cid: "c_flat",
					account: 0,
					targetCwd: dir,
					title: "\u001b[32mPicker Summary Title\u001b[0m",
				});
				assert.equal(first.created, true);
				assert.equal(first.title, "Picker Summary Title");
				assert.equal(first.appendedTurns, 2);

				roleTurns = [
					...roleTurns,
					{ role: "user", text: "ok", ordinal: 5 },
					{ role: "assistant", text: "done", thoughts: "", rid: "r_3", rcid: "rc_3", ordinal: 6 },
				];
				const second = await bridge.openOrMaterializeChat({ cid: "c_flat", account: 0, targetCwd: dir });
				assert.equal(second.created, false);
				assert.equal(second.appendedTurns, 1);

				const manager = SessionManager.open(first.sessionFile, realSessionDir, dir);
				manager.appendMessage({ role: "user", content: "Pi local follow-up", timestamp: Date.now() });
				manager.appendMessage({
					role: "assistant",
					api: "openai-completions",
					provider: PROVIDER,
					model: "gemini-2.5-pro:tasks",
					content: [{ type: "text", text: "Pi local reply" }],
					usage: {
						input: 0,
						output: 0,
						cacheRead: 0,
						cacheWrite: 0,
						totalTokens: 0,
						cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
					},
					stopReason: "stop",
					timestamp: Date.now(),
					responseId: formatAnchor(first.sessionId, 4, "fp-flat"),
				});

				const advStale = advanceBindingAfterPiTurn(dir, first.sessionId, { latestRid: "" });
				assert.equal(advStale?.lastRid, "");
				assert.equal(advStale?.lastRcid, "");
				assert.equal(advStale?.lastRemoteOrdinal, 4);

				roleTurns = [
					...roleTurns,
					{ role: "user", text: "Pi local follow-up", ordinal: 7 },
					{ role: "assistant", text: "Pi local reply", thoughts: "", rid: "r_pi", rcid: "rc_pi", ordinal: 8 },
					{ role: "user", text: "Web 5th prompt", ordinal: 9 },
					{ role: "assistant", text: "Web 5th reply", thoughts: "", rid: "r_5", rcid: "rc_5", ordinal: 10 },
				];

				const third = await bridge.openOrMaterializeChat({ cid: "c_flat", account: 0, targetCwd: dir });
				assert.equal(third.created, false);
				assert.equal(third.appendedTurns, 1);

				const reopened = SessionManager.open(first.sessionFile, realSessionDir, dir);
				const allUsers = reopened
					.getEntries()
					.filter((e) => e.type === "message" && e.message.role === "user")
					.map((e) => e.message.content);
				assert.deepEqual(allUsers, ["ok", "ok", "ok", "Pi local follow-up", "Web 5th prompt"]);

				const symlinkAlias = join(linkSessionDir, first.sessionFile.split("/").pop());
				assert.equal(findBindingBySessionFile(dir, symlinkAlias)?.cid, "c_flat");
				rmSync(first.sessionFile);
				const removed = removeBindingBySessionFile(dir, symlinkAlias);
				assert.equal(removed.length, 1);
				assert.equal(findBindingBySessionFile(dir, first.sessionFile), null);
			},
		);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("web-chats skips empty-account live retry, preserves partial inProgress reply on resync, and tracks latestRcid", async () => {
	const dir = mkdtempSync(join(tmpdir(), "gw-wc-audit-"));
	const sessionDir = join(dir, "sessions");
	const listCalls = [];
	const putBodies = [];
	let inProgress = true;
	let remoteTurns = [
		{
			user: "Turn 1",
			assistant: "Answer 1",
			thought: "",
			rid: "r_1",
			rcid: "rc_1",
			timestamp: 1700004000,
		},
		{
			user: "Turn 2",
			assistant: "Partial draft...",
			thought: "Halfway thinking...",
			rid: "r_partial",
			rcid: "rc_partial",
			timestamp: 1700004060,
		},
	];

	try {
		await withHttpServer(
			(req, res) => {
				const url = new URL(req.url ?? "/", "http://127.0.0.1");
				if (req.method === "GET" && url.pathname === "/v1/chats") {
					listCalls.push(url.searchParams.get("cached"));
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(JSON.stringify({ account: null, accounts: [], cached: true, chats: [], errors_by_account: {} }));
					return;
				}
				if (req.method === "GET" && url.pathname === "/v1/chats/c_partial") {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(
						JSON.stringify({
							cid: "c_partial",
							account: 0,
							title: "Partial Test",
							model: "carbon",
							is_pinned: false,
							in_progress: inProgress,
							web_url: "https://gemini.google.com/app/partial",
							turns: remoteTurns,
						}),
					);
					return;
				}
				if (req.method === "PUT" && url.pathname.startsWith("/v1/sessions/")) {
					let body = "";
					req.on("data", (chunk) => {
						body += chunk;
					});
					req.on("end", () => {
						putBodies.push(JSON.parse(body));
						res.writeHead(200, { "Content-Type": "application/json" });
						res.end(JSON.stringify({ ok: true }));
					});
					return;
				}
				res.writeHead(404);
				res.end();
			},
			async (baseUrl) => {
				const bridge = createGeminiWebChatBridge({
					getAgentDir: () => dir,
					getBaseUrl: () => baseUrl,
					getApiKey: async () => undefined,
					getFingerprint: () => "fp-audit",
					sessionDirOverride: sessionDir,
				});

				const empty = await bridge.listChats({ allAccounts: true });
				assert.deepEqual(empty.accounts, []);
				assert.deepEqual(empty.items, []);
				assert.deepEqual(listCalls, ["true"]);

				const first = await bridge.openOrMaterializeChat({ cid: "c_partial", account: 0, targetCwd: dir });
				assert.equal(first.inProgress, true);
				assert.equal(putBodies[0].mode, "tasks");
				assert.equal(putBodies[0].rid, "r_1");
				assert.equal(putBodies[0].rcid, "rc_1");

				const openedFirst = SessionManager.open(first.sessionFile, sessionDir, dir);
				const firstMsgs = openedFirst.getEntries().filter((e) => e.type === "message");
				assert.equal(firstMsgs.length, 3);
				assert.deepEqual(
					firstMsgs.map((e) => e.message.role),
					["user", "assistant", "user"],
				);

				inProgress = false;
				remoteTurns = [
					remoteTurns[0],
					{
						user: "Turn 2",
						assistant: "Complete final reply.",
						thought: "Finished reasoning.",
						rid: "r_2",
						rcid: "rc_2",
						timestamp: 1700004120,
					},
				];
				const second = await bridge.openOrMaterializeChat({ cid: "c_partial", account: 0, targetCwd: dir });
				assert.equal(second.created, false);
				assert.equal(second.appendedTurns, 1);

				const openedSecond = SessionManager.open(first.sessionFile, sessionDir, dir);
				const secondMsgs = openedSecond.getEntries().filter((e) => e.type === "message");
				assert.deepEqual(
					secondMsgs.map((e) => e.message.role),
					["user", "assistant", "user", "assistant"],
				);
				assert.deepEqual(secondMsgs[3].message.content, [
					{ type: "thinking", thinking: "Finished reasoning." },
					{ type: "text", text: "Complete final reply." },
				]);

				const remote = normalizeLiveStatus({
					cid: "c_partial",
					running: false,
					phase: "idle",
					turns_count: 2,
					latest_rid: "r_2",
					latest_rcid: "rc_2",
				});
				const updated = applyRemoteStatus(createIdleUiState("c_partial", "s1"), remote, 1000);
				assert.equal(updated.latestRid, "r_2");
				assert.equal(updated.latestRcid, "rc_2");

				const nextRemote = normalizeLiveStatus({
					cid: "c_partial",
					running: true,
					phase: "thinking",
					turns_count: 3,
					latest_rid: "r_3",
					latest_rcid: "",
				});
				const resetRcidState = applyRemoteStatus(updated, nextRemote, 2000);
				assert.equal(resetRcidState.latestRid, "r_3");
				assert.equal(resetRcidState.latestRcid, "");
			},
		);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("web-chats onLocalSessionDeleted sends DELETE with title for fresh gemini-web:run sessions and skips non-web sessions", async () => {
	const dir = mkdtempSync(join(tmpdir(), "gw-wc-fresh-del-"));
	const received = [];
	try {
		await withHttpServer(
			(req, res) => {
				const url = new URL(req.url ?? "/", "http://127.0.0.1");
				if (req.method === "DELETE") {
					received.push({ pathname: url.pathname, title: url.searchParams.get("title") });
					res.writeHead(404, { "Content-Type": "application/json" });
					res.end(JSON.stringify({ detail: "not found" }));
					return;
				}
				res.writeHead(404);
				res.end();
			},
			async (baseUrl) => {
				const bridge = createGeminiWebChatBridge({
					getAgentDir: () => dir,
					getBaseUrl: () => baseUrl,
					getApiKey: async () => undefined,
					getFingerprint: () => "fp-fresh",
				});

				// 1. Fresh session file still present on disk (e.g., current-session delete before cleanup).
				const freshFile = join(dir, "fresh-run.jsonl");
				writeFileSync(
					freshFile,
					`${[
						JSON.stringify({ type: "session", version: 3, id: "s1", cwd: dir }),
						JSON.stringify({ type: "session_info", name: "Unsaved Chat" }),
						JSON.stringify({
							type: "custom",
							customType: "gemini-web:run",
							data: { version: 1, sessionId: "pi-gw-fresh-disk", updatedAt: 1 },
						}),
						JSON.stringify({
							type: "message",
							message: { role: "assistant", provider: "gemini-web", responseId: "pi-gw-resp-disk/1|fp" },
						}),
					].join("\n")}\n`,
				);
				await bridge.onLocalSessionDeleted(freshFile);
				assert.deepEqual(received, [
					{ pathname: "/v1/sessions/pi-gw-fresh-disk", title: "Unsaved Chat" },
					{ pathname: "/v1/sessions/pi-gw-resp-disk", title: "Unsaved Chat" },
				]);

				// 2. Deleted file with pre-extracted meta forwarded by session-mux.
				received.length = 0;
				await bridge.onLocalSessionDeleted(join(dir, "already-trashed.jsonl"), {
					title: "Trashed Chat",
					sessionIds: ["pi-gw-trashed-1"],
				});
				assert.deepEqual(received, [{ pathname: "/v1/sessions/pi-gw-trashed-1", title: "Trashed Chat" }]);

				// 3. Non-gemini-web session sends zero HTTP requests.
				received.length = 0;
				const plainFile = join(dir, "plain-agy.jsonl");
				writeFileSync(
					plainFile,
					`${[
						JSON.stringify({ type: "session", version: 3, id: "s2", cwd: dir }),
						JSON.stringify({ type: "session_info", name: "Normal Chat" }),
						JSON.stringify({
							type: "message",
							message: {
								role: "assistant",
								provider: "antigravity",
								responseId: "11111111-2222-4333-8444-555555555555/1.1",
							},
						}),
					].join("\n")}\n`,
				);
				await bridge.onLocalSessionDeleted(plainFile);
				assert.deepEqual(received, []);
			},
		);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("live-pane web delta sync forwards account, recovers user+assistant turns, preserves session reuse, and /gw chats materializes", async () => {
	const statusUrls = [];
	const txUrls = [];
	const chatListUrls = [];
	const putBodies = [];
	const remoteTurns = [
		{ ordinal: 1, role: "user", text: "Turn 1 from Pi" },
		{ ordinal: 2, role: "assistant", text: "Reply 1", rid: "r_d1", rcid: "rc_d1" },
		{ ordinal: 3, role: "user", text: "Follow-up typed in Firefox" },
		{ ordinal: 4, role: "assistant", text: "Reply 2 from web", rid: "r_d2", rcid: "rc_d2" },
	];

	await withHttpServer(
		(req, res) => {
			const url = new URL(req.url ?? "/", "http://127.0.0.1");
			if (req.method === "GET" && url.pathname === "/v1/chats") {
				chatListUrls.push(req.url ?? "");
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						account: null,
						accounts: [0, 1],
						cached: false,
						chats: [
							{
								cid: "c_delta_u1",
								title: "Delta Sync Chat",
								account: 1,
								model: "carbon",
								timestamp: 1700005000,
								is_pinned: false,
								in_progress: false,
							},
						],
					}),
				);
				return;
			}
			if (req.method === "GET" && url.pathname === "/v1/chats/status") {
				statusUrls.push(req.url ?? "");
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_delta_u1",
						running: false,
						phase: "idle",
						turns_count: 2,
						latest_rid: "r_d2",
						latest_rcid: "rc_d2",
					}),
				);
				return;
			}
			if (req.method === "GET" && url.pathname === "/v1/chats/c_delta_u1") {
				txUrls.push(req.url ?? "");
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_delta_u1",
						account: 1,
						title: "Delta Sync Chat",
						model: "carbon",
						total_turns: remoteTurns.length,
						turns: remoteTurns,
					}),
				);
				return;
			}
			if (req.method === "PUT" && url.pathname.startsWith("/v1/sessions/")) {
				let raw = "";
				req.on("data", (chunk) => {
					raw += chunk;
				});
				req.on("end", () => {
					putBodies.push(JSON.parse(raw));
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(JSON.stringify({ ok: true }));
				});
				return;
			}
			res.writeHead(404);
			res.end();
		},
		async (baseUrl) => {
			const h = createRecoveryTestHarness(baseUrl);
			try {
				const bindingDir = h.dir;
				writeWebChatBindings(bindingDir, {
					"1:c_delta_u1": {
						cid: "c_delta_u1",
						account: 1,
						sessionId: "pi-gw-delta-1",
						sessionFile: join(bindingDir, "delta.jsonl"),
						cwd: bindingDir,
						title: "Delta Sync Chat",
						model: "carbon",
						lastRemoteOrdinal: 1,
						lastRid: "r_d1",
						lastRcid: "rc_d1",
						lastUserText: "Turn 1 from Pi",
						lastAssistantText: "Reply 1",
						updatedAt: 1700005000000,
					},
				});
				// Bind latestCtx cleanly before testing the gemini-web:reconcile event path.
				h.setBranch([]);
				await h.emitEvent("session_start");

				// Simulate materialized branch currently viewing another provider model.
				h.ctx.model = { provider: "antigravity", id: "gemini-4-hydrogen" };
				h.setBranch([
					{ type: "message", message: { role: "user", content: "Turn 1 from Pi" } },
					{
						type: "message",
						message: {
							role: "assistant",
							provider: PROVIDER,
							stopReason: "stop",
							responseId: "pi-gw-delta-1/1|fp-d",
							content: [{ type: "text", text: "Reply 1" }],
						},
					},
					{
						type: "custom",
						customType: WEB_CHAT_BINDING_CUSTOM_TYPE,
						data: {
							cid: "c_delta_u1",
							account: 1,
							sessionId: "pi-gw-delta-1",
							inProgressOnOpen: false,
						},
					},
				]);

				h.pi.events.emit("gemini-web:reconcile");
				const gotPair = await waitForCondition(() => h.sentMessages.length === 2);
				assert.equal(gotPair, true);
				assert.ok(statusUrls.some((u) => u.includes("account=1")));
				assert.ok(
					txUrls.some((u) => u.includes("tail=80") && u.includes("account=1") && !u.includes("role=assistant")),
				);
				assert.equal(h.sentMessages[0].msg.details?.role, "user");
				assert.equal(h.sentMessages[0].msg.content, "Follow-up typed in Firefox");
				assert.equal(h.sentMessages[1].msg.details?.role, undefined);
				assert.equal(h.sentMessages[1].msg.content, "Reply 2 from web");

				const updatedBinding = findBindingBySessionId(bindingDir, "pi-gw-delta-1");
				assert.equal(updatedBinding?.lastRid, "r_d2");
				assert.equal(updatedBinding?.lastRcid, "rc_d2");
				assert.equal(updatedBinding?.lastRemoteOrdinal, 2);

				// Ensure planTasksTurn keeps reusing pi-gw-delta-1 after recovered (user, assistant) pair.
				const reusePlan = planTasksTurn({
					messages: [
						{ role: "user", content: "Turn 1 from Pi" },
						{ role: "assistant", provider: PROVIDER, responseId: "pi-gw-delta-1/1|fp-d", content: "Reply 1" },
						{
							role: "custom",
							customType: "gemini-web:recovered",
							content: "Follow-up typed in Firefox",
							details: { role: "user", sessionId: "pi-gw-delta-1", anchor: "pi-gw-delta-1/1|fp-d" },
						},
						{
							role: "custom",
							customType: "gemini-web:recovered",
							content: "Reply 2 from web",
							details: { sessionId: "pi-gw-delta-1", anchor: "pi-gw-delta-1/1|fp-d" },
						},
						{ role: "user", content: "Turn 3 from Pi" },
					],
					configFingerprint: "fp-d",
				});
				assert.equal(reusePlan.reused, true);
				assert.equal(reusePlan.sessionId, "pi-gw-delta-1");
				assert.deepEqual(
					reusePlan.requestMessages.map((m) => [m.role, m.content]),
					[
						["user", "Turn 1 from Pi"],
						["assistant", "Reply 1"],
						["user", "Follow-up typed in Firefox"],
						["assistant", "Reply 2 from web"],
						["user", "Turn 3 from Pi"],
					],
				);

				// Verify /gw chats sends all_accounts=true and materializes + calls switchSession instead of newSession.
				const switchedFiles = [];
				let newSessionCalls = 0;
				const gwCmd = h.commands.get("gw");
				assert.ok(gwCmd);
				await gwCmd.handler("chats", {
					...h.ctx,
					cwd: h.dir,
					hasUI: true,
					ui: {
						...h.ctx.ui,
						select: async (_title, labels) => labels[0],
					},
					newSession: async () => {
						newSessionCalls += 1;
					},
					switchSession: async (path) => {
						switchedFiles.push(path);
					},
				});
				assert.ok(chatListUrls.some((u) => u.includes("all_accounts=true")));
				assert.equal(newSessionCalls, 0);
				assert.equal(switchedFiles.length, 1);
				assert.ok(existsSync(switchedFiles[0]));
				assert.equal(putBodies.length, 1);
				assert.equal(putBodies[0].account, 1);
				assert.equal(putBodies[0].mode, "tasks");
				rmSync(switchedFiles[0], { force: true });
			} finally {
				await h.cleanup();
			}
		},
	);
});

test("web-chats listChats inherits top-level account on single-account responses omitting per-item account", async () => {
	const dir = mkdtempSync(join(tmpdir(), "gw-wc-acct-fallback-"));
	try {
		await withHttpServer(
			(req, res) => {
				const url = new URL(req.url ?? "/", "http://127.0.0.1");
				if (req.method === "GET" && url.pathname === "/v1/chats") {
					res.writeHead(200, { "Content-Type": "application/json" });
					res.end(
						JSON.stringify({
							account: 1,
							cached: false,
							chats: [
								{
									cid: "c_u1_only",
									title: "U1 Single Account",
									timestamp: 1700006000,
									is_pinned: false,
									web_url: "https://gemini.google.com/u/1/app/u1_only",
								},
							],
						}),
					);
					return;
				}
				res.writeHead(404);
				res.end();
			},
			async (baseUrl) => {
				const bridge = createGeminiWebChatBridge({
					getAgentDir: () => dir,
					getBaseUrl: () => baseUrl,
					getApiKey: async () => undefined,
					getFingerprint: () => "fp-acct",
				});
				const res = await bridge.listChats({ account: 1, refresh: true });
				assert.equal(res.items.length, 1);
				assert.equal(res.items[0].cid, "c_u1_only");
				assert.equal(res.items[0].account, 1);
			},
		);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("isActionCardConfirmationStub and planTranscriptRecovery skip pure confirmation stubs while advancing latestRid", () => {
	const stubWithCount = [
		"Are you sure you want to proceed with this action?",
		"",
		"http://googleusercontent.com/action_card_content/130a30fe-18f2-4186-b218-1bf63348babb",
		"",
		"[Auto-allowed action #1]",
	].join("\n");
	const stubNoCount =
		"Are you sure you want to proceed with this action?\n\nhttps://googleusercontent.com/action_card_content/abc_123-def";
	const realReplyWithUrl = [
		"Here is the summary you asked for:",
		"",
		"http://googleusercontent.com/action_card_content/130a30fe-18f2-4186-b218-1bf63348babb",
	].join("\n");

	assert.equal(isActionCardConfirmationStub(stubWithCount), true);
	assert.equal(isActionCardConfirmationStub(stubNoCount), true);
	assert.equal(isActionCardConfirmationStub(realReplyWithUrl), false);
	assert.equal(isActionCardConfirmationStub("Are you sure you want to proceed with this action?"), false);

	const planOnlyStub = planTranscriptRecovery({
		remoteTurns: [
			{ role: "user", text: "Run it", thoughts: "", rid: "", rcid: "", ordinal: 1 },
			{ role: "assistant", text: stubWithCount, thoughts: "", rid: "r_stub_1", rcid: "rc_stub_1", ordinal: 2 },
		],
		localAssistantTexts: [],
	});
	assert.equal(planOnlyStub.kind, "none");
	assert.equal(planOnlyStub.turns.length, 0);
	assert.equal(planOnlyStub.latestRid, "r_stub_1");

	const planMixed = planTranscriptRecovery({
		remoteTurns: [
			{ role: "user", text: "Run summary", thoughts: "", rid: "", rcid: "", ordinal: 1 },
			{ role: "assistant", text: stubNoCount, thoughts: "", rid: "r_stub_2", rcid: "", ordinal: 2 },
			{ role: "assistant", text: realReplyWithUrl, thoughts: "", rid: "r_real_1", rcid: "rc_1", ordinal: 3 },
		],
		localAssistantTexts: [],
	});
	assert.equal(planMixed.kind, "recovered");
	assert.equal(planMixed.turns.length, 1);
	assert.equal(planMixed.turns[0].rid, "r_real_1");
	assert.equal(planMixed.turns[0].userText, "Run summary");
});

test("renderRecoveredGeminiWebMessage renders Markdown with stub and real Pi theme, user bubbles, and collapsed stubs", () => {
	const gfm = [
		"## Heading Here",
		"",
		"Use **bold** and `code`.",
		"",
		"| **col** | **val** |",
		"| --- | --- |",
		"| a | 1 |",
		"",
		"```ts",
		"const x = 1;",
		"```",
	].join("\n");

	const mockTheme = {
		fg: (_color, text) => text,
		bg: (_color, text) => text,
		bold: (text) => text,
	};

	const mockRendered = renderRecoveredGeminiWebMessage(
		{ content: gfm, details: { cid: "c_fmt", source: "chat" } },
		{ expanded: true, outputPad: 1 },
		mockTheme,
	)
		.render(80)
		.join("\n");
	assert.equal(mockRendered.includes("## Heading Here"), false);
	assert.equal(mockRendered.includes("**bold**"), false);
	assert.ok(mockRendered.includes("Heading Here"));
	assert.ok(mockRendered.includes("bold"));
	assert.ok(mockRendered.includes("const x = 1;"));
	assert.ok(mockRendered.includes("│"));

	initTheme("dark");
	const piTheme = globalThis[Symbol.for("@earendil-works/pi-coding-agent:theme")];
	assert.ok(piTheme);
	const customBgAnsi = piTheme.getBgAnsi("customMessageBg");
	const userBgAnsi = piTheme.getBgAnsi("userMessageBg");

	const assistantLines = renderRecoveredGeminiWebMessage(
		{ content: gfm, details: { cid: "c_real", source: "chat" } },
		{ expanded: true, outputPad: 1 },
		piTheme,
	).render(90);
	const assistantRaw = assistantLines.join("\n");
	const assistantPlain = stripTerminalAnsi(assistantRaw);
	assert.equal(assistantRaw.includes(customBgAnsi), false);
	assert.ok(assistantRaw.includes("\x1b["));
	assert.equal(assistantPlain.includes("**bold**"), false);
	assert.equal(assistantPlain.includes("## Heading Here"), false);
	assert.ok(assistantPlain.includes("Heading Here"));
	assert.ok(assistantPlain.includes("const x = 1;"));

	const userLines = renderRecoveredGeminiWebMessage(
		{ content: "Hello from browser", details: { cid: "c_real", role: "user" } },
		{ expanded: true, outputPad: 1 },
		piTheme,
	).render(90);
	const userRaw = userLines.join("\n");
	assert.ok(userRaw.includes("Gemini Web user prompt"));
	assert.ok(userRaw.includes(userBgAnsi));

	const stubLines = renderRecoveredGeminiWebMessage(
		{
			content:
				"Are you sure you want to proceed with this action?\n\nhttp://googleusercontent.com/action_card_content/130a30fe-18f2-4186-b218-1bf63348babb",
			details: { cid: "c_real", source: "chat" },
		},
		{ expanded: true, outputPad: 1 },
		piTheme,
	).render(90);
	assert.equal(stubLines.length, 1);
	assert.equal(stripTerminalAnsi(stubLines[0]).trim(), "· Gemini Web auto-allowed action");
});

test("GeminiWebActionBar renders chips at wide width, drops trailing chips cleanly when narrow, and hit-tests clicks", () => {
	const clicked = [];
	const bar = new GeminiWebActionBar({
		getTheme: () => ({ appearance: "dark" }),
		getState: () => ({ running: false, syncing: false, hasChat: true }),
		onAction: (action) => clicked.push(action),
	});

	const wide = bar.render(100);
	assert.equal(wide.length, 1);
	const widePlain = stripTerminalAnsi(wide[0]);
	assert.ok(visibleWidth(widePlain) <= 100);
	for (const label of ["Reload", "Status", "Chats", "Open", "Save", "Config", "Alt+Space"]) {
		assert.ok(widePlain.includes(label), `missing ${label} in "${widePlain}"`);
	}

	const reloadCol = widePlain.indexOf("[r] Reload");
	const statusCol = widePlain.indexOf("[t] Status");
	const configCol = widePlain.indexOf("[g] Config");
	assert.ok(reloadCol >= 0 && statusCol > reloadCol && configCol > statusCol);

	assert.deepEqual(bar.handleMouse({ type: "click", button: "left", x: reloadCol + 1, y: 0, clickCount: 1 }), {
		handled: true,
		render: true,
	});
	assert.deepEqual(bar.handleMouse({ type: "click", button: "left", x: configCol + 2, y: 0, clickCount: 1 }), {
		handled: true,
		render: true,
	});
	// Right-click and miss coordinates return undefined
	assert.equal(bar.handleMouse({ type: "click", button: "right", x: reloadCol + 1, y: 0, clickCount: 1 }), undefined);
	assert.equal(bar.handleMouse({ type: "click", button: "left", x: 0, y: 0, clickCount: 1 }), undefined);
	assert.equal(bar.handleMouse({ type: "click", button: "left", x: reloadCol + 1, y: 1, clickCount: 1 }), undefined);
	assert.deepEqual(clicked, ["reload", "config"]);

	const narrow = bar.render(44);
	assert.equal(narrow.length, 1);
	const narrowPlain = stripTerminalAnsi(narrow[0]);
	assert.ok(visibleWidth(narrowPlain) <= 44);
	assert.ok(narrowPlain.includes("[r] Reload"));
	assert.equal(narrowPlain.includes("Config"), false);
	// Previously visible [g] Config hitbox must no longer fire after narrow render
	assert.equal(bar.handleMouse({ type: "click", button: "left", x: configCol + 2, y: 0, clickCount: 1 }), undefined);
});

test("geminiWebExtension mounts action bar in TUI, handles /gw sync, /gw reload, Alt+R, gemini-web:action, and non-bound user prompts", async () => {
	const statusUrls = [];
	const txUrls = [];
	let remoteTurns = [
		{ role: "user", text: "Turn 1 from Pi", thoughts: "", rid: "", rcid: "", ordinal: 1 },
		{ role: "assistant", text: "Reply 1 from Pi", thoughts: "", rid: "r_nb_1", rcid: "rc_nb_1", ordinal: 2 },
	];

	await withHttpServer(
		(req, res) => {
			const url = new URL(req.url ?? "/", "http://127.0.0.1");
			if (req.method === "GET" && url.pathname === "/v1/models") {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(JSON.stringify({ data: [{ id: "carbon:tasks", display_name: "Carbon" }] }));
				return;
			}
			if (req.method === "GET" && url.pathname === "/v1/chats/status") {
				statusUrls.push(req.url);
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_nb_1",
						running: false,
						phase: "idle",
						turns_count: Math.floor(remoteTurns.length / 2),
						latest_rid: remoteTurns.at(-1)?.rid ?? "",
					}),
				);
				return;
			}
			if (req.method === "GET" && url.pathname === "/v1/chats/c_nb_1") {
				txUrls.push(req.url);
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_nb_1",
						turns: remoteTurns,
						total_turns: Math.floor(remoteTurns.length / 2),
					}),
				);
				return;
			}
			res.writeHead(404);
			res.end();
		},
		async (baseUrl) => {
			const h = createRecoveryTestHarness(baseUrl);
			try {
				h.ctx.mode = "tui";
				h.setBranch([
					{ type: "message", message: { role: "user", content: "Turn 1 from Pi" } },
					{
						type: "message",
						message: {
							role: "assistant",
							provider: PROVIDER,
							stopReason: "stop",
							responseId: "pi-gw-nb/1|fp-nb",
							content: [{ type: "text", text: "Reply 1 from Pi" }],
						},
					},
					{
						type: "custom",
						customType: "gemini-web:run",
						data: {
							version: 1,
							sessionId: "pi-gw-nb",
							turn: 1,
							cid: "c_nb_1",
							lastReconciledRid: "r_nb_1",
							updatedAt: 1700000000000,
						},
					},
				]);

				await h.emitEvent("session_start");
				const mounted = h.widgetCalls.some((w) => w.key === "gemini-web-actions" && typeof w.lines === "function");
				assert.equal(mounted, true);

				// Up-to-date sync via /gw sync notifies cleanly and fetches role-tagged turns (no role=assistant filter)
				await h.commands.get("gw").handler("sync", h.ctx);
				assert.ok(h.notifyCalls.some((n) => n.msg === "Gemini Web chat is already up to date."));
				assert.ok(txUrls.some((u) => !u.includes("role=assistant")));

				// Browser adds a new user+assistant exchange; /gw reload syncs both and notifies count
				remoteTurns = [
					...remoteTurns,
					{ role: "user", text: "Browser follow-up", thoughts: "", rid: "", rcid: "", ordinal: 3 },
					{ role: "assistant", text: "Browser reply", thoughts: "", rid: "r_nb_2", rcid: "rc_nb_2", ordinal: 4 },
				];
				h.notifyCalls.length = 0;
				await h.commands.get("gw").handler("reload", h.ctx);
				assert.ok(
					h.sentMessages.some((m) => m.msg.details?.role === "user" && m.msg.content === "Browser follow-up"),
				);
				assert.ok(h.sentMessages.some((m) => !m.msg.details?.role && m.msg.content === "Browser reply"));
				assert.ok(h.notifyCalls.some((n) => n.msg === "Synced 1 new Gemini Web turn."));

				// Alt+R and gemini-web:action reload report up to date
				h.notifyCalls.length = 0;
				await h.shortcuts.get("alt+r").handler(h.ctx);
				assert.ok(h.notifyCalls.some((n) => n.msg === "Gemini Web chat is already up to date."));

				h.notifyCalls.length = 0;
				h.pi.events.emit("gemini-web:action", { action: "reload" });
				const gotActionToast = await waitForCondition(() =>
					h.notifyCalls.some((n) => n.msg === "Gemini Web chat is already up to date."),
				);
				assert.equal(gotActionToast, true);

				// Switch to antigravity -> action bar unmounts and Alt+R no-ops on unbound branch
				h.ctx.model = { provider: "antigravity", id: "gemini-4-hydrogen" };
				await h.emitEvent("model_select", { source: "picker", model: h.ctx.model });
				assert.equal(h.widgetCalls.filter((w) => w.key === "gemini-web-actions").at(-1)?.lines, undefined);
				h.setBranch([]);
				h.notifyCalls.length = 0;
				await h.shortcuts.get("alt+r").handler(h.ctx);
				assert.equal(h.notifyCalls.length, 0);

				// Bound status check forwards account=1
				h.ctx.model = { provider: PROVIDER, id: "carbon:tasks", api: "gemini-web-tasks" };
				h.setBranch([
					{
						type: "custom",
						customType: WEB_CHAT_BINDING_CUSTOM_TYPE,
						data: { cid: "c_nb_1", account: 1, sessionId: "pi-gw-nb", inProgressOnOpen: false },
					},
				]);
				statusUrls.length = 0;
				await h.commands.get("gemini-web-status").handler("", h.ctx);
				assert.ok(statusUrls.some((u) => u.includes("account=1")));

				// Shutdown clears action bar widget too
				await h.emitEvent("model_select", { source: "picker", model: h.ctx.model });
				await h.emitEvent("session_shutdown");
				assert.equal(h.widgetCalls.filter((w) => w.key === "gemini-web-actions").at(-1)?.lines, undefined);
			} finally {
				await h.cleanup();
			}
		},
	);
});
