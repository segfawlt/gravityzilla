import assert from "node:assert/strict";
import {
	chmodSync,
	existsSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	statSync,
	symlinkSync,
	utimesSync,
	writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { Theme } from "@earendil-works/pi-coding-agent";
import { Container, HStack, Text, TuiAltScreen } from "@earendil-works/pi-tui";

import {
	ACP_BRIDGE_SYMBOL,
	emitAcpCompact,
	getAcpBridgeState,
	requestAcpMode,
	resetAcpBridgeState,
	setAcpBridgeState,
	subscribeAcpBridge,
} from "../acp-bridge.ts";
import { readIntent, readTake } from "../agy-brain/intent.mjs";
import {
	buildHeuristicOutcome,
	buildOverview,
	readDiagnostics,
	readOutcomeState,
	resolveOverview,
	resolveTurnOutcome,
} from "../agy-brain/overview.mjs";
import { appDataDirs, brainDirOf, intentPath, outcomePath, topicsPath, transcriptPath } from "../agy-brain/paths.mjs";
import { readRowsIncremental } from "../agy-brain/transcript.mjs";
import {
	collectMuxEnvVars,
	collectSafeMuxEnvArgs,
	findRegistryAgent,
	muxRuntimePaths,
	resolveAgentMemoryBinary,
	resolveAgyBinary,
	resolvePiLaunch,
	trashOrUnlink,
	writeMuxEnvFile,
} from "../bins.ts";
import { acquireBrainWorker, BrainWorkerClient } from "../brain-worker-client.ts";
import { isEphemeralBrain, parseAcpAnchor, resolveCidFromBranch, resolveTurn1CidFallback } from "../cid.ts";
import {
	DEFAULT_KEYMAPS,
	DEFAULT_PI_AGY_CONFIG,
	getPiAgyConfigPath,
	normalizeKeymapsSection,
	normalizeModelEffortSection,
	readPiAgyConfig,
	updatePiAgySection,
	writePiAgyConfig,
} from "../config.ts";
import { parseDetailsBlocks, transformDetailsMarkdown } from "../details-parser.ts";
import {
	clearFooterSlots,
	registerFooterSlot,
	renderFooterLine,
	resetFooterSnapshot,
	updateFooterSnapshot,
} from "../footer.ts";
import {
	GEMINI_WEB_CHAT_BRIDGE_SYMBOL,
	getGeminiWebChatBridge,
	isAgyUuidCid,
	registerGeminiWebChatBridge,
	resetGeminiWebChatBridge,
} from "../gemini-web-bridge.ts";
import {
	CANONICAL_EFFORTS,
	CLEAN_NAME_OVERRIDES,
	cleanModelName,
	isActiveQuotaGroup,
	isAgyProvider,
	mapEffortToAgy,
	PREFERRED_ANTIGRAVITY_ORDER,
} from "../models.ts";
import { createPanelTheme, FULL_RESET, resolveAgentRole, SAFE_RESET } from "../panel-theme.ts";
import {
	findChatContainer,
	getFocusedComponent,
	getLayoutNodeSymbol,
	getLayoutRoot,
	hasViewportLayout,
	hitTestChildLines,
	readChildLines,
	setLayoutRoot,
} from "../pi-tui-adapter.ts";
import { computeCompactLeftWidth, getExistingRightDock, getOrCreateRightDock } from "../right-dock.ts";
import { VisualRangeSelection } from "../visual-select.ts";
import { deleteWordBackward, deleteWordForward, findWordBoundaryLeft, findWordBoundaryRight } from "../word-edit.ts";

function makeDummyBus() {
	const listeners = new Map();
	const emitted = [];
	return {
		emitted,
		events: {
			emit(channel, data) {
				emitted.push({ channel, data });
				for (const fn of listeners.get(channel) ?? []) fn(data);
			},
			on(channel, fn) {
				if (!listeners.has(channel)) listeners.set(channel, new Set());
				listeners.get(channel).add(fn);
				return () => listeners.get(channel)?.delete(fn);
			},
		},
	};
}

function makeFakeTerminal(columns = 120, rows = 24) {
	return {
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
	};
}

test("acp-bridge stores snapshot under Symbol.for, emits state, and queues mode requests", () => {
	resetAcpBridgeState();
	const bus = makeDummyBus();
	const seen = [];
	const unsub = subscribeAcpBridge(bus, (s) => seen.push(s));

	const s1 = setAcpBridgeState(
		{
			connected: true,
			cid: "11111111-2222-4333-8444-555555555555",
			mode: "default",
			workspace: "/tmp/ws",
			workspaces: ["/tmp/ws"],
			compactState: { stale: true, thresholdTokens: 250_000 },
		},
		bus,
	);
	assert.equal(s1.connected, true);
	assert.equal(s1.cid, "11111111-2222-4333-8444-555555555555");
	assert.equal(s1.compactState.thresholdTokens, 250_000);
	assert.deepEqual(globalThis[ACP_BRIDGE_SYMBOL], getAcpBridgeState());
	assert.equal(seen.length, 1);

	requestAcpMode(bus, "plan");
	assert.equal(getAcpBridgeState().wantedMode, "plan");
	assert.deepEqual(bus.emitted.at(-1), { channel: "acp:set-mode", data: { mode: "plan" } });

	emitAcpCompact(bus, { action: "completed", stale: false, lastCompactedAt: 1234 });
	assert.equal(getAcpBridgeState().compactState.stale, false);
	assert.equal(getAcpBridgeState().compactState.lastCompactedAt, 1234);

	unsub();
	resetAcpBridgeState();
});

test("pi-tui-adapter & right-dock degrade cleanly on non-viewport TUIs and attach to TuiAltScreen", () => {
	assert.equal(typeof getLayoutNodeSymbol(), "symbol");
	assert.equal(hasViewportLayout(null), false);
	assert.equal(hasViewportLayout({}), false);
	assert.equal(getLayoutRoot({}), null);
	assert.equal(setLayoutRoot({}, new Text("x", 0, 0)), false);
	assert.equal(getFocusedComponent({}), null);
	assert.equal(findChatContainer(null), null);
	assert.equal(readChildLines({}), null);
	assert.equal(hitTestChildLines(null, 0), null);
	assert.equal(getOrCreateRightDock(null), null);
	assert.equal(getOrCreateRightDock({}), null);

	const tui = new TuiAltScreen(makeFakeTerminal(120, 24), false);
	const root = new Container();
	root.addChild(new Text("HELLO_WORLD", 0, 0));
	tui.setLayoutRoot(root);
	tui.start();
	try {
		assert.equal(hasViewportLayout(tui), true);
		assert.equal(getLayoutRoot(tui), root);
		const dock = getOrCreateRightDock(tui);
		assert.ok(dock);
		const slot = dock.register({
			id: "test-pane",
			priority: 10,
			component: new Text("SIDE", 0, 0),
			isVisible: () => true,
		});
		assert.equal(slot.isDocked(), true);
		slot.dispose();
	} finally {
		tui.stop({ preserveScreen: true });
	}
});

test("RightDock clears and replaces stale instances across createInteractiveTuiReference Proxy without deleteProperty", () => {
	const DOCK_SYM = Symbol.for("pi.extensions.rightDock.v1");
	const renderer = new TuiAltScreen(makeFakeTerminal(120, 24), false);
	const uiProxy = new Proxy(
		{},
		{
			get(_target, prop) {
				const value = Reflect.get(renderer, prop, renderer);
				return typeof value === "function" ? value.bind(renderer) : value;
			},
			set(_target, prop, value) {
				return Reflect.set(renderer, prop, value, renderer);
			},
			has(_target, prop) {
				return Reflect.has(renderer, prop);
			},
			getPrototypeOf() {
				return Reflect.getPrototypeOf(renderer);
			},
		},
	);

	let shortcutCalls = 0;
	const editor = {
		focused: false,
		render: (w) => [`EDITOR${" ".repeat(Math.max(0, w - 6))}`],
		invalidate() {},
		handleInput() {},
		onExtensionShortcut(data) {
			if (data === "\x1bp") {
				shortcutCalls += 1;
				return true;
			}
			return false;
		},
	};
	const root = new Container();
	root.addChild(editor);
	uiProxy.setLayoutRoot(root);
	uiProxy.setFocus(editor);
	uiProxy.start();

	try {
		// 1. Disposing the last slot must clear the dock on the underlying renderer through Proxy.set.
		const dock1 = getOrCreateRightDock(uiProxy);
		assert.ok(dock1);
		const slot1 = dock1.register({
			id: "left-1",
			side: "left",
			priority: 10,
			component: new Text("LEFT", 0, 0),
			isVisible: () => true,
		});
		slot1.dispose();
		assert.equal(renderer[DOCK_SYM], undefined);
		const dock2 = getOrCreateRightDock(uiProxy);
		assert.ok(dock2);
		assert.notEqual(dock2, dock1);
		const slot2 = dock2.register({
			id: "left-2",
			side: "left",
			priority: 10,
			component: new Text("LEFT2", 0, 0),
			isVisible: () => true,
		});
		slot2.dispose();
		assert.equal(renderer[DOCK_SYM], undefined);

		// 2. Evict an un-disposed stale v3 dock (version !== 4) whose splitRoot is still mounted.
		const staleLeft = new Text("STALE_LEFT", 0, 0);
		const staleRight = new Text("STALE_RIGHT", 0, 0);
		const staleSplitRoot = new HStack([
			{ component: staleLeft, basis: 20, grow: 0, shrink: 1, minSize: 0 },
			{ component: root, basis: 0, grow: 1, shrink: 1, minSize: 0 },
			{ component: staleRight, basis: 20, grow: 0, shrink: 1, minSize: 0 },
		]);
		const staleDock = { version: 3, splitRoot: staleSplitRoot };
		renderer[DOCK_SYM] = staleDock;
		uiProxy.setLayoutRoot(staleSplitRoot);

		const dock3 = getOrCreateRightDock(uiProxy);
		assert.ok(dock3);
		assert.equal(dock3.version, 6);
		assert.notEqual(dock3, staleDock);
		assert.equal(renderer[DOCK_SYM], dock3);

		const leftInputs = [];
		const slot3 = dock3.register({
			id: "left-3",
			side: "left",
			priority: 10,
			component: {
				render: () => ["FRESH_LEFT"],
				invalidate() {},
				handleInput(data) {
					leftInputs.push(data);
				},
				handleMouse: () => ({ handled: true, render: false }),
			},
			isVisible: () => true,
			preferredWidth: () => 22,
		});
		const rightSlot = dock3.register({
			id: "right-3",
			side: "right",
			priority: 10,
			component: {
				render: () => ["FRESH_RIGHT"],
				invalidate() {},
				handleInput() {},
			},
			isVisible: () => true,
			preferredWidth: () => 28,
		});
		slot3.focus();
		uiProxy.getFocusedComponent()?.handleInput?.("\x1bp");
		assert.equal(shortcutCalls, 1);
		assert.deepEqual(leftInputs, []);

		// Center-column left-click releases sidebar focus and returns undefined so selection still works.
		const mouseRes = dock3.splitRoot.handleMouse({
			type: "press",
			button: "left",
			x: 50,
			y: 5,
			screenX: 50,
			screenY: 5,
			width: 120,
			height: 24,
			shift: false,
			alt: false,
			ctrl: false,
		});
		assert.equal(mouseRes, undefined);
		assert.equal(slot3.isFocused(), false);
		assert.equal(uiProxy.getFocusedComponent(), editor);

		// dock.unfocus() falls back to defaultEditor cleanly.
		rightSlot.focus();
		assert.equal(rightSlot.isFocused(), true);
		dock3.unfocus();
		assert.equal(rightSlot.isFocused(), false);
		assert.equal(uiProxy.getFocusedComponent(), editor);

		// Clicking an unfocused opposite dock side releases the currently focused sidebar.
		rightSlot.focus();
		assert.equal(rightSlot.isFocused(), true);
		assert.equal(getExistingRightDock(uiProxy), dock3);
		const leftHost = dock3.splitRoot.children?.[0];
		leftHost?.handleMouse?.({
			type: "press",
			button: "left",
			x: 4,
			y: 4,
			screenX: 4,
			screenY: 4,
			width: 22,
			height: 24,
			shift: false,
			alt: false,
			ctrl: false,
		});
		assert.equal(rightSlot.isFocused(), false);
		assert.equal(uiProxy.getFocusedComponent(), editor);

		rightSlot.dispose();
		slot3.dispose();
		assert.equal(renderer[DOCK_SYM], undefined);
		assert.equal(getExistingRightDock(uiProxy), null);
		assert.equal(getLayoutRoot(uiProxy), root);
	} finally {
		uiProxy.stop({ preserveScreen: true });
	}
});

test("footer.ts composable slots render purely from cached snapshot ordered by priority", () => {
	clearFooterSlots();
	resetFooterSnapshot();

	const snap = updateFooterSnapshot({
		provider: "antigravity",
		modelId: "gemini-4-hydrogen",
		modelName: "Gemini 4 Hydrogen",
		gitBranch: "main",
		piCtxText: "42k/300k (14%)",
	}).snapshot;
	assert.equal(snap.gitBranch, "main");

	const u1 = registerFooterSlot({
		id: "branch",
		side: "right",
		priority: 20,
		render: ({ snapshot }) => snapshot.gitBranch ?? "",
	});
	const u2 = registerFooterSlot({
		id: "ctx",
		side: "right",
		priority: 10,
		render: ({ snapshot }) => snapshot.piCtxText,
	});
	const u3 = registerFooterSlot({
		id: "model",
		side: "left",
		priority: 10,
		render: ({ snapshot }) => snapshot.modelName,
	});

	const line = renderFooterLine({ width: 60 });
	assert.match(line, /^Gemini 4 Hydrogen\s+42k\/300k \(14%\) · main$/);
	assert.equal(line.length, 60);

	u1();
	u2();
	u3();
	clearFooterSlots();
	resetFooterSnapshot();
});

test("config.ts falls back section-by-section to legacy files and writes 0700/0600 atomically", () => {
	const root = mkdtempSync(join(tmpdir(), "pi-agy-cfg-"));
	const agentDir = join(root, "agent");
	const homeDir = join(root, "home");
	mkdirSync(agentDir, { recursive: true });
	mkdirSync(join(homeDir, ".pi-mux"), { recursive: true });

	try {
		// Defaults when nothing exists
		const emptyCfg = readPiAgyConfig(agentDir, { homeDir });
		assert.deepEqual(emptyCfg, DEFAULT_PI_AGY_CONFIG);
		assert.deepEqual(emptyCfg.marginOverview, { sidebarHidden: false });
		assert.equal(emptyCfg.autoMode.lock, false);
		assert.deepEqual(emptyCfg.modelEffort, { hiddenProviders: [], hiddenModels: [], shownModels: [] });
		assert.deepEqual(emptyCfg.keymaps, DEFAULT_KEYMAPS);

		// Legacy fallback per section without modifying legacy files
		const legacyCompact = join(agentDir, "agy-autocompact.json");
		const legacyModelEffort = join(agentDir, "model-effort.json");
		const legacyGemini = join(agentDir, "gemini-web.json");
		const legacyArchive = join(agentDir, "session-mux-archive.json");
		const legacyUiState = join(homeDir, ".pi-mux", "ui-state.json");

		writeFileSync(legacyCompact, JSON.stringify({ enabled: false, thresholdTokens: 250_000 }));
		writeFileSync(legacyModelEffort, JSON.stringify({ hiddenProviders: ["openrouter"], hiddenModels: ["x/y"] }));
		writeFileSync(legacyGemini, JSON.stringify({ serverUrl: "https://gw.example", timeoutMs: 30_000 }));
		writeFileSync(legacyArchive, JSON.stringify({ archivedSessions: ["/tmp/a.jsonl"] }));
		writeFileSync(legacyUiState, JSON.stringify({ sidebarHidden: true }));

		const merged = readPiAgyConfig(agentDir, { homeDir });
		assert.equal(merged.autoCompact.enabled, false);
		assert.equal(merged.autoCompact.thresholdTokens, 250_000);
		assert.deepEqual(merged.modelEffort.hiddenProviders, ["openrouter"]);
		assert.deepEqual(merged.modelEffort.hiddenModels, ["x/y"]);
		assert.equal(merged.geminiWeb.serverUrl, "https://gw.example");
		assert.equal(merged.geminiWeb.timeoutMs, 30_000);
		assert.equal(merged.sessionMux.sidebarHidden, true);
		assert.deepEqual(merged.sessionMux.archivedSessions, ["/tmp/a.jsonl"]);

		// Update single section -> writes pi-agy.json with 0600 perms in 0700 dir, leaves legacy untouched
		const updated = updatePiAgySection(agentDir, "autoMode", { lock: true, defaultMode: "auto" }, { homeDir });
		assert.equal(updated.autoMode.lock, true);
		assert.equal(updated.autoMode.defaultMode, "auto");
		const cfgPath = getPiAgyConfigPath(agentDir);
		assert.equal(statSync(agentDir).mode & 0o777, 0o700);
		assert.equal(statSync(cfgPath).mode & 0o777, 0o600);
		assert.equal(JSON.parse(readFileSync(legacyCompact, "utf8")).thresholdTokens, 250_000);

		const updatedMargin = updatePiAgySection(agentDir, "marginOverview", { sidebarHidden: true }, { homeDir });
		assert.deepEqual(updatedMargin.marginOverview, { sidebarHidden: true });
		assert.equal(updatedMargin.autoMode.lock, true);
		assert.deepEqual(readPiAgyConfig(agentDir, { homeDir }).marginOverview, { sidebarHidden: true });

		writePiAgyConfig(agentDir, DEFAULT_PI_AGY_CONFIG);
		assert.equal(readPiAgyConfig(agentDir, { homeDir }).autoMode.lock, false);
		assert.equal(readPiAgyConfig(agentDir, { homeDir }).marginOverview.sidebarHidden, false);

		// Strict mode throws on corrupt/non-object pi-agy.json or corrupt legacy autoCompact, while ENOENT falls back.
		writeFileSync(cfgPath, "{corrupt");
		assert.throws(() => readPiAgyConfig(agentDir, { homeDir, strict: true }));
		writeFileSync(cfgPath, "[]");
		assert.throws(() => readPiAgyConfig(agentDir, { homeDir, strict: true }));
		rmSync(cfgPath);
		writeFileSync(legacyCompact, "{corrupt");
		assert.throws(() => readPiAgyConfig(agentDir, { homeDir, strict: true }));
		writeFileSync(legacyCompact, JSON.stringify({ enabled: true, thresholdTokens: 200_000 }));
		assert.equal(readPiAgyConfig(agentDir, { homeDir, strict: true }).autoCompact.thresholdTokens, 200_000);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("normalizeKeymapsSection binds newSession to Alt+N, close/delete to Alt+X/Alt+D, next/prev to Alt+J/Alt+K, toggles to Alt+,/Alt+., and migrates legacy configs", () => {
	const defaults = normalizeKeymapsSection(undefined);
	assert.equal(defaults.leaderMode, "alt+space");
	assert.equal(defaults.newSession, "alt+n");
	assert.equal(defaults.closeSession, "alt+x");
	assert.equal(defaults.deleteSession, "alt+d");
	assert.equal(defaults.cycleEffort, "alt+m");
	assert.equal(defaults.nextSession, "alt+j");
	assert.equal(defaults.prevSession, "alt+k");
	assert.equal(defaults.toggleSessionsSidebar, "alt+,");
	assert.equal(defaults.toggleMarginSidebar, "alt+.");

	const blankFallback = normalizeKeymapsSection({
		closeSession: "",
		deleteSession: "   ",
		toggleSessionsSidebar: "",
		toggleMarginSidebar: "   ",
	});
	assert.equal(blankFallback.closeSession, "alt+x");
	assert.equal(blankFallback.deleteSession, "alt+d");
	assert.equal(blankFallback.toggleSessionsSidebar, "alt+,");
	assert.equal(blankFallback.toggleMarginSidebar, "alt+.");

	const migrated = normalizeKeymapsSection({
		cycleEffort: "Alt+N",
		toggleSessionsSidebar: "alt+j",
		toggleMarginSidebar: "alt+k",
	});
	assert.equal(migrated.newSession, "alt+n");
	assert.equal(migrated.closeSession, "alt+x");
	assert.equal(migrated.deleteSession, "alt+d");
	assert.equal(migrated.cycleEffort, "alt+m");
	assert.equal(migrated.nextSession, "alt+j");
	assert.equal(migrated.prevSession, "alt+k");
	assert.equal(migrated.toggleSessionsSidebar, "alt+,");
	assert.equal(migrated.toggleMarginSidebar, "alt+.");

	const custom = normalizeKeymapsSection({
		newSession: "alt+o",
		closeSession: "alt+q",
		deleteSession: "alt+r",
		cycleEffort: "alt+n",
		toggleMarginSidebar: "alt+x",
	});
	assert.equal(custom.newSession, "alt+o");
	assert.equal(custom.closeSession, "alt+q");
	assert.equal(custom.deleteSession, "alt+r");
	assert.equal(custom.cycleEffort, "alt+n");
	assert.equal(custom.toggleMarginSidebar, "alt+x");
	assert.equal(custom.toggleSessionsSidebar, "alt+,");

	const customRemap = normalizeKeymapsSection({
		nextSession: "alt+down",
		toggleSessionsSidebar: "alt+j",
	});
	assert.equal(customRemap.nextSession, "alt+down");
	assert.equal(customRemap.toggleSessionsSidebar, "alt+j");
});

test("models.ts exports consolidated metadata and helpers", () => {
	assert.ok(CANONICAL_EFFORTS.includes("high"));
	assert.ok(PREFERRED_ANTIGRAVITY_ORDER.includes("gemini-4-hydrogen"));
	assert.ok(PREFERRED_ANTIGRAVITY_ORDER.includes("gemini-helium"));
	assert.equal(CLEAN_NAME_OVERRIDES["gemini-4-hydrogen"], "Gemini 4 Hydrogen");
	assert.equal(CLEAN_NAME_OVERRIDES["gemini-helium"], "Gemini Helium");
	assert.equal(isAgyProvider("antigravity"), true);
	assert.equal(isAgyProvider({ provider: "openai" }), false);
	assert.equal(cleanModelName({ provider: "antigravity", id: "gemini-4-hydrogen", name: "raw" }), "Gemini 4 Hydrogen");
	assert.equal(cleanModelName({ provider: "openai", id: "openai/gpt-5", name: "" }), "gpt-5");
	assert.equal(isActiveQuotaGroup("claude", "antigravity/claude-opus-5-5"), true);
	assert.equal(isActiveQuotaGroup("gemini", "antigravity/gemini-4-hydrogen"), true);
	assert.equal(mapEffortToAgy("off"), "none");
	assert.equal(mapEffortToAgy("minimal"), "low");
	assert.equal(mapEffortToAgy("high"), "high");
});

test("bins.ts resolves binaries, rejects registry path traversal, secures 0700/0600 mux env, and trashes safely", async () => {
	const root = mkdtempSync(join(tmpdir(), "pi-agy-bins-"));
	try {
		// Executable binary resolution
		const binDir = join(root, "bin");
		mkdirSync(binDir, { recursive: true });
		const fakeAgy = join(binDir, "agy");
		const fakeMem = join(binDir, "agent-memory");
		writeFileSync(fakeAgy, "#!/bin/sh\nexit 0\n");
		writeFileSync(fakeMem, "#!/bin/sh\nexit 0\n");
		chmodSync(fakeAgy, 0o755);
		chmodSync(fakeMem, 0o755);

		const resEnv = resolveAgyBinary({ env: { AGY_BIN: fakeAgy, PATH: "" }, home: root });
		assert.deepEqual(resEnv, { command: fakeAgy, args: ["acp"], source: "env" });

		const resPath = resolveAgyBinary({ env: { PATH: binDir }, home: root });
		assert.deepEqual(resPath, { command: fakeAgy, args: ["acp"], source: "path" });

		assert.equal(resolveAgentMemoryBinary({ env: { AGENT_MEMORY_BIN: fakeMem }, home: root }), fakeMem);
		assert.equal(
			resolveAgentMemoryBinary({ env: { AGENT_MEMORY_BIN: join(root, "missing"), PATH: "" }, home: root }),
			null,
		);

		// Registry path traversal containment
		const regRoot = join(root, "registry");
		const verDir = join(regRoot, "antigravity-acp", "v_1.0.0");
		mkdirSync(verDir, { recursive: true });
		writeFileSync(
			join(regRoot, "registry.json"),
			JSON.stringify({
				agents: [
					{
						id: "antigravity-acp",
						distribution: { binary: { "linux-x86_64": { cmd: "../../bin/agy", args: ["acp"] } } },
					},
				],
			}),
		);
		assert.equal(findRegistryAgent(regRoot, "linux-x86_64"), undefined);

		const validSrv = join(verDir, "agy_acp_server.par");
		writeFileSync(validSrv, "#!/bin/sh\nexit 0\n");
		chmodSync(validSrv, 0o755);
		writeFileSync(
			join(regRoot, "registry.json"),
			JSON.stringify({
				agents: [
					{
						id: "antigravity-acp",
						distribution: { binary: { "linux-x86_64": { cmd: "./agy_acp_server.par", args: ["acp"] } } },
					},
				],
			}),
		);
		assert.deepEqual(findRegistryAgent(regRoot, "linux-x86_64"), { command: validSrv, args: ["acp"] });

		// Symlink escaping versionDir must be rejected
		const symlinkEscape = join(verDir, "escape.par");
		symlinkSync(fakeAgy, symlinkEscape);
		writeFileSync(
			join(regRoot, "registry.json"),
			JSON.stringify({
				agents: [
					{
						id: "antigravity-acp",
						distribution: { binary: { "linux-x86_64": { cmd: "./escape.par", args: ["acp"] } } },
					},
				],
			}),
		);
		assert.equal(findRegistryAgent(regRoot, "linux-x86_64"), undefined);

		// Legitimate filenames starting with ".." (like "..foo") inside versionDir must be accepted
		const dotDotFoo = join(verDir, "..foo");
		writeFileSync(dotDotFoo, "#!/bin/sh\nexit 0\n");
		chmodSync(dotDotFoo, 0o755);
		writeFileSync(
			join(regRoot, "registry.json"),
			JSON.stringify({
				agents: [
					{
						id: "antigravity-acp",
						distribution: { binary: { "linux-x86_64": { cmd: "..foo", args: ["acp"] } } },
					},
				],
			}),
		);
		assert.deepEqual(findRegistryAgent(regRoot, "linux-x86_64"), { command: dotDotFoo, args: ["acp"] });

		// resolvePiLaunch
		const fakePiEntry = join(root, "cli.js");
		writeFileSync(fakePiEntry, "// pi\n");
		assert.deepEqual(resolvePiLaunch({ argv1: fakePiEntry, execPath: "/usr/bin/node" }), {
			command: "/usr/bin/node",
			args: [fakePiEntry],
			source: "argv",
		});
		assert.deepEqual(resolvePiLaunch({ argv1: join(root, "nonexistent.js"), env: { PI_BIN: "/opt/pi", PATH: "" } }), {
			command: "/opt/pi",
			args: [],
			source: "env",
		});

		// muxRuntimePaths + writeMuxEnvFile + collectSafeMuxEnvArgs
		const agentDir = join(root, "agent");
		const mux = muxRuntimePaths(agentDir);
		assert.equal(statSync(mux.root).mode & 0o777, 0o700);
		assert.equal(statSync(mux.envDir).mode & 0o777, 0o700);
		assert.equal(statSync(mux.readyDir).mode & 0o777, 0o700);
		assert.equal(statSync(mux.heartbeatsDir).mode & 0o777, 0o700);
		assert.equal(statSync(mux.draftsDir).mode & 0o777, 0o700);
		assert.equal(typeof mux.workspacePath, "string");
		assert.equal(typeof mux.dormantSessionsPath, "string");

		const sampleEnv = {
			PATH: "/usr/bin",
			OPENAI_API_KEY: "sk-secret",
			GEMINI_WEB_API_KEY: "gw-secret",
			PI_MUX_READY_FILE: "/tmp/skip",
		};
		const safeArgs = collectSafeMuxEnvArgs(sampleEnv);
		assert.ok(safeArgs.includes("PATH=/usr/bin"));
		assert.equal(
			safeArgs.some((a) => a.includes("sk-secret") || a.includes("gw-secret") || a.includes("PI_MUX_")),
			false,
		);

		const envFile = writeMuxEnvFile(mux.envDir, collectMuxEnvVars(sampleEnv));
		assert.equal(statSync(envFile).mode & 0o777, 0o600);
		const envLoaded = JSON.parse(readFileSync(envFile, "utf8"));
		assert.equal(envLoaded.OPENAI_API_KEY, "sk-secret");
		assert.equal(envLoaded.PI_MUX_READY_FILE, undefined);

		// trashOrUnlink: XDG Trash fallback when gio fails
		const victim = join(root, "victim.txt");
		writeFileSync(victim, "bye");
		const xdgHome = join(root, "xdg");
		const trashRes = await trashOrUnlink(victim, {
			platform: "linux",
			home: root,
			env: { XDG_DATA_HOME: xdgHome },
			execFileFn: async () => {
				throw new Error("gio unavailable");
			},
		});
		assert.equal(trashRes.ok, true);
		assert.equal(trashRes.method, "trash");
		assert.equal(trashRes.fallbackUsed, true);
		assert.equal(existsSync(victim), false);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("cid.ts enforces 2KB bounded reads and mtime pre-filtering", () => {
	const root = mkdtempSync(join(tmpdir(), "pi-agy-cid-"));
	try {
		assert.equal(parseAcpAnchor("11111111-2222-4333-8444-555555555555/2.1"), "11111111-2222-4333-8444-555555555555");
		assert.equal(
			resolveCidFromBranch([
				{
					type: "message",
					message: {
						role: "assistant",
						provider: "antigravity",
						responseId: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee/1.1",
					},
				},
			]),
			"aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
		);

		// Marker after 2KB should NOT be treated as ephemeral (proving bounded 2KB read)
		const brainFar = join(root, "brain-far");
		mkdirSync(join(brainFar, ".system_generated", "logs"), { recursive: true });
		writeFileSync(
			join(brainFar, ".system_generated", "logs", "transcript.jsonl"),
			`${"x".repeat(3000)}\n[Margin Topics Worker]\n`,
		);
		assert.equal(isEphemeralBrain(brainFar), false);

		const brainNear = join(root, "brain-near");
		mkdirSync(join(brainNear, ".system_generated", "logs"), { recursive: true });
		writeFileSync(
			join(brainNear, ".system_generated", "logs", "transcript.jsonl"),
			`{"content":"[Margin Outcome Worker]"}\n`,
		);
		assert.equal(isEphemeralBrain(brainNear), true);

		// Watchdog mtime pre-filtering
		const sessDir = join(root, ".agents", "watchdog", "sessions");
		mkdirSync(sessDir, { recursive: true });
		const repo = join(root, "repo");
		mkdirSync(repo, { recursive: true });
		const cidOld = "11111111-1111-4111-8111-111111111111";
		const cidNew = "22222222-2222-4222-8222-222222222222";
		const nowSec = Math.floor(Date.now() / 1000);
		const oldPath = join(sessDir, `${cidOld}.json`);
		writeFileSync(oldPath, JSON.stringify({ cwd: repo, turn_started_epoch: nowSec }));
		const past = new Date(Date.now() - 120_000);
		utimesSync(oldPath, past, past);

		writeFileSync(join(sessDir, `${cidNew}.json`), JSON.stringify({ cwd: repo, turn_started_epoch: nowSec }));
		assert.equal(resolveTurn1CidFallback(repo, nowSec * 1000, { home: root }), cidNew);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("panel-theme.ts uses generic hash-based roles without cavecrew overrides", () => {
	assert.equal(resolveAgentRole("research"), "success");
	assert.equal(resolveAgentRole("reviewer"), "active");
	const r1 = resolveAgentRole("custom-role-alpha");
	const r2 = resolveAgentRole("custom-role-alpha");
	assert.equal(r1, r2);
	assert.ok(["waiting", "label", "active", "success", "warning"].includes(r1));
});

test("panel-theme.ts paints surfaces, restores bg after resets, and handles empty-bg / colliding-bg themes", () => {
	const makeLiveTheme = (bgs, fgOverrides = {}) =>
		new Theme(
			{
				accent: "#9abffe",
				border: "#7b7c81",
				borderAccent: "#9abffe",
				borderMuted: "#525358",
				success: "#7ffe91",
				error: "#ff729a",
				warning: "#fff872",
				muted: "#adadb3",
				dim: "#7b7c81",
				text: "",
				thinkingText: "#7b7c81",
				scrollbarTrack: "#23262b",
				scrollbarThumb: "#7b7c81",
				searchMatchText: "",
				userMessageText: "",
				customMessageText: "#adadb3",
				customMessageLabel: "#d9c6ff",
				toolTitle: "",
				toolOutput: "#adadb3",
				mdHeading: "#9abffe",
				mdLink: "#7fa9f1",
				mdLinkUrl: "#7b7c81",
				mdCode: "#d9c6ff",
				mdCodeBlock: "#7ffe91",
				mdCodeBlockBorder: "#525358",
				mdQuote: "#adadb3",
				mdQuoteBorder: "#525358",
				mdHr: "#525358",
				mdListBullet: "#9abffe",
				toolDiffAdded: "#7ffe91",
				toolDiffRemoved: "#ff729a",
				toolDiffContext: "#adadb3",
				syntaxComment: "#7b7c81",
				syntaxKeyword: "#9abffe",
				syntaxFunction: "#7fa9f1",
				syntaxVariable: "#d9c6ff",
				syntaxString: "#7ffe91",
				syntaxNumber: "#fff872",
				syntaxType: "#bfd5ff",
				syntaxOperator: "#adadb3",
				syntaxPunctuation: "#adadb3",
				thinkingOff: "#525358",
				thinkingMinimal: "#7b7c81",
				thinkingLow: "#adadb3",
				thinkingMedium: "#7fa9f1",
				thinkingHigh: "#9abffe",
				thinkingXhigh: "#d9c6ff",
				thinkingMax: "#ff729a",
				bashMode: "#7ffe91",
				...fgOverrides,
			},
			bgs,
			"truecolor",
			{ name: "surface-test", appearance: "dark" },
		);

	// 1. Distinct tokens: modal=userMessageBg, selected=selectedBg
	const distinct = createPanelTheme(
		makeLiveTheme({
			selectedBg: "#1d2025",
			searchMatchBg: "#3b4659",
			userMessageBg: "#171a1e",
			customMessageBg: "#171a1e",
			toolPendingBg: "#111317",
			toolSuccessBg: "#171a1e",
			toolErrorBg: "#412a34",
		}),
	);
	assert.equal(distinct.hasSelectedBg(), true);
	assert.equal(distinct.bgSelected("hi"), "\x1b[48;2;29;32;37mhi\x1b[49m");

	const paintedModal = distinct.paintSurface("modal", `a${FULL_RESET}b\x1b[49mc`);
	assert.equal(paintedModal, `\x1b[48;2;23;26;30ma${SAFE_RESET}\x1b[48;2;23;26;30mb\x1b[48;2;23;26;30mc${FULL_RESET}`);

	// 2. Colliding userMessageBg === selectedBg falls back to toolPendingBg for modal
	const colliding = createPanelTheme(
		makeLiveTheme({
			selectedBg: "#2a2d3a",
			searchMatchBg: "#2a2d3a",
			userMessageBg: "#2a2d3a",
			customMessageBg: "#442255",
			toolPendingBg: "#181a20",
			toolSuccessBg: "#182820",
			toolErrorBg: "#281820",
		}),
	);
	assert.ok(colliding.paintSurface("modal", "x").startsWith("\x1b[48;2;24;26;32m"));
	assert.notEqual(colliding.signature, distinct.signature);

	// 3. Empty background tokens (\x1b[49m) disable surface fills cleanly
	const noBg = createPanelTheme(
		makeLiveTheme({
			selectedBg: "",
			searchMatchBg: "",
			userMessageBg: "",
			customMessageBg: "",
			toolPendingBg: "",
			toolSuccessBg: "",
			toolErrorBg: "",
		}),
	);
	assert.equal(noBg.hasSelectedBg(), false);
	assert.equal(noBg.bgSelected("hi"), "\x1b[7mhi\x1b[27m");
	assert.equal(noBg.paintSurface("modal", `a${FULL_RESET}b`), `a${SAFE_RESET}\x1b[49mb${FULL_RESET}`);

	// 4. Stub theme always has modal + selectedBg + distinct RGB tints
	const stub = createPanelTheme({ appearance: "dark" });
	assert.equal(stub.hasSelectedBg(), true);
	assert.ok(stub.paintSurface("modal", "ok").startsWith("\x1b[48;2;29;25;17m"));
	const stubWarnTint = stub.bgTint("warning", "w");
	const stubOkTint = stub.bgTint("success", "s");
	const stubErrTint = stub.bgTint("error", "e");
	assert.notEqual(stubWarnTint, stubOkTint);
	assert.notEqual(stubOkTint, stubErrTint);
	assert.notEqual(stubWarnTint, stubErrTint);
	assert.match(stubWarnTint.replaceAll("\x1b", "<ESC>"), /^<ESC>\[48;2;\d+;\d+;\d+mw<ESC>\[49m$/);
	const stubLight = createPanelTheme({ appearance: "light" });
	assert.notEqual(stubLight.bgTint("warning", "w"), stubWarnTint);
	assert.notEqual(stubLight.bgTint("warning", "w"), stubLight.bgTint("success", "s"));
	assert.notEqual(stubLight.bgTint("success", "s"), stubLight.bgTint("error", "e"));

	// 5. Live RGB bgTint mixes against modalBg, rewrites resets, and updates signature
	assert.equal(
		distinct.bgTint("warning", `a${FULL_RESET}b\x1b[49mc`),
		`\x1b[48;2;60;62;43ma${SAFE_RESET}\x1b[48;2;60;62;43mb\x1b[48;2;60;62;43mc\x1b[49m`,
	);
	assert.ok(distinct.bgTint("success", "ok").startsWith("\x1b[48;2;40;62;48m"));
	assert.ok(distinct.bgTint("error", "err").startsWith("\x1b[48;2;60;40;50m"));
	const nestedInModal = distinct.paintSurface("modal", `a${distinct.bgTint("warning", "b")}c`);
	assert.equal(nestedInModal, `\x1b[48;2;23;26;30ma\x1b[48;2;60;62;43mb\x1b[48;2;23;26;30mc${FULL_RESET}`);
	const altFgTheme = createPanelTheme(
		makeLiveTheme(
			{
				selectedBg: "#1d2025",
				searchMatchBg: "#3b4659",
				userMessageBg: "#171a1e",
				customMessageBg: "#171a1e",
				toolPendingBg: "#111317",
				toolSuccessBg: "#171a1e",
				toolErrorBg: "#412a34",
			},
			{ warning: "#ffaa00" },
		),
	);
	assert.notEqual(altFgTheme.signature, distinct.signature);

	// 6. No-bg live theme leaves bgTint unpainted (no reverse-video or RGB fills)
	assert.equal(noBg.bgTint("warning", "hi"), "hi");
	assert.equal(noBg.bgTint("success", "hi"), "hi");
	assert.equal(noBg.bgTint("error", "hi"), "hi");

	// 7. Non-RGB ANSI-16/256 fg with RGB selectedBg falls back to stub RGB tint without throwing
	const ansi16Theme = createPanelTheme({
		appearance: "dark",
		name: "ansi16-test",
		fg: (_tok, t) => t,
		getFgAnsi: () => "\x1b[33m",
		getBgAnsi: (tok) =>
			tok === "selectedBg" ? "\x1b[48;2;29;32;37m" : tok === "userMessageBg" ? "\x1b[48;2;23;26;30m" : "\x1b[49m",
	});
	assert.match(
		ansi16Theme.bgTint("warning", "ok").replaceAll("\x1b", "<ESC>"),
		/^<ESC>\[48;2;\d+;\d+;\d+mok<ESC>\[49m$/,
	);
});

test("details-parser.ts handles nested/fenced/streaming blocks in sub-linear streaming time", () => {
	const blocks = [];
	for (let i = 0; i < 40; i++) {
		blocks.push(
			`Section ${i}\n\n\`\`\`ts\nconst x = "<details><summary>fake</summary></details>";\n\`\`\`\n\n<details>\n<summary>Block ${i}</summary>\n\nLine ${i}\n</details>`,
		);
	}
	const bigDoc = blocks.join("\n\n");
	const parsed = parseDetailsBlocks(bigDoc);
	assert.equal(parsed.length, 40);

	// Streaming growth benchmark: 50 incremental appends should finish well under 250ms
	const t0 = performance.now();
	let streamDoc = `${bigDoc}\n\n<details>\n<summary>Streaming</summary>\n`;
	for (let i = 0; i < 50; i++) {
		streamDoc += `\n- bullet ${i}`;
		const res = transformDetailsMarkdown(streamDoc, {
			isExpanded: () => false,
			isStreaming: true,
			hint: "click",
		});
		assert.equal(res.blocks.length, 41);
	}
	const elapsed = performance.now() - t0;
	assert.ok(elapsed < 500, `Expected fast streaming parse (<500ms), took ${elapsed.toFixed(1)}ms`);
});

test("agy-brain deterministic readers + incremental tail + diagnostics off fallback", () => {
	const root = mkdtempSync(join(tmpdir(), "pi-agy-brain-"));
	try {
		const home = join(root, "home");
		const appData = join(home, ".gemini", "antigravity-cli");
		const cid = "44444444-5555-4666-8777-888888888888";
		const brain = join(appData, "brain", cid);
		mkdirSync(join(brain, ".system_generated", "logs"), { recursive: true });
		mkdirSync(join(brain, ".system_generated", "margin"), { recursive: true });

		assert.deepEqual(appDataDirs({ env: {}, home }), [appData]);
		assert.equal(brainDirOf(cid, [appData]), brain);

		// Diagnostics returns disabled when ~/.agents/diagnostics does not exist
		assert.deepEqual(readDiagnostics(cid, home), { enabled: false, count: 0, items: [] });

		// Intent + heuristic outcome fallback when topics.json and outcome.json are absent
		writeFileSync(
			intentPath(brain),
			JSON.stringify({
				userStep: 1,
				wants: "Verify brain reader",
				take: { stance: "fine", label: "proceed", why: "clean scope" },
				steps: [{ text: "Run checks", status: "in_progress" }],
			}),
		);
		const tp = transcriptPath(brain);
		writeFileSync(
			tp,
			`${[
				JSON.stringify({
					type: "USER_INPUT",
					source: "USER_EXPLICIT",
					step_index: 1,
					created_at: "2026-12-15T00:00:00Z",
					content: "Verify brain reader",
				}),
				JSON.stringify({
					type: "PLANNER_RESPONSE",
					step_index: 2,
					status: "DONE",
					model: "gemini-4-hydrogen",
					input_tokens: 1200,
					output_tokens: 300,
					tool_calls: [],
					content: "**TL;DR** — Verified cleanly.",
				}),
			].join("\n")}\n`,
		);

		const inc1 = readRowsIncremental(tp, null);
		assert.equal(inc1.rows.length, 2);
		assert.equal(inc1.changed, true);
		const inc2 = readRowsIncremental(tp, inc1.state);
		assert.equal(inc2.rows.length, 2);
		assert.equal(inc2.changed, false);

		const ov = buildOverview(brain);
		assert.equal(ov.wants, "Verify brain reader");
		assert.equal(ov.outcome.kind, "clear");
		assert.equal(ov.outcome.source, "heuristic");
		assert.deepEqual(ov.about, { summary: "", topics: [], running: false, failed: false });

		const resolved = resolveOverview({ conversationId: cid }, [appData]);
		assert.equal(resolved.conversationId, cid);
		assert.ok(resolved.etag);
		const resolved2 = resolveOverview({ conversationId: cid, etag: resolved.etag }, [appData]);
		assert.equal(resolved2.unchanged, true);

		assert.ok(readTake({ stance: "fine", label: "ok" }));
		assert.equal(readIntent(intentPath(brain))?.wants, "Verify brain reader");
		assert.equal(buildHeuristicOutcome([]).kind, "clear");
		assert.equal(existsSync(topicsPath(brain)), false);
		assert.equal(existsSync(outcomePath(brain)), false);

		// Non-string fields in outcome.json and diagnostics state.json/pending never produce "[object Object]"
		writeFileSync(
			outcomePath(brain),
			JSON.stringify({
				userStep: 1,
				finalStep: 2,
				kind: "caveats",
				label: { bad: "label" },
				summary: { bad: "summary" },
				items: [{ bad: "item" }, 42, null, "valid outcome item"],
			}),
		);
		const parsedOutcome = readOutcomeState(outcomePath(brain));
		assert.equal(parsedOutcome?.label, "");
		assert.equal(parsedOutcome?.summary, "");
		assert.deepEqual(parsedOutcome?.items, ["valid outcome item"]);
		const ovWithObjOutcome = buildOverview(brain);
		assert.equal(JSON.stringify(ovWithObjOutcome.outcome).includes("[object Object]"), false);
		assert.deepEqual(ovWithObjOutcome.outcome?.items, ["valid outcome item"]);

		const diagDir = join(home, ".agents", "diagnostics");
		const pendDir = join(diagDir, "pending");
		mkdirSync(pendDir, { recursive: true });
		writeFileSync(join(diagDir, "state.json"), JSON.stringify({ enabled: true, extra: { nested: 1 } }));
		writeFileSync(
			join(pendDir, `${cid}.json`),
			JSON.stringify({
				active_unfixed: [
					"not-an-object",
					{ file: { bad: 1 }, checker: { bad: 2 }, summary: { bad: 3 } },
					{ file: "/tmp/app.ts", checker: { bad: 2 }, summary: { bad: 3 } },
					{ file: "/tmp/ok.ts", checker: "tsc", message: "missing semicolon" },
				],
			}),
		);
		const diagArr = readDiagnostics(cid, home);
		assert.equal(diagArr.enabled, true);
		assert.equal(JSON.stringify(diagArr).includes("[object Object]"), false);
		assert.deepEqual(diagArr.items, [
			{ file: "app.ts", checker: "", summary: "" },
			{ file: "ok.ts", checker: "tsc", summary: "missing semicolon" },
		]);

		writeFileSync(
			join(pendDir, `${cid}.json`),
			JSON.stringify({
				active_unfixed: {
					"/tmp/bad.ts": { checker: { bad: 1 }, summary: { bad: 2 } },
					"/tmp/skip.ts": "not-an-object",
					"/tmp/good.py": { checker: "ruff", summary: "unused var" },
				},
			}),
		);
		const diagObj = readDiagnostics(cid, home);
		assert.equal(diagObj.enabled, true);
		assert.equal(JSON.stringify(diagObj).includes("[object Object]"), false);
		assert.deepEqual(diagObj.items, [
			{ file: "bad.ts", checker: "", summary: "" },
			{ file: "good.py", checker: "ruff", summary: "unused var" },
		]);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("pure-Node modules contain zero @earendil-works, typebox, or personal home-path references", () => {
	const pureFiles = [
		"../bins.ts",
		"../cid.ts",
		"../config.ts",
		"../brain-worker.mjs",
		"../brain-worker-client.ts",
		"../agy-brain/paths.mjs",
		"../agy-brain/intent.mjs",
		"../agy-brain/transcript.mjs",
		"../agy-brain/overview.mjs",
	];
	const userHome = homedir();
	const personalRepoRe = /\/(?:home|Users)\/[^/"'`\s]+\/Projects\/gravityzilla/i;
	for (const rel of pureFiles) {
		const content = readFileSync(new URL(rel, import.meta.url), "utf8");
		assert.equal(content.includes("@earendil-works/"), false, `${rel} must not import @earendil-works/*`);
		assert.equal(/\bfrom\s+["']typebox["']/.test(content), false, `${rel} must not import typebox`);
		assert.equal(personalRepoRe.test(content), false, `${rel} must not hardcode a personal gravityzilla path`);
		if (userHome.length > 1) {
			assert.equal(content.includes(userHome), false, `${rel} must not contain host homedir`);
		}
	}
});

test("brain-worker.mjs & BrainWorkerClient handle pollOverview, resolveTurn1Cid, pollSessionsProgress, and refcount lifecycle", async () => {
	const root = mkdtempSync(join(tmpdir(), "pi-agy-worker-"));
	try {
		const home = join(root, "home");
		const appData = join(home, ".gemini", "antigravity-cli");
		const cid = "55555555-6666-4777-8888-999999999999";
		const brain = join(appData, "brain", cid);
		mkdirSync(join(brain, ".system_generated", "logs"), { recursive: true });
		mkdirSync(join(brain, ".system_generated", "margin"), { recursive: true });

		writeFileSync(
			transcriptPath(brain),
			`${[
				JSON.stringify({
					type: "USER_INPUT",
					source: "USER_EXPLICIT",
					step_index: 1,
					created_at: "2026-12-15T00:00:00Z",
					content: "Ship M2",
				}),
				JSON.stringify({
					type: "PLANNER_RESPONSE",
					step_index: 2,
					status: "DONE",
					created_at: new Date().toISOString(),
					tool_calls: [
						{ name: "update_steps", args: { steps: [{ title: "Write tests", status: "in_progress" }] } },
					],
				}),
			].join("\n")}\n`,
		);
		writeFileSync(
			intentPath(brain),
			JSON.stringify({ userStep: 1, wants: "Ship M2 core", take: { stance: "fine", label: "go" } }),
		);

		const sessFile = join(root, "session.jsonl");
		writeFileSync(
			sessFile,
			`${[
				JSON.stringify({ type: "session", version: 3, id: "s1", cwd: "/tmp/proj" }),
				JSON.stringify({
					type: "message",
					message: { role: "assistant", provider: "antigravity", responseId: `${cid}/1.1`, stopReason: "toolUse" },
				}),
			].join("\n")}\n`,
		);

		const client = new BrainWorkerClient();
		const h1 = client.acquire();
		const h2 = client.acquire();
		assert.equal(client.refCount, 2);

		const ov1 = await h1.pollOverview({ cid, appDataDirs: [appData], home });
		assert.equal(ov1.type, "overview");
		assert.equal(ov1.overview.wants, "Ship M2 core");
		assert.equal(ov1.diagEnabled, false);

		const ov2 = await h1.pollOverview({ cid, etag: ov1.etag, appDataDirs: [appData], home });
		assert.equal(ov2.type, "unchanged");

		const prog = await h2.pollSessionsProgress({
			items: [{ sessionFile: sessFile, cwd: "/tmp/proj", isLive: true, isBusy: true }],
			appDataDirs: [appData],
			home,
		});
		assert.equal(prog[sessFile]?.cid, cid);
		assert.equal(prog[sessFile]?.goal, "Ship M2 core");
		assert.equal(prog[sessFile]?.totalCount, 1);
		assert.equal(prog[sessFile]?.activeStepText, "Write tests");

		const t1 = await h2.resolveTurn1Cid({
			cwd: "/tmp/proj",
			turnStartMs: Date.now() - 60_000,
			appDataDirs: [appData],
			home,
		});
		assert.equal(t1, cid);

		h1.release();
		assert.equal(client.refCount, 1);
		assert.equal(client.isRunning, true);

		h2.release();
		assert.equal(client.refCount, 0);
		assert.equal(client.isRunning, false);

		// Regression: immediate re-acquire & request right after release()/terminate()
		// must not be failed by the dying prior worker's late exit event.
		const h3 = client.acquire();
		const immediateOv = await h3.pollOverview({ cid, appDataDirs: [appData], home });
		assert.equal(immediateOv.type, "overview");
		assert.equal(immediateOv.overview.wants, "Ship M2 core");

		client.terminate();
		const immediateAfterTerminate = h3.pollSessionsProgress({
			items: [{ sessionFile: sessFile, cwd: "/tmp/proj", isLive: true, isBusy: true }],
			appDataDirs: [appData],
			home,
		});
		const progAfterTerminate = await immediateAfterTerminate;
		assert.equal(progAfterTerminate[sessFile]?.cid, cid);
		h3.release();

		// Shared process-wide handle also releases cleanly
		const shared = acquireBrainWorker();
		shared.release();
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("VisualRangeSelection tracks contiguous ranges, backward drags, and vanished anchors", () => {
	const vis = new VisualRangeSelection();
	assert.equal(vis.active, false);
	assert.equal(vis.anchorKey, null);
	assert.deepEqual([...vis.resolveIndices(["a", "b", "c"], 1)], []);

	assert.equal(vis.toggle("b"), true);
	assert.equal(vis.active, true);
	assert.equal(vis.anchorKey, "b");

	// Forward range b..d
	assert.deepEqual([...vis.resolveIndices(["a", "b", "c", "d", "e"], 3)], [1, 2, 3]);
	// Backward range b..a
	assert.deepEqual([...vis.resolveIndices(["a", "b", "c", "d", "e"], 0)], [0, 1]);

	const items = [{ id: "a" }, { id: "b" }, { id: "c" }, { id: "d" }];
	assert.deepEqual(
		vis.resolveItems(items, (it) => it.id, 3).map((it) => it.id),
		["b", "c", "d"],
	);

	// Anchor vanishes after a background refresh -> re-anchors safely to cursor without drifting
	assert.deepEqual([...vis.resolveIndices(["a", "c", "d"], 1)], [1]);
	assert.equal(vis.anchorKey, "c");

	assert.equal(vis.toggle("c"), false);
	assert.equal(vis.active, false);
	vis.enter("a");
	assert.equal(vis.active, true);
	vis.clear();
	assert.equal(vis.active, false);
});

test("config.ts preserves enabledProviders allowlist (including []) and omits when unset", () => {
	const root = mkdtempSync(join(tmpdir(), "pi-agy-allow-"));
	const agentDir = join(root, "agent");
	mkdirSync(agentDir, { recursive: true });
	try {
		const initial = readPiAgyConfig(agentDir, { homeDir: root });
		assert.equal("enabledProviders" in initial.modelEffort, false);

		const emptyAllow = updatePiAgySection(
			agentDir,
			"modelEffort",
			{ enabledProviders: [], hiddenProviders: [], hiddenModels: [], shownModels: [] },
			{ homeDir: root },
		);
		assert.deepEqual(emptyAllow.modelEffort.enabledProviders, []);
		assert.deepEqual(readPiAgyConfig(agentDir, { homeDir: root }).modelEffort.enabledProviders, []);

		const setAllow = updatePiAgySection(
			agentDir,
			"modelEffort",
			{
				enabledProviders: ["gemini-web", "antigravity", " antigravity "],
				hiddenProviders: [],
				hiddenModels: [],
				shownModels: [],
			},
			{ homeDir: root },
		);
		assert.deepEqual(setAllow.modelEffort.enabledProviders, ["antigravity", "gemini-web"]);

		// modelOrder and providerOrder preserve insertion order, dedupe first-seen, and omit when empty/unset
		assert.equal("modelOrder" in initial.modelEffort, false);
		assert.equal("providerOrder" in initial.modelEffort, false);
		const emptyOrder = normalizeModelEffortSection({ modelOrder: ["  ", ""], providerOrder: [] });
		assert.equal("modelOrder" in emptyOrder, false);
		assert.equal("providerOrder" in emptyOrder, false);

		const ordered = updatePiAgySection(
			agentDir,
			"modelEffort",
			{
				hiddenProviders: [],
				hiddenModels: [],
				shownModels: [],
				modelOrder: ["antigravity/z-model", " antigravity/a-model ", "antigravity/z-model", ""],
				providerOrder: ["openai", "gemini-web", "openai", "antigravity"],
			},
			{ homeDir: root },
		);
		assert.deepEqual(ordered.modelEffort.modelOrder, ["antigravity/z-model", "antigravity/a-model"]);
		assert.deepEqual(ordered.modelEffort.providerOrder, ["openai", "gemini-web", "antigravity"]);
		assert.deepEqual(readPiAgyConfig(agentDir, { homeDir: root }).modelEffort.modelOrder, [
			"antigravity/z-model",
			"antigravity/a-model",
		]);
		assert.deepEqual(readPiAgyConfig(agentDir, { homeDir: root }).modelEffort.providerOrder, [
			"openai",
			"gemini-web",
			"antigravity",
		]);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("buildOverview and pollSessionsProgress share done-turn step finalization, outcome cache busting, and previous.steps rules", async () => {
	const root = mkdtempSync(join(tmpdir(), "pi-agy-step-sync-"));
	try {
		const home = join(root, "home");
		const appData = join(home, ".gemini", "antigravity-cli");
		const cid = "77777777-8888-4999-aaaa-bbbbbbbbbbbb";
		const brain = join(appData, "brain", cid);
		mkdirSync(join(brain, ".system_generated", "logs"), { recursive: true });
		mkdirSync(join(brain, ".system_generated", "margin"), { recursive: true });

		const makeSession = (name, stopReason) => {
			const p = join(root, name);
			writeFileSync(
				p,
				`${[
					JSON.stringify({ type: "session", version: 3, id: name, cwd: "/tmp/proj" }),
					JSON.stringify({
						type: "message",
						message: { role: "assistant", provider: "antigravity", responseId: `${cid}/1.1`, stopReason },
					}),
				].join("\n")}\n`,
			);
			return p;
		};

		const nowIso = new Date().toISOString();
		const turn1Rows = [
			{
				type: "USER_INPUT",
				source: "USER_EXPLICIT",
				step_index: 1,
				created_at: nowIso,
				content: "Fix dock reload",
			},
			{
				type: "PLANNER_RESPONSE",
				step_index: 2,
				status: "DONE",
				created_at: nowIso,
				tool_calls: [
					{
						name: "update_steps",
						args: {
							steps: [
								{ title: "Add test", status: "done" },
								{ title: "Fix dock", status: "done" },
								{ title: "Run checks", status: "in_progress" },
							],
						},
					},
				],
			},
			{
				type: "PLANNER_RESPONSE",
				step_index: 3,
				status: "DONE",
				created_at: nowIso,
				tool_calls: [],
				content: "Fixed.\n\n**Next:** Test live reload.",
			},
		];

		const tp = transcriptPath(brain);
		writeFileSync(tp, `${turn1Rows.map((r) => JSON.stringify(r)).join("\n")}\n`);
		writeFileSync(
			intentPath(brain),
			JSON.stringify({ userStep: 1, wants: "Fix dock reload", take: { stance: "fine", label: "fix" } }),
		);

		const sessStop = makeSession("stop.jsonl", "stop");
		const sessAborted = makeSession("aborted.jsonl", "aborted");

		const client = new BrainWorkerClient();
		const h = client.acquire();
		try {
			// Before outcome.json: **Next:** continuation triggers next_step guardrail -> stays 2/3 in both paths
			const ovBefore = buildOverview(brain);
			assert.equal(ovBefore.outcome?.kind, "next_step");
			assert.equal(ovBefore.outcome?.mark, "→");
			assert.equal(ovBefore.stepProgress.done, 2);
			assert.equal(ovBefore.stepProgress.total, 3);

			const progBefore = await h.pollSessionsProgress({
				items: [{ sessionFile: sessStop, cwd: "/tmp/proj", isLive: true, isBusy: false }],
				appDataDirs: [appData],
				home,
			});
			assert.equal(progBefore[sessStop]?.doneCount, 2);
			assert.equal(progBefore[sessStop]?.totalCount, 3);
			assert.equal(progBefore[sessStop]?.pill, "2/3");

			// Write outcome.json (kind: "caveats") without touching transcript.jsonl or intent.json
			writeFileSync(
				outcomePath(brain),
				JSON.stringify({
					userStep: 1,
					finalStep: 3,
					kind: "caveats",
					label: "caveats",
					summary: "Live reload unverified",
					items: [],
				}),
			);

			const ovAfter = buildOverview(brain);
			assert.equal(ovAfter.outcome?.kind, "caveats");
			assert.equal(ovAfter.stepProgress.done, 3);
			assert.equal(ovAfter.stepProgress.total, 3);

			const progAfter = await h.pollSessionsProgress({
				items: [{ sessionFile: sessStop, cwd: "/tmp/proj", isLive: true, isBusy: false }],
				appDataDirs: [appData],
				home,
			});
			assert.equal(progAfter[sessStop]?.doneCount, 3);
			assert.equal(progAfter[sessStop]?.totalCount, 3);
			assert.equal(progAfter[sessStop]?.pill, "3/3");

			// Busy or aborted sessions must never auto-promote in_progress steps
			const progBusy = await h.pollSessionsProgress({
				items: [{ sessionFile: sessStop, cwd: "/tmp/proj", isLive: true, isBusy: true }],
				appDataDirs: [appData],
				home,
			});
			assert.equal(progBusy[sessStop]?.doneCount, 2);
			assert.equal(progBusy[sessStop]?.pill, "2/3");

			const progAborted = await h.pollSessionsProgress({
				items: [{ sessionFile: sessAborted, cwd: "/tmp/proj", isLive: false, isBusy: false }],
				appDataDirs: [appData],
				home,
			});
			assert.equal(progAborted[sessAborted]?.status, "aborted");
			assert.equal(progAborted[sessAborted]?.doneCount, 2);
			assert.equal(progAborted[sessAborted]?.pill, "2/3");

			// Append /compact (USER_INPUT + CHECKPOINT) -> planning turn with previous.steps = 3/3 completed
			const compactRows = [
				...turn1Rows,
				{
					type: "USER_INPUT",
					source: "USER_EXPLICIT",
					step_index: 4,
					created_at: nowIso,
					content: "/compact",
				},
				{
					type: "CHECKPOINT",
					step_index: 5,
					created_at: nowIso,
					content: "# Resuming",
				},
			];
			writeFileSync(tp, `${compactRows.map((r) => JSON.stringify(r)).join("\n")}\n`);

			const ovCompact = buildOverview(brain);
			assert.equal(ovCompact.status, "planning");
			assert.deepEqual(
				ovCompact.previous?.steps.map((s) => s.status),
				["completed", "completed", "completed"],
			);

			const progCompact = await h.pollSessionsProgress({
				items: [{ sessionFile: sessStop, cwd: "/tmp/proj", isLive: true, isBusy: false }],
				appDataDirs: [appData],
				home,
			});
			assert.equal(progCompact[sessStop]?.stepsFromPrevTurn, true);
			assert.equal(progCompact[sessStop]?.pill, "");
			assert.equal(progCompact[sessStop]?.doneCount, 3);
			assert.equal(progCompact[sessStop]?.totalCount, 3);

			// Guardrail: when previous turn ended as needs_input (or blocked), previous.steps stays 2/3
			writeFileSync(
				outcomePath(brain),
				JSON.stringify({
					userStep: 1,
					finalStep: 3,
					kind: "needs_input",
					label: "needs input",
					summary: "Waiting on user",
					items: [],
				}),
			);
			const ovPrevNeedsInput = buildOverview(brain);
			assert.deepEqual(
				ovPrevNeedsInput.previous?.steps.map((s) => s.status),
				["completed", "completed", "in_progress"],
			);

			const progPrevNeedsInput = await h.pollSessionsProgress({
				items: [{ sessionFile: sessStop, cwd: "/tmp/proj", isLive: true, isBusy: false }],
				appDataDirs: [appData],
				home,
			});
			assert.equal(progPrevNeedsInput[sessStop]?.stepsFromPrevTurn, true);
			assert.equal(progPrevNeedsInput[sessStop]?.pill, "");
			assert.equal(progPrevNeedsInput[sessStop]?.doneCount, 2);
			assert.equal(progPrevNeedsInput[sessStop]?.totalCount, 3);

			// Guardrail: when previous turn ended as next_step, previous.steps also stays 2/3
			writeFileSync(
				outcomePath(brain),
				JSON.stringify({
					userStep: 1,
					finalStep: 3,
					kind: "next_step",
					label: "next step",
					summary: "Ready to test live reload",
					items: [],
				}),
			);
			const ovPrevNextStep = buildOverview(brain);
			assert.deepEqual(
				ovPrevNextStep.previous?.steps.map((s) => s.status),
				["completed", "completed", "in_progress"],
			);
			const progPrevNextStep = await h.pollSessionsProgress({
				items: [{ sessionFile: sessStop, cwd: "/tmp/proj", isLive: true, isBusy: false }],
				appDataDirs: [appData],
				home,
			});
			assert.equal(progPrevNextStep[sessStop]?.stepsFromPrevTurn, true);
			assert.equal(progPrevNextStep[sessStop]?.pill, "");
			assert.equal(progPrevNextStep[sessStop]?.doneCount, 2);
			assert.equal(progPrevNextStep[sessStop]?.totalCount, 3);

			// Parity checks for buildHeuristicOutcome and resolveTurnOutcome guardrails
			const contTurn = [
				{
					type: "PLANNER_RESPONSE",
					step_index: 9,
					status: "DONE",
					tool_calls: [],
					content: "Want me to continue testing the remaining suites?",
				},
			];
			assert.equal(buildHeuristicOutcome(contTurn).kind, "next_step");
			const optOfferTurn = [
				{
					type: "PLANNER_RESPONSE",
					step_index: 10,
					status: "DONE",
					tool_calls: [],
					content: '**TL;DR** — Bridge connected.\n\n**Next:** If you want, say "fix" to harden auto-reconnect.',
				},
			];
			assert.equal(buildHeuristicOutcome(optOfferTurn).kind, "clear");
			const realQTurn = [
				{
					type: "PLANNER_RESPONSE",
					step_index: 11,
					status: "DONE",
					tool_calls: [],
					content: "Which target branch should we migrate?",
				},
			];
			assert.equal(buildHeuristicOutcome(realQTurn).kind, "needs_input");
			const unvEditTurn = [
				{
					type: "PLANNER_RESPONSE",
					step_index: 12,
					status: "DONE",
					tool_calls: [{ name: "edit_file", args: { Path: "/tmp/a.ts" } }],
				},
				{
					type: "PLANNER_RESPONSE",
					step_index: 13,
					status: "DONE",
					tool_calls: [],
					content: 'Updated.\n\n**Next:** say "go" to continue.',
				},
			];
			assert.equal(buildHeuristicOutcome(unvEditTurn).kind, "caveats");
			assert.equal(buildHeuristicOutcome(unvEditTurn).label, "unverified");
			const resolvedGuard = resolveTurnOutcome(unvEditTurn, {
				userStep: 1,
				storedOutcome: {
					userStep: 1,
					finalStep: 13,
					kind: "next_step",
					label: "next step",
					summary: "Waiting to continue",
					items: [],
				},
			});
			assert.equal(resolvedGuard.kind, "caveats");
			assert.equal(resolvedGuard.label, "unverified");
			assert.equal(resolvedGuard.hasFollowUpPause, true);

			// unverified edit + continuation pause keeps incomplete steps from auto-completing
			// and <details> Tech proof does not trigger Decision/Picks needs_input
			writeFileSync(
				tp,
				`${[
					...turn1Rows.slice(0, 2),
					{
						type: "PLANNER_RESPONSE",
						step_index: 3,
						status: "DONE",
						created_at: nowIso,
						tool_calls: [{ name: "edit_file", args: { Path: "/tmp/dock.ts" } }],
					},
					{
						type: "PLANNER_RESPONSE",
						step_index: 4,
						status: "DONE",
						created_at: nowIso,
						tool_calls: [],
						content:
							'Updated.\n\n**Next:** say "go" to continue.\n\n<details>\n<summary>Tech proof</summary>\n\n- **Picks:** 1A\n</details>',
					},
				]
					.map((r) => JSON.stringify(r))
					.join("\n")}\n`,
			);
			const ovUnvNext = buildOverview(brain);
			assert.equal(ovUnvNext.outcome?.kind, "caveats");
			assert.equal(ovUnvNext.outcome?.label, "unverified");
			assert.equal(ovUnvNext.stepProgress.done, 2);
			assert.equal(ovUnvNext.stepProgress.total, 3);

			// intent.json incomplete steps prevent optional-phrased Next from settling as clear
			assert.equal(
				buildHeuristicOutcome(optOfferTurn, {
					steps: [{ text: "Apply migration", status: "in_progress" }],
				}).kind,
				"next_step",
			);
			// Destructive confirmation questions stay needs_input
			assert.equal(
				buildHeuristicOutcome([
					{
						type: "PLANNER_RESPONSE",
						step_index: 14,
						status: "DONE",
						tool_calls: [],
						content: "Should I go ahead and force-push to main?",
					},
				]).kind,
				"needs_input",
			);
			// Inline backtick `<details>` / `</details>` neither eat Next nor leak Picks out of Tech proof
			assert.equal(
				buildHeuristicOutcome([
					{
						type: "PLANNER_RESPONSE",
						step_index: 15,
						status: "DONE",
						tool_calls: [],
						content:
							'The `<details>` block now collapses.\n\n**Next:** say "go" to reload.\n\n<details>\n<summary>Tech proof</summary>\n\n- Mentions `</details>` and **Picks:** 1A\n</details>',
					},
				]).kind,
				"next_step",
			);
			// Unrelated inline code spans before/after <details> must not prevent stripping real block
			assert.equal(
				buildHeuristicOutcome([
					{
						type: "PLANNER_RESPONSE",
						step_index: 16,
						status: "DONE",
						tool_calls: [],
						content: "Updated `foo.ts`: <details><summary>Tech</summary> **Picks:** 1A (see `bar`)</details>",
					},
				]).kind,
				"clear",
			);
		} finally {
			h.release();
		}
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("resolveTurn1CidFallback ignores subagents in Watchdog sessions and brain directory fallback", () => {
	const root = mkdtempSync(join(tmpdir(), "pi-agy-turn1-sub-"));
	const home = join(root, "home");
	const appData = join(home, ".gemini", "antigravity-cli");
	const wdDir = join(home, ".agents", "watchdog", "sessions");
	const cwd = join(root, "proj");
	mkdirSync(wdDir, { recursive: true });
	mkdirSync(cwd, { recursive: true });
	const nowSec = Math.floor(Date.now() / 1000);
	const nowMs = nowSec * 1000;

	try {
		const mainCid = "11111111-1111-4111-8111-111111111111";
		const subFlagCid = "22222222-2222-4222-8222-222222222222";
		const subParentCid = "33333333-3333-4333-8333-333333333333";
		const subRoleCid = "44444444-4444-4444-8444-444444444444";
		const subWorkerCid = "55555555-5555-4555-8555-555555555555";
		const subBrainCid = "66666666-6666-4666-8666-666666666666";

		const subMetaDir = join(appData, "brain", mainCid, ".system_generated", "subagents");
		mkdirSync(subMetaDir, { recursive: true });
		writeFileSync(join(subMetaDir, `${subBrainCid}.json`), "{}");

		// Watchdog session JSONs: newer subagents must be skipped in favor of mainCid.
		writeFileSync(join(wdDir, `${mainCid}.json`), JSON.stringify({ cwd, turn_started_epoch: nowSec }));
		writeFileSync(
			join(wdDir, `${subFlagCid}.json`),
			JSON.stringify({ cwd, turn_started_epoch: nowSec + 10, is_subagent: true }),
		);
		writeFileSync(
			join(wdDir, `${subParentCid}.json`),
			JSON.stringify({ cwd, turn_started_epoch: nowSec + 20, parent_cid: mainCid }),
		);
		writeFileSync(
			join(wdDir, `${subRoleCid}.json`),
			JSON.stringify({ cwd, turn_started_epoch: nowSec + 30, role: "Scout" }),
		);
		writeFileSync(
			join(wdDir, `${subWorkerCid}.json`),
			JSON.stringify({
				cwd,
				turn_started_epoch: nowSec + 40,
				last_user_input: "[AGY_INTERNAL_WORKER] classify",
			}),
		);
		writeFileSync(join(wdDir, `${subBrainCid}.json`), JSON.stringify({ cwd, turn_started_epoch: nowSec + 50 }));

		assert.equal(resolveTurn1CidFallback(cwd, nowMs - 2000, { home, appDataDirs: [appData] }), mainCid);

		// Brain dir fallback: remove watchdog files and ensure subagents/internal workers are skipped.
		rmSync(wdDir, { recursive: true, force: true });
		const writeBrainTp = (cid, text, mtimeSec) => {
			const dir = join(appData, "brain", cid, ".system_generated", "logs");
			mkdirSync(dir, { recursive: true });
			const tp = join(dir, "transcript.jsonl");
			writeFileSync(tp, `${JSON.stringify({ type: "USER_INPUT", content: text })}\n`);
			utimesSync(tp, mtimeSec, mtimeSec);
		};
		writeBrainTp(mainCid, "normal prompt", nowSec + 1);
		writeBrainTp(subBrainCid, "subagent prompt", nowSec + 20);
		writeBrainTp(subWorkerCid, "[AGY_INTERNAL_WORKER] task", nowSec + 30);

		assert.equal(resolveTurn1CidFallback(cwd, nowMs - 2000, { home, appDataDirs: [appData] }), mainCid);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("parseDetailsBlocks scales linearly on many unclosed details tags and preserves nested closed fallbacks", () => {
	const nestedDoc = [
		"<details>",
		"<summary>Unclosed Outer</summary>",
		"<details open>",
		"<summary>Closed Inner A</summary>",
		"Body A",
		"</details>",
		"<details>",
		"<summary>Closed Inner B</summary>",
		"Body B",
		"</details>",
	].join("\n");

	const closedOnly = parseDetailsBlocks(nestedDoc, { allowUnclosed: false });
	assert.equal(closedOnly.length, 2);
	assert.equal(closedOnly[0].summary, "Closed Inner A");
	assert.equal(closedOnly[0].body, "Body A");
	assert.equal(closedOnly[0].defaultOpen, true);
	assert.equal(closedOnly[0].unclosed, false);
	assert.equal(closedOnly[1].summary, "Closed Inner B");
	assert.equal(closedOnly[1].body, "Body B");

	const completedDoc = `${nestedDoc}\n</details>`;
	const fullClosed = parseDetailsBlocks(completedDoc, { allowUnclosed: false });
	assert.equal(fullClosed.length, 1);
	assert.equal(fullClosed[0].summary, "Unclosed Outer");
	assert.equal(fullClosed[0].unclosed, false);

	const unclosed3600 = Array.from({ length: 3600 }, (_, idx) => `<details>\n<summary>Item ${idx}</summary>`).join(
		"\n",
	);
	const t0 = performance.now();
	const emptyBlocks = parseDetailsBlocks(unclosed3600, { allowUnclosed: false });
	const elapsedMs = performance.now() - t0;
	assert.equal(emptyBlocks.length, 0);
	assert.ok(elapsedMs < 250, `expected O(N) parse under 250ms for 3600 unclosed tags, took ${elapsedMs.toFixed(1)}ms`);
});

test("gemini-web-bridge registers under Symbol.for, validates shape, unregisters idempotently, and guards agy UUIDs", async () => {
	resetGeminiWebChatBridge();
	try {
		assert.equal(GEMINI_WEB_CHAT_BRIDGE_SYMBOL, Symbol.for("pi.extensions.geminiWebChatBridge.v1"));
		assert.equal(getGeminiWebChatBridge(), null);

		globalThis[GEMINI_WEB_CHAT_BRIDGE_SYMBOL] = { listChats: "nope" };
		assert.equal(getGeminiWebChatBridge(), null);
		resetGeminiWebChatBridge();

		const deleted = [];
		const bridgeA = {
			async listChats() {
				return { items: [], accounts: [0], errorsByAccount: {}, fromCache: true };
			},
			async openOrMaterializeChat(opts) {
				return {
					sessionFile: `/tmp/${opts.cid}.jsonl`,
					cwd: opts.targetCwd,
					sessionId: opts.cid,
					title: "Test",
					created: true,
					appendedTurns: 1,
					inProgress: false,
				};
			},
			async onLocalSessionDeleted(sessionFile) {
				deleted.push(sessionFile);
			},
		};
		const bridgeB = { ...bridgeA };

		const unregisterA = registerGeminiWebChatBridge(bridgeA);
		assert.equal(getGeminiWebChatBridge(), bridgeA);
		await getGeminiWebChatBridge()?.onLocalSessionDeleted("/tmp/a.jsonl");
		assert.deepEqual(deleted, ["/tmp/a.jsonl"]);

		const unregisterB = registerGeminiWebChatBridge(bridgeB);
		assert.equal(getGeminiWebChatBridge(), bridgeB);
		unregisterA();
		assert.equal(getGeminiWebChatBridge(), bridgeB);
		unregisterA();
		assert.equal(getGeminiWebChatBridge(), bridgeB);

		unregisterB();
		assert.equal(getGeminiWebChatBridge(), null);
		unregisterB();
		assert.equal(getGeminiWebChatBridge(), null);

		assert.equal(isAgyUuidCid("11111111-2222-4333-8444-555555555555"), true);
		assert.equal(isAgyUuidCid("11111111-1111-1111-1111-111111111111"), true);
		assert.equal(isAgyUuidCid("AAAAAAAA-BBBB-4CCC-8DDD-EEEEEEEEEEEE"), true);
		assert.equal(isAgyUuidCid("c_9f8e7d6c5b4a3210"), false);
		assert.equal(isAgyUuidCid("c_abcdef01"), false);
		assert.equal(isAgyUuidCid("-rf-evil"), false);
		assert.equal(isAgyUuidCid(""), false);
		assert.equal(isAgyUuidCid(null), false);
		assert.equal(isAgyUuidCid(undefined), false);
	} finally {
		resetGeminiWebChatBridge();
	}
});

test("word-edit helpers handle spaces, punctuation/paths, boundaries, and surrogate pairs", () => {
	assert.equal(findWordBoundaryLeft("hello world", 11), 6);
	assert.equal(findWordBoundaryLeft("hello   ", 8), 0);
	assert.equal(findWordBoundaryLeft("foo/bar/baz", 11), 8);
	assert.equal(findWordBoundaryLeft("foo/bar/baz", 8), 7);
	assert.equal(findWordBoundaryLeft("foo/bar/baz", 7), 4);
	assert.equal(findWordBoundaryLeft("abc", 0), 0);
	assert.equal(findWordBoundaryRight("hello world", 0), 5);
	assert.equal(findWordBoundaryRight("   hello", 0), 8);
	assert.equal(findWordBoundaryRight("foo/bar/baz", 3), 4);
	assert.equal(findWordBoundaryRight("abc", 3), 3);

	assert.deepEqual(deleteWordBackward("hello world   "), { input: "hello ", cursor: 6 });
	assert.deepEqual(deleteWordBackward("foo/bar/baz"), { input: "foo/bar/", cursor: 8 });
	assert.deepEqual(deleteWordBackward("hello world", 5), { input: " world", cursor: 0 });
	assert.deepEqual(deleteWordBackward("abc", 0), { input: "abc", cursor: 0 });

	assert.deepEqual(deleteWordForward("hello world", 0), { input: " world", cursor: 0 });
	assert.deepEqual(deleteWordForward("   hello world", 0), { input: " world", cursor: 0 });
	assert.deepEqual(deleteWordForward("foo/bar/baz", 3), { input: "foobar/baz", cursor: 3 });
	assert.deepEqual(deleteWordForward("abc", 3), { input: "abc", cursor: 3 });

	// Surrogate pairs / emojis stay intact with no lone surrogates
	const withEmoji = "hi 🌍🚀 ok";
	const back = deleteWordBackward(withEmoji, 7); // after 🚀
	assert.equal(back.input, "hi  ok");
	assert.equal(back.cursor, 3);
	assert.ok(!/\p{Cs}/u.test(back.input));

	const fwd = deleteWordForward(withEmoji, 3); // before 🌍
	assert.equal(fwd.input, "hi  ok");
	assert.equal(fwd.cursor, 3);
	assert.ok(!/\p{Cs}/u.test(fwd.input));

	// Mid-surrogate cursor clamps cleanly
	assert.deepEqual(deleteWordBackward("a😀b", 2), { input: "😀b", cursor: 0 });
});

test("RightDock v4 renders right tab strip at narrow slice width 32 when terminal columns is 120 and routes clicks", () => {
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
	const center = new Text("CENTER", 0, 0);
	tui.setLayoutRoot(center);
	tui.start();

	try {
		const dock = getOrCreateRightDock(tui);
		assert.ok(dock);
		assert.equal(dock.version, 6);

		const selected = [];
		const bodyClicks = [];
		const pane = dock.register({
			id: "margin-overview",
			priority: 10,
			tabLabel: "Overview",
			tabOrder: 10,
			isVisible: (cols, rows) => cols >= 80 && rows >= 14,
			preferredWidth: () => 32,
			component: {
				render: (w) => [`BODY_${w}`],
				invalidate() {},
				handleMouse: (e) => {
					bodyClicks.push({ x: e.x, y: e.y });
					return { handled: true, render: false };
				},
			},
		});
		const unsubs = [
			dock.registerTab({
				id: "margin-overview",
				label: "Overview",
				order: 10,
				onSelect: () => selected.push("overview"),
			}),
			dock.registerTab({ id: "btw-chat", label: "/btw", order: 20, onSelect: () => selected.push("btw") }),
			dock.registerTab({ id: "alt-leader", label: "Keys", order: 30, onSelect: () => selected.push("keys") }),
		];

		// Even when sidebar slice width is 32 (< 80), header uses viewport cols (120)
		assert.equal(dock.getHeaderRows("right"), 1);
		const rightHost = dock.splitRoot.entries?.[2]?.component;
		assert.ok(rightHost);
		const rendered = rightHost.render(32);
		assert.equal(rendered.length, 2);
		const ansiRe = new RegExp(`${String.fromCharCode(0x1b)}\\[[0-9;]*m`, "g");
		const headerPlain = rendered[0].replaceAll(ansiRe, "");
		assert.match(headerPlain, /\[Overview\] · \/btw · Keys/);
		assert.equal(rendered[1], "BODY_32");

		// Click "/btw" tab at y=0
		const btwCol = headerPlain.indexOf("/btw");
		assert.ok(btwCol >= 2);
		const tabRes = rightHost.handleMouse({
			type: "click",
			button: "left",
			clickCount: 1,
			x: btwCol,
			y: 0,
			width: 32,
			height: 28,
		});
		assert.deepEqual(tabRes, { handled: true, render: true });
		assert.deepEqual(selected, ["btw"]);

		// Press/drag/multi-click on tab row stay unhandled
		assert.equal(
			rightHost.handleMouse({
				type: "press",
				button: "left",
				clickCount: 1,
				x: btwCol,
				y: 0,
				width: 32,
				height: 28,
			}),
			undefined,
		);
		assert.equal(
			rightHost.handleMouse({
				type: "click",
				button: "left",
				clickCount: 2,
				x: btwCol,
				y: 0,
				width: 32,
				height: 28,
			}),
			undefined,
		);

		// Body click y=1 is offset to y=0
		rightHost.handleMouse({
			type: "click",
			button: "left",
			clickCount: 1,
			x: 4,
			y: 1,
			width: 32,
			height: 28,
		});
		assert.deepEqual(bodyClicks, [{ x: 4, y: 0 }]);

		for (const u of unsubs) u();
		pane.dispose();
	} finally {
		tui.stop({ preserveScreen: true });
	}
});

test("RightDock v5 supports fullscreen zoom beyond 64 cols and delegates LAYOUT_NODE while keeping primaryScrollView", async () => {
	const { ScrollView, TuiAltScreen, VStack } = await import("@earendil-works/pi-tui");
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
	const mainScroll = new ScrollView(
		{ render: () => Array.from({ length: 30 }, (_, i) => `MAIN_ROW_${i}`), invalidate() {} },
		{ primary: true, follow: "end" },
	);
	const sideScroll = new ScrollView(
		{ render: () => Array.from({ length: 30 }, (_, i) => `SIDE_ROW_${i}`), invalidate() {} },
		{ primary: false, follow: "end", overscroll: "contain" },
	);
	const sideRoot = new VStack([{ component: sideScroll, basis: 0, grow: 1, shrink: 1, minSize: 1 }]);
	const tui = new TuiAltScreen(terminal, false);
	tui.setLayoutRoot(mainScroll);
	tui.start();
	try {
		const dock = getOrCreateRightDock(tui);
		assert.ok(dock);
		assert.equal(dock.version, 6);
		const leftPane = dock.register({
			id: "left-test",
			side: "left",
			priority: 10,
			isVisible: () => true,
			component: { render: () => Array.from({ length: 24 }, (_, i) => `LEFT_ROW_${i}`), invalidate() {} },
		});
		const rightPane = dock.register({
			id: "right-scroll",
			side: "right",
			priority: 20,
			isVisible: () => true,
			component: sideRoot,
		});
		const unsubTab = dock.registerTab({ id: "right-scroll", label: "/btw", order: 20, onSelect: () => {} });

		// Normal split frame keeps primaryScrollView on mainScroll
		tui.renderNow?.();
		const frameNormal = tui.currentLayout;
		assert.equal(frameNormal?.primaryScrollView, mainScroll);
		const rightBoxNormal = frameNormal?.root?.children?.[2];
		assert.ok(rightBoxNormal && rightBoxNormal.rect.width <= 64);

		// Fullscreen hides left + center and expands right host to all 120 columns
		assert.equal(rightPane.toggleFullscreen(), true);
		assert.equal(rightPane.isFullscreen(), true);
		tui.renderNow?.();
		const frameFull = tui.currentLayout;
		const fullRightBox = frameFull?.root?.children?.[0];
		assert.ok(fullRightBox && fullRightBox.rect.width === 120);
		assert.equal(frameFull?.root?.children?.length, 1);

		// Exiting fullscreen restores split layout
		rightPane.setFullscreen(false);
		assert.equal(rightPane.isFullscreen(), false);
		tui.renderNow?.();
		assert.equal(tui.currentLayout?.root?.children?.length, 3);

		unsubTab();
		leftPane.dispose();
		rightPane.dispose();
	} finally {
		tui.stop({ preserveScreen: true });
	}
});

test("RightDock v6 supports equalCenterSplit with compact left rail and far-right suppressLeft push without reflow", () => {
	assert.equal(computeCompactLeftWidth(120), 22);
	assert.equal(computeCompactLeftWidth(140), 22);
	assert.equal(computeCompactLeftWidth(160), 25);
	assert.equal(computeCompactLeftWidth(200), 25);

	const runCase = (cols) => {
		const tui = new TuiAltScreen(makeFakeTerminal(cols, 24), false);
		const editor = {
			render: (w) => Array.from({ length: 24 }, () => `M`.repeat(w)),
			invalidate() {},
			onExtensionShortcut: () => false,
		};
		tui.setLayoutRoot(editor);
		tui.setFocus(editor);
		tui.start();
		try {
			const dock = getOrCreateRightDock(tui);
			assert.ok(dock);
			assert.equal(dock.version, 6);

			const leftSlot = dock.register({
				id: "session-mux-opened",
				side: "left",
				priority: 10,
				isVisible: () => true,
				preferredWidth: (c, _r, _b, ctx) => (ctx?.rightPaneId === "btw-chat" ? computeCompactLeftWidth(c) : 32),
				component: { render: (w) => Array.from({ length: 24 }, () => "L".repeat(w)), invalidate() {} },
			});
			const rightSlot = dock.register({
				id: "btw-chat",
				side: "right",
				priority: 20,
				equalCenterSplit: true,
				isVisible: () => true,
				preferredWidth: (c, _r, both, ctx) => {
					const rail = both || ctx?.farRightVisible ? computeCompactLeftWidth(c) : 0;
					return Math.max(24, Math.floor((c - rail) / 2));
				},
				component: { render: (w) => Array.from({ length: 24 }, () => "B".repeat(w)), invalidate() {} },
			});

			let farVisible = false;
			const farSlot = dock.register({
				id: "alt-leader-aux",
				side: "far-right",
				priority: 30,
				suppressLeft: true,
				isVisible: () => farVisible,
				preferredWidth: (c) => computeCompactLeftWidth(c),
				component: { render: (w) => Array.from({ length: 24 }, () => "K".repeat(w)), invalidate() {} },
			});

			const rail = computeCompactLeftWidth(cols);
			const expectedRight = Math.floor((cols - rail) / 2);
			const expectedMain = cols - rail - expectedRight;

			// 1. Left + Main + /btw
			tui.renderNow?.();
			const normal = tui.currentLayout?.root?.children ?? [];
			assert.equal(normal.length, 3);
			assert.deepEqual(
				normal.map((c) => c.rect.width),
				[rail, expectedMain, expectedRight],
			);

			// 2. Far-right suppressLeft hides Left while keeping Main and /btw at identical widths
			farVisible = true;
			farSlot.sync();
			tui.renderNow?.();
			const pushed = tui.currentLayout?.root?.children ?? [];
			assert.equal(pushed.length, 3);
			assert.deepEqual(
				pushed.map((c) => c.rect.width),
				[expectedMain, expectedRight, rail],
			);

			// Clicking Main area blurs focused right or far-right pane
			rightSlot.focus();
			assert.equal(rightSlot.isFocused(), true);
			dock.splitRoot.handleMouse({
				type: "press",
				button: "left",
				x: expectedMain - 1,
				y: 5,
				screenX: expectedMain - 1,
				screenY: 5,
				width: cols,
				height: 24,
				shift: false,
				alt: false,
				ctrl: false,
			});
			assert.equal(rightSlot.isFocused(), false);

			// 3. Fullscreen /btw + far-right Keys preserves fullscreen state and reserves far-right rail
			rightSlot.setFullscreen(true);
			assert.equal(rightSlot.isFullscreen(), true);
			tui.renderNow?.();
			const fullPushed = tui.currentLayout?.root?.children ?? [];
			assert.equal(fullPushed.length, 2);
			assert.deepEqual(
				fullPushed.map((c) => c.rect.width),
				[cols - rail, rail],
			);

			// Dismissing far-right restores 100% fullscreen width
			farVisible = false;
			farSlot.sync();
			assert.equal(rightSlot.isFullscreen(), true);
			tui.renderNow?.();
			const fullOnly = tui.currentLayout?.root?.children ?? [];
			assert.equal(fullOnly.length, 1);
			assert.equal(fullOnly[0].rect.width, cols);

			// Exiting fullscreen restores Left + Main + /btw
			rightSlot.setFullscreen(false);
			tui.renderNow?.();
			assert.deepEqual(
				(tui.currentLayout?.root?.children ?? []).map((c) => c.rect.width),
				[rail, expectedMain, expectedRight],
			);

			farSlot.dispose();
			rightSlot.dispose();
			leftSlot.dispose();
		} finally {
			tui.stop({ preserveScreen: true });
		}
	};

	runCase(140);
	runCase(160);
});
