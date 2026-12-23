import assert from "node:assert/strict";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { Theme } from "@earendil-works/pi-coding-agent";
import { Container, setKittyProtocolActive, Text, TuiAltScreen, visibleWidth } from "@earendil-works/pi-tui";
import { resetAcpBridgeState, setAcpBridgeState } from "../../_shared/acp-bridge.ts";
import { BrainWorkerClient } from "../../_shared/brain-worker-client.ts";
import { readPiAgyConfig, updatePiAgySection } from "../../_shared/config.ts";
import { clearFooterSlots, getFooterSlots, getFooterSnapshot, resetFooterSnapshot } from "../../_shared/footer.ts";
import { computeCompactLeftWidth, RightDock } from "../../_shared/right-dock.ts";
import {
	ALT_LEADER_BINDINGS,
	AltLeaderComponent,
	buildAltLeaderBindings,
	encodeShortcutSequence,
	parseBareAltKittyEvent,
} from "../alt-leader.ts";
import { parseAcpAnchor, resolveCidFromBranch, resolveCidTurn1Fallback } from "../cid.ts";
import marginOverview, { createTmuxParkedPoller } from "../index.ts";
import { createPanelTheme, paintLine } from "../palette.ts";
import { execAgyUsage, formatQuotaReset, isActiveQuotaGroup, parseAgyUsageJson } from "../quota.ts";
import { MarginOverviewComponent } from "../render.ts";
import { MarginStore } from "../store.ts";

const ESC = String.fromCharCode(0x1b);
const BEL = String.fromCharCode(7);
const ANSI_RE = new RegExp(`${ESC}\\[[0-9;]*m|${ESC}\\]8;;${BEL}`, "g");
const DARK_MODAL_BG = `${ESC}[48;2;29;25;17m`;
const BG_TRUECOLOR_RE = new RegExp(`${ESC}\\[48;2;`);

function stripAnsi(s) {
	return s.replace(ANSI_RE, "");
}

function makeFakeOverview() {
	return {
		about: {
			summary: "Build a pure-Pi claudzilla Overview sidebar for Antigravity",
			topics: ["Margin Overview UI in Pi", "Evaluate agy acp hooks"],
			running: false,
			failed: false,
		},
		status: "working",
		waitingAgents: 1,
		ask: "Draft the Overview UI",
		wants: "Build pure-Pi claudzilla Overview sidebar",
		wantsSource: "agent",
		take: { stance: "fine", label: "clear", why: "" },
		steps: [
			{ index: 1, text: "Inspect claudzilla palette and tab-overview layout", status: "completed", agents: [] },
			{
				index: 2,
				text: "Wire worker thread and reactive Margin store",
				status: "in_progress",
				agents: [
					{
						id: "a1",
						name: "scout",
						type: "research",
						status: "running",
						description: "check pi-tui OverlayOptions",
					},
					{ id: "a2", name: "audit", type: "reviewer", status: "completed", description: "verify width safety" },
				],
			},
			{
				index: 3,
				text: "Render Overview rows and Used/Topics modals with CJK 日本語テスト",
				status: "pending",
				agents: [],
			},
		],
		stepProgress: { done: 1, total: 3, active: 2, activeText: "Wire worker thread", label: "1/3" },
		outcome: null,
		reported: true,
		previous: null,
		watchdog: { enabled: true, status: "ok", turnSteps: 4, turnTools: 7, elapsedMs: 14_000, alert: null },
		used: { files: 3, memory: 1, learnings: 1, skills: 1, shell: 2, web: 0, agents: 1 },
		usedDetails: {
			files: {
				main: 2,
				agents: 1,
				items: [
					{
						reader: "main",
						name: "/tmp/project/src/render.ts",
						short: "render.ts",
						count: 2,
						source: "edit",
						filePath: "/tmp/project/src/render.ts",
					},
					{
						reader: "scout",
						name: "/tmp/project/src/palette.ts",
						short: "palette.ts",
						count: 1,
						source: "read",
						filePath: "/tmp/project/src/palette.ts",
					},
				],
			},
			memory: {
				main: 1,
				agents: 0,
				items: [
					{
						reader: "main",
						name: "pi-acp-notes.md",
						short: "pi-acp-notes.md",
						count: 1,
						group: "saved",
						source: "memory",
						summary: "Pi ACP drops systemPrompt.",
					},
				],
			},
			learnings: {
				main: 1,
				agents: 0,
				items: [
					{
						reader: "main",
						name: "docs/learnings/overlay-width.md",
						short: "overlay-width.md",
						count: 1,
						source: "read",
						filePath: "/tmp/project/docs/learnings/overlay-width.md",
					},
				],
			},
			skills: {
				main: 1,
				agents: 0,
				items: [{ reader: "main", name: "gemini-web", short: "gemini-web", count: 1, source: "skill" }],
			},
			shell: {
				main: 2,
				agents: 0,
				items: [{ reader: "main", name: "node --test", short: "node --test", count: 2, source: "shell" }],
			},
		},
		lastStepAt: new Date().toISOString(),
	};
}

function withHermeticEnv(fn) {
	const root = mkdtempSync(join(tmpdir(), "margin-hermetic-"));
	const home = join(root, "home");
	const agentDir = join(root, "agent");
	mkdirSync(home, { recursive: true });
	mkdirSync(agentDir, { recursive: true });

	const origHome = process.env.HOME;
	const origAgent = process.env.PI_CODING_AGENT_DIR;
	process.env.HOME = home;
	process.env.PI_CODING_AGENT_DIR = agentDir;

	const restore = () => {
		if (origHome === undefined) delete process.env.HOME;
		else process.env.HOME = origHome;
		if (origAgent === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = origAgent;
		rmSync(root, { recursive: true, force: true });
	};

	try {
		const res = fn({ root, home, agentDir });
		if (res && typeof res.then === "function") {
			return res.finally(restore);
		}
		restore();
		return res;
	} catch (err) {
		restore();
		throw err;
	}
}

test("parseAcpAnchor and resolveCidFromBranch pick latest antigravity anchor", () => {
	assert.equal(parseAcpAnchor("4165242e-dbf7-4ef2-a990-8c5b973c5673/2.1"), "4165242e-dbf7-4ef2-a990-8c5b973c5673");
	assert.equal(parseAcpAnchor("invalid-anchor"), null);

	const branch = [
		{ type: "message", message: { role: "user", content: "hi" } },
		{
			type: "message",
			message: {
				role: "assistant",
				provider: "antigravity",
				responseId: "11111111-1111-1111-1111-111111111111/1.1",
			},
		},
		{ type: "message", message: { role: "assistant", provider: "anthropic", responseId: "msg_123" } },
		{
			type: "message",
			message: {
				role: "assistant",
				provider: "antigravity",
				responseId: "22222222-2222-2222-2222-222222222222/3.2",
			},
		},
	];
	assert.equal(resolveCidFromBranch(branch), "22222222-2222-2222-2222-222222222222");
});

test("resolveCidTurn1Fallback matches watchdog session by cwd", () => {
	const tmp = mkdtempSync(join(tmpdir(), "margin-cid-"));
	try {
		const sessDir = join(tmp, ".agents", "watchdog", "sessions");
		mkdirSync(sessDir, { recursive: true });
		const cid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
		const nowSec = Math.floor(Date.now() / 1000);
		writeFileSync(join(sessDir, `${cid}.json`), JSON.stringify({ cwd: "/tmp/my-repo", turn_started_epoch: nowSec }));
		assert.equal(resolveCidTurn1Fallback("/tmp/my-repo", nowSec * 1000, { home: tmp }), cid);
		assert.equal(resolveCidTurn1Fallback("/tmp/other-repo", nowSec * 1000, { home: tmp }), null);
	} finally {
		rmSync(tmp, { recursive: true, force: true });
	}
});

test("MarginOverviewComponent renders exact width across sizes, states, and modals", () => {
	const store = new MarginStore();
	store.state.isAgy = true;
	store.state.cwd = "/tmp/project";
	let focusCalled = false;
	const pasted = [];
	const handle = {
		hide() {},
		setHidden() {},
		isHidden: () => false,
		focus() {
			focusCalled = true;
		},
		unfocus() {
			focusCalled = false;
		},
		isFocused: () => focusCalled,
		getBounds: () => undefined,
	};

	const sizes = [
		[22, 16],
		[34, 16],
		[44, 28],
		[60, 42],
	];

	for (const [width, rows] of sizes) {
		const tui = { terminal: { rows, columns: 140 }, requestRender() {} };
		const comp = new MarginOverviewComponent(
			store,
			tui,
			() => ({ appearance: "dark" }),
			() => handle,
			(text) => pasted.push(text),
		);

		// Empty state
		store.state.overview = null;
		store.state.modal = null;
		comp.invalidate();
		let lines = comp.render(width);
		assert.equal(lines.length, rows - 1);
		for (const line of lines) assert.equal(visibleWidth(line), width);
		for (const line of lines) assert.doesNotMatch(line, BG_TRUECOLOR_RE);

		// Active overview state with outcome (RESULT after PLAN) + footer metadata
		store.state.overview = {
			...makeFakeOverview(),
			outcome: { kind: "clear", mark: "✓", label: "clear", summary: "4/4 tests pass" },
			git: { branch: "main", dirty: true },
			context: { tokens: 42000, maxTokens: 1000000, pct: 4.2 },
		};
		store.state.modelId = "antigravity/gemini-4-hydrogen";
		store.state.agyMode = "default";
		store.state.gitBranch = "feature/no-sidebar-branch";
		store.state.focused = true;
		comp.invalidate();
		lines = comp.render(width);
		assert.equal(lines.length, rows - 1);
		for (const line of lines) assert.equal(visibleWidth(line), width);
		for (const line of lines) assert.doesNotMatch(line, BG_TRUECOLOR_RE);
		const plain = lines.map(stripAnsi).join("\n");
		assert.match(plain, /\bSESS\b/);
		assert.doesNotMatch(plain, /\bSESSION\b/);
		assert.match(plain, /TOPIC/);
		assert.doesNotMatch(plain, /main\*/);
		assert.doesNotMatch(plain, /feature\/no-sidebar-branch/);
		if (rows >= 24) {
			assert.match(plain, /PLAN/);
			assert.match(plain, /(?:diag ✓|d✓)/);
			assert.match(plain, /(?:watch ✓|w✓)/);
			assert.match(plain, /\bRES\b/);
			assert.ok(plain.indexOf("RES") > plain.indexOf("PLAN"), "RES should render after PLAN");
		}

		// Paused continuation outcome renders → next step in muted color role
		store.state.overview = {
			...makeFakeOverview(),
			outcome: {
				kind: "next_step",
				mark: "→",
				label: "next step",
				summary: "awaiting go-ahead to continue testing",
			},
		};
		comp.invalidate();
		const nextStepLines = comp.render(width);
		if (rows >= 24) {
			const resLine = nextStepLines.find((l) => stripAnsi(l).includes("→ next step")) ?? "";
			assert.match(stripAnsi(resLine), /RES\s+→ next step · awaiting go-ahead/);
			assert.equal(resLine.includes("181;173;163"), true);
		}
		store.state.overview = {
			...makeFakeOverview(),
			outcome: { kind: "clear", mark: "✓", label: "clear", summary: "4/4 tests pass" },
			git: { branch: "main", dirty: true },
			context: { tokens: 42000, maxTokens: 1000000, pct: 4.2 },
		};
		comp.invalidate();

		// Topics modal
		comp.handleInput("t");
		lines = comp.render(width);
		assert.equal(lines.length, rows - 1);
		for (const line of lines) {
			assert.equal(visibleWidth(line), width);
			if (!line.includes(DARK_MODAL_BG)) assert.doesNotMatch(line, BG_TRUECOLOR_RE);
		}
		assert.ok(lines.some((line) => line.includes(DARK_MODAL_BG)));
		const topicsModalRow = lines.find((line) => line.includes(DARK_MODAL_BG));
		assert.ok(topicsModalRow && topicsModalRow.lastIndexOf("\x1b[49m") > topicsModalRow.lastIndexOf(DARK_MODAL_BG));
		assert.match(lines.map(stripAnsi).join("\n"), /Topics \(2\)/);
		comp.handleInput("\x1b");
		assert.equal(store.state.modal, null);

		// Used modal + paste path
		comp.handleInput("1");
		lines = comp.render(width);
		assert.equal(lines.length, rows - 1);
		for (const line of lines) {
			assert.equal(visibleWidth(line), width);
		}
		assert.ok(lines.some((line) => line.includes(DARK_MODAL_BG)));
		assert.ok(lines.some((line) => line.includes(`${ESC}[48;2;36;31;23m`)));
		const usedModalRow = lines.find((line) => line.includes(DARK_MODAL_BG));
		assert.ok(usedModalRow && usedModalRow.lastIndexOf("\x1b[49m") > usedModalRow.lastIndexOf(DARK_MODAL_BG));
		assert.match(lines.map(stripAnsi).join("\n"), /Used: files/);
		comp.handleInput("@");
		assert.equal(store.state.modal, null);
		assert.ok(pasted.some((p) => p.includes("@src/render.ts ")));
	}

	store.dispose();
});

test("shared brain-worker reads fixture brain and caches by mtime without legacy worker.mjs", async () => {
	assert.equal(existsSync(new URL("../worker.mjs", import.meta.url)), false);

	const tmp = mkdtempSync(join(tmpdir(), "margin-worker-"));
	const cid = "33333333-4444-5555-6666-777777777777";
	try {
		const brain = join(tmp, "brain", cid);
		mkdirSync(join(brain, ".system_generated", "logs"), { recursive: true });
		mkdirSync(join(brain, ".system_generated", "margin"), { recursive: true });
		writeFileSync(
			join(brain, ".system_generated", "logs", "transcript.jsonl"),
			`${JSON.stringify({
				type: "USER_INPUT",
				source: "USER_EXPLICIT",
				step_index: 0,
				created_at: new Date().toISOString(),
				content: "Test margin worker",
			})}\n`,
		);
		writeFileSync(
			join(brain, ".system_generated", "margin", "intent.json"),
			JSON.stringify({
				userStep: 0,
				wants: "Test worker fixture",
				take: { stance: "fine", label: "clear" },
				steps: [{ text: "Check fixture", status: "in_progress" }],
			}),
		);
		writeFileSync(
			join(brain, ".system_generated", "margin", "topics.json"),
			JSON.stringify({ summary: "Worker smoke test", topics: ["Worker smoke test"] }),
		);

		const client = new BrainWorkerClient();
		const handle = client.acquire();
		try {
			const res1 = await handle.pollOverview({ cid, appDataDirs: [tmp], home: tmp, triggerTopics: false });
			assert.equal(res1.type, "overview");
			assert.equal(res1.overview.wants, "Test worker fixture");
			assert.equal(res1.overview.about.summary, "Worker smoke test");

			const res2 = await handle.pollOverview({
				cid,
				etag: res1.etag,
				appDataDirs: [tmp],
				home: tmp,
				triggerTopics: false,
			});
			assert.equal(res2.type, "unchanged");
		} finally {
			handle.release();
		}
	} finally {
		rmSync(tmp, { recursive: true, force: true });
	}
});

test("MarginStore L1 guards stale reqId races and suppresses unchanged error emits", async () => {
	let resolvePoll1;
	let resolvePoll2;
	let callCount = 0;

	const store = new MarginStore({
		acquireWorker: () => ({
			pollOverview: () => {
				callCount += 1;
				if (callCount === 1) {
					return new Promise((r) => {
						resolvePoll1 = r;
					});
				}
				return new Promise((r) => {
					resolvePoll2 = r;
				});
			},
			resolveTurn1Cid: async () => null,
			pollSessionsProgress: async () => ({}),
			release() {},
		}),
	});

	store.state.isAgy = true;
	store.state.cid = "44444444-4444-4444-4444-444444444444";

	let emitCount = 0;
	store.subscribe(() => {
		emitCount += 1;
	});

	// Direct stale reqId message is ignored
	store.applyWorkerMessage({
		type: "overview",
		reqId: 999,
		cid: store.state.cid,
		overview: { wants: "stale direct" },
		etag: "e999",
		diagEnabled: true,
		diagErrors: 0,
		diagItems: [],
	});
	assert.equal(store.state.overview, null);
	assert.equal(emitCount, 0);

	// Unchanged error suppresses duplicate #emit()
	store.applyWorkerMessage({ type: "error", reqId: store.currentReqSeq, message: "worker down" });
	assert.equal(store.state.error, "worker down");
	assert.equal(emitCount, 1);

	store.applyWorkerMessage({ type: "error", reqId: store.currentReqSeq, message: "worker down" });
	assert.equal(emitCount, 1);

	store.applyWorkerMessage({ type: "error", reqId: store.currentReqSeq, message: "different error" });
	assert.equal(store.state.error, "different error");
	assert.equal(emitCount, 2);

	// Overlapping poll() calls: older poll resolving late must be ignored
	store.poll({ force: true }); // reqSeq 1
	store.poll({ force: true }); // reqSeq 2
	resolvePoll2({
		type: "overview",
		reqId: 2,
		cid: store.state.cid,
		overview: { wants: "fresh poll 2" },
		etag: "e2",
		diagEnabled: true,
		diagErrors: 0,
		diagItems: [],
	});
	await new Promise((r) => setTimeout(r, 10));
	assert.equal(store.state.overview?.wants, "fresh poll 2");
	assert.equal(emitCount, 3);

	resolvePoll1({
		type: "overview",
		reqId: 1,
		cid: store.state.cid,
		overview: { wants: "stale poll 1" },
		etag: "e1",
		diagEnabled: true,
		diagErrors: 0,
		diagItems: [],
	});
	await new Promise((r) => setTimeout(r, 10));
	assert.equal(store.state.overview?.wants, "fresh poll 2");
	assert.equal(emitCount, 3);

	store.dispose();
});

test("MarginStore setExternalHidden hides without clobbering userHidden", () => {
	const store = new MarginStore();
	store.state.isAgy = true;
	assert.equal(store.shouldShow(), true);

	store.setExternalHidden(true);
	assert.equal(store.shouldShow(), false);
	assert.equal(store.state.userHidden, false);

	store.setExternalHidden(false);
	assert.equal(store.shouldShow(), true);

	store.setUserHidden(true);
	store.setExternalHidden(true);
	store.setExternalHidden(false);
	assert.equal(store.state.userHidden, true);
	assert.equal(store.shouldShow(), false);

	store.dispose();
});

test("MarginStore pauses quota and poll timers when paused and resumes when visible", async () => {
	let quotaCalls = 0;
	let pollCalls = 0;
	const store = new MarginStore({
		quotaPollMs: 600_000,
		fetchQuota: async () => {
			quotaCalls += 1;
			return {
				groups: [
					{
						key: "gemini",
						name: "Gemini Models",
						shortName: "Gemini",
						buckets: [{ id: "g-wk", window: "weekly", pct: 90, resetAtMs: null }],
					},
				],
				fetchedAtMs: Date.now(),
			};
		},
		acquireWorker: () => ({
			pollOverview: async () => {
				pollCalls += 1;
				return { type: "empty", reqId: pollCalls, cid: null };
			},
			resolveTurn1Cid: async () => null,
			pollSessionsProgress: async () => ({}),
			release() {},
		}),
	});

	store.state.isAgy = true;
	store.state.cid = "55555555-5555-5555-5555-555555555555";
	store.setTimersPaused(true);
	store.startQuotaPolling();
	store.onAgentStart("/tmp/proj");
	await new Promise((r) => setTimeout(r, 15));

	assert.equal(quotaCalls, 0);
	assert.equal(pollCalls, 0);
	assert.equal(store.hasQuotaTimer, false);
	assert.equal(store.hasActivePollTimer, false);

	store.setTimersPaused(false);
	await new Promise((r) => setTimeout(r, 15));
	assert.equal(quotaCalls, 1);
	assert.equal(pollCalls, 1);
	assert.equal(store.hasQuotaTimer, true);
	assert.equal(store.hasActivePollTimer, true);

	store.setTimersPaused(true);
	assert.equal(store.hasQuotaTimer, false);
	assert.equal(store.hasActivePollTimer, false);

	store.dispose();
});

test("MarginOverviewComponent renders diagnostic error lines, watchdog alert, and off states", () => {
	const store = new MarginStore();
	store.state.isAgy = true;
	store.state.cwd = "/tmp/project";
	store.state.overview = {
		...makeFakeOverview(),
		watchdog: {
			enabled: true,
			status: "stall",
			turnSteps: 2,
			turnTools: 4,
			elapsedMs: 9000,
			alert: "Repeated tool loop",
		},
	};
	store.state.diagEnabled = true;
	store.state.diagErrors = 3;
	store.state.diagItems = [
		{ file: "app.ts", checker: "tsc", summary: "Type 'string' is not assignable" },
		{ file: "util.py", checker: "ruff", summary: "Unused import os" },
		{ file: "extra.js", checker: "bun-js", summary: "Syntax error" },
	];

	const rows = 26;
	const width = 54;
	const tui = { terminal: { rows, columns: 140 }, requestRender() {} };
	const handle = {
		hide() {},
		setHidden() {},
		isHidden: () => false,
		focus() {},
		unfocus() {},
		isFocused: () => false,
		getBounds: () => undefined,
	};
	const comp = new MarginOverviewComponent(
		store,
		tui,
		() => ({ appearance: "dark" }),
		() => handle,
		() => {},
	);

	store.state.modelId = "antigravity/gemini-4-hydrogen";
	store.state.thinkingLevel = "high";
	store.state.overview.context = { tokens: 42000, maxTokens: 1000000, pct: 4.2 };
	const lines = comp.render(width);
	assert.equal(lines.length, rows - 1);
	for (const line of lines) {
		assert.equal(visibleWidth(line), width);
		assert.doesNotMatch(line, BG_TRUECOLOR_RE);
	}
	const plain = lines.map(stripAnsi).join("\n");
	assert.doesNotMatch(plain, /hydrogen·H/);
	assert.doesNotMatch(plain, /42k\/1M/);
	assert.match(plain, /diag ✗3/);
	assert.match(plain, /watch ⚠/);
	assert.match(plain, /✗ app\.ts: Type 'string'/);
	assert.match(plain, /✗ util\.py: Unused import os/);
	assert.match(plain, /✗ \+1 more diag errors/);
	assert.match(plain, /⚠ Repeated tool loop/);

	store.state.diagEnabled = false;
	store.state.diagErrors = 0;
	store.state.diagItems = [];
	store.state.overview.watchdog = {
		enabled: false,
		status: "ok",
		turnSteps: 0,
		turnTools: 0,
		elapsedMs: 0,
		alert: null,
	};
	comp.invalidate();
	const offLines = comp.render(width);
	assert.equal(offLines.length, rows - 1);
	for (const line of offLines) assert.equal(visibleWidth(line), width);
	const offPlain = offLines.map(stripAnsi).join("\n");
	assert.match(offPlain, /diag off/);
	assert.match(offPlain, /watch off/);

	// Object-shaped watchdog.alert from gravityzilla overview renders readable detail instead of [object Object]
	store.state.overview.watchdog = {
		enabled: true,
		status: "loop",
		turnSteps: 3,
		turnTools: 6,
		elapsedMs: 12_000,
		alert: { kind: "loop", detail: "Repeated read_file on store.ts", ageMs: 12_000 },
	};
	comp.invalidate();
	const objAlertLines = comp.render(width);
	assert.equal(objAlertLines.length, rows - 1);
	for (const line of objAlertLines) assert.equal(visibleWidth(line), width);
	const objAlertPlain = objAlertLines.map(stripAnsi).join("\n");
	assert.doesNotMatch(objAlertPlain, /\[object Object\]/);
	assert.match(objAlertPlain, /⚠ Repeated read_file on store\.ts/);

	// Object-shaped alert without detail falls back cleanly to kind
	store.state.overview.watchdog = {
		enabled: true,
		status: "stall",
		turnSteps: 4,
		turnTools: 6,
		elapsedMs: 45_000,
		alert: { kind: "no-progress", detail: "", ageMs: 45_000 },
	};
	comp.invalidate();
	const kindAlertPlain = comp.render(width).map(stripAnsi).join("\n");
	assert.doesNotMatch(kindAlertPlain, /\[object Object\]/);
	assert.match(kindAlertPlain, /⚠ no-progress/);

	store.dispose();
});

test("MarginOverviewComponent hides agyMode, wraps TAKE/RESULT/USED/PLAN/alerts/Used-modal cleanly, and supports fullHeight", () => {
	const store = new MarginStore();
	store.state.isAgy = true;
	store.state.cwd = "/tmp/project";
	store.state.agyMode = "auto";
	store.state.focused = true;
	store.state.diagEnabled = true;
	store.state.diagItems = [{ file: "long-component.tsx", checker: "tsc", summary: "Type mismatch TAIL_DIAG_TOKEN" }];
	store.state.overview = {
		...makeFakeOverview(),
		take: {
			stance: "concern",
			label: "check",
			why: "Long explanation that must wrap instead of clipping END_TAKE_TOKEN",
		},
		outcome: {
			kind: "clear",
			mark: "✓",
			label: "clear",
			summary: "All integration checks completed without truncating END_RESULT_TOKEN",
		},
		steps: [
			{
				index: 1,
				text: "Run step one",
				status: "in_progress",
				agents: [
					{
						id: "a1",
						name: "scout",
						type: "research",
						status: "running",
						description: "Inspecting subagent END_AGENT_TOKEN",
					},
				],
			},
		],
		watchdog: {
			enabled: true,
			status: "stall",
			turnSteps: 2,
			turnTools: 4,
			elapsedMs: 9000,
			alert: "Repeated tool loop warning END_WATCH_TOKEN",
		},
		used: { files: 3, memory: 0, learnings: 0, skills: 0, shell: 0, web: 0, agents: 0 },
		usedDetails: {
			files: {
				main: 3,
				agents: 0,
				items: [
					{
						reader: "main",
						name: "/tmp/project/src/deeply/nested/alpha_file.ts",
						short: "alpha_file.ts",
						count: 1,
						source: "read",
					},
					{
						reader: "main",
						name: "/tmp/project/src/deeply/nested/beta_file.ts",
						short: "beta_file.ts",
						count: 1,
						source: "read",
					},
					{
						reader: "main",
						name: "/tmp/project/src/deeply/nested/END_USED_TOKEN.ts",
						short: "END_USED_TOKEN.ts",
						count: 1,
						source: "edit",
					},
				],
			},
		},
	};

	const width = 38;
	const rows = 50;
	const tui = { terminal: { rows, columns: 112 }, requestRender() {} };
	const comp = new MarginOverviewComponent(
		store,
		tui,
		() => ({ appearance: "dark" }),
		() => null,
		() => {},
		{ fullHeight: true },
	);

	const lines = comp.render(width);
	assert.equal(lines.length, rows);
	for (const line of lines) {
		assert.equal(visibleWidth(line), width);
	}
	const plain = lines.map(stripAnsi).join("\n");
	assert.doesNotMatch(plain, /\[auto\]/);
	assert.match(plain, /END_TAKE_TOKEN/);
	assert.match(plain, /END_RESULT_TOKEN/);
	assert.match(plain, /END_AGENT_TOKEN/);
	assert.match(plain, /END_USED_TOKEN/);
	assert.match(plain, /END_DIAG_TOKEN|TAIL_DIAG_TOKEN/);
	assert.match(plain, /END_WATCH_TOKEN/);

	// Used modal wraps long entry text instead of clipping
	store.state.overview.usedDetails.files.items[0] = {
		reader: "main",
		name: "/tmp/project/very-long-path/wrapped-modal-item-END_MODAL_ITEM.ts",
		short: "very-long-path/wrapped-modal-item-END_MODAL_ITEM.ts",
		count: 2,
		source: "edit",
	};
	comp.handleInput("1");
	comp.invalidate();
	const modalLines = comp.render(width);
	assert.equal(modalLines.length, rows);
	for (const line of modalLines) assert.equal(visibleWidth(line), width);
	assert.match(modalLines.map(stripAnsi).join("\n"), /END_MODAL_ITEM/);

	store.dispose();
});

test("RightDock splits TuiAltScreen horizontally so right sidebar never covers left transcript and restores full width when hidden", () => {
	const terminal = {
		columns: 120,
		rows: 24,
		kittyProtocolActive: false,
		start() {},
		stop() {},
		async drainInput() {},
		write() {},
		moveBy() {},
		hideCursor() {},
		showCursor() {},
		clearLine() {},
		clearFromCursor() {},
		clearScreen() {},
		setTitle() {},
		setProgress() {},
		setProgramStatus() {},
	};

	const tui = new TuiAltScreen(terminal, false);
	const leftDoc = new Container();
	leftDoc.addChild(new Text(`LEFT_PREFIX ${"word ".repeat(30)}LEFT_END_MARKER`, 0, 0));
	tui.setLayoutRoot(leftDoc);
	tui.start();

	try {
		const store = new MarginStore();
		store.state.isAgy = true;
		store.state.cwd = "/tmp/project";
		store.state.overview = makeFakeOverview();
		const comp = new MarginOverviewComponent(
			store,
			tui,
			() => ({ appearance: "dark" }),
			() => null,
			() => {},
			{ fullHeight: true },
		);

		const dock = new RightDock(tui, leftDoc);
		const slot = dock.register({
			id: "margin-overview",
			priority: 10,
			component: comp,
			isVisible: (w, h) => w >= 110 && h >= 14 && store.shouldShow(),
		});

		tui.renderNow();
		const splitScreen = tui.getScreenLines().map(stripAnsi);
		assert.equal(splitScreen.length, 24);
		const joined = splitScreen.join("\n");
		assert.match(joined, /LEFT_PREFIX/);
		assert.match(joined, /LEFT_END_MARKER/);
		for (const row of splitScreen) {
			const barIdx = row.indexOf("│");
			assert.equal(barIdx, 80, `expected sidebar separator at col 80, got ${barIdx} in row: ${row}`);
			assert.equal(row.slice(0, barIdx).includes("SESS"), false);
		}
		assert.match(joined, /SESS\s+Build a pure-Pi/);

		// Hiding right pane restores full 120-column left pane with zero '│' separator
		store.setUserHidden(true);
		slot.sync();
		tui.renderNow();
		const fullScreen = tui.getScreenLines().map(stripAnsi);
		assert.equal(
			fullScreen.some((r) => r.includes("│")),
			false,
		);
		assert.match(fullScreen.join("\n"), /LEFT_END_MARKER/);

		slot.dispose();
		store.dispose();
	} finally {
		tui.stop({ preserveScreen: true });
	}
});

test("RightDock coordinates left + right sidebars simultaneously, balances widths, and restores focus cleanly", () => {
	const terminal = {
		columns: 143,
		rows: 24,
		kittyProtocolActive: false,
		start() {},
		stop() {},
		async drainInput() {},
		write() {},
		moveBy() {},
		hideCursor() {},
		showCursor() {},
		clearLine() {},
		clearFromCursor() {},
		clearScreen() {},
		setTitle() {},
		setProgress() {},
		setProgramStatus() {},
	};

	const tui = new TuiAltScreen(terminal, false);
	const centerDoc = new Container();
	centerDoc.addChild(new Text("CENTER_BODY", 0, 0));
	tui.setLayoutRoot(centerDoc);
	tui.start();

	try {
		const dock = new RightDock(tui, centerDoc);
		let leftFocused = false;
		let rightFocused = false;
		const leftEvents = [];

		const leftComp = {
			render: (w) =>
				Array.from(
					{ length: 24 },
					(_, idx) => `${idx === 0 ? "LEFT_RAIL" : "left"}${" ".repeat(Math.max(0, w - (idx === 0 ? 10 : 5)))}│`,
				),
			invalidate() {},
			handleMouse(ev) {
				leftEvents.push(ev);
				return { handled: true, focus: true };
			},
		};
		const rightComp = {
			render: (w) =>
				Array.from(
					{ length: 24 },
					(_, idx) =>
						`│ ${idx === 0 ? "RIGHT_RAIL" : "right"}${" ".repeat(Math.max(0, w - (idx === 0 ? 12 : 7)))}`,
				),
			invalidate() {},
		};

		const leftSlot = dock.register({
			id: "left-rail",
			side: "left",
			priority: 10,
			component: leftComp,
			isVisible: (w) => w >= 120,
			onFocusChange: (f) => {
				leftFocused = f;
			},
		});
		const rightSlot = dock.register({
			id: "right-rail",
			side: "right",
			priority: 10,
			component: rightComp,
			isVisible: (w) => w >= 110,
			onFocusChange: (f) => {
				rightFocused = f;
			},
		});

		tui.renderNow();
		const frame = tui.getScreenLines().map(stripAnsi);
		assert.equal(frame.length, 24);
		assert.match(frame[0], /^LEFT_RAIL\s+│CENTER_BODY\s+│ RIGHT_RAIL/);
		for (const row of frame) {
			assert.equal(visibleWidth(row), 143);
		}

		leftSlot.focus();
		assert.equal(leftFocused, true);
		assert.equal(rightFocused, false);
		assert.equal(leftSlot.isFocused(), true);
		assert.equal(rightSlot.isFocused(), false);

		rightSlot.focus();
		assert.equal(leftFocused, false);
		assert.equal(rightFocused, true);
		assert.equal(leftSlot.isFocused(), false);
		assert.equal(rightSlot.isFocused(), true);

		rightSlot.unfocus();
		assert.equal(rightFocused, false);

		leftSlot.dispose();
		tui.renderNow();
		const rightOnly = tui.getScreenLines().map(stripAnsi);
		assert.match(rightOnly[0], /^CENTER_BODY\s+│ RIGHT_RAIL/);
		assert.equal(rightOnly[0].indexOf("│"), 143 - Math.floor(143 * 0.34));

		rightSlot.dispose();
	} finally {
		tui.stop({ preserveScreen: true });
	}
});

test("parseAgyUsageJson, formatQuotaReset, and isActiveQuotaGroup normalize agy usage output", () => {
	const now = Date.parse("2026-12-10T17:00:00Z");
	const sample = JSON.stringify({
		status: "SUCCESS",
		num_turns: 0,
		command: {
			name: "usage",
			data: {
				groups: [
					{
						name: "Gemini Models",
						buckets: [
							{
								id: "gemini-weekly",
								window: "weekly",
								remaining_fraction: 0.3834,
								reset_time: "2026-12-13T05:00:00Z",
							},
							{ id: "gemini-5h", window: "5h", remaining_fraction: 0.9445, reset_time: "2026-12-10T21:31:00Z" },
						],
					},
					{
						name: "Claude and GPT models",
						buckets: [
							{
								id: "3p-weekly",
								window: "weekly",
								remaining_fraction: 0.5913,
								reset_time: "2026-12-14T12:10:00Z",
							},
							{ id: "3p-5h", window: "5h", remaining_fraction: 1 },
						],
					},
				],
			},
		},
	});

	const snap = parseAgyUsageJson(sample, now);
	assert.ok(snap);
	assert.equal(snap.fetchedAtMs, now);
	assert.equal(snap.groups.length, 2);
	assert.deepEqual(snap.groups[0].key, "gemini");
	assert.deepEqual(
		snap.groups[0].buckets.map((b) => [b.window, b.pct]),
		[
			["5h", 94],
			["weekly", 38],
		],
	);
	assert.deepEqual(snap.groups[1].key, "claude");
	assert.deepEqual(
		snap.groups[1].buckets.map((b) => [b.window, b.pct, b.resetAtMs]),
		[
			["5h", 100, null],
			["weekly", 59, Date.parse("2026-12-14T12:10:00Z")],
		],
	);

	assert.equal(formatQuotaReset(null, 100, now, false), "");
	assert.equal(formatQuotaReset(now - 1000, 80, now, false), "now");
	assert.equal(formatQuotaReset(now + 45 * 60_000, 80, now, false), "45m");
	assert.equal(formatQuotaReset(snap.groups[0].buckets[0].resetAtMs, 94, now, false), "4h31m");
	assert.equal(formatQuotaReset(snap.groups[0].buckets[0].resetAtMs, 94, now, true), "4h");
	assert.equal(formatQuotaReset(snap.groups[0].buckets[1].resetAtMs, 38, now, false), "2d12h");
	assert.equal(formatQuotaReset(snap.groups[0].buckets[1].resetAtMs, 38, now, true), "2d");

	assert.equal(isActiveQuotaGroup("gemini", "antigravity/gemini-pro-orchestrator-neon"), true);
	assert.equal(isActiveQuotaGroup("claude", "antigravity/gemini-pro-orchestrator-neon"), false);
	assert.equal(isActiveQuotaGroup("claude", "antigravity/claude-opus-5-5"), true);
	assert.equal(isActiveQuotaGroup("gemini", "antigravity/claude-opus-5-5"), false);
	assert.equal(isActiveQuotaGroup("gemini", ""), false);

	assert.equal(parseAgyUsageJson("{bad json", now), null);
	assert.equal(parseAgyUsageJson(JSON.stringify({ status: "ERROR", command: { data: { groups: [] } } }), now), null);
});

test("MarginStore quota lifecycle dedupes, preserves cache across reset/errors, and aborts on provider switch or dispose", async () => {
	let clock = 1_000_000;
	let calls = 0;
	let mode = "ok";
	let abortCount = 0;
	let releasePending = null;

	const makeSnap = (pct) => ({
		groups: [
			{
				key: "gemini",
				name: "Gemini Models",
				shortName: "Gemini",
				buckets: [{ id: "gemini-5h", window: "5h", pct, resetAtMs: null }],
			},
		],
		fetchedAtMs: clock,
	});

	const fetchQuota = async (signal) => {
		calls += 1;
		if (signal) {
			signal.addEventListener(
				"abort",
				() => {
					abortCount += 1;
				},
				{ once: true },
			);
		}
		if (mode === "hang") {
			return await new Promise((resolve) => {
				releasePending = () => resolve(makeSnap(88));
			});
		}
		if (mode === "fail") {
			throw new Error("network down");
		}
		return makeSnap(mode === "ok2" ? 77 : 91);
	};

	const store = new MarginStore({ fetchQuota, quotaPollMs: 600_000, now: () => clock });
	store.state.isAgy = true;
	store.startQuotaPolling();
	await new Promise((r) => setTimeout(r, 10));
	assert.equal(calls, 1);
	assert.equal(store.state.quota?.groups[0].buckets[0].pct, 91);
	assert.equal(store.state.quotaError, null);

	// Within 10m window, resetSession preserves cached quota and skips duplicate non-forced fetch
	clock += 30_000;
	store.resetSession({ cwd: "/tmp/project", provider: "antigravity", branch: [] });
	await new Promise((r) => setTimeout(r, 10));
	assert.equal(calls, 1);
	assert.equal(store.state.quota?.groups[0].buckets[0].pct, 91);

	// Manual force refresh fails transiently -> keeps stale quota and records error
	mode = "fail";
	await store.refreshQuota({ force: true });
	assert.equal(calls, 2);
	assert.equal(store.state.quota?.groups[0].buckets[0].pct, 91);
	assert.equal(store.state.quotaError, "network down");

	// Single-flight dedupe when concurrent refresh is triggered while in flight
	mode = "hang";
	const p1 = store.refreshQuota({ force: true });
	const p2 = store.refreshQuota({ force: true });
	assert.equal(calls, 3);
	assert.equal(store.state.quotaLoading, true);
	releasePending?.();
	await Promise.all([p1, p2]);
	assert.equal(store.state.quotaLoading, false);
	assert.equal(store.state.quota?.groups[0].buckets[0].pct, 88);
	assert.equal(store.state.quotaError, null);

	// Switching off antigravity aborts any in-flight quota fetch and clears loading
	mode = "hang";
	void store.refreshQuota({ force: true });
	assert.equal(store.state.quotaLoading, true);
	store.setModelProvider("anthropic", "claude");
	assert.equal(abortCount, 1);
	assert.equal(store.state.quotaLoading, false);

	// Re-enabling after staleness window triggers refresh, and dispose cleans up cleanly
	clock += 700_000;
	mode = "ok2";
	store.setModelProvider("antigravity", "gemini-4-neon");
	await new Promise((r) => setTimeout(r, 10));
	assert.equal(store.state.quota?.groups[0].buckets[0].pct, 77);
	store.dispose();
});

test("MarginOverviewComponent renders quota across widths/heights, highlights active model, marks stale errors, and handles 'r'", async () => {
	let forcedRefreshCalls = 0;
	const store = new MarginStore({
		fetchQuota: async () => {
			forcedRefreshCalls += 1;
			return null;
		},
	});
	store.state.isAgy = true;
	store.state.cwd = "/tmp/project";
	store.state.overview = makeFakeOverview();
	const now = Date.now();
	store.state.quotaFetchedAt = now;
	store.state.quota = {
		fetchedAtMs: now,
		groups: [
			{
				key: "gemini",
				name: "Gemini Models",
				shortName: "Gemini",
				buckets: [
					{ id: "gemini-5h", window: "5h", pct: 94, resetAtMs: now + 4 * 3600_000 + 31 * 60_000 },
					{ id: "gemini-weekly", window: "weekly", pct: 38, resetAtMs: now + 2 * 86400_000 + 12 * 3600_000 },
				],
			},
			{
				key: "claude",
				name: "Claude and GPT models",
				shortName: "Claude",
				buckets: [
					{ id: "3p-5h", window: "5h", pct: 100, resetAtMs: null },
					{ id: "3p-weekly", window: "weekly", pct: 15, resetAtMs: now + 3 * 86400_000 + 19 * 3600_000 },
				],
			},
		],
	};

	for (const width of [34, 40, 54]) {
		store.state.modelId = "antigravity/claude-opus-5-5";
		store.state.quotaError = null;
		const rows = 28;
		const tui = { terminal: { rows, columns: 130 }, requestRender() {} };
		const comp = new MarginOverviewComponent(
			store,
			tui,
			() => ({ appearance: "dark" }),
			() => null,
			() => {},
			{ fullHeight: true },
		);
		const lines = comp.render(width);
		assert.equal(lines.length, rows);
		for (const line of lines) {
			assert.equal(visibleWidth(line), width);
			assert.doesNotMatch(line, BG_TRUECOLOR_RE);
		}
		const plain = lines.map(stripAnsi).join("\n");
		assert.match(plain, /Gemini\s+wk 38%/);
		assert.match(plain, /Claude\s+wk 15%/);
		assert.doesNotMatch(plain, /\b5h\b/);

		if (width >= 40) {
			assert.match(stripAnsi(lines.find((l) => stripAnsi(l).includes("Gemini")) || ""), /\d{2}:\d{2}/);
		}

		const geminiAnsi = lines.find((l) => stripAnsi(l).includes("Gemini"));
		const claudeAnsi = lines.find((l) => stripAnsi(l).includes("Claude"));
		assert.ok(geminiAnsi && claudeAnsi);
		assert.notEqual(
			geminiAnsi.slice(0, geminiAnsi.indexOf("Gemini")),
			claudeAnsi.slice(0, claudeAnsi.indexOf("Claude")),
		);

		store.state.quotaError = "timeout";
		comp.invalidate();
		const errLines = comp.render(width);
		assert.equal(errLines.length, rows);
		for (const line of errLines) assert.equal(visibleWidth(line), width);
		if (width >= 42) {
			assert.match(stripAnsi(errLines.find((l) => stripAnsi(l).includes("Gemini")) || ""), /\d{2}:\d{2}\?/);
		}
	}

	store.state.modelId = "antigravity/claude-opus-5-5";
	const shortComp = new MarginOverviewComponent(
		store,
		{ terminal: { rows: 16, columns: 130 }, requestRender() {} },
		() => ({ appearance: "dark" }),
		() => null,
		() => {},
		{ fullHeight: true },
	);
	const shortLines = shortComp.render(44);
	assert.equal(shortLines.length, 16);
	for (const line of shortLines) assert.equal(visibleWidth(line), 44);
	const shortPlain = shortLines.map(stripAnsi).join("\n");
	assert.match(shortPlain, /Claude\s+wk 15%/);
	assert.doesNotMatch(shortPlain, /Gemini\s+wk 38%/);
	assert.doesNotMatch(shortPlain, /\b5h\b/);

	const tinyComp = new MarginOverviewComponent(
		store,
		{ terminal: { rows: 15, columns: 130 }, requestRender() {} },
		() => ({ appearance: "dark" }),
		() => null,
		() => {},
		{ fullHeight: true },
	);
	const tinyLines = tinyComp.render(44);
	assert.equal(tinyLines.length, 15);
	assert.doesNotMatch(tinyLines.map(stripAnsi).join("\n"), /wk 15%/);

	shortComp.handleInput("r");
	await new Promise((r) => setTimeout(r, 10));
	assert.equal(forcedRefreshCalls, 1);

	store.state.quotaError = null;
	store.state.quota = {
		fetchedAtMs: now,
		groups: [
			{
				key: "gemini",
				name: "Gemini Models",
				shortName: "Gemini",
				buckets: [{ id: "gemini-5h", window: "5h", pct: 94, resetAtMs: null }],
			},
			{
				key: "claude",
				name: "Claude and GPT models",
				shortName: "Claude",
				buckets: [{ id: "3p-5h", window: "5h", pct: 100, resetAtMs: null }],
			},
		],
	};
	const noWeeklyComp = new MarginOverviewComponent(
		store,
		{ terminal: { rows: 28, columns: 130 }, requestRender() {} },
		() => ({ appearance: "dark" }),
		() => null,
		() => {},
		{ fullHeight: true },
	);
	const noWeeklyLines = noWeeklyComp.render(44);
	assert.equal(noWeeklyLines.length, 28);
	const noWeeklyPlain = noWeeklyLines.map(stripAnsi).join("\n");
	assert.doesNotMatch(noWeeklyPlain, /\bGemini\b/);
	assert.doesNotMatch(noWeeklyPlain, /\bClaude\b/);
	assert.doesNotMatch(noWeeklyPlain, /\b5h\b/);

	store.dispose();
});

async function waitForFile(path, timeoutMs = 2000) {
	const deadline = Date.now() + timeoutMs;
	while (!existsSync(path)) {
		if (Date.now() >= deadline) throw new Error(`Timed out waiting for ${path}`);
		await new Promise((r) => setTimeout(r, 15));
	}
}

async function waitForExit(pid, timeoutMs = 2000) {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		try {
			process.kill(pid, 0);
			await new Promise((r) => setTimeout(r, 15));
		} catch (err) {
			if (err && err.code === "ESRCH") return;
			throw err;
		}
	}
	throw new Error(`Process ${pid} still alive after ${timeoutMs}ms`);
}

test("execAgyUsage spawns detached without controlling tty and handles abort, ENOENT, and timeout", async () => {
	const dir = mkdtempSync(join(tmpdir(), "quota-exec-"));
	try {
		const statScript = join(dir, "fake-agy-stat.mjs");
		writeFileSync(
			statScript,
			[
				`#!${process.execPath}`,
				`import { readFileSync } from "node:fs";`,
				`const stat = readFileSync("/proc/self/stat", "utf8");`,
				`const parts = stat.slice(stat.lastIndexOf(")") + 2).trim().split(/\\s+/);`,
				`process.stdout.write(JSON.stringify({ pid: process.pid, pgrp: Number(parts[2]), sid: Number(parts[3]), ttyNr: Number(parts[4]) }));`,
			].join("\n"),
		);
		chmodSync(statScript, 0o755);

		if (process.platform === "linux") {
			const raw = await execAgyUsage(statScript);
			const info = JSON.parse(raw);
			assert.equal(info.sid, info.pid);
			assert.equal(info.pgrp, info.pid);
			assert.equal(info.ttyNr, 0);
		}

		await assert.rejects(
			() => execAgyUsage(join(dir, "missing-agy-bin")),
			(err) => err && err.code === "ENOENT",
		);

		const pidFile = join(dir, "abort.pid");
		const hangScript = join(dir, "fake-agy-hang.mjs");
		writeFileSync(
			hangScript,
			[
				`#!${process.execPath}`,
				`import { writeFileSync } from "node:fs";`,
				`writeFileSync(${JSON.stringify(pidFile)}, String(process.pid));`,
				`setInterval(() => {}, 1000);`,
			].join("\n"),
		);
		chmodSync(hangScript, 0o755);

		const ac = new AbortController();
		const abortPromise = execAgyUsage(hangScript, ac.signal, 5000);
		await waitForFile(pidFile);
		const abortPid = Number(readFileSync(pidFile, "utf8"));
		ac.abort();
		await assert.rejects(
			() => abortPromise,
			(err) => err && err.name === "AbortError",
		);
		await waitForExit(abortPid);

		const timeoutPidFile = join(dir, "timeout.pid");
		const timeoutScript = join(dir, "fake-agy-timeout.mjs");
		writeFileSync(
			timeoutScript,
			[
				`#!${process.execPath}`,
				`import { writeFileSync } from "node:fs";`,
				`writeFileSync(${JSON.stringify(timeoutPidFile)}, String(process.pid));`,
				`setInterval(() => {}, 1000);`,
			].join("\n"),
		);
		chmodSync(timeoutScript, 0o755);

		const timeoutPromise = execAgyUsage(timeoutScript, undefined, 80);
		await waitForFile(timeoutPidFile);
		const timeoutPid = Number(readFileSync(timeoutPidFile, "utf8"));
		await assert.rejects(() => timeoutPromise, /timed out/i);
		await waitForExit(timeoutPid);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("MarginOverviewComponent uses live Pi Theme colors and busts render cache on theme change", () => {
	const makeTheme = (accentHex, borderMutedHex, appearance, toolPendingBg = "#17130c", userMessageBg = "#1d1911") =>
		new Theme(
			{
				accent: accentHex,
				border: borderMutedHex,
				borderAccent: accentHex,
				borderMuted: borderMutedHex,
				success: "#82fd6d",
				error: "#ff6c5f",
				warning: "#ffe45f",
				muted: "#b5ada3",
				dim: "#827b72",
				text: "",
				thinkingText: "#827b72",
				scrollbarTrack: "#2a251c",
				scrollbarThumb: "#827b72",
				searchMatchText: "",
				userMessageText: "",
				customMessageText: "#b5ada3",
				customMessageLabel: "#ffb786",
				toolTitle: "",
				toolOutput: "#b5ada3",
				mdHeading: accentHex,
				mdLink: "#f0ba4c",
				mdLinkUrl: "#827b72",
				mdCode: "#ffb786",
				mdCodeBlock: "#82fd6d",
				mdCodeBlockBorder: borderMutedHex,
				mdQuote: "#b5ada3",
				mdQuoteBorder: borderMutedHex,
				mdHr: borderMutedHex,
				mdListBullet: accentHex,
				toolDiffAdded: "#82fd6d",
				toolDiffRemoved: "#ff6c5f",
				toolDiffContext: "#b5ada3",
				syntaxComment: "#827b72",
				syntaxKeyword: accentHex,
				syntaxFunction: "#f0ba4c",
				syntaxVariable: "#ffb786",
				syntaxString: "#82fd6d",
				syntaxNumber: "#ffe45f",
				syntaxType: "#fedb98",
				syntaxOperator: "#b5ada3",
				syntaxPunctuation: "#b5ada3",
				thinkingOff: borderMutedHex,
				thinkingMinimal: "#827b72",
				thinkingLow: "#b5ada3",
				thinkingMedium: "#f0ba4c",
				thinkingHigh: accentHex,
				thinkingXhigh: "#ffb786",
				thinkingMax: "#ff6c5f",
				bashMode: "#82fd6d",
			},
			{
				selectedBg: toolPendingBg ? "#241f17" : "",
				searchMatchBg: toolPendingBg ? "#3d2f18" : "",
				userMessageBg,
				customMessageBg: userMessageBg,
				toolPendingBg,
				toolSuccessBg: userMessageBg,
				toolErrorBg: toolPendingBg ? "#40221d" : "",
			},
			"truecolor",
			{ name: `test-${appearance}`, appearance },
		);

	const store = new MarginStore();
	store.state.isAgy = true;
	store.state.cwd = "/tmp/project";
	store.state.overview = makeFakeOverview();

	let activeTheme = makeTheme("#fdce6d", "#58534a", "dark");
	const comp = new MarginOverviewComponent(
		store,
		{ terminal: { rows: 26, columns: 130 }, requestRender() {} },
		() => activeTheme,
		() => null,
		() => {},
		{ fullHeight: true },
	);

	const darkLines = comp.render(44);
	assert.equal(darkLines.join("\n").includes("\x1b[38;2;88;83;74m│"), true);
	for (const line of darkLines) assert.doesNotMatch(line, BG_TRUECOLOR_RE);

	activeTheme = makeTheme("#6d5000", "#a49d93", "light", "#f3ebe0", "#efe6da");
	const lightLines = comp.render(44);
	assert.equal(lightLines.join("\n").includes("\x1b[38;2;164;157;147m│"), true);
	for (const line of lightLines) assert.doesNotMatch(line, BG_TRUECOLOR_RE);
	assert.notEqual(darkLines.join("\n"), lightLines.join("\n"));

	activeTheme = makeTheme("#fdce6d", "#58534a", "dark");
	store.state.overview.usedDetails = {
		files: { main: 1, agents: 0, items: Array.from({ length: 12 }, (_, idx) => ({ name: `/tmp/f${idx}.ts` })) },
	};
	store.state.modal = { kind: "topics", scroll: 0 };
	store.state.overview.about = { topics: Array.from({ length: 120 }, (_, i) => `Topic ${i}`) };
	comp.invalidate();
	const narrowModalLines = comp.render(26);
	for (const line of narrowModalLines) {
		assert.equal(visibleWidth(line), 26);
	}
	const modalTopicRow = narrowModalLines.find((l) => l.includes(DARK_MODAL_BG));
	assert.ok(modalTopicRow);
	assert.ok(
		modalTopicRow.lastIndexOf("\x1b[49m") > modalTopicRow.lastIndexOf(DARK_MODAL_BG),
		"expected \\x1b[49m to reset nested modal bg before unpainted trailing gutter",
	);
	assert.match(narrowModalLines.map(stripAnsi).join("\n"), /Topics \(120\)/);
	assert.match(narrowModalLines.map(stripAnsi).join("\n"), /╭─ Topics \(120\)─+╮/);

	// Empty-bg theme falls back to hairline │ sidebar and ╭─ ─╮ modal frame
	activeTheme = makeTheme("#fdce6d", "#58534a", "dark", "", "");
	comp.invalidate();
	const fallbackModalLines = comp.render(26);
	for (const line of fallbackModalLines) assert.doesNotMatch(line, BG_TRUECOLOR_RE);
	const topModalRow = fallbackModalLines.map(stripAnsi).find((l) => l.includes("╭─"));
	assert.ok(topModalRow);
	assert.match(topModalRow, /╭─ .*╮/);
	assert.equal(fallbackModalLines.join("\n").includes("\x1b[38;2;88;83;74m│"), true);

	store.dispose();
});

test("Margin overview registers Alt+L and Alt+. (no legacy Alt+K hide), ignores clicks for focus, handles mux:blur, and honors custom keymaps", () => {
	withHermeticEnv(({ agentDir }) => {
		const shortcuts = new Map();
		const busListeners = new Map();
		const fakePi = {
			on() {},
			registerCommand() {},
			registerShortcut(key, opts) {
				shortcuts.set(key, opts);
			},
			events: {
				on(name, fn) {
					if (!busListeners.has(name)) busListeners.set(name, new Set());
					busListeners.get(name).add(fn);
					return () => busListeners.get(name)?.delete(fn);
				},
				emit(name, payload) {
					for (const fn of busListeners.get(name) ?? []) fn(payload);
				},
			},
		};
		marginOverview(fakePi);

		assert.equal(shortcuts.has("alt+k"), false);
		assert.ok(shortcuts.has("alt+."));
		assert.ok(shortcuts.has("alt+l"));
		assert.equal(shortcuts.has("alt+m"), false);
		assert.equal(shortcuts.has("alt+o"), false);

		// Configurable keymaps from pi-agy.json
		writeFileSync(
			join(agentDir, "pi-agy.json"),
			JSON.stringify({
				keymaps: { toggleMarginSidebar: "alt+x", focusMarginSidebar: "alt+y" },
			}),
		);
		const customShortcuts = new Map();
		marginOverview({
			on() {},
			registerCommand() {},
			registerShortcut(key, opts) {
				customShortcuts.set(key, opts);
			},
			events: { on: () => () => {}, emit: () => {} },
		});
		assert.ok(customShortcuts.has("alt+x"));
		assert.ok(customShortcuts.has("alt+y"));
		assert.equal(customShortcuts.has("alt+k"), false);

		const store = new MarginStore();
		store.state.isAgy = true;
		store.state.cwd = "/tmp/project";
		store.state.overview = makeFakeOverview();

		let hiddenCalls = 0;
		let unfocusedCalls = 0;
		const handle = {
			hide() {},
			setHidden(v) {
				if (v) hiddenCalls += 1;
			},
			isHidden: () => store.state.userHidden,
			focus() {},
			unfocus() {
				unfocusedCalls += 1;
			},
			isFocused: () => store.state.focused,
			getBounds: () => undefined,
		};
		const comp = new MarginOverviewComponent(
			store,
			{ terminal: { rows: 26, columns: 130 }, requestRender() {} },
			() => ({ appearance: "dark" }),
			() => handle,
			() => {},
			{ fullHeight: true },
		);

		const unfocusedPlain = comp.render(34).map(stripAnsi).join("\n");
		assert.equal(unfocusedPlain.includes("alt+l focus"), false);
		assert.equal(unfocusedPlain.includes("alt+. hide"), false);
		assert.equal(unfocusedPlain.includes("alt+k"), false);
		assert.equal(unfocusedPlain.includes("alt+m"), false);
		assert.equal(unfocusedPlain.includes("alt+o"), false);

		// Left-click does not steal focus from the prompt.
		assert.deepEqual(comp.handleMouse({ type: "press", button: "left", x: 5, y: 5 }), {
			handled: true,
			render: false,
		});

		// Legacy keys and removed Alt+K are ignored while focused
		store.setFocused(true);
		comp.handleInput("\x1bm");
		assert.equal(store.state.focused, true);
		assert.equal(unfocusedCalls, 0);
		comp.handleInput("\x1bo");
		assert.equal(store.state.userHidden, false);
		assert.equal(hiddenCalls, 0);
		comp.handleInput("\x1bk");
		assert.equal(store.state.userHidden, false);
		assert.equal(hiddenCalls, 0);

		// Alt+L unfocuses while focused
		comp.handleInput("\x1bl");
		assert.equal(store.state.focused, false);
		assert.equal(unfocusedCalls, 1);

		// Default Alt+. clears an open modal, hides, and unfocuses while focused
		store.setFocused(true);
		store.setModal({ kind: "topics", scroll: 0 });
		comp.handleInput("\x1b.");
		assert.equal(store.state.modal, null);
		assert.equal(store.state.userHidden, true);
		assert.equal(store.state.focused, false);
		assert.equal(hiddenCalls, 1);
		assert.equal(unfocusedCalls, 2);
		store.setUserHidden(false);

		// Custom toggle key hides and unfocuses while focused without rendering footer key hints
		const customComp = new MarginOverviewComponent(
			store,
			{ terminal: { rows: 26, columns: 130 }, requestRender() {} },
			() => ({ appearance: "dark" }),
			() => handle,
			() => {},
			{ fullHeight: true, toggleKey: "alt+x", focusKey: "alt+y" },
		);
		const customPlain = customComp.render(34).map(stripAnsi).join("\n");
		assert.equal(customPlain.includes("alt+y focus"), false);
		assert.equal(customPlain.includes("alt+x hide"), false);
		store.setFocused(true);
		customComp.handleInput("\x1bx");
		assert.equal(store.state.userHidden, true);
		assert.equal(store.state.focused, false);
		assert.equal(hiddenCalls, 2);
		assert.equal(unfocusedCalls, 3);

		// mux:blur emits cleanly without throwing when unmounted
		for (const fn of busListeners.get("mux:blur") ?? []) fn();

		store.dispose();
	});
});

test("Margin overview footer.render() is pure read-only and updates via lifecycle events + acp-bridge without agy:enforce-auto-mode", async () => {
	await withHermeticEnv(async () => {
		clearFooterSlots();
		resetFooterSnapshot();
		resetAcpBridgeState();

		const handlers = new Map();
		const emitted = [];
		const busListeners = new Map();
		const fakePi = {
			on(name, fn) {
				handlers.set(name, fn);
			},
			registerCommand() {},
			registerShortcut() {},
			getThinkingLevel: () => "high",
			events: {
				on(channel, fn) {
					let set = busListeners.get(channel);
					if (!set) {
						set = new Set();
						busListeners.set(channel, set);
					}
					set.add(fn);
					return () => set.delete(fn);
				},
				emit(channel, payload) {
					emitted.push([channel, payload]);
					for (const fn of busListeners.get(channel) ?? []) fn(payload);
				},
			},
		};

		marginOverview(fakePi);

		let footerFactory = null;
		let branchCalls = 0;
		let ctxUsageCalls = 0;
		let branchListener = null;
		let currentBranchName = "main";
		let currentTokens = 60_000;
		let branchEntries = [];

		const ctx = {
			mode: "tui",
			cwd: "/tmp/proj",
			model: { provider: "antigravity", id: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen", reasoning: true },
			getContextUsage: () => {
				ctxUsageCalls += 1;
				return { tokens: currentTokens };
			},
			sessionManager: {
				getBranch: () => {
					branchCalls += 1;
					return branchEntries;
				},
			},
			ui: {
				theme: { fg: (_c, t) => t },
				notify() {},
				pasteToEditor() {},
				setFooter(factory) {
					footerFactory = factory;
				},
				custom: async () => {},
			},
		};

		const fakeTui = {
			terminal: { columns: 100, rows: 30 },
			requestRender() {},
		};
		const identityTheme = { fg: (_c, t) => t };

		setAcpBridgeState({ connected: true, cid: null, mode: "plan" }, fakePi);
		handlers.get("session_start")({}, ctx);
		assert.ok(footerFactory);

		const footerComp = footerFactory(fakeTui, identityTheme, {
			getGitBranch: () => currentBranchName,
			getExtensionStatuses: () => new Map([["antigravity", "agy mode: plan"]]),
			onBranchChange: (fn) => {
				branchListener = fn;
				return () => {
					branchListener = null;
				};
			},
		});

		const branchCallsAfterStart = branchCalls;
		const ctxCallsAfterStart = ctxUsageCalls;
		emitted.length = 0;

		// Calling footerComp.render() repeatedly must NOT call getBranch(), getContextUsage(), or emit agy:enforce-auto-mode
		const row1 = footerComp.render(80);
		const row2 = footerComp.render(80);
		assert.equal(branchCalls, branchCallsAfterStart);
		assert.equal(ctxUsageCalls, ctxCallsAfterStart);
		assert.equal(
			emitted.some(([ch]) => ch === "agy:enforce-auto-mode"),
			false,
		);
		assert.match(row1[0], /Gemini 4 Hydrogen · high/);
		assert.match(row1[0], /60k\/300k \(20%\)/);
		assert.match(row1[0], /git: main/);
		assert.equal(row2[0], row1[0]);

		// Branch change listener updates cached footer snapshot
		currentBranchName = "feat/hardening";
		branchListener();
		const rowAfterBranch = footerComp.render(80);
		assert.match(rowAfterBranch[0], /git: feat\/hardening/);

		// Post-compact stale usage updates on turn_end/agent_end, never inside render()
		currentTokens = 290_000;
		branchEntries = [
			{ type: "message", message: { role: "user", content: "/compact" } },
			{ type: "message", message: { role: "assistant", stopReason: "stop", usage: { totalTokens: 290_000 } } },
		];
		handlers.get("turn_end")({}, ctx);
		const rowCompacted = footerComp.render(80);
		assert.match(rowCompacted[0], /compacted \(300k\)/);

		footerComp.dispose();
		handlers.get("session_shutdown")({}, ctx);
		clearFooterSlots();
		resetFooterSnapshot();
		resetAcpBridgeState();
	});
});

test("Margin overview does not call Pi runtime action methods during extension loading", () => {
	withHermeticEnv(() => {
		clearFooterSlots();
		resetFooterSnapshot();
		resetAcpBridgeState();

		const handlers = new Map();
		const busListeners = new Map();
		let runtimeInitialized = false;
		let thinkingCalls = 0;

		const fakePi = {
			on(name, fn) {
				handlers.set(name, fn);
			},
			registerCommand() {},
			registerShortcut() {},
			getThinkingLevel() {
				thinkingCalls += 1;
				if (!runtimeInitialized) {
					throw new Error(
						"Extension runtime not initialized. Action methods cannot be called during extension loading.",
					);
				}
				return "medium";
			},
			events: {
				on(channel, fn) {
					let set = busListeners.get(channel);
					if (!set) {
						set = new Set();
						busListeners.set(channel, set);
					}
					set.add(fn);
					return () => set.delete(fn);
				},
				emit(channel, payload) {
					for (const fn of busListeners.get(channel) ?? []) fn(payload);
				},
			},
		};

		setAcpBridgeState({ connected: true, cid: "11111111-1111-1111-1111-111111111111", mode: "plan" });

		// Loading the extension factory must not touch getThinkingLevel before session_start
		assert.doesNotThrow(() => marginOverview(fakePi));
		assert.equal(thinkingCalls, 0);

		// Even if an ACP bridge state event fires before session_start, getThinkingLevel is still not called
		setAcpBridgeState({ mode: "auto" }, fakePi);
		assert.equal(thinkingCalls, 0);

		// Once Pi initializes the runtime and emits session_start, getThinkingLevel is called safely
		runtimeInitialized = true;
		const ctx = {
			mode: "print",
			cwd: "/tmp/proj",
			model: { provider: "antigravity", id: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen", reasoning: true },
			getContextUsage: () => ({ tokens: 10_000 }),
			sessionManager: { getBranch: () => [] },
			ui: {
				theme: { fg: (_c, t) => t },
				notify() {},
				pasteToEditor() {},
				setFooter() {},
				custom: async () => {},
			},
		};
		handlers.get("session_start")({}, ctx);
		assert.equal(thinkingCalls, 1);

		handlers.get("session_shutdown")({}, ctx);
		clearFooterSlots();
		resetFooterSnapshot();
		resetAcpBridgeState();
	});
});

test("suppresses context meter on gemini-web and restores immediately on normal provider", () => {
	withHermeticEnv(() => {
		clearFooterSlots();
		resetFooterSnapshot();
		resetAcpBridgeState();
		const handlers = new Map();
		const busListeners = new Map();
		let getContextUsageCalls = 0;

		const fakePi = {
			on(event, fn) {
				handlers.set(event, fn);
			},
			registerShortcut() {},
			registerCommand() {},
			getThinkingLevel() {
				return "high";
			},
			events: {
				on(channel, fn) {
					let set = busListeners.get(channel);
					if (!set) {
						set = new Set();
						busListeners.set(channel, set);
					}
					set.add(fn);
					return () => set.delete(fn);
				},
				emit(channel, payload) {
					for (const fn of busListeners.get(channel) ?? []) fn(payload);
				},
			},
		};

		marginOverview(fakePi);

		const normalModel = {
			provider: "antigravity",
			id: "gemini-4-hydrogen",
			name: "Gemini 4 Hydrogen",
			reasoning: true,
		};
		const geminiWebModel = { provider: "gemini-web", id: "carbon:tasks", name: "Carbon (Tasks)", reasoning: false };

		const ctx = {
			mode: "tui",
			cwd: "/tmp/proj",
			model: normalModel,
			getContextUsage: () => {
				getContextUsageCalls += 1;
				return { tokens: 120_000 };
			},
			sessionManager: { getBranch: () => [] },
			ui: {
				theme: { fg: (_c, t) => t },
				notify() {},
				pasteToEditor() {},
				setFooter() {},
				custom: async () => {},
			},
		};

		handlers.get("session_start")({}, ctx);
		assert.equal(getContextUsageCalls, 1);

		const callsBeforeSwitch = getContextUsageCalls;
		handlers.get("model_select")({ source: "set", previousModel: normalModel, model: geminiWebModel }, ctx);
		assert.equal(getContextUsageCalls, callsBeforeSwitch);
		const ctxSlot = getFooterSlots().find((s) => s.id === "margin-overview:ctx");
		assert.equal(getFooterSnapshot().piCtxText, "");
		assert.equal(getFooterSnapshot().tokens, null);
		if (ctxSlot) {
			assert.equal(ctxSlot.render({ snapshot: getFooterSnapshot(), theme: ctx.ui.theme }), "");
		}

		handlers.get("model_select")({ source: "set", previousModel: geminiWebModel, model: normalModel }, ctx);
		assert.equal(getContextUsageCalls, callsBeforeSwitch + 1);
		assert.equal(getFooterSnapshot().tokens, 120_000);
		assert.match(getFooterSnapshot().piCtxText, /120k\/300k \(40%\)/);

		handlers.get("session_shutdown")({}, ctx);
		clearFooterSlots();
		resetFooterSnapshot();
		resetAcpBridgeState();
	});
});

test("RightDock forwards global extension shortcuts across focused sidebars and renders both sidebars cleanly at 80 and 100 columns", () => {
	const makeTerminal = (columns, rows = 24) => ({
		columns,
		rows,
		kittyProtocolActive: false,
		start() {},
		stop() {},
		async drainInput() {},
		write() {},
		moveBy() {},
		hideCursor() {},
		showCursor() {},
		clearLine() {},
		clearFromCursor() {},
		clearScreen() {},
		setTitle() {},
		setProgress() {},
		setProgramStatus() {},
	});

	const tui = new TuiAltScreen(makeTerminal(100, 24), false);
	const shortcutCalls = [];
	const leftInputs = [];
	const rightInputs = [];
	let leftSlot;
	let rightSlot;

	const editor = {
		focused: false,
		render: (w) => [`EDITOR${" ".repeat(Math.max(0, w - 6))}`],
		invalidate() {},
		handleInput() {},
		onExtensionShortcut(data) {
			shortcutCalls.push(data);
			if (data === "alt+h") {
				leftSlot.focus();
				return true;
			}
			if (data === "alt+l") {
				rightSlot.focus();
				return true;
			}
			if (data === "alt+p") {
				return true;
			}
			return false;
		},
	};
	const centerDoc = new Container();
	centerDoc.addChild(editor);
	tui.setLayoutRoot(centerDoc);
	tui.start();

	try {
		const dock = new RightDock(tui, centerDoc);
		const store = new MarginStore();
		store.state.isAgy = true;
		store.state.overview = {
			...makeFakeOverview(),
			outcome: { kind: "clear", mark: "✓", label: "clear", summary: "ok" },
			context: { tokens: 12000, maxTokens: 300000, pct: 4 },
		};
		const marginComp = new MarginOverviewComponent(
			store,
			tui,
			() => ({ appearance: "dark" }),
			() => null,
			() => {},
			{ fullHeight: true },
		);
		const leftComp = {
			render: (w) => Array.from({ length: 24 }, () => `${"L".repeat(Math.max(1, w - 1))}│`),
			invalidate() {},
			handleInput(data) {
				leftInputs.push(data);
			},
		};
		const rightComp = {
			render: (w) => marginComp.render(w),
			invalidate: () => marginComp.invalidate(),
			handleInput(data) {
				rightInputs.push(data);
			},
		};

		leftSlot = dock.register({
			id: "left-rail",
			side: "left",
			priority: 10,
			component: leftComp,
			isVisible: (w) => w >= 60,
		});
		rightSlot = dock.register({
			id: "right-margin",
			side: "right",
			priority: 10,
			component: rightComp,
			isVisible: (w) => w >= 60,
			onFocusChange: (f) => store.setFocused(f),
		});

		tui.setFocus(editor);
		leftSlot.focus();
		assert.equal(leftSlot.isFocused(), true);
		assert.equal(rightSlot.isFocused(), false);

		// Press Alt+L while left sidebar is focused -> switches directly to right sidebar
		tui.getFocusedComponent()?.handleInput?.("alt+l");
		assert.equal(leftSlot.isFocused(), false);
		assert.equal(rightSlot.isFocused(), true);
		assert.deepEqual(leftInputs, []);
		assert.deepEqual(shortcutCalls, ["alt+l"]);

		// Esc unfocuses right sidebar back to editor, never back to left sidebar
		rightSlot.unfocus();
		assert.equal(rightSlot.isFocused(), false);
		assert.equal(tui.getFocusedComponent(), editor);

		// Press Alt+P while left sidebar is focused -> handled by editor shortcut, not sidebar
		leftSlot.focus();
		tui.getFocusedComponent()?.handleInput?.("alt+p");
		assert.deepEqual(leftInputs, []);
		assert.deepEqual(shortcutCalls, ["alt+l", "alt+p"]);

		// Regular navigation key still reaches focused sidebar
		tui.getFocusedComponent()?.handleInput?.("j");
		assert.deepEqual(leftInputs, ["j"]);
		assert.deepEqual(rightInputs, []);

		// BFS fallback over #originalRoot still finds onExtensionShortcut when #previousFocus is null
		leftSlot.unfocus();
		tui.setFocus(null);
		leftSlot.focus();
		shortcutCalls.length = 0;
		tui.getFocusedComponent()?.handleInput?.("alt+l");
		assert.equal(leftSlot.isFocused(), false);
		assert.equal(rightSlot.isFocused(), true);
		assert.deepEqual(shortcutCalls, ["alt+l"]);
		assert.deepEqual(leftInputs, ["j"]);

		// Verify exact rendered widths with both sidebars visible at 80 and 100 columns
		for (const cols of [80, 100]) {
			tui.terminal.columns = cols;
			marginComp.invalidate();
			tui.invalidate();
			tui.renderNow();
			const frame = tui.getScreenLines().map(stripAnsi);
			assert.equal(frame.length, 24);
			for (const row of frame) {
				assert.equal(visibleWidth(row), cols);
			}
			assert.ok(frame[0].includes("│"));
			assert.match(frame.join("\n"), /\bSESS\b|TOPIC/);
		}

		leftSlot.dispose();
		rightSlot.dispose();
	} finally {
		tui.stop({ preserveScreen: true });
	}
});

test("Alt+L auto-opens and focuses Margin Overview from Alt+. hidden and /btw-suspended states", () => {
	withHermeticEnv(() => {
		const tui = new TuiAltScreen(
			{
				columns: 100,
				rows: 24,
				kittyProtocolActive: false,
				start() {},
				stop() {},
				async drainInput() {},
				write() {},
				moveBy() {},
				hideCursor() {},
				showCursor() {},
				clearLine() {},
				clearFromCursor() {},
				clearScreen() {},
				setTitle() {},
				setProgress() {},
				setProgramStatus() {},
			},
			false,
		);
		const editor = {
			focused: false,
			render: (w) => [`EDITOR${" ".repeat(Math.max(0, w - 6))}`],
			invalidate() {},
			handleInput() {},
			onExtensionShortcut: () => false,
		};
		const centerDoc = new Container();
		centerDoc.addChild(editor);
		tui.setLayoutRoot(centerDoc);
		tui.start();
		tui.setFocus(editor);

		const handlers = new Map();
		const shortcuts = new Map();
		const busListeners = new Map();
		let btwCloseCalls = 0;
		const emit = (name, payload) => {
			if (name === "btw:close") btwCloseCalls += 1;
			for (const fn of busListeners.get(name) ?? []) fn(payload);
		};
		marginOverview({
			on(name, fn) {
				handlers.set(name, fn);
			},
			registerCommand() {},
			registerShortcut(key, opts) {
				shortcuts.set(key, opts.handler);
			},
			getThinkingLevel: () => "high",
			events: {
				on(name, fn) {
					if (!busListeners.has(name)) busListeners.set(name, new Set());
					busListeners.get(name).add(fn);
					return () => busListeners.get(name)?.delete(fn);
				},
				emit,
			},
		});

		const ctx = {
			mode: "tui",
			cwd: "/tmp/proj",
			model: { provider: "antigravity", id: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen", reasoning: true },
			getContextUsage: () => ({ tokens: 12_000 }),
			sessionManager: { getBranch: () => [] },
			ui: {
				theme: { appearance: "dark", fg: (_c, t) => t },
				notify() {},
				pasteToEditor() {},
				setFooter(factory) {
					factory(tui, ctx.ui.theme, {
						getGitBranch: () => "main",
						onBranchChange: () => () => {},
					});
				},
			},
		};

		try {
			handlers.get("session_start")({}, ctx);
			tui.renderNow();
			const initialScreen = tui.getScreenLines().map(stripAnsi).join("\n");
			assert.match(initialScreen, /\bSESS\b/);
			assert.equal(initialScreen.includes("alt+l focus"), false);

			// Hide via Alt+., then auto-open and focus directly via Alt+L
			shortcuts.get("alt+.")(ctx);
			tui.renderNow();
			assert.equal(tui.getScreenLines().map(stripAnsi).join("\n").includes("SESS"), false);
			assert.equal(tui.getFocusedComponent(), editor);

			shortcuts.get("alt+l")(ctx);
			tui.renderNow();
			assert.equal(tui.getFocusedComponent()?.capturesViewportInput, true);
			assert.equal(tui.getScreenLines().map(stripAnsi).join("\n").includes("j/k scroll"), false);

			// Pressing Alt+L again unfocuses while leaving Margin Overview open
			shortcuts.get("alt+l")(ctx);
			tui.renderNow();
			assert.equal(tui.getFocusedComponent(), editor);
			const restoredScreen = tui.getScreenLines().map(stripAnsi).join("\n");
			assert.match(restoredScreen, /\bSESS\b/);
			assert.equal(restoredScreen.includes("alt+l focus"), false);

			// Suspend via margin:suspend (/btw open), then verify short pane (12 rows) does not close /btw on Alt+L
			emit("margin:suspend");
			tui.renderNow();
			assert.equal(tui.getScreenLines().map(stripAnsi).join("\n").includes("SESS"), false);
			assert.equal(btwCloseCalls, 0);

			tui.terminal.rows = 12;
			shortcuts.get("alt+l")(ctx);
			assert.equal(btwCloseCalls, 0);
			tui.terminal.rows = 24;

			shortcuts.get("alt+l")(ctx);
			tui.renderNow();
			assert.equal(btwCloseCalls, 1);
			assert.equal(tui.getFocusedComponent()?.capturesViewportInput, true);
			assert.equal(tui.getScreenLines().map(stripAnsi).join("\n").includes("j/k scroll"), false);
		} finally {
			handlers.get("session_shutdown")({}, ctx);
			tui.stop({ preserveScreen: true });
		}
	});
});

test("MarginOverviewComponent hugs right edge, shortens labels, adapts vertical density, and rebalances dual dock at 140 cols", () => {
	const store = new MarginStore();
	store.state.isAgy = true;
	store.state.cwd = "/tmp/project";
	store.state.diagEnabled = true;
	store.state.diagErrors = 0;
	store.state.modelId = "antigravity/gemini-4-hydrogen";
	store.state.quota = {
		fetchedAtMs: Date.parse("2026-12-21T02:48:00Z"),
		groups: [
			{
				key: "gemini",
				name: "Gemini Models",
				shortName: "Gemini",
				buckets: [
					{ id: "gemini-weekly", window: "weekly", pct: 84, resetAtMs: Date.parse("2026-12-25T02:48:00Z") },
				],
			},
		],
	};
	store.state.quotaFetchedAt = Date.parse("2026-12-21T02:48:00Z");

	const width = 32;
	const rows = 26;
	const tui = { terminal: { rows, columns: 140 }, requestRender() {} };
	const comp = new MarginOverviewComponent(
		store,
		tui,
		() => ({ appearance: "dark" }),
		() => null,
		() => {},
		{ fullHeight: true },
	);

	// 1. Short/light turn stays spanned without 3-line canyons and hugs right edge (rightPad = 0)
	store.state.overview = {
		about: { summary: "Short summary", topics: ["Compact layout"], running: false, failed: false },
		status: "working",
		waitingAgents: 0,
		ask: "Short ask",
		wants: "Short ask",
		wantsSource: "agent",
		take: { stance: "fine", label: "clear", why: "" },
		steps: [{ index: 1, text: "Single step", status: "in_progress", agents: [] }],
		stepProgress: { done: 0, total: 1, active: 1, activeText: "Single step", label: "0/1" },
		outcome: { kind: "clear", mark: "✓", label: "clear", summary: "ok" },
		reported: true,
		previous: null,
		watchdog: { enabled: true, status: "ok", turnSteps: 1, turnTools: 1, elapsedMs: 12_000, alert: null },
		used: { files: 0, memory: 0, learnings: 0, skills: 0, shell: 0, web: 0, agents: 0 },
		usedDetails: {},
		lastStepAt: "2026-12-21T02:48:00Z",
	};
	comp.invalidate();
	const lightLines = comp.render(width);
	assert.equal(lightLines.length, rows);
	for (const l of lightLines) assert.equal(visibleWidth(l), width);
	const lightPlain = lightLines.map(stripAnsi);
	assert.match(lightPlain[0], /^│ SESS {2}Short summary\s+$/);
	assert.equal(lightPlain[1], `│${" ".repeat(width - 1)}`);
	assert.match(lightPlain[2], /^│ TOPIC Compact layout\s+$/);
	assert.match(lightPlain[3], /^│ {7}─+$/);
	assert.equal(lightPlain[3].endsWith("─"), true);
	assert.equal(lightPlain[4], `│${" ".repeat(width - 1)}`);
	assert.match(lightPlain[5], /^│ ASK {3}Short ask\s+$/);
	assert.equal(lightPlain[6], `│${" ".repeat(width - 1)}`);
	assert.match(lightPlain[7], /^│ TAKE {2}✓ clear\s+$/);
	assert.doesNotMatch(lightPlain.join("\n"), /│ {31}\n│ {7}─+\n│ {31}/);
	const statusLine = lightPlain.find((l) => l.includes("working"));
	assert.ok(statusLine);
	assert.match(statusLine, /d✓.*w✓.*0\/1$/);
	const ruleFull = lightPlain.find((l) => l === `│ ${"─".repeat(width - 2)}`);
	assert.ok(ruleFull, "expected full rule hugging right edge with zero trailing spaces");

	// 2. Long/crowded turn compacts blanks, single-lines USED previews, keeps all 7 steps un-scrolled, and maps '3' -> learnings modal
	store.state.overview = {
		...store.state.overview,
		steps: Array.from({ length: 7 }, (_, i) => ({
			index: i + 1,
			text: `Step ${i + 1}`,
			status: i < 2 ? "completed" : i === 2 ? "in_progress" : "pending",
			agents: [],
		})),
		stepProgress: { done: 2, total: 7, active: 3, activeText: "Step 3", label: "2/7" },
		outcome: { kind: "clear", mark: "✓", label: "clear", summary: "ok" },
		used: { files: 3, memory: 1, learnings: 2, skills: 1, shell: 0, web: 0, agents: 0 },
		usedDetails: {
			files: {
				main: 3,
				agents: 0,
				items: [
					{
						reader: "main",
						name: "/tmp/very-long-render-file.ts",
						short: "very-long-render-file.ts",
						count: 2,
						source: "edit",
					},
					{
						reader: "main",
						name: "/tmp/another-long-file.ts",
						short: "another-long-file.ts",
						count: 1,
						source: "read",
					},
				],
			},
			memory: {
				main: 1,
				agents: 0,
				items: [{ reader: "main", name: "memory-note.md", short: "memory-note.md", count: 1, source: "memory" }],
			},
			learnings: {
				main: 2,
				agents: 0,
				items: [{ reader: "main", name: "docs/learnings/foo.md", short: "foo.md", count: 2, source: "read" }],
			},
			skills: {
				main: 1,
				agents: 0,
				items: [{ reader: "main", name: "review", short: "review", count: 1, source: "skill" }],
			},
		},
	};
	comp.invalidate();
	const denseLines = comp.render(width);
	assert.equal(denseLines.length, rows);
	for (const l of denseLines) assert.equal(visibleWidth(l), width);
	const densePlain = denseLines.map(stripAnsi).join("\n");
	for (let i = 1; i <= 7; i++) assert.match(densePlain, new RegExp(`Step ${i}`));
	assert.doesNotMatch(densePlain, /↑|↓ \d+ more/);
	assert.match(densePlain, /USED\s+files\s+3\s+/);
	assert.match(densePlain, /learn\s+2\s+/);
	assert.doesNotMatch(densePlain, /learnings\s+2/);
	const denseStatus = denseLines.map(stripAnsi).find((l) => l.includes("working"));
	assert.ok(denseStatus);
	assert.match(denseStatus, /d✓.*w✓.*2\/7$/);

	// Pressing '3' still opens the raw 'learnings' modal
	store.state.focused = true;
	comp.handleInput("3");
	assert.equal(store.state.modal?.kind, "used");
	assert.equal(store.state.modal?.category, "learnings");
	const modalLines = comp.render(width);
	for (const l of modalLines) assert.equal(visibleWidth(l), width);
	assert.match(modalLines.map(stripAnsi).join("\n"), /Used: learnings/);

	// paintLine w=1 guard returns exact 1-column border
	const narrowPt = createPanelTheme({ appearance: "dark" });
	assert.equal(visibleWidth(paintLine("hello", 1, narrowPt)), 1);

	// Tight height (14 rows, 2-row PLAN): USED hides cleanly when it would crowd out PLAN rows
	const tightTui = { terminal: { rows: 14, columns: 100 }, requestRender() {} };
	const tightComp = new MarginOverviewComponent(
		store,
		tightTui,
		() => ({ appearance: "dark" }),
		() => null,
		() => {},
		{ fullHeight: true },
	);
	store.state.modal = null;
	store.state.focused = false;
	store.state.overview = {
		...store.state.overview,
		about: { summary: "Short summary", topics: ["T1"], running: false, failed: false },
		ask: "Short ask",
		steps: [
			{ index: 1, text: "First step", status: "completed", agents: [] },
			{ index: 2, text: "Second step", status: "in_progress", agents: [] },
		],
		stepProgress: { done: 1, total: 2, active: 2, activeText: "Second step", label: "1/2" },
		outcome: { kind: "clear", mark: "✓", label: "clear", summary: "ok" },
		used: { files: 2, memory: 1, learnings: 1, skills: 1, shell: 0, web: 0, agents: 0 },
		usedDetails: {
			files: {
				main: 2,
				agents: 0,
				items: [{ reader: "main", name: "/tmp/a.ts", short: "a.ts", count: 2, source: "read" }],
			},
			memory: {
				main: 1,
				agents: 0,
				items: [{ reader: "main", name: "m.md", short: "m.md", count: 1, source: "memory" }],
			},
			learnings: {
				main: 1,
				agents: 0,
				items: [{ reader: "main", name: "l.md", short: "l.md", count: 1, source: "read" }],
			},
			skills: {
				main: 1,
				agents: 0,
				items: [{ reader: "main", name: "s", short: "s", count: 1, source: "skill" }],
			},
		},
	};
	const tightLines = tightComp.render(22);
	assert.equal(tightLines.length, 14);
	for (const l of tightLines) assert.equal(visibleWidth(l), 22);
	const tightPlain = tightLines.map(stripAnsi).join("\n");
	assert.match(tightPlain, /First step/);
	assert.match(tightPlain, /Second step/);
	assert.doesNotMatch(tightPlain, /\bUSED\b/);

	// 3. Real margin-overview dock registration + left sidebar rebalances to 32 / 76 / 32 at 140 cols
	const dockTui = new TuiAltScreen(
		{
			columns: 140,
			rows: 24,
			kittyProtocolActive: false,
			start() {},
			stop() {},
			async drainInput() {},
			write() {},
			moveBy() {},
			hideCursor() {},
			showCursor() {},
			clearLine() {},
			clearFromCursor() {},
			clearScreen() {},
			setTitle() {},
			setProgress() {},
			setProgramStatus() {},
		},
		false,
	);
	const centerDoc = new Container();
	centerDoc.addChild(new Text("CENTER_140", 0, 0));
	dockTui.setLayoutRoot(centerDoc);
	dockTui.start();
	const handlers = new Map();
	marginOverview({
		on(name, fn) {
			handlers.set(name, fn);
		},
		registerCommand() {},
		registerShortcut() {},
		getThinkingLevel: () => "high",
		events: { on: () => () => {}, emit() {} },
	});
	const ctx = {
		mode: "tui",
		cwd: "/tmp/proj",
		model: { provider: "antigravity", id: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen", reasoning: true },
		getContextUsage: () => ({ tokens: 12_000 }),
		sessionManager: { getBranch: () => [] },
		ui: {
			theme: { appearance: "dark", fg: (_c, t) => t },
			notify() {},
			pasteToEditor() {},
			setFooter(factory) {
				factory(dockTui, ctx.ui.theme, {
					getGitBranch: () => "main",
					onBranchChange: () => () => {},
				});
			},
		},
	};
	let leftSlot = null;
	try {
		handlers.get("session_start")({}, ctx);
		const dock = dockTui[Symbol.for("pi.extensions.rightDock.v1")];
		assert.ok(dock, "margin-overview should register on shared RightDock");
		leftSlot = dock.register({
			id: "left-check",
			side: "left",
			priority: 10,
			component: { render: (w) => Array.from({ length: 24 }, () => `${"L".repeat(w - 1)}│`), invalidate() {} },
			isVisible: () => true,
			preferredWidth: (cols, _rows, both) =>
				both
					? Math.min(34, Math.max(26, Math.floor(cols * 0.23)))
					: Math.min(36, Math.max(26, Math.floor(cols * 0.24))),
		});
		dockTui.renderNow();
		const frame = dockTui.getScreenLines().map(stripAnsi);
		assert.equal(frame[0].indexOf("│"), 31, "left sidebar should be 32 cols");
		assert.equal(frame[0].lastIndexOf("│"), 140 - 32, "margin-overview should be 32 cols at 140 cols");
		leftSlot.dispose();
		leftSlot = null;

		// Solo margin-overview at 140 cols uses 26% (36 cols)
		dockTui.renderNow();
		const soloFrame = dockTui.getScreenLines().map(stripAnsi);
		assert.equal(soloFrame[0].lastIndexOf("│"), 140 - 36, "solo margin-overview should be 36 cols at 140 cols");
	} finally {
		leftSlot?.dispose();
		handlers.get("session_shutdown")({}, ctx);
		dockTui.stop({ preserveScreen: true });
		store.dispose();
	}
});

async function waitForMargin(predicate, timeoutMs = 2500) {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		if (predicate()) return;
		await new Promise((resolve) => setTimeout(resolve, 20));
	}
	assert.equal(predicate(), true, `Timed out waiting after ${timeoutMs}ms`);
}

function createMarginSyncHarness(cwd = "/tmp/proj", tokens = 12_000) {
	const tui = new TuiAltScreen(
		{
			columns: 100,
			rows: 24,
			kittyProtocolActive: false,
			start() {},
			stop() {},
			async drainInput() {},
			write() {},
			moveBy() {},
			hideCursor() {},
			showCursor() {},
			clearLine() {},
			clearFromCursor() {},
			clearScreen() {},
			setTitle() {},
			setProgress() {},
			setProgramStatus() {},
		},
		false,
	);
	const editor = {
		focused: false,
		render: (w) => [`EDITOR${" ".repeat(Math.max(0, w - 6))}`],
		invalidate() {},
		handleInput() {},
		onExtensionShortcut: () => false,
	};
	const centerDoc = new Container();
	centerDoc.addChild(editor);
	tui.setLayoutRoot(centerDoc);
	tui.start();
	tui.setFocus(editor);

	const handlers = new Map();
	const shortcuts = new Map();
	const busListeners = new Map();
	let btwCloseCalls = 0;
	let footer = null;
	const emit = (name, payload) => {
		if (name === "btw:close") btwCloseCalls += 1;
		for (const fn of busListeners.get(name) ?? []) fn(payload);
	};

	marginOverview({
		on(name, fn) {
			handlers.set(name, fn);
		},
		registerCommand() {},
		registerShortcut(key, opts) {
			shortcuts.set(key, opts.handler);
		},
		getThinkingLevel: () => "high",
		events: {
			on(name, fn) {
				if (!busListeners.has(name)) busListeners.set(name, new Set());
				busListeners.get(name).add(fn);
				return () => busListeners.get(name)?.delete(fn);
			},
			emit,
		},
	});

	const ctx = {
		mode: "tui",
		hasUI: true,
		cwd,
		model: { provider: "antigravity", id: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen", reasoning: true },
		getContextUsage: () => ({ tokens }),
		sessionManager: { getBranch: () => [] },
		ui: {
			theme: { appearance: "dark", fg: (_c, t) => t },
			notify() {},
			pasteToEditor() {},
			setFooter(factory) {
				footer = factory(tui, ctx.ui.theme, {
					getGitBranch: () => "main",
					onBranchChange: () => () => {},
				});
			},
		},
	};

	return {
		tui,
		editor,
		ctx,
		shortcuts,
		emit,
		getBtwCloseCalls: () => btwCloseCalls,
		start() {
			handlers.get("session_start")({}, ctx);
		},
		renderScreen() {
			tui.renderNow();
			return tui.getScreenLines().map(stripAnsi).join("\n");
		},
		renderFooter(width = 100) {
			return stripAnsi((footer?.render(width) ?? [""])[0] ?? "");
		},
		shutdown() {
			footer?.dispose?.();
			handlers.get("session_shutdown")({}, ctx);
			tui.stop({ preserveScreen: true });
		},
	};
}

test("cross-session Margin sync persists sidebarHidden, unfocuses dock, boots hidden, preserves local /btw, and updates footer threshold", async () => {
	await withHermeticEnv(async ({ agentDir }) => {
		const a = createMarginSyncHarness();
		const b = createMarginSyncHarness();
		let c;
		try {
			a.start();
			b.start();

			assert.match(b.renderFooter(), /12k\/300k \(4%\)/);

			// Focus Margin in B, then hide from A -> persists, hides B, and unfocuses B back to editor.
			b.shortcuts.get("alt+l")(b.ctx);
			assert.equal(b.tui.getFocusedComponent()?.capturesViewportInput, true);

			a.shortcuts.get("alt+.")(a.ctx);
			assert.equal(readPiAgyConfig(agentDir).marginOverview.sidebarHidden, true);

			await waitForMargin(() => {
				const screen = b.renderScreen();
				return !screen.includes("SESS") && b.tui.getFocusedComponent() === b.editor;
			});

			// Fresh instance C boots hidden while sidebarHidden is persisted true.
			c = createMarginSyncHarness();
			c.start();
			assert.equal(c.renderScreen().includes("SESS"), false);

			// Open /btw in B, then unhide from A -> C shows while B keeps /btw open until margin:resume.
			b.emit("margin:suspend");
			a.shortcuts.get("alt+.")(a.ctx);
			assert.equal(readPiAgyConfig(agentDir).marginOverview.sidebarHidden, false);

			await waitForMargin(() => c.renderScreen().includes("SESS"));
			await new Promise((resolve) => setTimeout(resolve, 200));
			assert.equal(b.getBtwCloseCalls(), 0);
			assert.equal(b.renderScreen().includes("SESS"), false);

			b.emit("margin:resume");
			assert.equal(b.renderScreen().includes("SESS"), true);

			// External autoCompact.thresholdTokens update refreshes B's bottom footer live.
			updatePiAgySection(agentDir, "autoCompact", { enabled: true, thresholdTokens: 200_000 });
			await waitForMargin(() => b.renderFooter().includes("12k/200k (6%)"));

			// Corrupt/mid-write pi-agy.json preserves current footer threshold and visibility.
			writeFileSync(join(agentDir, "pi-agy.json"), "{broken", "utf8");
			await new Promise((resolve) => setTimeout(resolve, 240));
			assert.match(b.renderFooter(), /12k\/200k \(6%\)/);
			assert.equal(b.renderScreen().includes("SESS"), true);
		} finally {
			a.shutdown();
			b.shutdown();
			c?.shutdown();
		}
	});
});

test("createTmuxParkedPoller coalesces concurrent tmux checks and ignores stale responses after setParked or dispose", async () => {
	const resolvers = [];
	const transitions = [];
	let env = { TMUX: "/tmp/tmux-1/default,1,0", TMUX_PANE: "%5", PI_MUX_TMUX_SOCKET: "sock-a" };

	const poller = createTmuxParkedPoller({
		getEnv: () => env,
		execTmux: () =>
			new Promise((resolve) => {
				resolvers.push(resolve);
			}),
		onParkedChange: (parked) => {
			transitions.push(parked);
		},
	});

	poller.check();
	poller.check();
	poller.check();
	assert.equal(resolvers.length, 1);

	resolvers.shift()({ stdout: "_pi-mux\n" });
	await new Promise((r) => setTimeout(r, 0));
	assert.equal(poller.isParked(), true);
	assert.deepEqual(transitions, [true]);
	assert.equal(resolvers.length, 1);

	poller.setParked(false);
	assert.equal(poller.isParked(), false);
	assert.deepEqual(transitions, [true, false]);

	resolvers.shift()({ stdout: "_pi-mux\n" });
	await new Promise((r) => setTimeout(r, 0));
	assert.equal(poller.isParked(), false);
	assert.deepEqual(transitions, [true, false]);

	poller.check();
	assert.equal(resolvers.length, 1);
	poller.dispose();
	resolvers.shift()({ stdout: "_pi-mux\n" });
	await new Promise((r) => setTimeout(r, 0));
	assert.equal(poller.isParked(), false);

	poller.reset();
	poller.setParked(true);
	env = {};
	poller.check();
	assert.equal(poller.isParked(), false);
});

test("alt-leader encodes shortcuts for legacy and Kitty protocols and parses bare Alt Kitty events", () => {
	assert.equal(encodeShortcutSequence("alt+s", false), "\x1bs");
	assert.equal(encodeShortcutSequence("alt+[", false), "\x1b[");
	assert.equal(encodeShortcutSequence("alt+s", true), `\x1b[${"s".codePointAt(0)};3u`);
	assert.equal(encodeShortcutSequence("ctrl+s", false), null);

	setKittyProtocolActive(true);
	try {
		assert.equal(encodeShortcutSequence("alt+n"), `\x1b[${"n".codePointAt(0)};3u`);
	} finally {
		setKittyProtocolActive(false);
	}

	assert.equal(parseBareAltKittyEvent("\x1b[57443u"), "press");
	assert.equal(parseBareAltKittyEvent("\x1b[57443;1:1u"), "press");
	assert.equal(parseBareAltKittyEvent("\x1b[57443;1:3u"), "release");
	assert.equal(parseBareAltKittyEvent("\x1b[57449;1:3u"), "release");
	assert.equal(parseBareAltKittyEvent("\x1b[57443;1:2u"), null);
	assert.equal(parseBareAltKittyEvent("\x1b[97;3u"), null);

	assert.equal(ALT_LEADER_BINDINGS.x?.kind, "shortcut");
	assert.equal(ALT_LEADER_BINDINGS.x?.keyId, "alt+x");
	assert.equal(ALT_LEADER_BINDINGS.d?.kind, "shortcut");
	assert.equal(ALT_LEADER_BINDINGS.d?.keyId, "alt+d");
	assert.equal(ALT_LEADER_BINDINGS["1"]?.kind, "acp-mode");
	assert.equal(ALT_LEADER_BINDINGS["?"]?.kind, "pin");
	assert.equal(ALT_LEADER_BINDINGS.f?.kind, "event");
	assert.equal(ALT_LEADER_BINDINGS.f?.event, "btw:toggle-fullscreen");
	assert.equal(ALT_LEADER_BINDINGS.y?.kind, "event");
	assert.equal(ALT_LEADER_BINDINGS.y?.event, "chat-media:clip");
	assert.equal(ALT_LEADER_BINDINGS.a?.kind, "event");
	assert.equal(ALT_LEADER_BINDINGS.a?.event, "chat-media:attach");
	assert.equal(ALT_LEADER_BINDINGS.v?.kind, "event");
	assert.equal(ALT_LEADER_BINDINGS.v?.event, "chat-media:view");
});

test("AltLeaderComponent renders full dock layout and compact <=14-row narrow overlay with PANELS visible", () => {
	const compFull = new AltLeaderComponent({
		getTheme: () => ({ appearance: "dark" }),
		getAcpMode: () => "auto",
		isPinned: () => false,
		getRows: () => 28,
	});
	const fullLines = compFull.render(31);
	assert.equal(fullLines.length, 28);
	for (const line of fullLines) {
		assert.equal(visibleWidth(line), 31);
	}
	const fullPlain = fullLines.map(stripAnsi).join("\n");
	assert.match(fullPlain, /SESSIONS/);
	assert.match(fullPlain, /Close/);
	assert.match(fullPlain, /Delete/);
	assert.match(fullPlain, /ACP & MODEL/);
	assert.match(fullPlain, /PANELS/);
	assert.match(fullPlain, /\[auto\]/);
	assert.match(fullPlain, /Tab cycle · Esc to exit/);

	const compCompact = new AltLeaderComponent({
		getTheme: () => ({ appearance: "dark" }),
		getAcpMode: () => "plan",
		isPinned: () => true,
		getRows: () => 14,
	});
	const compactLines = compCompact.render(34);
	assert.ok(compactLines.length <= 14);
	for (const line of compactLines) {
		assert.equal(visibleWidth(line), 34);
	}
	const compactPlain = compactLines.map(stripAnsi).join("\n");
	assert.match(compactPlain, /SESSIONS/);
	assert.match(compactPlain, /Close/);
	assert.match(compactPlain, /Delete/);
	assert.match(compactPlain, /ACP & MODEL/);
	assert.match(compactPlain, /PANELS/);
	assert.match(compactPlain, /\[plan\]/);
	assert.match(compactPlain, /Tab · Esc/);
});

test("marginOverview Alt Leader Mode dispatches 1-shot shortcuts, preserves /btw focus, and guards <52x12", async () => {
	const dir = mkdtempSync(join(tmpdir(), "margin-leader-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	try {
		process.env.PI_CODING_AGENT_DIR = dir;
		const listeners = new Map();
		const handlers = new Map();
		const shortcuts = new Map();
		const commands = new Map();
		const notifications = [];
		const dispatched = [];
		const inputListeners = [];

		const pi = {
			events: {
				on: (name, fn) => {
					if (!listeners.has(name)) listeners.set(name, new Set());
					listeners.get(name).add(fn);
					return () => listeners.get(name)?.delete(fn);
				},
				emit: (name, payload) => {
					for (const fn of listeners.get(name) ?? []) fn(payload);
				},
			},
			on: (name, fn) => {
				if (!handlers.has(name)) handlers.set(name, []);
				handlers.get(name).push(fn);
			},
			getThinkingLevel: () => "high",
			registerShortcut: (k, def) => shortcuts.set(k, def),
			registerCommand: (k, def) => commands.set(k, def),
		};

		const terminal = {
			columns: 120,
			rows: 28,
			kittyProtocolActive: false,
			start() {},
			stop() {},
			async drainInput() {},
			write() {},
			moveBy() {},
			hideCursor() {},
			showCursor() {},
			clearLine() {},
			clearFromCursor() {},
			clearScreen() {},
			setTitle() {},
			setProgress() {},
			setProgramStatus() {},
		};
		const tui = new TuiAltScreen(terminal, false);
		tui.addInputListener = (fn) => {
			inputListeners.push(fn);
			return () => {
				const idx = inputListeners.indexOf(fn);
				if (idx >= 0) inputListeners.splice(idx, 1);
			};
		};
		const editor = {
			render: () => ["EDITOR"],
			invalidate() {},
			onExtensionShortcut: (data) => {
				dispatched.push(data);
				return true;
			},
		};
		tui.setLayoutRoot(editor);
		tui.start();

		const ctx = {
			mode: "tui",
			hasUI: true,
			cwd: dir,
			model: { provider: "antigravity", id: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen", reasoning: true },
			sessionManager: { getBranch: () => [] },
			getContextUsage: () => ({ tokens: 1000 }),
			ui: {
				theme: { appearance: "dark" },
				notify: (msg) => notifications.push(msg),
				pasteToEditor: () => {},
				setFooter: (factory) => {
					factory(
						tui,
						{ appearance: "dark", fg: (_c, t) => t },
						{
							getGitBranch: () => "main",
							onBranchChange: () => () => {},
						},
					);
				},
				custom: async () => undefined,
			},
		};

		marginOverview(pi);
		for (const fn of handlers.get("session_start") ?? []) fn({}, ctx);
		assert.ok(shortcuts.has("alt+space"));
		assert.ok(commands.has("keys"));
		assert.equal(inputListeners.length, 1);

		// Open 1-shot leader via Alt+Space and dispatch 's' -> alt+s
		await commands.get("keys").handler("", ctx);
		const res = inputListeners[0]("s");
		assert.deepEqual(res, { consume: true });
		assert.ok(dispatched.includes("\x1bs"));

		// Verify alt-leader preferredWidth matches margin-overview width (32 cols at 140x28 with both docks)
		const dockSym = Symbol.for("pi.extensions.rightDock.v1");
		const dock = tui[dockSym];
		assert.ok(dock);
		const leftPane = dock.register({
			id: "test-left",
			side: "left",
			priority: 10,
			component: { render: () => ["L"], invalidate() {} },
			isVisible: () => true,
		});
		terminal.columns = 140;
		const rightHost = dock.splitRoot.entries?.[2]?.component;
		const overviewWidth = dock.splitRoot.entries?.[2]?.visible?.({ width: 140, height: 28 })
			? dock.splitRoot.entries[2].basis
			: -1;
		await commands.get("keys").handler("pin", ctx);
		const leaderVisible = dock.splitRoot.entries?.[2]?.visible?.({ width: 140, height: 28 });
		const leaderWidth = leaderVisible ? dock.splitRoot.entries[2].basis : -1;
		assert.equal(overviewWidth, 32);
		assert.equal(leaderWidth, 32);
		leftPane.dispose();
		terminal.columns = 120;

		// Pinned Keys leaves normal typing unconsumed, re-arms on Alt+Space, dispatches 's' while staying pinned, and unpins on Alt+Space -> '?'
		assert.equal(inputListeners[0]("a"), undefined);
		assert.equal(dock.getHeaderRows("right"), 0);
		const pinnedLines = rightHost.render(32);
		assert.equal(pinnedLines.length, 28);
		const pinnedBody = pinnedLines.map(stripAnsi).join("\n");
		assert.equal(pinnedBody.includes("Overview · /btw"), false);
		assert.match(pinnedBody, /KEYS · PINNED/);

		dispatched.length = 0;
		assert.deepEqual(inputListeners[0]("\x1b "), { consume: true });
		const armedBody = rightHost.render(32).map(stripAnsi).join("\n");
		assert.match(armedBody, /1-shot/);
		assert.deepEqual(inputListeners[0]("s"), { consume: true });
		assert.ok(dispatched.includes("\x1bs"));
		assert.match(rightHost.render(32).map(stripAnsi).join("\n"), /KEYS · PINNED/);
		assert.equal(inputListeners[0]("a"), undefined);

		// Unpin via Alt+Space -> '?' restores Overview
		assert.deepEqual(inputListeners[0]("\x1b "), { consume: true });
		assert.deepEqual(inputListeners[0]("?"), { consume: true });
		const restoredLines = rightHost.render(32);
		assert.equal(restoredLines.length, 28);
		const restoredBody = restoredLines.map(stripAnsi).join("\n");
		assert.doesNotMatch(restoredBody, /KEYS/);
		assert.equal(restoredBody.includes("Overview · /btw"), false);

		// Verify /btw focus is NOT re-requested when leader is dismissed
		let btwSelectEmits = 0;
		const unsubWatch = pi.events.on("right-dock:select-tab", (p) => {
			if (p?.id === "btw-chat") btwSelectEmits += 1;
		});
		pi.events.emit("margin:suspend", undefined);
		await commands.get("keys").handler("", ctx);
		inputListeners[0]("\x1b");
		assert.equal(btwSelectEmits, 0);
		unsubWatch();

		// Guard < 52x12
		terminal.columns = 48;
		terminal.rows = 10;
		await commands.get("keys").handler("", ctx);
		assert.ok(notifications.some((m) => /52x12/.test(m)));

		for (const fn of handlers.get("session_shutdown") ?? []) fn({}, ctx);
		tui.stop({ preserveScreen: true });
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		rmSync(dir, { recursive: true, force: true });
	}
});

test("Alt+Space while /btw is open hides Left, keeps 50/50 chat widths, renders far-right /BTW Keys, and honors pre-hidden Left and ,/h", async () => {
	const dir = mkdtempSync(join(tmpdir(), "margin-btw-leader-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	try {
		process.env.PI_CODING_AGENT_DIR = dir;
		const listeners = new Map();
		const handlers = new Map();
		const commands = new Map();
		const inputListeners = [];
		const dispatched = [];
		let leftHidden = false;

		const pi = {
			events: {
				on: (name, fn) => {
					if (!listeners.has(name)) listeners.set(name, new Set());
					listeners.get(name).add(fn);
					return () => listeners.get(name)?.delete(fn);
				},
				emit: (name, payload) => {
					for (const fn of listeners.get(name) ?? []) fn(payload);
				},
			},
			on: (name, fn) => {
				if (!handlers.has(name)) handlers.set(name, []);
				handlers.get(name).push(fn);
			},
			getThinkingLevel: () => "high",
			registerShortcut: () => {},
			registerCommand: (k, def) => commands.set(k, def),
		};

		const terminal = {
			columns: 160,
			rows: 28,
			kittyProtocolActive: false,
			start() {},
			stop() {},
			async drainInput() {},
			write() {},
			moveBy() {},
			hideCursor() {},
			showCursor() {},
			clearLine() {},
			clearFromCursor() {},
			clearScreen() {},
			setTitle() {},
			setProgress() {},
			setProgramStatus() {},
		};
		const tui = new TuiAltScreen(terminal, false);
		tui.addInputListener = (fn) => {
			inputListeners.push(fn);
			return () => {
				const idx = inputListeners.indexOf(fn);
				if (idx >= 0) inputListeners.splice(idx, 1);
			};
		};
		const editor = {
			render: (w) => Array.from({ length: 28 }, () => `MAIN${" ".repeat(Math.max(0, w - 4))}`),
			invalidate() {},
			onExtensionShortcut: (data) => {
				dispatched.push(data);
				if (data === "\x1b,") {
					leftHidden = !leftHidden;
					leftSlot?.sync();
				} else if (data === "\x1bh") {
					leftHidden = false;
					leftSlot?.sync();
					leftSlot?.focus();
				}
				return true;
			},
		};
		tui.setLayoutRoot(editor);
		tui.start();

		const ctx = {
			mode: "tui",
			hasUI: true,
			cwd: dir,
			model: { provider: "antigravity", id: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen", reasoning: true },
			sessionManager: { getBranch: () => [] },
			getContextUsage: () => ({ tokens: 1000 }),
			ui: {
				theme: { appearance: "dark", fg: (_c, t) => t },
				notify() {},
				pasteToEditor() {},
				setFooter: (factory) => {
					factory(tui, ctx.ui.theme, { getGitBranch: () => "main", onBranchChange: () => () => {} });
				},
				custom: async () => undefined,
			},
		};

		let leftSlot = null;
		let btwSlot = null;
		marginOverview(pi);
		for (const fn of handlers.get("session_start") ?? []) fn({}, ctx);

		const dock = tui[Symbol.for("pi.extensions.rightDock.v1")];
		assert.ok(dock);
		leftSlot = dock.register({
			id: "session-mux-opened",
			side: "left",
			priority: 10,
			isVisible: () => !leftHidden,
			preferredWidth: (cols, _rows, both, dctx) =>
				dctx?.rightPaneId === "btw-chat"
					? computeCompactLeftWidth(cols)
					: both
						? Math.min(34, Math.max(26, Math.floor(cols * 0.23)))
						: 36,
			component: { render: (w) => Array.from({ length: 28 }, () => `L`.repeat(w)), invalidate() {} },
		});
		const btwOpenFlag = true;
		btwSlot = dock.register({
			id: "btw-chat",
			side: "right",
			priority: 20,
			equalCenterSplit: true,
			isVisible: () => btwOpenFlag,
			preferredWidth: (cols, _rows, both, dctx) => {
				const rail = both || dctx?.farRightVisible ? computeCompactLeftWidth(cols) : 0;
				return Math.max(24, Math.floor((cols - rail) / 2));
			},
			component: { render: (w) => Array.from({ length: 27 }, () => `B`.repeat(w)), invalidate() {} },
		});
		pi.events.emit("margin:suspend", undefined);
		btwSlot.sync();

		tui.renderNow();
		assert.deepEqual(
			(tui.currentLayout?.root?.children ?? []).map((c) => c.rect.width),
			[25, 68, 67],
		);

		// Open 1-shot Alt+Space while /btw is open -> Left hidden, Main=68, /btw=67, Keys=25 on far-right with /BTW section
		inputListeners[0]("\x1b ");
		tui.renderNow();
		assert.deepEqual(
			(tui.currentLayout?.root?.children ?? []).map((c) => c.rect.width),
			[68, 67, 25],
		);
		const pushedScreen = tui.getScreenLines().map(stripAnsi).join("\n");
		assert.match(pushedScreen, /\/BTW/);
		assert.match(pushedScreen, /\^P Model/);
		assert.match(pushedScreen, /\^T\/W Tab/);
		assert.match(pushedScreen, /\^X Copy/);
		assert.equal(pushedScreen.includes("LLLLL"), false);

		// Esc restores Left=25, Main=68, /btw=67
		inputListeners[0]("\x1b");
		tui.renderNow();
		assert.deepEqual(
			(tui.currentLayout?.root?.children ?? []).map((c) => c.rect.width),
			[25, 68, 67],
		);

		// Pin Keys, then press Alt+Space -> 'h' unpins Keys and reveals+focuses Left
		await commands.get("keys").handler("pin", ctx);
		tui.renderNow();
		assert.deepEqual(
			(tui.currentLayout?.root?.children ?? []).map((c) => c.rect.width),
			[68, 67, 25],
		);
		inputListeners[0]("\x1b ");
		inputListeners[0]("h");
		tui.renderNow();
		assert.ok(dispatched.includes("\x1bh"));
		assert.deepEqual(
			(tui.currentLayout?.root?.children ?? []).map((c) => c.rect.width),
			[25, 68, 67],
		);
		assert.equal(leftSlot.isFocused(), true);
		leftSlot.unfocus();

		// Pre-hidden Left stays hidden after Alt+Space closes
		leftHidden = true;
		leftSlot.sync();
		tui.renderNow();
		assert.deepEqual(
			(tui.currentLayout?.root?.children ?? []).map((c) => c.rect.width),
			[80, 80],
		);
		inputListeners[0]("\x1b ");
		tui.renderNow();
		assert.deepEqual(
			(tui.currentLayout?.root?.children ?? []).map((c) => c.rect.width),
			[68, 67, 25],
		);
		inputListeners[0]("\x1b");
		tui.renderNow();
		assert.deepEqual(
			(tui.currentLayout?.root?.children ?? []).map((c) => c.rect.width),
			[80, 80],
		);

		btwSlot.dispose();
		leftSlot.dispose();
		for (const fn of handlers.get("session_shutdown") ?? []) fn({}, ctx);
		tui.stop({ preserveScreen: true });
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		rmSync(dir, { recursive: true, force: true });
	}
});

test("AltLeaderComponent swaps to WEB TASK on gemini-web, dispatches clicks accurately, and emits gemini-web:action", async () => {
	const webBindings = buildAltLeaderBindings(undefined, { isGeminiWeb: true });
	assert.equal(webBindings["1"], undefined);
	assert.equal(webBindings["2"], undefined);
	assert.equal(webBindings["3"], undefined);
	assert.equal(webBindings.s?.kind, "shortcut");
	assert.equal(webBindings.r?.event, "gemini-web:action");
	assert.deepEqual(webBindings.r?.payload, { action: "reload" });
	assert.deepEqual(webBindings.t?.payload, { action: "status" });
	assert.deepEqual(webBindings.w?.payload, { action: "chats" });
	assert.deepEqual(webBindings.o?.payload, { action: "open" });
	assert.deepEqual(webBindings.e?.payload, { action: "save" });
	assert.deepEqual(webBindings.g?.payload, { action: "config" });

	const clickedKeys = [];
	const compFull = new AltLeaderComponent({
		getTheme: () => ({ appearance: "dark" }),
		getAcpMode: () => "auto",
		isPinned: () => false,
		isGeminiWeb: () => true,
		getRows: () => 28,
		onKey: (k) => clickedKeys.push(k),
	});
	const fullLines = compFull.render(31);
	assert.equal(fullLines.length, 28);
	for (const line of fullLines) {
		assert.equal(visibleWidth(line), 31);
	}
	const fullPlain = fullLines.map(stripAnsi);
	const fullJoined = fullPlain.join("\n");
	assert.match(fullJoined, /WEB TASK/);
	assert.match(fullJoined, /Reload/);
	assert.match(fullJoined, /Status/);
	assert.match(fullJoined, /Chats/);
	assert.match(fullJoined, /Open/);
	assert.match(fullJoined, /Save/);
	assert.match(fullJoined, /Config/);
	assert.equal(fullJoined.includes("[auto]"), false);
	assert.equal(fullJoined.includes("[plan]"), false);

	const reloadRow = fullPlain.findIndex((l) => l.includes("r Reload"));
	const statusCol = fullPlain[reloadRow].indexOf("t Status");
	const reloadCol = fullPlain[reloadRow].indexOf("r Reload");
	assert.ok(reloadRow > 0 && reloadCol >= 2 && statusCol > reloadCol);

	assert.deepEqual(
		compFull.handleMouse({ type: "click", button: "left", x: reloadCol + 1, y: reloadRow, clickCount: 1 }),
		{
			handled: true,
			render: true,
		},
	);
	assert.deepEqual(
		compFull.handleMouse({ type: "click", button: "left", x: statusCol + 1, y: reloadRow, clickCount: 1 }),
		{
			handled: true,
			render: true,
		},
	);
	// Header click falls back to focus without dispatching a key
	assert.deepEqual(compFull.handleMouse({ type: "click", button: "left", x: 3, y: 0, clickCount: 1 }), {
		handled: true,
		render: false,
		focus: true,
	});
	assert.deepEqual(clickedKeys, ["r", "t"]);

	const compCompact = new AltLeaderComponent({
		getTheme: () => ({ appearance: "dark" }),
		getAcpMode: () => "plan",
		isPinned: () => true,
		isGeminiWeb: () => true,
		getRows: () => 14,
	});
	const compactLines = compCompact.render(34);
	assert.ok(compactLines.length <= 14);
	for (const line of compactLines) {
		assert.equal(visibleWidth(line), 34);
	}
	const compactJoined = compactLines.map(stripAnsi).join("\n");
	assert.match(compactJoined, /WEB TASK/);
	assert.match(compactJoined, /Reload/);
	assert.match(compactJoined, /Config/);
	assert.equal(compactJoined.includes("[plan]"), false);

	// End-to-end marginOverview Alt+Space -> r emits gemini-web:action { action: "reload" }
	const dir = mkdtempSync(join(tmpdir(), "margin-gw-leader-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	try {
		process.env.PI_CODING_AGENT_DIR = dir;
		const listeners = new Map();
		const handlers = new Map();
		const emittedActions = [];
		const inputListeners = [];
		const pi = {
			events: {
				on: (name, fn) => {
					if (!listeners.has(name)) listeners.set(name, new Set());
					listeners.get(name).add(fn);
					return () => listeners.get(name)?.delete(fn);
				},
				emit: (name, payload) => {
					if (name === "gemini-web:action") emittedActions.push(payload);
					for (const fn of listeners.get(name) ?? []) fn(payload);
				},
			},
			on: (name, fn) => {
				if (!handlers.has(name)) handlers.set(name, []);
				handlers.get(name).push(fn);
			},
			getThinkingLevel: () => "off",
			registerShortcut: () => {},
			registerCommand: () => {},
		};
		const terminal = {
			columns: 120,
			rows: 28,
			kittyProtocolActive: false,
			start() {},
			stop() {},
			async drainInput() {},
			write() {},
			moveBy() {},
			hideCursor() {},
			showCursor() {},
			clearLine() {},
			clearFromCursor() {},
			clearScreen() {},
			setTitle() {},
			setProgress() {},
			setProgramStatus() {},
		};
		const tui = new TuiAltScreen(terminal, { frameMs: 0 });
		tui.addInputListener = (fn) => {
			inputListeners.push(fn);
			return () => {
				const idx = inputListeners.indexOf(fn);
				if (idx >= 0) inputListeners.splice(idx, 1);
			};
		};
		tui.setLayoutRoot({ render: () => ["EDITOR"], invalidate() {} });
		tui.start();
		marginOverview(pi);
		const ctx = {
			cwd: dir,
			mode: "tui",
			hasUI: true,
			model: { provider: "gemini-web", id: "carbon:tasks" },
			sessionManager: { getBranch: () => [] },
			getContextUsage: () => undefined,
			ui: {
				theme: { appearance: "dark", fg: (_c, t) => t, bg: (_c, t) => t, getFgAnsi: () => "", getBgAnsi: () => "" },
				notify() {},
				pasteToEditor() {},
				custom: async () => undefined,
				setFooter(factory) {
					factory(tui, ctx.ui.theme, { getGitBranch: () => null, onBranchChange: () => () => {} });
				},
			},
		};
		for (const fn of handlers.get("session_start") ?? []) fn({}, ctx);
		inputListeners[0]("\x1b ");
		inputListeners[0]("r");
		assert.deepEqual(emittedActions, [{ action: "reload" }]);
		for (const fn of handlers.get("session_shutdown") ?? []) fn({}, ctx);
		tui.stop({ preserveScreen: true });
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		rmSync(dir, { recursive: true, force: true });
	}
});
