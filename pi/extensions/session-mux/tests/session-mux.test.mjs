import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import {
	chmodSync,
	existsSync,
	mkdirSync,
	mkdtempSync,
	readdirSync,
	readFileSync,
	rmSync,
	statSync,
	symlinkSync,
	utimesSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { promisify } from "node:util";
import { Theme } from "@earendil-works/pi-coding-agent";
import { visibleWidth } from "@earendil-works/pi-tui";
import { muxRuntimePaths, writeMuxEnvFile } from "../../_shared/bins.ts";
import { getSharedBrainWorkerClient } from "../../_shared/brain-worker-client.ts";
import {
	ARCHIVE_FILE_NAME,
	deleteSessionAndConversation,
	isCidReferencedElsewhere,
	normalizeSessionPath,
	readArchivedSessions,
	writeArchivedSessions,
} from "../archive.ts";
import {
	detectProjectMarkers,
	discoverProjectFolders,
	expandUserPath,
	filterAndAugmentFolders,
	isHomeDir,
} from "../folders.ts";
import { findLiveBySessionFile, listActiveHeartbeats, SessionHeartbeatTracker } from "../heartbeat.ts";
import sessionMuxExtension from "../index.ts";
import { closeBackgroundLiveSession, readSidebarUiState, writeSidebarUiState } from "../lifecycle.ts";
import { extractSessionTailMeta, readSessionHeaderCwd, SessionProgressCache } from "../progress.ts";
import { OpenedSessionsSidebar } from "../sidebar.ts";
import { SessionMuxPicker } from "../switcher.ts";
import { collectSafeMuxEnvArgs, resolveSafeCwd, spawnInPoolAndSwap } from "../tmux-pool.ts";

const execFileAsync = promisify(execFile);

function withHermeticEnv(fn) {
	const root = mkdtempSync(join(tmpdir(), "smux-hermetic-"));
	const home = join(root, "home");
	const agentDir = join(root, "agent");
	mkdirSync(home, { recursive: true });
	mkdirSync(agentDir, { recursive: true });

	const origHome = process.env.HOME;
	const origAgent = process.env.PI_CODING_AGENT_DIR;
	const origTmux = process.env.TMUX;
	const origPane = process.env.TMUX_PANE;
	const origSock = process.env.PI_MUX_TMUX_SOCKET;
	process.env.HOME = home;
	process.env.PI_CODING_AGENT_DIR = agentDir;

	const restore = () => {
		if (origHome === undefined) delete process.env.HOME;
		else process.env.HOME = origHome;
		if (origAgent === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = origAgent;
		if (origTmux === undefined) delete process.env.TMUX;
		else process.env.TMUX = origTmux;
		if (origPane === undefined) delete process.env.TMUX_PANE;
		else process.env.TMUX_PANE = origPane;
		if (origSock === undefined) delete process.env.PI_MUX_TMUX_SOCKET;
		else process.env.PI_MUX_TMUX_SOCKET = origSock;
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

const ESC = String.fromCharCode(0x1b);
const BEL = String.fromCharCode(7);
const ANSI_RE = new RegExp(`${ESC}\\[[0-9;]*m|${ESC}\\]8;;${BEL}`, "g");

function stripAnsi(s) {
	return s.replace(ANSI_RE, "");
}

test.after(() => {
	getSharedBrainWorkerClient().terminate();
});

function makeFakeTui(columns = 130, rows = 34) {
	return {
		terminal: { columns, rows },
		renders: 0,
		requestRender() {
			this.renders += 1;
		},
	};
}

test("heartbeat tracker writes atomically, prunes dead/stale entries, preserves sleeping panes, and matches across folders", () => {
	const dir = mkdtempSync(join(tmpdir(), "smux-hb-"));
	const tracker = new SessionHeartbeatTracker({ dir });
	try {
		tracker.start({
			paneId: "%12",
			sessionFile: "/work/folder-b/s2.jsonl",
			cwd: "/work/folder-b",
			pid: process.pid,
			owner: "%1",
			busy: true,
			label: "Build feature B",
		});

		writeFileSync(join(dir, "%12.json.999.tmp"), "{bad");
		writeFileSync(
			join(dir, "_99.json"),
			JSON.stringify({
				paneId: "%99",
				sessionFile: "/work/folder-a/dead.jsonl",
				cwd: "/work/folder-a",
				pid: 999999,
				owner: "%1",
				busy: false,
			}),
		);
		const stalePath = join(dir, "_88.json");
		writeFileSync(
			stalePath,
			JSON.stringify({
				paneId: "%88",
				sessionFile: "/work/folder-a/stale.jsonl",
				cwd: "/work/folder-a",
				pid: process.pid,
				owner: "%1",
				busy: false,
			}),
		);
		const old = new Date(Date.now() - 20_000);
		utimesSync(stalePath, old, old);

		// Preserves %88 when isPaneAlive confirms pane still exists (sleep/wake).
		const kept = listActiveHeartbeats({
			dir,
			isPidAlive: (pid) => pid === process.pid,
			isPaneAlive: (pane) => pane === "%88" || pane === "%12",
		});
		assert.equal(kept.length, 2);

		// Prunes %88 when pane no longer exists.
		const active = listActiveHeartbeats({
			dir,
			isPidAlive: (pid) => pid === process.pid,
			isPaneAlive: (pane) => pane === "%12",
		});
		assert.equal(active.length, 1);
		assert.equal(active[0].paneId, "%12");
		assert.equal(active[0].busy, true);

		const match = findLiveBySessionFile(active, "/work/folder-b/s2.jsonl", "%1");
		assert.ok(match);
		assert.equal(match.cwd, "/work/folder-b");
		assert.equal(findLiveBySessionFile(active, "/work/folder-b/s2.jsonl", "%12"), undefined);
	} finally {
		tracker.stop();
		rmSync(dir, { recursive: true, force: true });
	}
});

test("resolveSafeCwd, readSessionHeaderCwd, and collectSafeMuxEnvArgs keep secrets out of tmux argv", () => {
	const root = mkdtempSync(join(tmpdir(), "smux-cwd-"));
	const dirWithSpaces = join(root, "project with spaces");
	const fallbackDir = join(root, "fallback");
	mkdirSync(dirWithSpaces, { recursive: true });
	mkdirSync(fallbackDir, { recursive: true });
	try {
		const sessionFile = join(root, "sess.jsonl");
		writeFileSync(
			sessionFile,
			`${JSON.stringify({ type: "session", version: 3, id: "s1", timestamp: "2026-12-11T00:00:00Z", cwd: dirWithSpaces })}\n`,
		);
		assert.equal(readSessionHeaderCwd(sessionFile), dirWithSpaces);
		assert.equal(resolveSafeCwd(dirWithSpaces, fallbackDir), dirWithSpaces);
		assert.equal(resolveSafeCwd(join(root, "deleted-dir"), fallbackDir), fallbackDir);

		const envArgs = collectSafeMuxEnvArgs({
			PI_CODING_AGENT_DIR: "/custom/agent",
			OPENAI_API_KEY: "sk-test",
			CUSTOM_SECRET_TOKEN: "tok-test",
			PI_MUX_READY_FILE: "/tmp/should-not-forward",
			TMUX_PANE: "%1",
		});
		assert.ok(envArgs.includes("PI_CODING_AGENT_DIR=/custom/agent"));
		assert.equal(
			envArgs.some((v) => v.includes("OPENAI_API_KEY") || v.includes("sk-test")),
			false,
		);
		assert.equal(
			envArgs.some((v) => v.includes("CUSTOM_SECRET_TOKEN") || v.includes("tok-test")),
			false,
		);
		assert.equal(
			envArgs.some((v) => v.includes("PI_MUX_READY_FILE")),
			false,
		);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("SessionProgressCache parses multi-step tasks, gates stale intent by userStep, and ignores trailing abort after new user message", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-prog-"));
	const home = join(root, "home");
	const appData = join(home, ".gemini", "antigravity-cli");
	const cidMulti = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
	const cidStale = "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb";
	try {
		const brainMulti = join(appData, "brain", cidMulti);
		mkdirSync(join(brainMulti, ".system_generated", "logs"), { recursive: true });
		mkdirSync(join(brainMulti, ".system_generated", "margin"), { recursive: true });
		writeFileSync(
			join(brainMulti, ".system_generated", "margin", "intent.json"),
			JSON.stringify({
				userStep: 1,
				wants: "Build parallel tmux session switcher",
				take: { stance: "fine", label: "build switcher" },
				steps: [],
			}),
		);
		writeFileSync(
			join(brainMulti, ".system_generated", "logs", "transcript.jsonl"),
			`${[
				JSON.stringify({
					step_index: 1,
					type: "USER_INPUT",
					source: "USER_EXPLICIT",
					created_at: "2026-12-11T08:00:00Z",
					content: "Build parallel tmux session switcher",
				}),
				JSON.stringify({
					step_index: 2,
					type: "PLANNER_RESPONSE",
					status: "DONE",
					created_at: new Date().toISOString(),
					tool_calls: [
						{
							name: "update_steps",
							args: {
								steps: [
									{ title: "Configure tmux", status: "done" },
									{ title: "Write heartbeat tracker", status: "done" },
									{ title: "Build split switcher modal", status: "in_progress" },
									{ title: "Verify live pane swap", status: "pending" },
									{ title: "Review code", status: "pending" },
								],
							},
						},
					],
				}),
			].join("\n")}\n`,
		);

		const brainStale = join(appData, "brain", cidStale);
		mkdirSync(join(brainStale, ".system_generated", "logs"), { recursive: true });
		mkdirSync(join(brainStale, ".system_generated", "margin"), { recursive: true });
		// Intent still belongs to userStep 1 while transcript has moved to userStep 3.
		writeFileSync(
			join(brainStale, ".system_generated", "margin", "intent.json"),
			JSON.stringify({
				userStep: 1,
				wants: "Old turn 1 intent",
				steps: [{ text: "Old turn 1 step", status: "in_progress" }],
			}),
		);
		writeFileSync(
			join(brainStale, ".system_generated", "logs", "transcript.jsonl"),
			`${[
				JSON.stringify({
					step_index: 1,
					type: "USER_INPUT",
					source: "USER_EXPLICIT",
					created_at: "2026-12-11T08:00:00Z",
					content: "Old turn 1",
				}),
				JSON.stringify({
					step_index: 2,
					type: "PLANNER_RESPONSE",
					status: "DONE",
					created_at: "2026-12-11T08:00:10Z",
					tool_calls: [],
				}),
				JSON.stringify({
					step_index: 3,
					type: "USER_INPUT",
					source: "USER_EXPLICIT",
					created_at: "2026-12-11T08:01:00Z",
					content: "Fresh turn 2 ask",
				}),
				JSON.stringify({
					step_index: 4,
					type: "PLANNER_RESPONSE",
					status: "DONE",
					created_at: "2026-12-11T08:01:10Z",
					tool_calls: [],
				}),
			].join("\n")}\n`,
		);

		const sessMulti = join(root, "multi.jsonl");
		writeFileSync(
			sessMulti,
			`${[
				JSON.stringify({
					type: "session",
					version: 3,
					id: "m1",
					timestamp: "2026-12-11T08:00:00Z",
					cwd: "/work/a",
				}),
				JSON.stringify({
					type: "message",
					message: {
						role: "assistant",
						provider: "antigravity",
						responseId: `${cidMulti}/1.2`,
						stopReason: "toolUse",
					},
				}),
			].join("\n")}\n`,
		);

		const sessStale = join(root, "stale.jsonl");
		writeFileSync(
			sessStale,
			`${[
				JSON.stringify({
					type: "session",
					version: 3,
					id: "s1",
					timestamp: "2026-12-11T08:00:00Z",
					cwd: "/work/b",
				}),
				JSON.stringify({
					type: "message",
					message: {
						role: "assistant",
						provider: "antigravity",
						responseId: `${cidStale}/1.4`,
						stopReason: "aborted",
					},
				}),
				JSON.stringify({
					type: "message",
					message: { role: "user", content: "Fresh turn 2 ask" },
				}),
			].join("\n")}\n`,
		);

		// Newer user message clears prior assistant stopReason.
		const tail = extractSessionTailMeta(sessStale);
		assert.equal(tail.cid, cidStale);
		assert.equal(tail.lastStopReason, null);

		const cache = new SessionProgressCache();
		const progLive = await cache.get({
			sessionFile: sessMulti,
			cwd: "/work/a",
			isLive: true,
			isBusy: true,
			appDataDirs: [appData],
			home,
		});
		assert.equal(progLive.status, "working");
		assert.equal(progLive.doneCount, 2);
		assert.equal(progLive.totalCount, 5);
		assert.equal(progLive.pill, "2/5");
		assert.equal(progLive.activeStepText, "Build split switcher modal");
		assert.equal(progLive.goal, "Build parallel tmux session switcher");

		const progClosedMid = await cache.get({
			sessionFile: sessMulti,
			cwd: "/work/a",
			isLive: false,
			isBusy: false,
			appDataDirs: [appData],
			home,
		});
		assert.equal(progClosedMid.status, "stopped");

		const progStale = await cache.get({
			sessionFile: sessStale,
			cwd: "/work/b",
			isLive: false,
			isBusy: false,
			appDataDirs: [appData],
			home,
		});
		assert.equal(progStale.totalCount, 0);
		assert.equal(progStale.goal, "Fresh turn 2 ask");

		// Verify no Margin worker files were spawned.
		assert.deepEqual(readdirSync(join(brainMulti, ".system_generated", "margin")), ["intent.json"]);
		cache.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("SessionMuxPicker defaults to nav mode, handles single-key actions and search mode, and renders exact widths", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-ui-"));
	const home = join(root, "home");
	const appData = join(home, ".gemini", "antigravity-cli");
	const dirA = join(home, "Projects", "alpha");
	const dirB = join(home, "Projects", "beta");
	mkdirSync(dirA, { recursive: true });
	mkdirSync(dirB, { recursive: true });
	try {
		const fCurrent = join(root, "current.jsonl");
		const fBusyOther = join(root, "busy-other.jsonl");
		const fClosedA = join(root, "closed-a.jsonl");
		const fClosedB = join(root, "closed-b.jsonl");
		for (const [f, cwd] of [
			[fCurrent, dirA],
			[fBusyOther, dirB],
			[fClosedA, dirA],
			[fClosedB, dirB],
		]) {
			writeFileSync(
				f,
				`${JSON.stringify({ type: "session", version: 3, id: f, timestamp: "2026-12-11T08:00:00Z", cwd })}\n`,
			);
		}

		const cache = new SessionProgressCache();
		const cid = "cccccccc-3333-4333-8333-cccccccccccc";
		const brain = join(appData, "brain", cid);
		mkdirSync(join(brain, ".system_generated", "logs"), { recursive: true });
		mkdirSync(join(brain, ".system_generated", "margin"), { recursive: true });
		writeFileSync(
			join(brain, ".system_generated", "margin", "intent.json"),
			JSON.stringify({ userStep: 1, wants: "Refactor auth guard", steps: [] }),
		);
		writeFileSync(
			join(brain, ".system_generated", "logs", "transcript.jsonl"),
			`${[
				JSON.stringify({ step_index: 1, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Refactor auth" }),
				JSON.stringify({
					step_index: 2,
					type: "PLANNER_RESPONSE",
					status: "DONE",
					created_at: new Date().toISOString(),
					tool_calls: [
						{
							name: "update_steps",
							args: {
								steps: [
									{ title: "Audit token checks", status: "done" },
									{ title: "Update session guard", status: "in_progress" },
									{ title: "Run integration tests", status: "pending" },
								],
							},
						},
					],
				}),
			].join("\n")}\n`,
		);
		writeFileSync(
			fBusyOther,
			`${[
				JSON.stringify({ type: "session", version: 3, id: "b1", timestamp: "2026-12-11T08:00:00Z", cwd: dirB }),
				JSON.stringify({
					type: "message",
					message: { role: "assistant", provider: "antigravity", responseId: `${cid}/1.1`, stopReason: "toolUse" },
				}),
			].join("\n")}\n`,
		);

		const now = new Date();
		const savedSessions = [
			{
				path: fCurrent,
				id: "cur",
				cwd: dirA,
				name: "Current work",
				created: now,
				modified: now,
				messageCount: 4,
				firstMessage: "Current work",
				allMessagesText: "",
			},
			{
				path: fBusyOther,
				id: "busy",
				cwd: dirB,
				name: "Beta refactor",
				created: now,
				modified: new Date(now.getTime() - 10_000),
				messageCount: 6,
				firstMessage: "Beta refactor",
				allMessagesText: "",
			},
			{
				path: fClosedA,
				id: "ca",
				cwd: dirA,
				name: "Alpha bugfix",
				created: now,
				modified: new Date(now.getTime() - 300_000),
				messageCount: 10,
				firstMessage: "Alpha bugfix",
				allMessagesText: "",
			},
			{
				path: fClosedB,
				id: "cb",
				cwd: dirB,
				name: "Beta docs",
				created: now,
				modified: new Date(now.getTime() - 600_000),
				messageCount: 3,
				firstMessage: "Beta docs",
				allMessagesText: "",
			},
		];

		const live = [
			{
				paneId: "%1",
				sessionFile: fCurrent,
				cwd: dirA,
				pid: process.pid,
				owner: "%1",
				busy: false,
				label: "Current work",
			},
			{
				paneId: "%2",
				sessionFile: fBusyOther,
				cwd: dirB,
				pid: process.pid,
				owner: "%1",
				busy: true,
				label: "Beta refactor",
			},
		];

		const actions = [];
		const renamed = [];
		const picker = new SessionMuxPicker({
			tui: makeFakeTui(130, 34),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dirA,
			currentSessionFile: fCurrent,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({ live: [...live], poolPanes: new Set(["%2"]) }),
			loadSavedSessions: async () => savedSessions,
			initialSavedSessions: savedSessions,
			onRename: (item, next) => {
				renamed.push([item.sessionFile, next]);
			},
			onDone: (a) => actions.push(a),
			appDataDirs: [appData],
			homeDir: home,
			disableTimers: true,
		});
		await picker.refreshProgressForTesting();

		assert.equal(picker.searchMode, false);
		assert.equal(picker.selectedItem?.sessionFile, fCurrent);

		// Default nav mode renders press / to filter and single-key hints (no Ctrl+ actions or stop).
		const initialWide = picker.render(130).map(stripAnsi).join("\n");
		assert.match(initialWide, /press \/ to filter/);
		assert.match(
			initialWide,
			/j\/k move\s+Tab section\s+\/ search\s+n new\s+o folder\s+r rename\s+x close\s+a archive\s+d delete\s+Enter switch\s+Esc\/q close/,
		);
		assert.doesNotMatch(initialWide, /Ctrl\+[NORX]|stop/);

		// Unbound keys and removed Ctrl binds are no-ops in nav mode.
		for (const key of ["z", "\x0e", "\x0f", "\x12", "\x18"]) {
			picker.handleInput(key);
		}
		assert.equal(picker.query, "");
		assert.equal(picker.searchMode, false);
		assert.equal(actions.length, 0);
		const afterNoops = picker.render(130).map(stripAnsi).join("\n");
		assert.doesNotMatch(afterNoops, /Stop "|Rename:|New Session · Project Folder/);

		// Vim j/k, arrow keys, Ctrl+J/Ctrl+K, and Tab/Shift+Tab navigate sessions and sections.
		picker.handleInput("j");
		assert.equal(picker.selectedItem?.sessionFile, fBusyOther);
		picker.handleInput("k");
		assert.equal(picker.selectedItem?.sessionFile, fCurrent);
		picker.handleInput("\x1b[106;5u"); // Ctrl+J
		assert.equal(picker.selectedItem?.sessionFile, fBusyOther);
		picker.handleInput("\x0b"); // Ctrl+K
		assert.equal(picker.selectedItem?.sessionFile, fCurrent);
		picker.handleInput("\t"); // Tab -> next section (alpha)
		assert.equal(picker.selectedItem?.sessionFile, fClosedA);
		picker.handleInput("\x1b[Z"); // Shift+Tab -> previous section (Opened)
		assert.equal(picker.selectedItem?.sessionFile, fCurrent);
		picker.handleInput("\x1b[B"); // Down arrow
		assert.equal(picker.selectedItem?.sessionFile, fBusyOther);
		picker.handleInput("\x1b[A"); // Up arrow
		assert.equal(picker.selectedItem?.sessionFile, fCurrent);
		picker.handleInput("\x1b[B");
		assert.equal(picker.selectedItem?.sessionFile, fBusyOther);

		const wideLines = picker.render(130);
		for (const line of wideLines) {
			assert.equal(visibleWidth(line), 130);
		}
		const wideText = wideLines.map(stripAnsi).join("\n");
		assert.match(wideText, /Opened \(2\)/);
		assert.match(wideText, /~\/Projects\/alpha \(1\) · current folder/);
		assert.match(wideText, /~\/Projects\/beta \(1\)/);
		assert.match(wideText, /Tasks \(1\/3\)/);
		assert.match(wideText, /✓ Audit token checks/);
		assert.match(wideText, /▸ Update session guard/);
		assert.match(wideText, /○ Run integration tests/);

		// Mouse click in right preview pane must not change selection.
		const mouseRes = picker.handleMouse({
			type: "press",
			button: "left",
			x: 90,
			y: 4,
			screenX: 90,
			screenY: 4,
			width: 130,
			height: 34,
			shift: false,
			alt: false,
			ctrl: false,
		});
		assert.equal(mouseRes?.handled, true);
		assert.equal(picker.selectedItem?.sessionFile, fBusyOther);

		// Narrow SSH layout (76x24) stacks cleanly without exceeding width.
		const narrowLines = picker.render(76);
		for (const line of narrowLines) {
			assert.equal(visibleWidth(line), 76);
		}
		assert.match(narrowLines.map(stripAnsi).join("\n"), /Tasks \(1\/3\)/);

		// Rename on non-current Opened session warns via single-key 'r'.
		picker.handleInput("r");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Switch to this session to rename it/);

		// '/' enters search mode; typing n/o/r/q filters rather than firing nav shortcuts.
		picker.handleInput("/");
		assert.equal(picker.searchMode, true);
		const searchWide = picker.render(130);
		for (const line of searchWide) assert.equal(visibleWidth(line), 130);
		const searchText = searchWide.map(stripAnsi).join("\n");
		assert.match(searchText, /\/ _/);
		assert.match(searchText, /Enter lock\s+Esc clear/);
		for (const ch of "norq") picker.handleInput(ch);
		assert.equal(picker.query, "norq");
		assert.equal(picker.searchMode, true);
		assert.equal(actions.length, 0);

		// Clear with Ctrl+U, test Backspace + Ctrl+J/Ctrl+K inside search mode, type "Alpha bugfix", lock with Enter, then rename with 'R'.
		picker.handleInput("\x15");
		for (const ch of "Alphaz") picker.handleInput(ch);
		picker.handleInput("\x7f"); // Backspace -> "Alpha"
		assert.equal(picker.query, "Alpha");
		picker.handleInput("\x1b[106;5u"); // Ctrl+J moves selection within search results without leaving searchMode
		assert.equal(picker.selectedItem?.sessionFile, fClosedA);
		assert.equal(picker.searchMode, true);
		picker.handleInput("\x0b"); // Ctrl+K
		assert.equal(picker.selectedItem?.sessionFile, fCurrent);
		picker.handleInput("\t"); // Tab jumps section inside searchMode
		assert.equal(picker.selectedItem?.sessionFile, fClosedA);
		assert.equal(picker.searchMode, true);
		for (const ch of " bugfix") picker.handleInput(ch);
		assert.equal(picker.selectedItem?.sessionFile, fClosedA);
		picker.handleInput("\r");
		assert.equal(picker.searchMode, false);
		assert.equal(picker.query, "Alpha bugfix");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Filter: Alpha bugfix\s+\(\/ edit · Esc clear\)/);

		picker.handleInput("R");
		picker.handleInput("\x15"); // Ctrl+U clear
		for (const ch of "Renamed Alpha") picker.handleInput(ch);
		picker.handleInput("\r");
		await new Promise((r) => setTimeout(r, 10));
		assert.deepEqual(renamed, [[fClosedA, "Renamed Alpha"]]);

		// 'n' and 'N' in nav mode launch new session in highlighted row's directory (dirA)
		picker.handleInput("n");
		assert.deepEqual(actions.at(-1), { kind: "new-in-dir", cwd: dirA });
		picker.handleInput("N");
		assert.equal(actions.length, 2);
		assert.deepEqual(actions.at(-1), { kind: "new-in-dir", cwd: dirA });

		// Esc with locked query clears query without closing; Esc in search mode exits & clears without closing.
		picker.handleInput("\x1b");
		assert.equal(picker.query, "");
		assert.equal(picker.searchMode, false);
		assert.equal(actions.length, 2);

		picker.handleInput("/");
		picker.handleInput("q");
		assert.equal(picker.searchMode, true);
		assert.equal(picker.query, "q");
		assert.equal(actions.length, 2);
		picker.handleInput("\x1b");
		assert.equal(picker.searchMode, false);
		assert.equal(picker.query, "");
		assert.equal(actions.length, 2);

		// Enter selects highlighted item, 'q' cancels, Esc with empty query cancels.
		picker.handleInput("\r");
		assert.equal(actions.at(-1)?.kind, "select");
		picker.handleInput("q");
		assert.deepEqual(actions.at(-1), { kind: "cancel" });
		picker.handleInput("\x1b");
		assert.deepEqual(actions.at(-1), { kind: "cancel" });

		picker.dispose();
		cache.dispose();

		// Tiny terminal bounds test: never exceed width or floor(rows * 0.84) in nav and search modes.
		const tinyPicker = new SessionMuxPicker({
			tui: makeFakeTui(36, 14),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dirA,
			currentSessionFile: fCurrent,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({ live: [...live], poolPanes: new Set(["%2"]) }),
			loadSavedSessions: async () => savedSessions,
			initialSavedSessions: savedSessions,
			onRename() {},
			onDone() {},
			appDataDirs: [appData],
			homeDir: home,
			disableTimers: true,
		});
		const tinyNavLines = tinyPicker.render(36);
		tinyPicker.handleInput("/");
		const tinySearchLines = tinyPicker.render(36);
		for (const tinyLines of [tinyNavLines, tinySearchLines]) {
			assert.ok(tinyLines.length <= Math.floor(14 * 0.84), `Expected <= 11 lines, got ${tinyLines.length}`);
			for (const line of tinyLines) {
				assert.equal(visibleWidth(line), 36);
			}
		}
		tinyPicker.dispose();
		cache.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("session_before_switch cancels outside tmux when user declines stopping an active run", async () => {
	await withHermeticEnv(async () => {
		const handlers = new Map();
		const fakePi = {
			on(name, fn) {
				handlers.set(name, fn);
			},
			registerCommand() {},
			registerShortcut() {},
			sendUserMessage() {},
			setSessionName() {},
		};
		sessionMuxExtension(fakePi);

		const beforeSwitch = handlers.get("session_before_switch");
		assert.ok(beforeSwitch);

		delete process.env.TMUX;
		delete process.env.TMUX_PANE;
		let workingRestored = false;
		const res = await beforeSwitch(
			{ type: "session_before_switch", reason: "resume", targetSessionFile: "/tmp/other.jsonl" },
			{
				isIdle: () => false,
				hasUI: true,
				ui: {
					confirm: async () => false,
					setWorkingVisible(v) {
						workingRestored = v;
					},
				},
			},
		);
		assert.deepEqual(res, { cancel: true });
		assert.equal(workingRestored, true);
	});
});

test("/sessions --new calls ctx.newSession and alt+s new-in-dir outside tmux dispatches /sessions --new", async () => {
	await withHermeticEnv(async () => {
		const commands = new Map();
		const shortcuts = new Map();
		const sent = [];
		const fakePi = {
			on() {},
			registerCommand(name, opts) {
				commands.set(name, opts.handler);
			},
			registerShortcut(key, opts) {
				shortcuts.set(key, opts.handler);
			},
			sendUserMessage(msg, opts) {
				sent.push([msg, opts]);
			},
			setSessionName() {},
		};
		sessionMuxExtension(fakePi);

		const sessionsCmd = commands.get("sessions");
		const altS = shortcuts.get("alt+s");
		assert.ok(sessionsCmd);
		assert.ok(altS);
		assert.ok(shortcuts.has("alt+h"));
		assert.ok(shortcuts.has("alt+j"));
		assert.equal(shortcuts.has("alt+l"), false);

		let newSessionCalled = 0;
		await sessionsCmd("--new", {
			newSession: async () => {
				newSessionCalled += 1;
				return { cancelled: false };
			},
		});
		assert.equal(newSessionCalled, 1);

		delete process.env.TMUX;
		delete process.env.TMUX_PANE;
		await altS({
			mode: "tui",
			cwd: "/tmp",
			isIdle: () => true,
			sessionManager: {
				getSessionFile: () => undefined,
				getSessionName: () => undefined,
				getBranch: () => [],
				getHeader: () => null,
			},
			ui: {
				theme: { appearance: "dark" },
				notify() {},
				custom: async () => ({ kind: "new-in-dir", cwd: "/tmp" }),
			},
		});
		assert.deepEqual(sent, [["/sessions --new", { expandPromptTemplates: true }]]);
	});
});

test("SessionMuxPicker uses theme selectedBg on truecolor and inverse fallback when selectedBg is empty", () => {
	const makeTheme = (selectedBg, appearance) =>
		new Theme(
			{
				accent: "#fdce6d",
				border: "#827b72",
				borderAccent: "#fdce6d",
				borderMuted: "#58534a",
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
				mdHeading: "#fdce6d",
				mdLink: "#f0ba4c",
				mdLinkUrl: "#827b72",
				mdCode: "#ffb786",
				mdCodeBlock: "#82fd6d",
				mdCodeBlockBorder: "#58534a",
				mdQuote: "#b5ada3",
				mdQuoteBorder: "#58534a",
				mdHr: "#58534a",
				mdListBullet: "#fdce6d",
				toolDiffAdded: "#82fd6d",
				toolDiffRemoved: "#ff6c5f",
				toolDiffContext: "#b5ada3",
				syntaxComment: "#827b72",
				syntaxKeyword: "#fdce6d",
				syntaxFunction: "#f0ba4c",
				syntaxVariable: "#ffb786",
				syntaxString: "#82fd6d",
				syntaxNumber: "#ffe45f",
				syntaxType: "#fedb98",
				syntaxOperator: "#b5ada3",
				syntaxPunctuation: "#b5ada3",
				thinkingOff: "#58534a",
				thinkingMinimal: "#827b72",
				thinkingLow: "#b5ada3",
				thinkingMedium: "#f0ba4c",
				thinkingHigh: "#fdce6d",
				thinkingXhigh: "#ffb786",
				thinkingMax: "#ff6c5f",
				bashMode: "#82fd6d",
			},
			{
				selectedBg,
				searchMatchBg: selectedBg,
				userMessageBg: "#1d1911",
				customMessageBg: "#1d1911",
				toolPendingBg: "#17130c",
				toolSuccessBg: "#1d1911",
				toolErrorBg: "#40221d",
			},
			"truecolor",
			{ name: `mux-${appearance}`, appearance },
		);

	let activeTheme = makeTheme("#241f17", "dark");
	const picker = new SessionMuxPicker({
		tui: makeFakeTui(110, 28),
		getTheme: () => activeTheme,
		currentPaneId: "%1",
		currentCwd: "/tmp/project",
		currentSessionFile: "/tmp/s1.jsonl",
		inTmux: true,
		progressCache: new SessionProgressCache(),
		loadLive: () => ({
			live: [
				{
					paneId: "%1",
					sessionFile: "/tmp/s1.jsonl",
					cwd: "/tmp/project",
					pid: process.pid,
					owner: "%1",
					busy: false,
					label: "Alpha Session",
				},
			],
			poolPanes: new Set(),
		}),
		loadSavedSessions: async () => [],
		initialSavedSessions: [],
		onRename: () => {},
		onDone: () => {},
		appDataDirs: [],
		homeDir: "/tmp",
		disableTimers: true,
	});

	const truecolorLines = picker.render(104);
	assert.equal(truecolorLines[0].includes("\x1b[38;2;88;83;74m╭"), true);
	const selectedLine = truecolorLines.find((l) => stripAnsi(l).includes("›●"));
	assert.ok(selectedLine);
	assert.equal(selectedLine.includes("\x1b[48;2;36;31;23m"), true);

	// Empty selectedBg (e.g. indexed/tmux fallback) drops cleanly to \x1b[7m inverse highlight
	activeTheme = makeTheme("", "dark");
	const fallbackLines = picker.render(104);
	const fallbackRow = fallbackLines.find((l) => stripAnsi(l).includes("›●"));
	assert.ok(fallbackRow);
	assert.equal(fallbackRow.includes("\x1b[48;2;"), false);
	assert.equal(fallbackRow.includes("\x1b[7m"), true);
	picker.dispose();
});

test("folders.ts discovers project roots + session dirs, excludes $HOME and hidden dirs, expands paths, and detects markers", () => {
	const root = mkdtempSync(join(tmpdir(), "smux-folders-"));
	const home = join(root, "home");
	const projectsRoot = join(home, "Projects");
	const alphaDir = join(projectsRoot, "alpha");
	const newRepoDir = join(projectsRoot, "new-repo");
	const spaceDir = join(projectsRoot, "dir with spaces");
	const hiddenDir = join(projectsRoot, ".hidden");
	const externalSessionDir = join(root, "external-repo");
	mkdirSync(alphaDir, { recursive: true });
	mkdirSync(newRepoDir, { recursive: true });
	mkdirSync(spaceDir, { recursive: true });
	mkdirSync(hiddenDir, { recursive: true });
	mkdirSync(externalSessionDir, { recursive: true });
	mkdirSync(join(alphaDir, ".git"));
	writeFileSync(join(alphaDir, "AGENTS.md"), "# Rules\n");

	try {
		assert.equal(isHomeDir(home, home), true);
		assert.equal(isHomeDir(alphaDir, home), false);
		assert.equal(expandUserPath("~/Projects/dir with spaces", alphaDir, home), spaceDir);
		assert.deepEqual(detectProjectMarkers(alphaDir), ["AGENTS.md", ".git"]);

		const now = Date.now();
		const discovered = discoverProjectFolders({
			currentCwd: alphaDir,
			homeDir: home,
			live: [
				{
					paneId: "%1",
					sessionFile: "/s/alpha-live.jsonl",
					cwd: alphaDir,
					pid: process.pid,
					owner: "%1",
					busy: false,
					label: "Current alpha task",
				},
			],
			savedSessions: [
				{
					path: "/s/home.jsonl",
					id: "h1",
					cwd: home,
					name: "Home scratch",
					created: new Date(now),
					modified: new Date(now),
					messageCount: 1,
					firstMessage: "Home scratch",
					allMessagesText: "",
				},
				{
					path: "/s/ext.jsonl",
					id: "e1",
					cwd: externalSessionDir,
					name: "External work",
					created: new Date(now - 60_000),
					modified: new Date(now - 60_000),
					messageCount: 2,
					firstMessage: "External work",
					allMessagesText: "",
				},
			],
		});

		const cwds = discovered.map((c) => c.cwd);
		assert.equal(cwds.includes(home), false);
		assert.equal(cwds.includes(hiddenDir), false);
		assert.equal(cwds[0], alphaDir);
		assert.equal(cwds[1], externalSessionDir);
		assert.ok(cwds.includes(newRepoDir));
		assert.ok(cwds.includes(spaceDir));

		assert.deepEqual(
			filterAndAugmentFolders(discovered, "new-repo", { currentCwd: alphaDir, homeDir: home }).map((c) => c.cwd),
			[newRepoDir],
		);
		const browsed = filterAndAugmentFolders(discovered, "~/Projects/", { currentCwd: alphaDir, homeDir: home }).map(
			(c) => c.cwd,
		);
		assert.ok(browsed.includes(alphaDir));
		assert.ok(browsed.includes(newRepoDir));
		assert.ok(browsed.includes(spaceDir));

		const spaceMatches = filterAndAugmentFolders(discovered, "~/Projects/dir with spaces", {
			currentCwd: alphaDir,
			homeDir: home,
		});
		assert.equal(spaceMatches[0]?.cwd, spaceDir);

		const absMatches = filterAndAugmentFolders(discovered, externalSessionDir, {
			currentCwd: alphaDir,
			homeDir: home,
		});
		assert.equal(absMatches[0]?.cwd, externalSessionDir);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("SessionMuxPicker o folder picker mode defaults to nav, handles j/k/Tab///Enter/Esc, and warns on missing paths", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-fpick-"));
	const home = join(root, "home");
	const projectsRoot = join(home, "Projects");
	const alphaDir = join(projectsRoot, "alpha");
	const subDir = join(alphaDir, "packages");
	const betaDir = join(projectsRoot, "beta");
	mkdirSync(subDir, { recursive: true });
	mkdirSync(betaDir, { recursive: true });
	mkdirSync(join(alphaDir, ".git"));
	writeFileSync(join(alphaDir, "AGENTS.md"), "# Alpha\n");

	const cache = new SessionProgressCache();
	try {
		const actions = [];
		const picker = new SessionMuxPicker({
			tui: makeFakeTui(130, 34),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: home,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({ live: [], poolPanes: new Set() }),
			loadSavedSessions: async () => [],
			initialSavedSessions: [],
			onRename: () => {},
			onDone: (a) => actions.push(a),
			appDataDirs: [],
			homeDir: home,
			disableTimers: true,
		});

		// Ctrl+O does not enter folder picker from Sessions; 'o' enters folder picker in nav mode.
		picker.handleInput("\x0f");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /^╭[\s\S]*Sessions/m);
		picker.handleInput("o");
		assert.equal(picker.searchMode, false);
		const wide130 = picker.render(130);
		for (const line of wide130) assert.equal(visibleWidth(line), 130);
		const wideText = wide130.map(stripAnsi).join("\n");
		assert.match(wideText, /New Session · Project Folder/);
		assert.match(wideText, /press \/ to filter or enter path/);
		assert.match(wideText, /j\/k move\s+Tab drill in\s+\/ search\s+o sessions\s+Enter open\s+Esc back/);
		assert.doesNotMatch(wideText, /Ctrl\+O/);
		assert.match(wideText, /AGENTS\.md · \.git/);
		assert.match(wideText, /agy loads project rules & memory from here/);

		// j/k navigation moves between alpha and beta in folder nav mode.
		picker.handleInput("j");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /No project markers found/);
		picker.handleInput("k");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /AGENTS\.md · \.git/);

		for (const [cols, rows] of [
			[76, 24],
			[36, 14],
		]) {
			const sizedPicker = new SessionMuxPicker({
				tui: makeFakeTui(cols, rows),
				getTheme: () => ({ appearance: "dark" }),
				currentPaneId: "%1",
				currentCwd: home,
				inTmux: true,
				initialMode: "pick-folder",
				progressCache: cache,
				loadLive: () => ({ live: [], poolPanes: new Set() }),
				loadSavedSessions: async () => [],
				initialSavedSessions: [],
				onRename: () => {},
				onDone: () => {},
				appDataDirs: [],
				homeDir: home,
				disableTimers: true,
			});
			assert.equal(sizedPicker.searchMode, false);
			const lines = sizedPicker.render(cols);
			assert.ok(lines.length <= Math.floor(rows * 0.84));
			for (const line of lines) assert.equal(visibleWidth(line), cols);
			sizedPicker.dispose();
		}

		// Tab drills into highlighted folder prefix (~/Projects/alpha/) in nav mode and Enter opens it.
		picker.handleInput("\t");
		const drilledText = picker.render(130).map(stripAnsi).join("\n");
		assert.match(drilledText, /~\/Projects\/alpha\//);
		picker.handleInput("\r");
		assert.deepEqual(actions.at(-1), { kind: "new-in-dir", cwd: alphaDir });

		// '/' enters search mode, Ctrl+U clears, legacy '\n' locks search (does not move down), second Enter shows Folder not found warning.
		picker.handleInput("/");
		assert.equal(picker.searchMode, true);
		picker.handleInput("\x15"); // Ctrl+U
		for (const ch of "/does/not/exist/anywhere") picker.handleInput(ch);
		picker.handleInput("\n"); // lock search via legacy LF
		assert.equal(picker.searchMode, false);
		picker.handleInput("\r"); // confirm missing path
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Folder not found:/);

		// First Esc clears query, second Esc returns to Sessions list; 'o'/'O' toggle folder <-> sessions.
		picker.handleInput("\x1b");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /New Session · Project Folder/);
		picker.handleInput("\x1b");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Sessions/);
		picker.handleInput("O");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /New Session · Project Folder/);
		picker.handleInput("O");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Sessions/);
		picker.dispose();

		// Async saved-session load finishing mid-folder-search preserves searchMode and query.
		let resolveSaved;
		const asyncPicker = new SessionMuxPicker({
			tui: makeFakeTui(110, 28),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: home,
			inTmux: true,
			initialMode: "pick-folder",
			progressCache: cache,
			loadLive: () => ({ live: [], poolPanes: new Set() }),
			loadSavedSessions: () =>
				new Promise((r) => {
					resolveSaved = r;
				}),
			onRename: () => {},
			onDone: () => {},
			appDataDirs: [],
			homeDir: home,
			disableTimers: true,
		});
		asyncPicker.handleInput("/");
		for (const ch of "beta") asyncPicker.handleInput(ch);
		assert.equal(asyncPicker.searchMode, true);
		resolveSaved([]);
		await new Promise((r) => setTimeout(r, 15));
		assert.equal(asyncPicker.searchMode, true);
		assert.match(asyncPicker.render(110).map(stripAnsi).join("\n"), /\/ beta_/);
		asyncPicker.dispose();

		// Direct pick-folder mode toggles to Sessions on 'o', cancels on 'q', and cancels on Esc.
		const directActions = [];
		const directPicker = new SessionMuxPicker({
			tui: makeFakeTui(110, 28),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: home,
			inTmux: false,
			initialMode: "pick-folder",
			progressCache: cache,
			loadLive: () => ({ live: [], poolPanes: new Set() }),
			loadSavedSessions: async () => [],
			initialSavedSessions: [],
			onRename: () => {},
			onDone: (a) => directActions.push(a),
			appDataDirs: [],
			homeDir: home,
			disableTimers: true,
		});
		assert.equal(directPicker.searchMode, false);
		directPicker.handleInput("o");
		assert.match(directPicker.render(110).map(stripAnsi).join("\n"), /Sessions/);
		directPicker.handleInput("o");
		assert.match(directPicker.render(110).map(stripAnsi).join("\n"), /New Session · Project Folder/);
		directPicker.handleInput("q");
		assert.deepEqual(directActions.at(-1), { kind: "cancel" });
		directPicker.handleInput("\x1b");
		assert.equal(directActions.length, 2);
		assert.deepEqual(directActions.at(-1), { kind: "cancel" });
		directPicker.dispose();
	} finally {
		cache.dispose();
		rmSync(root, { recursive: true, force: true });
	}
});

test("outside tmux supports cross-folder new sessions via alt+s, /sessions --new-dir, /sessions <dir>, and cleans cancelled files", async () => {
	await withHermeticEnv(async ({ root }) => {
		const dirA = join(root, "project-a");
		const dirSpace = join(root, "project with spaces");
		mkdirSync(dirA, { recursive: true });
		mkdirSync(dirSpace, { recursive: true });

		const commands = new Map();
		const shortcuts = new Map();
		const sent = [];
		const fakePi = {
			on() {},
			registerCommand(name, opts) {
				commands.set(name, opts.handler);
			},
			registerShortcut(key, opts) {
				shortcuts.set(key, opts.handler);
			},
			sendUserMessage(msg, opts) {
				sent.push([msg, opts]);
			},
			setSessionName() {},
		};
		sessionMuxExtension(fakePi);

		const sessionsCmd = commands.get("sessions");
		const altS = shortcuts.get("alt+s");
		assert.ok(sessionsCmd && altS);

		delete process.env.TMUX;
		delete process.env.TMUX_PANE;
		// alt+s returning another directory with spaces dispatches /sessions --new-dir <dirSpace>
		await altS({
			mode: "tui",
			cwd: dirA,
			isIdle: () => true,
			sessionManager: {
				getSessionFile: () => undefined,
				getSessionName: () => undefined,
				getBranch: () => [],
				getHeader: () => null,
			},
			ui: {
				theme: { appearance: "dark" },
				notify() {},
				custom: async () => ({ kind: "new-in-dir", cwd: dirSpace }),
			},
		});
		assert.deepEqual(sent.at(-1), [`/sessions --new-dir ${dirSpace}`, { expandPromptTemplates: true }]);

		// /sessions --new-dir <dirSpace> creates session file with target cwd and calls switchSession
		const switched = [];
		await sessionsCmd(`--new-dir ${dirSpace}`, {
			cwd: dirA,
			isIdle: () => true,
			ui: { notify() {} },
			switchSession: async (file) => {
				switched.push(file);
				return { cancelled: false };
			},
		});
		assert.equal(switched.length, 1);
		assert.equal(readSessionHeaderCwd(switched[0]), dirSpace);

		// /sessions <dirSpace> directly also creates session in dirSpace
		await sessionsCmd(dirSpace, {
			cwd: dirA,
			isIdle: () => true,
			ui: { notify() {} },
			switchSession: async (file) => {
				switched.push(file);
				return { cancelled: false };
			},
		});
		assert.equal(switched.length, 2);
		assert.equal(readSessionHeaderCwd(switched[1]), dirSpace);

		// Cancelled switch removes the newly created session file
		let cancelledFile;
		await sessionsCmd(`--new-dir ${dirSpace}`, {
			cwd: dirA,
			isIdle: () => true,
			ui: { notify() {} },
			switchSession: async (file) => {
				cancelledFile = file;
				return { cancelled: true };
			},
		});
		assert.ok(cancelledFile);
		assert.equal(existsSync(cancelledFile), false);
	});
});

test("$HOME guard warns in status bar and prompts once before first interactive message in homedir", async () => {
	await withHermeticEnv(async ({ home }) => {
		const handlers = new Map();
		const fakePi = {
			on(name, fn) {
				handlers.set(name, fn);
			},
			registerCommand() {},
			registerShortcut() {},
			sendUserMessage() {},
			setSessionName() {},
		};
		sessionMuxExtension(fakePi);

		const sessionStart = handlers.get("session_start");
		const sessionShutdown = handlers.get("session_shutdown");
		const inputHandler = handlers.get("input");
		assert.ok(sessionStart && sessionShutdown && inputHandler);

		delete process.env.TMUX;
		delete process.env.TMUX_PANE;
		const statuses = [];
		const makeCtx = (opts = {}) => {
			const cwd = opts.cwd ?? home;
			const branch = opts.branch ?? [];
			const selectResult = "selectResult" in opts ? opts.selectResult : "Continue in ~ for this session";
			let editorText = "";
			let customCalls = 0;
			return {
				cwd,
				mode: "tui",
				hasUI: true,
				isIdle: () => true,
				sessionManager: {
					getSessionFile: () => undefined,
					getSessionName: () => undefined,
					getBranch: () => branch,
					getHeader: () => null,
				},
				ui: {
					theme: { appearance: "dark", fg: (_role, text) => text },
					setStatus(key, text) {
						statuses.push([key, text]);
					},
					select: async () => selectResult,
					setEditorText(text) {
						editorText = text;
					},
					notify() {},
					custom: async () => {
						customCalls += 1;
						return { kind: "cancel" };
					},
				},
				getEditorText: () => editorText,
				getCustomCalls: () => customCalls,
			};
		};

		// Status set in homedir, cleared in project dir
		const homeCtx = makeCtx({ cwd: home });
		await sessionStart({ type: "session_start", reason: "startup" }, homeCtx);
		assert.equal(statuses.at(-1)?.[0], "session-mux-home");
		assert.match(statuses.at(-1)?.[1] ?? "", /~ \(no project/);

		await sessionStart({ type: "session_start", reason: "resume" }, makeCtx({ cwd: "/tmp" }));
		assert.deepEqual(statuses.at(-1), ["session-mux-home", undefined]);

		// Reset to fresh homedir session
		await sessionShutdown({ type: "session_shutdown", reason: "new" }, homeCtx);
		await sessionStart({ type: "session_start", reason: "new" }, homeCtx);

		// Slash commands, bash escapes, and non-interactive input bypass guard
		assert.deepEqual(await inputHandler({ type: "input", text: "/sessions", source: "interactive" }, homeCtx), {
			action: "continue",
		});
		assert.deepEqual(await inputHandler({ type: "input", text: "!ls", source: "interactive" }, homeCtx), {
			action: "continue",
		});
		assert.deepEqual(await inputHandler({ type: "input", text: "build feature", source: "extension" }, homeCtx), {
			action: "continue",
		});

		// Esc restores draft and cancels send
		const escCtx = makeCtx({ cwd: home, selectResult: undefined });
		assert.deepEqual(await inputHandler({ type: "input", text: "my unsent prompt", source: "interactive" }, escCtx), {
			action: "handled",
		});
		assert.equal(escCtx.getEditorText(), "my unsent prompt");

		// Pick folder restores draft, returns handled, and schedules switcher open
		const pickCtx = makeCtx({ cwd: home, selectResult: "Pick a project folder (Alt+S -> o)" });
		assert.deepEqual(await inputHandler({ type: "input", text: "work on beta", source: "interactive" }, pickCtx), {
			action: "handled",
		});
		assert.equal(pickCtx.getEditorText(), "work on beta");
		await new Promise((r) => setTimeout(r, 20));
		assert.equal(pickCtx.getCustomCalls(), 1);

		// Choosing Continue approves for rest of session without prompting again
		let selectCalls = 0;
		const contCtx = makeCtx({ cwd: home });
		contCtx.ui.select = async () => {
			selectCalls += 1;
			return "Continue in ~ for this session";
		};
		assert.deepEqual(await inputHandler({ type: "input", text: "first prompt", source: "interactive" }, contCtx), {
			action: "continue",
		});
		assert.deepEqual(await inputHandler({ type: "input", text: "second prompt", source: "interactive" }, contCtx), {
			action: "continue",
		});
		assert.equal(selectCalls, 1);

		// Resumed home session with existing user messages skips dialog
		await sessionShutdown({ type: "session_shutdown", reason: "resume" }, contCtx);
		const resumedCtx = makeCtx({
			cwd: home,
			branch: [{ type: "message", message: { role: "user", content: "earlier" } }],
		});
		let resumedSelects = 0;
		resumedCtx.ui.select = async () => {
			resumedSelects += 1;
			return undefined;
		};
		await sessionStart({ type: "session_start", reason: "resume" }, resumedCtx);
		assert.deepEqual(await inputHandler({ type: "input", text: "follow up", source: "interactive" }, resumedCtx), {
			action: "continue",
		});
		assert.equal(resumedSelects, 0);
	});
});

test("archive.ts persists archived sessions atomically, deduplicates normalized paths, and tolerates missing or corrupt JSON", () => {
	const dir = mkdtempSync(join(tmpdir(), "smux-arch-"));
	try {
		assert.deepEqual([...readArchivedSessions(dir)], []);

		const sessA = join(dir, "a.jsonl");
		const sessB = join(dir, "b.jsonl");
		writeFileSync(sessA, "{}\n");
		writeFileSync(sessB, "{}\n");

		writeArchivedSessions(dir, [sessB, `${dir}/./a.jsonl`, sessA, ""]);
		const loaded = readArchivedSessions(dir);
		assert.deepEqual([...loaded].sort(), [normalizeSessionPath(sessA), normalizeSessionPath(sessB)].sort());

		writeFileSync(join(dir, ARCHIVE_FILE_NAME), "{corrupt json", "utf8");
		assert.deepEqual([...readArchivedSessions(dir)], []);

		writeFileSync(join(dir, ARCHIVE_FILE_NAME), JSON.stringify({ archivedSessions: "bad-shape" }), "utf8");
		assert.deepEqual([...readArchivedSessions(dir)], []);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("deleteSessionAndConversation cleans unshared agy cid, falls back from trash to unlink, and preserves shared fork cid", async () => {
	const dir = mkdtempSync(join(tmpdir(), "smux-del-"));
	try {
		const cidUnique = "11111111-2222-4333-8444-555555555555";
		const cidShared = "66666666-7777-4888-8999-aaaaaaaaaaaa";
		const fUnique = join(dir, "unique.jsonl");
		const fFork1 = join(dir, "fork1.jsonl");
		const fFork2 = join(dir, "fork2.jsonl");
		const fTrashFallback = join(dir, "fallback.jsonl");
		const fFailBoth = join(dir, "fail-both.jsonl");

		const makeSess = (p, cid) =>
			writeFileSync(
				p,
				`${[
					JSON.stringify({ type: "session", version: 3, id: p, timestamp: "2026-12-12T00:00:00Z", cwd: dir }),
					JSON.stringify({
						type: "message",
						message: { role: "assistant", provider: "antigravity", responseId: `${cid}/1.1` },
					}),
				].join("\n")}\n`,
			);

		makeSess(fUnique, cidUnique);
		makeSess(fFork1, cidShared);
		makeSess(fFork2, cidShared);
		makeSess(fTrashFallback, cidUnique);
		makeSess(fFailBoth, cidUnique);

		// 1. Unique cid resolves before file removal, trashes file, and cleans agy.
		const cleaned = [];
		const resUnique = await deleteSessionAndConversation({
			sessionFile: fUnique,
			otherSessionFiles: [fFork1, fFork2],
			trashFn: async (p) => {
				rmSync(p);
				return { ok: true };
			},
			cleanAgyFn: async (cid) => {
				cleaned.push(cid);
				return { ok: true };
			},
		});
		assert.deepEqual(resUnique, { ok: true, method: "trash", agyStatus: "deleted" });
		assert.deepEqual(cleaned, [cidUnique]);
		assert.equal(existsSync(fUnique), false);

		// 2. Shared fork cid deletes target file but skips cleanAgyFn.
		assert.equal(await isCidReferencedElsewhere(fFork1, cidShared, [fFork1, fFork2]), true);
		const resFork = await deleteSessionAndConversation({
			sessionFile: fFork1,
			otherSessionFiles: [fFork1, fFork2],
			trashFn: async (p) => {
				rmSync(p);
				return { ok: true };
			},
			cleanAgyFn: async () => {
				throw new Error("should not clean shared cid");
			},
		});
		assert.deepEqual(resFork, { ok: true, method: "trash", agyStatus: "skipped-shared" });
		assert.equal(existsSync(fFork1), false);
		assert.equal(existsSync(fFork2), true);

		// 3. Trash failure falls back to unlink and reports agy clean error cleanly.
		const resFallback = await deleteSessionAndConversation({
			sessionFile: fTrashFallback,
			otherSessionFiles: [],
			trashFn: async () => ({ ok: false, error: "gio unavailable" }),
			cleanAgyFn: async () => ({ ok: false, error: "agy busy" }),
		});
		assert.deepEqual(resFallback, {
			ok: true,
			method: "unlink",
			agyStatus: "failed",
			agyError: "agy busy",
		});
		assert.equal(existsSync(fTrashFallback), false);

		// 4. Both trash and unlink fail -> returns ok:false without touching agy.
		const resFail = await deleteSessionAndConversation({
			sessionFile: fFailBoth,
			otherSessionFiles: [],
			trashFn: async () => ({ ok: false, error: "gio failed" }),
			unlinkFn: async () => {
				throw new Error("EACCES");
			},
			cleanAgyFn: async () => {
				throw new Error("must not call cleanAgyFn when file delete failed");
			},
		});
		assert.equal(resFail.ok, false);
		assert.match(resFail.error ?? "", /EACCES.*gio failed/);
		assert.equal(existsSync(fFailBoth), true);

		// 5. Flag-like cid (-flag) is rejected by safeCid, and missing file + notFound agy return clean status.
		const fFlagCid = join(dir, "flag-cid.jsonl");
		makeSess(fFlagCid, "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee");
		const resFlag = await deleteSessionAndConversation({
			sessionFile: fFlagCid,
			otherSessionFiles: [],
			cid: "-rf-evil-flag",
			trashFn: async (p) => {
				rmSync(p);
				return { ok: true };
			},
			cleanAgyFn: async () => {
				throw new Error("must not call cleanAgyFn for leading-dash cid");
			},
		});
		assert.deepEqual(resFlag, { ok: true, method: "trash", agyStatus: "skipped-no-cid" });

		const resMissingNotFound = await deleteSessionAndConversation({
			sessionFile: join(dir, "does-not-exist.jsonl"),
			otherSessionFiles: [],
			cid: cidUnique,
			cleanAgyFn: async () => ({ ok: true, notFound: true }),
		});
		assert.deepEqual(resMissingNotFound, { ok: true, method: "missing", agyStatus: "not-found" });
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("SessionMuxPicker archives/unarchives sessions, toggles Archived view, protects opened sessions, and confirms delete", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-arch-ui-"));
	const home = join(root, "home");
	const dirA = join(home, "Projects", "alpha");
	const dirB = join(home, "Projects", "beta");
	mkdirSync(dirA, { recursive: true });
	mkdirSync(dirB, { recursive: true });

	const archCache = new SessionProgressCache();
	try {
		const fCurrent = join(root, "cur.jsonl");
		const fLiveOther = join(root, "live.jsonl");
		const fClosed1 = join(root, "c1.jsonl");
		const fClosed2 = join(root, "c2.jsonl");
		const fClosed3 = join(root, "c3.jsonl");
		const fStaleArchived = join(root, "already-deleted.jsonl");
		for (const [p, cwd] of [
			[fCurrent, dirA],
			[fLiveOther, dirB],
			[fClosed1, dirA],
			[fClosed2, dirA],
			[fClosed3, dirB],
		]) {
			writeFileSync(
				p,
				`${JSON.stringify({ type: "session", version: 3, id: p, timestamp: "2026-12-12T00:00:00Z", cwd })}\n`,
			);
		}

		const now = new Date();
		const savedSessions = [
			{
				path: fCurrent,
				id: "cur",
				cwd: dirA,
				name: "Current",
				created: now,
				modified: now,
				messageCount: 2,
				firstMessage: "Current",
				allMessagesText: "",
			},
			{
				path: fLiveOther,
				id: "live",
				cwd: dirB,
				name: "Live Other",
				created: now,
				modified: new Date(now - 5_000),
				messageCount: 2,
				firstMessage: "Live Other",
				allMessagesText: "",
			},
			{
				path: fClosed1,
				id: "c1",
				cwd: dirA,
				name: "Closed Alpha 1",
				created: now,
				modified: new Date(now - 10_000),
				messageCount: 2,
				firstMessage: "Closed Alpha 1",
				allMessagesText: "",
			},
			{
				path: fClosed2,
				id: "c2",
				cwd: dirA,
				name: "Closed Alpha 2",
				created: now,
				modified: new Date(now - 20_000),
				messageCount: 2,
				firstMessage: "Closed Alpha 2",
				allMessagesText: "",
			},
			{
				path: fClosed3,
				id: "c3",
				cwd: dirB,
				name: "Closed Beta 3",
				created: now,
				modified: new Date(now - 30_000),
				messageCount: 2,
				firstMessage: "Closed Beta 3",
				allMessagesText: "",
			},
		];
		const live = [
			{
				paneId: "%1",
				sessionFile: fCurrent,
				cwd: dirA,
				pid: process.pid,
				owner: "%1",
				busy: false,
				label: "Current",
			},
			{
				paneId: "%2",
				sessionFile: fLiveOther,
				cwd: dirB,
				pid: process.pid,
				owner: "%1",
				busy: true,
				label: "Live Other",
			},
		];

		const actions = [];
		const persistedArchives = [];
		const deleteCalls = [];
		const picker = new SessionMuxPicker({
			tui: makeFakeTui(130, 34),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dirA,
			currentSessionFile: fCurrent,
			inTmux: true,
			progressCache: archCache,
			loadLive: () => ({ live: [...live], poolPanes: new Set(["%2"]) }),
			loadSavedSessions: async () => savedSessions,
			initialSavedSessions: savedSessions,
			initialArchivedFiles: new Set([fStaleArchived]),
			onArchiveChange: (set) => {
				persistedArchives.push([...set]);
			},
			onDeleteSession: async (item, otherFiles) => {
				deleteCalls.push({ file: item.sessionFile, otherFiles });
				return { ok: true, method: "trash", agyStatus: "deleted" };
			},
			onRename: () => {},
			onDone: (a) => actions.push(a),
			appDataDirs: [],
			homeDir: home,
			disableTimers: true,
		});

		// Stale archived path that no longer exists in savedSessions does not inflate archivedCount.
		assert.doesNotMatch(picker.render(130).map(stripAnsi).join("\n"), /1 archived/);

		// Opened busy background session prompts confirmation before closing/archiving/deleting; current session triggers current-session-op on confirm.
		picker.handleInput("d");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Close & delete current "Current"\?/);
		picker.handleInput("n");
		assert.equal(actions.length, 0);
		picker.handleInput("j"); // Live Other (busy)
		picker.handleInput("a");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Stop & archive running "Live Other"\?/);
		picker.handleInput("n");
		picker.handleInput("d");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Stop & delete running "Live Other"\?/);
		picker.handleInput("n");

		// Archive Closed Alpha 1 -> hides from active list, moves focus to neighbor Closed Alpha 2, updates header & persists.
		picker.handleInput("j"); // Closed Alpha 1
		assert.equal(picker.selectedItem?.sessionFile, fClosed1);
		picker.handleInput("a");
		await new Promise((r) => setTimeout(r, 10));
		assert.equal(picker.selectedItem?.sessionFile, fClosed2);
		assert.equal(persistedArchives.length, 1);
		const afterArchiveText = picker.render(130).map(stripAnsi).join("\n");
		assert.match(afterArchiveText, /1 archived/);
		assert.match(afterArchiveText, /Archived "Closed Alpha 1"/);
		assert.doesNotMatch(afterArchiveText, /Closed Alpha 1\s+\d/);

		// Archived sessions are excluded from folder picker recent titles.
		picker.handleInput("o");
		assert.doesNotMatch(picker.render(130).map(stripAnsi).join("\n"), /Closed Alpha 1/);
		picker.handleInput("o");

		// Press 'A' to switch to Archived Sessions view; Esc returns to active Sessions.
		picker.handleInput("A");
		assert.equal(picker.showArchived, true);
		const archivedViewText = picker.render(130).map(stripAnsi).join("\n");
		assert.match(archivedViewText, /Archived Sessions/);
		assert.match(archivedViewText, /Closed Alpha 1/);
		assert.match(archivedViewText, /a unarchive\s+d delete/);
		assert.doesNotMatch(archivedViewText, /Closed Alpha 2/);

		picker.handleInput("\x1b");
		assert.equal(picker.showArchived, false);
		assert.equal(actions.length, 0);

		// Opening an archived session from Archived view auto-unarchives it.
		picker.handleInput("A");
		picker.handleInput("\r");
		assert.deepEqual(actions.at(-1)?.kind, "select");
		assert.equal(actions.at(-1)?.item.sessionFile, fClosed1);
		assert.equal(picker.archivedFiles.has(normalizeSessionPath(fClosed1)), false);

		// Re-archive Closed Alpha 1, unarchive explicitly with 'a' in Archived view -> shows empty message.
		picker.handleInput("\x1b"); // back to Sessions
		picker.handleInput("j");
		picker.handleInput("j"); // Closed Alpha 1
		assert.equal(picker.selectedItem?.sessionFile, fClosed1);
		picker.handleInput("a");
		picker.handleInput("A");
		picker.handleInput("a");
		const emptyArchivedText = picker.render(130).map(stripAnsi).join("\n");
		assert.match(emptyArchivedText, /No archived sessions\./);
		assert.match(emptyArchivedText, /Unarchived "Closed Alpha 1"/);

		// Return to active list, press 'd' on Closed Alpha 2 -> confirm-delete modal blocks other keys and cancels on 'n'.
		picker.handleInput("A");
		picker.handleInput("j");
		picker.handleInput("j");
		picker.handleInput("j"); // Closed Alpha 2
		assert.equal(picker.selectedItem?.sessionFile, fClosed2);
		picker.handleInput("d");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Delete "Closed Alpha 2"\?/);
		for (const blocked of ["j", "k", "a", "o", "r", "/"]) picker.handleInput(blocked);
		assert.equal(deleteCalls.length, 0);
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Delete "Closed Alpha 2"\?/);
		picker.handleInput("n");
		assert.equal(deleteCalls.length, 0);

		// Confirm delete with 'y' -> removes Closed Alpha 2, moves focus to neighbor Closed Beta 3, shows (+ agy).
		picker.handleInput("d");
		picker.handleInput("y");
		await new Promise((r) => setTimeout(r, 15));
		assert.equal(deleteCalls.length, 1);
		assert.equal(deleteCalls[0].file, fClosed2);
		assert.equal(picker.selectedItem?.sessionFile, fClosed3);
		const afterDeleteText = picker.render(130).map(stripAnsi).join("\n");
		assert.match(afterDeleteText, /Deleted "Closed Alpha 2" \(\+ agy\)/);
		assert.doesNotMatch(afterDeleteText, /Closed Alpha 2\s+\d/);

		for (const w of [130, 76, 36]) {
			const lines = picker.render(w);
			for (const line of lines) assert.equal(visibleWidth(line), w);
		}
		picker.dispose();
	} finally {
		archCache.dispose();
		rmSync(root, { recursive: true, force: true });
	}
});

test("SessionMuxPicker guards in-flight delete, live race, symlink archive cleanup on dispose, and long-title footer hints", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-arch-edge-"));
	const realDir = join(root, "real");
	const linkDir = join(root, "link");
	mkdirSync(realDir, { recursive: true });
	symlinkSync(realDir, linkDir);

	const edgeCache = new SessionProgressCache();
	try {
		const fLong = join(realDir, "long.jsonl");
		const fOther = join(realDir, "other.jsonl");
		const fSymLink = join(linkDir, "long.jsonl");
		for (const p of [fLong, fOther]) {
			writeFileSync(
				p,
				`${JSON.stringify({ type: "session", version: 3, id: p, timestamp: "2026-12-12T00:00:00Z", cwd: realDir })}\n`,
			);
		}

		const now = new Date();
		const longTitle = "Very long session title ".repeat(5).trim();
		const savedSessions = [
			{
				path: fSymLink,
				id: "long",
				cwd: realDir,
				name: longTitle,
				created: now,
				modified: now,
				messageCount: 1,
				firstMessage: longTitle,
				allMessagesText: "",
			},
			{
				path: fOther,
				id: "other",
				cwd: realDir,
				name: "Other session",
				created: now,
				modified: new Date(now - 5_000),
				messageCount: 1,
				firstMessage: "Other session",
				allMessagesText: "",
			},
		];

		let live = [];
		let resolveDel;
		let delCalls = 0;
		const persisted = [];
		const actions = [];
		const picker = new SessionMuxPicker({
			tui: makeFakeTui(76, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: realDir,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live: [...live], poolPanes: new Set() }),
			loadSavedSessions: async () => savedSessions,
			initialSavedSessions: savedSessions,
			initialArchivedFiles: new Set([fSymLink]),
			onArchiveChange: (set) => {
				persisted.push([...set]);
			},
			onDeleteSession: (item) =>
				new Promise((resolve) => {
					delCalls += 1;
					resolveDel = (res) => {
						rmSync(item.sessionFile, { force: true });
						resolve(res);
					};
				}),
			onRename: () => {},
			onDone: (a) => actions.push(a),
			appDataDirs: [],
			homeDir: root,
			disableTimers: true,
		});

		// 1. Long title confirm-delete footer keeps "Enter/y delete · Esc/n cancel" intact at width 76.
		picker.handleInput("A");
		picker.handleInput("d");
		const confirmText = picker.render(76).map(stripAnsi).join("\n");
		assert.match(confirmText, /Enter\/y delete · Esc\/n cancel/);
		picker.handleInput("\x1b");

		// 2. Start async delete on symlinked archived session, verify in-flight blocks d/a/r/Enter.
		picker.handleInput("d");
		picker.handleInput("y");
		await Promise.resolve();
		assert.equal(delCalls, 1);

		for (const blockedKey of ["d", "a", "r", "\r"]) {
			picker.handleInput(blockedKey);
			assert.match(picker.render(76).map(stripAnsi).join("\n"), /(?:Delete|Action) already in progress/);
		}
		assert.equal(actions.length, 0);

		// 3. Disposing picker mid-delete still cleans symlinked archive entry and persists when delete finishes.
		picker.dispose();
		resolveDel({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" });
		await new Promise((r) => setTimeout(r, 15));
		assert.equal(picker.archivedFiles.size, 0);
		assert.deepEqual(persisted.at(-1), []);

		// 4. If session becomes live in a background pane while confirm-delete modal is open, confirming closes it then deletes cleanly.
		let raceCloseCalls = 0;
		let raceDeleteCalls = 0;
		const racePicker = new SessionMuxPicker({
			tui: makeFakeTui(76, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: realDir,
			inTmux: true,
			progressCache: edgeCache,
			loadLive: () => ({ live: [...live], poolPanes: new Set(["%9"]) }),
			loadSavedSessions: async () => [savedSessions[1]],
			initialSavedSessions: [savedSessions[1]],
			onDeleteSession: async (item) => {
				raceDeleteCalls += 1;
				if (item.kind === "opened") raceCloseCalls += 1;
				return { ok: true, method: "unlink", agyStatus: "skipped-no-cid" };
			},
			onRename: () => {},
			onDone: () => {},
			appDataDirs: [],
			homeDir: root,
			disableTimers: true,
		});
		racePicker.handleInput("d");
		live = [
			{
				paneId: "%9",
				sessionFile: fOther,
				cwd: realDir,
				pid: process.pid,
				owner: "%1",
				busy: false,
				label: "Other session",
			},
		];
		racePicker.handleInput("y");
		await new Promise((r) => setTimeout(r, 10));
		assert.equal(raceCloseCalls, 1);
		assert.equal(raceDeleteCalls, 1);
		assert.match(racePicker.render(76).map(stripAnsi).join("\n"), /Deleted "Other session"/);
		racePicker.dispose();
	} finally {
		edgeCache.dispose();
		rmSync(root, { recursive: true, force: true });
	}
});

test("closeBackgroundLiveSession stops PID cleanly, cleans heartbeat, kills pool pane only, and persists sidebar UI state", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-life-"));
	try {
		const uiPath = join(root, "ui-state.json");
		assert.deepEqual(readSidebarUiState(uiPath), { sidebarHidden: false });
		writeFileSync(uiPath, "{broken");
		assert.deepEqual(readSidebarUiState(uiPath), { sidebarHidden: false });
		writeSidebarUiState({ sidebarHidden: true }, uiPath);
		assert.deepEqual(readSidebarUiState(uiPath), { sidebarHidden: true });

		// 1. Background pool pane: sends SIGTERM, unlinks heartbeat, kills pool pane
		let alive = true;
		const signals = [];
		const killedPanes = [];
		const unlinked = [];
		let heartbeats = [
			{ paneId: "%4", sessionFile: "/tmp/a.jsonl", cwd: "/tmp", pid: 4444, owner: "%1", busy: false },
		];
		const resPool = await closeBackgroundLiveSession({
			sessionFile: "/tmp/a.jsonl",
			paneId: "%4",
			readLiveHeartbeats: () => heartbeats,
			listPoolPanes: () => new Set(["%4"]),
			killPoolPane: (p) => {
				killedPanes.push(p);
				return true;
			},
			isPidAlive: () => alive,
			signalPid: (pid, sig) => {
				signals.push([pid, sig]);
				alive = false;
			},
			unlinkHeartbeat: (p) => {
				unlinked.push(p);
				heartbeats = [];
			},
			termTimeoutMs: 120,
			killTimeoutMs: 60,
		});
		assert.deepEqual(resPool, { ok: true, alreadyClosed: false });
		assert.deepEqual(signals, [[4444, "SIGTERM"]]);
		assert.deepEqual(unlinked, ["%4"]);
		assert.deepEqual(killedPanes, ["%4"]);

		// 2. Visible non-pool pane: stops PID & unlinks heartbeat, NEVER calls killPoolPane
		let alive2 = true;
		const killed2 = [];
		let hb2 = [{ paneId: "%5", sessionFile: "/tmp/b.jsonl", cwd: "/tmp", pid: 5555, owner: "%5", busy: false }];
		const resVisible = await closeBackgroundLiveSession({
			sessionFile: "/tmp/b.jsonl",
			paneId: "%5",
			readLiveHeartbeats: () => hb2,
			listPoolPanes: () => new Set(["%4"]),
			killPoolPane: (p) => {
				killed2.push(p);
				return true;
			},
			isPidAlive: () => alive2,
			signalPid: () => {
				alive2 = false;
			},
			unlinkHeartbeat: () => {
				hb2 = [];
			},
			termTimeoutMs: 120,
			killTimeoutMs: 60,
		});
		assert.deepEqual(resVisible, { ok: true, alreadyClosed: false });
		assert.deepEqual(killed2, []);

		// 3. Process refuses SIGTERM and SIGKILL -> returns ok:false without unlinking or killing
		const signals3 = [];
		const resTimeout = await closeBackgroundLiveSession({
			sessionFile: "/tmp/c.jsonl",
			paneId: "%6",
			readLiveHeartbeats: () => [
				{ paneId: "%6", sessionFile: "/tmp/c.jsonl", cwd: "/tmp", pid: 6666, owner: "%1", busy: true },
			],
			listPoolPanes: () => new Set(["%6"]),
			killPoolPane: () => {
				throw new Error("must not kill pool pane on timeout");
			},
			isPidAlive: () => true,
			signalPid: (pid, sig) => signals3.push([pid, sig]),
			unlinkHeartbeat: () => {
				throw new Error("must not unlink on timeout");
			},
			termTimeoutMs: 40,
			killTimeoutMs: 40,
		});
		assert.equal(resTimeout.ok, false);
		assert.deepEqual(signals3, [
			[6666, "SIGTERM"],
			[6666, "SIGKILL"],
		]);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("OpenedSessionsSidebar groups by folder, numbers items stably, highlights current row, and handles keys/mouse", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-sidebar-"));
	try {
		const dirAlpha = join(root, "proj-alpha");
		const dirBeta = join(root, "proj-beta");
		mkdirSync(dirAlpha, { recursive: true });
		mkdirSync(dirBeta, { recursive: true });

		const fCur = join(dirAlpha, "cur.jsonl");
		const fBg = join(dirAlpha, "bg.jsonl");
		const fSplit = join(dirBeta, "split.jsonl");
		const fBusy = join(dirBeta, "busy.jsonl");
		for (const [p, d] of [
			[fCur, dirAlpha],
			[fBg, dirAlpha],
			[fSplit, dirBeta],
			[fBusy, dirBeta],
		]) {
			writeFileSync(
				p,
				`${JSON.stringify({ type: "session", version: 3, id: p, timestamp: "2026-12-12T00:00:00Z", cwd: d })}\n`,
			);
		}
		const live = [
			{
				paneId: "%5",
				sessionFile: fBusy,
				cwd: dirBeta,
				pid: process.pid,
				owner: "%1",
				busy: true,
				label: "Running Worker",
			},
			{
				paneId: "%2",
				sessionFile: fBg,
				cwd: dirAlpha,
				pid: process.pid,
				owner: "%1",
				busy: false,
				label: "Background Idle",
			},
			{
				paneId: "%4",
				sessionFile: fSplit,
				cwd: dirBeta,
				pid: process.pid,
				owner: "%1",
				busy: false,
				label: "Split Visible",
			},
			{
				paneId: "%1",
				sessionFile: fCur,
				cwd: dirAlpha,
				pid: process.pid,
				owner: "%1",
				busy: false,
				label: "Current Task",
			},
		];
		const poolPanes = new Set(["%2", "%5"]);

		const switched = [];
		const closed = [];
		const deleted = [];
		const currentOps = [];
		let unfocused = 0;
		let hiddenCalls = 0;

		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(143, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dirAlpha,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live: [...live], poolPanes: new Set(poolPanes) }),
			onSwitch: (it) => switched.push(it.sessionFile),
			onClose: async (it) => {
				closed.push(it.sessionFile);
				return { ok: true };
			},
			onArchive: async () => ({ ok: true }),
			onDelete: async (it) => {
				deleted.push(it.sessionFile);
				return { ok: true, method: "unlink", agyStatus: "deleted" };
			},
			onCurrentOp: (op, it) => currentOps.push([op, it.sessionFile]),
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {
				unfocused += 1;
			},
			onHide: () => {
				hiddenCalls += 1;
			},
			appDataDirs: [],
			homeDir: root,
			disableTimers: true,
		});

		assert.deepEqual(
			sidebar.items.map((it) => it.sessionFile),
			[fCur, fBg, fSplit, fBusy],
		);

		for (const width of [25, 34]) {
			const lines = sidebar.render(width);
			assert.equal(lines.length, 24);
			for (const line of lines) {
				assert.equal(visibleWidth(line), width);
			}
		}

		const lines34 = sidebar.render(34);
		const plain34 = lines34.map(stripAnsi);
		const fullPlain = plain34.join("\n");
		assert.match(fullPlain, /Opened\s+4\s*│/);
		assert.match(fullPlain, /proj-alpha/);
		assert.match(fullPlain, /proj-beta/);
		assert.equal(fullPlain.includes("●"), false);
		assert.doesNotMatch(fullPlain, /\b(current|idle|working|pane)\b/);
		assert.match(fullPlain, /alt\+h focus · alt\+j hide/);
		assert.equal(fullPlain.includes("alt+l"), false);

		// Row 3 = item 1 (current, highlighted), Row 4 = item 2 (idle pool ○), Row 6 = proj-beta, Row 7 = item 3 (split ◫), Row 8 = item 4 (busy ⠋)
		assert.equal(lines34[3].includes("\x1b[48;2;"), true);
		assert.match(plain34[3], /^\s+1\s+Current Task.*○\s+×\s+│$/);
		assert.equal(lines34[4].includes("\x1b[48;2;"), false);
		assert.match(plain34[4], /^\s+2\s+Background Idle.*○\s+×\s+│$/);
		assert.match(plain34[6], /^ proj-beta\s+│$/);
		assert.equal(lines34[7].includes("\x1b[48;2;"), false);
		assert.match(plain34[7], /^\s+3\s+Split Visible.*◫\s+×\s+│$/);
		assert.equal(lines34[8].includes("\x1b[48;2;"), false);
		assert.match(plain34[8], /^\s+4\s+Running Worker.*⠋\s+×\s+│$/);

		// Switching current pane preserves stable folder/session numbering while shifting highlight
		const sidebarSwitched = new OpenedSessionsSidebar({
			tui: makeFakeTui(143, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%5",
			currentCwd: dirBeta,
			currentSessionFile: fBusy,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live: [...live], poolPanes: new Set(["%2", "%1"]) }),
			onSwitch: () => {},
			onClose: async () => ({ ok: true }),
			onArchive: async () => ({ ok: true }),
			onDelete: async () => ({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			appDataDirs: [],
			homeDir: root,
			disableTimers: true,
		});
		assert.deepEqual(
			sidebarSwitched.items.map((it) => it.sessionFile),
			[fCur, fBg, fSplit, fBusy],
		);
		const altLines = sidebarSwitched.render(34);
		assert.equal(altLines[3].includes("\x1b[48;2;"), false);
		assert.equal(altLines[8].includes("\x1b[48;2;"), true);
		sidebarSwitched.dispose();

		// Focused cursor moves highlight; unfocus returns highlight to current session
		sidebar.setFocused(true);
		sidebar.handleInput("j");
		const focusedLines = sidebar.render(34);
		assert.equal(focusedLines[3].includes("\x1b[48;2;"), false);
		assert.equal(focusedLines[4].includes("\x1b[48;2;"), true);
		sidebar.setFocused(false);
		const unfocusedLines = sidebar.render(34);
		assert.equal(unfocusedLines[3].includes("\x1b[48;2;"), true);
		assert.equal(unfocusedLines[4].includes("\x1b[48;2;"), false);

		// Pressing 1-9 while focused jumps straight to that numbered session and unfocuses
		sidebar.setFocused(true);
		sidebar.handleInput("3");
		assert.deepEqual(switched, [fSplit]);
		assert.equal(unfocused, 1);
		sidebar.setFocused(false);

		// Mouse click on background row body (y=4 at width 25) switches
		sidebar.render(25);
		const switchRes = sidebar.handleMouse({ type: "press", button: "left", x: 5, y: 4 });
		assert.deepEqual(switchRes, { handled: true, render: true });
		assert.deepEqual(switched, [fSplit, fBg]);

		// Click [x] on idle background row (y=4, x=22 at width 25) closes immediately without focus steal
		const closeRes = sidebar.handleMouse({ type: "press", button: "left", x: 22, y: 4 });
		assert.deepEqual(closeRes, { handled: true, render: true });
		await new Promise((r) => setTimeout(r, 10));
		assert.deepEqual(closed, [fBg]);

		// Keyboard delete on busy item requires confirmation and then runs onDelete
		sidebar.setFocused(true);
		const busyIdx = sidebar.items.findIndex((i) => i.sessionFile === fBusy);
		for (let i = 0; i < busyIdx; i++) sidebar.handleInput("j");
		sidebar.handleInput("d");
		assert.match(sidebar.render(25).map(stripAnsi).join("\n"), /Delete "Running/);
		sidebar.handleInput("y");
		await new Promise((r) => setTimeout(r, 10));
		assert.deepEqual(deleted, [fBusy]);

		sidebar.handleInput("\x1b");
		assert.equal(unfocused, 2);

		// Alt+H cancels any active confirmation and unfocuses; Alt+J hides
		sidebar.setFocused(true);
		sidebar.handleInput("d");
		assert.match(sidebar.render(25).map(stripAnsi).join("\n"), /Delete "/);
		sidebar.handleInput("\x1bh");
		assert.equal(unfocused, 3);
		sidebar.setFocused(false);
		assert.doesNotMatch(sidebar.render(25).map(stripAnsi).join("\n"), /Delete "/);
		sidebar.setFocused(true);
		sidebar.handleInput("\x1bj");
		assert.equal(hiddenCalls, 1);

		sidebar.dispose();

		// Duplicate folder basenames disambiguate with parent/name, falling back to full display path when needed
		const dirAApp = join(root, "team-a", "app");
		const dirBApp = join(root, "team-b", "app");
		mkdirSync(dirAApp, { recursive: true });
		mkdirSync(dirBApp, { recursive: true });
		const fA = join(dirAApp, "a.jsonl");
		const fB = join(dirBApp, "b.jsonl");
		writeFileSync(
			fA,
			`${JSON.stringify({ type: "session", version: 3, id: fA, timestamp: "2026-12-12T00:00:00Z", cwd: dirAApp })}\n`,
		);
		writeFileSync(
			fB,
			`${JSON.stringify({ type: "session", version: 3, id: fB, timestamp: "2026-12-12T00:00:00Z", cwd: dirBApp })}\n`,
		);
		const dupSidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(143, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dirAApp,
			currentSessionFile: fA,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({
				live: [
					{
						paneId: "%1",
						sessionFile: fA,
						cwd: dirAApp,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "App A",
					},
					{
						paneId: "%2",
						sessionFile: fB,
						cwd: dirBApp,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "App B",
					},
				],
				poolPanes: new Set(["%2"]),
			}),
			onSwitch: () => {},
			onClose: async () => ({ ok: true }),
			onArchive: async () => ({ ok: true }),
			onDelete: async () => ({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			appDataDirs: [],
			homeDir: root,
			disableTimers: true,
		});
		const dupPlain = dupSidebar.render(34).map(stripAnsi).join("\n");
		assert.match(dupPlain, /team-a\/app/);
		assert.match(dupPlain, /team-b\/app/);
		dupSidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("S2/S3: runner.mjs loads 0o600 mux env file, unlinks it, deletes PI_MUX_ENV_FILE, and removes runner.sh", async () => {
	assert.equal(existsSync(new URL("../runner.sh", import.meta.url)), false);

	const root = mkdtempSync(join(tmpdir(), "smux-runner-env-"));
	try {
		const runtime = muxRuntimePaths(join(root, "agent"));
		assert.equal(statSync(runtime.root).mode & 0o777, 0o700);
		assert.equal(statSync(runtime.heartbeatsDir).mode & 0o777, 0o700);
		assert.equal(statSync(runtime.readyDir).mode & 0o777, 0o700);
		assert.equal(statSync(runtime.envDir).mode & 0o777, 0o700);

		const envFile = writeMuxEnvFile(runtime.envDir, {
			OPENAI_API_KEY: "sk-secret-value",
			PI_MUX_SHOULD_SKIP: "skip",
		});
		assert.equal(statSync(envFile).mode & 0o777, 0o600);

		const outFile = join(root, "child-env.json");
		const childScript = join(root, "child.mjs");
		writeFileSync(
			childScript,
			`import { writeFileSync } from "node:fs"; writeFileSync(${JSON.stringify(outFile)}, JSON.stringify({ apiKey: process.env.OPENAI_API_KEY ?? null, envFileVar: process.env.PI_MUX_ENV_FILE ?? null, skipped: process.env.PI_MUX_SHOULD_SKIP ?? null }));`,
		);

		const runnerPath = new URL("../runner.mjs", import.meta.url).pathname;
		await execFileAsync(process.execPath, [runnerPath, process.execPath, childScript], {
			env: {
				...process.env,
				PI_MUX_ENV_FILE: envFile,
				TMUX_PANE: "",
			},
			timeout: 5000,
		});

		const captured = JSON.parse(readFileSync(outFile, "utf8"));
		assert.equal(captured.apiKey, "sk-secret-value");
		assert.equal(captured.envFileVar, null);
		assert.equal(captured.skipped, null);
		assert.equal(existsSync(envFile), false);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("L4: sidebar.ts confirms delete even when idle (!skipConfirmIfIdle || item.isBusy), and executes idle close immediately", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-l4-confirm-"));
	try {
		const dir = join(root, "proj");
		mkdirSync(dir, { recursive: true });
		const fCur = join(dir, "cur.jsonl");
		const fIdle = join(dir, "idle.jsonl");
		const fBusy = join(dir, "busy.jsonl");
		for (const f of [fCur, fIdle, fBusy]) {
			writeFileSync(f, `${JSON.stringify({ type: "session", version: 3, id: f, cwd: dir })}\n`);
		}

		const closed = [];
		const deleted = [];
		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(140, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dir,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({
				live: [
					{ paneId: "%1", sessionFile: fCur, cwd: dir, pid: process.pid, owner: "%1", busy: false, label: "Cur" },
					{
						paneId: "%2",
						sessionFile: fIdle,
						cwd: dir,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "IdleBg",
					},
					{
						paneId: "%3",
						sessionFile: fBusy,
						cwd: dir,
						pid: process.pid,
						owner: "%1",
						busy: true,
						label: "BusyBg",
					},
				],
				poolPanes: new Set(["%2", "%3"]),
			}),
			onSwitch: () => {},
			onClose: async (it) => {
				closed.push(it.sessionFile);
				return { ok: true };
			},
			onArchive: async () => ({ ok: true }),
			onDelete: async (it) => {
				deleted.push(it.sessionFile);
				return { ok: true, method: "unlink", agyStatus: "skipped-no-cid" };
			},
			onCurrentOp: () => {},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			homeDir: root,
			disableTimers: true,
		});

		sidebar.setFocused(true);
		sidebar.handleInput("j"); // select IdleBg (idle)
		assert.equal(sidebar.selectedItem?.sessionFile, fIdle);

		// 'd' passes skipConfirmIfIdle = false -> MUST confirm even though IdleBg is idle!
		sidebar.handleInput("d");
		assert.match(sidebar.render(34).map(stripAnsi).join("\n"), /Delete "IdleBg"\?/);
		assert.equal(deleted.length, 0);
		sidebar.handleInput("n");

		// 'x' passes skipConfirmIfIdle = true -> idle session closes immediately without confirmation
		sidebar.handleInput("x");
		await new Promise((r) => setTimeout(r, 15));
		assert.deepEqual(closed, [fIdle]);

		// 'x' on BusyBg (busy) prompts Stop confirmation
		sidebar.handleInput("j");
		assert.equal(sidebar.selectedItem?.sessionFile, fBusy);
		sidebar.handleInput("x");
		assert.match(sidebar.render(34).map(stripAnsi).join("\n"), /Stop "BusyBg"\?/);

		sidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("L4: spawnInPoolAndSwap kills hung pane and throws when ready signal times out", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-l4-ready-"));
	const origPath = process.env.PATH;
	try {
		const binDir = join(root, "bin");
		const agentDir = join(root, "agent");
		const logPath = join(root, "tmux.log");
		mkdirSync(binDir, { recursive: true });
		mkdirSync(agentDir, { recursive: true });

		const fakeTmux = join(binDir, "tmux");
		writeFileSync(
			fakeTmux,
			[
				`#!${process.execPath}`,
				`import { appendFileSync } from "node:fs";`,
				`const args = process.argv.slice(2);`,
				`appendFileSync(${JSON.stringify(logPath)}, JSON.stringify(args) + "\\n");`,
				`const clean = args[0] === "-L" ? args.slice(2) : args;`,
				`const cmd = clean[0];`,
				`if (cmd === "has-session") process.exit(1);`,
				`if (cmd === "new-session" || cmd === "new-window") { process.stdout.write("%77\\n"); process.exit(0); }`,
				`if (cmd === "list-panes") { process.stdout.write("%1\\n%77\\n"); process.exit(0); }`,
				`process.exit(0);`,
			].join("\n"),
		);
		chmodSync(fakeTmux, 0o755);

		process.env.PATH = `${binDir}:${origPath ?? ""}`;
		await assert.rejects(
			() =>
				spawnInPoolAndSwap({
					sessionFile: join(root, "sess.jsonl"),
					targetCwd: root,
					fallbackCwd: root,
					currentPaneId: "%1",
					commandOverride: ["true"],
					readyTimeoutMs: 120,
					tmuxSocket: "test-sock",
					agentDir,
				}),
			/did not signal ready/i,
		);

		const calls = readFileSync(logPath, "utf8")
			.trim()
			.split("\n")
			.map((l) => JSON.parse(l));
		assert.equal(
			calls.some((a) => a.includes("swap-pane")),
			false,
		);
		assert.ok(calls.some((a) => a[0] === "-L" && a[1] === "test-sock" && a[2] === "kill-pane" && a[4] === "%77"));
	} finally {
		process.env.PATH = origPath;
		rmSync(root, { recursive: true, force: true });
	}
});

test("L4: cleanup-worker uses -L tmuxSocket and lifecycle + cleanup-worker refuse to signal non-pi/non-node PIDs", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-l4-worker-"));
	const origPath = process.env.PATH;
	let sleeper = null;
	try {
		const binDir = join(root, "bin");
		const logPath = join(root, "tmux.log");
		mkdirSync(binDir, { recursive: true });

		const fakeTmux = join(binDir, "tmux");
		writeFileSync(
			fakeTmux,
			[
				`#!${process.execPath}`,
				`import { appendFileSync } from "node:fs";`,
				`const args = process.argv.slice(2);`,
				`appendFileSync(${JSON.stringify(logPath)}, JSON.stringify(args) + "\\n");`,
				`const clean = args[0] === "-L" ? args.slice(2) : args;`,
				`if (clean[0] === "list-panes") { process.stdout.write("%88\\n"); }`,
				`process.exit(0);`,
			].join("\n"),
		);
		chmodSync(fakeTmux, 0o755);
		process.env.PATH = `${binDir}:${origPath ?? ""}`;

		// Spawn a real non-node/non-pi child (`sleep 30`) to test PID identity protection.
		sleeper = spawn("sleep", ["30"], { stdio: "ignore" });
		const sleeperPid = sleeper.pid;
		assert.ok(sleeperPid);

		const hbDir = join(root, "hb");
		mkdirSync(hbDir, { recursive: true });
		const hbFile = join(hbDir, "_88.json");
		writeFileSync(
			hbFile,
			JSON.stringify({
				paneId: "%88",
				sessionFile: join(root, "s.jsonl"),
				cwd: root,
				pid: sleeperPid,
				owner: "%1",
				busy: false,
			}),
		);

		// 1. closeBackgroundLiveSession refuses to signal `sleep` PID and cleans stale heartbeat.
		const closeRes = await closeBackgroundLiveSession({
			sessionFile: join(root, "s.jsonl"),
			paneId: "%88",
			heartbeatDir: hbDir,
			tmuxSocket: "sock-l4",
		});
		assert.deepEqual(closeRes, { ok: true, alreadyClosed: true });
		assert.equal(existsSync(hbFile), false);
		assert.doesNotThrow(() => process.kill(sleeperPid, 0));

		// 2. cleanup-worker.mjs refuses to kill `sleep` PID and passes `-L sock-l4` to tmux.
		const workerPath = new URL("../cleanup-worker.mjs", import.meta.url).pathname;
		await execFileAsync(
			process.execPath,
			[
				workerPath,
				JSON.stringify({
					oldPid: sleeperPid,
					oldPaneId: "%88",
					heartbeatPath: join(root, "missing-hb.json"),
					poolSession: "_pi-mux",
					tmuxSocket: "sock-l4",
					op: "close",
				}),
			],
			{ timeout: 5000 },
		);

		assert.doesNotThrow(() => process.kill(sleeperPid, 0));
		const calls = readFileSync(logPath, "utf8")
			.trim()
			.split("\n")
			.map((l) => JSON.parse(l));
		assert.ok(calls.some((a) => a[0] === "-L" && a[1] === "sock-l4" && a[2] === "list-panes"));
		assert.ok(calls.some((a) => a[0] === "-L" && a[1] === "sock-l4" && a[2] === "kill-pane" && a[4] === "%88"));
	} finally {
		if (sleeper?.pid) {
			try {
				process.kill(sleeper.pid, "SIGKILL");
			} catch {}
		}
		process.env.PATH = origPath;
		rmSync(root, { recursive: true, force: true });
	}
});

test("R3/L6: OpenedSessionsSidebar pauses spinner timer when hidden/parked and honors configurable keymaps", () => {
	withHermeticEnv(({ root, agentDir }) => {
		writeFileSync(
			join(agentDir, "pi-agy.json"),
			JSON.stringify({
				keymaps: {
					switchSessions: "alt+q",
					toggleSessionsSidebar: "alt+w",
					focusSessionsSidebar: "alt+e",
				},
			}),
		);
		const shortcuts = new Map();
		sessionMuxExtension({
			on() {},
			registerCommand() {},
			registerShortcut(key, opts) {
				shortcuts.set(key, opts);
			},
			sendUserMessage() {},
			setSessionName() {},
			events: { on: () => () => {}, emit: () => {} },
		});
		assert.ok(shortcuts.has("alt+q"));
		assert.ok(shortcuts.has("alt+w"));
		assert.ok(shortcuts.has("alt+e"));
		assert.equal(shortcuts.has("alt+s"), false);

		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(140, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: root,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({
				live: [
					{
						paneId: "%1",
						sessionFile: join(root, "s.jsonl"),
						cwd: root,
						pid: process.pid,
						owner: "%1",
						busy: true,
					},
				],
				poolPanes: new Set(),
			}),
			onSwitch: () => {},
			onClose: async () => ({ ok: true }),
			onArchive: async () => ({ ok: true }),
			onDelete: async () => ({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			homeDir: root,
		});
		assert.equal(sidebar.hasSpinnerTimer, true);
		sidebar.setPaused(true);
		assert.equal(sidebar.hasSpinnerTimer, false);
		sidebar.setPaused(false);
		assert.equal(sidebar.hasSpinnerTimer, true);
		sidebar.dispose();
	});
});

test("SessionHeartbeatTracker.setDir and session_start honor PI_CODING_AGENT_DIR changes after load", () => {
	withHermeticEnv(({ root, agentDir }) => {
		const dirA = join(root, "hb-a");
		const dirB = join(root, "hb-b");
		const tracker = new SessionHeartbeatTracker({ dir: dirA });
		try {
			tracker.start({
				paneId: "%41",
				sessionFile: join(root, "s1.jsonl"),
				cwd: root,
				pid: process.pid,
				owner: "%41",
				busy: false,
			});
			assert.equal(existsSync(join(dirA, "_41.json")), true);

			// Same dir does not stop active heartbeat.
			tracker.setDir(dirA);
			assert.equal(existsSync(join(dirA, "_41.json")), true);

			// Changing dir stops old heartbeat and writes subsequent ones to new dir.
			tracker.setDir(dirB);
			assert.equal(existsSync(join(dirA, "_41.json")), false);
			tracker.start({
				paneId: "%41",
				sessionFile: join(root, "s1.jsonl"),
				cwd: root,
				pid: process.pid,
				owner: "%41",
				busy: true,
			});
			assert.equal(existsSync(join(dirA, "_41.json")), false);
			assert.equal(existsSync(join(dirB, "_41.json")), true);
		} finally {
			tracker.stop();
		}

		// Verify session_start updates tracker dir when PI_CODING_AGENT_DIR changes after extension init.
		const agentA = agentDir;
		const agentB = join(root, "agent-b");
		mkdirSync(agentB, { recursive: true });
		process.env.TMUX = "/tmp/tmux-test/default,123,0";
		process.env.TMUX_PANE = "%42";
		process.env.PI_MUX_TMUX_SOCKET = "smux-nonexistent-test";

		const handlers = new Map();
		sessionMuxExtension({
			on(name, fn) {
				handlers.set(name, fn);
			},
			registerCommand() {},
			registerShortcut() {},
			sendUserMessage() {},
			setSessionName() {},
			events: { on: () => () => {}, emit: () => {} },
		});

		const sessionStart = handlers.get("session_start");
		const sessionShutdown = handlers.get("session_shutdown");
		assert.ok(sessionStart);
		assert.ok(sessionShutdown);

		const sessFile = join(root, "sess.jsonl");
		writeFileSync(sessFile, `${JSON.stringify({ type: "session", version: 3, id: "s1", cwd: root })}\n`);
		const ctx = {
			mode: "print",
			hasUI: false,
			cwd: root,
			isIdle: () => true,
			sessionManager: {
				getSessionFile: () => sessFile,
				getSessionName: () => undefined,
				getBranch: () => [],
				getHeader: () => null,
			},
		};

		try {
			process.env.PI_CODING_AGENT_DIR = agentA;
			sessionStart({ type: "session_start" }, ctx);
			const hbDirA = muxRuntimePaths(agentA).heartbeatsDir;
			assert.equal(existsSync(join(hbDirA, "_42.json")), true);

			process.env.PI_CODING_AGENT_DIR = agentB;
			sessionStart({ type: "session_start" }, ctx);
			const hbDirB = muxRuntimePaths(agentB).heartbeatsDir;
			assert.equal(existsSync(join(hbDirA, "_42.json")), false);
			assert.equal(existsSync(join(hbDirB, "_42.json")), true);
		} finally {
			sessionShutdown({ type: "session_shutdown" }, ctx);
		}
	});
});

test("cleanup-worker falls back to XDG Trash when gio is unavailable in PATH", async () => {
	if (process.platform !== "linux") return;
	const root = mkdtempSync(join(tmpdir(), "smux-worker-trash-"));
	try {
		const home = join(root, "home");
		const xdgDataHome = join(root, "xdg-data");
		const emptyBin = join(root, "empty-bin");
		mkdirSync(home, { recursive: true });
		mkdirSync(emptyBin, { recursive: true });

		const workerPath = new URL("../cleanup-worker.mjs", import.meta.url).pathname;

		// 1. Uses $XDG_DATA_HOME/Trash when set and gio is missing.
		const sess1 = join(root, "sess-xdg.jsonl");
		writeFileSync(sess1, '{"type":"session","id":"1"}\n');
		await execFileAsync(
			process.execPath,
			[
				workerPath,
				JSON.stringify({
					oldPid: 999999,
					op: "delete",
					sessionFile: sess1,
					skipIdentityCheck: true,
				}),
			],
			{
				env: {
					HOME: home,
					XDG_DATA_HOME: xdgDataHome,
					PATH: emptyBin,
				},
				timeout: 5000,
			},
		);
		assert.equal(existsSync(sess1), false);
		const xdgFiles = readdirSync(join(xdgDataHome, "Trash", "files"));
		const xdgInfo = readdirSync(join(xdgDataHome, "Trash", "info"));
		assert.equal(xdgFiles.length, 1);
		assert.equal(xdgInfo.length, 1);
		assert.match(xdgFiles[0], /^sess-xdg\.jsonl\./);
		assert.equal(xdgInfo[0], `${xdgFiles[0]}.trashinfo`);
		assert.equal(
			readFileSync(join(xdgDataHome, "Trash", "files", xdgFiles[0]), "utf8"),
			'{"type":"session","id":"1"}\n',
		);
		assert.match(readFileSync(join(xdgDataHome, "Trash", "info", xdgInfo[0]), "utf8"), /^\[Trash Info\]\nPath=/);

		// 2. Falls back to ~/.local/share/Trash when XDG_DATA_HOME is unset.
		const sess2 = join(root, "sess-home.jsonl");
		writeFileSync(sess2, '{"type":"session","id":"2"}\n');
		await execFileAsync(
			process.execPath,
			[
				workerPath,
				JSON.stringify({
					oldPid: 999999,
					op: "delete",
					sessionFile: sess2,
					skipIdentityCheck: true,
				}),
			],
			{
				env: {
					HOME: home,
					PATH: emptyBin,
				},
				timeout: 5000,
			},
		);
		assert.equal(existsSync(sess2), false);
		const homeFiles = readdirSync(join(home, ".local", "share", "Trash", "files"));
		const homeInfo = readdirSync(join(home, ".local", "share", "Trash", "info"));
		assert.equal(homeFiles.length, 1);
		assert.equal(homeInfo.length, 1);
		assert.match(homeFiles[0], /^sess-home\.jsonl\./);
		assert.equal(homeInfo[0], `${homeFiles[0]}.trashinfo`);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("non-tmux session_start writes local-<pid> heartbeat, warns on live double-attach, and cleans up on shutdown", () =>
	withHermeticEnv(({ root, agentDir }) => {
		delete process.env.TMUX;
		delete process.env.TMUX_PANE;

		const sharedSessionFile = join(root, "shared-session.jsonl");
		writeFileSync(sharedSessionFile, '{"type":"session","id":"s1","cwd":"/work/proj"}\n');

		// Spawn a lightweight background sleeper so we have a real, distinct living PID on this host.
		const peerProc = spawn(process.execPath, ["-e", "setInterval(() => {}, 10000)"], { stdio: "ignore" });
		const hbDir = join(agentDir, "mux", "heartbeats");
		const peerTracker = new SessionHeartbeatTracker({ dir: hbDir });

		try {
			assert.ok(peerProc.pid && peerProc.pid !== process.pid);
			peerTracker.start({
				paneId: `local-${peerProc.pid}`,
				sessionFile: sharedSessionFile,
				cwd: "/work/proj",
				pid: peerProc.pid,
				owner: `local-${peerProc.pid}`,
				busy: true,
			});

			const handlers = new Map();
			const notifications = [];
			const pi = {
				on(name, fn) {
					handlers.set(name, fn);
				},
				registerCommand() {},
				registerShortcut() {},
				sendUserMessage() {},
				setSessionName() {},
			};
			sessionMuxExtension(pi);

			const ctx = {
				mode: "rpc",
				hasUI: true,
				cwd: "/work/proj",
				isIdle: () => true,
				sessionManager: {
					getSessionFile: () => sharedSessionFile,
					getSessionName: () => "Shared Work",
					getBranch: () => [],
					getHeader: () => ({ cwd: "/work/proj" }),
				},
				ui: {
					setStatus() {},
					notify(msg, level) {
						notifications.push({ msg, level });
					},
				},
			};

			handlers.get("session_start")({}, ctx);

			// 1. Warned about concurrent double-attach by peerProc.pid
			assert.ok(
				notifications.some((n) => n.level === "warning" && n.msg.includes(String(peerProc.pid))),
				`Expected double-attach warning mentioning PID ${peerProc.pid}, got: ${JSON.stringify(notifications)}`,
			);

			// 2. Wrote our own local-<process.pid>.json heartbeat outside tmux
			const ownHbFile = join(hbDir, `local-${process.pid}.json`);
			assert.equal(existsSync(ownHbFile), true, "Expected local-<pid>.json heartbeat outside tmux");

			// 3. Shutdown removes our own heartbeat while leaving peer heartbeat intact
			handlers.get("session_shutdown")({}, ctx);
			assert.equal(existsSync(ownHbFile), false, "Expected local-<pid>.json removed on session_shutdown");
			assert.equal(existsSync(join(hbDir, `local-${peerProc.pid}.json`)), true);
		} finally {
			peerTracker.stop();
			peerProc.kill("SIGTERM");
		}
	}));
