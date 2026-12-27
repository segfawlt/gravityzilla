import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { resetAcpBridgeState } from "../../_shared/acp-bridge.ts";
import { formatCompactedContext } from "../../_shared/compact-state.ts";
import {
	AGY_ALIASES,
	AutoCompactTracker,
	AutoModeEnforcer,
	buildDeferredUserMessageContent,
	classifyModeCommand,
	DEFAULT_THRESHOLD_TOKENS,
	didLastCompactTurnSucceed,
	extractAssistantTotalTokens,
	formatAliasMessage,
	formatTokenCount,
	isPostCompactStaleUsage,
	loadConfig,
	parseModeCommand,
	parseThreshold,
	saveConfig,
	wasLastUserMessageCompact,
} from "../helpers.ts";
import agyHelpersExtension from "../index.ts";

test("formatAliasMessage formats bare and argumented slash commands including /pstack", () => {
	assert.ok("pstack" in AGY_ALIASES);
	assert.equal(formatAliasMessage("pstack"), "/pstack");
	assert.equal(formatAliasMessage("pstack", "off"), "/pstack off");
	assert.equal(formatAliasMessage("pstack", "  fix flaky test  "), "/pstack fix flaky test");
	assert.equal(formatAliasMessage("swarm"), "/swarm");
	assert.equal(formatAliasMessage("swarm", "   "), "/swarm");
	assert.equal(formatAliasMessage("swarm", "  build api  "), "/swarm build api");
	assert.equal(formatAliasMessage("boost", "fix auth"), "/boost fix auth");
	assert.equal(formatAliasMessage("teamwork", "ship feature"), "/teamwork ship feature");
});

test("parseThreshold and formatTokenCount validate bounds and suffixes", () => {
	assert.equal(parseThreshold("300k"), 300_000);
	assert.equal(parseThreshold("0.3m"), 300_000);
	assert.equal(parseThreshold("250000"), 250_000);
	assert.equal(parseThreshold("10k"), null); // below 50k min
	assert.equal(parseThreshold("2m"), null); // above 950k max
	assert.equal(parseThreshold("abc"), null);

	assert.equal(formatTokenCount(300_000), "300k");
	assert.equal(formatTokenCount(1_048_576), "1.0M");
});

test("wasLastUserMessageCompact detects /compact and /agy compact", () => {
	assert.equal(
		wasLastUserMessageCompact([
			{ type: "message", message: { role: "user", content: "hello" } },
			{ type: "message", message: { role: "assistant", content: [{ type: "text", text: "hi" }] } },
		]),
		false,
	);
	assert.equal(
		wasLastUserMessageCompact([
			{ type: "message", message: { role: "user", content: [{ type: "text", text: "/compact" }] } },
			{ type: "message", message: { role: "assistant", content: [{ type: "text", text: "compacted" }] } },
		]),
		true,
	);
	assert.equal(
		wasLastUserMessageCompact([
			{ type: "message", message: { role: "user", content: "/agy compact focus on tests" } },
		]),
		true,
	);
});

test("loadConfig and saveConfig persist and recover safely", () => {
	const dir = mkdtempSync(join(tmpdir(), "agy-autocompact-"));
	try {
		const file = join(dir, "agy-autocompact.json");
		assert.deepEqual(loadConfig(file), { enabled: true, thresholdTokens: DEFAULT_THRESHOLD_TOKENS });

		saveConfig(file, { enabled: false, thresholdTokens: 250_000 });
		assert.deepEqual(loadConfig(file), { enabled: false, thresholdTokens: 250_000 });

		writeFileSync(file, "{broken json", "utf8");
		assert.deepEqual(loadConfig(file), { enabled: true, thresholdTokens: DEFAULT_THRESHOLD_TOKENS });
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("AutoCompactTracker defers to pre-prompt checks, respects post-compact stale/cooldown/hysteresis, and re-arms", () => {
	const t = new AutoCompactTracker();
	const check = (overrides = {}) =>
		t.shouldCompactBeforePrompt({
			enabled: true,
			isAgy: true,
			tokens: 290_000,
			threshold: 300_000,
			isCompactInput: false,
			isPostCompactStale: false,
			...overrides,
		});

	// Disabled or non-antigravity
	assert.deepEqual(check({ enabled: false, tokens: 400_000 }), { trigger: false, reason: "disabled_or_non_agy" });
	assert.deepEqual(check({ isAgy: false, tokens: 400_000 }), { trigger: false, reason: "disabled_or_non_agy" });

	// Below threshold
	assert.deepEqual(check({ tokens: 290_000 }), { trigger: false, reason: "below_threshold" });

	// At/above threshold -> pure check returns true repeatedly until markTriggered()
	assert.deepEqual(check({ tokens: 305_000 }), { trigger: true, reason: "threshold_reached" });
	assert.deepEqual(check({ tokens: 305_000 }), { trigger: true, reason: "threshold_reached" });

	// Manual /compact command or stale post-compact usage never re-triggers
	assert.deepEqual(check({ tokens: 305_000, isCompactInput: true }), { trigger: false, reason: "compact_command" });
	assert.deepEqual(check({ tokens: 305_000, isPostCompactStale: true }), { trigger: false, reason: "post_compact" });

	// In-flight once started
	t.markTriggered();
	assert.deepEqual(check({ tokens: 305_000 }), { trigger: false, reason: "in_flight" });

	// Normal post-compact path: mid-turn below-threshold drop clears cooldown & hysteresis immediately,
	// so even if the same turn climbs back above 300k, the next prompt compacts before running.
	t.onCompactTurnEnd();
	assert.deepEqual(check({ tokens: 350_000 }), { trigger: false, reason: "cooldown" });
	t.noteObservedBelowThreshold();
	t.onNonCompactAgentEnd({ tokens: 340_000, threshold: 300_000 });
	assert.deepEqual(check({ tokens: 340_000 }), { trigger: true, reason: "threshold_reached" });

	// Failure / no-shrink path: /compact ends above threshold -> cooldown (2 turns), then hysteresis (+50k)
	t.reset();
	t.markTriggered();
	t.onCompactTurnEnd();
	assert.deepEqual(check({ tokens: 350_000 }), { trigger: false, reason: "cooldown" });

	// 1st non-compact turn ends at 350k -> records baseline, userTurnsSinceCompact becomes 1 (still cooldown)
	t.onNonCompactAgentEnd({ tokens: 350_000, threshold: 300_000 });
	assert.deepEqual(check({ tokens: 370_000 }), { trigger: false, reason: "cooldown" });

	// 2nd non-compact turn ends at 370k -> userTurnsSinceCompact becomes 2, < 350k + 50k -> hysteresis
	t.onNonCompactAgentEnd({ tokens: 370_000, threshold: 300_000 });
	assert.deepEqual(check({ tokens: 370_000 }), { trigger: false, reason: "hysteresis" });

	// Growth >= +50k -> triggers again
	assert.deepEqual(check({ tokens: 405_000 }), { trigger: true, reason: "threshold_reached" });
});

test("buildDeferredUserMessageContent and extractAssistantTotalTokens normalize deferred prompts and usage", () => {
	assert.equal(buildDeferredUserMessageContent("hello"), "hello");
	assert.equal(buildDeferredUserMessageContent("hello", []), "hello");
	const img = { type: "image", data: "YWJj", mimeType: "image/png" };
	assert.deepEqual(buildDeferredUserMessageContent("look", [img]), [{ type: "text", text: "look" }, img]);

	assert.equal(
		extractAssistantTotalTokens({
			role: "assistant",
			stopReason: "toolUse",
			usage: { totalTokens: 25_000, input: 10, output: 5, cacheRead: 0, cacheWrite: 0 },
		}),
		25_000,
	);
	assert.equal(
		extractAssistantTotalTokens({
			role: "assistant",
			stopReason: "stop",
			usage: { totalTokens: 0, input: 1200, output: 300, cacheRead: 500, cacheWrite: 0 },
		}),
		2000,
	);
	assert.equal(
		extractAssistantTotalTokens({
			role: "assistant",
			stopReason: "error",
			usage: { totalTokens: 50_000 },
		}),
		null,
	);
	assert.equal(
		extractAssistantTotalTokens({
			role: "assistant",
			stopReason: "aborted",
			usage: { totalTokens: 50_000 },
		}),
		null,
	);
	assert.equal(
		extractAssistantTotalTokens({
			role: "assistant",
			stopReason: "stop",
			usage: { totalTokens: 0, input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
		}),
		null,
	);
	assert.equal(extractAssistantTotalTokens({ role: "user", content: "hi" }), null);
});

test("classifyModeCommand accepts only empty or auto and rejects other modes", () => {
	assert.equal(classifyModeCommand(undefined), "locked_auto");
	assert.equal(classifyModeCommand(""), "locked_auto");
	assert.equal(classifyModeCommand("   "), "locked_auto");
	assert.equal(classifyModeCommand("auto"), "locked_auto");
	assert.equal(classifyModeCommand("  AUTO "), "locked_auto");
	assert.equal(classifyModeCommand("default"), "rejected");
	assert.equal(classifyModeCommand("plan"), "rejected");
	assert.equal(classifyModeCommand("accept-edits"), "rejected");
});

test("AutoModeEnforcer initializes once per session and enforces auto on drift with cooldown and retry cap", () => {
	const enforcer = new AutoModeEnforcer({ cooldownMs: 2000, maxRetries: 3 });

	// Non-TUI or non-antigravity never initializes
	assert.equal(enforcer.shouldInit({ mode: "print", isAgy: true, now: 1000 }), false);
	assert.equal(enforcer.shouldInit({ mode: "tui", isAgy: false, now: 1000 }), false);

	// TUI + antigravity initializes once; if flagMode is already auto, marks initialized without sending
	assert.equal(enforcer.shouldInit({ mode: "tui", isAgy: true, flagMode: "auto", now: 1000 }), false);
	assert.equal(enforcer.shouldInit({ mode: "tui", isAgy: true, flagMode: "plan", now: 1500 }), false);

	// Reset and initialize with non-auto flag (or undefined) -> triggers attempt 1
	enforcer.resetSession();
	assert.equal(enforcer.shouldInit({ mode: "tui", isAgy: true, flagMode: "default", now: 1000 }), true);
	assert.equal(enforcer.shouldInit({ mode: "tui", isAgy: true, flagMode: "default", now: 5000 }), false);

	// Drift within cooldown is suppressed; after cooldown triggers attempt 2
	assert.equal(enforcer.shouldCorrectDrift({ mode: "tui", isAgy: true, observedMode: "default", now: 2000 }), false);
	assert.equal(enforcer.shouldCorrectDrift({ mode: "tui", isAgy: true, observedMode: "default", now: 3000 }), true);

	// Attempt 3 succeeds after cooldown; attempt 4 hits maxRetries cap
	assert.equal(enforcer.shouldCorrectDrift({ mode: "tui", isAgy: true, observedMode: "plan", now: 5500 }), true);
	assert.equal(enforcer.shouldCorrectDrift({ mode: "tui", isAgy: true, observedMode: "plan", now: 9000 }), false);

	// Observing auto resets retry counter
	assert.equal(enforcer.shouldCorrectDrift({ mode: "tui", isAgy: true, observedMode: "auto", now: 9500 }), false);
	assert.equal(enforcer.shouldCorrectDrift({ mode: "tui", isAgy: true, observedMode: "default", now: 9600 }), true);
});

test("isPostCompactStaleUsage, didLastCompactTurnSucceed, and formatCompactedContext track post-compact meter state", () => {
	const user = (content) => ({ type: "message", message: { role: "user", content } });
	const asst = (stopReason, totalTokens) => ({
		type: "message",
		message: {
			role: "assistant",
			stopReason,
			content: [],
			usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens },
		},
	});

	// Normal pre-compact turn
	const preCompact = [user("build feature"), asst("stop", 368_371)];
	assert.equal(isPostCompactStaleUsage(preCompact), false);
	assert.equal(didLastCompactTurnSucceed(preCompact), false);

	// /compact in-flight (no assistant yet)
	const inFlight = [...preCompact, user([{ type: "text", text: "/compact" }])];
	assert.equal(isPostCompactStaleUsage(inFlight), false);
	assert.equal(didLastCompactTurnSucceed(inFlight), false);

	// /compact completed (stop, 410k summarization call total)
	const compacted = [...inFlight, asst("stop", 410_582)];
	assert.equal(isPostCompactStaleUsage(compacted), true);
	assert.equal(didLastCompactTurnSucceed(compacted), true);

	// Next user prompt queued before assistant reply -> stale stays true
	const nextPrompt = [...compacted, user("continue")];
	assert.equal(isPostCompactStaleUsage(nextPrompt), true);

	// Next assistant aborted -> stale stays true
	const nextAborted = [...nextPrompt, asst("aborted", 410_582)];
	assert.equal(isPostCompactStaleUsage(nextAborted), true);

	// Next assistant toolUse (24k) or stop (24k) -> stale flips to false
	assert.equal(isPostCompactStaleUsage([...nextAborted, user("continue"), asst("toolUse", 23_824)]), false);
	assert.equal(isPostCompactStaleUsage([...nextAborted, user("continue"), asst("stop", 24_100)]), false);

	// Failed /compact (error) or aborted /compact -> stale false, succeeded false
	assert.equal(isPostCompactStaleUsage([...inFlight, asst("error", 410_582)]), false);
	assert.equal(didLastCompactTurnSucceed([...inFlight, asst("error", 410_582)]), false);
	assert.equal(isPostCompactStaleUsage([...inFlight, asst("aborted", 410_582)]), false);
	assert.equal(didLastCompactTurnSucceed([...inFlight, asst("aborted", 410_582)]), false);

	// /agy compact with args
	const agyCompact = [...preCompact, user("/agy compact focus on tests"), asst("stop", 390_000)];
	assert.equal(isPostCompactStaleUsage(agyCompact), true);
	assert.equal(didLastCompactTurnSucceed(agyCompact), true);

	assert.equal(formatCompactedContext(300_000), "compacted (300k)");
	assert.equal(formatCompactedContext(1_000_000), "compacted (1M)");
});

function createHarness(opts = {}) {
	resetAcpBridgeState();
	const handlers = new Map();
	const commands = new Map();
	const eventListeners = new Map();
	const emitted = [];
	const sentUserMessages = [];
	const flags = new Map(Object.entries(opts.flags ?? {}));

	const pi = {
		events: {
			emit(channel, data) {
				emitted.push({ channel, data });
				for (const fn of eventListeners.get(channel) ?? []) {
					fn(data);
				}
			},
			on(channel, fn) {
				if (!eventListeners.has(channel)) eventListeners.set(channel, new Set());
				eventListeners.get(channel).add(fn);
				return () => eventListeners.get(channel)?.delete(fn);
			},
		},
		on(event, fn) {
			if (!handlers.has(event)) handlers.set(event, []);
			handlers.get(event).push(fn);
		},
		registerCommand(name, def) {
			commands.set(name, def);
		},
		getFlag(name) {
			return flags.get(name);
		},
		sendUserMessage(content, options) {
			sentUserMessages.push({ content, options });
		},
	};

	const notifications = [];
	const editorTexts = [];
	let branch = opts.branch ?? [];
	let tokens = opts.tokens ?? 100_000;
	let idle = opts.idle ?? true;
	let provider = opts.provider ?? "antigravity";

	const ctx = {
		mode: opts.mode ?? "tui",
		model: { provider, id: "gemini-4-neon" },
		isIdle: () => idle,
		hasPendingMessages: () => false,
		getContextUsage: () => (tokens == null ? undefined : { tokens }),
		sessionManager: {
			getBranch: () => branch,
		},
		ui: {
			notify(message, level) {
				notifications.push({ message, level });
			},
			setEditorText(text) {
				editorTexts.push(text);
			},
		},
	};

	agyHelpersExtension(pi);

	return {
		pi,
		commands,
		emitted,
		sentUserMessages,
		notifications,
		editorTexts,
		ctx,
		setBranch(next) {
			branch = next;
		},
		setTokens(next) {
			tokens = next;
		},
		setIdle(next) {
			idle = next;
		},
		setProvider(next) {
			provider = next;
			ctx.model = { provider: next, id: "gemini-4-neon" };
		},
		async trigger(eventName, eventPayload = {}) {
			for (const fn of handlers.get(eventName) ?? []) {
				const res = await fn(eventPayload, ctx);
				if (res !== undefined) return res;
			}
			return undefined;
		},
	};
}

test("parseModeCommand supports auto, plan, default, lock, unlock, and status", () => {
	assert.deepEqual(parseModeCommand(undefined), { kind: "status" });
	assert.deepEqual(parseModeCommand("status"), { kind: "status" });
	assert.deepEqual(parseModeCommand("plan"), { kind: "plan" });
	assert.deepEqual(parseModeCommand("AUTO"), { kind: "auto" });
	assert.deepEqual(parseModeCommand("default"), { kind: "default" });
	assert.deepEqual(parseModeCommand("lock"), { kind: "lock" });
	assert.deepEqual(parseModeCommand("unlock"), { kind: "unlock" });
	assert.deepEqual(parseModeCommand("bogus"), { kind: "invalid", raw: "bogus" });
});

test("S5: respects --agy-mode, avoids sending /agy mode auto on session_start, and supports lazy mode + /mode unlock/lock", async () => {
	const dir = mkdtempSync(join(tmpdir(), "agy-helpers-s5-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	try {
		process.env.PI_CODING_AGENT_DIR = dir;

		// 1. Default portable config (lock: false, no defaultMode): session_start sends no /agy mode and no acp:set-mode
		const hDefault = createHarness();
		await hDefault.trigger("session_start");
		assert.equal(hDefault.sentUserMessages.length, 0);
		assert.equal(hDefault.emitted.filter((e) => e.channel === "acp:set-mode").length, 0);

		// /mode plan works cleanly when unlocked
		await hDefault.commands.get("mode").handler("plan", hDefault.ctx);
		assert.deepEqual(
			hDefault.emitted.filter((e) => e.channel === "acp:set-mode").map((e) => e.data),
			[{ mode: "plan" }],
		);
		assert.equal(hDefault.sentUserMessages.length, 0);

		// /mode lock persists lock=true in pi-agy.json and rejects /mode plan until /mode unlock
		await hDefault.commands.get("mode").handler("lock", hDefault.ctx);
		const savedLocked = JSON.parse(readFileSync(join(dir, "pi-agy.json"), "utf8"));
		assert.equal(savedLocked.autoMode.lock, true);

		hDefault.emitted.length = 0;
		await hDefault.commands.get("mode").handler("plan", hDefault.ctx);
		assert.equal(hDefault.emitted.filter((e) => e.channel === "acp:set-mode").length, 0);
		assert.match(hDefault.notifications.at(-1)?.message ?? "", /locked to auto/i);

		await hDefault.commands.get("mode").handler("unlock", hDefault.ctx);
		await hDefault.commands.get("mode").handler("default", hDefault.ctx);
		assert.deepEqual(
			hDefault.emitted.filter((e) => e.channel === "acp:set-mode").map((e) => e.data),
			[{ mode: "default" }],
		);

		// When connected, /mode lock and /mode plan emit acp:set-mode without redundant sendUserMessage("/agy mode ...")
		hDefault.pi.events.emit("acp:state", { connected: true, cid: "cid-connected", mode: "default" });
		hDefault.emitted.length = 0;
		await hDefault.commands.get("mode").handler("plan", hDefault.ctx);
		assert.deepEqual(
			hDefault.emitted.filter((e) => e.channel === "acp:set-mode").map((e) => e.data),
			[{ mode: "plan" }],
		);
		assert.equal(hDefault.sentUserMessages.length, 0);
		hDefault.emitted.length = 0;
		await hDefault.commands.get("mode").handler("lock", hDefault.ctx);
		assert.deepEqual(
			hDefault.emitted.filter((e) => e.channel === "acp:set-mode").map((e) => e.data),
			[{ mode: "auto" }],
		);
		assert.equal(hDefault.sentUserMessages.length, 0);

		// 2. When autoMode.lock=true AND --agy-mode plan is passed: --agy-mode wins (no override emitted!)
		writeFileSync(
			join(dir, "pi-agy.json"),
			JSON.stringify({ autoMode: { lock: true, defaultMode: "auto" } }),
			"utf8",
		);
		const hFlag = createHarness({ flags: { "agy-mode": "plan" } });
		await hFlag.trigger("session_start");
		assert.equal(hFlag.sentUserMessages.length, 0);
		assert.equal(hFlag.emitted.filter((e) => e.channel === "acp:set-mode").length, 0);

		// 3. When autoMode.defaultMode="plan" and no --agy-mode flag: lazy acp:set-mode emitted without /agy user message
		writeFileSync(
			join(dir, "pi-agy.json"),
			JSON.stringify({ autoMode: { lock: false, defaultMode: "plan" } }),
			"utf8",
		);
		const hLazy = createHarness();
		await hLazy.trigger("session_start");
		assert.equal(hLazy.sentUserMessages.length, 0);
		assert.deepEqual(
			hLazy.emitted.filter((e) => e.channel === "acp:set-mode").map((e) => e.data),
			[{ mode: "plan" }],
		);
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		rmSync(dir, { recursive: true, force: true });
	}
});

test("L2: preserves deferred prompt+images across non-compact events, sends only in agent_end, emits autocompact:completed once, and recovers on failed compact", async () => {
	const dir = mkdtempSync(join(tmpdir(), "agy-helpers-l2-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	try {
		process.env.PI_CODING_AGENT_DIR = dir;
		// Legacy agy-autocompact.json fallback with lower threshold
		mkdirSync(dir, { recursive: true });
		writeFileSync(
			join(dir, "agy-autocompact.json"),
			JSON.stringify({ enabled: true, thresholdTokens: 100_000 }),
			"utf8",
		);

		const h = createHarness({ tokens: 150_000 });
		await h.trigger("session_start");

		const img = { type: "image", data: "Zm9v", mimeType: "image/png" };
		const inputRes = await h.trigger("input", {
			source: "interactive",
			text: "analyze screenshot",
			images: [img],
		});
		assert.deepEqual(inputRes, { action: "transform", text: "/compact", images: [] });

		// Non-compact before_agent_start must peek without dropping pendingDeferredPrompt
		await h.trigger("before_agent_start", { messageType: "custom", prompt: "ignored" });
		assert.equal(h.sentUserMessages.length, 0);

		// Compact before_agent_start matches, but must NOT send follow-up yet
		await h.trigger("before_agent_start", { messageType: "user", prompt: "/compact" });
		assert.equal(h.sentUserMessages.length, 0);

		const compactSuccessBranch = [
			{ type: "message", message: { role: "user", content: "/compact" } },
			{
				type: "message",
				message: { role: "assistant", stopReason: "stop", content: [], usage: { totalTokens: 150_000 } },
			},
		];
		h.setBranch(compactSuccessBranch);

		// turn_end must NOT emit autocompact:completed
		await h.trigger("turn_end", { message: compactSuccessBranch[1].message });
		assert.equal(h.emitted.filter((e) => e.channel === "autocompact:completed").length, 0);

		// agent_end emits autocompact:completed ONCE and sends deferred prompt + image
		await h.trigger("agent_end", {});
		assert.equal(h.emitted.filter((e) => e.channel === "autocompact:completed").length, 1);
		assert.equal(h.sentUserMessages.length, 1);
		assert.deepEqual(h.sentUserMessages[0].content, [{ type: "text", text: "analyze screenshot" }, img]);
		assert.equal(h.sentUserMessages[0].options.expandPromptTemplates, true);

		// Failed compact recovery: restores prompt to editor and does NOT auto-send
		const hFail = createHarness({ tokens: 150_000 });
		await hFail.trigger("session_start");
		await hFail.trigger("input", {
			source: "interactive",
			text: "do not lose me",
			images: [img],
		});
		await hFail.trigger("before_agent_start", { messageType: "user", prompt: "/compact" });

		const compactFailBranch = [
			{ type: "message", message: { role: "user", content: "/compact" } },
			{ type: "message", message: { role: "assistant", stopReason: "error", content: [] } },
		];
		hFail.setBranch(compactFailBranch);
		await hFail.trigger("turn_end", { message: compactFailBranch[1].message });
		await hFail.trigger("agent_end", {});

		assert.equal(hFail.emitted.filter((e) => e.channel === "autocompact:completed").length, 0);
		assert.equal(hFail.sentUserMessages.length, 0);
		assert.deepEqual(hFail.editorTexts, ["do not lose me"]);
		assert.match(hFail.notifications.at(-1)?.message ?? "", /Auto-compact failed/i);
		assert.ok(hFail.emitted.some((e) => e.channel === "acp:compact" && e.data?.action === "failed"));
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		rmSync(dir, { recursive: true, force: true });
	}
});

test("/autocompact reports Gemini Web manages memory on gemini-web provider", async () => {
	const dir = mkdtempSync(join(tmpdir(), "agy-helpers-gw-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	process.env.PI_CODING_AGENT_DIR = dir;
	try {
		const h = createHarness({ provider: "gemini-web", modelId: "carbon:tasks", tokens: 0 });
		const autocompact = h.commands.get("autocompact");
		assert.ok(autocompact);
		await autocompact.handler("", h.ctx);
		assert.equal(
			h.notifications.at(-1)?.message,
			"Gemini Web owns conversation memory (no Pi context meter or compaction).",
		);
		await autocompact.handler("status", h.ctx);
		assert.equal(
			h.notifications.at(-1)?.message,
			"Gemini Web owns conversation memory (no Pi context meter or compaction).",
		);
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		rmSync(dir, { recursive: true, force: true });
	}
});

async function waitFor(predicate, timeoutMs = 2000) {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		if (predicate()) return;
		await new Promise((resolve) => setTimeout(resolve, 20));
	}
	assert.equal(predicate(), true, `Timed out waiting after ${timeoutMs}ms`);
}

test("cross-session watcher syncs /autocompact and /mode lock without self-echo", async () => {
	const dir = mkdtempSync(join(tmpdir(), "agy-helpers-sync-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	process.env.PI_CODING_AGENT_DIR = dir;
	const a = createHarness({ tokens: 220_000 });
	const b = createHarness({ tokens: 220_000 });
	try {
		await a.trigger("session_start");
		await b.trigger("session_start");
		a.emitted.length = 0;
		b.emitted.length = 0;

		// Lower threshold in A -> B emits autocompact:changed + acp:compact once and triggers pre-prompt compact at 220k.
		await a.commands.get("autocompact").handler("200k", a.ctx);
		await waitFor(
			() =>
				b.emitted.some((e) => e.channel === "autocompact:changed" && e.data?.thresholdTokens === 200_000) &&
				b.emitted.some((e) => e.channel === "acp:compact" && e.data?.thresholdTokens === 200_000),
		);
		await new Promise((resolve) => setTimeout(resolve, 220));
		assert.equal(a.emitted.filter((e) => e.channel === "autocompact:changed").length, 1);
		assert.equal(a.emitted.filter((e) => e.channel === "acp:compact").length, 1);
		assert.equal(b.emitted.filter((e) => e.channel === "autocompact:changed").length, 1);
		assert.equal(b.emitted.filter((e) => e.channel === "acp:compact").length, 1);

		const compactRes = await b.trigger("input", { source: "interactive", text: "run checks" });
		assert.deepEqual(compactRes, { action: "transform", text: "/compact", images: [] });

		// Disable auto-compact in A -> B emits autocompact:changed with enabled=false and skips transform.
		a.emitted.length = 0;
		b.emitted.length = 0;
		await a.commands.get("autocompact").handler("off", a.ctx);
		await waitFor(() => b.emitted.some((e) => e.channel === "autocompact:changed" && e.data?.enabled === false));
		await new Promise((resolve) => setTimeout(resolve, 220));
		assert.equal(a.emitted.filter((e) => e.channel === "autocompact:changed").length, 1);
		assert.equal(b.emitted.filter((e) => e.channel === "autocompact:changed").length, 1);
		const skipRes = await b.trigger("input", { source: "interactive", text: "still works" });
		assert.deepEqual(skipRes, { action: "continue" });

		// Lock auto mode in A -> B enforces auto mode when currently drifting on default.
		b.pi.events.emit("acp:state", { connected: true, cid: "cid-1", mode: "default" });
		b.emitted.length = 0;
		await a.commands.get("mode").handler("lock", a.ctx);
		await waitFor(() => b.emitted.some((e) => e.channel === "acp:set-mode" && e.data?.mode === "auto"));

		// Corrupt/mid-write pi-agy.json must preserve current in-memory settings instead of resetting to defaults.
		b.emitted.length = 0;
		writeFileSync(join(dir, "pi-agy.json"), "{broken", "utf8");
		await new Promise((resolve) => setTimeout(resolve, 240));
		assert.equal(b.emitted.filter((e) => e.channel === "autocompact:changed").length, 0);
		assert.deepEqual(await b.trigger("input", { source: "interactive", text: "still off" }), { action: "continue" });
	} finally {
		await a.trigger("session_shutdown");
		await b.trigger("session_shutdown");
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		rmSync(dir, { recursive: true, force: true });
	}
});
