import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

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
import { formatAnchor, parseAnchor, planTasksTurn } from "../session.ts";
import { streamGeminiWebTasks } from "../stream.ts";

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

	const parsed = parseTasksModelsResponse(
		{
			data: [
				{ id: "carbon", display_name: "Gemini 4 Carbon" },
				{ id: "carbon:tasks", display_name: "Gemini 4 Carbon" },
				{ id: "carbon:tasks", display_name: "Duplicate" },
				{ id: "neon:tasks", display_name: "Gemini 4 Neon (Tasks)" },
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
			{ id: "u2/auto:tasks", name: "u2/auto (Tasks)", baseUrl: "http://127.0.0.1:8788", reasoning: false },
		],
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
