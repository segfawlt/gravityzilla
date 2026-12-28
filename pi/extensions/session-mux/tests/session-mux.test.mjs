import assert from "node:assert/strict";
import { execFile, execFileSync, spawn } from "node:child_process";
import {
	chmodSync,
	copyFileSync,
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
import { Container, Text, TuiAltScreen, visibleWidth } from "@earendil-works/pi-tui";
import { muxRuntimePaths, writeMuxEnvFile } from "../../_shared/bins.ts";
import { getSharedBrainWorkerClient } from "../../_shared/brain-worker-client.ts";
import { getOrCreateRightDock, setActiveTui } from "../../_shared/right-dock.ts";
import {
	ARCHIVE_FILE_NAME,
	deleteSessionAndConversation,
	isCidReferencedElsewhere,
	normalizeSessionPath,
	readArchivedSessions,
	writeArchivedSessions,
} from "../archive.ts";
import {
	clearEditorDraft,
	consumeRestoredEditorDraft,
	paneDraftPath,
	readSessionEditorDraft,
	sessionDraftPath,
	writeEditorDraft,
} from "../drafts.ts";
import {
	detectProjectMarkers,
	discoverProjectFolders,
	expandUserPath,
	filterAndAugmentFolders,
	isHomeDir,
} from "../folders.ts";
import {
	findLiveBySessionFile,
	heartbeatFilePath,
	inspectHeartbeats,
	listActiveHeartbeats,
	SessionHeartbeatTracker,
} from "../heartbeat.ts";
import sessionMuxExtension, { clearSessionMuxReloadGuards, didLastTurnFinishCleanly } from "../index.ts";
import {
	closeBackgroundLiveSession,
	isEmptyUnnamedSessionFile,
	pickFallbackLiveSession,
	readMuxActionNotice,
	readReloadSeq,
	readSidebarUiState,
	writeMuxActionNotice,
	writeSidebarUiState,
} from "../lifecycle.ts";
import {
	extractSessionTailMeta,
	readSessionHeaderCwd,
	resolveProgressPillRole,
	SessionProgressCache,
} from "../progress.ts";
import {
	buildGroupedOrder,
	clearSidebarGitCache,
	formatShiftMouseCaptureSeq,
	OpenedSessionsSidebar,
} from "../sidebar.ts";
import { SessionMuxPicker } from "../switcher.ts";
import {
	collectSafeMuxEnvArgs,
	parseTmuxPaneVisibility,
	resolveSafeCwd,
	spawnInPoolAndSwap,
	waitForReadyOrPromptAsync,
	willPromptForProjectTrust,
} from "../tmux-pool.ts";
// biome-ignore lint/correctness/useImportExtensions: .mjs runtime module imported directly by Node test runner
import { isValidTmuxSocket, tmuxDoubleQuote } from "../tmux-workspace.mjs";
import {
	clearTmuxWorkspaceSnapshot,
	installTmuxConfBlock,
	readDormantSessions,
	readTmuxWorkspaceSnapshot,
	removeSessionFromWorkspaceSnapshot,
	saveTmuxWorkspaceSnapshot,
	uninstallTmuxConfBlock,
	writeDormantSessions,
} from "../workspace.ts";
import {
	AUTO_WORKTREE_MARKER,
	createAutoWorktreeFromDefaultBranch,
	inspectGitCheckout,
	resolvePrimaryCheckoutCwd,
	tryCleanupUntouchedAutoWorktree,
} from "../worktree.ts";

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
			/j\/k move\s+Tab section\s+\/ search\s+v select\s+n new\s+o folder\s+r rename\s+x close\s+a archive\s+d delete\s+Enter switch\s+Esc\/q close/,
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
		const altN = shortcuts.get("alt+n");
		assert.ok(sessionsCmd);
		assert.ok(altS);
		assert.ok(altN);
		assert.ok(shortcuts.has("alt+h"));
		assert.ok(shortcuts.has("alt+,"));
		assert.ok(shortcuts.has("alt+j"));
		assert.ok(shortcuts.has("alt+k"));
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
		await altN({
			mode: "tui",
			cwd: "/tmp",
			isIdle: () => true,
			sessionManager: {
				getSessionFile: () => undefined,
				getSessionName: () => undefined,
				getBranch: () => [],
				getHeader: () => null,
			},
			ui: { notify() {} },
		});
		assert.equal(sent.length, 2);
		assert.deepEqual(sent.at(-1), ["/sessions --new", { expandPromptTemplates: true }]);
	});
});

test("SessionMuxPicker uses theme selectedBg on truecolor and inverse fallback when selectedBg is empty", () => {
	const makeTheme = (selectedBg, appearance, surfaceBgs = {}) =>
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
				...surfaceBgs,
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
	assert.equal(truecolorLines[0].startsWith("\x1b[48;2;29;25;17m"), true);
	assert.match(stripAnsi(truecolorLines[0]), /^╭─+╮$/);
	assert.match(stripAnsi(truecolorLines[1]), /^│ .* │$/);
	assert.match(stripAnsi(truecolorLines.at(-1)), /^╰─+╯$/);
	const selectedLine = truecolorLines.find((l) => stripAnsi(l).includes("›●"));
	assert.ok(selectedLine);
	assert.equal(selectedLine.includes("\x1b[48;2;36;31;23m"), true);

	// Empty selectedBg (e.g. indexed/tmux fallback) drops cleanly to \x1b[7m inverse highlight
	activeTheme = makeTheme("", "dark");
	const fallbackLines = picker.render(104);
	const fallbackRow = fallbackLines.find((l) => stripAnsi(l).includes("›●"));
	assert.ok(fallbackRow);
	assert.equal(fallbackRow.includes("\x1b[48;2;36;31;23m"), false);
	assert.equal(fallbackRow.includes("\x1b[7m"), true);

	// Empty surface bg tokens fall back cleanly to hairline ╭─╮ frame
	activeTheme = makeTheme("", "dark", {
		userMessageBg: "",
		customMessageBg: "",
		toolPendingBg: "",
		toolSuccessBg: "",
		toolErrorBg: "",
	});
	const noBgLines = picker.render(104);
	assert.equal(noBgLines[0].includes("\x1b[38;2;88;83;74m╭"), true);
	assert.equal(noBgLines[0].includes("\x1b[48;2;"), false);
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
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Sessions/);
		assert.doesNotMatch(picker.render(130).map(stripAnsi).join("\n"), /New Session · Project Folder/);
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
		assert.match(statuses.at(-1)?.[1] ?? "", /~ \(no project\)/);
		assert.equal((statuses.at(-1)?.[1] ?? "").includes("Alt+S"), false);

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
		const pickCtx = makeCtx({ cwd: home, selectResult: "Pick a project folder" });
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
		assert.doesNotMatch(fullPlain, /\b(current|idle|pane)\b/);
		assert.equal(fullPlain.includes("alt+h focus"), false);
		assert.equal(fullPlain.includes("alt+, hide"), false);
		assert.equal(fullPlain.includes("alt+j"), false);
		assert.equal(fullPlain.includes("alt+l"), false);
		assert.equal(plain34.at(-1)?.includes("─"), false, "expected bottom divider collapsed when idle");

		// Flush-left spaced cards:
		// Row 2 = proj-alpha, Row 3 = item 1 (current, 1-line idle), Row 4 = spacer,
		// Row 5 = item 2 (idle pool, 1-line), Row 6 = spacer,
		// Row 7 = proj-beta, Rows 8-9 = item 3 (split ◫), Row 10 = spacer,
		// Rows 11-12 = item 4 (busy ⠋ working)
		assert.equal(fullPlain.includes("○"), false);
		assert.match(plain34[2], /^proj-alpha\s+│$/);
		assert.equal(lines34[3].includes("\x1b[48;2;"), true);
		assert.equal(lines34[4].includes("\x1b[48;2;"), false);
		assert.match(plain34[3], /^▌1\s+Current Task\s{2,}× │$/);
		assert.match(plain34[4], /^\s+│$/);
		assert.equal(lines34[5].includes("\x1b[48;2;"), false);
		assert.equal(lines34[6].includes("\x1b[48;2;"), false);
		assert.match(plain34[5], /^ 2\s+Background Idle\s{2,}× │$/);
		assert.match(plain34[7], /^proj-beta\s+│$/);
		assert.equal(lines34[8].includes("\x1b[48;2;"), false);
		assert.match(plain34[8], /^ 3\s+Split Visible\s{2,}× │$/);
		assert.match(plain34[9], /◫ │$/);
		assert.match(plain34[10], /^\s+│$/);
		assert.equal(lines34[11].includes("\x1b[48;2;"), false);
		assert.match(plain34[11], /^ 4\s+Running Worker\s{2,}× │$/);
		assert.match(plain34[12], /⠋ working │$/);
		assert.equal(lines34[12].includes("253;206;109"), true);
		assert.equal(lines34[12].includes("255;228;95"), false);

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
		assert.equal(altLines[4].includes("\x1b[48;2;"), false);
		assert.equal(altLines[11].includes("\x1b[48;2;"), true);
		assert.equal(altLines[12].includes("\x1b[48;2;"), true);
		sidebarSwitched.dispose();

		// Focused cursor moves highlight to selected card; spacer row stays unhighlighted; unfocus returns highlight to current session
		sidebar.setFocused(true);
		sidebar.handleInput("j");
		const focusedLines = sidebar.render(34);
		assert.equal(focusedLines[3].includes("\x1b[48;2;"), false);
		assert.equal(focusedLines[4].includes("\x1b[48;2;"), false);
		assert.equal(focusedLines[5].includes("\x1b[48;2;"), true);
		assert.equal(focusedLines[6].includes("\x1b[48;2;"), false);
		sidebar.setFocused(false);
		const unfocusedLines = sidebar.render(34);
		assert.equal(unfocusedLines[3].includes("\x1b[48;2;"), true);
		assert.equal(unfocusedLines[4].includes("\x1b[48;2;"), false);
		assert.equal(unfocusedLines[5].includes("\x1b[48;2;"), false);
		assert.equal(unfocusedLines[6].includes("\x1b[48;2;"), false);

		// Pressing 1-9 while focused jumps straight to that numbered session and unfocuses
		sidebar.setFocused(true);
		sidebar.handleInput("3");
		assert.deepEqual(switched, [fSplit]);
		assert.equal(unfocused, 1);
		sidebar.setFocused(false);

		// Mouse click on blank area, spacer row (y=4), or current row does NOT steal focus
		sidebar.render(25);
		assert.deepEqual(sidebar.handleMouse({ type: "press", button: "left", x: 5, y: 20 }), {
			handled: true,
			render: false,
		});
		assert.deepEqual(sidebar.handleMouse({ type: "press", button: "left", x: 5, y: 4 }), {
			handled: true,
			render: false,
		});
		assert.deepEqual(sidebar.handleMouse({ type: "press", button: "left", x: 5, y: 3 }), {
			handled: true,
			render: true,
		});

		// Mouse click on background row body (y=5 at width 25) unfocuses before switching
		const unfocusBeforeSwitch = unfocused;
		const switchRes = sidebar.handleMouse({ type: "press", button: "left", x: 5, y: 5 });
		assert.deepEqual(switchRes, { handled: true, render: true });
		assert.equal(unfocused, unfocusBeforeSwitch + 1);
		assert.deepEqual(switched, [fSplit, fBg]);

		// Click [x] on idle background row Line 1 (y=5, x=22 at width 25) closes immediately without focus steal
		const closeRes = sidebar.handleMouse({ type: "press", button: "left", x: 22, y: 5 });
		assert.deepEqual(closeRes, { handled: true, render: true });
		await new Promise((r) => setTimeout(r, 10));
		assert.deepEqual(closed, [fBg]);

		// Click [x] on busy row triggers inline confirmation and DOES focus
		const afterClosePlain = sidebar.render(25).map(stripAnsi);
		const busyRowY = afterClosePlain.findIndex((l) => l.includes("Running"));
		assert.ok(busyRowY >= 0);
		const busyCloseRes = sidebar.handleMouse({ type: "press", button: "left", x: 22, y: busyRowY });
		assert.deepEqual(busyCloseRes, { handled: true, focus: true, render: true });
		sidebar.handleInput("n");

		// Keyboard delete on busy item requires confirmation and then runs onDelete
		sidebar.setFocused(true);
		const busyIdx = sidebar.items.findIndex((i) => i.sessionFile === fBusy);
		for (let i = 0; i < busyIdx; i++) sidebar.handleInput("j");
		sidebar.handleInput("d");
		assert.match(sidebar.render(25).map(stripAnsi).join("\n"), /Delete "Running/);
		sidebar.handleInput("y");
		await new Promise((r) => setTimeout(r, 10));
		assert.deepEqual(deleted, [fBusy]);

		const unfocusBeforeEsc = unfocused;
		sidebar.handleInput("\x1b");
		assert.equal(unfocused, unfocusBeforeEsc + 1);

		// Alt+H cancels any active confirmation and unfocuses; Alt+J does not hide, while Alt+, cancels and hides
		sidebar.setFocused(true);
		sidebar.handleInput("d");
		assert.match(sidebar.render(25).map(stripAnsi).join("\n"), /Delete "/);
		sidebar.handleInput("\x1bh");
		assert.equal(unfocused, unfocusBeforeEsc + 2);
		sidebar.setFocused(false);
		assert.doesNotMatch(sidebar.render(25).map(stripAnsi).join("\n"), /Delete "/);
		sidebar.setFocused(true);
		sidebar.handleInput("\x1bj");
		assert.equal(hiddenCalls, 0);
		sidebar.handleInput("d");
		assert.match(sidebar.render(25).map(stripAnsi).join("\n"), /Delete "/);
		sidebar.handleInput("\x1b,");
		assert.equal(hiddenCalls, 1);
		assert.doesNotMatch(sidebar.render(25).map(stripAnsi).join("\n"), /Delete "/);

		sidebar.dispose();

		// Custom hideKey shows in footer hint and hides while focused
		let customHidden = 0;
		const customSidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(143, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dirAlpha,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live: [...live], poolPanes: new Set(poolPanes) }),
			onSwitch: () => {},
			onClose: async () => ({ ok: true }),
			onArchive: async () => ({ ok: true }),
			onDelete: async () => ({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			onHide: () => {
				customHidden += 1;
			},
			focusKey: "alt+e",
			hideKey: "alt+w",
			appDataDirs: [],
			homeDir: root,
			disableTimers: true,
		});
		const customPlain = customSidebar.render(34).map(stripAnsi).join("\n");
		assert.equal(customPlain.includes("alt+e focus"), false);
		assert.equal(customPlain.includes("alt+w hide"), false);
		customSidebar.setFocused(true);
		customSidebar.handleInput("\x1bw");
		assert.equal(customHidden, 1);
		customSidebar.dispose();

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
					newSession: "alt+o",
					closeSession: "alt+r",
					deleteSession: "alt+y",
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
		assert.ok(shortcuts.has("alt+o"));
		assert.ok(shortcuts.has("alt+r"));
		assert.ok(shortcuts.has("alt+y"));
		assert.ok(shortcuts.has("alt+w"));
		assert.ok(shortcuts.has("alt+e"));
		assert.equal(shortcuts.has("alt+s"), false);
		assert.equal(shortcuts.has("alt+n"), false);
		assert.equal(shortcuts.has("alt+x"), false);
		assert.equal(shortcuts.has("alt+d"), false);

		const sidebarNewDirs = [];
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
			onNewInDir: (cwd) => {
				sidebarNewDirs.push(cwd);
			},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			newSessionKey: "alt+o",
			homeDir: root,
		});
		assert.equal(sidebar.hasSpinnerTimer, true);
		sidebar.setPaused(true);
		assert.equal(sidebar.hasSpinnerTimer, false);
		sidebar.setPaused(false);
		assert.equal(sidebar.hasSpinnerTimer, true);
		sidebar.handleInput("\x1bo");
		assert.deepEqual(sidebarNewDirs, [root]);
		sidebar.dispose();
	});
});

test("OpenedSessionsSidebar Alt+N starts a new session in the highlighted folder", () => {
	const root = mkdtempSync(join(tmpdir(), "smux-sidebar-altn-"));
	try {
		const dirAlpha = join(root, "proj-alpha");
		const dirBeta = join(root, "proj-beta");
		mkdirSync(dirAlpha, { recursive: true });
		mkdirSync(dirBeta, { recursive: true });
		const fCur = join(dirAlpha, "cur.jsonl");
		const fOther = join(dirBeta, "other.jsonl");
		for (const [p, d] of [
			[fCur, dirAlpha],
			[fOther, dirBeta],
		]) {
			writeFileSync(
				p,
				`${JSON.stringify({ type: "session", version: 3, id: p, timestamp: "2026-12-12T00:00:00Z", cwd: d })}\n`,
			);
		}
		const newDirs = [];
		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(140, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dirAlpha,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({
				live: [
					{
						paneId: "%1",
						sessionFile: fCur,
						cwd: dirAlpha,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "Current",
					},
					{
						paneId: "%2",
						sessionFile: fOther,
						cwd: dirBeta,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "Other",
					},
				],
				poolPanes: new Set(["%2"]),
			}),
			onSwitch: () => {},
			onClose: async () => ({ ok: true }),
			onArchive: async () => ({ ok: true }),
			onDelete: async () => ({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {},
			onNewInDir: (cwd) => {
				newDirs.push(cwd);
			},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			homeDir: root,
			disableTimers: true,
		});
		sidebar.setFocused(true);
		sidebar.handleInput("j");
		assert.equal(sidebar.selectedItem?.sessionFile, fOther);
		sidebar.handleInput("\x1bn");
		assert.deepEqual(newDirs, [dirBeta]);
		sidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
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

test("willPromptForProjectTrust mirrors Pi trust store and defaultProjectTrust rules", () => {
	const root = mkdtempSync(join(tmpdir(), "smux-trust-pred-"));
	try {
		const agentDir = join(root, "agent");
		const parentDir = join(root, "Projects");
		const childDir = join(parentDir, "gravityzilla");
		const outsideDir = join(root, "other");
		mkdirSync(agentDir, { recursive: true });
		mkdirSync(childDir, { recursive: true });
		mkdirSync(outsideDir, { recursive: true });

		// Missing trust.json -> prompt expected.
		assert.equal(willPromptForProjectTrust(childDir, agentDir), true);

		// defaultProjectTrust always/never bypasses prompt; ask keeps prompting.
		writeFileSync(join(agentDir, "settings.json"), JSON.stringify({ defaultProjectTrust: "always" }));
		assert.equal(willPromptForProjectTrust(childDir, agentDir), false);
		writeFileSync(join(agentDir, "settings.json"), JSON.stringify({ defaultProjectTrust: "never" }));
		assert.equal(willPromptForProjectTrust(childDir, agentDir), false);
		writeFileSync(join(agentDir, "settings.json"), JSON.stringify({ defaultProjectTrust: "ask" }));
		assert.equal(willPromptForProjectTrust(childDir, agentDir), true);

		// Ancestor true covers child; child null walks to ancestor (or true if none).
		writeFileSync(
			join(agentDir, "trust.json"),
			JSON.stringify({ [parentDir]: true, [childDir]: null, [outsideDir]: false }),
		);
		assert.equal(willPromptForProjectTrust(childDir, agentDir), false);
		assert.equal(willPromptForProjectTrust(outsideDir, agentDir), false);

		writeFileSync(join(agentDir, "trust.json"), JSON.stringify({ [childDir]: null }));
		assert.equal(willPromptForProjectTrust(childDir, agentDir), true);

		// Corrupt trust.json safely falls back to true (surface pane).
		writeFileSync(join(agentDir, "trust.json"), "{bad json");
		assert.equal(willPromptForProjectTrust(childDir, agentDir), true);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("project_trust handler signals ready only for interactive undecided folders and always returns undecided", async () => {
	await withHermeticEnv(async ({ root, agentDir }) => {
		const projDir = join(root, "repo");
		mkdirSync(projDir, { recursive: true });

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

		const projectTrust = handlers.get("project_trust");
		assert.ok(projectTrust);

		const readyA = join(root, "ready-a");
		const origReady = process.env.PI_MUX_READY_FILE;
		try {
			// Non-interactive (hasUI: false): does not signal.
			process.env.PI_MUX_READY_FILE = readyA;
			const resNoUi = await projectTrust({ type: "project_trust", cwd: projDir }, { hasUI: false });
			assert.deepEqual(resNoUi, { trusted: "undecided" });
			assert.equal(existsSync(readyA), false);
			assert.equal(process.env.PI_MUX_READY_FILE, readyA);

			// Already trusted: does not signal early.
			writeFileSync(join(agentDir, "trust.json"), JSON.stringify({ [projDir]: true }));
			const resTrusted = await projectTrust({ type: "project_trust", cwd: projDir }, { hasUI: true });
			assert.deepEqual(resTrusted, { trusted: "undecided" });
			assert.equal(existsSync(readyA), false);
			assert.equal(process.env.PI_MUX_READY_FILE, readyA);

			// Interactive undecided folder: signals ready and clears PI_MUX_READY_FILE.
			rmSync(join(agentDir, "trust.json"), { force: true });
			const resUndecided = await projectTrust({ type: "project_trust", cwd: projDir }, { hasUI: true });
			assert.deepEqual(resUndecided, { trusted: "undecided" });
			assert.equal(existsSync(readyA), true);
			assert.equal(process.env.PI_MUX_READY_FILE, undefined);
		} finally {
			if (origReady === undefined) delete process.env.PI_MUX_READY_FILE;
			else process.env.PI_MUX_READY_FILE = origReady;
		}
	});
});

test("spawnInPoolAndSwap swaps on startup prompt, reports early exit, timeout diagnostics, and abort", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-spawn-cases-"));
	const origPath = process.env.PATH;
	try {
		const binDir = join(root, "bin");
		const agentDir = join(root, "agent");
		const logPath = join(root, "tmux.log");
		const modeFile = join(root, "mode");
		mkdirSync(binDir, { recursive: true });
		mkdirSync(agentDir, { recursive: true });

		const fakeTmux = join(binDir, "tmux");
		writeFileSync(
			fakeTmux,
			[
				`#!${process.execPath}`,
				`import { appendFileSync, readFileSync } from "node:fs";`,
				`const args = process.argv.slice(2);`,
				`appendFileSync(${JSON.stringify(logPath)}, JSON.stringify(args) + "\\n");`,
				`const mode = readFileSync(${JSON.stringify(modeFile)}, "utf8").trim();`,
				`const clean = args[0] === "-L" ? args.slice(2) : args;`,
				`const cmd = clean[0];`,
				`if (cmd === "has-session") process.exit(1);`,
				`if (cmd === "new-session" || cmd === "new-window") { process.stdout.write("%81\\n"); process.exit(0); }`,
				`if (cmd === "list-panes") { process.stdout.write(mode === "exit" ? "%1\\n" : "%1\\n%81\\n"); process.exit(0); }`,
				`if (cmd === "capture-pane") {`,
				`  if (mode === "prompt") process.stdout.write("Session cwd does not exist: /missing\\n");`,
				`  if (mode === "timeout") process.stdout.write("────────\\nLoading package...\\nError: boom\\n");`,
				`  process.exit(0);`,
				`}`,
				`process.exit(0);`,
			].join("\n"),
		);
		chmodSync(fakeTmux, 0o755);
		process.env.PATH = `${binDir}:${origPath ?? ""}`;

		// 1. Pre-extension startup prompt swaps cleanly without killing pane.
		writeFileSync(modeFile, "prompt");
		writeFileSync(logPath, "");
		const swappedPane = await spawnInPoolAndSwap({
			sessionFile: join(root, "s1.jsonl"),
			targetCwd: root,
			fallbackCwd: root,
			currentPaneId: "%1",
			commandOverride: ["true"],
			readyTimeoutMs: 500,
			tmuxSocket: "test-sock",
			agentDir,
		});
		assert.equal(swappedPane, "%81");
		const promptCalls = readFileSync(logPath, "utf8")
			.trim()
			.split("\n")
			.map((l) => JSON.parse(l));
		assert.equal(
			promptCalls.some((a) => a.includes("swap-pane") && a.includes("%81") && a.includes("%1")),
			true,
		);
		assert.equal(
			promptCalls.some((a) => a.includes("kill-pane")),
			false,
		);

		// 2. Timeout captures last diagnostic lines before killing pane.
		writeFileSync(modeFile, "timeout");
		writeFileSync(logPath, "");
		await assert.rejects(
			() =>
				spawnInPoolAndSwap({
					sessionFile: join(root, "s2.jsonl"),
					targetCwd: root,
					fallbackCwd: root,
					currentPaneId: "%1",
					commandOverride: ["true"],
					readyTimeoutMs: 120,
					tmuxSocket: "test-sock",
					agentDir,
				}),
			/did not signal ready before timeout\. \(Loading package\.\.\. \| Error: boom\)/,
		);

		// 3. Early pane exit surfaces pane exited early error.
		writeFileSync(modeFile, "exit");
		writeFileSync(logPath, "");
		await assert.rejects(
			() =>
				spawnInPoolAndSwap({
					sessionFile: join(root, "s3.jsonl"),
					targetCwd: root,
					fallbackCwd: root,
					currentPaneId: "%1",
					commandOverride: ["true"],
					readyTimeoutMs: 500,
					tmuxSocket: "test-sock",
					agentDir,
				}),
			/did not signal ready \(pane exited early\)/,
		);

		// 4. AbortSignal kills unswapped pane and cancels wait.
		writeFileSync(modeFile, "wait");
		writeFileSync(logPath, "");
		const ac = new AbortController();
		setTimeout(() => ac.abort(), 60);
		await assert.rejects(
			() =>
				spawnInPoolAndSwap({
					sessionFile: join(root, "s4.jsonl"),
					targetCwd: root,
					fallbackCwd: root,
					currentPaneId: "%1",
					commandOverride: ["true"],
					readyTimeoutMs: 2000,
					tmuxSocket: "test-sock",
					agentDir,
					signal: ac.signal,
				}),
			/cancelled before ready/,
		);
		const abortCalls = readFileSync(logPath, "utf8")
			.trim()
			.split("\n")
			.map((l) => JSON.parse(l));
		assert.equal(
			abortCalls.some((a) => a.includes("kill-pane") && a.includes("%81")),
			true,
		);
		assert.equal(
			abortCalls.some((a) => a.includes("swap-pane")),
			false,
		);

		// 5. Direct waitForReadyOrPromptAsync immediately returns aborted when pre-aborted.
		const preAborted = new AbortController();
		preAborted.abort();
		assert.equal(
			await waitForReadyOrPromptAsync(join(root, "never"), 500, "%81", "test-sock", {
				signal: preAborted.signal,
			}),
			"aborted",
		);
	} finally {
		process.env.PATH = origPath;
		rmSync(root, { recursive: true, force: true });
	}
});

test("session_before_switch deletes failed newly created session file but keeps existing resumed file", async () => {
	await withHermeticEnv(async ({ root }) => {
		const origPath = process.env.PATH;
		const binDir = join(root, "bin");
		const sessionsDir = join(root, "sessions");
		mkdirSync(binDir, { recursive: true });
		mkdirSync(sessionsDir, { recursive: true });

		const fakeTmux = join(binDir, "tmux");
		writeFileSync(
			fakeTmux,
			[
				`#!${process.execPath}`,
				`const args = process.argv.slice(2);`,
				`const clean = args[0] === "-L" ? args.slice(2) : args;`,
				`if (clean[0] === "list-panes") process.exit(0);`,
				`process.exit(1);`,
			].join("\n"),
		);
		chmodSync(fakeTmux, 0o755);

		process.env.PATH = `${binDir}:${origPath ?? ""}`;
		process.env.TMUX = "/tmp/tmux-test/default,1,0";
		process.env.TMUX_PANE = "%1";
		process.env.PI_MUX_TMUX_SOCKET = "smux-rollback-test";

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

		const beforeSwitch = handlers.get("session_before_switch");
		const shutdown = handlers.get("session_shutdown");
		assert.ok(beforeSwitch);
		assert.ok(shutdown);

		const existingFile = join(sessionsDir, "existing.jsonl");
		const resumeTarget = join(sessionsDir, "resume-target.jsonl");
		writeFileSync(existingFile, `${JSON.stringify({ type: "session", version: 3, id: "e1", cwd: root })}\n`);
		writeFileSync(resumeTarget, `${JSON.stringify({ type: "session", version: 3, id: "r1", cwd: root })}\n`);

		const ctx = {
			cwd: root,
			isIdle: () => true,
			hasUI: true,
			sessionManager: {
				getSessionDir: () => sessionsDir,
				getSessionFile: () => existingFile,
				getSessionName: () => undefined,
				getBranch: () => [],
				getHeader: () => null,
			},
		};

		try {
			await assert.rejects(() => beforeSwitch({ type: "session_before_switch", reason: "new" }, ctx));
			assert.deepEqual(readdirSync(sessionsDir).sort(), ["existing.jsonl", "resume-target.jsonl"]);

			await assert.rejects(() =>
				beforeSwitch({ type: "session_before_switch", reason: "resume", targetSessionFile: resumeTarget }, ctx),
			);
			assert.equal(existsSync(resumeTarget), true);
		} finally {
			shutdown({ type: "session_shutdown" }, ctx);
			process.env.PATH = origPath;
		}
	});
});

test("runner.mjs passes PI_MUX_READY_FILE to child and deletes it before fallback SHELL", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-runner-ready-"));
	const origPath = process.env.PATH;
	try {
		const binDir = join(root, "bin");
		mkdirSync(binDir, { recursive: true });

		const fakeTmux = join(binDir, "tmux");
		writeFileSync(
			fakeTmux,
			[
				`#!${process.execPath}`,
				`const args = process.argv.slice(2);`,
				`const clean = args[0] === "-L" ? args.slice(2) : args;`,
				`if (clean[0] === "display-message") { process.stdout.write("main\\n"); process.exit(0); }`,
				`if (clean[0] === "list-panes") { process.exit(0); }`,
				`process.exit(0);`,
			].join("\n"),
		);
		chmodSync(fakeTmux, 0o755);

		const childOut = join(root, "child-ready.txt");
		const childScript = join(root, "child.mjs");
		writeFileSync(
			childScript,
			`import { writeFileSync } from "node:fs"; writeFileSync(${JSON.stringify(childOut)}, process.env.PI_MUX_READY_FILE ?? "UNSET");`,
		);

		const shellOut = join(root, "shell-ready.txt");
		const fakeShell = join(root, "fake-shell.sh");
		writeFileSync(
			fakeShell,
			`#!/bin/sh\nprintf '%s' "\${PI_MUX_READY_FILE-UNSET}" > ${JSON.stringify(shellOut)}\nexit 0\n`,
		);
		chmodSync(fakeShell, 0o755);

		const runnerPath = new URL("../runner.mjs", import.meta.url).pathname;
		const readyMarker = join(root, "ready-marker");
		await execFileAsync(process.execPath, [runnerPath, process.execPath, childScript], {
			env: {
				...process.env,
				PATH: `${binDir}:${origPath ?? ""}`,
				TMUX_PANE: "%5",
				SHELL: fakeShell,
				PI_MUX_READY_FILE: readyMarker,
			},
			timeout: 5000,
		});

		assert.equal(readFileSync(childOut, "utf8"), readyMarker);
		assert.equal(readFileSync(shellOut, "utf8"), "UNSET");
	} finally {
		process.env.PATH = origPath;
		rmSync(root, { recursive: true, force: true });
	}
});

test("sidebar.ts surfaces Enter and n rejections in footer notice instead of swallowing errors", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-sidebar-errs-"));
	try {
		const fCur = join(root, "cur.jsonl");
		const fOther = join(root, "other.jsonl");
		writeFileSync(fCur, `${JSON.stringify({ type: "session", version: 3, id: "c", cwd: root })}\n`);
		writeFileSync(fOther, `${JSON.stringify({ type: "session", version: 3, id: "o", cwd: root })}\n`);

		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(140, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: root,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({
				live: [
					{ paneId: "%1", sessionFile: fCur, cwd: root, pid: process.pid, owner: "%1", busy: false, label: "Cur" },
					{
						paneId: "%2",
						sessionFile: fOther,
						cwd: root,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "Other",
					},
				],
				poolPanes: new Set(["%2"]),
			}),
			onSwitch: async () => {
				throw new Error("boom switch");
			},
			onClose: async () => ({ ok: true }),
			onArchive: async () => ({ ok: true }),
			onDelete: async () => ({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {},
			onNewInDir: async () => {
				throw new Error("boom new");
			},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			homeDir: root,
			disableTimers: true,
		});

		sidebar.setFocused(true);
		sidebar.handleInput("j");
		assert.equal(sidebar.selectedItem?.sessionFile, fOther);

		sidebar.handleInput("\r");
		await new Promise((r) => setTimeout(r, 15));
		assert.match(sidebar.render(40).map(stripAnsi).join("\n"), /Switch failed: boom switch/);

		sidebar.handleInput("n");
		await new Promise((r) => setTimeout(r, 15));
		assert.match(sidebar.render(40).map(stripAnsi).join("\n"), /New session failed: boom new/);

		sidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

async function waitForCondition(predicate, timeoutMs, message) {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		if (predicate()) return;
		await new Promise((r) => setTimeout(r, 25));
	}
	assert.fail(message);
}

test("isEmptyUnnamedSessionFile and pickFallbackLiveSession classify and rank live candidates", () => {
	const root = mkdtempSync(join(tmpdir(), "smux-empty-rank-"));
	try {
		const hdrOnly = join(root, "hdr.jsonl");
		const setupOnly = join(root, "setup.jsonl");
		const withMsg = join(root, "msg.jsonl");
		const named = join(root, "named.jsonl");
		const compacted = join(root, "compact.jsonl");
		const zeroBytes = join(root, "zero.jsonl");
		const corrupt = join(root, "corrupt.jsonl");
		const dirA = join(root, "proj-a");
		const dirB = join(root, "proj-b");
		mkdirSync(dirA, { recursive: true });
		mkdirSync(dirB, { recursive: true });

		const headerLine = JSON.stringify({ type: "session", version: 3, id: "s1", cwd: dirA });
		writeFileSync(hdrOnly, `${headerLine}\n`);
		writeFileSync(
			setupOnly,
			`${[
				headerLine,
				JSON.stringify({ type: "model_change", id: "m1", parentId: null, provider: "antigravity", modelId: "x" }),
				JSON.stringify({ type: "thinking_level_change", id: "t1", parentId: "m1", thinkingLevel: "off" }),
			].join("\n")}\n`,
		);
		writeFileSync(
			withMsg,
			`${[headerLine, JSON.stringify({ type: "message", id: "u1", message: { role: "user", content: "hi" } })].join("\n")}\n`,
		);
		writeFileSync(
			named,
			`${[headerLine, JSON.stringify({ type: "session_info", id: "n1", name: "Keep me" })].join("\n")}\n`,
		);
		writeFileSync(
			compacted,
			`${[headerLine, JSON.stringify({ type: "compaction", id: "c1", summary: "done" })].join("\n")}\n`,
		);
		writeFileSync(zeroBytes, "");
		writeFileSync(corrupt, `${headerLine}\n{broken json\n`);

		assert.equal(isEmptyUnnamedSessionFile(hdrOnly), true);
		assert.equal(isEmptyUnnamedSessionFile(setupOnly), true);
		assert.equal(isEmptyUnnamedSessionFile(withMsg), false);
		assert.equal(isEmptyUnnamedSessionFile(named), false);
		assert.equal(isEmptyUnnamedSessionFile(compacted), false);
		assert.equal(isEmptyUnnamedSessionFile(zeroBytes), false);
		assert.equal(isEmptyUnnamedSessionFile(corrupt), false);
		assert.equal(isEmptyUnnamedSessionFile(join(root, "missing.jsonl")), false);

		assert.equal(pickFallbackLiveSession([], dirA), undefined);

		const tOld = new Date(Date.now() - 20_000);
		const tMid = new Date(Date.now() - 10_000);
		const tNew = new Date(Date.now() - 1_000);
		utimesSync(setupOnly, tNew, tNew);
		utimesSync(withMsg, tOld, tOld);
		utimesSync(named, tMid, tMid);

		// Non-empty older session beats newer empty session; newer non-empty beats older non-empty.
		const pickedBest = pickFallbackLiveSession(
			[
				{ paneId: "%2", sessionFile: setupOnly, cwd: dirA, pid: process.pid, owner: "%2", busy: false },
				{ paneId: "%3", sessionFile: withMsg, cwd: dirA, pid: process.pid, owner: "%3", busy: false },
				{ paneId: "%4", sessionFile: named, cwd: dirB, pid: process.pid, owner: "%4", busy: false },
			],
			dirA,
		);
		assert.equal(pickedBest?.paneId, "%4");

		// Tie on mtime: busy beats idle -> same cwd beats other cwd -> higher paneId wins.
		const tieA = join(root, "tie-a.jsonl");
		const tieB = join(root, "tie-b.jsonl");
		const tieC = join(root, "tie-c.jsonl");
		for (const f of [tieA, tieB, tieC]) {
			writeFileSync(
				f,
				`${[headerLine, JSON.stringify({ type: "message", id: "u1", message: { role: "user", content: "hi" } })].join("\n")}\n`,
			);
			utimesSync(f, tMid, tMid);
		}
		assert.equal(
			pickFallbackLiveSession(
				[
					{ paneId: "%2", sessionFile: tieA, cwd: dirA, pid: process.pid, owner: "%2", busy: false },
					{ paneId: "%10", sessionFile: tieB, cwd: dirB, pid: process.pid, owner: "%10", busy: false },
					{ paneId: "%3", sessionFile: tieC, cwd: dirB, pid: process.pid, owner: "%3", busy: true },
				],
				dirA,
			)?.paneId,
			"%3",
		);
		assert.equal(
			pickFallbackLiveSession(
				[
					{ paneId: "%2", sessionFile: tieB, cwd: dirB, pid: process.pid, owner: "%2", busy: false },
					{ paneId: "%12", sessionFile: tieA, cwd: dirA, pid: process.pid, owner: "%12", busy: false },
					{ paneId: "%3", sessionFile: tieC, cwd: dirA, pid: process.pid, owner: "%3", busy: false },
				],
				dirA,
			)?.paneId,
			"%12",
		);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("runCurrentSessionOp swaps non-empty pool pane, focuses visible pane, or exits without spawning blank session", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-cur-op-"));
	try {
		const binDir = join(root, "bin");
		const home = join(root, "home");
		const agentDir = join(root, "agent");
		const sessionsDir = join(root, "sessions");
		const logPath = join(root, "tmux.log");
		const statePath = join(root, "tmux-state.json");
		mkdirSync(binDir, { recursive: true });
		mkdirSync(home, { recursive: true });
		mkdirSync(join(agentDir, "mux", "heartbeats"), { recursive: true });
		mkdirSync(sessionsDir, { recursive: true });

		const fakeTmux = join(binDir, "tmux");
		writeFileSync(
			fakeTmux,
			[
				`#!${process.execPath}`,
				`import { appendFileSync, readFileSync } from "node:fs";`,
				`const args = process.argv.slice(2);`,
				`appendFileSync(${JSON.stringify(logPath)}, JSON.stringify(args) + "\\n");`,
				`const state = JSON.parse(readFileSync(${JSON.stringify(statePath)}, "utf8"));`,
				`const clean = args[0] === "-L" ? args.slice(2) : args;`,
				`const cmd = clean[0];`,
				`if (cmd === "list-panes") {`,
				`  const isPool = clean.includes("_pi-mux");`,
				`  const panes = isPool ? state.pool : state.all;`,
				`  process.stdout.write(panes.join("\\n") + (panes.length ? "\\n" : ""));`,
				`  process.exit(0);`,
				`}`,
				`if (cmd === "swap-pane" && state.failSwap) { process.exit(1); }`,
				`process.exit(0);`,
			].join("\n"),
		);
		chmodSync(fakeTmux, 0o755);

		const indexUrl = new URL("../index.ts", import.meta.url).href;
		const driverPath = join(root, "driver.mjs");
		writeFileSync(
			driverPath,
			[
				`import sessionMuxExtension from ${JSON.stringify(indexUrl)};`,
				`const mode = process.argv[2];`,
				`const curFile = process.argv[3];`,
				`const cwd = process.argv[4];`,
				`const shortcuts = new Map();`,
				`sessionMuxExtension({`,
				`  on() {},`,
				`  registerCommand() {},`,
				`  registerShortcut(key, opts) { shortcuts.set(key, opts.handler); },`,
				`  sendUserMessage() {},`,
				`  setSessionName() {},`,
				`  events: { on: () => () => {}, emit: () => {} },`,
				`});`,
				`let shutdownCalls = 0;`,
				`const altS = shortcuts.get("alt+s");`,
				`await altS({`,
				`  mode: "tui",`,
				`  cwd,`,
				`  isIdle: () => true,`,
				`  hasUI: true,`,
				`  abort() {},`,
				`  shutdown() { shutdownCalls += 1; },`,
				`  sessionManager: {`,
				`    getSessionDir: () => ${JSON.stringify(sessionsDir)},`,
				`    getSessionFile: () => curFile,`,
				`    getSessionName: () => undefined,`,
				`    getBranch: () => [],`,
				`    getHeader: () => null,`,
				`  },`,
				`  ui: {`,
				`    theme: { appearance: "dark" },`,
				`    notify() {},`,
				`    custom: async () => ({`,
				`      kind: "current-session-op",`,
				`      op: "close",`,
				`      item: { kind: "opened", sessionFile: curFile, paneId: "%5", cwd, title: "cur", firstMessage: "", modifiedMs: 0, isCurrent: true, isBusy: false, inPool: false, heartbeat: { paneId: "%5", sessionFile: curFile, cwd, pid: process.pid, owner: "%5", busy: false } },`,
				`    }),`,
				`  },`,
				`});`,
				`process.stdout.write(JSON.stringify({ shutdownCalls }));`,
				`process.exit(0);`,
			].join("\n"),
		);

		const runDriver = async (curFile) => {
			writeFileSync(logPath, "");
			const { stdout } = await execFileAsync(process.execPath, [driverPath, "close", curFile, root], {
				env: {
					...process.env,
					HOME: home,
					PI_CODING_AGENT_DIR: agentDir,
					PATH: `${binDir}:${process.env.PATH ?? ""}`,
					TMUX: "/tmp/tmux-test/default,1,0",
					TMUX_PANE: "%5",
					PI_MUX_TMUX_SOCKET: "smux-cur-op",
				},
				timeout: 5000,
			});
			const calls = readFileSync(logPath, "utf8")
				.trim()
				.split("\n")
				.filter(Boolean)
				.map((l) => JSON.parse(l));
			return { res: JSON.parse(stdout), calls };
		};

		// Case A: Pool has empty %2 and active labeled %9 -> swaps %9, bumps swap-seq, no new-session/new-window, cleans empty curFile.
		const curEmpty = join(sessionsDir, "cur-empty.jsonl");
		const fEmptyPool = join(sessionsDir, "pool-empty.jsonl");
		const fActivePool = join(sessionsDir, "pool-active.jsonl");
		writeFileSync(curEmpty, `${JSON.stringify({ type: "session", version: 3, id: "ce", cwd: root })}\n`);
		writeFileSync(fEmptyPool, `${JSON.stringify({ type: "session", version: 3, id: "pe", cwd: root })}\n`);
		writeFileSync(
			fActivePool,
			`${[
				JSON.stringify({ type: "session", version: 3, id: "pa", cwd: root }),
				JSON.stringify({ type: "message", id: "m1", message: { role: "user", content: "real chat" } }),
			].join("\n")}\n`,
		);
		const sleeper = spawn(process.execPath, ["-e", "setInterval(() => {}, 1000)"], { stdio: "ignore" });
		try {
			writeFileSync(statePath, JSON.stringify({ all: ["%5", "%2", "%9"], pool: ["%2", "%9"] }));
			writeFileSync(
				join(agentDir, "mux", "heartbeats", "_2.json"),
				JSON.stringify({
					paneId: "%2",
					sessionFile: fEmptyPool,
					cwd: root,
					pid: sleeper.pid,
					owner: "%2",
					busy: false,
				}),
			);
			writeFileSync(
				join(agentDir, "mux", "heartbeats", "_9.json"),
				JSON.stringify({
					paneId: "%9",
					sessionFile: fActivePool,
					cwd: root,
					pid: sleeper.pid,
					owner: "%9",
					busy: false,
					label: "Active",
				}),
			);

			const swapSeqPath = join(agentDir, "mux", "swap-seq");
			rmSync(swapSeqPath, { force: true });

			const outA = await runDriver(curEmpty);
			assert.equal(outA.res.shutdownCalls, 1);
			assert.equal(
				outA.calls.some((a) => a.includes("swap-pane") && a.includes("%9") && a.includes("%5")),
				true,
			);
			assert.equal(
				outA.calls.some((a) => a.includes("new-session") || a.includes("new-window")),
				false,
			);
			assert.equal(existsSync(swapSeqPath), true);
			await waitForCondition(() => !existsSync(curEmpty), 3000, "cleanup-worker did not unlink curEmpty");
			assert.deepEqual(readdirSync(sessionsDir).sort(), ["pool-active.jsonl", "pool-empty.jsonl"]);

			// Case B: Pool empty, another visible live pane %6 -> focuses %6, no swap-pane, no new-session/new-window.
			rmSync(join(agentDir, "mux", "heartbeats", "_2.json"), { force: true });
			rmSync(join(agentDir, "mux", "heartbeats", "_9.json"), { force: true });
			writeFileSync(statePath, JSON.stringify({ all: ["%5", "%6"], pool: [] }));
			writeFileSync(
				join(agentDir, "mux", "heartbeats", "_6.json"),
				JSON.stringify({
					paneId: "%6",
					sessionFile: fActivePool,
					cwd: root,
					pid: sleeper.pid,
					owner: "%6",
					busy: false,
					label: "Visible",
				}),
			);
			rmSync(swapSeqPath, { force: true });
			const curKeep = join(sessionsDir, "cur-keep.jsonl");
			writeFileSync(
				curKeep,
				`${[
					JSON.stringify({ type: "session", version: 3, id: "ck", cwd: root }),
					JSON.stringify({ type: "message", id: "m1", message: { role: "user", content: "keep me" } }),
				].join("\n")}\n`,
			);
			const outB = await runDriver(curKeep);
			assert.equal(outB.res.shutdownCalls, 1);
			assert.equal(
				outB.calls.some((a) => a.includes("select-window") && a.includes("%6")),
				true,
			);
			assert.equal(
				outB.calls.some((a) => a.includes("select-pane") && a.includes("%6")),
				true,
			);
			assert.equal(
				outB.calls.some((a) => a.includes("swap-pane") || a.includes("new-session") || a.includes("new-window")),
				false,
			);
			assert.equal(existsSync(swapSeqPath), true);
			await new Promise((r) => setTimeout(r, 120));
			assert.equal(existsSync(curKeep), true);

			// Case C: No other live sessions -> shuts down cleanly without spawning blank session or creating files.
			rmSync(join(agentDir, "mux", "heartbeats", "_6.json"), { force: true });
			writeFileSync(statePath, JSON.stringify({ all: ["%5"], pool: [] }));
			const beforeFiles = readdirSync(sessionsDir).sort();
			const outC = await runDriver(curKeep);
			assert.equal(outC.res.shutdownCalls, 1);
			assert.equal(
				outC.calls.some((a) => a.includes("swap-pane") || a.includes("new-session") || a.includes("new-window")),
				false,
			);
			assert.deepEqual(readdirSync(sessionsDir).sort(), beforeFiles);

			// Case D: Stale pool pane %2 fails swap-pane -> falls back to visible live pane %6.
			writeFileSync(statePath, JSON.stringify({ all: ["%5", "%2", "%6"], pool: ["%2"], failSwap: true }));
			writeFileSync(
				join(agentDir, "mux", "heartbeats", "_2.json"),
				JSON.stringify({
					paneId: "%2",
					sessionFile: fEmptyPool,
					cwd: root,
					pid: sleeper.pid,
					owner: "%2",
					busy: false,
				}),
			);
			writeFileSync(
				join(agentDir, "mux", "heartbeats", "_6.json"),
				JSON.stringify({
					paneId: "%6",
					sessionFile: fActivePool,
					cwd: root,
					pid: sleeper.pid,
					owner: "%6",
					busy: false,
					label: "VisibleFallback",
				}),
			);
			const outD = await runDriver(curKeep);
			assert.equal(outD.res.shutdownCalls, 1);
			assert.equal(
				outD.calls.some((a) => a.includes("select-window") && a.includes("%6")),
				true,
			);
			assert.equal(
				outD.calls.some((a) => a.includes("select-pane") && a.includes("%6")),
				true,
			);
		} finally {
			if (sleeper.pid) {
				try {
					process.kill(sleeper.pid, "SIGKILL");
				} catch {}
			}
		}
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("runner.mjs swaps best non-empty pool pane, exits cleanly with sibling pane, and isolates env on sole-pane shell", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-runner-exit-"));
	const origPath = process.env.PATH;
	let sleeper = null;
	try {
		const binDir = join(root, "bin");
		const agentDir = join(root, "agent");
		const logPath = join(root, "tmux.log");
		const statePath = join(root, "tmux-state.json");
		const shellMarker = join(root, "shell-ran.json");
		const childMarker = join(root, "child-env.json");
		mkdirSync(binDir, { recursive: true });
		mkdirSync(join(agentDir, "mux", "heartbeats"), { recursive: true });

		const fakeTmux = join(binDir, "tmux");
		writeFileSync(
			fakeTmux,
			[
				`#!${process.execPath}`,
				`import { appendFileSync, readFileSync } from "node:fs";`,
				`const args = process.argv.slice(2);`,
				`appendFileSync(${JSON.stringify(logPath)}, JSON.stringify(args) + "\\n");`,
				`const state = JSON.parse(readFileSync(${JSON.stringify(statePath)}, "utf8"));`,
				`const clean = args[0] === "-L" ? args.slice(2) : args;`,
				`const cmd = clean[0];`,
				`if (cmd === "display-message") { process.stdout.write("main\\n"); process.exit(0); }`,
				`if (cmd === "list-panes") {`,
				`  const panes = clean.includes("_pi-mux") ? state.pool : clean.includes("-a") ? state.all : state.session;`,
				`  process.stdout.write(panes.join("\\n") + (panes.length ? "\\n" : ""));`,
				`  process.exit(0);`,
				`}`,
				`if (cmd === "swap-pane" && state.failSwap) { process.exit(1); }`,
				`process.exit(0);`,
			].join("\n"),
		);
		chmodSync(fakeTmux, 0o755);

		const childScript = join(root, "child.mjs");
		writeFileSync(
			childScript,
			`import { writeFileSync } from "node:fs"; writeFileSync(${JSON.stringify(childMarker)}, JSON.stringify({ runner: process.env.PI_MUX_RUNNER ?? null, agentDir: process.env.PI_MUX_AGENT_DIR ?? null, ready: process.env.PI_MUX_READY_FILE ?? null }));`,
		);

		const fakeShell = join(root, "fake-shell.mjs");
		writeFileSync(
			fakeShell,
			[
				`#!${process.execPath}`,
				`import { writeFileSync } from "node:fs";`,
				`writeFileSync(${JSON.stringify(shellMarker)}, JSON.stringify({ runner: process.env.PI_MUX_RUNNER ?? null, agentDir: process.env.PI_MUX_AGENT_DIR ?? null, ready: process.env.PI_MUX_READY_FILE ?? null }));`,
			].join("\n"),
		);
		chmodSync(fakeShell, 0o755);

		const runnerPath = new URL("../runner.mjs", import.meta.url).pathname;
		sleeper = spawn(process.execPath, ["-e", "setInterval(() => {}, 1000)"], { stdio: "ignore" });
		const fEmpty = join(root, "empty.jsonl");
		const fGood = join(root, "good.jsonl");
		writeFileSync(fEmpty, `${JSON.stringify({ type: "session", version: 3, id: "e1", cwd: root })}\n`);
		writeFileSync(
			fGood,
			`${[
				JSON.stringify({ type: "session", version: 3, id: "g1", cwd: root }),
				JSON.stringify({ type: "message", id: "m1", message: { role: "user", content: "work" } }),
			].join("\n")}\n`,
		);

		// 1. Pool has empty %2 and labeled %9 -> swaps %9 (not %2), writes swap-seq, skips fallback shell.
		writeFileSync(statePath, JSON.stringify({ pool: ["%2", "%9"], all: ["%5", "%2", "%9"], session: ["%5"] }));
		writeFileSync(
			join(agentDir, "mux", "heartbeats", "_2.json"),
			JSON.stringify({ paneId: "%2", sessionFile: fEmpty, cwd: root, pid: sleeper.pid, owner: "%2", busy: false }),
		);
		writeFileSync(
			join(agentDir, "mux", "heartbeats", "_9.json"),
			JSON.stringify({
				paneId: "%9",
				sessionFile: fGood,
				cwd: root,
				pid: sleeper.pid,
				owner: "%9",
				busy: false,
				label: "Good",
			}),
		);
		writeFileSync(logPath, "");
		rmSync(shellMarker, { force: true });
		const swapSeqPath = join(agentDir, "mux", "swap-seq");
		rmSync(swapSeqPath, { force: true });

		await execFileAsync(process.execPath, [runnerPath, process.execPath, childScript], {
			env: {
				...process.env,
				PATH: `${binDir}:${origPath ?? ""}`,
				TMUX_PANE: "%5",
				SHELL: fakeShell,
				PI_MUX_AGENT_DIR: agentDir,
				PI_MUX_READY_FILE: join(root, "ready-file"),
			},
			timeout: 5000,
		});
		const calls1 = readFileSync(logPath, "utf8")
			.trim()
			.split("\n")
			.map((l) => JSON.parse(l));
		assert.equal(
			calls1.some((a) => a.includes("swap-pane") && a.includes("%9") && a.includes("%5")),
			true,
		);
		assert.equal(existsSync(swapSeqPath), true);
		assert.equal(existsSync(shellMarker), false);
		assert.deepEqual(JSON.parse(readFileSync(childMarker, "utf8")), {
			runner: "1",
			agentDir: null,
			ready: join(root, "ready-file"),
		});

		// 2. Pool empty + another pane %7 exists in currentSession -> exits cleanly WITHOUT fallback shell.
		rmSync(join(agentDir, "mux", "heartbeats", "_2.json"), { force: true });
		rmSync(join(agentDir, "mux", "heartbeats", "_9.json"), { force: true });
		writeFileSync(statePath, JSON.stringify({ pool: [], all: ["%5", "%7"], session: ["%5", "%7"] }));
		writeFileSync(logPath, "");
		rmSync(shellMarker, { force: true });
		await execFileAsync(process.execPath, [runnerPath, process.execPath, childScript], {
			env: {
				...process.env,
				PATH: `${binDir}:${origPath ?? ""}`,
				TMUX_PANE: "%5",
				SHELL: fakeShell,
				PI_MUX_AGENT_DIR: agentDir,
			},
			timeout: 5000,
		});
		assert.equal(existsSync(shellMarker), false);

		// 3. Pool empty + sole pane in currentSession -> launches fallback shell with clean env (even if PI_MUX_RUNNER leaked in parent).
		writeFileSync(statePath, JSON.stringify({ pool: [], all: ["%5"], session: ["%5"] }));
		writeFileSync(logPath, "");
		rmSync(shellMarker, { force: true });
		await execFileAsync(process.execPath, [runnerPath, process.execPath, childScript], {
			env: {
				...process.env,
				PATH: `${binDir}:${origPath ?? ""}`,
				TMUX_PANE: "%5",
				SHELL: fakeShell,
				PI_MUX_AGENT_DIR: agentDir,
				PI_MUX_RUNNER: "1",
				PI_MUX_READY_FILE: join(root, "ready-file-2"),
			},
			timeout: 5000,
		});
		assert.equal(existsSync(shellMarker), true);
		assert.deepEqual(JSON.parse(readFileSync(shellMarker, "utf8")), {
			runner: null,
			agentDir: null,
			ready: null,
		});

		// 4. swap-pane race failure does NOT switch-client into _pi-mux pool pane.
		writeFileSync(statePath, JSON.stringify({ pool: ["%2"], all: ["%5", "%2"], session: ["%5"], failSwap: true }));
		writeFileSync(
			join(agentDir, "mux", "heartbeats", "_2.json"),
			JSON.stringify({
				paneId: "%2",
				sessionFile: fGood,
				cwd: root,
				pid: sleeper.pid,
				owner: "%2",
				busy: false,
				label: "Pool",
			}),
		);
		writeFileSync(logPath, "");
		rmSync(shellMarker, { force: true });
		await execFileAsync(process.execPath, [runnerPath, process.execPath, childScript], {
			env: {
				...process.env,
				PATH: `${binDir}:${origPath ?? ""}`,
				TMUX_PANE: "%5",
				SHELL: fakeShell,
				PI_MUX_AGENT_DIR: agentDir,
			},
			timeout: 5000,
		});
		const calls4 = readFileSync(logPath, "utf8")
			.trim()
			.split("\n")
			.map((l) => JSON.parse(l));
		assert.equal(
			calls4.some((a) => a.includes("switch-client")),
			false,
		);
		assert.equal(existsSync(shellMarker), true);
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

test("direct-shell session_shutdown swaps pool pane only on quit (never reload or PI_MUX_RUNNER=1) and cleans empty unnamed file", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-shutdown-quit-"));
	let sleeper = null;
	try {
		const binDir = join(root, "bin");
		const home = join(root, "home");
		const agentDir = join(root, "agent");
		const logPath = join(root, "tmux.log");
		mkdirSync(binDir, { recursive: true });
		mkdirSync(home, { recursive: true });
		mkdirSync(join(agentDir, "mux", "heartbeats"), { recursive: true });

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
				`if (cmd === "display-message") { process.stdout.write("main\\n"); process.exit(0); }`,
				`if (cmd === "list-panes") {`,
				`  const panes = clean.includes("_pi-mux") ? ["%2"] : ["%5", "%2"];`,
				`  process.stdout.write(panes.join("\\n") + "\\n");`,
				`  process.exit(0);`,
				`}`,
				`process.exit(0);`,
			].join("\n"),
		);
		chmodSync(fakeTmux, 0o755);

		sleeper = spawn(process.execPath, ["-e", "setInterval(() => {}, 1000)"], { stdio: "ignore" });
		const fPool = join(root, "pool.jsonl");
		writeFileSync(
			fPool,
			`${[
				JSON.stringify({ type: "session", version: 3, id: "p1", cwd: root }),
				JSON.stringify({ type: "message", id: "m1", message: { role: "user", content: "pool chat" } }),
			].join("\n")}\n`,
		);
		writeFileSync(
			join(agentDir, "mux", "heartbeats", "_2.json"),
			JSON.stringify({
				paneId: "%2",
				sessionFile: fPool,
				cwd: root,
				pid: sleeper.pid,
				owner: "%2",
				busy: false,
				label: "Pool",
			}),
		);

		const indexUrl = new URL("../index.ts", import.meta.url).href;
		const driverPath = join(root, "shutdown-driver.mjs");
		writeFileSync(
			driverPath,
			[
				`import sessionMuxExtension from ${JSON.stringify(indexUrl)};`,
				`const reason = process.argv[2];`,
				`const sessionFile = process.argv[3];`,
				`const handlers = new Map();`,
				`sessionMuxExtension({`,
				`  on(name, fn) { handlers.set(name, fn); },`,
				`  registerCommand() {},`,
				`  registerShortcut() {},`,
				`  sendUserMessage() {},`,
				`  setSessionName() {},`,
				`  events: { on: () => () => {}, emit: () => {} },`,
				`});`,
				`const shutdown = handlers.get("session_shutdown");`,
				`await shutdown({ type: "session_shutdown", reason }, { cwd: ${JSON.stringify(root)}, sessionManager: { getSessionFile: () => sessionFile } });`,
				`process.exit(0);`,
			].join("\n"),
		);

		const runShutdown = async (reason, sessionFile, extraEnv = {}) => {
			writeFileSync(logPath, "");
			await execFileAsync(process.execPath, [driverPath, reason, sessionFile], {
				env: {
					...process.env,
					HOME: home,
					PI_CODING_AGENT_DIR: agentDir,
					PATH: `${binDir}:${process.env.PATH ?? ""}`,
					TMUX: "/tmp/tmux-test/default,1,0",
					TMUX_PANE: "%5",
					PI_MUX_TMUX_SOCKET: "smux-shutdown-quit",
					...extraEnv,
				},
				timeout: 5000,
			});
			return readFileSync(logPath, "utf8")
				.trim()
				.split("\n")
				.filter(Boolean)
				.map((l) => JSON.parse(l));
		};

		// 1. reload never swaps and never deletes empty file.
		const emptyReload = join(root, "empty-reload.jsonl");
		writeFileSync(emptyReload, `${JSON.stringify({ type: "session", version: 3, id: "er", cwd: root })}\n`);
		const callsReload = await runShutdown("reload", emptyReload);
		assert.equal(callsReload.length, 0);
		assert.equal(existsSync(emptyReload), true);

		// 2. quit WITH PI_MUX_RUNNER=1 cleans empty file, leaves swap to runner.mjs.
		const emptyRunner = join(root, "empty-runner.jsonl");
		writeFileSync(emptyRunner, `${JSON.stringify({ type: "session", version: 3, id: "eu", cwd: root })}\n`);
		const callsRunner = await runShutdown("quit", emptyRunner, { PI_MUX_RUNNER: "1" });
		assert.equal(
			callsRunner.some((a) => a.includes("swap-pane")),
			false,
		);
		assert.equal(existsSync(emptyRunner), false);

		// 3. quit WITHOUT PI_MUX_RUNNER=1 swaps pool pane %2 into %5, writes swap-seq, unlinks empty file, and preserves non-empty file.
		const emptyDirect = join(root, "empty-direct.jsonl");
		writeFileSync(emptyDirect, `${JSON.stringify({ type: "session", version: 3, id: "ed", cwd: root })}\n`);
		const swapSeqPath = join(agentDir, "mux", "swap-seq");
		rmSync(swapSeqPath, { force: true });
		const callsDirect = await runShutdown("quit", emptyDirect, { PI_MUX_RUNNER: "" });
		assert.equal(
			callsDirect.some((a) => a.includes("swap-pane") && a.includes("%2") && a.includes("%5")),
			true,
		);
		assert.equal(existsSync(swapSeqPath), true);
		assert.equal(existsSync(emptyDirect), false);

		const nonEmptyDirect = join(root, "keep-direct.jsonl");
		writeFileSync(
			nonEmptyDirect,
			`${[
				JSON.stringify({ type: "session", version: 3, id: "kd", cwd: root }),
				JSON.stringify({ type: "message", id: "m1", message: { role: "user", content: "keep" } }),
			].join("\n")}\n`,
		);
		await runShutdown("quit", nonEmptyDirect, { PI_MUX_RUNNER: "" });
		assert.equal(existsSync(nonEmptyDirect), true);

		// 4. Archived empty unnamed file is preserved on SIGTERM/quit shutdown.
		const archivedEmpty = join(root, "archived-empty.jsonl");
		writeFileSync(archivedEmpty, `${JSON.stringify({ type: "session", version: 3, id: "ae", cwd: root })}\n`);
		writeArchivedSessions(agentDir, [archivedEmpty]);
		await runShutdown("quit", archivedEmpty, { PI_MUX_RUNNER: "1" });
		assert.equal(existsSync(archivedEmpty), true);
	} finally {
		if (sleeper?.pid) {
			try {
				process.kill(sleeper.pid, "SIGKILL");
			} catch {}
		}
		rmSync(root, { recursive: true, force: true });
	}
});

test("lazy tmux session creation skips pre-writing .jsonl and cleanup-worker removes only empty unnamed files on close", async () => {
	await withHermeticEnv(async ({ root, agentDir }) => {
		const origPath = process.env.PATH;
		const binDir = join(root, "bin");
		const sessionsDir = join(root, "custom-sessions");
		const logPath = join(root, "tmux.log");
		mkdirSync(binDir, { recursive: true });
		mkdirSync(sessionsDir, { recursive: true });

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
				`if (cmd === "new-session" || cmd === "new-window") { process.stdout.write("%88\\n"); process.exit(0); }`,
				`if (cmd === "list-panes") { process.stdout.write("%1\\n%88\\n"); process.exit(0); }`,
				`if (cmd === "capture-pane") { process.stdout.write("Press any key to continue\\n"); process.exit(0); }`,
				`process.exit(0);`,
			].join("\n"),
		);
		chmodSync(fakeTmux, 0o755);

		process.env.PATH = `${binDir}:${origPath ?? ""}`;
		process.env.TMUX = "/tmp/tmux-test/default,1,0";
		process.env.TMUX_PANE = "%1";
		process.env.PI_MUX_TMUX_SOCKET = "smux-lazy-test";

		const handlers = new Map();
		const shortcuts = new Map();
		sessionMuxExtension({
			on(name, fn) {
				handlers.set(name, fn);
			},
			registerCommand() {},
			registerShortcut(key, opts) {
				shortcuts.set(key, opts.handler);
			},
			sendUserMessage() {},
			setSessionName() {},
			events: { on: () => () => {}, emit: () => {} },
		});

		const beforeSwitch = handlers.get("session_before_switch");
		const shutdown = handlers.get("session_shutdown");
		const altS = shortcuts.get("alt+s");
		assert.ok(beforeSwitch);
		assert.ok(shutdown);
		assert.ok(altS);

		const ctx = {
			mode: "tui",
			cwd: root,
			isIdle: () => true,
			hasUI: true,
			sessionManager: {
				getSessionDir: () => sessionsDir,
				getSessionFile: () => undefined,
				getSessionName: () => undefined,
				getBranch: () => [],
				getHeader: () => null,
			},
			ui: {
				theme: { appearance: "dark" },
				notify() {},
				custom: async () => ({ kind: "new-in-dir", cwd: root }),
			},
		};

		try {
			// 1. session_before_switch("new") creates zero .jsonl files and passes --session-dir without --session.
			writeFileSync(logPath, "");
			const swRes = await beforeSwitch({ type: "session_before_switch", reason: "new" }, ctx);
			assert.deepEqual(swRes, { cancel: true });
			assert.deepEqual(readdirSync(sessionsDir), []);
			const swCalls = readFileSync(logPath, "utf8")
				.trim()
				.split("\n")
				.map((l) => JSON.parse(l));
			const spawnCall1 = swCalls.find((a) => a.includes("new-session") || a.includes("new-window"));
			assert.ok(spawnCall1);
			assert.equal(spawnCall1.includes("--session"), false);
			assert.equal(spawnCall1.includes("--session-dir"), true);

			// 2. createNewSessionInDir in default dir passes neither --session nor --session-dir.
			const subDir = join(root, "sub-proj");
			mkdirSync(subDir, { recursive: true });
			writeFileSync(logPath, "");
			await altS({
				...ctx,
				ui: {
					theme: { appearance: "dark" },
					notify() {},
					custom: async () => ({ kind: "new-in-dir", cwd: subDir }),
				},
			});
			const swCalls2 = readFileSync(logPath, "utf8")
				.trim()
				.split("\n")
				.map((l) => JSON.parse(l));
			const spawnCall2 = swCalls2.find((a) => a.includes("new-session") || a.includes("new-window"));
			assert.ok(spawnCall2);
			assert.equal(spawnCall2.includes("--session"), false);
			assert.equal(spawnCall2.includes("--session-dir"), false);
			assert.equal(existsSync(join(agentDir, "sessions")), false);

			// 3. cleanup-worker op: "close" unlinks empty unnamed file, preserves message/named files.
			const workerPath = new URL("../cleanup-worker.mjs", import.meta.url).pathname;
			const emptyClose = join(sessionsDir, "close-empty.jsonl");
			const msgClose = join(sessionsDir, "close-msg.jsonl");
			const namedClose = join(sessionsDir, "close-named.jsonl");
			const hdr = JSON.stringify({ type: "session", version: 3, id: "c1", cwd: root });
			writeFileSync(emptyClose, `${hdr}\n`);
			writeFileSync(
				msgClose,
				`${[hdr, JSON.stringify({ type: "message", id: "m1", message: { role: "user", content: "hi" } })].join("\n")}\n`,
			);
			writeFileSync(
				namedClose,
				`${[hdr, JSON.stringify({ type: "session_info", id: "n1", name: "Keep" })].join("\n")}\n`,
			);

			for (const file of [emptyClose, msgClose, namedClose]) {
				await execFileAsync(
					process.execPath,
					[
						workerPath,
						JSON.stringify({
							oldPid: 999999,
							op: "close",
							sessionFile: file,
							skipIdentityCheck: true,
						}),
					],
					{ timeout: 5000 },
				);
			}
			assert.equal(existsSync(emptyClose), false);
			assert.equal(existsSync(msgClose), true);
			assert.equal(existsSync(namedClose), true);
		} finally {
			shutdown({ type: "session_shutdown", reason: "reload" }, ctx);
			process.env.PATH = origPath;
		}
	});
});

test("SessionMuxPicker supports g/G, Vim v visual selection across headers, bulk archive/close/delete, shared-CID tracking, and live refresh stability", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-visual-"));
	try {
		const dirA = join(root, "alpha");
		const dirB = join(root, "beta");
		mkdirSync(dirA, { recursive: true });
		mkdirSync(dirB, { recursive: true });

		const fCur = join(dirA, "cur.jsonl");
		const fIdle = join(dirA, "idle.jsonl");
		const fClosed1 = join(dirA, "closed1.jsonl");
		const fClosed2 = join(dirB, "closed2.jsonl");
		const fClosed3 = join(dirB, "closed3.jsonl");
		const fExtra = join(dirB, "extra.jsonl");
		const now = Date.now();

		for (const [f, cwd] of [
			[fCur, dirA],
			[fIdle, dirA],
			[fClosed1, dirA],
			[fClosed2, dirB],
			[fClosed3, dirB],
			[fExtra, dirB],
		]) {
			writeFileSync(
				f,
				`${JSON.stringify({ type: "session", version: 3, id: f, timestamp: new Date(now).toISOString(), cwd })}\n`,
			);
		}

		let liveList = [
			{ paneId: "%1", sessionFile: fCur, cwd: dirA, pid: process.pid, owner: "%1", busy: false, label: "Current" },
			{ paneId: "%2", sessionFile: fIdle, cwd: dirA, pid: process.pid, owner: "%1", busy: false, label: "Idle Bg" },
		];
		const savedSessions = [
			{
				path: fClosed1,
				id: "c1",
				cwd: dirA,
				name: "Closed One",
				firstMessage: "one",
				messageCount: 1,
				created: new Date(now - 10_000),
				modified: new Date(now - 10_000),
			},
			{
				path: fClosed2,
				id: "c2",
				cwd: dirB,
				name: "Closed Two",
				firstMessage: "two",
				messageCount: 1,
				created: new Date(now - 20_000),
				modified: new Date(now - 20_000),
			},
			{
				path: fClosed3,
				id: "c3",
				cwd: dirB,
				name: "Closed Three",
				firstMessage: "three",
				messageCount: 1,
				created: new Date(now - 30_000),
				modified: new Date(now - 30_000),
			},
		];

		const archiveWrites = [];
		const closedCalls = [];
		const deletedCalls = [];
		const actions = [];

		const picker = new SessionMuxPicker({
			tui: makeFakeTui(130, 34),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dirA,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live: liveList, poolPanes: new Set(["%2"]) }),
			loadSavedSessions: async () => savedSessions,
			onRename: () => {},
			onArchiveChange: (set) => {
				archiveWrites.push([...set].sort());
			},
			onCloseSession: async (item) => {
				closedCalls.push(item.sessionFile);
				liveList = liveList.filter((hb) => hb.sessionFile !== item.sessionFile);
				return { ok: true };
			},
			onDeleteSession: async (item, otherFiles) => {
				deletedCalls.push({ file: item.sessionFile, otherFiles: [...otherFiles] });
				return { ok: true, method: "unlink", agyStatus: "skipped-no-cid" };
			},
			onDone: (a) => actions.push(a),
			appDataDirs: [],
			homeDir: root,
			disableTimers: true,
		});
		await picker.refreshProgressForTesting();

		// g / G navigation in sessions list and o folder picker
		picker.handleInput("G");
		assert.equal(picker.selectedItem?.sessionFile, fClosed3);
		picker.handleInput("g");
		assert.equal(picker.selectedItem?.sessionFile, fCur);
		picker.handleInput("o");
		picker.handleInput("G");
		picker.handleInput("g");
		picker.handleInput("\x1b");
		assert.equal(picker.selectedItem?.sessionFile, fCur);

		// Visual 'v' range across folder headers: select Closed One (alpha) through Closed Two (beta)
		picker.handleInput("j");
		picker.handleInput("j");
		assert.equal(picker.selectedItem?.sessionFile, fClosed1);
		picker.handleInput("v");
		assert.equal(picker.visualActive, true);
		picker.handleInput("j");
		assert.equal(picker.selectedItem?.sessionFile, fClosed2);

		const visLines = picker.render(130);
		for (const line of visLines) assert.equal(visibleWidth(line), 130);
		const visPlain = visLines.map(stripAnsi).join("\n");
		assert.match(visPlain, /-- VISUAL \(2\) --/);
		assert.match(visPlain, /Visual Selection \(2\)/);
		assert.match(visPlain, /▌\s+Closed One/);
		assert.match(visPlain, /›\s+Closed Two/);

		// Esc exits visual mode without closing picker or archived mode
		picker.handleInput("\x1b");
		assert.equal(picker.visualActive, false);
		assert.equal(actions.length, 0);

		// Bulk archive closed range (c1..c2) -> persists archive ONCE
		picker.handleInput("k");
		assert.equal(picker.selectedItem?.sessionFile, fClosed1);
		picker.handleInput("v");
		picker.handleInput("j");
		picker.handleInput("a");
		assert.equal(picker.visualActive, false);
		assert.equal(archiveWrites.length, 1);
		assert.deepEqual(archiveWrites[0], [fClosed1, fClosed2].sort());
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Archived 2 sessions/);

		// Switch to Archived view, select all with Ctrl+a, bulk unarchive in one write
		picker.handleInput("A");
		assert.equal(picker.showArchived, true);
		picker.handleInput("\x01"); // Ctrl+a
		assert.equal(picker.visualActive, true);
		picker.handleInput("a");
		assert.equal(picker.visualActive, false);
		assert.equal(archiveWrites.length, 2);
		assert.deepEqual(archiveWrites[1], []);
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Unarchived 2 sessions/);
		picker.handleInput("A");

		// Live refresh stability: anchor on fClosed1, inject live session above it, confirm target stays anchored
		picker.handleInput("g");
		picker.handleInput("j");
		picker.handleInput("j");
		assert.equal(picker.selectedItem?.sessionFile, fClosed1);
		picker.handleInput("v");
		liveList = [
			...liveList,
			{
				paneId: "%9",
				sessionFile: fExtra,
				cwd: dirB,
				pid: process.pid,
				owner: "%1",
				busy: false,
				label: "New Live",
			},
		];
		await picker.refreshProgressForTesting();
		assert.equal(picker.visualActive, true);
		// Visual selection only spans fClosed1 (anchor stayed on fClosed1, didn't shift to fIdle)
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /-- VISUAL \(1\) --/);
		picker.handleInput("\x1b");
		// Remove injected extra session
		liveList = liveList.filter((hb) => hb.sessionFile !== fExtra);
		await picker.refreshProgressForTesting();

		// Bulk close: select fCur..fClosed1 (2 opened, 1 closed) -> skips closed, closes fIdle then emits current-session-op last
		picker.handleInput("g");
		picker.handleInput("v");
		picker.handleInput("j");
		picker.handleInput("j");
		picker.handleInput("x");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Close 2 sessions \(includes current\)\?/);
		picker.handleInput("y");
		await new Promise((r) => setTimeout(r, 20));
		assert.deepEqual(closedCalls, [fIdle]);
		assert.equal(actions.length, 1);
		assert.equal(actions[0].kind, "current-session-op");
		assert.equal(actions[0].op, "close");
		assert.equal(actions[0].item.sessionFile, fCur);

		// Bulk delete on closed sessions: sequentially removes deleted paths from otherFiles for shared-CID cleanup
		picker.handleInput("g");
		picker.handleInput("j");
		assert.equal(picker.selectedItem?.sessionFile, fClosed1);
		picker.handleInput("v");
		picker.handleInput("j");
		picker.handleInput("d");
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Delete 2 sessions\?/);
		picker.handleInput("y");
		await new Promise((r) => setTimeout(r, 20));
		assert.equal(deletedCalls.length, 2);
		assert.equal(deletedCalls[0].file, fClosed1);
		assert.equal(deletedCalls[1].file, fClosed2);
		assert.equal(deletedCalls[1].otherFiles.includes(fClosed1), false);

		picker.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("OpenedSessionsSidebar supports Vim v visual selection, Ctrl+a, g/G, PageUp/Down, and bulk ops running current last", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-sb-visual-"));
	try {
		const dir = join(root, "proj");
		mkdirSync(dir, { recursive: true });
		const fCur = join(dir, "cur.jsonl");
		const fBg1 = join(dir, "bg1.jsonl");
		const fBg2 = join(dir, "bg2.jsonl");
		for (const f of [fCur, fBg1, fBg2]) {
			writeFileSync(
				f,
				`${JSON.stringify({ type: "session", version: 3, id: f, timestamp: "2026-12-12T00:00:00Z", cwd: dir })}\n`,
			);
		}

		let live = [
			{ paneId: "%1", sessionFile: fCur, cwd: dir, pid: process.pid, owner: "%1", busy: false, label: "Cur" },
			{ paneId: "%2", sessionFile: fBg1, cwd: dir, pid: process.pid, owner: "%1", busy: false, label: "Bg1" },
			{ paneId: "%3", sessionFile: fBg2, cwd: dir, pid: process.pid, owner: "%1", busy: false, label: "Bg2" },
		];
		const opsLog = [];
		let unfocused = 0;

		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(140, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dir,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live, poolPanes: new Set(["%2", "%3"]) }),
			onSwitch: () => {},
			onClose: async (item) => {
				opsLog.push(`close:${item.sessionFile}`);
				live = live.filter((hb) => hb.sessionFile !== item.sessionFile);
				return { ok: true };
			},
			onArchive: async (item) => {
				opsLog.push(`archive:${item.sessionFile}`);
				live = live.filter((hb) => hb.sessionFile !== item.sessionFile);
				return { ok: true };
			},
			onDelete: async (item) => {
				opsLog.push(`delete:${item.sessionFile}`);
				live = live.filter((hb) => hb.sessionFile !== item.sessionFile);
				return { ok: true, method: "unlink", agyStatus: "skipped-no-cid" };
			},
			onCurrentOp: (op, item) => {
				opsLog.push(`current:${op}:${item.sessionFile}`);
			},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {
				unfocused += 1;
			},
			appDataDirs: [],
			homeDir: root,
			disableTimers: true,
		});

		sidebar.setFocused(true);
		sidebar.handleInput("G");
		assert.equal(sidebar.selectedItem?.sessionFile, fBg2);
		sidebar.handleInput("g");
		assert.equal(sidebar.selectedItem?.sessionFile, fCur);
		sidebar.handleInput("\x1b[6~"); // PageDown
		assert.equal(sidebar.selectedItem?.sessionFile, fBg2);
		sidebar.handleInput("\x1b[5~"); // PageUp
		assert.equal(sidebar.selectedItem?.sessionFile, fCur);

		// Visual 'v' selects range; Esc clears visual without unfocusing
		sidebar.handleInput("v");
		assert.equal(sidebar.visualActive, true);
		sidebar.handleInput("j");
		const visPlain = sidebar.render(34).map(stripAnsi).join("\n");
		assert.match(visPlain, /VISUAL \(2\)/);
		assert.match(visPlain, /▌1\s+Cur/);
		sidebar.handleInput("\x1b");
		assert.equal(sidebar.visualActive, false);
		assert.equal(unfocused, 0);

		// Ctrl+a selects all 3 -> bulk delete confirms -> deletes Bg1, Bg2, then calls current:delete:fCur LAST
		sidebar.handleInput("\x01");
		assert.equal(sidebar.visualActive, true);
		sidebar.handleInput("d");
		assert.match(sidebar.render(34).map(stripAnsi).join("\n"), /Delete 3 sessions\?/);
		sidebar.handleInput("y");
		await new Promise((r) => setTimeout(r, 20));
		assert.deepEqual(opsLog, [`delete:${fBg1}`, `delete:${fBg2}`, `current:delete:${fCur}`]);
		assert.equal(sidebar.visualActive, false);
		assert.equal(unfocused, 1);

		sidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("SessionMuxPicker and OpenedSessionsSidebar roll back archive errors, pre-persist archive for opened sessions, and keep current on partial bulk failures", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-regress-"));
	try {
		const dir = join(root, "proj");
		mkdirSync(dir, { recursive: true });
		const fCur = join(dir, "cur.jsonl");
		const fLive = join(dir, "live.jsonl");
		const fClosed1 = join(dir, "c1.jsonl");
		const fClosed2 = join(dir, "c2.jsonl");
		for (const f of [fCur, fLive, fClosed1, fClosed2]) {
			writeFileSync(
				f,
				`${JSON.stringify({ type: "session", version: 3, id: f, timestamp: "2026-12-12T00:00:00Z", cwd: dir })}\n`,
			);
		}

		// 1. Archive save failure (sync and async) rolls back #archivedFiles and shows error without overwriting
		let archiveErrMode = "sync";
		const archiveEvents = [];
		let liveList = [
			{ paneId: "%1", sessionFile: fCur, cwd: dir, pid: process.pid, owner: "%1", busy: false, label: "Cur" },
			{ paneId: "%2", sessionFile: fLive, cwd: dir, pid: process.pid, owner: "%1", busy: false, label: "Live" },
		];
		const saved = [
			{
				path: fClosed1,
				id: "c1",
				cwd: dir,
				name: "Closed 1",
				firstMessage: "c1",
				messageCount: 1,
				created: new Date(),
				modified: new Date(),
			},
			{
				path: fClosed2,
				id: "c2",
				cwd: dir,
				name: "Closed 2",
				firstMessage: "c2",
				messageCount: 1,
				created: new Date(),
				modified: new Date(),
			},
		];
		const pickerActions = [];
		const picker = new SessionMuxPicker({
			tui: makeFakeTui(130, 34),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dir,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live: liveList, poolPanes: new Set(["%2"]) }),
			loadSavedSessions: async () => saved,
			initialSavedSessions: saved,
			onRename: () => {},
			onArchiveChange: async (set) => {
				if (archiveErrMode === "sync") throw new Error("disk readonly");
				if (archiveErrMode === "async") {
					await Promise.resolve();
					throw new Error("async write failed");
				}
				archiveEvents.push({ event: "archive", files: [...set] });
			},
			onCloseSession: async (item, opts) => {
				archiveEvents.push({ event: "close", file: item.sessionFile, forArchive: Boolean(opts?.forArchive) });
				liveList = liveList.filter((hb) => hb.sessionFile !== item.sessionFile);
				return { ok: true };
			},
			onDeleteSession: async () => ({ ok: false, error: "locked", agyStatus: "skipped-no-cid" }),
			onDone: (a) => pickerActions.push(a),
			appDataDirs: [],
			homeDir: root,
			disableTimers: true,
		});

		// Sync throw on archive
		archiveErrMode = "none";
		const syncThrowPicker = new SessionMuxPicker({
			tui: makeFakeTui(130, 34),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dir,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live: liveList, poolPanes: new Set(["%2"]) }),
			loadSavedSessions: async () => saved,
			initialSavedSessions: saved,
			onRename: () => {},
			onArchiveChange: () => {
				throw new Error("sync disk full");
			},
			onDone: () => {},
			appDataDirs: [],
			homeDir: root,
			disableTimers: true,
		});
		syncThrowPicker.handleInput("G");
		syncThrowPicker.handleInput("a");
		assert.equal(syncThrowPicker.archivedFiles.size, 0);
		assert.match(syncThrowPicker.render(130).map(stripAnsi).join("\n"), /Archive save failed: sync disk full/);
		syncThrowPicker.dispose();

		// Async rejection on archive
		archiveErrMode = "async";
		picker.handleInput("G");
		picker.handleInput("a");
		await new Promise((r) => setTimeout(r, 20));
		assert.equal(picker.archivedFiles.size, 0);
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /Archive save failed: async write failed/);

		// 2. Bulk delete failure on non-current prevents current-session-op shutdown
		picker.handleInput("\x01"); // Ctrl+a
		picker.handleInput("d");
		picker.handleInput("y");
		await new Promise((r) => setTimeout(r, 20));
		assert.equal(pickerActions.length, 0);
		assert.match(picker.render(130).map(stripAnsi).join("\n"), /kept current/);

		// 3. Bulk archive of opened live + closed sessions persists archive BEFORE close with forArchive: true
		archiveErrMode = "none";
		picker.handleInput("g");
		picker.handleInput("j"); // Live
		picker.handleInput("v");
		picker.handleInput("j"); // Closed 1
		picker.handleInput("a");
		picker.handleInput("y");
		await new Promise((r) => setTimeout(r, 20));
		assert.equal(archiveEvents[0]?.event, "archive");
		assert.equal(archiveEvents[1]?.event, "close");
		assert.equal(archiveEvents[1]?.file, fLive);
		assert.equal(archiveEvents[1]?.forArchive, true);
		picker.dispose();

		// 4. OpenedSessionsSidebar keeps current open when bulk delete has a failing non-current session
		const sbLive = [
			{ paneId: "%1", sessionFile: fCur, cwd: dir, pid: process.pid, owner: "%1", busy: false, label: "Cur" },
			{ paneId: "%2", sessionFile: fLive, cwd: dir, pid: process.pid, owner: "%1", busy: false, label: "Live" },
		];
		let sbCurrentCalled = 0;
		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(140, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dir,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live: sbLive, poolPanes: new Set(["%2"]) }),
			onSwitch: () => {},
			onClose: async () => ({ ok: true }),
			onArchive: async () => ({ ok: true }),
			onDelete: async () => ({ ok: false, error: "busy", agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {
				sbCurrentCalled += 1;
			},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			appDataDirs: [],
			homeDir: root,
			disableTimers: true,
		});
		sidebar.setFocused(true);
		sidebar.handleInput("\x01");
		sidebar.handleInput("d");
		sidebar.handleInput("y");
		await new Promise((r) => setTimeout(r, 20));
		assert.equal(sbCurrentCalled, 0);
		assert.match(sidebar.render(34).map(stripAnsi).join("\n"), /kept current/);
		sidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("heartbeat unreadDone invariants, parseTmuxPaneVisibility, and didLastTurnFinishCleanly", () => {
	const dir = mkdtempSync(join(tmpdir(), "smux-unread-hb-"));
	const tracker = new SessionHeartbeatTracker({ dir });
	try {
		tracker.start({
			paneId: "%21",
			sessionFile: "/work/s21.jsonl",
			cwd: "/work",
			pid: process.pid,
			owner: "%1",
			busy: true,
			unreadDone: true,
			label: "Start busy",
		});
		// Busy start enforces !(busy && unreadDone).
		assert.equal(tracker.isUnreadDone, false);
		tracker.setUnreadDone(true);
		assert.equal(tracker.isUnreadDone, false);

		tracker.update({ busy: false, label: "Finished task", unreadDone: true });
		assert.equal(tracker.isUnreadDone, true);
		const hbPath = heartbeatFilePath(dir, "%21");
		const parsedOnDisk = JSON.parse(readFileSync(hbPath, "utf8"));
		assert.equal(parsedOnDisk.unreadDone, true);
		assert.equal(parsedOnDisk.busy, false);

		const active1 = listActiveHeartbeats({
			dir,
			isPidAlive: (pid) => pid === process.pid,
			isPaneAlive: (pane) => pane === "%21",
		});
		assert.equal(active1[0]?.unreadDone, true);

		// setBusy(true) clears unreadDone in the same atomic write.
		tracker.setBusy(true);
		assert.equal(tracker.isUnreadDone, false);
		assert.equal(JSON.parse(readFileSync(hbPath, "utf8")).unreadDone, undefined);

		tracker.update({ busy: false, unreadDone: true });
		assert.equal(tracker.isUnreadDone, true);
		tracker.setUnreadDone(false);
		assert.equal(tracker.isUnreadDone, false);
		assert.equal(JSON.parse(readFileSync(hbPath, "utf8")).unreadDone, undefined);

		// readHeartbeatFile / listActiveHeartbeats ignore stale unreadDone when on-disk JSON has busy: true.
		writeFileSync(
			hbPath,
			JSON.stringify({
				paneId: "%21",
				sessionFile: "/work/s21.jsonl",
				cwd: "/work",
				pid: process.pid,
				owner: "%1",
				busy: true,
				unreadDone: true,
			}),
		);
		const busyDisk = listActiveHeartbeats({
			dir,
			isPidAlive: (pid) => pid === process.pid,
			isPaneAlive: (pane) => pane === "%21",
		});
		assert.equal(busyDisk[0]?.unreadDone, undefined);
	} finally {
		tracker.stop();
		rmSync(dir, { recursive: true, force: true });
	}

	assert.deepEqual(parseTmuxPaneVisibility("_pi-mux\t0\t1"), {
		sessionName: "_pi-mux",
		windowActive: false,
		paneActive: true,
		sessionAttached: true,
		parked: true,
		isActivelyViewed: false,
	});
	assert.deepEqual(parseTmuxPaneVisibility("work\t0\t1"), {
		sessionName: "work",
		windowActive: false,
		paneActive: true,
		sessionAttached: true,
		parked: false,
		isActivelyViewed: false,
	});
	assert.deepEqual(parseTmuxPaneVisibility("work\t1\t0"), {
		sessionName: "work",
		windowActive: true,
		paneActive: false,
		sessionAttached: true,
		parked: false,
		isActivelyViewed: false,
	});
	assert.deepEqual(parseTmuxPaneVisibility("work\t1\t1"), {
		sessionName: "work",
		windowActive: true,
		paneActive: true,
		sessionAttached: true,
		parked: false,
		isActivelyViewed: true,
	});
	assert.deepEqual(parseTmuxPaneVisibility("work\t1\t1\t0"), {
		sessionName: "work",
		windowActive: true,
		paneActive: true,
		sessionAttached: false,
		parked: false,
		isActivelyViewed: false,
	});
	assert.deepEqual(parseTmuxPaneVisibility("work\t1\t1\t2"), {
		sessionName: "work",
		windowActive: true,
		paneActive: true,
		sessionAttached: true,
		parked: false,
		isActivelyViewed: true,
	});
	assert.equal(parseTmuxPaneVisibility(""), null);
	assert.equal(parseTmuxPaneVisibility("work"), null);
	assert.equal(parseTmuxPaneVisibility("work\t2\t1"), null);
	assert.equal(parseTmuxPaneVisibility("work\t1\t1\tbad"), null);

	assert.equal(resolveProgressPillRole({ status: "working", doneCount: 1, totalCount: 3 }), "active");
	assert.equal(resolveProgressPillRole({ status: "planning", doneCount: 0, totalCount: 3 }), "active");
	assert.equal(resolveProgressPillRole({ status: "done", doneCount: 0, totalCount: 0 }), "active");
	assert.equal(resolveProgressPillRole({ status: "stopped", doneCount: 4, totalCount: 4 }), "active");
	assert.equal(resolveProgressPillRole({ status: "done", doneCount: 4, totalCount: 4 }), "success");

	const branchOf = (entries) => ({ getBranch: () => entries });
	assert.equal(didLastTurnFinishCleanly(branchOf([])), false);
	assert.equal(didLastTurnFinishCleanly(branchOf([{ type: "message", message: { role: "assistant" } }]), true), false);
	assert.equal(
		didLastTurnFinishCleanly(
			branchOf([
				{ type: "message", message: { role: "assistant", stopReason: "stop" } },
				{ type: "message", message: { role: "user", content: "follow up" } },
			]),
		),
		false,
	);
	assert.equal(
		didLastTurnFinishCleanly(branchOf([{ type: "message", message: { role: "assistant", stopReason: "aborted" } }])),
		false,
	);
	assert.equal(
		didLastTurnFinishCleanly(branchOf([{ type: "message", message: { role: "assistant", stopReason: "error" } }])),
		false,
	);
	assert.equal(
		didLastTurnFinishCleanly(branchOf([{ type: "message", message: { role: "assistant", stopReason: "stop" } }])),
		true,
	);
	assert.equal(
		didLastTurnFinishCleanly(branchOf([{ type: "message", message: { role: "assistant", stopReason: "endTurn" } }])),
		true,
	);
	assert.equal(didLastTurnFinishCleanly(branchOf([{ type: "message", message: { role: "assistant" } }])), true);
});

test("brain-worker omits ✓ prefix from pills and suppresses stale prev-turn pills on taskless turns", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-pill-"));
	const home = join(root, "home");
	const appData = join(home, ".gemini", "antigravity-cli");
	const cidAllDone = "dddddddd-1111-4111-8111-dddddddddddd";
	const cidPartial = "eeeeeeee-2222-4222-8222-eeeeeeeeeeee";
	const cidAutoDone = "cccccccc-5555-4555-8555-cccccccccccc";
	const cidFollowUp = "ffffffff-3333-4333-8333-ffffffffffff";
	const cidAborted = "99999999-4444-4444-8444-999999999999";
	try {
		const writeBrain = (cid, rows) => {
			const brain = join(appData, "brain", cid);
			mkdirSync(join(brain, ".system_generated", "logs"), { recursive: true });
			writeFileSync(
				join(brain, ".system_generated", "logs", "transcript.jsonl"),
				`${rows.map((r) => JSON.stringify(r)).join("\n")}\n`,
			);
		};
		const writeSession = (name, cid, stopReason) => {
			const p = join(root, name);
			writeFileSync(
				p,
				`${[
					JSON.stringify({ type: "session", version: 3, id: name, cwd: "/work" }),
					JSON.stringify({
						type: "message",
						message: { role: "assistant", provider: "antigravity", responseId: `${cid}/1.1`, stopReason },
					}),
				].join("\n")}\n`,
			);
			return p;
		};
		const makeSteps = (statuses) => [
			{
				name: "update_steps",
				args: { steps: statuses.map((status, i) => ({ title: `Step ${i + 1}`, status })) },
			},
		];

		writeBrain(cidAllDone, [
			{ step_index: 1, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Do 4 tasks" },
			{
				step_index: 2,
				type: "PLANNER_RESPONSE",
				status: "DONE",
				tool_calls: makeSteps(["done", "done", "done", "done"]),
			},
			{ step_index: 3, type: "PLANNER_RESPONSE", status: "DONE", tool_calls: [] },
		]);
		writeBrain(cidPartial, [
			{ step_index: 1, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Do 4 partial" },
			{
				step_index: 2,
				type: "PLANNER_RESPONSE",
				status: "DONE",
				tool_calls: makeSteps(["done", "done", "done", "pending"]),
			},
			{
				step_index: 3,
				type: "PLANNER_RESPONSE",
				status: "DONE",
				tool_calls: [],
				content: "Should I proceed with step 4?",
			},
		]);
		writeBrain(cidAutoDone, [
			{ step_index: 1, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Do 3 tasks" },
			{
				step_index: 2,
				type: "PLANNER_RESPONSE",
				status: "DONE",
				tool_calls: makeSteps(["done", "done", "in_progress"]),
			},
			{ step_index: 3, type: "PLANNER_RESPONSE", status: "DONE", tool_calls: [], content: "All done." },
		]);
		writeBrain(cidFollowUp, [
			{ step_index: 1, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Turn 1" },
			{
				step_index: 2,
				type: "PLANNER_RESPONSE",
				status: "DONE",
				tool_calls: makeSteps(["done", "done", "done", "done"]),
			},
			{ step_index: 3, type: "PLANNER_RESPONSE", status: "DONE", tool_calls: [] },
			{ step_index: 4, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Turn 2 taskless" },
			{ step_index: 5, type: "PLANNER_RESPONSE", status: "DONE", tool_calls: [] },
		]);
		writeBrain(cidAborted, [
			{ step_index: 1, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Aborted" },
			{
				step_index: 2,
				type: "PLANNER_RESPONSE",
				status: "DONE",
				tool_calls: makeSteps(["done", "done", "done", "done"]),
			},
		]);

		const fAllDone = writeSession("all.jsonl", cidAllDone, "stop");
		const fPartial = writeSession("partial.jsonl", cidPartial, "stop");
		const fAutoDone = writeSession("autodone.jsonl", cidAutoDone, "stop");
		const fFollowUp = writeSession("followup.jsonl", cidFollowUp, "stop");
		const fAborted = writeSession("aborted.jsonl", cidAborted, "aborted");

		const cache = new SessionProgressCache();
		try {
			const res = await cache.getBatch(
				[
					{ sessionFile: fAllDone, cwd: "/work", isLive: true, isBusy: false },
					{ sessionFile: fPartial, cwd: "/work", isLive: true, isBusy: false },
					{ sessionFile: fAutoDone, cwd: "/work", isLive: true, isBusy: false },
					{ sessionFile: fFollowUp, cwd: "/work", isLive: true, isBusy: false },
					{ sessionFile: fAborted, cwd: "/work", isLive: false, isBusy: false },
				],
				{ appDataDirs: [appData], home },
			);
			assert.equal(res[fAllDone]?.pill, "4/4");
			assert.equal(res[fAllDone]?.doneCount, 4);
			assert.equal(res[fAllDone]?.totalCount, 4);
			assert.equal(res[fPartial]?.pill, "3/4");
			assert.equal(res[fAutoDone]?.pill, "3/3");
			assert.equal(res[fAutoDone]?.doneCount, 3);
			assert.equal(res[fAutoDone]?.totalCount, 3);
			assert.equal(res[fFollowUp]?.pill, "");
			assert.equal(res[fFollowUp]?.stepsFromPrevTurn, true);
			assert.equal(res[fFollowUp]?.steps.length, 4);
			assert.equal(res[fAborted]?.status, "aborted");
			assert.equal(res[fAborted]?.pill, "4/4");
		} finally {
			cache.dispose();
		}
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("OpenedSessionsSidebar and SessionMuxPicker render unread ✓ without ○ and suppress green on aborted pills", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-unread-ui-"));
	const home = join(root, "home");
	const appData = join(home, ".gemini", "antigravity-cli");
	const dir = join(home, "proj");
	mkdirSync(dir, { recursive: true });
	try {
		const theme = new Theme(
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
				selectedBg: "#241f17",
				searchMatchBg: "#241f17",
				userMessageBg: "#1d1911",
				customMessageBg: "#1d1911",
				toolPendingBg: "#17130c",
				toolSuccessBg: "#1d1911",
				toolErrorBg: "#40221d",
			},
			"truecolor",
			{ name: "unread-test", appearance: "dark" },
		);

		const cids = {
			done4: "11111111-1111-4111-8111-111111111111",
			part3: "22222222-2222-4222-8222-222222222222",
			abort4: "33333333-3333-4333-8333-333333333333",
		};
		const setupBrain = (cid, statuses, finalContent = "") => {
			const b = join(appData, "brain", cid);
			mkdirSync(join(b, ".system_generated", "logs"), { recursive: true });
			writeFileSync(
				join(b, ".system_generated", "logs", "transcript.jsonl"),
				`${[
					JSON.stringify({ step_index: 1, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Task" }),
					JSON.stringify({
						step_index: 2,
						type: "PLANNER_RESPONSE",
						status: "DONE",
						tool_calls: [
							{
								name: "update_steps",
								args: { steps: statuses.map((status, i) => ({ title: `S${i + 1}`, status })) },
							},
						],
					}),
					JSON.stringify({
						step_index: 3,
						type: "PLANNER_RESPONSE",
						status: "DONE",
						tool_calls: [],
						...(finalContent ? { content: finalContent } : {}),
					}),
				].join("\n")}\n`,
			);
		};
		setupBrain(cids.done4, ["done", "done", "done", "done"]);
		setupBrain(cids.part3, ["done", "done", "done", "pending"], "Which target should step 4 use?");
		setupBrain(cids.abort4, ["done", "done", "done", "done"]);

		const makeSession = (name, cid, stopReason = "stop") => {
			const p = join(root, name);
			const lines = [JSON.stringify({ type: "session", version: 3, id: name, cwd: dir })];
			if (cid) {
				lines.push(
					JSON.stringify({
						type: "message",
						message: { role: "assistant", provider: "antigravity", responseId: `${cid}/1.1`, stopReason },
					}),
				);
			}
			writeFileSync(p, `${lines.join("\n")}\n`);
			return p;
		};

		const fCur = makeSession("cur.jsonl", null);
		const fTaskless = makeSession("taskless.jsonl", null);
		const fDone4 = makeSession("done4.jsonl", cids.done4, "stop");
		const fPart3 = makeSession("part3.jsonl", cids.part3, "stop");
		const fSplitUnread = makeSession("split.jsonl", null);
		const fIdle = makeSession("idle.jsonl", null);
		const fAbort4 = makeSession("abort4.jsonl", cids.abort4, "aborted");

		let tasklessUnread = true;
		const makeLive = () => [
			{
				paneId: "%1",
				sessionFile: fCur,
				cwd: dir,
				pid: process.pid,
				owner: "%1",
				busy: false,
				unreadDone: true,
				label: "CurChat",
			},
			{
				paneId: "%2",
				sessionFile: fTaskless,
				cwd: dir,
				pid: process.pid,
				owner: "%1",
				busy: false,
				unreadDone: tasklessUnread,
				label: "PlainDone",
			},
			{
				paneId: "%3",
				sessionFile: fDone4,
				cwd: dir,
				pid: process.pid,
				owner: "%1",
				busy: false,
				unreadDone: true,
				label: "AllFour",
			},
			{
				paneId: "%4",
				sessionFile: fPart3,
				cwd: dir,
				pid: process.pid,
				owner: "%1",
				busy: false,
				unreadDone: true,
				label: "PartialThree",
			},
			{
				paneId: "%5",
				sessionFile: fSplitUnread,
				cwd: dir,
				pid: process.pid,
				owner: "%1",
				busy: false,
				unreadDone: true,
				label: "SplitUnread",
			},
			{ paneId: "%6", sessionFile: fIdle, cwd: dir, pid: process.pid, owner: "%1", busy: false, label: "IdleQuiet" },
			{
				paneId: "%7",
				sessionFile: fAbort4,
				cwd: dir,
				pid: process.pid,
				owner: "%1",
				busy: false,
				unreadDone: true,
				label: "AbortFour",
			},
		];
		const poolPanes = new Set(["%2", "%3", "%4", "%6", "%7"]);
		const cache = new SessionProgressCache();

		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(140, 24),
			getTheme: () => theme,
			currentPaneId: "%1",
			currentCwd: dir,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({ live: makeLive(), poolPanes }),
			onSwitch: () => {},
			onClose: async () => ({ ok: true }),
			onArchive: async () => ({ ok: true }),
			onDelete: async () => ({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			appDataDirs: [appData],
			homeDir: home,
			disableTimers: true,
		});

		// Let initial background progress poll settle, then refresh.
		await new Promise((r) => setTimeout(r, 80));
		sidebar.refresh();
		await new Promise((r) => setTimeout(r, 80));

		for (const w of [25, 34]) {
			const lines = sidebar.render(w);
			for (const line of lines) assert.equal(visibleWidth(line), w);
		}

		const lines34 = sidebar.render(34);
		const findCardPair = (label) => {
			const idx = lines34.findIndex((l) => stripAnsi(l).includes(label));
			return idx >= 0 ? [lines34[idx] ?? "", lines34[idx + 1] ?? ""] : ["", ""];
		};
		const [curTop, curSub] = findCardPair("CurChat");
		const [plainTop, plainSub] = findCardPair("PlainDone");
		const [done4Top, done4Sub] = findCardPair("AllFour");
		const [part3Top, part3Sub] = findCardPair("PartialThree");
		const [splitTop, splitSub] = findCardPair("SplitUnread");
		const [idleTop, idleSub] = findCardPair("IdleQuiet");
		const [abort4Top, abort4Sub] = findCardPair("AbortFour");

		assert.equal(lines34.map(stripAnsi).join("\n").includes("○"), false);
		assert.match(stripAnsi(curTop), /^▌1\s+CurChat\s{2,}× │$/);
		assert.doesNotMatch(stripAnsi(curSub), /✓|○/);
		assert.equal(curSub.includes("130;253;109"), false);
		assert.match(stripAnsi(plainTop), /^ 2\s+PlainDone\s{2,}× │$/);
		assert.equal(plainTop.includes("48;2;45;61;32"), true);
		assert.match(stripAnsi(plainSub), /✓ finished │$/);
		assert.equal(plainSub.includes("130;253;109"), true);
		assert.match(stripAnsi(done4Top), /^ 3\s+AllFour\s{2,}× │$/);
		assert.equal(done4Top.includes("48;2;45;61;32"), true);
		assert.match(stripAnsi(done4Sub), /4\/4 ✓ finished │$/);
		assert.equal(stripAnsi(done4Sub).includes("✓ 4/4"), false);
		assert.equal(done4Sub.includes("130;253;109"), true);
		assert.match(stripAnsi(part3Top), /^ 4\s+PartialThree\s{2,}× │$/);
		assert.equal(part3Top.includes("48;2;65;57;29"), true);
		assert.equal(part3Top.includes("255;228;95"), true);
		assert.match(stripAnsi(part3Sub), /3\/4 \? need input │$/);
		assert.equal(part3Sub.includes("255;228;95"), true);
		assert.match(stripAnsi(splitTop), /^ 5\s+SplitUnread\s{2,}× │$/);
		assert.equal(splitTop.includes("48;2;45;61;32"), true);
		assert.match(stripAnsi(splitSub), /✓ finished ◫ │$/);
		assert.match(stripAnsi(idleTop), /^ 6\s+IdleQuiet\s{2,}× │$/);
		assert.equal(idleTop.includes("48;2;"), false);
		assert.doesNotMatch(stripAnsi(idleSub), /✓|○/);
		assert.equal(idleSub.includes("130;253;109"), false);
		assert.match(stripAnsi(abort4Top), /^ 7\s+AbortFour\s{2,}× │$/);
		assert.equal(abort4Top.includes("48;2;65;38;29"), true);
		assert.equal(abort4Top.includes("255;108;95"), true);
		assert.match(stripAnsi(abort4Sub), /4\/4 ✗ aborted │$/);
		assert.equal(abort4Sub.includes("130;253;109"), false);

		// Toggling unreadDone invalidates structure signature and updates Line 2 status immediately.
		const plainSubAfter = () => {
			const rendered = sidebar.render(34);
			const idx = rendered.findIndex((l) => stripAnsi(l).includes("PlainDone"));
			return stripAnsi(rendered[idx + 1] ?? "");
		};
		tasklessUnread = false;
		assert.equal(sidebar.refresh(), true);
		assert.doesNotMatch(plainSubAfter(), /✓ finished/);
		tasklessUnread = true;
		assert.equal(sidebar.refresh(), true);
		assert.match(plainSubAfter(), /✓ finished\s+│$/);

		// Switcher list rendering checks.
		const picker = new SessionMuxPicker({
			tui: makeFakeTui(130, 34),
			getTheme: () => theme,
			currentPaneId: "%1",
			currentCwd: dir,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({ live: makeLive(), poolPanes }),
			loadSavedSessions: async () => [],
			initialSavedSessions: [],
			onRename: () => {},
			onDone: () => {},
			appDataDirs: [appData],
			homeDir: home,
			disableTimers: true,
		});
		await picker.refreshProgressForTesting();
		const pickerLines = picker.render(130);
		for (const l of pickerLines) assert.equal(visibleWidth(l), 130);

		const findPickerRow = (label) => pickerLines.find((l) => stripAnsi(l).includes(label)) ?? "";
		const pPlain = findPickerRow("PlainDone");
		const pPart3 = findPickerRow("PartialThree");
		const pSplit = findPickerRow("SplitUnread");
		const pIdle = findPickerRow("IdleQuiet");
		const pAbort4 = findPickerRow("AbortFour");

		assert.match(stripAnsi(pPlain), /✓\s+PlainDone.*done/);
		assert.equal(pPlain.includes("130;253;109"), true);
		assert.equal(pPlain.includes("48;2;45;61;32"), true);
		assert.match(stripAnsi(pPart3), /\?\s+PartialThree.*need input/);
		assert.equal(pPart3.includes("255;228;95"), true);
		assert.equal(pPart3.includes("48;2;65;57;29"), true);
		assert.match(stripAnsi(pSplit), /✓\s+SplitUnread.*done · pane/);
		assert.doesNotMatch(stripAnsi(pIdle), /○/);
		assert.match(stripAnsi(pIdle), /IdleQuiet.*idle/);
		assert.equal(pIdle.includes("130;253;109"), false);
		assert.match(stripAnsi(pAbort4), /✗\s+AbortFour.*4\/4.*aborted/);
		assert.equal(pAbort4.includes("130;253;109"), false);
		assert.equal(pAbort4.includes("255;108;95"), true);
		assert.equal(pAbort4.includes("48;2;65;38;29"), true);

		picker.dispose();
		sidebar.dispose();
		cache.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("sessionMuxExtension marks unreadDone on clean background settle and clears on focus-in/input while skipping aborts/errors", async () => {
	await withHermeticEnv(async ({ root, agentDir }) => {
		const origPath = process.env.PATH;
		const binDir = join(root, "bin");
		const visFile = join(root, "tmux-vis");
		const slowFile = join(root, "tmux-slow");
		mkdirSync(binDir, { recursive: true });
		writeFileSync(visFile, "_pi-mux\t0\t1\t0\n");
		const tmuxMock = join(binDir, "tmux");
		writeFileSync(
			tmuxMock,
			[
				"#!/usr/bin/env bash",
				'if [[ "$*" == *"display-message"* ]]; then',
				`  if mv ${JSON.stringify(slowFile)} ${JSON.stringify(`${slowFile}.taken`)} 2>/dev/null; then`,
				`    OUT=$(cat ${JSON.stringify(visFile)})`,
				`    : > ${JSON.stringify(`${slowFile}.ready`)}`,
				"    sleep 0.25",
				'    printf "%s\\n" "$OUT"',
				"    exit 0",
				"  fi",
				`  cat ${JSON.stringify(visFile)}`,
				"  exit 0",
				"fi",
				"exit 0",
			].join("\n"),
		);
		chmodSync(tmuxMock, 0o755);
		process.env.PATH = `${binDir}:${origPath ?? ""}`;
		process.env.TMUX = "/tmp/tmux-mock,1,0";
		process.env.TMUX_PANE = "%42";

		const handlers = new Map();
		const busListeners = new Map();
		const parkedEvents = [];
		const fakePi = {
			on(name, fn) {
				handlers.set(name, fn);
			},
			events: {
				on(name, fn) {
					if (!busListeners.has(name)) busListeners.set(name, new Set());
					busListeners.get(name).add(fn);
					return () => busListeners.get(name)?.delete(fn);
				},
				emit(name, payload) {
					if (name === "mux:parked") parkedEvents.push(payload?.parked);
					for (const fn of busListeners.get(name) ?? []) fn(payload);
				},
			},
			registerCommand() {},
			registerShortcut() {},
			sendUserMessage() {},
			setSessionName() {},
		};
		sessionMuxExtension(fakePi);

		const sessFile = join(root, "bg-sess.jsonl");
		writeFileSync(sessFile, `${JSON.stringify({ type: "session", version: 3, id: "bg", cwd: root })}\n`);
		let branch = [{ type: "message", message: { role: "assistant", stopReason: "stop" } }];
		let termHandler = null;
		let termUnsubCalls = 0;

		const ctx = {
			mode: "rpc",
			hasUI: true,
			cwd: root,
			isIdle: () => true,
			shutdown() {},
			sessionManager: {
				getSessionDir: () => root,
				getSessionFile: () => sessFile,
				getSessionName: () => "Background Chat",
				getBranch: () => branch,
				getHeader: () => null,
			},
			ui: {
				theme: { appearance: "dark" },
				notify() {},
				setStatus() {},
				onTerminalInput(fn) {
					termHandler = fn;
					return () => {
						termUnsubCalls += 1;
						termHandler = null;
					};
				},
			},
		};

		const hbPath = heartbeatFilePath(muxRuntimePaths(agentDir).heartbeatsDir, "%42");
		const readHb = () => JSON.parse(readFileSync(hbPath, "utf8"));
		const waitForUnread = async (expected) => {
			for (let i = 0; i < 40; i++) {
				if (Boolean(readHb().unreadDone) === expected) return true;
				await new Promise((r) => setTimeout(r, 20));
			}
			return Boolean(readHb().unreadDone) === expected;
		};

		try {
			handlers.get("session_start")({}, ctx);
			assert.equal(typeof termHandler, "function");

			// 1. Clean finish while parked sets unreadDone: true.
			handlers.get("agent_start")({}, ctx);
			handlers.get("agent_settled")({ type: "agent_settled", aborted: false }, ctx);
			assert.equal(await waitForUnread(true), true);

			// 2. Focus-out (\x1b[O) keeps unreadDone; focus-in (\x1b[I) clears it.
			termHandler("\x1b[O");
			assert.equal(readHb().unreadDone, true);
			termHandler("\x1b[I");
			assert.equal(readHb().unreadDone, undefined);

			// 3. Aborted settle does not mark unreadDone.
			handlers.get("agent_start")({}, ctx);
			handlers.get("agent_settled")({ type: "agent_settled", aborted: true }, ctx);
			await new Promise((r) => setTimeout(r, 50));
			assert.equal(readHb().unreadDone, undefined);

			// 4. Assistant stopReason: "error" does not mark unreadDone.
			branch = [{ type: "message", message: { role: "assistant", stopReason: "error" } }];
			handlers.get("agent_start")({}, ctx);
			handlers.get("agent_settled")({ type: "agent_settled", aborted: false }, ctx);
			await new Promise((r) => setTimeout(r, 50));
			assert.equal(readHb().unreadDone, undefined);

			// 5. Clean finish while actively viewed (work\t1\t1\t1) does not mark unreadDone.
			branch = [{ type: "message", message: { role: "assistant", stopReason: "stop" } }];
			writeFileSync(visFile, "work\t1\t1\t1\n");
			handlers.get("agent_start")({}, ctx);
			handlers.get("agent_settled")({ type: "agent_settled", aborted: false }, ctx);
			await new Promise((r) => setTimeout(r, 50));
			assert.equal(readHb().unreadDone, undefined);

			// 5b. Clean finish while detached (work\t1\t1\t0) sets unreadDone, and turn_start clears it.
			writeFileSync(visFile, "work\t1\t1\t0\n");
			handlers.get("agent_start")({}, ctx);
			handlers.get("agent_settled")({ type: "agent_settled", aborted: false }, ctx);
			assert.equal(await waitForUnread(true), true);
			handlers.get("turn_start")({}, ctx);
			assert.equal(readHb().unreadDone, undefined);

			// 6. Clean finish in unfocused split clears on interactive input.
			writeFileSync(visFile, "work\t1\t0\t1\n");
			handlers.get("agent_start")({}, ctx);
			handlers.get("agent_settled")({ type: "agent_settled", aborted: false }, ctx);
			assert.equal(await waitForUnread(true), true);
			await handlers.get("input")({ source: "interactive", text: "next prompt" }, ctx);
			assert.equal(readHb().unreadDone, undefined);

			// 7. Delayed checkParkedInMuxAsync returning stale active state cannot wipe unreadDone set by agent_settled.
			writeFileSync(visFile, "work\t1\t1\t1\n");
			writeFileSync(slowFile, "1");
			await handlers.get("input")({ source: "interactive", text: "start slow vis" }, ctx);
			for (let i = 0; i < 40 && !existsSync(`${slowFile}.ready`); i++) {
				await new Promise((r) => setTimeout(r, 15));
			}
			assert.equal(existsSync(`${slowFile}.ready`), true);
			writeFileSync(visFile, "_pi-mux\t0\t1\t0\n");
			handlers.get("agent_start")({}, ctx);
			handlers.get("agent_settled")({ type: "agent_settled", aborted: false }, ctx);
			assert.equal(await waitForUnread(true), true);
			await new Promise((r) => setTimeout(r, 300));
			assert.equal(readHb().unreadDone, true);

			// 8. Slow agent_settled started while active cannot flip parkedInMux back to false after faster checkParkedInMuxAsync parks it.
			await handlers.get("input")({ source: "interactive", text: "clear before case 8" }, ctx);
			writeFileSync(visFile, "work\t1\t1\t1\n");
			await handlers.get("input")({ source: "interactive", text: "mark unparked" }, ctx);
			await new Promise((r) => setTimeout(r, 60));
			parkedEvents.length = 0;
			rmSync(`${slowFile}.ready`, { force: true });
			writeFileSync(slowFile, "1");
			handlers.get("agent_start")({}, ctx);
			handlers.get("agent_settled")({ type: "agent_settled", aborted: false }, ctx);
			for (let i = 0; i < 40 && !existsSync(`${slowFile}.ready`); i++) {
				await new Promise((r) => setTimeout(r, 15));
			}
			assert.equal(existsSync(`${slowFile}.ready`), true);
			writeFileSync(visFile, "_pi-mux\t0\t1\t0\n");
			await handlers.get("input")({ source: "internal", text: "trigger faster park check" }, ctx);
			await new Promise((r) => setTimeout(r, 300));
			assert.deepEqual(parkedEvents, [true]);

			// 9. gemini-web:busy keeps heartbeat busy across agent_end/agent_settled until settled=true arrives
			writeFileSync(visFile, "work\t1\t0\t1\n");
			await handlers.get("input")({ source: "interactive", text: "clear unread" }, ctx);
			assert.equal(readHb().unreadDone, undefined);
			handlers.get("agent_start")({}, ctx);
			fakePi.events.emit("gemini-web:busy", { busy: true });
			handlers.get("agent_end")({}, ctx);
			handlers.get("agent_settled")({ type: "agent_settled", aborted: false }, ctx);
			await new Promise((r) => setTimeout(r, 60));
			assert.equal(readHb().busy, true);
			assert.equal(readHb().unreadDone, undefined);

			fakePi.events.emit("gemini-web:busy", { busy: false, settled: true });
			assert.equal(await waitForUnread(true), true);
			assert.equal(readHb().busy, false);
		} finally {
			handlers.get("session_shutdown")({ reason: "quit" }, ctx);
			assert.equal(termUnsubCalls, 1);
			if (origPath === undefined) delete process.env.PATH;
			else process.env.PATH = origPath;
		}
	});
});

test("sessionMuxExtension keeps opened-sessions sidebar usable at 90 cols with no width nag and unfocuses on alt+n using selected item cwd", async () => {
	await withHermeticEnv(async ({ root, agentDir }) => {
		const origPath = process.env.PATH;
		const binDir = join(root, "bin");
		const logPath = join(root, "tmux-args.log");
		const projDir = join(root, "zzz-other-project");
		mkdirSync(binDir, { recursive: true });
		mkdirSync(projDir, { recursive: true });
		writeFileSync(logPath, "");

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
				`if (cmd === "list-panes") { process.stdout.write("%1\\n%2\\n%77\\n"); process.exit(0); }`,
				`if (cmd === "display-message") { process.stdout.write("work\\t1\\t1\\t1\\n"); process.exit(0); }`,
				`if (cmd === "capture-pane") { process.stdout.write("Press any key to continue\\n"); process.exit(0); }`,
				`process.exit(0);`,
			].join("\n"),
		);
		chmodSync(fakeTmux, 0o755);

		process.env.PATH = `${binDir}:${origPath ?? ""}`;
		process.env.TMUX = "/tmp/tmux-test/default,1,0";
		process.env.TMUX_PANE = "%1";
		process.env.PI_MUX_TMUX_SOCKET = "smux-narrow-test";

		const curSessFile = join(root, "cur.jsonl");
		writeFileSync(curSessFile, `${JSON.stringify({ type: "session", version: 3, id: "cur", cwd: root })}\n`);
		const sessFile = join(root, "other.jsonl");
		writeFileSync(sessFile, `${JSON.stringify({ type: "session", version: 3, id: "other", cwd: projDir })}\n`);
		const runtime = muxRuntimePaths(agentDir);
		mkdirSync(runtime.heartbeatsDir, { recursive: true });
		writeFileSync(
			join(runtime.heartbeatsDir, "2.json"),
			JSON.stringify({
				paneId: "%2",
				sessionFile: sessFile,
				cwd: projDir,
				pid: process.pid,
				owner: "%2",
				busy: false,
				label: "Other Proj",
				updatedAt: Date.now(),
			}),
		);

		const tui = new TuiAltScreen(
			{
				columns: 90,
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
		centerDoc.addChild(new Text("CENTER", 0, 0));
		tui.setLayoutRoot(centerDoc);
		tui.start();
		setActiveTui(tui);

		const handlers = new Map();
		const commands = new Map();
		const shortcuts = new Map();
		const notices = [];
		sessionMuxExtension({
			on(name, fn) {
				handlers.set(name, fn);
			},
			registerCommand(name, opts) {
				commands.set(name, opts.handler);
			},
			registerShortcut(key, opts) {
				shortcuts.set(key, opts.handler);
			},
			sendUserMessage() {},
			setSessionName() {},
			events: { on: () => () => {}, emit: () => {} },
		});

		const ctx = {
			mode: "tui",
			hasUI: true,
			cwd: root,
			isIdle: () => true,
			shutdown() {},
			sessionManager: {
				getSessionDir: () => root,
				getSessionFile: () => curSessFile,
				getSessionName: () => "Current Proj",
				getBranch: () => [],
				getHeader: () => null,
			},
			ui: {
				theme: { appearance: "dark", fg: (_c, t) => t },
				notify(msg) {
					notices.push(String(msg));
				},
				setStatus() {},
			},
		};

		try {
			handlers.get("session_start")({}, ctx);
			await shortcuts.get("alt+,")(ctx);
			tui.renderNow();
			assert.doesNotMatch(tui.getScreenLines().map(stripAnsi).join("\n"), /Opened/);

			// Narrow/short pane refuses Alt+H without clearing persisted hidden state
			tui.terminal.rows = 10;
			await shortcuts.get("alt+h")(ctx);
			assert.notEqual(tui.getFocusedComponent()?.capturesViewportInput, true);
			tui.terminal.rows = 24;
			tui.renderNow();
			assert.doesNotMatch(tui.getScreenLines().map(stripAnsi).join("\n"), /Opened/);

			// Alt+H auto-opens and focuses directly without needing Alt+, or "sidebar show"
			await shortcuts.get("alt+h")(ctx);

			assert.equal(
				notices.some((n) => n.includes("120 columns")),
				false,
			);
			tui.renderNow();
			const frame = tui.getScreenLines().map(stripAnsi);
			assert.equal(frame.length, 24);
			for (const row of frame) {
				assert.equal(visibleWidth(row), 90);
			}
			assert.match(frame.join("\n"), /Opened/);
			assert.equal(tui.getFocusedComponent()?.capturesViewportInput, true);

			// Move selection to %2 (zzz-other-project) without switching, then trigger alt+n while focused
			tui.getFocusedComponent()?.handleInput?.("j");
			writeFileSync(logPath, "");
			await shortcuts.get("alt+n")(ctx);
			assert.notEqual(tui.getFocusedComponent()?.capturesViewportInput, true);
			const calls = readFileSync(logPath, "utf8")
				.trim()
				.split("\n")
				.filter(Boolean)
				.map((l) => JSON.parse(l));
			const spawnCall = calls.find((a) => a.includes("new-session") || a.includes("new-window"));
			assert.ok(spawnCall);
			const cIdx = spawnCall.indexOf("-c");
			assert.ok(cIdx >= 0);
			assert.equal(spawnCall[cIdx + 1], projDir);

			// Pressing Alt+, while focused hides Opened and releases focus back to the prompt area
			await shortcuts.get("alt+h")(ctx);
			assert.equal(tui.getFocusedComponent()?.capturesViewportInput, true);
			await shortcuts.get("alt+,")(ctx);
			assert.notEqual(tui.getFocusedComponent()?.capturesViewportInput, true);
			tui.renderNow();
			assert.doesNotMatch(tui.getScreenLines().map(stripAnsi).join("\n"), /Opened/);
		} finally {
			handlers.get("session_shutdown")({ reason: "quit" }, ctx);
			setActiveTui(null);
			tui.stop({ preserveScreen: true });
			if (origPath === undefined) delete process.env.PATH;
			else process.env.PATH = origPath;
		}
	});
});

test("OpenedSessionsSidebar runs bounded settle progress polling on busy-to-idle and clears on pause/dispose", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-settle-poll-"));
	try {
		const sessFile = join(root, "s.jsonl");
		let busy = true;
		let callCount = 0;
		const fakeProgressCache = {
			getBatch: async () => {
				callCount += 1;
				const doneCount = callCount >= 3 ? 3 : 2;
				return {
					[sessFile]: {
						cid: "77777777-8888-4999-aaaa-bbbbbbbbbbbb",
						status: busy ? "working" : "done",
						goal: "Fix dock reload",
						steps: [],
						stepsFromPrevTurn: false,
						doneCount,
						totalCount: 3,
						activeStepText: doneCount < 3 ? "Run checks" : "",
						pill: `${doneCount}/3`,
					},
				};
			},
			clear() {},
			dispose() {},
		};
		const tui = makeFakeTui(90, 24);
		const sidebar = new OpenedSessionsSidebar({
			tui,
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: root,
			inTmux: true,
			progressCache: fakeProgressCache,
			loadLive: () => ({
				live: [
					{
						paneId: "%1",
						sessionFile: sessFile,
						cwd: root,
						pid: process.pid,
						owner: "%1",
						busy,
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
			activeProgressPollMs: 40,
			settlePollMs: 25,
			settleWindowMs: 120,
		});

		try {
			assert.equal(sidebar.hasProgressPollTimer, true);
			await new Promise((r) => setTimeout(r, 15));
			assert.match(stripAnsi(sidebar.render(28).join("\n")), /2\/3/);

			// Transition busy -> idle: starts bounded settle poll and picks up delayed 2/3 -> 3/3 update
			busy = false;
			sidebar.refresh();
			assert.equal(sidebar.hasProgressPollTimer, true);
			await new Promise((r) => setTimeout(r, 65));
			assert.ok(callCount >= 3, `expected >= 3 getBatch calls, got ${callCount}`);
			assert.match(stripAnsi(sidebar.render(28).join("\n")), /3\/3/);

			// Settle window expires cleanly
			await new Promise((r) => setTimeout(r, 100));
			assert.equal(sidebar.hasProgressPollTimer, false);

			// Pause and dispose clear active polling immediately
			busy = true;
			sidebar.refresh();
			assert.equal(sidebar.hasProgressPollTimer, true);
			sidebar.setPaused(true);
			assert.equal(sidebar.hasProgressPollTimer, false);
			sidebar.setPaused(false);
			assert.equal(sidebar.hasProgressPollTimer, true);
			sidebar.dispose();
			assert.equal(sidebar.hasProgressPollTimer, false);
		} finally {
			sidebar.dispose();
		}
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("Alt+J and Alt+K wrap around opened sessions in grouped folder order even when sidebar is hidden", async () => {
	await withHermeticEnv(async ({ root, agentDir }) => {
		const origPath = process.env.PATH;
		const origTmux = process.env.TMUX;
		const origPane = process.env.TMUX_PANE;
		const binDir = join(root, "bin");
		const logPath = join(root, "tmux.log");
		mkdirSync(binDir, { recursive: true });
		writeFileSync(logPath, "");
		const tmuxMock = join(binDir, "tmux");
		writeFileSync(
			tmuxMock,
			[
				"#!/usr/bin/env bash",
				`node -e 'const fs=require("fs");fs.appendFileSync(process.argv[1],JSON.stringify(process.argv.slice(2))+"\\n");' ${JSON.stringify(logPath)} "$@"`,
				'if [[ "$*" == *"list-panes -a"* ]]; then printf "%%1\\n%%2\\n%%3\\n"; exit 0; fi',
				'if [[ "$*" == *"list-panes -s -t _pi-mux"* ]]; then printf "%%2\\n%%3\\n"; exit 0; fi',
				'if [[ "$*" == *"display-message"* ]]; then printf "work\\t1\\t1\\t1\\n"; exit 0; fi',
				"exit 0",
			].join("\n"),
		);
		chmodSync(tmuxMock, 0o755);
		process.env.PATH = `${binDir}:${origPath ?? ""}`;
		process.env.TMUX = "/tmp/tmux-mock,1,0";
		process.env.TMUX_PANE = "%1";

		const dirA = join(root, "proj-a");
		const dirB = join(root, "proj-b");
		mkdirSync(dirA, { recursive: true });
		mkdirSync(dirB, { recursive: true });
		const f1 = join(dirA, "s1.jsonl");
		const f2 = join(dirA, "s2.jsonl");
		const f3 = join(dirB, "s3.jsonl");
		for (const [f, cwd] of [
			[f1, dirA],
			[f2, dirA],
			[f3, dirB],
		]) {
			writeFileSync(f, `${JSON.stringify({ type: "session", version: 3, id: f, cwd })}\n`);
		}
		const hbDir = muxRuntimePaths(agentDir).heartbeatsDir;
		mkdirSync(hbDir, { recursive: true });
		writeFileSync(
			heartbeatFilePath(hbDir, "%1"),
			JSON.stringify({ paneId: "%1", sessionFile: f1, cwd: dirA, pid: process.pid, owner: "%1", busy: false }),
		);
		writeFileSync(
			heartbeatFilePath(hbDir, "%2"),
			JSON.stringify({ paneId: "%2", sessionFile: f2, cwd: dirA, pid: process.pid, owner: "%1", busy: false }),
		);
		writeFileSync(
			heartbeatFilePath(hbDir, "%3"),
			JSON.stringify({ paneId: "%3", sessionFile: f3, cwd: dirB, pid: process.pid, owner: "%1", busy: false }),
		);

		const handlers = new Map();
		const commands = new Map();
		const shortcuts = new Map();
		sessionMuxExtension({
			on: (name, fn) => handlers.set(name, fn),
			registerCommand: (name, opts) => commands.set(name, opts.handler),
			registerShortcut: (key, opts) => shortcuts.set(key, opts.handler),
			sendUserMessage() {},
			setSessionName() {},
			events: { on: () => () => {}, emit: () => {} },
		});
		const ctx = {
			mode: "rpc",
			hasUI: true,
			cwd: dirA,
			isIdle: () => true,
			shutdown() {},
			sessionManager: {
				getSessionDir: () => dirA,
				getSessionFile: () => f1,
				getSessionName: () => "S1",
				getBranch: () => [],
				getHeader: () => null,
			},
			ui: { theme: { appearance: "dark" }, notify() {}, setStatus() {} },
		};

		try {
			handlers.get("session_start")({}, ctx);
			await commands.get("sessions")("sidebar hide", ctx);
			writeFileSync(logPath, "");
			await shortcuts.get("alt+j")(ctx);
			let calls = readFileSync(logPath, "utf8")
				.trim()
				.split("\n")
				.filter(Boolean)
				.map((l) => JSON.parse(l));
			assert.ok(calls.some((a) => a.includes("swap-pane") && a.includes("%2") && a.includes("%1")));

			// Alt+K wraps around from first item (%1) to last item (%3)
			writeFileSync(logPath, "");
			await shortcuts.get("alt+k")(ctx);
			calls = readFileSync(logPath, "utf8")
				.trim()
				.split("\n")
				.filter(Boolean)
				.map((l) => JSON.parse(l));
			assert.ok(calls.some((a) => a.includes("swap-pane") && a.includes("%3") && a.includes("%1")));
		} finally {
			handlers.get("session_shutdown")({ reason: "quit" }, ctx);
			if (origPath === undefined) delete process.env.PATH;
			else process.env.PATH = origPath;
			if (origTmux === undefined) delete process.env.TMUX;
			else process.env.TMUX = origTmux;
			if (origPane === undefined) delete process.env.TMUX_PANE;
			else process.env.TMUX_PANE = origPane;
		}
	});
});

test("Unfocused second terminal records unreadDone without blurring active pane, while inactive blur emits mux:blur", async () => {
	await withHermeticEnv(async ({ root, agentDir }) => {
		const origPath = process.env.PATH;
		const origTmux = process.env.TMUX;
		const origPane = process.env.TMUX_PANE;
		const binDir = join(root, "bin");
		const visFile = join(root, "tmux-vis");
		mkdirSync(binDir, { recursive: true });
		writeFileSync(visFile, "work\t1\t1\t1\n");
		const tmuxMock = join(binDir, "tmux");
		writeFileSync(
			tmuxMock,
			[
				"#!/usr/bin/env bash",
				'if [[ "$*" == *"display-message"* ]]; then',
				`  cat ${JSON.stringify(visFile)}`,
				"  exit 0",
				"fi",
				"exit 0",
			].join("\n"),
		);
		chmodSync(tmuxMock, 0o755);
		process.env.PATH = `${binDir}:${origPath ?? ""}`;
		process.env.TMUX = "/tmp/tmux-mock,1,0";
		process.env.TMUX_PANE = "%55";

		const handlers = new Map();
		let blurCount = 0;
		sessionMuxExtension({
			on: (name, fn) => handlers.set(name, fn),
			registerCommand() {},
			registerShortcut() {},
			sendUserMessage() {},
			setSessionName() {},
			events: {
				on: () => () => {},
				emit: (name) => {
					if (name === "mux:blur") blurCount += 1;
				},
			},
		});

		const sessFile = join(root, "s55.jsonl");
		writeFileSync(sessFile, `${JSON.stringify({ type: "session", version: 3, id: "s55", cwd: root })}\n`);
		let termHandler = null;
		const ctx = {
			mode: "rpc",
			hasUI: true,
			cwd: root,
			isIdle: () => true,
			shutdown() {},
			sessionManager: {
				getSessionDir: () => root,
				getSessionFile: () => sessFile,
				getSessionName: () => "Second Terminal",
				getBranch: () => [{ type: "message", message: { role: "assistant", stopReason: "stop" } }],
				getHeader: () => null,
			},
			ui: {
				theme: { appearance: "dark" },
				notify() {},
				setStatus() {},
				onTerminalInput(fn) {
					termHandler = fn;
					return () => {
						termHandler = null;
					};
				},
			},
		};
		const hbPath = heartbeatFilePath(muxRuntimePaths(agentDir).heartbeatsDir, "%55");
		const readHb = () => JSON.parse(readFileSync(hbPath, "utf8"));

		try {
			handlers.get("session_start")({}, ctx);
			// OS Alt-Tab: \x1b[O while pane is still actively viewed does NOT emit mux:blur
			termHandler("\x1b[O");
			await new Promise((r) => setTimeout(r, 80));
			assert.equal(blurCount, 0);

			// Background finish while second terminal is unfocused records unreadDone: true
			handlers.get("agent_start")({}, ctx);
			handlers.get("agent_settled")({ type: "agent_settled", aborted: false }, ctx);
			await new Promise((r) => setTimeout(r, 80));
			assert.equal(readHb().unreadDone, true);

			// Key-release and SGR mouse-release noise do not clear unreadDone or restore focus
			termHandler("\x1b[97;1:3u");
			termHandler("\x1b[<0;10;5m");
			assert.equal(readHb().unreadDone, true);

			// Refocusing terminal clears unreadDone
			termHandler("\x1b[I");
			assert.equal(readHb().unreadDone, undefined);

			// \x1b[O while pane is NOT actively viewed (tmux switch away) DOES emit mux:blur
			writeFileSync(visFile, "work\t0\t1\t1\n");
			termHandler("\x1b[O");
			await new Promise((r) => setTimeout(r, 80));
			assert.equal(blurCount, 1);
		} finally {
			handlers.get("session_shutdown")({ reason: "quit" }, ctx);
			if (origPath === undefined) delete process.env.PATH;
			else process.env.PATH = origPath;
			if (origTmux === undefined) delete process.env.TMUX;
			else process.env.TMUX = origTmux;
			if (origPane === undefined) delete process.env.TMUX_PANE;
			else process.env.TMUX_PANE = origPane;
		}
	});
});

test("OpenedSessionsSidebar keeps paused state without timers and redraws on unpause", () => {
	const root = mkdtempSync(join(tmpdir(), "smux-unpause-redraw-"));
	try {
		let renderRequests = 0;
		const f1 = join(root, "s1.jsonl");
		const f2 = join(root, "s2.jsonl");
		writeFileSync(f1, `${JSON.stringify({ type: "session", version: 3, id: "s1", cwd: root })}\n`);
		writeFileSync(f2, `${JSON.stringify({ type: "session", version: 3, id: "s2", cwd: root })}\n`);
		let live = [
			{ paneId: "%1", sessionFile: f1, cwd: root, pid: process.pid, owner: "%1", busy: true, label: "One" },
		];
		const tui = {
			terminal: { columns: 90, rows: 24 },
			requestRender() {
				renderRequests += 1;
			},
		};
		const sidebar = new OpenedSessionsSidebar({
			tui,
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: root,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live, poolPanes: new Set(["%2"]) }),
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
		sidebar.setPaused(true);
		assert.equal(sidebar.hasSpinnerTimer, false);
		assert.equal(sidebar.hasProgressPollTimer, false);
		live = [
			...live,
			{ paneId: "%2", sessionFile: f2, cwd: root, pid: process.pid, owner: "%1", busy: false, label: "Two" },
		];
		assert.equal(sidebar.refresh(), true);
		assert.match(stripAnsi(sidebar.render(30).join("\n")), /Two/);
		assert.equal(sidebar.hasSpinnerTimer, false);
		assert.equal(sidebar.hasProgressPollTimer, false);
		const beforeUnpause = renderRequests;
		sidebar.setPaused(false);
		assert.ok(renderRequests > beforeUnpause);
		assert.equal(sidebar.hasSpinnerTimer, true);
		sidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("SessionMuxPicker re-renders on doneCount/totalCount/steps changes even when pill is empty", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-picker-count-diff-"));
	try {
		const f1 = join(root, "s1.jsonl");
		writeFileSync(f1, `${JSON.stringify({ type: "session", version: 3, id: "s1", cwd: root })}\n`);
		let doneCount = 1;
		const cache = {
			getBatch: async () => ({
				[f1]: {
					cid: "11111111-2222-4333-8444-555555555555",
					status: "done",
					goal: "Sync counts",
					steps: [{ index: 0, text: "Step A", status: doneCount === 2 ? "completed" : "in_progress" }],
					stepsFromPrevTurn: true,
					doneCount,
					totalCount: 2,
					activeStepText: "",
					pill: "",
				},
			}),
			clear() {},
			dispose() {},
		};
		const picker = new SessionMuxPicker({
			tui: makeFakeTui(130, 34),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: root,
			currentSessionFile: f1,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({
				live: [
					{ paneId: "%1", sessionFile: f1, cwd: root, pid: process.pid, owner: "%1", busy: false, label: "Sync" },
				],
				poolPanes: new Set(),
			}),
			loadSavedSessions: async () => [],
			initialSavedSessions: [],
			onRename: () => {},
			onDone: () => {},
			homeDir: root,
			disableTimers: true,
		});
		await picker.refreshProgressForTesting();
		const first = stripAnsi(picker.render(130).join("\n"));
		assert.match(first, /1\/2|Step A/);
		doneCount = 2;
		await picker.refreshProgressForTesting();
		const second = stripAnsi(picker.render(130).join("\n"));
		assert.notEqual(second, first);
		picker.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("cleanup-worker writes swapSeqPath even when heartbeatPath was already unlinked", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-swap-seq-unlinked-"));
	try {
		const swapSeqPath = join(root, "swap-seq");
		const workerPath = new URL("../cleanup-worker.mjs", import.meta.url).pathname;
		await execFileAsync(
			process.execPath,
			[
				workerPath,
				JSON.stringify({
					oldPid: 999999,
					oldPaneId: "%999",
					heartbeatPath: join(root, "already-unlinked.json"),
					swapSeqPath,
					op: "close",
					skipIdentityCheck: true,
				}),
			],
			{ timeout: 5000 },
		);
		assert.equal(existsSync(swapSeqPath), true);
		assert.match(readFileSync(swapSeqPath, "utf8").trim(), /^\d+$/);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

function gitRun(cwd, ...args) {
	return execFileSync("git", ["-C", cwd, ...args], {
		encoding: "utf8",
		env: {
			...process.env,
			GIT_AUTHOR_NAME: "Test",
			GIT_AUTHOR_EMAIL: "test@example.com",
			GIT_COMMITTER_NAME: "Test",
			GIT_COMMITTER_EMAIL: "test@example.com",
		},
		stdio: ["ignore", "pipe", "pipe"],
	}).trim();
}

function initTempGitRepo(root, name = "repo", initialBranch = "main") {
	const repoDir = join(root, name);
	mkdirSync(repoDir, { recursive: true });
	gitRun(repoDir, "init", "-b", initialBranch);
	writeFileSync(join(repoDir, "README.md"), "# temp\n");
	mkdirSync(join(repoDir, "packages", "sub"), { recursive: true });
	writeFileSync(join(repoDir, "packages", "sub", "index.txt"), "sub\n");
	gitRun(repoDir, "add", ".");
	gitRun(repoDir, "commit", "-m", "initial");
	return repoDir;
}

test("worktree.ts inspects primary, linked worktrees, relative subdirs, submodules, and deleted paths without git", () => {
	const root = mkdtempSync(join(tmpdir(), "smux-wt-inspect-"));
	try {
		const repo = initTempGitRepo(root, "alpha", "main");
		const linkedWt = join(repo, ".worktrees", "feat-auth");
		gitRun(repo, "worktree", "add", "-b", "feat/auth/oauth", linkedWt, "main");
		mkdirSync(join(linkedWt, "only-in-wt"), { recursive: true });

		const primaryInfo = inspectGitCheckout(repo);
		assert.ok(primaryInfo);
		assert.equal(primaryInfo.isLinkedWorktree, false);
		assert.equal(primaryInfo.primaryRoot, repo);
		assert.equal(primaryInfo.branch, "main");
		assert.equal(primaryInfo.primaryBranch, "main");
		assert.equal(primaryInfo.defaultBranch, "main");
		assert.equal(primaryInfo.hasDefaultBranchRef, true);

		const wtInfo = inspectGitCheckout(linkedWt);
		assert.ok(wtInfo);
		assert.equal(wtInfo.isLinkedWorktree, true);
		assert.equal(wtInfo.primaryRoot, repo);
		assert.equal(wtInfo.worktreeName, "feat-auth");
		assert.equal(wtInfo.branch, "feat/auth/oauth");
		assert.equal(wtInfo.primaryBranch, "main");
		assert.equal(wtInfo.defaultBranch, "main");

		assert.equal(resolvePrimaryCheckoutCwd(linkedWt), repo);
		assert.equal(resolvePrimaryCheckoutCwd(join(linkedWt, "packages", "sub")), join(repo, "packages", "sub"));
		assert.equal(resolvePrimaryCheckoutCwd(join(linkedWt, "only-in-wt")), repo);

		// Deleted worktree path must not walk upward into parent repo.
		const deletedWt = join(repo, ".worktrees", "gone");
		assert.equal(inspectGitCheckout(deletedWt), null);
		assert.equal(resolvePrimaryCheckoutCwd(deletedWt), deletedWt);

		// Submodule `.git` file pointing under `.git/modules/` is not treated as a linked worktree.
		const submodDir = join(repo, "deps", "submod");
		const submodGitDir = join(repo, ".git", "modules", "submod");
		mkdirSync(submodDir, { recursive: true });
		mkdirSync(submodGitDir, { recursive: true });
		writeFileSync(join(submodGitDir, "HEAD"), "ref: refs/heads/main\n");
		writeFileSync(join(submodGitDir, "commondir"), "../..\n");
		writeFileSync(join(submodDir, ".git"), `gitdir: ${submodGitDir}\n`);
		const submodInfo = inspectGitCheckout(submodDir);
		assert.ok(submodInfo);
		assert.equal(submodInfo.isLinkedWorktree, false);
		assert.equal(submodInfo.primaryRoot, submodDir);
		assert.equal(resolvePrimaryCheckoutCwd(submodDir), submodDir);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("Alt+N routes clean linked worktrees to main, prompts on drifted main, and handles unborn repos", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-altn-clean-"));
	const agentDir = join(root, "agent");
	const binDir = join(root, "bin");
	mkdirSync(agentDir, { recursive: true });
	mkdirSync(binDir, { recursive: true });

	const logPath = join(root, "tmux-calls.log");
	const fakeTmux = join(binDir, "tmux");
	writeFileSync(
		fakeTmux,
		`#!/usr/bin/env node
const fs = require("node:fs");
const args = process.argv.slice(2);
fs.appendFileSync(${JSON.stringify(logPath)}, JSON.stringify(args) + "\\n");
if (args.includes("new-session") || args.includes("new-window")) {
	for (const a of args) {
		if (a.startsWith("PI_MUX_READY_FILE=")) {
			fs.writeFileSync(a.slice("PI_MUX_READY_FILE=".length), "");
		}
	}
	process.stdout.write("%77\\n");
} else if (args.includes("display-message") && args.includes("#{session_name}")) {
	process.stdout.write("main\\n");
} else if (args.includes("list-panes")) {
	process.stdout.write("%1\\n%77\\n");
}
`,
	);
	chmodSync(fakeTmux, 0o755);

	const origAgent = process.env.PI_CODING_AGENT_DIR;
	const origTmux = process.env.TMUX;
	const origPane = process.env.TMUX_PANE;
	const origPath = process.env.PATH;
	const origReady = process.env.PI_MUX_READY_FILE;
	process.env.PI_CODING_AGENT_DIR = agentDir;
	process.env.TMUX = "/tmp/fake-tmux,1,0";
	process.env.TMUX_PANE = "%1";
	process.env.PATH = `${binDir}:${origPath ?? ""}`;
	delete process.env.PI_MUX_READY_FILE;

	const makeApi = () => {
		const shortcuts = new Map();
		const commands = new Map();
		const handlers = new Map();
		const pi = {
			on(name, fn) {
				handlers.set(name, fn);
			},
			registerCommand(name, opts) {
				commands.set(name, opts.handler);
			},
			registerShortcut(key, opts) {
				shortcuts.set(key, opts.handler);
			},
			setSessionName() {},
			sendUserMessage() {},
			events: { on: () => () => {}, emit: () => {} },
		};
		sessionMuxExtension(pi);
		return { shortcuts, commands, handlers };
	};

	const readSpawnCwd = () => {
		const calls = readFileSync(logPath, "utf8")
			.trim()
			.split("\n")
			.filter(Boolean)
			.map((ln) => JSON.parse(ln));
		const spawnCall = calls.find((a) => a.includes("new-session") || a.includes("new-window"));
		if (!spawnCall) return null;
		const cIdx = spawnCall.indexOf("-c");
		return cIdx >= 0 ? spawnCall[cIdx + 1] : null;
	};

	try {
		const repo = initTempGitRepo(root, "proj", "main");
		const linkedWt = join(repo, ".worktrees", "feat-a");
		gitRun(repo, "worktree", "add", "-b", "feat/a", linkedWt, "main");
		const { shortcuts } = makeApi();
		const altN = shortcuts.get("alt+n");
		assert.ok(altN);

		const makeCtx = (cwd, selectFn) => ({
			mode: "tui",
			hasUI: true,
			cwd,
			isIdle: () => true,
			sessionManager: {
				getSessionFile: () => undefined,
				getSessionDir: () => join(agentDir, "sessions", "default"),
				getSessionName: () => undefined,
				getBranch: () => [],
				getHeader: () => null,
			},
			ui: {
				theme: { appearance: "dark" },
				notify() {},
				select: selectFn,
			},
		});

		// 1. Primary repo on main -> Alt+N inside linked worktree opens straight in primary repo with zero prompts.
		writeFileSync(logPath, "");
		let selectCalls = 0;
		const ctxClean = makeCtx(linkedWt, async () => {
			selectCalls += 1;
			return undefined;
		});
		const pClean = altN(ctxClean);
		// Wait briefly for fake tmux ready-file timeout or spawn call (fake tmux doesn't touch ready file, so catch timeout).
		await pClean.catch(() => {});
		assert.equal(selectCalls, 0);
		assert.equal(readSpawnCwd(), repo);

		// 2. Drifted primary repo -> Cancel spawns nothing.
		gitRun(repo, "checkout", "-b", "feat/wip");
		writeFileSync(logPath, "");
		await altN(makeCtx(repo, async () => undefined));
		assert.equal(readSpawnCwd(), null);

		// 3. Drifted primary repo -> Continue in main folder spawns in repo.
		writeFileSync(logPath, "");
		await altN(makeCtx(repo, async (_title, opts) => opts[1])).catch(() => {});
		assert.equal(readSpawnCwd(), repo);

		// 4. Drifted primary repo -> Start fresh worktree from main creates marked auto-worktree with clean status.
		writeFileSync(logPath, "");
		await altN(makeCtx(repo, async (_title, opts) => opts[0])).catch(() => {});
		const createdWt = readSpawnCwd();
		assert.ok(createdWt);
		assert.match(createdWt, /\/\.worktrees\/chat-[0-9a-f]{6}$/);
		const createdInfo = inspectGitCheckout(createdWt);
		assert.ok(createdInfo?.isLinkedWorktree);
		assert.match(createdInfo.branch ?? "", /^wt\/chat-[0-9a-f]{6}$/);
		assert.equal(existsSync(join(createdInfo.gitDir, AUTO_WORKTREE_MARKER)), true);
		assert.equal(gitRun(repo, "status", "--porcelain"), "");
		assert.equal(gitRun(createdWt, "rev-parse", "HEAD"), gitRun(repo, "rev-parse", "main"));

		// 5. Unborn 0-commit repo opens straight in repo without prompt.
		const unborn = join(root, "unborn");
		mkdirSync(unborn, { recursive: true });
		gitRun(unborn, "init", "-b", "main");
		writeFileSync(logPath, "");
		let unbornSelects = 0;
		await altN(
			makeCtx(unborn, async () => {
				unbornSelects += 1;
				return undefined;
			}),
		).catch(() => {});
		assert.equal(unbornSelects, 0);
		assert.equal(readSpawnCwd(), unborn);
	} finally {
		if (origAgent === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = origAgent;
		if (origTmux === undefined) delete process.env.TMUX;
		else process.env.TMUX = origTmux;
		if (origPane === undefined) delete process.env.TMUX_PANE;
		else process.env.TMUX_PANE = origPane;
		if (origPath === undefined) delete process.env.PATH;
		else process.env.PATH = origPath;
		if (origReady === undefined) delete process.env.PI_MUX_READY_FILE;
		else process.env.PI_MUX_READY_FILE = origReady;
		rmSync(root, { recursive: true, force: true });
	}
});

test("untouched auto-worktree cleanup removes clean empty sessions and protects dirty, committed, occupied, and manual worktrees", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-wt-cleanup-"));
	try {
		const repo = initTempGitRepo(root, "repo", "main");
		const workerPath = new URL("../cleanup-worker.mjs", import.meta.url).pathname;

		// 1. closeBackgroundLiveSession removes untouched unflushed auto-worktree and wt/* branch.
		const auto1 = await createAutoWorktreeFromDefaultBranch(repo, "main");
		assert.equal(existsSync(auto1.worktreePath), true);
		const closeRes = await closeBackgroundLiveSession({
			sessionFile: join(root, "never-flushed.jsonl"),
			paneId: "%10",
			readLiveHeartbeats: () => [
				{
					paneId: "%10",
					sessionFile: join(root, "never-flushed.jsonl"),
					cwd: auto1.worktreePath,
					pid: 424242,
					owner: "%10",
					busy: false,
				},
			],
			listPoolPanes: () => new Set(),
			killPoolPane: () => true,
			isPidAlive: () => false,
			verifyPidIdentity: () => true,
			signalPid: () => {},
			unlinkHeartbeat: () => {},
		});
		assert.equal(closeRes.ok, true);
		assert.equal(existsSync(auto1.worktreePath), false);
		assert.equal(gitRun(repo, "branch", "--list", auto1.branchName), "");

		// 2. cleanup-worker removes untouched setup-only auto-worktree.
		const auto2 = await createAutoWorktreeFromDefaultBranch(repo, "main");
		const setupOnlyFile = join(root, "setup-only.jsonl");
		writeFileSync(
			setupOnlyFile,
			`${JSON.stringify({ type: "session", version: 3, id: "s2", cwd: auto2.worktreePath })}\n${JSON.stringify({ type: "model_change", id: "m2", model: "x" })}\n`,
		);
		await execFileAsync(
			process.execPath,
			[
				workerPath,
				JSON.stringify({
					oldPid: 999999,
					oldPaneId: "%11",
					heartbeatPath: join(root, "hb-11.json"),
					op: "close",
					sessionFile: setupOnlyFile,
					cwd: auto2.worktreePath,
					heartbeatsDir: join(root, "hbs-empty"),
					sessionUntouched: true,
					skipIdentityCheck: true,
				}),
			],
			{ timeout: 10_000 },
		);
		assert.equal(existsSync(setupOnlyFile), false);
		assert.equal(existsSync(auto2.worktreePath), false);
		assert.equal(gitRun(repo, "branch", "--list", auto2.branchName), "");

		// 3. Guards preserve untracked, modified, committed, occupied, and manual worktrees.
		const autoUntracked = await createAutoWorktreeFromDefaultBranch(repo, "main");
		writeFileSync(join(autoUntracked.worktreePath, "scratch.txt"), "keep\n");
		assert.equal(tryCleanupUntouchedAutoWorktree(autoUntracked.worktreePath), false);
		assert.equal(existsSync(autoUntracked.worktreePath), true);

		const autoDirty = await createAutoWorktreeFromDefaultBranch(repo, "main");
		writeFileSync(join(autoDirty.worktreePath, "README.md"), "# edited\n");
		assert.equal(tryCleanupUntouchedAutoWorktree(autoDirty.worktreePath), false);
		assert.equal(existsSync(autoDirty.worktreePath), true);

		const autoCommitted = await createAutoWorktreeFromDefaultBranch(repo, "main");
		writeFileSync(join(autoCommitted.worktreePath, "feat.txt"), "commit me\n");
		gitRun(autoCommitted.worktreePath, "add", ".");
		gitRun(autoCommitted.worktreePath, "commit", "-m", "feat");
		assert.equal(tryCleanupUntouchedAutoWorktree(autoCommitted.worktreePath), false);
		assert.equal(existsSync(autoCommitted.worktreePath), true);

		const autoOccupied = await createAutoWorktreeFromDefaultBranch(repo, "main");
		assert.equal(
			tryCleanupUntouchedAutoWorktree(autoOccupied.worktreePath, [join(autoOccupied.worktreePath, "packages")]),
			false,
		);
		assert.equal(existsSync(autoOccupied.worktreePath), true);
		// Verify cleanup succeeds once no pane remains.
		assert.equal(tryCleanupUntouchedAutoWorktree(autoOccupied.worktreePath, []), true);
		assert.equal(existsSync(autoOccupied.worktreePath), false);

		const manualWt = join(repo, ".worktrees", "manual");
		gitRun(repo, "worktree", "add", "-b", "feat/manual", manualWt, "main");
		assert.equal(tryCleanupUntouchedAutoWorktree(manualWt, []), false);
		assert.equal(existsSync(manualWt), true);

		// Switched branch inside auto-worktree with identical HEAD must be preserved.
		const autoSwitched = await createAutoWorktreeFromDefaultBranch(repo, "main");
		gitRun(autoSwitched.worktreePath, "checkout", "-b", "feat/renamed");
		assert.equal(tryCleanupUntouchedAutoWorktree(autoSwitched.worktreePath, []), false);
		assert.equal(existsSync(autoSwitched.worktreePath), true);

		// Symlinked root with active pane sitting in a deleted subdir must preserve worktree, and empty .worktrees removes cleanly once free.
		const linkBase = join(root, "sym-root");
		symlinkSync(repo, linkBase);
		const autoSym = await createAutoWorktreeFromDefaultBranch(repo, "main");
		const wtName = autoSym.worktreePath.split("/").pop();
		const occupiedDeletedSub = join(linkBase, ".worktrees", wtName, "deleted-sub");
		assert.equal(tryCleanupUntouchedAutoWorktree(autoSym.worktreePath, [occupiedDeletedSub]), false);
		assert.equal(existsSync(autoSym.worktreePath), true);
		assert.equal(tryCleanupUntouchedAutoWorktree(autoSym.worktreePath, []), true);
		assert.equal(existsSync(autoSym.worktreePath), false);

		// Packaged node_modules worker test proves cleanup-worker.mjs avoids ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING.
		const pkgDir = join(root, "node_modules", "pkg");
		mkdirSync(pkgDir, { recursive: true });
		copyFileSync(workerPath, join(pkgDir, "cleanup-worker.mjs"));
		copyFileSync(new URL("../worktree-core.mjs", import.meta.url).pathname, join(pkgDir, "worktree-core.mjs"));
		const autoPackaged = await createAutoWorktreeFromDefaultBranch(repo, "main");
		await execFileAsync(
			process.execPath,
			[
				join(pkgDir, "cleanup-worker.mjs"),
				JSON.stringify({
					oldPid: 999999,
					oldPaneId: "%88",
					heartbeatPath: join(root, "hb-88.json"),
					op: "close",
					cwd: autoPackaged.worktreePath,
					heartbeatsDir: join(root, "hbs-empty"),
					sessionUntouched: true,
					skipIdentityCheck: true,
				}),
			],
			{ timeout: 10_000 },
		);
		assert.equal(existsSync(autoPackaged.worktreePath), false);
		assert.equal(gitRun(repo, "branch", "--list", autoPackaged.branchName), "");
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("Alt+N rolls back a newly created auto-worktree when spawn fails or cancels", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-altn-rollback-"));
	const agentDir = join(root, "agent");
	const binDir = join(root, "bin");
	mkdirSync(agentDir, { recursive: true });
	mkdirSync(binDir, { recursive: true });
	const fakeTmux = join(binDir, "tmux");
	writeFileSync(
		fakeTmux,
		`#!/usr/bin/env node
process.stderr.write("tmux boom\\n");
process.exit(1);
`,
	);
	chmodSync(fakeTmux, 0o755);

	const origAgent = process.env.PI_CODING_AGENT_DIR;
	const origTmux = process.env.TMUX;
	const origPane = process.env.TMUX_PANE;
	const origPath = process.env.PATH;
	process.env.PI_CODING_AGENT_DIR = agentDir;
	process.env.TMUX = "/tmp/fake-tmux,1,0";
	process.env.TMUX_PANE = "%1";
	process.env.PATH = `${binDir}:${origPath ?? ""}`;

	try {
		const repo = initTempGitRepo(root, "proj", "main");
		gitRun(repo, "checkout", "-b", "feat/drifted");

		const shortcuts = new Map();
		const notifications = [];
		sessionMuxExtension({
			on() {},
			registerCommand() {},
			registerShortcut(key, opts) {
				shortcuts.set(key, opts.handler);
			},
			setSessionName() {},
			sendUserMessage() {},
			events: { on: () => () => {}, emit: () => {} },
		});
		const altN = shortcuts.get("alt+n");
		assert.ok(altN);
		await altN({
			mode: "tui",
			hasUI: true,
			cwd: repo,
			isIdle: () => true,
			sessionManager: {
				getSessionFile: () => undefined,
				getSessionDir: () => join(agentDir, "sessions", "default"),
				getSessionName: () => undefined,
				getBranch: () => [],
				getHeader: () => null,
			},
			ui: {
				theme: { appearance: "dark" },
				notify(msg, level) {
					notifications.push({ msg, level });
				},
				select: async (_title, opts) => opts[0],
			},
		});
		assert.equal(existsSync(join(repo, ".worktrees")), false);
		assert.equal(gitRun(repo, "branch", "--list", "wt/*"), "");
		assert.ok(notifications.some((n) => n.level === "error"));
	} finally {
		if (origAgent === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = origAgent;
		if (origTmux === undefined) delete process.env.TMUX;
		else process.env.TMUX = origTmux;
		if (origPane === undefined) delete process.env.TMUX_PANE;
		else process.env.TMUX_PANE = origPane;
		if (origPath === undefined) delete process.env.PATH;
		else process.env.PATH = origPath;
		rmSync(root, { recursive: true, force: true });
	}
});

test("buildGroupedOrder labels linked worktrees under parent repo without false disambiguation", () => {
	const root = mkdtempSync(join(tmpdir(), "smux-wt-sidebar-"));
	try {
		const repoA = initTempGitRepo(join(root, "work"), "app", "main");
		const repoAWt = join(repoA, ".worktrees", "feat-auth");
		gitRun(repoA, "worktree", "add", "-b", "feat/auth", repoAWt, "main");

		const singleRepo = buildGroupedOrder(
			[
				{
					paneId: "%1",
					sessionFile: "/s1.jsonl",
					cwd: repoA,
					title: "Main",
					isCurrent: true,
					isBusy: false,
					inPool: false,
				},
				{
					paneId: "%2",
					sessionFile: "/s2.jsonl",
					cwd: repoAWt,
					title: "Auth",
					isCurrent: false,
					isBusy: false,
					inPool: true,
				},
			],
			root,
		);
		assert.deepEqual(
			singleRepo.groups.map((g) => g.label),
			["app", "app ⎇ feat-auth"],
		);

		const repoB = initTempGitRepo(join(root, "personal"), "app", "main");
		const multiRepo = buildGroupedOrder(
			[
				{
					paneId: "%1",
					sessionFile: "/s1.jsonl",
					cwd: repoA,
					title: "Work",
					isCurrent: true,
					isBusy: false,
					inPool: false,
				},
				{
					paneId: "%2",
					sessionFile: "/s2.jsonl",
					cwd: repoAWt,
					title: "Auth",
					isCurrent: false,
					isBusy: false,
					inPool: true,
				},
				{
					paneId: "%3",
					sessionFile: "/s3.jsonl",
					cwd: repoB,
					title: "Personal",
					isCurrent: false,
					isBusy: false,
					inPool: true,
				},
			],
			root,
		);
		assert.deepEqual(
			multiRepo.groups.map((g) => g.label),
			["work/app", "work/app ⎇ feat-auth", "personal/app"],
		);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("OpenedSessionsSidebar idle livePollMs drops dead PID rows without polling progress on unchanged ticks, and clears on pause/dispose", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-live-poll-"));
	try {
		const f1 = join(root, "s1.jsonl");
		const f2 = join(root, "s2.jsonl");
		writeFileSync(f1, `${JSON.stringify({ type: "session", version: 3, id: "s1", cwd: root })}\n`);
		writeFileSync(f2, `${JSON.stringify({ type: "session", version: 3, id: "s2", cwd: root })}\n`);
		let secondAlive = true;
		let batchCalls = 0;
		const cache = {
			getBatch: async () => {
				batchCalls += 1;
				return {};
			},
			clear() {},
			dispose() {},
		};
		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(90, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: root,
			currentSessionFile: f1,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({
				live: secondAlive
					? [
							{
								paneId: "%1",
								sessionFile: f1,
								cwd: root,
								pid: process.pid,
								owner: "%1",
								busy: false,
								label: "One",
							},
							{ paneId: "%2", sessionFile: f2, cwd: root, pid: 999999, owner: "%2", busy: false, label: "Two" },
						]
					: [
							{
								paneId: "%1",
								sessionFile: f1,
								cwd: root,
								pid: process.pid,
								owner: "%1",
								busy: false,
								label: "One",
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
			homeDir: root,
			livePollMs: 35,
		});
		assert.equal(sidebar.hasLivePollTimer, true);
		assert.equal(sidebar.items.length, 2);

		// Allow initial progress call to settle, then verify unchanged live polls stay quiet.
		await new Promise((r) => setTimeout(r, 120));
		const stableBatchCalls = batchCalls;
		await new Promise((r) => setTimeout(r, 120));
		assert.equal(batchCalls, stableBatchCalls);

		// External dead-PID removal happens automatically without user input.
		secondAlive = false;
		await new Promise((r) => setTimeout(r, 120));
		assert.equal(sidebar.items.length, 1);
		assert.equal(sidebar.items[0]?.sessionFile, f1);

		sidebar.setPaused(true);
		assert.equal(sidebar.hasLivePollTimer, false);
		sidebar.setPaused(false);
		assert.equal(sidebar.hasLivePollTimer, true);
		sidebar.dispose();
		assert.equal(sidebar.hasLivePollTimer, false);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("OpenedSessionsSidebar prunes closed targets from pending confirm and SessionMuxPicker syncs external archives", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-confirm-prune-"));
	try {
		const f1 = join(root, "s1.jsonl");
		const f2 = join(root, "s2.jsonl");
		writeFileSync(f1, `${JSON.stringify({ type: "session", version: 3, id: "s1", cwd: root })}\n`);
		writeFileSync(f2, `${JSON.stringify({ type: "session", version: 3, id: "s2", cwd: root })}\n`);
		let live = [
			{ paneId: "%1", sessionFile: f1, cwd: root, pid: process.pid, owner: "%1", busy: false, label: "One" },
			{ paneId: "%2", sessionFile: f2, cwd: root, pid: process.pid, owner: "%2", busy: true, label: "Two" },
		];
		const closedFiles = [];
		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(90, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: root,
			currentSessionFile: f1,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live, poolPanes: new Set(["%2"]) }),
			onSwitch: () => {},
			onClose: async (it) => {
				closedFiles.push(it.sessionFile);
				return { ok: true };
			},
			onArchive: async () => ({ ok: true }),
			onDelete: async () => ({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			homeDir: root,
			disableTimers: true,
		});
		sidebar.setFocused(true);
		sidebar.handleInput("j"); // select Two
		sidebar.handleInput("x"); // open confirm dialog for busy Two
		assert.match(stripAnsi(sidebar.render(30).join("\n")), /Stop "Two"\?/);

		// Two closes externally before user presses y.
		live = [live[0]];
		assert.equal(sidebar.refresh(), true);
		assert.doesNotMatch(stripAnsi(sidebar.render(30).join("\n")), /Stop "Two"\?/);
		sidebar.handleInput("y");
		assert.deepEqual(closedFiles, []);
		sidebar.dispose();

		const archived = new Set();
		const picker = new SessionMuxPicker({
			tui: makeFakeTui(120, 30),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: root,
			currentSessionFile: f1,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live, poolPanes: new Set() }),
			loadSavedSessions: async () => [
				{
					path: f2,
					id: "s2",
					cwd: root,
					name: "Two",
					created: new Date(),
					modified: new Date(),
					messageCount: 1,
					firstMessage: "Two",
				},
			],
			loadArchivedFiles: () => archived,
			onRename: () => {},
			onDone: () => {},
			homeDir: root,
			disableTimers: true,
		});
		await new Promise((r) => setTimeout(r, 40));
		assert.match(stripAnsi(picker.render(120).join("\n")), /Two/);
		archived.add(f2);
		picker.refreshFromExternal();
		await new Promise((r) => setTimeout(r, 40));
		assert.doesNotMatch(stripAnsi(picker.render(120).join("\n")), /\bTwo\b/);
		picker.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("OpenedSessionsSidebar and SessionMuxPicker stop spinner timers when all sessions are idle and start on busy", () => {
	withHermeticEnv(({ root }) => {
		let busy = false;
		const loadLive = () => ({
			live: [
				{
					paneId: "%1",
					sessionFile: join(root, "s.jsonl"),
					cwd: root,
					pid: process.pid,
					owner: "%1",
					busy,
				},
			],
			poolPanes: new Set(),
		});

		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(140, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: root,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive,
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
		assert.equal(sidebar.hasSpinnerTimer, false);

		busy = true;
		sidebar.refresh();
		assert.equal(sidebar.hasSpinnerTimer, true);

		busy = false;
		sidebar.refresh();
		assert.equal(sidebar.hasSpinnerTimer, false);
		sidebar.dispose();

		const picker = new SessionMuxPicker({
			tui: makeFakeTui(140, 28),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: root,
			inTmux: true,
			initialSavedSessions: [],
			progressCache: new SessionProgressCache(),
			loadLive,
			loadSavedSessions: async () => [],
			onRename: () => {},
			onArchiveChange: () => {},
			onCloseSession: async () => ({ ok: true }),
			onDeleteSession: async () => ({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" }),
			onDone: () => {},
			homeDir: root,
		});
		assert.equal(picker.hasSpinnerTimer, false);
		picker.dispose();
	});
});

test("inspectHeartbeats reports stale status and prunes dead stale files in one pass", () => {
	const root = mkdtempSync(join(tmpdir(), "smux-inspect-hb-"));
	try {
		const freshFile = heartbeatFilePath(root, "%1");
		const staleFile = heartbeatFilePath(root, "%2");
		const nowMs = Date.now();
		writeFileSync(
			freshFile,
			JSON.stringify({
				paneId: "%1",
				sessionFile: join(root, "a.jsonl"),
				cwd: root,
				pid: process.pid,
				owner: "%1",
				busy: false,
			}),
		);
		writeFileSync(
			staleFile,
			JSON.stringify({
				paneId: "%2",
				sessionFile: join(root, "b.jsonl"),
				cwd: root,
				pid: process.pid,
				owner: "%1",
				busy: false,
			}),
		);
		const oldDate = new Date(nowMs - 60_000);
		utimesSync(staleFile, oldDate, oldDate);

		const res = inspectHeartbeats({ dir: root, nowMs });
		assert.equal(res.hadStale, true);
		assert.equal(res.live.length, 1);
		assert.equal(res.live[0].paneId, "%1");
		assert.equal(existsSync(staleFile), false);

		const second = inspectHeartbeats({ dir: root, nowMs });
		assert.equal(second.hadStale, false);
		assert.equal(second.live.length, 1);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("runner.mjs unlinks own heartbeat and writes swap-seq on SIGHUP and _pi-mux pool exit", async () => {
	const runnerPath = new URL("../runner.mjs", import.meta.url).pathname;

	const runCase = async (mode) => {
		const root = mkdtempSync(join(tmpdir(), `smux-runner-${mode}-`));
		try {
			const binDir = join(root, "bin");
			const hbDir = join(root, "mux", "heartbeats");
			mkdirSync(binDir, { recursive: true });
			mkdirSync(hbDir, { recursive: true });
			const fakeTmux = join(binDir, "tmux");
			writeFileSync(
				fakeTmux,
				`#!/usr/bin/env bash
if [[ "$*" == *"display-message"* ]]; then
  echo "_pi-mux"
  exit 0
fi
exit 0
`,
			);
			chmodSync(fakeTmux, 0o755);
			const readyFile = join(root, "child-ready");
			const hbFile = heartbeatFilePath(hbDir, "%42");
			const childScript =
				mode === "sighup"
					? `import { writeFileSync } from "node:fs"; writeFileSync(${JSON.stringify(hbFile)}, JSON.stringify({ paneId: "%42", sessionFile: "/tmp/a.jsonl", cwd: ${JSON.stringify(root)}, pid: process.pid, owner: "%42", busy: false })); writeFileSync(${JSON.stringify(readyFile)}, String(process.pid)); setInterval(() => {}, 1000);`
					: `import { writeFileSync } from "node:fs"; writeFileSync(${JSON.stringify(hbFile)}, JSON.stringify({ paneId: "%42", sessionFile: "/tmp/a.jsonl", cwd: ${JSON.stringify(root)}, pid: process.pid, owner: "%42", busy: false })); process.exit(0);`;

			const proc = spawn(process.execPath, [runnerPath, process.execPath, "-e", childScript], {
				env: {
					...process.env,
					PI_CODING_AGENT_DIR: root,
					PI_MUX_AGENT_DIR: root,
					TMUX_PANE: "%42",
					PATH: `${binDir}:${process.env.PATH ?? ""}`,
				},
				stdio: "ignore",
			});

			if (mode === "sighup") {
				const deadline = Date.now() + 3000;
				while (!existsSync(readyFile) && Date.now() < deadline) {
					await new Promise((r) => setTimeout(r, 20));
				}
				assert.equal(existsSync(readyFile), true);
				proc.kill("SIGHUP");
			}

			await new Promise((resolve) => proc.on("exit", resolve));
			assert.equal(existsSync(hbFile), false);
			const swapSeqPath = join(root, "mux", "swap-seq");
			assert.equal(existsSync(swapSeqPath), true);
			assert.match(readFileSync(swapSeqPath, "utf8").trim(), /^\d+$/);
		} finally {
			rmSync(root, { recursive: true, force: true });
		}
	};

	await runCase("sighup");
	await runCase("pool-exit");
});

test("session-mux trailing tmux refresh latch reruns overlapping refresh to pick up latest pane", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-refresh-latch-"));
	const origAgentDir = process.env.PI_CODING_AGENT_DIR;
	const origTmux = process.env.TMUX;
	const origPane = process.env.TMUX_PANE;
	const origPath = process.env.PATH;
	try {
		const binDir = join(root, "bin");
		const hbDir = join(root, "mux", "heartbeats");
		mkdirSync(binDir, { recursive: true });
		mkdirSync(hbDir, { recursive: true });
		const f1 = join(root, "s1.jsonl");
		const f2 = join(root, "s2.jsonl");
		const f3 = join(root, "s3.jsonl");
		for (const f of [f1, f2, f3]) {
			writeFileSync(f, `${JSON.stringify({ type: "session", version: 3, id: f, cwd: root })}\n`);
		}
		writeFileSync(
			heartbeatFilePath(hbDir, "%1"),
			JSON.stringify({
				paneId: "%1",
				sessionFile: f1,
				cwd: root,
				pid: process.pid,
				owner: "%1",
				busy: false,
				label: "One",
			}),
		);
		writeFileSync(
			heartbeatFilePath(hbDir, "%2"),
			JSON.stringify({
				paneId: "%2",
				sessionFile: f2,
				cwd: root,
				pid: process.pid,
				owner: "%2",
				busy: false,
				label: "Two",
			}),
		);
		const counterFile = join(root, "list-all-count");
		const logFile = join(root, "tmux.log");
		const fakeTmux = join(binDir, "tmux");
		writeFileSync(
			fakeTmux,
			`#!/usr/bin/env bash
echo "$*" >> ${JSON.stringify(logFile)}
if [[ "$*" == *"display-message"* ]]; then
  printf "main\\t1\\t1\\t1\\n"
  exit 0
fi
if [[ "$*" == *"list-panes -a"* ]]; then
  c=0
  [[ -f ${JSON.stringify(counterFile)} ]] && c=$(cat ${JSON.stringify(counterFile)})
  c=$((c + 1))
  echo "$c" > ${JSON.stringify(counterFile)}
  sleep 0.12
  if [[ "$c" -eq 1 ]]; then
    printf "%%1\\n%%2\\n"
  else
    printf "%%1\\n%%2\\n%%3\\n"
  fi
  exit 0
fi
if [[ "$*" == *"list-panes -s"* ]]; then
  sleep 0.12
  printf "%%2\\n"
  exit 0
fi
exit 0
`,
		);
		chmodSync(fakeTmux, 0o755);

		process.env.PI_CODING_AGENT_DIR = root;
		process.env.TMUX = "/tmp/fake,1,0";
		process.env.TMUX_PANE = "%1";
		process.env.PATH = `${binDir}:${origPath ?? ""}`;

		const handlers = new Map();
		const mockTui = new TuiAltScreen(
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
		const centerDoc = new Container();
		centerDoc.addChild(new Text("CENTER", 0, 0));
		mockTui.setLayoutRoot(centerDoc);
		mockTui.start();
		setActiveTui(mockTui);
		let termHandler = null;
		const pi = {
			on(name, fn) {
				handlers.set(name, fn);
			},
			registerCommand() {},
			registerShortcut() {},
			events: { on: () => () => {}, emit: () => {} },
			sendUserMessage() {},
			setSessionName() {},
		};
		sessionMuxExtension(pi);
		const ctx = {
			mode: "tui",
			hasUI: true,
			cwd: root,
			isIdle: () => true,
			sessionManager: {
				getSessionFile: () => f1,
				getSessionName: () => "One",
				getBranch: () => [],
				getHeader: () => ({ type: "session", id: "s1", cwd: root }),
				getSessionDir: () => root,
			},
			ui: {
				theme: { appearance: "dark" },
				setStatus() {},
				notify() {},
				onTerminalInput(fn) {
					termHandler = fn;
					return () => {
						termHandler = null;
					};
				},
			},
		};
		handlers.get("session_start")(undefined, ctx);
		await new Promise((r) => setTimeout(r, 40));

		// Trigger first refresh via focus-in while fake tmux sleeps 120 ms, then add %3 and trigger second overlapping refresh.
		assert.equal(typeof termHandler, "function");
		termHandler("\x1b[I");
		await new Promise((r) => setTimeout(r, 30));
		writeFileSync(
			heartbeatFilePath(hbDir, "%3"),
			JSON.stringify({
				paneId: "%3",
				sessionFile: f3,
				cwd: root,
				pid: process.pid,
				owner: "%3",
				busy: false,
				label: "Three",
			}),
		);
		termHandler("\x1b[I");

		const deadline = Date.now() + 2000;
		while (Date.now() < deadline) {
			const count = existsSync(counterFile) ? Number.parseInt(readFileSync(counterFile, "utf8").trim(), 10) : 0;
			if (count >= 2) break;
			await new Promise((r) => setTimeout(r, 25));
		}
		const finalCount = existsSync(counterFile) ? Number.parseInt(readFileSync(counterFile, "utf8").trim(), 10) : 0;
		assert.ok(finalCount >= 2, `expected trailing tmux refresh to run >= 2 times, got ${finalCount}`);
		await new Promise((r) => setTimeout(r, 50));
		assert.match(stripAnsi(mockTui.render(100).join("\n")), /Three/);
		handlers.get("session_shutdown")?.({ reason: "quit" }, ctx);
		mockTui.stop();
	} finally {
		setActiveTui(null);
		if (origAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = origAgentDir;
		if (origTmux === undefined) delete process.env.TMUX;
		else process.env.TMUX = origTmux;
		if (origPane === undefined) delete process.env.TMUX_PANE;
		else process.env.TMUX_PANE = origPane;
		if (origPath === undefined) delete process.env.PATH;
		else process.env.PATH = origPath;
		rmSync(root, { recursive: true, force: true });
	}
});

test("OpenedSessionsSidebar renders flush-left spaced cards with wrapped titles, dedicated info rows, and card gaps", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-sb-density-"));
	try {
		const repo = initTempGitRepo(root, "demo", "main");
		const f1 = join(repo, "s1.jsonl");
		const f2 = join(repo, "s2.jsonl");
		const f3 = join(repo, "s3.jsonl");
		for (const f of [f1, f2, f3]) {
			writeFileSync(f, `${JSON.stringify({ type: "session", version: 3, id: f, cwd: repo })}\n`);
		}
		const cache = {
			getBatch: async () => ({
				[f1]: {
					cid: "11111111-1111-4111-8111-111111111111",
					status: "done",
					goal: "Hidden goal",
					steps: [],
					stepsFromPrevTurn: false,
					doneCount: 0,
					totalCount: 0,
					activeStepText: "",
					pill: "",
					outcomeKind: "needs_input",
					outcomeLabel: "needs input",
					outcomeSummary: "Hidden question snippet",
					topicsSummary: "",
					editedCount: 1,
					diagErrors: 0,
				},
				[f2]: {
					cid: "22222222-2222-4222-8222-222222222222",
					status: "done",
					goal: "Hidden idle goal",
					steps: [],
					stepsFromPrevTurn: false,
					doneCount: 0,
					totalCount: 0,
					activeStepText: "",
					pill: "",
					outcomeKind: "clear",
					outcomeLabel: "clear",
					outcomeSummary: "Hidden done summary",
					topicsSummary: "",
					editedCount: 3,
					diagErrors: 0,
				},
				[f3]: {
					cid: "33333333-3333-4333-8333-333333333333",
					status: "working",
					goal: "Fix heartbeat timer",
					steps: [],
					stepsFromPrevTurn: false,
					doneCount: 1,
					totalCount: 3,
					activeStepText: "Add debounce guard",
					pill: "1/3",
					outcomeKind: "",
					outcomeLabel: "",
					outcomeSummary: "",
					topicsSummary: "",
					editedCount: 2,
					diagErrors: 1,
				},
			}),
			clear() {},
			dispose() {},
		};
		const liveRows = [
			{
				paneId: "%1",
				sessionFile: f1,
				cwd: repo,
				pid: process.pid,
				owner: "%1",
				busy: false,
				label: "Refactor opened sessions sidebar to clean spaced cards",
			},
			{
				paneId: "%2",
				sessionFile: f2,
				cwd: repo,
				pid: process.pid,
				owner: "%1",
				busy: false,
				label: "Audit OAuth refresh token rotation across mobile clients",
			},
			{
				paneId: "%3",
				sessionFile: f3,
				cwd: repo,
				pid: process.pid,
				owner: "%1",
				busy: true,
				label: "Heartbeat settle timer fix across panes",
			},
		];
		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(120, 36),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: repo,
			currentSessionFile: f1,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({ live: liveRows, poolPanes: new Set(["%2", "%3"]) }),
			onSwitch: () => {},
			onClose: async () => ({ ok: true }),
			onArchive: async () => ({ ok: true }),
			onDelete: async () => ({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			homeDir: root,
			disableTimers: true,
		});
		await new Promise((r) => setTimeout(r, 30));

		// At 36 rows: folder + numbers sit flush at column 0, wrapped titles occupy up to 2 lines, info row sits below, and blank spacers separate cards.
		const lines36 = sidebar.render(34);
		assert.equal(lines36.length, 36);
		for (const l of lines36) assert.equal(visibleWidth(l), 34);
		const plain36 = lines36.map(stripAnsi);
		assert.match(plain36[2], /^demo\s+│$/);

		const idx1 = plain36.findIndex((l) => l.includes("Refactor opened sessions"));
		assert.equal(idx1, 3);
		assert.match(plain36[idx1], /^▌1\s+Refactor opened sessions\s{2,}× │$/);
		assert.doesNotMatch(plain36[idx1], /…/);
		assert.match(plain36[idx1 + 1], /^▌ {2}sidebar to clean spaced cards\s+│$/);
		assert.match(plain36[idx1 + 2], /^▌\s+\? need input │$/);
		assert.doesNotMatch(plain36[idx1 + 2], /Hidden/);
		assert.match(plain36[idx1 + 3], /^\s+│$/);

		const idx2 = plain36.findIndex((l) => l.includes("Audit OAuth refresh token"));
		assert.equal(idx2, idx1 + 4);
		assert.match(plain36[idx2], /^ 2\s+Audit OAuth refresh token\s{2,}× │$/);
		assert.match(plain36[idx2 + 1], /^ {3}rotation across mobile/);
		assert.doesNotMatch(plain36.slice(idx2, idx2 + 2).join("\n"), /Ready|Active session|finished|—|⎇|Hidden/);
		assert.match(plain36[idx2 + 2], /^\s+│$/);

		const idx3 = plain36.findIndex((l) => l.includes("Heartbeat settle timer"));
		assert.equal(idx3, idx2 + 3);
		assert.match(plain36[idx3], /^ 3\s+Heartbeat settle timer fix\s{2,}× │$/);
		assert.match(plain36[idx3 + 1], /^ {3}across panes\s+│$/);
		assert.match(plain36[idx3 + 2], /^ {3}▸ Add debounce guard\s{2,}1\/3 ⠋ │$/);
		assert.equal(lines36[idx3 + 2].includes("253;206;109"), true);
		assert.equal(lines36[idx3 + 2].includes("255;228;95"), false);

		// Pressing z while focused leaves layout unchanged.
		sidebar.setFocused(true);
		const focusedBeforeZ = sidebar.render(34).map(stripAnsi);
		sidebar.handleInput("z");
		assert.deepEqual(sidebar.render(34).map(stripAnsi), focusedBeforeZ);

		// Shorter 24-row terminal uses the same flush-left spaced layout.
		const shortSidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(120, 24),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: repo,
			currentSessionFile: f1,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({ live: liveRows, poolPanes: new Set(["%2", "%3"]) }),
			onSwitch: () => {},
			onClose: async () => ({ ok: true }),
			onArchive: async () => ({ ok: true }),
			onDelete: async () => ({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			homeDir: root,
			disableTimers: true,
		});
		await new Promise((r) => setTimeout(r, 30));
		const lines24 = shortSidebar.render(34);
		assert.equal(lines24.length, 24);
		for (const l of lines24) assert.equal(visibleWidth(l), 34);
		const plain24 = lines24.map(stripAnsi);
		const sIdx3 = plain24.findIndex((l) => l.includes("Heartbeat settle timer"));
		assert.ok(sIdx3 >= 0);
		assert.match(plain24[sIdx3 + 1], /^ {3}across panes\s+│$/);
		assert.match(plain24[sIdx3 + 2], /^ {3}▸ Add debounce guard\s{2,}1\/3 ⠋ │$/);

		shortSidebar.dispose();
		sidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("OpenedSessionsSidebar collapses linked worktrees under one repo header and omits worktree and branch labels", () => {
	const root = mkdtempSync(join(tmpdir(), "smux-sb-wt-collapse-"));
	try {
		const repo = initTempGitRepo(root, "app", "main");
		const wtAuth = join(repo, ".worktrees", "feat-auth");
		const wtPoll = join(repo, ".worktrees", "fix-poll");
		gitRun(repo, "worktree", "add", "-b", "feat/auth", wtAuth, "main");
		gitRun(repo, "worktree", "add", "-b", "fix/poll", wtPoll, "main");

		const fMain = join(repo, "m.jsonl");
		const fAuth = join(wtAuth, "a.jsonl");
		const fPoll = join(wtPoll, "p.jsonl");
		for (const [f, cwd] of [
			[fMain, repo],
			[fAuth, wtAuth],
			[fPoll, wtPoll],
		]) {
			writeFileSync(f, `${JSON.stringify({ type: "session", version: 3, id: f, cwd })}\n`);
		}

		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(120, 36),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: repo,
			currentSessionFile: fMain,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({
				live: [
					{
						paneId: "%1",
						sessionFile: fMain,
						cwd: repo,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "Primary",
					},
					{
						paneId: "%2",
						sessionFile: fAuth,
						cwd: wtAuth,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "Auth",
					},
					{
						paneId: "%3",
						sessionFile: fPoll,
						cwd: wtPoll,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "Poll",
					},
				],
				poolPanes: new Set(["%2", "%3"]),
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

		const plain = sidebar.render(34).map(stripAnsi);
		const joined = plain.join("\n");
		const headerMatches = plain.filter((l) => /^app\s+│$/.test(l));
		assert.equal(headerMatches.length, 1);
		assert.equal(joined.includes("⎇"), false);
		assert.doesNotMatch(joined, /feat-auth|fix-poll|feat\/auth|fix\/poll|\bmain\b/);

		// buildGroupedOrder preserves exported per-worktree labels for Alt+J/Alt+K callers
		const grouped = buildGroupedOrder(sidebar.items, root);
		assert.deepEqual(
			grouped.groups.map((g) => g.label),
			["app", "app ⎇ feat-auth", "app ⎇ fix-poll"],
		);
		sidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("OpenedSessionsSidebar renders 0-step need input, blocked, unverified, active step, finished states, and diag errors via brain-worker without ctx/model/mode badges", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-sb-outcomes-"));
	const home = join(root, "home");
	const appData = join(home, ".gemini", "antigravity-cli");
	const diagPending = join(home, ".agents", "diagnostics", "pending");
	const dir = join(home, "proj");
	mkdirSync(diagPending, { recursive: true });
	mkdirSync(dir, { recursive: true });
	try {
		const cids = {
			ask0: "a1111111-1111-4111-8111-111111111111",
			blocked: "b2222222-2222-4222-8222-222222222222",
			unverified: "c3333333-3333-4333-8333-333333333333",
			working: "d4444444-4444-4444-8444-444444444444",
			unread: "e5555555-5555-4555-8555-555555555555",
			viewed: "f6666666-6666-4666-8666-666666666666",
			nextStep: "17777777-7777-4777-8777-777777777777",
			optOffer: "28888888-8888-4888-8888-888888888888",
		};
		const writeBrain = (cid, rows, outcome = null) => {
			const b = join(appData, "brain", cid);
			mkdirSync(join(b, ".system_generated", "logs"), { recursive: true });
			mkdirSync(join(b, ".system_generated", "margin"), { recursive: true });
			writeFileSync(
				join(b, ".system_generated", "logs", "transcript.jsonl"),
				`${rows.map((r) => JSON.stringify(r)).join("\n")}\n`,
			);
			if (outcome) {
				writeFileSync(join(b, ".system_generated", "margin", "outcome.json"), JSON.stringify(outcome));
			}
		};

		// 0-step completed turn ending with a question -> ? need input
		writeBrain(cids.ask0, [
			{
				step_index: 1,
				type: "USER_INPUT",
				source: "USER_EXPLICIT",
				content:
					"Audit token expiry\n`Model Selection` changed setting `Model Selection` from None to Gemini 4 Carbon (High).",
			},
			{
				step_index: 2,
				type: "PLANNER_RESPONSE",
				status: "DONE",
				input_tokens: 42000,
				output_tokens: 100,
				tool_calls: [],
				content: "Should expired refresh tokens force sign-out?",
			},
		]);

		// Blocked turn with failing check + diagnostic error
		writeBrain(
			cids.blocked,
			[
				{ step_index: 1, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Run tests" },
				{
					step_index: 2,
					type: "PLANNER_RESPONSE",
					status: "ERROR",
					tool_calls: [{ name: "run_command", args: { CommandLine: "npm test" } }],
				},
				{
					step_index: 3,
					type: "PLANNER_RESPONSE",
					status: "DONE",
					tool_calls: [],
					content: "Tests failed on assertion mismatch.",
				},
			],
			{ userStep: 1, finalStep: 3, kind: "blocked", label: "blocked", summary: "Fix failing unit test" },
		);
		writeFileSync(
			join(diagPending, `${cids.blocked}.json`),
			JSON.stringify({ active_unfixed: [{ file: "auth.ts", checker: "tsc", summary: "Type error" }] }),
		);

		// Unverified edit turn
		writeBrain(cids.unverified, [
			{ step_index: 1, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Patch config" },
			{
				step_index: 2,
				type: "PLANNER_RESPONSE",
				status: "DONE",
				tool_calls: [{ name: "edit_file", args: { Path: "/tmp/cfg.ts" } }],
			},
			{
				step_index: 3,
				type: "PLANNER_RESPONSE",
				status: "DONE",
				tool_calls: [],
				content: "Updated config file.",
			},
		]);

		// Active working turn with 3/4 steps and live step
		writeBrain(cids.working, [
			{ step_index: 1, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Refactor sidebar" },
			{
				step_index: 2,
				type: "PLANNER_RESPONSE",
				status: "DONE",
				tool_calls: [
					{
						name: "update_steps",
						args: {
							steps: [
								{ title: "Scout files", status: "done" },
								{ title: "Update worker", status: "done" },
								{ title: "Build cards", status: "done" },
								{ title: "Write sidebar tests", status: "in_progress" },
							],
						},
					},
				],
			},
		]);

		// Unread finished & already viewed finished turns
		for (const cid of [cids.unread, cids.viewed]) {
			writeBrain(cid, [
				{ step_index: 1, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Ship fix" },
				{
					step_index: 2,
					type: "PLANNER_RESPONSE",
					status: "DONE",
					tool_calls: [],
					content: "All checks passed.",
				},
			]);
		}

		// Paused continuation turn (next_step) with unreadDone -> muted → next step (not green ✓ finished, not ? need input)
		writeBrain(cids.nextStep, [
			{ step_index: 1, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Run tmux suites" },
			{
				step_index: 2,
				type: "PLANNER_RESPONSE",
				status: "DONE",
				tool_calls: [],
				content: "Want me to continue testing the remaining tmux suites?",
			},
		]);

		// Completed turn with optional offer (clear) and unreadDone -> green ✓ finished
		writeBrain(cids.optOffer, [
			{ step_index: 1, type: "USER_INPUT", source: "USER_EXPLICIT", content: "Check bridge" },
			{
				step_index: 2,
				type: "PLANNER_RESPONSE",
				status: "DONE",
				tool_calls: [],
				content: '**TL;DR** — Bridge connected.\n\n**Next:** If you want, say "fix" to harden auto-reconnect.',
			},
		]);

		const makeSess = (name, cid) => {
			const p = join(root, name);
			writeFileSync(
				p,
				`${[
					JSON.stringify({ type: "session", version: 3, id: name, cwd: dir }),
					JSON.stringify({
						type: "message",
						message: { role: "assistant", provider: "antigravity", responseId: `${cid}/1.1`, stopReason: "stop" },
					}),
				].join("\n")}\n`,
			);
			return p;
		};
		const fAsk0 = makeSess("ask0.jsonl", cids.ask0);
		const fBlocked = makeSess("blocked.jsonl", cids.blocked);
		const fUnv = makeSess("unverified.jsonl", cids.unverified);
		const fWork = makeSess("working.jsonl", cids.working);
		const fUnread = makeSess("unread.jsonl", cids.unread);
		const fViewed = makeSess("viewed.jsonl", cids.viewed);
		const fNextStep = makeSess("nextstep.jsonl", cids.nextStep);
		const fOptOffer = makeSess("optoffer.jsonl", cids.optOffer);

		const cache = new SessionProgressCache();
		let nextStepUnread = true;
		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(120, 36),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dir,
			currentSessionFile: fAsk0,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({
				live: [
					{
						paneId: "%1",
						sessionFile: fAsk0,
						cwd: dir,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "Token Audit",
					},
					{
						paneId: "%2",
						sessionFile: fBlocked,
						cwd: dir,
						pid: process.pid,
						owner: "%1",
						busy: false,
						unreadDone: true,
						label: "Test Run",
					},
					{
						paneId: "%3",
						sessionFile: fUnv,
						cwd: dir,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "Config Patch",
					},
					{
						paneId: "%4",
						sessionFile: fWork,
						cwd: dir,
						pid: process.pid,
						owner: "%1",
						busy: true,
						label: "Sidebar Card",
					},
					{
						paneId: "%5",
						sessionFile: fUnread,
						cwd: dir,
						pid: process.pid,
						owner: "%1",
						busy: false,
						unreadDone: true,
						label: "Unread Fix",
					},
					{
						paneId: "%6",
						sessionFile: fViewed,
						cwd: dir,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "Viewed Fix",
					},
					{
						paneId: "%7",
						sessionFile: fNextStep,
						cwd: dir,
						pid: process.pid,
						owner: "%1",
						busy: false,
						unreadDone: nextStepUnread,
						label: "Continue Test",
					},
					{
						paneId: "%8",
						sessionFile: fOptOffer,
						cwd: dir,
						pid: process.pid,
						owner: "%1",
						busy: false,
						unreadDone: true,
						label: "Bridge Check",
					},
				],
				poolPanes: new Set(["%2", "%3", "%4", "%5", "%6", "%7", "%8"]),
			}),
			onSwitch: () => {},
			onClose: async () => ({ ok: true }),
			onArchive: async () => ({ ok: true }),
			onDelete: async () => ({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			appDataDirs: [appData],
			homeDir: home,
			disableTimers: true,
		});

		await new Promise((r) => setTimeout(r, 120));
		sidebar.refresh();
		await new Promise((r) => setTimeout(r, 80));

		const rawLines = sidebar.render(38);
		const plain = rawLines.map(stripAnsi);
		const joined = plain.join("\n");
		const card = (label) => {
			const i = plain.findIndex((l) => l.includes(label));
			assert.ok(i >= 0, `missing card ${label}`);
			return plain.slice(i, i + 2).join("\n");
		};
		const cardRaw = (label) => {
			const i = plain.findIndex((l) => l.includes(label));
			assert.ok(i >= 0, `missing card ${label}`);
			return rawLines.slice(i, i + 2).join("\n");
		};

		assert.match(card("Token Audit"), /\? need input/);
		assert.doesNotMatch(card("Token Audit"), /Should expired/);
		assert.equal(cardRaw("Token Audit").includes("48;2;36;31;23"), true);
		assert.equal(cardRaw("Token Audit").includes("48;2;65;57;29"), false);
		assert.match(card("Test Run"), /diag ✗1/);
		assert.match(card("Test Run"), /✗ blocked/);
		assert.doesNotMatch(card("Test Run"), /Fix failing unit test/);
		assert.equal(cardRaw("Test Run").includes("48;2;65;38;29"), true);
		assert.equal(card("Test Run").startsWith(" "), true);
		assert.match(card("Config Patch"), /! unverified/);
		assert.match(card("Sidebar Card"), /▸ Write sidebar tests/);
		assert.match(card("Sidebar Card"), /3\/4 ⠋/);
		assert.equal(cardRaw("Sidebar Card").includes("253;206;109"), true);
		assert.equal(cardRaw("Sidebar Card").includes("255;228;95"), false);
		assert.match(card("Unread Fix"), /✓ finished/);
		assert.equal(cardRaw("Unread Fix").includes("48;2;45;61;32"), true);
		assert.doesNotMatch(card("Viewed Fix"), /finished|Ready|Active session|—/);
		assert.match(card("Continue Test"), /→ next step/);
		assert.doesNotMatch(card("Continue Test"), /✓ finished|\? need input/);
		assert.equal(card("Continue Test").startsWith(" "), true);
		assert.equal(cardRaw("Continue Test").includes("48;2;45;61;32"), true);
		assert.equal(rawLines[plain.findIndex((l) => l.includes("Continue Test")) + 1].includes("130;253;109"), true);
		assert.match(card("Bridge Check"), /✓ finished/);
		assert.equal(cardRaw("Bridge Check").includes("130;253;109"), true);

		// Once viewed, Continue Test drops green rail/tint and settles to muted gray → next step.
		nextStepUnread = false;
		assert.equal(sidebar.refresh(), true);
		const rawViewed = sidebar.render(38);
		const plainViewed = rawViewed.map(stripAnsi);
		const ctIdx = plainViewed.findIndex((l) => l.includes("Continue Test"));
		assert.ok(ctIdx >= 0);
		assert.equal(plainViewed[ctIdx].startsWith(" "), true);
		assert.equal(rawViewed[ctIdx].includes("48;2;"), false);
		assert.match(plainViewed[ctIdx + 1], /→ next step/);
		assert.equal(rawViewed[ctIdx + 1].includes("181;173;163"), true);
		assert.equal(rawViewed[ctIdx + 1].includes("130;253;109"), false);

		// Ensure forbidden metadata never renders on sidebar cards
		assert.doesNotMatch(joined, /\bctx\b|%|\[plan\]|Carbon|Neon|Hydrogen|⎇/i);

		sidebar.dispose();
		cache.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("OpenedSessionsSidebar keeps selected multi-line card unclipped while scrolling and restricts close clicks to Line 1", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-sb-scroll-mouse-"));
	try {
		const dir = join(root, "proj");
		mkdirSync(dir, { recursive: true });
		const files = [1, 2, 3, 4].map((n) => {
			const p = join(dir, `s${n}.jsonl`);
			writeFileSync(p, `${JSON.stringify({ type: "session", version: 3, id: `s${n}`, cwd: dir })}\n`);
			return p;
		});
		const switched = [];
		const closed = [];
		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(120, 11), // listBudget = 7; total = 1 dir + (1+1) + (3+1) + (1+1) + 1 = 10
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dir,
			currentSessionFile: files[0],
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({
				live: files.map((f, i) => ({
					paneId: `%${i + 1}`,
					sessionFile: f,
					cwd: dir,
					pid: process.pid,
					owner: "%1",
					busy: false,
					unreadDone: i === 1,
					label: i === 1 ? "Chat 2 wrapped long title here" : `Chat ${i + 1}`,
				})),
				poolPanes: new Set(["%2", "%3", "%4"]),
			}),
			onSwitch: (it) => switched.push(it.sessionFile),
			onClose: async (it) => {
				closed.push(it.sessionFile);
				return { ok: true };
			},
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

		// Width 30 -> innerW = 28 -> × sits at col 27 (closeColStart=26, closeColEnd=27).
		const rendered = sidebar.render(30);
		const chat2Idx = rendered.findIndex((l) => stripAnsi(l).includes("Chat 2"));
		assert.ok(chat2Idx >= 3);

		// Clicking spacer row above Chat 2 is ignored
		assert.deepEqual(sidebar.handleMouse({ type: "press", button: "left", x: 5, y: chat2Idx - 1 }), {
			handled: true,
			render: false,
		});
		assert.deepEqual(closed, []);
		assert.deepEqual(switched, []);

		// Clicking far-right × column (x=27) on Line 2 (wrapped title) and Line 3 (status row) switches instead of closing
		sidebar.handleMouse({ type: "press", button: "left", x: 27, y: chat2Idx + 1 });
		await new Promise((r) => setTimeout(r, 15));
		assert.deepEqual(closed, []);
		assert.deepEqual(switched, [files[1]]);

		sidebar.handleMouse({ type: "press", button: "left", x: 27, y: chat2Idx + 2 });
		await new Promise((r) => setTimeout(r, 15));
		assert.deepEqual(closed, []);
		assert.deepEqual(switched, [files[1], files[1]]);

		// Clicking far-right × on Line 1 closes Chat 2
		sidebar.handleMouse({ type: "press", button: "left", x: 27, y: chat2Idx });
		await new Promise((r) => setTimeout(r, 15));
		assert.deepEqual(closed, [files[1]]);

		// Scrolling G / g keeps the selected card unclipped
		sidebar.setFocused(true);
		sidebar.handleInput("G");
		const bottomLines = sidebar.render(30).map(stripAnsi);
		const lastIdx = bottomLines.findIndex((l) => l.includes("Chat 4"));
		assert.ok(lastIdx >= 2 && lastIdx <= bottomLines.length - 3);
		sidebar.handleInput("g");
		const topLines = sidebar.render(30).map(stripAnsi);
		const firstIdx = topLines.findIndex((l) => l.includes("Chat 1"));
		assert.ok(firstIdx >= 2 && firstIdx <= topLines.length - 3);

		sidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("OpenedSessionsSidebar sanitizes multiline titles and active steps, skips stale prev-turn active step, and keeps tight 3-line cards unclipped", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-sb-review-fixes-"));
	try {
		const repo = initTempGitRepo(root, "proj", "main");
		const f1 = join(repo, "s1.jsonl");
		const f2 = join(repo, "s2.jsonl");
		writeFileSync(f1, `${JSON.stringify({ type: "session", version: 3, id: "s1", cwd: repo })}\n`);
		writeFileSync(f2, `${JSON.stringify({ type: "session", version: 3, id: "s2", cwd: repo })}\n`);
		const cache = {
			getBatch: async () => ({
				[f1]: {
					cid: "11111111-1111-4111-8111-111111111111",
					status: "done",
					goal: "Line one\nLine two\twith control",
					steps: [],
					stepsFromPrevTurn: true,
					doneCount: 0,
					totalCount: 1,
					activeStepText: "Old interrupted step",
					pill: "",
					outcomeKind: "needs_input",
					outcomeLabel: "needs input",
					outcomeSummary: "Finished cleanly",
					topicsSummary: "",
					editedCount: 0,
					diagErrors: 0,
				},
				[f2]: {
					cid: "22222222-2222-4222-8222-222222222222",
					status: "working",
					goal: "",
					steps: [],
					stepsFromPrevTurn: false,
					doneCount: 1,
					totalCount: 2,
					activeStepText: "Step one\nStep two\tnow",
					pill: "1/2",
					outcomeKind: "",
					outcomeLabel: "",
					outcomeSummary: "",
					topicsSummary: "",
					editedCount: 0,
					diagErrors: 0,
				},
			}),
			clear() {},
			dispose() {},
		};
		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(120, 8), // render() clamps totalHeight to >= 8; listBudget = 4 (normal), 3 (confirm)
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: repo,
			currentSessionFile: f1,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({
				live: [
					{
						paneId: "%1",
						sessionFile: f1,
						cwd: repo,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "Title line one\nTitle line two\twith control",
					},
					{
						paneId: "%2",
						sessionFile: f2,
						cwd: repo,
						pid: process.pid,
						owner: "%1",
						busy: true,
						label: "Active job",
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
		await new Promise((r) => setTimeout(r, 30));

		const lines = sidebar.render(37);
		assert.equal(lines.length, 8);
		for (const l of lines) assert.equal(visibleWidth(l), 37);
		const plain = lines.map(stripAnsi);
		const cardIdx = plain.findIndex((l) => l.includes("Title line one"));
		assert.ok(cardIdx >= 0);
		assert.match(plain[cardIdx], /Title line one Title line two/);
		assert.match(plain[cardIdx + 1], /^▌ {2}with control\s+│$/);
		assert.match(plain[cardIdx + 2], /\? need input │$/);
		assert.doesNotMatch(plain.join("\n"), /Old interrupted step|Finished cleanly|Line one/);

		// Tight viewport (confirm takes 2 footer lines at rows=8 -> listBudget=3) keeps all 3 card lines unclipped
		sidebar.setFocused(true);
		sidebar.handleInput("d");
		const confirmLines = sidebar.render(37).map(stripAnsi);
		assert.equal(confirmLines.length, 8);
		const confirmCardIdx = confirmLines.findIndex((l) => l.includes("Title line one"));
		assert.equal(confirmCardIdx, 2);
		assert.match(confirmLines[confirmCardIdx + 1], /^▌ {2}with control\s+│$/);
		assert.match(confirmLines[confirmCardIdx + 2], /\? need input │$/);
		sidebar.handleInput("n");

		// Busy active step sanitizes embedded newlines and tabs into single spaces with >= 2 spaces before badge
		sidebar.handleInput("j");
		const busyLines = sidebar.render(37).map(stripAnsi);
		assert.equal(busyLines.length, 8);
		const busyIdx = busyLines.findIndex((l) => l.includes("Active job"));
		assert.ok(busyIdx >= 2);
		assert.match(busyLines[busyIdx + 1], /▸ Step one Step two now\s{2,}1\/2 ⠋ │$/);

		// clearSidebarGitCache refreshes buildGroupedOrder metadata without leaking branches onto sidebar cards
		gitRun(repo, "checkout", "-b", "feat/renamed");
		clearSidebarGitCache();
		assert.equal(buildGroupedOrder(sidebar.items, root).groups[0]?.branch, "feat/renamed");
		assert.doesNotMatch(sidebar.render(36).map(stripAnsi).join("\n"), /feat\/renamed|⎇/);

		sidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

function createReloadMuxInstance({ reloadInstanceId, cwd, sessionFile, hasUI = true, mode = "tui" }) {
	let handlers = new Map();
	let commands = new Map();
	let shortcuts = new Map();
	const busListeners = new Map();
	const sentCommands = [];
	let reloadCount = 0;
	let skipNextReload = false;
	let idle = true;
	let branch = [
		{ type: "message", message: { role: "user", content: "hi" } },
		{ type: "message", message: { role: "assistant", stopReason: "stop", content: [] } },
	];

	const emit = (channel, data) => {
		for (const fn of busListeners.get(channel) ?? []) fn(data);
	};

	const pi = {
		events: {
			on(channel, fn) {
				if (!busListeners.has(channel)) busListeners.set(channel, new Set());
				busListeners.get(channel).add(fn);
				return () => busListeners.get(channel)?.delete(fn);
			},
			emit,
		},
		on(name, fn) {
			if (!handlers.has(name)) handlers.set(name, []);
			handlers.get(name).push(fn);
		},
		registerCommand(name, def) {
			commands.set(name, def);
		},
		registerShortcut(key, def) {
			shortcuts.set(key, def.handler);
		},
		setSessionName() {},
		sendUserMessage(content, options) {
			const text = typeof content === "string" ? content : "";
			sentCommands.push({ text, options });
			if (options?.expandPromptTemplates && text.startsWith("/")) {
				const space = text.indexOf(" ");
				const cmdName = space === -1 ? text.slice(1) : text.slice(1, space);
				const cmdArgs = space === -1 ? "" : text.slice(space + 1);
				const cmd = commands.get(cmdName);
				if (cmd) {
					void cmd.handler(cmdArgs, ctx);
				}
			}
		},
	};

	const mount = () => {
		handlers = new Map();
		commands = new Map();
		shortcuts = new Map();
		sessionMuxExtension(pi, { reloadInstanceId });
	};

	const trigger = async (eventName, payload = {}) => {
		for (const fn of handlers.get(eventName) ?? []) {
			await fn(payload, ctx);
		}
	};

	const ctx = {
		mode,
		hasUI,
		cwd,
		isIdle: () => idle,
		abort() {},
		shutdown() {},
		sessionManager: {
			getSessionFile: () => sessionFile,
			getSessionDir: () => join(cwd, "sessions"),
			getSessionName: () => undefined,
			getBranch: () => branch,
			getHeader: () => undefined,
		},
		ui: {
			theme: { appearance: "dark", fg: (_c, t) => t },
			notify() {},
			setStatus() {},
			setEditorText() {},
			onTerminalInput: () => () => {},
		},
		async reload() {
			if (skipNextReload) {
				skipNextReload = false;
				return;
			}
			reloadCount += 1;
			await trigger("session_shutdown", { reason: "reload" });
			mount();
			await trigger("session_start", { reason: "reload" });
		},
	};

	mount();
	return {
		ctx,
		emit,
		sentCommands,
		getReloadCount: () => reloadCount,
		setIdle(next) {
			idle = next;
		},
		setSkipNextReload(next) {
			skipNextReload = next;
		},
		setBranch(next) {
			branch = next;
		},
		trigger,
		async start(reason = "startup") {
			await trigger("session_start", { reason });
		},
		async shutdown(reason = "quit") {
			await trigger("session_shutdown", { reason });
		},
		async reloadLocally() {
			await ctx.reload();
		},
	};
}

test("global /reload broadcasts once without ping-pong, ignores stale token on fresh boot, defers while busy or gemini-web:busy, and preserves unreadDone", async () => {
	clearSessionMuxReloadGuards();
	await withHermeticEnv(async ({ root, agentDir }) => {
		const cwd = join(root, "repo");
		mkdirSync(cwd, { recursive: true });
		const fA = join(root, "a.jsonl");
		const fB = join(root, "b.jsonl");
		const fC = join(root, "c.jsonl");
		for (const f of [fA, fB, fC]) {
			writeFileSync(f, `${JSON.stringify({ type: "session", version: 3, id: f, cwd })}\n`);
		}

		// 1. Two live panes share agentDir: reloading A reloads B exactly once without ping-pong.
		const a = createReloadMuxInstance({ reloadInstanceId: "pane-a", cwd, sessionFile: fA });
		const b = createReloadMuxInstance({ reloadInstanceId: "pane-b", cwd, sessionFile: fB });
		let c;
		try {
			await a.start();
			await b.start();

			await a.reloadLocally();
			const tokenAfterA = readReloadSeq(agentDir);
			assert.ok(tokenAfterA);
			assert.equal(a.getReloadCount(), 1);

			await waitForCondition(() => b.getReloadCount() === 1, 2500, "pane B did not reload once after pane A reload");
			await new Promise((resolve) => setTimeout(resolve, 260));
			assert.equal(readReloadSeq(agentDir), tokenAfterA);
			assert.equal(a.getReloadCount(), 1);
			assert.equal(b.getReloadCount(), 1);
			assert.equal(b.sentCommands.filter((m) => m.text === "/sessions --reload-local").length, 1);

			// 2. Newly spawned pane records existing reload-seq as baseline and does not reload.
			c = createReloadMuxInstance({ reloadInstanceId: "pane-c", cwd, sessionFile: fC });
			await c.start();
			await new Promise((resolve) => setTimeout(resolve, 220));
			assert.equal(c.getReloadCount(), 0);
			assert.equal(c.sentCommands.length, 0);

			// 3. Streaming turn deferral: agent_start -> A reloads -> agent_end stays deferred -> agent_settled reloads once.
			b.setIdle(false);
			await b.trigger("agent_start", {});
			await a.reloadLocally();
			await new Promise((resolve) => setTimeout(resolve, 220));
			assert.equal(b.getReloadCount(), 1);
			await b.trigger("agent_end", {});
			await new Promise((resolve) => setTimeout(resolve, 80));
			assert.equal(b.getReloadCount(), 1);
			b.setIdle(true);
			await b.trigger("agent_settled", { aborted: false });
			await waitForCondition(() => b.getReloadCount() === 2, 2500, "pane B did not reload after agent_settled");
			assert.equal(a.getReloadCount(), 2);

			// 4. gemini-web:busy deferral outlives agent_settled until { busy: false, settled: true }.
			b.emit("gemini-web:busy", { busy: true });
			await a.reloadLocally();
			await new Promise((resolve) => setTimeout(resolve, 220));
			assert.equal(b.getReloadCount(), 2);
			await b.trigger("agent_settled", { aborted: false });
			await new Promise((resolve) => setTimeout(resolve, 80));
			assert.equal(b.getReloadCount(), 2);
			b.emit("gemini-web:busy", { busy: false, settled: true });
			await waitForCondition(
				() => b.getReloadCount() === 3,
				2500,
				"pane B did not reload after gemini-web:busy settled",
			);

			// 4b. Early no-op ctx.reload() (e.g., racing isStreaming/isCompacting) restores token & clears suppress flag;
			//     subsequent session_compact triggers the deferred reload cleanly.
			b.setSkipNextReload(true);
			await a.reloadLocally();
			await waitForCondition(
				() => b.sentCommands.filter((m) => m.text === "/sessions --reload-local").length === 4,
				2500,
				"pane B did not attempt reload after early no-op setup",
			);
			assert.equal(b.getReloadCount(), 3);
			b.setIdle(false);
			await b.trigger("session_compact", {});
			assert.equal(b.getReloadCount(), 3);
			b.setIdle(true);
			await b.trigger("session_compact", {});
			await waitForCondition(() => b.getReloadCount() === 4, 2500, "pane B did not retry reload on session_compact");

			// 4c. session_compact_failed also flushes a deferred reload once idle.
			b.setIdle(false);
			await a.reloadLocally();
			await new Promise((resolve) => setTimeout(resolve, 220));
			assert.equal(b.getReloadCount(), 4);
			b.setIdle(true);
			await b.trigger("session_compact_failed", {});
			await waitForCondition(
				() => b.getReloadCount() === 5,
				2500,
				"pane B did not reload on session_compact_failed",
			);
		} finally {
			await a.shutdown();
			await b.shutdown();
			await c?.shutdown();
		}

		// 5. Unread background pane preserves unreadDone across reload.
		const binDir = join(root, "fake-bin");
		mkdirSync(binDir, { recursive: true });
		const fakeTmux = join(binDir, "tmux");
		writeFileSync(fakeTmux, "#!/usr/bin/env bash\necho '_pi-mux\t0\t0\t0'\n", "utf8");
		chmodSync(fakeTmux, 0o755);
		const origPath = process.env.PATH;
		process.env.PATH = `${binDir}:${origPath ?? ""}`;
		process.env.TMUX = "/tmp/fake-tmux,1,0";
		process.env.TMUX_PANE = "%77";
		const paneD = createReloadMuxInstance({ reloadInstanceId: "%77", cwd, sessionFile: fC });
		try {
			await paneD.start();
			await paneD.trigger("agent_settled", { aborted: false });
			const hbPath = heartbeatFilePath(join(agentDir, "mux", "heartbeats"), "%77");
			await waitForCondition(
				() => {
					if (!existsSync(hbPath)) return false;
					const hb = JSON.parse(readFileSync(hbPath, "utf8"));
					return hb.unreadDone === true;
				},
				2500,
				"pane D heartbeat did not set unreadDone=true",
			);
			await paneD.reloadLocally();
			const hbAfter = JSON.parse(readFileSync(hbPath, "utf8"));
			assert.equal(hbAfter.unreadDone, true);
		} finally {
			await paneD.shutdown();
			process.env.PATH = origPath;
			delete process.env.TMUX;
			delete process.env.TMUX_PANE;
			clearSessionMuxReloadGuards();
		}
	});
});

test("external ui-state sidebarHidden=true unfocuses left dock back to editor and pauses sidebar", async () => {
	clearSessionMuxReloadGuards();
	await withHermeticEnv(async ({ root, agentDir }) => {
		const cwd = join(root, "proj");
		mkdirSync(cwd, { recursive: true });
		const sessionFile = join(cwd, "s1.jsonl");
		writeFileSync(sessionFile, `${JSON.stringify({ type: "session", version: 3, id: "s1", cwd })}\n`);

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
		setActiveTui(tui);

		const handlers = new Map();
		const shortcuts = new Map();
		const pi = {
			events: { on: () => () => {}, emit() {} },
			on(name, fn) {
				if (!handlers.has(name)) handlers.set(name, []);
				handlers.get(name).push(fn);
			},
			registerCommand() {},
			registerShortcut(key, def) {
				shortcuts.set(key, def.handler);
			},
			setSessionName() {},
			sendUserMessage() {},
		};
		const ctx = {
			mode: "tui",
			hasUI: true,
			cwd,
			isIdle: () => true,
			abort() {},
			shutdown() {},
			sessionManager: {
				getSessionFile: () => sessionFile,
				getSessionDir: () => cwd,
				getSessionName: () => undefined,
				getBranch: () => [],
				getHeader: () => undefined,
			},
			ui: {
				theme: { appearance: "dark", fg: (_c, t) => t },
				notify() {},
				setStatus() {},
				setEditorText() {},
				onTerminalInput: () => () => {},
			},
		};

		sessionMuxExtension(pi, { reloadInstanceId: "left-hide-test" });
		try {
			for (const fn of handlers.get("session_start") ?? []) await fn({ reason: "startup" }, ctx);
			await waitForCondition(
				() => {
					tui.renderNow();
					return /Opened/.test(tui.getScreenLines().map(stripAnsi).join("\n"));
				},
				1500,
				"left sidebar did not mount with Opened header",
			);
			assert.match(tui.getScreenLines().map(stripAnsi).join("\n"), /Opened/);

			await shortcuts.get("alt+h")(ctx);
			assert.equal(tui.getFocusedComponent()?.capturesViewportInput, true);

			// External pane hides left sidebar -> target pane unfocuses back to editor and hides dock.
			writeSidebarUiState({ sidebarHidden: true }, undefined, agentDir);
			await waitForCondition(
				() => tui.getFocusedComponent() === editor,
				2500,
				"left sidebar did not unfocus back to editor when hidden externally",
			);
			tui.renderNow();
			assert.doesNotMatch(tui.getScreenLines().map(stripAnsi).join("\n"), /Opened/);
		} finally {
			for (const fn of handlers.get("session_shutdown") ?? []) await fn({ reason: "quit" }, ctx);
			setActiveTui(null);
			tui.stop({ preserveScreen: true });
			clearSessionMuxReloadGuards();
		}
	});
});

function createWebChatsTestFixture(root, opts = {}) {
	const projA = join(root, "Projects", "alpha");
	const projB = join(root, "Projects", "beta");
	mkdirSync(projA, { recursive: true });
	mkdirSync(projB, { recursive: true });
	const liveFile = join(root, "sessions", "live.jsonl");
	const savedFile = join(root, "sessions", "saved.jsonl");
	mkdirSync(join(root, "sessions"), { recursive: true });
	writeFileSync(liveFile, `${JSON.stringify({ type: "session", version: 3, id: "live-1", cwd: projA })}\n`);
	writeFileSync(savedFile, `${JSON.stringify({ type: "session", version: 3, id: "saved-1", cwd: projA })}\n`);
	const actions = [];
	const listCalls = [];
	const tui = {
		terminal: { columns: 130, rows: 32 },
		requestRender() {},
	};
	const nowSec = Math.floor(Date.now() / 1000) - 300;
	const items = opts.items ?? [
		{
			cid: "c_alpha_0",
			title: "Alpha Architecture",
			account: 0,
			model: "gemini-2.5-pro",
			timestamp: nowSec,
			isPinned: true,
			inProgress: false,
			source: "web",
			webUrl: "https://gemini.google.com/u/0/app/alpha",
			materializedSessionFile: liveFile,
		},
		{
			cid: "c_beta_1",
			title: "Beta Debugging",
			account: 1,
			model: "gemini-2.5-flash",
			timestamp: nowSec - 3600,
			isPinned: false,
			inProgress: true,
			source: "web",
			webUrl: "https://gemini.google.com/u/1/app/beta",
			materializedSessionFile: savedFile,
		},
		{
			cid: "c_gamma_0",
			title: "Gamma Notes",
			account: 0,
			model: "gemini-2.5-pro",
			timestamp: (nowSec - 7200) * 1000,
			isPinned: false,
			inProgress: false,
			source: "web",
			webUrl: "https://gemini.google.com/u/0/app/gamma",
		},
	];
	const bridge =
		opts.bridge !== undefined
			? opts.bridge
			: {
					async listChats(listOpts = {}) {
						listCalls.push(listOpts);
						if (opts.onListChats) return opts.onListChats(listOpts);
						return {
							items,
							accounts: [0, 1],
							errorsByAccount: {},
							fromCache: !listOpts.refresh,
						};
					},
					async openOrMaterializeChat() {
						throw new Error("not used in picker unit test");
					},
					async onLocalSessionDeleted() {},
				};
	const picker = new SessionMuxPicker({
		tui,
		getTheme: () => undefined,
		currentPaneId: "%1",
		currentCwd: projA,
		currentSessionFile: liveFile,
		inTmux: true,
		progressCache: new SessionProgressCache(),
		loadLive: () => ({
			live: [
				{
					paneId: "%1",
					sessionFile: liveFile,
					cwd: projA,
					pid: process.pid,
					owner: "%1",
					busy: false,
					label: "Live Session",
				},
			],
			poolPanes: new Set(),
		}),
		loadSavedSessions: async () => [],
		initialSavedSessions: [],
		initialMode: opts.initialMode,
		projectRoots: [join(root, "Projects")],
		webChatBridge: bridge,
		onRename: () => {},
		onDone: (action) => actions.push(action),
		homeDir: root,
		disableTimers: true,
	});
	return { picker, actions, listCalls, projA, projB, liveFile, savedFile };
}

test("SessionMuxPicker web-chats mode handles missing bridge and renders exact widths at 52, 80, and 140 cols", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-web-width-"));
	try {
		const noBridge = createWebChatsTestFixture(root, { bridge: null });
		noBridge.picker.handleInput("w");
		const noticeOut = noBridge.picker.render(100).map(stripAnsi).join("\n");
		assert.match(noticeOut, /Gemini Web extension is not loaded/);
		noBridge.picker.dispose();

		const noBridgeDirect = createWebChatsTestFixture(root, { bridge: null, initialMode: "web-chats" });
		const directOut = noBridgeDirect.picker.render(80).map(stripAnsi).join("\n");
		assert.match(directOut, /Gemini Web Chats/);
		assert.match(directOut, /Gemini Web extension is not loaded/);
		noBridgeDirect.picker.handleInput("\x1b");
		assert.deepEqual(noBridgeDirect.actions, [{ kind: "cancel" }]);
		noBridgeDirect.picker.dispose();

		const fx = createWebChatsTestFixture(root);
		fx.picker.handleInput("w");
		await new Promise((r) => setTimeout(r, 20));
		assert.equal(fx.listCalls.length, 1);
		assert.equal(fx.listCalls[0].allAccounts, true);
		assert.equal(fx.listCalls[0].refresh, false);
		assert.equal(fx.listCalls[0].limit, 80);

		for (const width of [52, 80, 140]) {
			const lines = fx.picker.render(width);
			for (const line of lines) {
				assert.equal(visibleWidth(line), width, `width mismatch at ${width}`);
			}
			const plain = lines.map(stripAnsi).join("\n");
			assert.match(plain, /Gemini Web Chats/);
		}
		const widePlain = fx.picker.render(140).map(stripAnsi).join("\n");
		assert.match(widePlain, /\[live\]/);
		assert.match(widePlain, /\[saved\]/);
		assert.match(widePlain, /\/u\/0/);
		assert.match(widePlain, /\/u\/1/);
		assert.match(widePlain, /cached/);
		fx.picker.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("SessionMuxPicker web-chats supports navigation, search, account cycle, refresh, folder target, and open-web-chat", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-web-interact-"));
	try {
		const fx = createWebChatsTestFixture(root);
		fx.picker.handleInput("w");
		await new Promise((r) => setTimeout(r, 20));

		fx.picker.handleInput("j");
		fx.picker.handleInput("G");
		fx.picker.handleInput("g");

		fx.picker.handleInput("/");
		for (const ch of "beta") fx.picker.handleInput(ch);
		const afterSearch = fx.picker.render(120).map(stripAnsi).join("\n");
		assert.match(afterSearch, /Beta Debugging/);
		assert.doesNotMatch(afterSearch, /Alpha Architecture/);
		assert.equal(fx.listCalls.length, 1);
		fx.picker.handleInput("\x1b");
		const afterClear = fx.picker.render(120).map(stripAnsi).join("\n");
		assert.match(afterClear, /Alpha Architecture/);

		fx.picker.handleInput("\t");
		const acct0 = fx.picker.render(120).map(stripAnsi).join("\n");
		assert.match(acct0, /\/u\/0/);
		assert.doesNotMatch(acct0, /Beta Debugging/);
		fx.picker.handleInput("\t");
		const acct1 = fx.picker.render(120).map(stripAnsi).join("\n");
		assert.match(acct1, /Beta Debugging/);
		assert.doesNotMatch(acct1, /Alpha Architecture/);

		fx.picker.handleInput("r");
		await new Promise((r) => setTimeout(r, 20));
		assert.equal(fx.listCalls.length, 2);
		assert.equal(fx.listCalls[1].refresh, true);
		assert.equal(fx.listCalls[1].allAccounts, false);
		assert.equal(fx.listCalls[1].account, 1);

		fx.picker.handleInput("o");
		const folderScreen = fx.picker.render(120).map(stripAnsi).join("\n");
		assert.match(folderScreen, /Project Folder/);
		fx.picker.handleInput("/");
		for (const ch of "beta") fx.picker.handleInput(ch);
		fx.picker.handleInput("\r");
		fx.picker.handleInput("\r");
		const backToWeb = fx.picker.render(120).map(stripAnsi).join("\n");
		assert.match(backToWeb, /Gemini Web Chats/);
		assert.match(backToWeb, /beta/);

		fx.picker.handleInput("\r");
		assert.equal(fx.actions.length, 1);
		assert.deepEqual(fx.actions[0], {
			kind: "open-web-chat",
			cid: "c_beta_1",
			account: 1,
			targetCwd: fx.projB,
			title: "Beta Debugging",
			materializedSessionFile: fx.savedFile,
		});
		fx.picker.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("SessionMuxPicker web-chats aborts in-flight listChats on Esc and dispose", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-web-abort-"));
	try {
		const signals = [];
		const fx = createWebChatsTestFixture(root, {
			onListChats: ({ signal }) => {
				signals.push(signal);
				return new Promise((_resolve, reject) => {
					signal?.addEventListener("abort", () => {
						const err = new Error("aborted");
						err.name = "AbortError";
						reject(err);
					});
				});
			},
		});
		fx.picker.handleInput("w");
		assert.equal(signals.length, 1);
		assert.equal(signals[0].aborted, false);
		// Tab while initial load is pending (accounts empty) must not abort the fetch.
		fx.picker.handleInput("\t");
		assert.equal(signals[0].aborted, false);
		fx.picker.handleInput("\x1b");
		assert.equal(signals[0].aborted, true);
		const normalOut = fx.picker.render(100).map(stripAnsi).join("\n");
		assert.match(normalOut, /Sessions/);

		fx.picker.handleInput("w");
		assert.equal(signals.length, 2);
		assert.equal(signals[1].aborted, false);
		fx.picker.dispose();
		assert.equal(signals[1].aborted, true);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("SessionMuxPicker web-chats strips raw ANSI sequences and prevents Tab + account refresh from clobbering sibling accounts", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-web-ansi-race-"));
	try {
		let pendingRefreshResolve = null;
		let pendingRefreshSignal = null;
		const fx = createWebChatsTestFixture(root, {
			onListChats: (opts) => {
				if (!opts.refresh) {
					return Promise.resolve({
						items: [
							{
								cid: "c_u0",
								title: "\u001b[31mINJECTED_RED\u001b[0m\u0007 Plan",
								account: 0,
								model: "\u001b[35mneon\u001b[0m",
								timestamp: 1700000500,
								isPinned: false,
								inProgress: false,
								source: "web",
								webUrl: "",
							},
							{
								cid: "c_u1",
								title: "Account One Keep",
								account: 1,
								model: "carbon",
								timestamp: 1700000400,
								isPinned: false,
								inProgress: false,
								source: "web",
								webUrl: "",
							},
						],
						accounts: [0, 1],
						errorsByAccount: {},
						fromCache: true,
					});
				}
				pendingRefreshSignal = opts.signal;
				return new Promise((resolve) => {
					pendingRefreshResolve = resolve;
				});
			},
		});

		fx.picker.handleInput("w");
		await new Promise((r) => setTimeout(r, 20));

		for (const width of [52, 140]) {
			const rawLines = fx.picker.render(width);
			for (const line of rawLines) {
				assert.equal(line.includes("\u001b[31m"), false);
				assert.equal(line.includes("\u001b[35m"), false);
				assert.equal(line.includes("\u0007"), false);
				assert.equal(visibleWidth(line), width);
			}
		}

		fx.picker.handleInput("\t");
		fx.picker.handleInput("r");
		assert.equal(pendingRefreshSignal?.aborted, false);

		fx.picker.handleInput("\t");
		assert.equal(pendingRefreshSignal?.aborted, true);
		pendingRefreshResolve({
			items: [
				{
					cid: "c_u0_stale",
					title: "Stale U0",
					account: 0,
					model: "neon",
					timestamp: 1700000600,
					isPinned: false,
					inProgress: false,
					source: "web",
					webUrl: "",
				},
			],
			accounts: [0],
			errorsByAccount: {},
			fromCache: false,
		});
		await new Promise((r) => setTimeout(r, 20));

		const u1Plain = fx.picker.render(120).map(stripAnsi).join("\n");
		assert.match(u1Plain, /Account One Keep/);
		assert.doesNotMatch(u1Plain, /Stale U0/);

		fx.picker.handleInput("\t");
		fx.picker.handleInput("\t");
		fx.picker.handleInput("r");
		pendingRefreshResolve({
			items: [
				{
					cid: "c_u0_fresh",
					title: "Fresh U0",
					account: 0,
					model: "neon",
					timestamp: 1700000700,
					isPinned: false,
					inProgress: false,
					source: "web",
					webUrl: "",
				},
			],
			accounts: [0],
			errorsByAccount: {},
			fromCache: false,
		});
		await new Promise((r) => setTimeout(r, 20));

		fx.picker.handleInput("\t");
		const u1StillIntact = fx.picker.render(120).map(stripAnsi).join("\n");
		assert.match(u1StillIntact, /Account One Keep/);
		fx.picker.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("SessionMuxPicker web-chats auto-revalidates cached results, keeps cache on live failure, and fetches uncached Tab accounts", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-web-swr-"));
	const liveFile = join(root, "live.jsonl");
	writeFileSync(liveFile, '{"type":"session","version":3,"id":"l1"}\n');
	const listCalls = [];
	const actions = [];
	let failNextLive = false;
	const tui = { terminal: { rows: 32, columns: 120 }, requestRender: () => {} };
	const bridge = {
		async listChats(opts = {}) {
			listCalls.push(opts);
			if (!opts.refresh) {
				return {
					items: [
						{
							cid: "c_cached_0",
							title: "Cached Zero",
							account: 0,
							model: "neon",
							timestamp: 1700000100,
							isPinned: false,
							inProgress: false,
							source: "web",
							webUrl: "",
						},
					],
					accounts: [0, 1],
					errorsByAccount: {},
					fromCache: true,
				};
			}
			if (failNextLive) {
				failNextLive = false;
				throw new Error("bridge offline");
			}
			if (opts.account === 1) {
				return {
					items: [
						{
							cid: "c_u1_deep",
							title: "Account One Deep",
							account: 1,
							model: "carbon",
							timestamp: 1700000050,
							isPinned: false,
							inProgress: false,
							source: "web",
							webUrl: "",
						},
					],
					accounts: [1],
					errorsByAccount: {},
					fromCache: false,
				};
			}
			return {
				items: [
					{
						cid: "c_live_0",
						title: "Fresh Zero",
						account: 0,
						model: "neon",
						timestamp: 1700000200,
						isPinned: false,
						inProgress: false,
						source: "web",
						webUrl: "",
					},
				],
				accounts: [0, 1],
				errorsByAccount: {},
				fromCache: false,
			};
		},
		async openOrMaterializeChat() {
			throw new Error("unused");
		},
		async onLocalSessionDeleted() {},
	};
	const picker = new SessionMuxPicker({
		tui,
		getTheme: () => undefined,
		currentPaneId: "%1",
		currentCwd: root,
		currentSessionFile: liveFile,
		inTmux: true,
		progressCache: new SessionProgressCache(),
		loadLive: () => ({ live: [], poolPanes: new Set() }),
		loadSavedSessions: async () => [],
		initialSavedSessions: [],
		webChatBridge: bridge,
		onRename: () => {},
		onDone: (action) => actions.push(action),
		homeDir: root,
		disableTimers: false,
	});
	try {
		picker.handleInput("w");
		await new Promise((r) => setTimeout(r, 40));
		assert.equal(listCalls.length, 2);
		assert.equal(listCalls[0].refresh, false);
		assert.equal(listCalls[1].refresh, true);
		assert.equal(listCalls[1].allAccounts, true);
		const afterReval = picker.render(120).map(stripAnsi).join("\n");
		assert.match(afterReval, /Fresh Zero/);
		assert.match(afterReval, /live/);

		// Tab to /u/0 (not yet individually fetched) triggers refresh for account=0;
		// failure during background revalidate keeps existing items and shows notice.
		failNextLive = true;
		picker.handleInput("\t");
		await new Promise((r) => setTimeout(r, 40));
		assert.equal(listCalls.length, 3);
		assert.equal(listCalls[2].account, 0);
		assert.equal(listCalls[2].refresh, true);
		const afterErr = picker.render(120).map(stripAnsi).join("\n");
		assert.match(afterErr, /Fresh Zero/);
		assert.match(afterErr, /Live refresh failed: bridge offline/);

		// Tab to /u/1 fetches uncached account=1 items.
		picker.handleInput("\t");
		await new Promise((r) => setTimeout(r, 40));
		assert.equal(listCalls.length, 4);
		assert.equal(listCalls[3].account, 1);
		assert.equal(listCalls[3].refresh, true);
		const afterU1 = picker.render(120).map(stripAnsi).join("\n");
		assert.match(afterU1, /Account One Deep/);

		// Tab back to All -> /u/0 retries the failed account; /u/1 stays cached (no 6th call).
		picker.handleInput("\t");
		picker.handleInput("\t");
		await new Promise((r) => setTimeout(r, 40));
		assert.equal(listCalls.length, 5);
		assert.equal(listCalls[4].account, 0);
		picker.handleInput("\t");
		await new Promise((r) => setTimeout(r, 30));
		assert.equal(listCalls.length, 5);
	} finally {
		picker.dispose();
		rmSync(root, { recursive: true, force: true });
	}
});

function writeNonEmptySessionJsonl(filePath, id, cwd, text = "hello world") {
	mkdirSync(join(filePath, ".."), { recursive: true });
	const lines = [
		JSON.stringify({ type: "session", version: 3, id, cwd }),
		JSON.stringify({
			type: "message",
			id: `m-${id}`,
			parentId: null,
			message: { role: "user", content: text },
		}),
	];
	writeFileSync(filePath, `${lines.join("\n")}\n`, { mode: 0o600 });
}

async function killAndWaitTmuxSocket(socket, tmuxTmpDir) {
	const env = tmuxTmpDir ? { ...process.env, TMUX_TMPDIR: tmuxTmpDir } : process.env;
	try {
		execFileSync("tmux", ["-L", socket, "kill-server"], { stdio: "ignore", env });
	} catch {}
	const deadline = Date.now() + 2500;
	while (Date.now() < deadline) {
		try {
			execFileSync("tmux", ["-L", socket, "list-sessions"], { stdio: "ignore", env });
		} catch {
			await new Promise((r) => setTimeout(r, 150));
			return;
		}
		await new Promise((r) => setTimeout(r, 40));
	}
}

test("drafts module persists multi-line drafts, migrates blank handoff drafts, and clears canonical paths", () => {
	const root = mkdtempSync(join(tmpdir(), "smux-drafts-"));
	try {
		const agentDir = join(root, "agent");
		const cwd = join(root, "proj");
		const realSessDir = join(root, "real-sessions");
		const linkSessDir = join(root, "link-sessions");
		mkdirSync(cwd, { recursive: true });
		mkdirSync(realSessDir, { recursive: true });
		symlinkSync(realSessDir, linkSessDir);
		const realFile = join(realSessDir, "chat-a.jsonl");
		const linkFile = join(linkSessDir, "chat-a.jsonl");
		writeNonEmptySessionJsonl(realFile, "chat-a", cwd);

		const multiLine = "First line\nSecond line with pasted snippet:\n  const x = 1;";
		writeEditorDraft({ agentDir, paneId: "%12", sessionFile: realFile, cwd, text: multiLine });
		assert.equal(readSessionEditorDraft({ agentDir, sessionFile: linkFile }), multiLine);

		const draftsDir = muxRuntimePaths(agentDir).draftsDir;
		assert.equal(existsSync(sessionDraftPath(draftsDir, realFile)), true);
		assert.equal(existsSync(paneDraftPath(draftsDir, "%12")), true);

		// Blank pane draft matches only blank session in same cwd.
		writeEditorDraft({ agentDir, paneId: "%19", cwd, text: "unsent blank prompt" });
		assert.equal(consumeRestoredEditorDraft({ agentDir, paneId: "%19", cwd: join(root, "other"), env: {} }), null);
		assert.equal(consumeRestoredEditorDraft({ agentDir, paneId: "%19", cwd, env: {} }), "unsent blank prompt");

		// Handoff draft migrates to new pane/session and deletes handoff file.
		const handoffPath = join(draftsDir, "handoff_test.json");
		writeFileSync(handoffPath, JSON.stringify({ text: "migrated draft\nline 2" }));
		const env = { PI_MUX_RESTORE_PANE_DRAFT: handoffPath };
		assert.equal(
			consumeRestoredEditorDraft({ agentDir, paneId: "%44", sessionFile: "", cwd, env }),
			"migrated draft\nline 2",
		);
		assert.equal(env.PI_MUX_RESTORE_PANE_DRAFT, undefined);
		assert.equal(existsSync(handoffPath), false);
		assert.equal(
			consumeRestoredEditorDraft({ agentDir, paneId: "%44", sessionFile: "", cwd, env: {} }),
			"migrated draft\nline 2",
		);

		// Clearing via symlink clears both pane and canonical session draft.
		clearEditorDraft({ agentDir, paneId: "%12", sessionFile: linkFile });
		assert.equal(readSessionEditorDraft({ agentDir, sessionFile: realFile }), null);
		assert.equal(existsSync(paneDraftPath(draftsDir, "%12")), false);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("session-mux extension saves drafts on input, preserves drafts on quit/SIGHUP and home-guard cancel, and clears on submit", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-draft-ext-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	const prevTmux = process.env.TMUX;
	const prevPane = process.env.TMUX_PANE;
	const prevHome = process.env.HOME;
	try {
		const agentDir = join(root, "agent");
		const fakeHome = join(root, "home");
		const projDir = join(root, "proj");
		mkdirSync(agentDir, { recursive: true });
		mkdirSync(fakeHome, { recursive: true });
		mkdirSync(projDir, { recursive: true });
		const sessionFile = join(root, "sessions", "draft-s1.jsonl");
		writeNonEmptySessionJsonl(sessionFile, "draft-s1", projDir);

		process.env.PI_CODING_AGENT_DIR = agentDir;
		delete process.env.TMUX;
		process.env.TMUX_PANE = "%71";
		process.env.HOME = fakeHome;
		clearSessionMuxReloadGuards();

		const handlers = new Map();
		const pi = {
			on(ev, fn) {
				const list = handlers.get(ev) ?? [];
				list.push(fn);
				handlers.set(ev, list);
			},
			registerCommand() {},
			registerShortcut() {},
			setSessionName() {},
			events: { on: () => () => {}, emit() {} },
			sendUserMessage() {},
		};

		let editorText = "";
		let onTermInput = null;
		const ctx = {
			mode: "tui",
			hasUI: true,
			cwd: projDir,
			isIdle: () => true,
			abort() {},
			shutdown() {},
			sessionManager: {
				getSessionFile: () => sessionFile,
				getSessionDir: () => join(root, "sessions"),
				getSessionName: () => "Draft Test",
				getBranch: () => [],
				getHeader: () => undefined,
			},
			ui: {
				theme: { appearance: "dark", fg: (_c, t) => t },
				notify() {},
				setStatus() {},
				getEditorText: () => editorText,
				setEditorText: (val) => {
					editorText = val;
				},
				onTerminalInput: (fn) => {
					onTermInput = fn;
					return () => {
						onTermInput = null;
					};
				},
				select: async () => undefined,
			},
		};

		sessionMuxExtension(pi, { reloadInstanceId: "draft-ext-1" });
		for (const fn of handlers.get("session_start") ?? []) await fn({ reason: "startup" }, ctx);
		assert.equal(typeof onTermInput, "function");

		// Typing triggers debounced save.
		editorText = "half typed\nmulti line prompt";
		onTermInput("t");
		await waitForCondition(
			() => readSessionEditorDraft({ agentDir, sessionFile }) === "half typed\nmulti line prompt",
			1500,
			"debounced draft save did not persist editor text",
		);

		// Simulate SIGHUP/quit where getEditorText() returns empty string during teardown.
		editorText = "";
		for (const fn of handlers.get("session_shutdown") ?? []) await fn({ reason: "quit" }, ctx);
		assert.equal(readSessionEditorDraft({ agentDir, sessionFile }), "half typed\nmulti line prompt");

		// Re-starting restores saved draft into empty editor.
		for (const fn of handlers.get("session_start") ?? []) await fn({ reason: "startup" }, ctx);
		assert.equal(editorText, "half typed\nmulti line prompt");

		// Interactive submit clears draft.
		const inputRes = await handlers.get("input")[0]({ source: "interactive", text: "send now" }, ctx);
		assert.deepEqual(inputRes, { action: "continue" });
		assert.equal(readSessionEditorDraft({ agentDir, sessionFile }), null);

		// Home-directory guard cancelling keeps draft intact.
		const homeSession = join(root, "sessions", "home-s1.jsonl");
		writeNonEmptySessionJsonl(homeSession, "home-s1", fakeHome);
		const homeCtx = {
			...ctx,
			cwd: fakeHome,
			sessionManager: { ...ctx.sessionManager, getSessionFile: () => homeSession },
		};
		editorText = "keep in home";
		writeEditorDraft({ agentDir, paneId: "%71", sessionFile: homeSession, cwd: fakeHome, text: editorText });
		const homeRes = await handlers.get("input")[0]({ source: "interactive", text: "keep in home" }, homeCtx);
		assert.deepEqual(homeRes, { action: "handled" });
		assert.equal(readSessionEditorDraft({ agentDir, sessionFile: homeSession }), "keep in home");

		for (const fn of handlers.get("session_shutdown") ?? []) await fn({ reason: "quit" }, homeCtx);
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		if (prevTmux === undefined) delete process.env.TMUX;
		else process.env.TMUX = prevTmux;
		if (prevPane === undefined) delete process.env.TMUX_PANE;
		else process.env.TMUX_PANE = prevPane;
		if (prevHome === undefined) delete process.env.HOME;
		else process.env.HOME = prevHome;
		clearSessionMuxReloadGuards();
		rmSync(root, { recursive: true, force: true });
	}
});

test("dormant sessions appear in workspace snapshot, merge lazily into sidebar/Alt+J, and rename/close/archive/delete cleanly", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-dormant-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	const prevTmux = process.env.TMUX;
	const prevPane = process.env.TMUX_PANE;
	try {
		const agentDir = join(root, "agent");
		const cwd = join(root, "proj");
		mkdirSync(agentDir, { recursive: true });
		mkdirSync(cwd, { recursive: true });
		const sessCur = join(root, "sessions", "cur.jsonl");
		const sessD1 = join(root, "sessions", "d1.jsonl");
		const sessD2 = join(root, "sessions", "d2.jsonl");
		const sessArch = join(root, "sessions", "arch.jsonl");
		writeNonEmptySessionJsonl(sessCur, "cur", cwd, "Current chat");
		writeNonEmptySessionJsonl(sessD1, "d1", cwd, "Dormant one");
		writeNonEmptySessionJsonl(sessD2, "d2", cwd, "Dormant two");
		writeNonEmptySessionJsonl(sessArch, "arch", cwd, "Archived one");
		writeArchivedSessions(agentDir, new Set([sessArch]));
		writeDormantSessions(agentDir, [
			{ sessionFile: sessD1, cwd, label: "Dormant One", unreadDone: true },
			{ sessionFile: sessD2, cwd, label: "Dormant Two" },
			{ sessionFile: sessArch, cwd, label: "Archived" },
		]);
		// Archived entry is pruned on read.
		const loadedDormant = readDormantSessions(agentDir);
		assert.equal(loadedDormant.length, 2);
		assert.equal(loadedDormant[0].unreadDone, true);

		// Snapshot removal clears dormant + parked entry synchronously.
		writeFileSync(
			muxRuntimePaths(agentDir).workspacePath,
			JSON.stringify({
				version: 1,
				savedAt: Date.now(),
				activeSessionName: "0",
				piLaunch: { command: "pi", args: [] },
				safeEnv: {},
				sessions: [
					{
						name: "0",
						activeWindowIndex: 0,
						windows: [
							{
								index: 0,
								name: "node",
								automaticRename: true,
								active: true,
								activePaneIndex: 0,
								width: 120,
								height: 30,
								layout: "",
								panes: [{ index: 0, kind: "pi", cwd, oldPaneId: "%1", sessionFile: sessCur }],
							},
						],
					},
				],
				parkedSessions: [
					{ sessionFile: sessD1, cwd, label: "Dormant One", unreadDone: true },
					{ sessionFile: sessD2, cwd, label: "Dormant Two" },
				],
			}),
		);
		removeSessionFromWorkspaceSnapshot(agentDir, sessD1);
		assert.deepEqual(
			readDormantSessions(agentDir).map((d) => d.sessionFile),
			[sessD2],
		);
		assert.deepEqual(
			readTmuxWorkspaceSnapshot(agentDir)?.parkedSessions.map((p) => p.sessionFile),
			[sessD2],
		);
		clearTmuxWorkspaceSnapshot(agentDir);
		assert.equal(readTmuxWorkspaceSnapshot(agentDir), null);
		assert.deepEqual(readDormantSessions(agentDir), []);

		// Verify OpenedSessionsSidebar renders dormant pid:0 card and closes it, and SessionMuxPicker allows rename only on pid:0.
		const closedDormant = [];
		const liveOther = join(root, "sessions", "live-other.jsonl");
		writeNonEmptySessionJsonl(liveOther, "live-other", cwd, "Live Other");
		const dormantHb = [
			{
				paneId: "%1",
				sessionFile: sessCur,
				cwd,
				pid: process.pid,
				owner: "%1",
				busy: false,
				label: "Current Chat",
			},
			{
				paneId: "%2",
				sessionFile: liveOther,
				cwd,
				pid: process.pid,
				owner: "%2",
				busy: false,
				label: "Live Other",
			},
			{
				paneId: "dormant:0000",
				sessionFile: sessD2,
				cwd,
				pid: 0,
				owner: "dormant",
				busy: false,
				label: "Dormant Two",
			},
		];
		const poolSet = new Set(["%2", "dormant:0000"]);
		const mockTui = { terminal: { columns: 120, rows: 32 }, requestRender() {} };
		const sidebar = new OpenedSessionsSidebar({
			tui: mockTui,
			getTheme: () => undefined,
			currentPaneId: "%1",
			currentCwd: cwd,
			currentSessionFile: sessCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live: dormantHb, poolPanes: poolSet }),
			onSwitch: () => {},
			onClose: (item) => {
				closedDormant.push(item.sessionFile);
				return { ok: true };
			},
			onArchive: () => ({ ok: true }),
			onDelete: () => ({ ok: true, agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			homeDir: root,
			disableTimers: true,
		});
		const sidebarText = sidebar.render(34).map(stripAnsi).join("\n");
		assert.match(sidebarText, /Dormant Two/);
		sidebar.setFocused(true);
		// Move down to Dormant Two (current=0, live-other=1, dormant=2).
		sidebar.handleInput("j");
		sidebar.handleInput("j");
		assert.equal(sidebar.selectedItem?.sessionFile, sessD2);
		sidebar.handleInput("x");
		await waitForCondition(() => closedDormant.includes(sessD2), 1000, "sidebar x did not close dormant item");
		sidebar.dispose();

		const picker = new SessionMuxPicker({
			tui: mockTui,
			getTheme: () => undefined,
			currentPaneId: "%1",
			currentCwd: cwd,
			currentSessionFile: sessCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({ live: dormantHb, poolPanes: poolSet }),
			loadSavedSessions: async () => [],
			initialSavedSessions: [],
			onRename: () => {},
			onDone: () => {},
			homeDir: root,
			disableTimers: true,
		});
		// Non-current live session (pid > 0) blocks rename.
		picker.handleInput("j");
		assert.equal(picker.selectedItem?.sessionFile, liveOther);
		picker.handleInput("r");
		assert.match(picker.render(100).map(stripAnsi).join("\n"), /Switch to this session to rename it/);
		// Dormant session (pid === 0) opens rename input.
		picker.handleInput("j");
		assert.equal(picker.selectedItem?.sessionFile, sessD2);
		picker.handleInput("r");
		assert.match(picker.render(100).map(stripAnsi).join("\n"), /Rename/i);
		picker.dispose();

		// Dormant session appears inside /sessions command status and does not crash sidebar.
		process.env.PI_CODING_AGENT_DIR = agentDir;
		delete process.env.TMUX;
		process.env.TMUX_PANE = "%81";
		const notices = [];
		const commands = new Map();
		const pi = {
			on() {},
			registerCommand(name, spec) {
				commands.set(name, spec);
			},
			registerShortcut() {},
			setSessionName() {},
			events: { on: () => () => {}, emit() {} },
			sendUserMessage() {},
		};
		sessionMuxExtension(pi, { reloadInstanceId: "dormant-cmd-1" });
		await commands.get("sessions").handler("workspace status", {
			mode: "tui",
			hasUI: true,
			cwd,
			ui: { notify: (msg) => notices.push(msg) },
		});
		assert.equal(notices.length, 1);
		assert.match(notices[0], /snapshot: none \| dormant: 0/);
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		if (prevTmux === undefined) delete process.env.TMUX;
		else process.env.TMUX = prevTmux;
		if (prevPane === undefined) delete process.env.TMUX_PANE;
		else process.env.TMUX_PANE = prevPane;
		rmSync(root, { recursive: true, force: true });
	}
});

test("live tmux workspace E2E: multi-session layouts, blank draft handoff, lazy dormant pool, kill-server safety, and hook guards", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-ws-e2e-"));
	const tmuxTmpDir = join(root, "tmux-tmp");
	const prevTmuxTmpDir = process.env.TMUX_TMPDIR;
	mkdirSync(tmuxTmpDir, { recursive: true, mode: 0o700 });
	process.env.TMUX_TMPDIR = tmuxTmpDir;
	const socket = `smux-ws-${process.pid}-${Date.now()}`;
	const homeDir = join(root, "home");
	const agentDir = join(root, "agent");
	const cwdA = join(root, "proj-a");
	const cwdB = join(root, "proj-b");
	const cwdC = join(root, "proj-c");
	const spawnLog = join(root, "spawns.jsonl");
	mkdirSync(homeDir, { recursive: true });
	mkdirSync(agentDir, { recursive: true });
	mkdirSync(cwdA, { recursive: true });
	mkdirSync(cwdB, { recursive: true });
	mkdirSync(cwdC, { recursive: true });
	const sessVis1 = join(root, "sessions", "vis1.jsonl");
	const sessVis2 = join(root, "sessions", "vis2.jsonl");
	const sessParked1 = join(root, "sessions", "parked1.jsonl");
	const sessParked2 = join(root, "sessions", "parked2.jsonl");
	writeNonEmptySessionJsonl(sessVis1, "vis1", cwdA, "Visible One");
	writeNonEmptySessionJsonl(sessVis2, "vis2", cwdB, "Visible Two");
	writeNonEmptySessionJsonl(sessParked1, "parked1", cwdA, "Parked One");
	writeNonEmptySessionJsonl(sessParked2, "parked2", cwdB, "Parked Two");

	const fakePi = join(root, "fake-pi.mjs");
	writeFileSync(
		fakePi,
		[
			'import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";',
			'import { join } from "node:path";',
			"const argv = process.argv.slice(2);",
			"const sessIdx = argv.indexOf('--session');",
			"const sessionFile = sessIdx >= 0 ? argv[sessIdx + 1] : null;",
			"const handoffPath = process.env.PI_MUX_RESTORE_PANE_DRAFT || '';",
			"let handoffText = null;",
			"if (handoffPath && existsSync(handoffPath)) {",
			"  try { handoffText = JSON.parse(readFileSync(handoffPath, 'utf8')).text; } catch {}",
			"}",
			`appendFileSync(${JSON.stringify(spawnLog)}, JSON.stringify({ pane: process.env.TMUX_PANE, cwd: process.cwd(), argv, sessionFile, handoffText }) + '\\n');`,
			"const agentDir = process.env.PI_CODING_AGENT_DIR || '';",
			"if (agentDir && process.env.TMUX_PANE && sessionFile) {",
			"  const hbDir = join(agentDir, 'mux', 'heartbeats');",
			"  mkdirSync(hbDir, { recursive: true });",
			"  const safePane = process.env.TMUX_PANE.replace(/[^a-zA-Z0-9_-]/g, '_');",
			"  writeFileSync(join(hbDir, safePane + '.json'), JSON.stringify({ paneId: process.env.TMUX_PANE, sessionFile, cwd: process.cwd(), pid: process.pid, owner: process.env.TMUX_PANE, busy: false }));",
			"}",
			"setInterval(() => {}, 10_000);",
		].join("\n"),
		{ mode: 0o755 },
	);

	const confPath = join(homeDir, ".tmux.conf");
	writeFileSync(confPath, "set -g base-index 0\nset -g focus-events on\n");
	const installed = installTmuxConfBlock({
		homeDir,
		agentDir,
		tmuxSocket: socket,
		allowCustomSocket: true,
	});
	assert.equal(installed.path, confPath);
	assert.equal(installed.updated, true);
	// Idempotent re-install reports updated: false.
	assert.equal(
		installTmuxConfBlock({ homeDir, agentDir, tmuxSocket: socket, allowCustomSocket: true }).updated,
		false,
	);

	const tmuxEnv = { ...process.env, HOME: homeDir, TMUX_TMPDIR: tmuxTmpDir, PI_CODING_AGENT_DIR: agentDir };
	const scriptEnv = { ...tmuxEnv, TERM: "xterm-256color" };
	const runS = (args) =>
		execFileSync("tmux", ["-L", socket, ...args], {
			encoding: "utf8",
			env: tmuxEnv,
		}).trim();
	const runnerPath = join(process.cwd(), "pi/extensions/session-mux/runner.mjs");
	const piLaunch = { command: process.execPath, args: [fakePi] };

	try {
		// Create session 0 with window 0 (3 panes: Pi vis1, blank Pi with draft, shell in cwdC) and custom window 2 ("logs").
		const pVis1 = runS([
			"-f",
			confPath,
			"new-session",
			"-d",
			"-s",
			"0",
			"-x",
			"160",
			"-y",
			"40",
			"-c",
			cwdA,
			"-P",
			"-F",
			"#{pane_id}",
			"-e",
			`PI_CODING_AGENT_DIR=${agentDir}`,
			"-e",
			`PI_MUX_AGENT_DIR=${agentDir}`,
			"-e",
			`PI_MUX_TMUX_SOCKET=${socket}`,
			"--",
			process.execPath,
			runnerPath,
			process.execPath,
			fakePi,
			"--session",
			sessVis1,
		]);
		const pBlank = runS([
			"split-window",
			"-d",
			"-t",
			"0:0",
			"-h",
			"-l",
			"40%",
			"-c",
			cwdA,
			"-P",
			"-F",
			"#{pane_id}",
			"-e",
			`PI_CODING_AGENT_DIR=${agentDir}`,
			"-e",
			`PI_MUX_AGENT_DIR=${agentDir}`,
			"-e",
			`PI_MUX_TMUX_SOCKET=${socket}`,
			"--",
			process.execPath,
			runnerPath,
			process.execPath,
			fakePi,
		]);
		runS(["split-window", "-d", "-t", pBlank, "-v", "-l", "50%", "-c", cwdC]);
		runS(["new-window", "-d", "-t", "0:2", "-n", "logs", "-c", cwdB]);
		runS(["set-window-option", "-t", "0:2", "automatic-rename", "off"]);

		// Create session 2 with visible Pi vis2.
		const pVis2 = runS([
			"new-session",
			"-d",
			"-s",
			"2",
			"-x",
			"160",
			"-y",
			"40",
			"-c",
			cwdB,
			"-P",
			"-F",
			"#{pane_id}",
			"-e",
			`PI_CODING_AGENT_DIR=${agentDir}`,
			"-e",
			`PI_MUX_AGENT_DIR=${agentDir}`,
			"-e",
			`PI_MUX_TMUX_SOCKET=${socket}`,
			"--",
			process.execPath,
			runnerPath,
			process.execPath,
			fakePi,
			"--session",
			sessVis2,
		]);

		// Create _pi-mux pool with two parked chats.
		const pPark1 = runS([
			"new-session",
			"-d",
			"-s",
			"_pi-mux",
			"-c",
			cwdA,
			"-P",
			"-F",
			"#{pane_id}",
			"-e",
			`PI_CODING_AGENT_DIR=${agentDir}`,
			"-e",
			`PI_MUX_AGENT_DIR=${agentDir}`,
			"-e",
			`PI_MUX_TMUX_SOCKET=${socket}`,
			"--",
			process.execPath,
			runnerPath,
			process.execPath,
			fakePi,
			"--session",
			sessParked1,
		]);
		const pPark2 = runS([
			"new-window",
			"-d",
			"-t",
			"_pi-mux:",
			"-c",
			cwdB,
			"-P",
			"-F",
			"#{pane_id}",
			"-e",
			`PI_CODING_AGENT_DIR=${agentDir}`,
			"-e",
			`PI_MUX_AGENT_DIR=${agentDir}`,
			"-e",
			`PI_MUX_TMUX_SOCKET=${socket}`,
			"--",
			process.execPath,
			runnerPath,
			process.execPath,
			fakePi,
			"--session",
			sessParked2,
		]);

		const hbDir = muxRuntimePaths(agentDir).heartbeatsDir;
		await waitForCondition(
			() =>
				existsSync(heartbeatFilePath(hbDir, pVis1)) &&
				existsSync(heartbeatFilePath(hbDir, pVis2)) &&
				existsSync(heartbeatFilePath(hbDir, pPark1)) &&
				existsSync(heartbeatFilePath(hbDir, pPark2)),
			4000,
			"fake Pi panes did not publish heartbeats",
		);
		// Mark parked1 unreadDone: true and write drafts for blank pane and parked1.
		const park1HbPath = heartbeatFilePath(hbDir, pPark1);
		const park1Hb = JSON.parse(readFileSync(park1HbPath, "utf8"));
		writeFileSync(park1HbPath, JSON.stringify({ ...park1Hb, unreadDone: true }));
		writeEditorDraft({ agentDir, paneId: pBlank, cwd: cwdA, text: "blank pane unsent\nline two" });
		writeEditorDraft({ agentDir, paneId: pPark1, sessionFile: sessParked1, cwd: cwdA, text: "parked draft" });

		// Swap pPark2 with pVis1 to prove post-swap pane mapping is captured.
		runS(["swap-pane", "-s", pPark2, "-t", pVis1]);
		const savedBeforeKill = saveTmuxWorkspaceSnapshot({
			agentDir,
			tmuxSocket: socket,
			force: true,
			piLaunch,
		});
		assert.equal(savedBeforeKill.saved, true);
		assert.equal(savedBeforeKill.snapshot.sessions.length, 2);
		assert.equal(savedBeforeKill.snapshot.parkedSessions.length, 2);
		const win0Snap = savedBeforeKill.snapshot.sessions.find((s) => s.name === "0").windows.find((w) => w.index === 0);
		assert.equal(win0Snap.panes[0].sessionFile, sessParked2);
		assert.equal(win0Snap.panes[1].kind, "pi");
		assert.equal(win0Snap.panes[1].sessionFile, null);
		assert.equal(win0Snap.panes[2].kind, "shell");
		assert.equal(win0Snap.panes[2].cwd, cwdC);

		// Kill tmux server and wait > 900ms so teardown hooks cannot clobber workspace.json.
		await killAndWaitTmuxSocket(socket, tmuxTmpDir);
		await new Promise((r) => setTimeout(r, 950));
		const afterKillSnap = readTmuxWorkspaceSnapshot(agentDir);
		assert.equal(afterKillSnap.sessions.length, 2);
		assert.equal(afterKillSnap.parkedSessions.length, 2);

		// Guard check 1: detached new-session -d skips auto-restore.
		execFileSync("tmux", ["-L", socket, "-f", confPath, "new-session", "-d", "-s", "0"], {
			env: tmuxEnv,
		});
		await new Promise((r) => setTimeout(r, 400));
		assert.equal(runS(["list-sessions", "-F", "#{session_name}"]), "0");
		await killAndWaitTmuxSocket(socket, tmuxTmpDir);

		// Guard check 2: named session -s custom skips auto-restore.
		const customProc = spawn(
			"script",
			["-qec", `tmux -L ${socket} -f ${confPath} new-session -s custom`, "/dev/null"],
			{
				env: scriptEnv,
				stdio: "ignore",
			},
		);
		await new Promise((r) => setTimeout(r, 500));
		try {
			assert.equal(runS(["list-sessions", "-F", "#{session_name}"]), "custom");
		} finally {
			await killAndWaitTmuxSocket(socket, tmuxTmpDir);
			customProc.kill("SIGTERM");
		}

		// Guard check 3: explicit command skips auto-restore.
		const cmdProc = spawn("script", ["-qec", `tmux -L ${socket} -f ${confPath} new-session 'sleep 3'`, "/dev/null"], {
			env: scriptEnv,
			stdio: "ignore",
		});
		await new Promise((r) => setTimeout(r, 500));
		try {
			assert.equal(runS(["list-sessions", "-F", "#{session_name}"]), "0");
		} finally {
			await killAndWaitTmuxSocket(socket, tmuxTmpDir);
			cmdProc.kill("SIGTERM");
		}

		// Guard check 4: custom socket without allow_socket skips auto-restore.
		const deniedConf = join(homeDir, "denied.conf");
		writeFileSync(
			deniedConf,
			readFileSync(confPath, "utf8").replace("set-option -g @pi_mux_workspace_allow_socket 1\n", ""),
		);
		const deniedProc = spawn("script", ["-qec", `tmux -L ${socket} -f ${deniedConf}`, "/dev/null"], {
			env: scriptEnv,
			stdio: "ignore",
		});
		await new Promise((r) => setTimeout(r, 500));
		try {
			assert.equal(runS(["list-sessions", "-F", "#{session_name}"]), "0");
		} finally {
			await killAndWaitTmuxSocket(socket, tmuxTmpDir);
			deniedProc.kill("SIGTERM");
		}

		// Guard checks must not overwrite the saved 2-session workspace snapshot.
		assert.equal(readTmuxWorkspaceSnapshot(agentDir).sessions.length, 2);

		// Clear spawn log right before real auto-restore boot.
		writeFileSync(spawnLog, "");
		const restoreProc = spawn("script", ["-qec", `tmux -L ${socket} -f ${confPath}`, "/dev/null"], {
			env: scriptEnv,
			stdio: "ignore",
		});
		try {
			await waitForCondition(
				() => {
					try {
						const sessions = runS(["list-sessions", "-F", "#{session_name}"]).split("\n");
						return sessions.includes("0") && sessions.includes("2");
					} catch {
						return false;
					}
				},
				5000,
				"auto-restore did not recreate sessions 0 and 2",
			);
			await waitForCondition(
				() => existsSync(spawnLog) && readFileSync(spawnLog, "utf8").trim().split("\n").filter(Boolean).length >= 3,
				5000,
				"visible Pi panes did not spawn after restore",
			);

			const winList = runS([
				"list-windows",
				"-a",
				"-F",
				"#{session_name}:#{window_index}:#{window_name}:#{automatic-rename}:#{window_panes}",
			]);
			assert.match(winList, /0:0:[^:]+:\d+:3/);
			assert.match(winList, /0:2:logs:0:1/);
			assert.match(winList, /2:0:[^:]+:\d+:1/);

			const paneList = runS(["list-panes", "-t", "0:0", "-F", "#{pane_index}:#{pane_current_path}"]);
			assert.match(paneList, new RegExp(`2:${cwdC.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}`));

			// _pi-mux must stay empty (lazy restore).
			assert.doesNotMatch(runS(["list-sessions", "-F", "#{session_name}"]), /^_pi-mux$/m);
			const dormant = readDormantSessions(agentDir);
			assert.deepEqual(dormant.map((d) => d.sessionFile).sort(), [sessParked1, sessVis1].sort());
			assert.equal(dormant.find((d) => d.sessionFile === sessParked1)?.unreadDone, true);
			assert.equal(readSessionEditorDraft({ agentDir, sessionFile: sessParked1 }), "parked draft");

			const spawns = readFileSync(spawnLog, "utf8")
				.trim()
				.split("\n")
				.filter(Boolean)
				.map((line) => JSON.parse(line));
			assert.equal(spawns.filter((s) => s.sessionFile === sessParked2).length, 1);
			assert.equal(spawns.filter((s) => s.sessionFile === sessVis2).length, 1);
			const blankSpawn = spawns.find((s) => s.sessionFile === null);
			assert.ok(blankSpawn, "expected blank Pi pane spawn");
			assert.equal(blankSpawn.handoffText, "blank pane unsent\nline two");
		} finally {
			await killAndWaitTmuxSocket(socket, tmuxTmpDir);
			restoreProc.kill("SIGTERM");
		}

		assert.equal(uninstallTmuxConfBlock({ homeDir }).removed, true);
		assert.equal(uninstallTmuxConfBlock({ homeDir }).removed, false);
	} finally {
		await killAndWaitTmuxSocket(socket, tmuxTmpDir);
		if (prevTmuxTmpDir === undefined) delete process.env.TMUX_TMPDIR;
		else process.env.TMUX_TMPDIR = prevTmuxTmpDir;
		rmSync(root, { recursive: true, force: true });
	}
});

test("Alt+X and Alt+D global shortcuts close/delete current session with busy/delete confirmation and guards", async () => {
	await withHermeticEnv(async ({ root }) => {
		const prevTmux = process.env.TMUX;
		const prevPane = process.env.TMUX_PANE;
		delete process.env.TMUX;
		delete process.env.TMUX_PANE;
		try {
			const makeHarness = () => {
				const commands = new Map();
				const shortcuts = new Map();
				const eventListeners = new Map();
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
					events: {
						on(name, cb) {
							const list = eventListeners.get(name) ?? [];
							list.push(cb);
							eventListeners.set(name, list);
							return () => {};
						},
						emit(name, payload) {
							for (const cb of eventListeners.get(name) ?? []) cb(payload);
						},
					},
				};
				sessionMuxExtension(fakePi);
				return {
					altX: shortcuts.get("alt+x"),
					altD: shortcuts.get("alt+d"),
					sessionsCmd: commands.get("sessions"),
					sent,
					emit: fakePi.events.emit,
				};
			};

			const makeSessionFile = (name) => {
				const p = join(root, name);
				writeFileSync(
					p,
					`${JSON.stringify({ type: "session", version: 3, id: name, cwd: root })}\n${JSON.stringify({
						type: "message",
						message: { role: "user", content: [{ type: "text", text: "keep me" }] },
					})}\n`,
				);
				return p;
			};

			const makeCtx = ({ sessionFile, isIdle = true, hasUI = true, confirm, abort, notify, setWorkingVisible }) => {
				return {
					mode: "tui",
					cwd: root,
					hasUI,
					isIdle: () => isIdle,
					abort: abort ?? (() => {}),
					sessionManager: {
						getSessionFile: () => sessionFile,
						getSessionName: () => "demo-session",
						getBranch: () => [],
						getHeader: () => ({ cwd: root }),
					},
					ui: {
						theme: { appearance: "dark" },
						...(confirm ? { confirm } : {}),
						notify: notify ?? (() => {}),
						...(setWorkingVisible ? { setWorkingVisible } : {}),
					},
				};
			};

			const makeCmdCtx = (sessionFile) => {
				let activeFile = sessionFile;
				return {
					mode: "tui",
					cwd: root,
					hasUI: true,
					isIdle: () => true,
					newSession: async () => {
						activeFile = join(root, "replacement.jsonl");
						return { cancelled: false };
					},
					sessionManager: {
						getSessionFile: () => activeFile,
						getSessionName: () => "demo-session",
						getBranch: () => [],
						getHeader: () => ({ cwd: root }),
					},
					ui: {
						theme: { appearance: "dark" },
						notify() {},
					},
				};
			};

			// 1. Idle Alt+X closes immediately without prompting and keeps the session file on disk.
			{
				const h = makeHarness();
				assert.ok(h.altX);
				assert.ok(h.altD);
				const file = makeSessionFile("idle-close.jsonl");
				let confirms = 0;
				const ctx = makeCtx({
					sessionFile: file,
					confirm: async () => {
						confirms += 1;
						return true;
					},
				});
				await h.altX(ctx);
				assert.equal(confirms, 0);
				assert.deepEqual(h.sent, [["/sessions --apply-pending", { expandPromptTemplates: true }]]);
				await h.sessionsCmd("--apply-pending", makeCmdCtx(file));
				assert.equal(existsSync(file), true);
			}

			// 2a. Busy Alt+X (!ctx.isIdle()) prompts; declining keeps session open and restores working indicator.
			{
				const h = makeHarness();
				const file = makeSessionFile("busy-close.jsonl");
				const confirms = [];
				let aborts = 0;
				let workingShown = 0;
				const declineCtx = makeCtx({
					sessionFile: file,
					isIdle: false,
					abort: () => {
						aborts += 1;
					},
					setWorkingVisible: (v) => {
						if (v) workingShown += 1;
					},
					confirm: async (title, body) => {
						confirms.push([title, body]);
						return false;
					},
				});
				await h.altX(declineCtx);
				assert.equal(confirms.length, 1);
				assert.match(confirms[0][0], /Close "demo-session"\?/);
				assert.equal(aborts, 0);
				assert.equal(workingShown, 1);
				assert.equal(h.sent.length, 0);

				// Confirming aborts and closes.
				const acceptCtx = makeCtx({
					sessionFile: file,
					isIdle: false,
					abort: () => {
						aborts += 1;
					},
					confirm: async () => true,
				});
				await h.altX(acceptCtx);
				assert.equal(aborts, 1);
				assert.deepEqual(h.sent, [["/sessions --apply-pending", { expandPromptTemplates: true }]]);
			}

			// 2b. Remote busy (gemini-web:busy) prompts on Alt+X even when ctx.isIdle() is true.
			{
				const h = makeHarness();
				h.emit("gemini-web:busy", { busy: true });
				const file = makeSessionFile("remote-busy.jsonl");
				let confirms = 0;
				let workingShown = 0;
				await h.altX(
					makeCtx({
						sessionFile: file,
						isIdle: true,
						setWorkingVisible: (v) => {
							if (v) workingShown += 1;
						},
						confirm: async () => {
							confirms += 1;
							return false;
						},
					}),
				);
				assert.equal(confirms, 1);
				assert.equal(workingShown, 0);
				assert.equal(h.sent.length, 0);
			}

			// 3. Alt+D always prompts even when idle; decline keeps file, confirm deletes it.
			{
				const h = makeHarness();
				const file = makeSessionFile("perm-delete.jsonl");
				const confirms = [];
				const declineCtx = makeCtx({
					sessionFile: file,
					isIdle: true,
					confirm: async (title, body) => {
						confirms.push([title, body]);
						return false;
					},
				});
				await h.altD(declineCtx);
				assert.equal(confirms.length, 1);
				assert.match(confirms[0][0], /Delete "demo-session" permanently\?/);
				assert.equal(existsSync(file), true);
				assert.equal(h.sent.length, 0);

				const acceptCtx = makeCtx({
					sessionFile: file,
					isIdle: true,
					confirm: async () => true,
				});
				await h.altD(acceptCtx);
				assert.deepEqual(h.sent, [["/sessions --apply-pending", { expandPromptTemplates: true }]]);
				await h.sessionsCmd("--apply-pending", makeCmdCtx(file));
				assert.equal(existsSync(file), false);
			}

			// 4. Non-interactive context never deletes silently or aborts a busy session.
			{
				const h = makeHarness();
				const file = makeSessionFile("no-ui.jsonl");
				const notices = [];
				let aborts = 0;
				await h.altD(
					makeCtx({
						sessionFile: file,
						hasUI: false,
						notify: (msg, level) => notices.push([msg, level]),
					}),
				);
				await h.altX(
					makeCtx({
						sessionFile: file,
						isIdle: false,
						hasUI: true,
						abort: () => {
							aborts += 1;
						},
						notify: (msg, level) => notices.push([msg, level]),
					}),
				);
				assert.equal(notices.length, 2);
				assert.equal(notices[0][1], "warning");
				assert.equal(notices[1][1], "warning");
				assert.equal(aborts, 0);
				assert.equal(h.sent.length, 0);
				assert.equal(existsSync(file), true);
			}

			// 5. Re-entrancy guard: second Alt+D while confirm is pending invokes confirm only once.
			{
				const h = makeHarness();
				const file = makeSessionFile("reentrant.jsonl");
				let confirms = 0;
				let resolveConfirm;
				const confirmPromise = new Promise((resolve) => {
					resolveConfirm = resolve;
				});
				const ctx = makeCtx({
					sessionFile: file,
					isIdle: true,
					confirm: () => {
						confirms += 1;
						return confirmPromise;
					},
				});
				const p1 = h.altD(ctx);
				const p2 = h.altD(ctx);
				resolveConfirm(false);
				await Promise.all([p1, p2]);
				assert.equal(confirms, 1);
				assert.equal(existsSync(file), true);
			}
		} finally {
			if (prevTmux === undefined) delete process.env.TMUX;
			else process.env.TMUX = prevTmux;
			if (prevPane === undefined) delete process.env.TMUX_PANE;
			else process.env.TMUX_PANE = prevPane;
		}
	});
});

test("SessionMuxPicker search and rename inputs delete previous word on ctrl+backspace, alt+backspace, and ctrl+w", () => {
	const root = mkdtempSync(join(tmpdir(), "smux-word-del-"));
	try {
		const fCur = join(root, "cur.jsonl");
		writeFileSync(fCur, `${JSON.stringify({ type: "session", version: 3, id: "cur", cwd: root })}\n`);
		const picker = new SessionMuxPicker({
			tui: makeFakeTui(120, 30),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: root,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({
				live: [
					{
						paneId: "%1",
						sessionFile: fCur,
						cwd: root,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "one two three",
					},
				],
				poolPanes: new Set(),
			}),
			loadSavedSessions: async () => [],
			initialSavedSessions: [],
			onDone: () => {},
			homeDir: root,
			disableTimers: true,
		});

		// Main search
		picker.handleInput("/");
		for (const ch of "alpha beta gamma delta") picker.handleInput(ch);
		assert.equal(picker.query, "alpha beta gamma delta");
		picker.handleInput("\x1b[127;5u");
		assert.equal(picker.query, "alpha beta gamma ");
		picker.handleInput("\x1b\x7f");
		assert.equal(picker.query, "alpha beta ");
		picker.handleInput("\x17");
		assert.equal(picker.query, "alpha ");
		// CSI-u ctrl+h (\x1b[104;5u) deletes word while plain Backspace (\x7f) deletes one char
		for (const ch of "beta gamma") picker.handleInput(ch);
		picker.handleInput("\x1b[104;5u");
		assert.equal(picker.query, "alpha beta ");
		picker.handleInput("\x7f");
		assert.equal(picker.query, "alpha beta");
		picker.handleInput("\x1b"); // exit search

		// Rename mode
		picker.handleInput("r");
		picker.handleInput("\x1b[127;5u");
		let rendered = picker.render(120).map(stripAnsi).join("\n");
		assert.match(rendered, /Rename: one two _/);
		picker.handleInput("\x1b[104;5u");
		rendered = picker.render(120).map(stripAnsi).join("\n");
		assert.match(rendered, /Rename: one _/);
		picker.handleInput("\x7f");
		rendered = picker.render(120).map(stripAnsi).join("\n");
		assert.match(rendered, /Rename: one_/);
		picker.handleInput("\x1b\x7f");
		rendered = picker.render(120).map(stripAnsi).join("\n");
		assert.match(rendered, /Rename: _/);
		picker.handleInput("\x1b");
		picker.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("slice B: overlapping markUnreadIfNotViewed + focus-in + focus-out keeps blur sequencing alive", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-vis-blur-seq-"));
	const agentDir = join(root, "agent");
	const fakeBinDir = join(root, "bin");
	mkdirSync(agentDir, { recursive: true });
	mkdirSync(fakeBinDir, { recursive: true });
	const logPath = join(root, "tmux-calls.log");
	const fakeTmux = join(fakeBinDir, "tmux");
	writeFileSync(
		fakeTmux,
		`#!/bin/sh
echo "$*" >> "${logPath}"
case "$1" in
  display-message)
    sleep 0.08
    printf 'main\\t1\\t0\\t1\\n'
    ;;
  list-panes)
    printf '%%1\\n'
    ;;
  *)
    exit 0
    ;;
esac
`,
		"utf8",
	);
	chmodSync(fakeTmux, 0o755);

	const prevPath = process.env.PATH;
	const prevTmux = process.env.TMUX;
	const prevPane = process.env.TMUX_PANE;
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	process.env.PATH = `${fakeBinDir}:${prevPath ?? ""}`;
	process.env.TMUX = "/tmp/fake-tmux,1,0";
	process.env.TMUX_PANE = "%1";
	process.env.PI_CODING_AGENT_DIR = agentDir;

	const handlers = new Map();
	const events = new Map();
	let terminalInputHandler = null;
	let blurCount = 0;
	const pi = {
		on: (name, fn) => {
			const list = handlers.get(name) ?? [];
			list.push(fn);
			handlers.set(name, list);
		},
		registerCommand: () => {},
		registerShortcut: () => {},
		events: {
			on: (name, fn) => {
				const list = events.get(name) ?? [];
				list.push(fn);
				events.set(name, list);
				return () => {};
			},
			emit: (name, payload) => {
				if (name === "mux:blur") blurCount += 1;
				for (const fn of events.get(name) ?? []) fn(payload);
			},
		},
	};
	const ctx = {
		hasUI: true,
		mode: "print",
		cwd: root,
		isIdle: () => true,
		sessionManager: {
			getSessionFile: () => join(root, "sess.jsonl"),
			getSessionName: () => "",
			getBranch: () => [],
			getEntries: () => [],
			getHeader: () => null,
		},
		ui: {
			theme: { fg: (_k, s) => s, bold: (s) => s, bg: (_k, s) => s },
			notify: () => {},
			setStatus: () => {},
			getEditorText: () => "",
			setEditorText: () => {},
			onTerminalInput: (fn) => {
				terminalInputHandler = fn;
				return () => {
					terminalInputHandler = null;
				};
			},
		},
	};

	try {
		sessionMuxExtension(pi, { reloadInstanceId: "slice-b-blur-seq" });
		for (const fn of handlers.get("session_start") ?? []) await fn({ reason: "startup" }, ctx);
		for (const fn of handlers.get("agent_settled") ?? []) await fn({ aborted: false }, ctx);
		assert.ok(terminalInputHandler, "expected onTerminalInput handler");
		terminalInputHandler("\x1b[I");
		terminalInputHandler("\x1b[O");

		await waitForCondition(
			() => {
				if (!existsSync(logPath)) return false;
				const displayCalls = readFileSync(logPath, "utf8")
					.split("\n")
					.filter((line) => line.startsWith("display-message"));
				return displayCalls.length >= 2 && blurCount >= 1;
			},
			1500,
			"expected at least 2 tmux display-message probes and >= 1 blur emission",
		);
	} finally {
		for (const fn of handlers.get("session_shutdown") ?? []) await fn({ reason: "quit" }, ctx);
		clearSessionMuxReloadGuards();
		if (prevPath === undefined) delete process.env.PATH;
		else process.env.PATH = prevPath;
		if (prevTmux === undefined) delete process.env.TMUX;
		else process.env.TMUX = prevTmux;
		if (prevPane === undefined) delete process.env.TMUX_PANE;
		else process.env.TMUX_PANE = prevPane;
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		rmSync(root, { recursive: true, force: true });
	}
});

test("slice B: tmuxDoubleQuote escapes #(…) and isValidTmuxSocket rejects traversal/flags/metachars", () => {
	assert.equal(tmuxDoubleQuote("echo #(id)"), '"echo ##(id)"');
	assert.equal(tmuxDoubleQuote("echo #(id)", false), '"echo #(id)"');
	assert.equal(tmuxDoubleQuote('a\\b"c$d#e'), '"a\\\\b\\"c\\$d##e"');

	assert.equal(isValidTmuxSocket("default"), true);
	assert.equal(isValidTmuxSocket("pi_mux-1.2"), true);
	assert.equal(isValidTmuxSocket("../evil"), false);
	assert.equal(isValidTmuxSocket("a..b"), false);
	assert.equal(isValidTmuxSocket("-L"), false);
	assert.equal(isValidTmuxSocket("sock;id"), false);
	assert.equal(isValidTmuxSocket("sock$(id)"), false);
	assert.equal(isValidTmuxSocket(""), false);
});

test("slice B: draft deduplication skips disk writes for unchanged and empty text", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-draft-dedup-"));
	const agentDir = join(root, "agent");
	const sessFile = join(root, "sess.jsonl");
	mkdirSync(agentDir, { recursive: true });
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	const prevTmux = process.env.TMUX;
	const prevPane = process.env.TMUX_PANE;
	process.env.PI_CODING_AGENT_DIR = agentDir;
	delete process.env.TMUX;
	delete process.env.TMUX_PANE;

	const handlers = new Map();
	let terminalInputHandler = null;
	let editorText = "";
	const pi = {
		on: (name, fn) => {
			const list = handlers.get(name) ?? [];
			list.push(fn);
			handlers.set(name, list);
		},
		registerCommand: () => {},
		registerShortcut: () => {},
		events: { on: () => () => {}, emit: () => {} },
	};
	const ctx = {
		hasUI: true,
		mode: "print",
		cwd: root,
		isIdle: () => true,
		sessionManager: {
			getSessionFile: () => sessFile,
			getSessionName: () => "",
			getEntries: () => [],
		},
		ui: {
			theme: { fg: (_k, s) => s, bold: (s) => s, bg: (_k, s) => s },
			notify: () => {},
			setStatus: () => {},
			getEditorText: () => editorText,
			setEditorText: (next) => {
				editorText = next;
			},
			onTerminalInput: (fn) => {
				terminalInputHandler = fn;
				return () => {
					terminalInputHandler = null;
				};
			},
		},
	};

	try {
		sessionMuxExtension(pi, { reloadInstanceId: "slice-b-draft-dedup" });
		for (const fn of handlers.get("session_start") ?? []) await fn({ reason: "startup" }, ctx);
		assert.ok(terminalInputHandler);

		const dPath = sessionDraftPath(join(agentDir, "mux", "drafts"), sessFile);
		// Empty initial draft should not write to disk.
		terminalInputHandler("a");
		await new Promise((r) => setTimeout(r, 250));
		assert.equal(existsSync(dPath), false);

		// First non-empty edit persists once.
		editorText = "hello draft";
		terminalInputHandler("t");
		await waitForCondition(() => existsSync(dPath), 1000, "draft file was not written");
		const firstMtime = statSync(dPath).mtimeMs;

		// Unchanged text should skip disk write.
		await new Promise((r) => setTimeout(r, 50));
		terminalInputHandler("x");
		await new Promise((r) => setTimeout(r, 250));
		assert.equal(statSync(dPath).mtimeMs, firstMtime);
	} finally {
		for (const fn of handlers.get("session_shutdown") ?? []) await fn({ reason: "quit" }, ctx);
		clearSessionMuxReloadGuards();
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		if (prevTmux === undefined) delete process.env.TMUX;
		else process.env.TMUX = prevTmux;
		if (prevPane === undefined) delete process.env.TMUX_PANE;
		else process.env.TMUX_PANE = prevPane;
		rmSync(root, { recursive: true, force: true });
	}
});

test("formatShiftMouseCaptureSeq and OpenedSessionsSidebar Shift+Click force-delete on Line-1 × with busy guard", async () => {
	assert.equal(formatShiftMouseCaptureSeq(true, false), "\x1b[>1s");
	assert.equal(formatShiftMouseCaptureSeq(false, false), "\x1b[>0s");
	assert.equal(formatShiftMouseCaptureSeq(true, true), "\x1bPtmux;\x1b\x1b[>1s\x1b\\");
	assert.equal(formatShiftMouseCaptureSeq(false, true), "\x1bPtmux;\x1b\x1b[>0s\x1b\\");

	const root = mkdtempSync(join(tmpdir(), "smux-shift-click-"));
	try {
		const repo = initTempGitRepo(root, "proj", "main");
		const fCur = join(repo, "cur.jsonl");
		const fIdle = join(repo, "idle.jsonl");
		const fIdle2 = join(repo, "idle2.jsonl");
		const fBusy = join(repo, "busy.jsonl");
		for (const f of [fCur, fIdle, fIdle2, fBusy]) {
			writeFileSync(f, `${JSON.stringify({ type: "session", version: 3, id: f, cwd: repo })}\n`);
		}
		const longTitle = "Very long wrapped idle session title for testing line two and three";
		const cache = {
			getBatch: async () => ({
				[fIdle2]: {
					cid: "22222222-2222-4222-8222-222222222222",
					status: "done",
					goal: longTitle,
					pill: "1/2",
					doneCount: 1,
					totalCount: 2,
				},
			}),
			dispose() {},
		};
		const live = [
			{
				paneId: "%1",
				sessionFile: fCur,
				cwd: repo,
				pid: process.pid,
				owner: "%1",
				busy: false,
				label: "Current Idle",
			},
			{ paneId: "%2", sessionFile: fIdle, cwd: repo, pid: process.pid, owner: "%1", busy: false, label: "Idle One" },
			{ paneId: "%3", sessionFile: fIdle2, cwd: repo, pid: process.pid, owner: "%1", busy: false, label: longTitle },
			{ paneId: "%4", sessionFile: fBusy, cwd: repo, pid: process.pid, owner: "%1", busy: true, label: "Busy Task" },
		];
		const switched = [];
		const closed = [];
		const deleted = [];
		const currentOps = [];
		let unfocused = 0;
		const sidebar = new OpenedSessionsSidebar({
			tui: { terminal: { columns: 100, rows: 30 }, requestRender() {} },
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: repo,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({ live: [...live], poolPanes: new Set(["%2", "%3", "%4"]) }),
			onSwitch: (it) => switched.push(it.sessionFile),
			onClose: async (it) => {
				closed.push(it.sessionFile);
				return { ok: true };
			},
			onArchive: async () => ({ ok: true }),
			onDelete: async (it) => {
				deleted.push(it.sessionFile);
				const idx = live.findIndex((hb) => hb.sessionFile === it.sessionFile);
				if (idx >= 0) live.splice(idx, 1);
				return { ok: true, method: "unlink", agyStatus: "skipped-no-cid" };
			},
			onCurrentOp: (op, it) => currentOps.push([op, it.sessionFile]),
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {
				unfocused += 1;
			},
			appDataDirs: [],
			homeDir: root,
			disableTimers: true,
		});
		// Let async progress batch settle so Idle Two becomes a 3-line card (2 wrapped lines + pill row)
		await new Promise((r) => setTimeout(r, 20));
		const width = 30; // innerW = 28, × at x = 27

		// Keyboard "d" on idle row still requires confirmation
		sidebar.setFocused(true);
		sidebar.handleInput("d");
		assert.match(sidebar.render(width).map(stripAnsi).join("\n"), /Delete "Current Idle"\?/);

		// Shift+Click on Line-1 × of idle background row deletes immediately, clears stale confirm, and does NOT focus
		const lines1 = sidebar.render(width).map(stripAnsi);
		const idleOneY = lines1.findIndex((l) => l.includes("Idle One"));
		assert.ok(idleOneY >= 2);
		const idleDelRes = sidebar.handleMouse({
			type: "press",
			button: "left",
			x: 27,
			y: idleOneY,
			shift: true,
			alt: false,
			ctrl: false,
		});
		assert.deepEqual(idleDelRes, { handled: true, render: true });
		await new Promise((r) => setTimeout(r, 20));
		assert.deepEqual(closed, []);
		assert.deepEqual(deleted, [fIdle]);
		assert.doesNotMatch(sidebar.render(width).map(stripAnsi).join("\n"), /Delete "Current Idle"\?/);

		// Shift+Click on spacer row is inert; Shift+Click on Line 2 & Line 3 at × column switches instead of deleting
		const lines2 = sidebar.render(width).map(stripAnsi);
		const idleTwoY = lines2.findIndex((l) => l.includes("Very long wrapped"));
		assert.ok(idleTwoY >= 3);
		assert.deepEqual(
			sidebar.handleMouse({
				type: "press",
				button: "left",
				x: 5,
				y: idleTwoY - 1,
				shift: true,
				alt: false,
				ctrl: false,
			}),
			{ handled: true, render: false },
		);
		sidebar.handleMouse({
			type: "press",
			button: "left",
			x: 27,
			y: idleTwoY + 1,
			shift: true,
			alt: false,
			ctrl: false,
		});
		sidebar.handleMouse({
			type: "press",
			button: "left",
			x: 27,
			y: idleTwoY + 2,
			shift: true,
			alt: false,
			ctrl: false,
		});
		await new Promise((r) => setTimeout(r, 20));
		assert.deepEqual(deleted, [fIdle]);
		assert.deepEqual(switched, [fIdle2, fIdle2]);

		// Shift+Click on Line-1 × of busy row opens inline delete confirmation and focuses sidebar
		const lines3 = sidebar.render(width).map(stripAnsi);
		const busyY = lines3.findIndex((l) => l.includes("Busy Task"));
		assert.ok(busyY >= 2);
		const busyShiftRes = sidebar.handleMouse({
			type: "press",
			button: "left",
			x: 27,
			y: busyY,
			shift: true,
			alt: false,
			ctrl: false,
		});
		assert.deepEqual(busyShiftRes, { handled: true, focus: true, render: true });
		assert.match(sidebar.render(width).map(stripAnsi).join("\n"), /Delete "Busy Task"\?/);
		sidebar.handleInput("n");
		await new Promise((r) => setTimeout(r, 20));
		assert.deepEqual(deleted, [fIdle]);

		// Confirming Shift+Click delete on busy row runs onDelete
		sidebar.handleMouse({ type: "press", button: "left", x: 27, y: busyY, shift: true, alt: false, ctrl: false });
		sidebar.handleInput("y");
		await new Promise((r) => setTimeout(r, 20));
		assert.deepEqual(deleted, [fIdle, fBusy]);

		// Shift+Click on Line-1 × of idle current row unfocuses and invokes onCurrentOp("delete", item)
		const lines4 = sidebar.render(width).map(stripAnsi);
		const curY = lines4.findIndex((l) => l.includes("Current Idle"));
		assert.ok(curY >= 2);
		const unfocusBeforeCur = unfocused;
		const curShiftRes = sidebar.handleMouse({
			type: "press",
			button: "left",
			x: 27,
			y: curY,
			shift: true,
			alt: false,
			ctrl: false,
		});
		assert.deepEqual(curShiftRes, { handled: true, render: true });
		assert.equal(unfocused, unfocusBeforeCur + 1);
		assert.deepEqual(currentOps, [["delete", fCur]]);
		assert.deepEqual(closed, []);

		sidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("TuiAltScreen dispatches raw SGR Shift+Left-Click bytes through RightDock to delete idle background row", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-sgr-shift-"));
	let dockHandle = null;
	let tui = null;
	let sidebar = null;
	try {
		const repo = initTempGitRepo(root, "proj", "main");
		const fCur = join(repo, "cur.jsonl");
		const fBg = join(repo, "bg.jsonl");
		writeFileSync(fCur, `${JSON.stringify({ type: "session", version: 3, id: "cur", cwd: repo })}\n`);
		writeFileSync(fBg, `${JSON.stringify({ type: "session", version: 3, id: "bg", cwd: repo })}\n`);
		let sendInput = null;
		tui = new TuiAltScreen(
			{
				columns: 100,
				rows: 24,
				kittyProtocolActive: false,
				start(onInput) {
					sendInput = onInput;
				},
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

		const closed = [];
		const deleted = [];
		sidebar = new OpenedSessionsSidebar({
			tui,
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: repo,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: () => ({
				live: [
					{ paneId: "%1", sessionFile: fCur, cwd: repo, pid: process.pid, owner: "%1", busy: false, label: "Cur" },
					{
						paneId: "%2",
						sessionFile: fBg,
						cwd: repo,
						pid: process.pid,
						owner: "%1",
						busy: false,
						label: "BgIdle",
					},
				],
				poolPanes: new Set(["%2"]),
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
			onUnfocus: () => dockHandle?.unfocus(),
			appDataDirs: [],
			homeDir: root,
			disableTimers: true,
		});
		const dock = getOrCreateRightDock(tui);
		assert.ok(dock);
		dockHandle = dock.register({
			id: "session-mux-opened-test",
			side: "left",
			priority: 10,
			component: sidebar,
			isVisible: () => true,
			preferredWidth: () => 26,
			onFocusChange: (f) => sidebar.setFocused(f),
		});
		tui.renderNow();
		const screen = tui.getScreenLines().map(stripAnsi);
		const rowY = screen.findIndex((l) => l.includes("BgIdle"));
		assert.ok(rowY >= 2);
		const closeX = screen[rowY].indexOf("×");
		assert.ok(closeX > 0);
		assert.ok(sendInput);

		// Raw SGR Shift+Left press (button=4) + release at 1-based terminal coordinates
		sendInput(`\x1b[<4;${closeX + 1};${rowY + 1}M`);
		sendInput(`\x1b[<4;${closeX + 1};${rowY + 1}m`);
		await new Promise((r) => setTimeout(r, 20));
		assert.deepEqual(deleted, [fBg]);
		assert.deepEqual(closed, []);
		assert.equal(dockHandle.isFocused(), false);
	} finally {
		dockHandle?.dispose();
		sidebar?.dispose();
		tui?.stop({ preserveScreen: true });
		rmSync(root, { recursive: true, force: true });
	}
});

test("sessionMuxExtension manages XTSHIFTESCAPE across mount, hide/show, focus, park/unpark, reload, and quit", async () => {
	clearSessionMuxReloadGuards();
	await withHermeticEnv(async ({ root, agentDir }) => {
		const origPath = process.env.PATH;
		const binDir = join(root, "bin");
		const visFile = join(root, "tmux-vis");
		mkdirSync(binDir, { recursive: true });
		writeFileSync(visFile, "work\t1\t1\t1\n");
		const tmuxMock = join(binDir, "tmux");
		writeFileSync(
			tmuxMock,
			[
				"#!/usr/bin/env bash",
				'if [[ "$*" == *"display-message"* ]]; then',
				`  cat ${JSON.stringify(visFile)}`,
				"  exit 0",
				"fi",
				"exit 0",
			].join("\n"),
		);
		chmodSync(tmuxMock, 0o755);
		process.env.PATH = `${binDir}:${origPath ?? ""}`;
		process.env.TMUX = "/tmp/tmux-mock,1,0";
		process.env.TMUX_PANE = "%77";

		const cwd = join(root, "proj");
		mkdirSync(cwd, { recursive: true });
		const sessionFile = join(cwd, "s1.jsonl");
		writeFileSync(sessionFile, `${JSON.stringify({ type: "session", version: 3, id: "s1", cwd })}\n`);

		const writes = [];
		const tui = new TuiAltScreen(
			{
				columns: 100,
				rows: 24,
				kittyProtocolActive: false,
				start() {},
				stop() {},
				async drainInput() {},
				write(seq) {
					writes.push(seq);
				},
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
		setActiveTui(tui);

		const ENABLE_TMUX = "\x1bPtmux;\x1b\x1b[>1s\x1b\\";
		const DISABLE_TMUX = "\x1bPtmux;\x1b\x1b[>0s\x1b\\";
		const shiftWrites = () => writes.filter((s) => s === ENABLE_TMUX || s === DISABLE_TMUX);

		const handlers = new Map();
		const commands = new Map();
		let termInput = null;
		const pi = {
			events: { on: () => () => {}, emit() {} },
			on(name, fn) {
				if (!handlers.has(name)) handlers.set(name, []);
				handlers.get(name).push(fn);
			},
			registerCommand(name, def) {
				commands.set(name, def.handler);
			},
			registerShortcut() {},
			setSessionName() {},
			sendUserMessage() {},
		};
		const ctx = {
			mode: "tui",
			hasUI: true,
			cwd,
			isIdle: () => true,
			abort() {},
			shutdown() {},
			sessionManager: {
				getSessionFile: () => sessionFile,
				getSessionDir: () => cwd,
				getSessionName: () => "Shift Test",
				getBranch: () => [],
				getHeader: () => undefined,
			},
			ui: {
				theme: { appearance: "dark", fg: (_c, t) => t },
				notify() {},
				setStatus() {},
				setEditorText() {},
				onTerminalInput(fn) {
					termInput = fn;
					return () => {
						termInput = null;
					};
				},
			},
		};

		sessionMuxExtension(pi, { reloadInstanceId: "xtshift-lifecycle-test" });
		try {
			// Mounting visible sidebar inside tmux writes DCS-wrapped enable
			for (const fn of handlers.get("session_start") ?? []) await fn({ reason: "startup" }, ctx);
			await waitForCondition(() => shiftWrites().includes(ENABLE_TMUX), 1500, "XTSHIFTESCAPE enable not written");
			assert.deepEqual(shiftWrites(), [ENABLE_TMUX]);

			// Hiding sidebar resets, showing re-enables
			writes.length = 0;
			await commands.get("sessions")("sidebar hide", ctx);
			assert.deepEqual(shiftWrites(), [DISABLE_TMUX]);
			writes.length = 0;
			await commands.get("sessions")("sidebar show", ctx);
			assert.deepEqual(shiftWrites(), [ENABLE_TMUX]);

			// Focus-out does not reset; focus-in re-asserts
			writes.length = 0;
			termInput("\x1b[O");
			await new Promise((r) => setTimeout(r, 80));
			assert.deepEqual(shiftWrites(), []);
			termInput("\x1b[I");
			await new Promise((r) => setTimeout(r, 80));
			assert.ok(shiftWrites().length >= 1);
			assert.ok(shiftWrites().every((s) => s === ENABLE_TMUX));

			// Parking suppresses reset; unparking re-asserts enable
			writes.length = 0;
			writeFileSync(visFile, "_pi-mux\t0\t0\t0\n");
			termInput("\x1b[O");
			await new Promise((r) => setTimeout(r, 80));
			assert.deepEqual(shiftWrites(), []);
			writeFileSync(visFile, "work\t1\t1\t1\n");
			termInput("\x1b[I");
			await new Promise((r) => setTimeout(r, 80));
			assert.ok(shiftWrites().includes(ENABLE_TMUX));
			assert.ok(!shiftWrites().includes(DISABLE_TMUX));

			// Reload shutdown does not emit reset
			writes.length = 0;
			for (const fn of handlers.get("session_shutdown") ?? []) await fn({ reason: "reload" }, ctx);
			assert.deepEqual(shiftWrites(), []);

			// Re-start and quit without fallback swap DOES emit reset
			setActiveTui(tui);
			writes.length = 0;
			for (const fn of handlers.get("session_start") ?? []) await fn({ reason: "reload" }, ctx);
			await waitForCondition(() => shiftWrites().includes(ENABLE_TMUX), 1500, "XTSHIFTESCAPE re-enable not written");
			writes.length = 0;
			for (const fn of handlers.get("session_shutdown") ?? []) await fn({ reason: "quit" }, ctx);
			assert.deepEqual(shiftWrites(), [DISABLE_TMUX]);

			// Quitting while parked does NOT emit reset
			assert.ok(agentDir);
			setActiveTui(tui);
			writes.length = 0;
			for (const fn of handlers.get("session_start") ?? []) await fn({ reason: "startup" }, ctx);
			await waitForCondition(() => shiftWrites().includes(ENABLE_TMUX), 1500, "enable before park quit missing");
			writeFileSync(visFile, "_pi-mux\t0\t0\t0\n");
			termInput("\x1b[O");
			await new Promise((r) => setTimeout(r, 80));
			writes.length = 0;
			for (const fn of handlers.get("session_shutdown") ?? []) await fn({ reason: "quit" }, ctx);
			assert.deepEqual(shiftWrites(), []);
		} finally {
			for (const fn of handlers.get("session_shutdown") ?? []) await fn({ reason: "quit" }, ctx);
			setActiveTui(null);
			tui.stop({ preserveScreen: true });
			clearSessionMuxReloadGuards();
			if (origPath === undefined) delete process.env.PATH;
			else process.env.PATH = origPath;
		}
	});
});

test("OpenedSessionsSidebar and SessionMuxPicker satisfy card tint, border-reset, focus/visual, no-bg, hitbox, and active-working invariants", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-card-tint-"));
	try {
		const dir = join(root, "proj");
		mkdirSync(dir, { recursive: true });
		const fCur = join(dir, "cur.jsonl");
		const fWait = join(dir, "wait.jsonl");
		const fDone = join(dir, "done.jsonl");
		const fBlock = join(dir, "block.jsonl");
		const fBusy = join(dir, "busy.jsonl");
		for (const f of [fCur, fWait, fDone, fBlock, fBusy]) {
			writeFileSync(f, `${JSON.stringify({ type: "session", version: 3, id: "s", cwd: dir })}\n`);
		}
		const baseProg = {
			cid: "11111111-1111-4111-8111-111111111111",
			goal: "",
			steps: [],
			stepsFromPrevTurn: false,
			doneCount: 0,
			totalCount: 0,
			activeStepText: "",
			pill: "",
			outcomeLabel: "",
			outcomeSummary: "",
			topicsSummary: "",
			editedCount: 0,
			diagErrors: 0,
		};
		const progMap = {
			[fCur]: { ...baseProg, status: "done", outcomeKind: "clear" },
			[fWait]: { ...baseProg, status: "done", outcomeKind: "needs_input" },
			[fDone]: { ...baseProg, status: "done", outcomeKind: "clear" },
			[fBlock]: { ...baseProg, status: "done", outcomeKind: "blocked" },
			[fBusy]: { ...baseProg, status: "working", doneCount: 1, totalCount: 3, pill: "1/3" },
		};
		const cache = { getBatch: async () => progMap, clear() {}, dispose() {} };
		const live = [
			{ paneId: "%1", sessionFile: fCur, cwd: dir, pid: process.pid, owner: "%1", busy: false, label: "Current" },
			{
				paneId: "%2",
				sessionFile: fWait,
				cwd: dir,
				pid: process.pid,
				owner: "%1",
				busy: false,
				unreadDone: true,
				label: "Very long truncated waiting card title across narrow view",
			},
			{
				paneId: "%3",
				sessionFile: fDone,
				cwd: dir,
				pid: process.pid,
				owner: "%1",
				busy: false,
				unreadDone: true,
				label: "Finished card title",
			},
			{
				paneId: "%4",
				sessionFile: fBlock,
				cwd: dir,
				pid: process.pid,
				owner: "%1",
				busy: false,
				label: "Blocked card title",
			},
			{
				paneId: "%5",
				sessionFile: fBusy,
				cwd: dir,
				pid: process.pid,
				owner: "%1",
				busy: true,
				label: "Working card",
			},
		];
		const poolPanes = new Set(["%2", "%3", "%4", "%5"]);
		const switched = [];
		const closed = [];
		let activeTheme = { appearance: "dark" };
		const sidebar = new OpenedSessionsSidebar({
			tui: makeFakeTui(120, 32),
			getTheme: () => activeTheme,
			currentPaneId: "%1",
			currentCwd: dir,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({ live, poolPanes }),
			onSwitch: (it) => switched.push(it.sessionFile),
			onClose: async (it) => {
				closed.push(it.sessionFile);
				return { ok: true };
			},
			onArchive: async () => ({ ok: true }),
			onDelete: async () => ({ ok: true, method: "unlink", agyStatus: "skipped-no-cid" }),
			onCurrentOp: () => {},
			onNewInDir: () => {},
			onOpenSwitcher: () => {},
			onUnfocus: () => {},
			homeDir: root,
			disableTimers: true,
		});
		await new Promise((r) => setTimeout(r, 30));

		// 1. Narrow widths preserve exact visibleWidth and reset tint before the right border.
		for (const w of [25, 34]) {
			const rendered = sidebar.render(w);
			for (const line of rendered) {
				assert.equal(visibleWidth(line), w);
				if (line.includes("\x1b[48;2;")) {
					const lastReset = line.lastIndexOf("\x1b[49m");
					assert.ok(lastReset >= 0, `missing \\x1b[49m before right border: ${JSON.stringify(line)}`);
					assert.equal(line.slice(lastReset + 5).includes("\x1b[48;"), false);
				}
			}
		}

		// 2. Focus cursor and visual selection apply selectedBg while preserving ▌ rail, restoring bgTint on move.
		const findCardStart = (lines, label) => lines.findIndex((l) => stripAnsi(l).includes(label));
		const unfocusRows = sidebar.render(34);
		const waitY = findCardStart(unfocusRows, "Very long");
		assert.ok(waitY >= 0);
		assert.equal(unfocusRows[waitY].includes("48;2;65;57;29"), true);
		assert.equal(stripAnsi(unfocusRows[waitY]).startsWith(" "), true);

		sidebar.setFocused(true);
		sidebar.handleInput("j"); // select fWait
		const focusedWait = sidebar.render(34);
		const fwY = findCardStart(focusedWait, "Very long");
		assert.equal(focusedWait[fwY].includes("48;2;36;31;23"), true);
		assert.equal(focusedWait[fwY].includes("48;2;65;57;29"), false);
		assert.equal(stripAnsi(focusedWait[fwY]).startsWith("▌"), true);

		sidebar.handleInput("v"); // enter visual on fWait
		const visWait = sidebar.render(34);
		assert.equal(visWait[fwY].includes("48;2;36;31;23"), true);
		assert.equal(stripAnsi(visWait[fwY]).startsWith("▌"), true);
		sidebar.handleInput("j"); // move cursor to fDone; fWait stays in visual with ▌ + selectedBg
		const visMoved = sidebar.render(34);
		assert.equal(visMoved[fwY].includes("48;2;36;31;23"), true);
		assert.equal(stripAnsi(visMoved[fwY]).startsWith("▌"), true);
		sidebar.handleInput("\x1b"); // clear visual
		const movedWait = sidebar.render(34);
		assert.equal(movedWait[fwY].includes("48;2;65;57;29"), true);
		assert.equal(movedWait[fwY].includes("48;2;36;31;23"), false);
		sidebar.setFocused(false);

		// 3. No-bg live theme degrades cleanly to colored ▌ rail + badge without \x1b[7m or \x1b[48; on attention cards.
		activeTheme = {
			appearance: "dark",
			name: "nobg",
			fg: (_tok, t) => `\x1b[33m${t}\x1b[39m`,
			getFgAnsi: () => "\x1b[33m",
			getBgAnsi: () => "\x1b[49m",
		};
		const noBgRows = sidebar.render(34);
		const nbWaitY = findCardStart(noBgRows, "Very long");
		const nbDoneY = findCardStart(noBgRows, "Finished card");
		for (const y of [nbWaitY, nbDoneY]) {
			assert.equal(stripAnsi(noBgRows[y]).startsWith(" "), true);
			assert.equal(noBgRows[y].includes("\x1b[7m"), false);
			assert.equal(noBgRows[y].includes("\x1b[48;"), false);
		}
		activeTheme = { appearance: "dark" };

		// 4. Line-1 × close hitbox vs Line-2/Line-3 switch and inert spacer row with the 1-col rail.
		const hitboxRows = sidebar.render(34);
		const innerW = 34 - 2;
		const hitWaitY = findCardStart(hitboxRows, "Very long");
		const hitSpacerY = hitWaitY - 1;
		assert.equal(stripAnsi(hitboxRows[hitSpacerY]).trim(), "│");
		assert.deepEqual(sidebar.handleMouse({ type: "press", button: "left", x: 5, y: hitSpacerY }), {
			handled: true,
			render: false,
		});
		sidebar.handleMouse({ type: "press", button: "left", x: innerW - 1, y: hitWaitY + 1 });
		await new Promise((r) => setTimeout(r, 10));
		assert.deepEqual(closed, []);
		assert.deepEqual(switched, [fWait]);
		sidebar.handleMouse({ type: "press", button: "left", x: innerW - 1, y: hitWaitY });
		await new Promise((r) => setTimeout(r, 10));
		assert.deepEqual(closed, [fWait]);

		// 5. SessionMuxPicker uses active (not warning) on working rows and shows Need input / Blocked in preview.
		const picker = new SessionMuxPicker({
			tui: makeFakeTui(130, 34),
			getTheme: () => ({ appearance: "dark" }),
			currentPaneId: "%1",
			currentCwd: dir,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: cache,
			loadLive: () => ({ live, poolPanes }),
			loadSavedSessions: async () => [],
			initialSavedSessions: [],
			onRename: () => {},
			onDone: () => {},
			homeDir: root,
			disableTimers: true,
		});
		await picker.refreshProgressForTesting();
		const pickerLines = picker.render(130);
		const workingRow = pickerLines.find((l) => stripAnsi(l).includes("Working card")) ?? "";
		assert.match(stripAnsi(workingRow), /1\/3 · working/);
		assert.equal(workingRow.includes("253;206;109"), true);
		assert.equal(workingRow.includes("255;228;95"), false);

		picker.handleInput("j"); // select fBusy (Working card)
		const workPreviewRaw = picker.render(130).join("\n");
		assert.match(stripAnsi(workPreviewRaw), /◐ Working/);
		const workPreviewLine = picker.render(130).find((l) => stripAnsi(l).includes("◐ Working")) ?? "";
		const previewHalf = workPreviewLine.slice(workPreviewLine.indexOf("◐ Working") - 25);
		assert.equal(previewHalf.includes("253;206;109"), true);
		assert.equal(previewHalf.includes("255;228;95"), false);

		picker.handleInput("j"); // select fWait
		const waitPreview = picker.render(130).map(stripAnsi).join("\n");
		assert.match(waitPreview, /\? Need input/);
		picker.handleInput("j"); // fDone
		picker.handleInput("j"); // fBlock
		const blockPreview = picker.render(130).map(stripAnsi).join("\n");
		assert.match(blockPreview, /✗ Blocked/);

		picker.dispose();
		sidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("mux action notices sanitize control escapes, broadcast on Shift+Click delete, and expire on sibling sidebar", async () => {
	const root = mkdtempSync(join(tmpdir(), "smux-action-notice-"));
	try {
		const written = writeMuxActionNotice(
			{
				message: 'Deleted "Alpha\x1b]8;;evil\x07\nChat\x9b"',
				level: "info",
				sourcePid: 999999,
			},
			root,
		);
		assert.ok(written);
		const read = readMuxActionNotice(root);
		assert.ok(read);
		assert.equal(read.message, 'Deleted "Alpha Chat"');
		assert.equal(read.level, "info");
		assert.equal(read.sourcePid, 999999);

		const fCur = join(root, "cur.jsonl");
		const fIdle = join(root, "idle.jsonl");
		const hdr = (cwd) => JSON.stringify({ type: "session", version: 3, id: "s", cwd });
		writeFileSync(fCur, `${hdr(root)}\n`);
		writeFileSync(fIdle, `${hdr(root)}\n`);

		const broadcasts = [];
		const makeLive = () => ({
			live: [
				{ paneId: "%1", sessionFile: fCur, cwd: root, pid: 100, owner: "%1", busy: false, label: "Current" },
				{ paneId: "%2", sessionFile: fIdle, cwd: root, pid: 101, owner: "%2", busy: false, label: "Idle One" },
			],
			poolPanes: new Set(),
		});
		const mkTui = () => ({ terminal: { rows: 24, columns: 30 }, requestRender() {} });

		const sourceSidebar = new OpenedSessionsSidebar({
			tui: mkTui(),
			getTheme: () => undefined,
			currentPaneId: "%1",
			currentCwd: root,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: makeLive,
			onSwitch() {},
			onClose: () => ({ ok: true }),
			onArchive: () => ({ ok: true }),
			onDelete: () => ({ ok: true, agyStatus: "skipped-no-cid" }),
			onCurrentOp() {},
			onNoticeBroadcast: (message, level) => broadcasts.push({ message, level }),
			onNewInDir() {},
			onOpenSwitcher() {},
			onUnfocus() {},
			disableTimers: true,
		});

		const lines = sourceSidebar.render(30).map(stripAnsi);
		const idleY = lines.findIndex((l) => l.includes("Idle One"));
		assert.ok(idleY >= 2);
		sourceSidebar.handleMouse({
			type: "press",
			button: "left",
			x: 27,
			y: idleY,
			shift: true,
			alt: false,
			ctrl: false,
		});
		await new Promise((r) => setTimeout(r, 20));
		assert.deepEqual(broadcasts, [{ message: 'Deleted "Idle One"', level: "info" }]);

		const siblingSidebar = new OpenedSessionsSidebar({
			tui: mkTui(),
			getTheme: () => undefined,
			currentPaneId: "%3",
			currentCwd: root,
			currentSessionFile: fCur,
			inTmux: true,
			progressCache: new SessionProgressCache(),
			loadLive: makeLive,
			onSwitch() {},
			onClose: () => ({ ok: true }),
			onArchive: () => ({ ok: true }),
			onDelete: () => ({ ok: true, agyStatus: "skipped-no-cid" }),
			onCurrentOp() {},
			onNewInDir() {},
			onOpenSwitcher() {},
			onUnfocus() {},
			disableTimers: true,
		});

		siblingSidebar.setExternalNotice('Deleted "Idle One"\n\x1b[31m', 40);
		assert.match(siblingSidebar.render(30).map(stripAnsi).join("\n"), /Deleted "Idle One"/);
		await new Promise((r) => setTimeout(r, 80));
		assert.doesNotMatch(siblingSidebar.render(30).map(stripAnsi).join("\n"), /Deleted "Idle One"/);

		sourceSidebar.dispose();
		siblingSidebar.dispose();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("session-mux handles session-mux:open-web-chats in TUI mode and unsubscribes on shutdown", async () => {
	const root = mkdtempSync(join(tmpdir(), "mux-open-web-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	const prevTmux = process.env.TMUX;
	const prevPane = process.env.TMUX_PANE;
	try {
		process.env.PI_CODING_AGENT_DIR = root;
		delete process.env.TMUX;
		delete process.env.TMUX_PANE;

		const listeners = new Map();
		const handlers = new Map();
		let customOpened = 0;
		const pi = {
			events: {
				on(ev, fn) {
					if (!listeners.has(ev)) listeners.set(ev, new Set());
					listeners.get(ev).add(fn);
					return () => listeners.get(ev)?.delete(fn);
				},
				emit(ev, data) {
					for (const fn of listeners.get(ev) ?? []) fn(data);
				},
			},
			on(ev, fn) {
				if (!handlers.has(ev)) handlers.set(ev, []);
				handlers.get(ev).push(fn);
			},
			registerCommand() {},
			registerShortcut() {},
		};
		const ctx = {
			cwd: root,
			mode: "tui",
			hasUI: false,
			isIdle: () => true,
			sessionManager: {
				getSessionFile: () => undefined,
				getSessionDir: () => root,
				getSessionName: () => undefined,
				getHeader: () => undefined,
				getBranch: () => [],
			},
			ui: {
				notify() {},
				setStatus() {},
				custom: async () => {
					customOpened += 1;
					return { kind: "cancel" };
				},
			},
		};
		sessionMuxExtension(pi);
		for (const fn of handlers.get("session_start") ?? []) await fn({}, ctx);

		const req1 = { handled: false };
		pi.events.emit("session-mux:open-web-chats", req1);
		await new Promise((r) => setTimeout(r, 20));
		assert.equal(req1.handled, true);
		assert.equal(customOpened, 1);

		for (const fn of handlers.get("session_shutdown") ?? []) await fn({ reason: "quit" }, ctx);
		const req2 = { handled: false };
		pi.events.emit("session-mux:open-web-chats", req2);
		await new Promise((r) => setTimeout(r, 20));
		assert.equal(req2.handled, false);
		assert.equal(customOpened, 1);
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		if (prevTmux === undefined) delete process.env.TMUX;
		else process.env.TMUX = prevTmux;
		if (prevPane === undefined) delete process.env.TMUX_PANE;
		else process.env.TMUX_PANE = prevPane;
		rmSync(root, { recursive: true, force: true });
	}
});
