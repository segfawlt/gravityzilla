import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { Theme } from "@earendil-works/pi-coding-agent";
import { visibleWidth } from "@earendil-works/pi-tui";
import {
	cleanModelName,
	cycleModel,
	DEFAULT_VISIBILITY_CONFIG,
	filterModels,
	getSupportedEfforts,
	getVisibleModels,
	groupModelsByProvider,
	persistLastEffort,
	persistLastModel,
	readSavedDefaultModel,
	readVisibilityConfig,
	resolveProviderMetaMap,
	setModelsVisibility,
	setProvidersVisibility,
	shouldPersistModel,
	snapEffort,
	sortModelsForDisplay,
	stepEffort,
	toggleModelVisibility,
	toggleProviderVisibility,
	writeVisibilityConfig,
} from "../helpers.ts";
import modelEffortExtension from "../index.ts";
import { ModelEffortPicker } from "../picker.ts";

const ESC = "\x1b";
const ANSI_SGR_RE = new RegExp(`${ESC}\\[[0-9;]*m`, "g");
const DARK_MODAL_BG = `${ESC}[48;2;29;25;17m`;
const DARK_SELECTED_BG = `${ESC}[48;2;36;31;23m`;
const BG_TRUECOLOR_RE = new RegExp(`${ESC}\\[48;2;`);

function stripAnsi(s) {
	return s.replace(ANSI_SGR_RE, "");
}

const neonModel = {
	provider: "antigravity",
	id: "gemini-4-neon",
	name: "Gemini 4 Neon",
	reasoning: true,
	thinkingLevelMap: {
		off: null,
		minimal: null,
		low: "low",
		medium: "medium",
		high: "high",
		xhigh: "xhigh",
		max: null,
	},
};

const carbonModel = {
	provider: "antigravity",
	id: "gemini-4-carbon",
	name: "Gemini 4 Carbon",
	reasoning: true,
	// Deliberately out-of-order keys like catalog.json
	thinkingLevelMap: {
		medium: "medium",
		high: "high",
		low: "low",
		off: null,
	},
};

const defaultModel = {
	provider: "antigravity",
	id: "default",
	name: "Antigravity (agent's current model)",
	reasoning: false,
};

test("getSupportedEfforts returns canonical order and respects reasoning=false", () => {
	assert.deepEqual(getSupportedEfforts(neonModel), ["low", "medium", "high", "xhigh"]);
	assert.deepEqual(getSupportedEfforts(carbonModel), ["low", "medium", "high"]);
	assert.deepEqual(getSupportedEfforts(defaultModel), []);
});

test("stepEffort steps up/down, clamps at boundaries, and snaps unsupported current level", () => {
	const supported = ["low", "medium", "high", "xhigh"];
	assert.deepEqual(stepEffort("low", supported, 1), { ok: true, level: "medium", changed: true });
	assert.deepEqual(stepEffort("xhigh", supported, 1), { ok: true, level: "xhigh", changed: false });
	assert.deepEqual(stepEffort("low", supported, -1), { ok: true, level: "low", changed: false });
	assert.deepEqual(stepEffort("max", supported, -1), { ok: true, level: "high", changed: true });
	assert.deepEqual(stepEffort("medium", [], 1), { ok: false, reason: "unsupported" });
	assert.equal(snapEffort("xhigh", ["low", "medium", "high"]), "high");
});

test("cycleModel wraps around and preserves or snaps effort", () => {
	const models = [defaultModel, neonModel, carbonModel];
	const next1 = cycleModel(models, neonModel, 1, "xhigh");
	assert.equal(next1?.model.id, "gemini-4-carbon");
	assert.equal(next1?.effort, "high");

	const next2 = cycleModel(models, carbonModel, 1, "high");
	assert.equal(next2?.model.id, "default");
	assert.equal(next2?.effort, undefined);

	const next3 = cycleModel(models, defaultModel, -1, "medium");
	assert.equal(next3?.model.id, "gemini-4-carbon");
	assert.equal(next3?.effort, "medium");
});

test("filterModels matches multi-token queries across provider, id, and name", () => {
	const models = [defaultModel, neonModel, carbonModel];
	assert.deepEqual(
		filterModels(models, "neon").map((m) => m.id),
		["gemini-4-neon"],
	);
	assert.deepEqual(
		filterModels(models, "antigravity carbon").map((m) => m.id),
		["gemini-4-carbon"],
	);
	assert.equal(filterModels(models, "nonexistent").length, 0);
});

test("getVisibleModels uses portable empty default and honors explicit visibility overrides", () => {
	assert.deepEqual(DEFAULT_VISIBILITY_CONFIG, {
		hiddenProviders: [],
		hiddenModels: [],
		shownModels: [],
	});

	const catalog = [
		defaultModel,
		neonModel,
		carbonModel,
		{
			provider: "openrouter",
			id: "anthropic/claude-opus-4.6",
			name: "~anthropic/claude-opus-latest",
			reasoning: true,
		},
		{ provider: "antigravity", id: "claude-sonnet-5-5", name: "Claude Sonnet 5.5", reasoning: true },
		{ provider: "antigravity", id: "gemini-pro-orchestrator", name: "Orchestrator (Carbon)", reasoning: false },
		{ provider: "antigravity", id: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen", reasoning: true },
		{ provider: "antigravity", id: "gemini-pro-orchestrator-neon", name: "Orchestrator (Neon)", reasoning: false },
		{ provider: "antigravity", id: "gemini-pro-orchestrator-argon", name: "Orchestrator (Argon)", reasoning: false },
		{ provider: "antigravity", id: "claude-opus-5-5", name: "Claude Opus 5.5", reasoning: true },
	];

	// Portable default: does NOT surprise-hide openrouter, default, gemini-4-neon, or gemini-4-carbon
	const portableVisible = getVisibleModels(catalog);
	assert.deepEqual(
		portableVisible.map((m) => cleanModelName(m)),
		[
			"Gemini 4 Hydrogen",
			"Orchestrator (Neon)",
			"Orchestrator (Carbon)",
			"Orchestrator (Argon)",
			"Claude Opus 5.5",
			"Claude Sonnet 5.5",
			"Auto",
			"Gemini 4 Neon",
			"Gemini 4 Carbon",
			"claude-opus-latest",
		],
	);

	// Explicit config can hide providers/models while preserving preferred Antigravity ordering
	const customConfig = {
		hiddenProviders: ["openrouter"],
		hiddenModels: ["antigravity/default", "antigravity/gemini-4-carbon", "antigravity/gemini-4-neon"],
		shownModels: [],
	};
	const filtered = getVisibleModels(catalog, customConfig);
	assert.deepEqual(
		filtered.map((m) => cleanModelName(m)),
		[
			"Gemini 4 Hydrogen",
			"Orchestrator (Neon)",
			"Orchestrator (Carbon)",
			"Orchestrator (Argon)",
			"Claude Opus 5.5",
			"Claude Sonnet 5.5",
		],
	);
	assert.equal(
		cleanModelName({
			provider: "openrouter",
			id: "anthropic/claude-opus-4.6",
			name: "~anthropic/claude-opus-latest",
		}),
		"claude-opus-latest",
	);
});

test("ModelEffortPicker handles filtering, navigation, per-model effort memory, and width-safe rendering", async () => {
	let applied = null;
	let cancelled = false;
	const tui = { terminal: { rows: 30, columns: 120 }, requestRender() {} };
	const picker = new ModelEffortPicker({
		models: [defaultModel, neonModel, carbonModel],
		initialModel: neonModel,
		initialEffort: "medium",
		tui,
		getTheme: () => ({ appearance: "dark" }),
		onApply: (model, effort) => {
			applied = { id: model.id, effort };
		},
		onCancel: () => {
			cancelled = true;
		},
	});

	assert.equal(picker.selectedModel?.id, "gemini-4-neon");
	assert.equal(picker.getSelectedEffort(picker.selectedModel), "medium");

	// Step effort up on Neon with vim 'l' -> high
	picker.handleInput("l");
	assert.equal(picker.getSelectedEffort(neonModel), "high");

	// Move down to Carbon with 'j', then back up to Neon with 'k' -> Neon retains high
	picker.handleInput("j");
	assert.equal(picker.selectedModel?.id, "gemini-4-carbon");
	picker.handleInput("k");
	assert.equal(picker.selectedModel?.id, "gemini-4-neon");
	assert.equal(picker.getSelectedEffort(neonModel), "high");

	// Non-search mode ignores plain letters other than vim/search keys
	picker.handleInput("z");
	assert.equal(picker.query, "");
	assert.equal(picker.searchMode, false);

	// Render width safety across narrow and wide widths
	for (const w of [52, 84]) {
		const lines = picker.render(w);
		assert.ok(lines.length >= 8);
		for (const line of lines) {
			assert.equal(visibleWidth(line), w);
			assert.ok(line.startsWith(DARK_MODAL_BG));
			assert.ok(line.endsWith("\x1b[0m"));
		}
		const selectedLine = lines.find((l) => stripAnsi(l).includes("› Gemini 4 Neon"));
		assert.ok(selectedLine?.includes(DARK_SELECTED_BG));
		const plain = lines.map(stripAnsi).join("\n");
		assert.match(plain, /Model & Reasoning Effort/);
		assert.match(plain, /antigravity \(3\)/);
		assert.match(plain, /Gemini 4 Neon/);
		assert.doesNotMatch(plain, /Effort:/);
		assert.doesNotMatch(plain, /gemini-4-neon/);
	}

	// Press '/' to enter search mode, type filter, lock with Enter, adjust with 'h', then apply
	picker.handleInput("/");
	assert.equal(picker.searchMode, true);
	picker.handleInput("c");
	picker.handleInput("a");
	picker.handleInput("r");
	assert.equal(picker.selectedModel?.id, "gemini-4-carbon");
	picker.handleInput("\r"); // lock search & return to vim nav
	assert.equal(picker.searchMode, false);
	assert.equal(picker.query, "car");
	picker.handleInput("h"); // step effort down from medium -> low
	assert.equal(picker.getSelectedEffort(carbonModel), "low");
	picker.handleInput("\r"); // apply
	assert.deepEqual(applied, { id: "gemini-4-carbon", effort: "low" });
	assert.equal(cancelled, false);
});

test("shouldPersistModel skips restore and antigravity/default while accepting real models", () => {
	assert.equal(shouldPersistModel(undefined), false);
	assert.equal(shouldPersistModel(null), false);
	assert.equal(shouldPersistModel({ provider: "antigravity", id: "default" }, "set"), false);
	assert.equal(shouldPersistModel({ provider: "antigravity", id: "gemini-4-hydrogen" }, "restore"), false);
	assert.equal(shouldPersistModel({ provider: "antigravity", id: "gemini-4-hydrogen" }, "set"), true);
	assert.equal(shouldPersistModel({ provider: "antigravity", id: "gemini-pro-orchestrator-neon" }), true);
});

test("persistLastModel, persistLastEffort, and readSavedDefaultModel preserve unrelated settings keys", async () => {
	const dir = mkdtempSync(join(tmpdir(), "model-effort-persist-"));
	try {
		const settingsPath = join(dir, "settings.json");
		writeFileSync(
			settingsPath,
			JSON.stringify({
				packages: ["npm:pi-antigravity-acp"],
				lastChangelogVersion: "1.9.0",
			}),
			"utf8",
		);

		const model = { provider: "antigravity", id: "gemini-pro-orchestrator-neon" };
		await persistLastModel(dir, dir, model);
		assert.deepEqual(readSavedDefaultModel(dir, dir), {
			provider: "antigravity",
			modelId: "gemini-pro-orchestrator-neon",
			thinkingLevel: undefined,
		});

		const reasoningModel = { provider: "antigravity", id: "gemini-4-hydrogen" };
		await persistLastModel(dir, dir, reasoningModel, "high");
		await persistLastEffort(dir, dir, reasoningModel, "medium");

		const saved = readSavedDefaultModel(dir, dir);
		assert.deepEqual(saved, {
			provider: "antigravity",
			modelId: "gemini-4-hydrogen",
			thinkingLevel: "medium",
		});

		const raw = JSON.parse(readFileSync(settingsPath, "utf8"));
		assert.deepEqual(raw.packages, ["npm:pi-antigravity-acp"]);
		assert.equal(raw.lastChangelogVersion, "1.9.0");
		assert.equal(raw.defaultProvider, "antigravity");
		assert.equal(raw.defaultModel, "gemini-4-hydrogen");
		assert.equal(raw.defaultThinkingLevel, "medium");
		assert.equal(raw.modelThinkingLevels["antigravity/gemini-4-hydrogen"], "medium");
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("readVisibilityConfig and writeVisibilityConfig handle portable defaults, legacy model-effort.json fallback, pi-agy.json writes, and corrupt JSON", () => {
	const dir = mkdtempSync(join(tmpdir(), "model-effort-vis-"));
	try {
		// Portable default: empty visibility lists (nothing hidden out of the box)
		assert.deepEqual(readVisibilityConfig(dir), {
			hiddenProviders: [],
			hiddenModels: [],
			shownModels: [],
		});

		// Legacy model-effort.json is honored non-destructively when pi-agy.json is absent
		const legacyPayload = {
			hiddenProviders: ["openrouter"],
			hiddenModels: ["antigravity/default", "antigravity/gemini-4-neon"],
			shownModels: [],
		};
		writeFileSync(join(dir, "model-effort.json"), JSON.stringify(legacyPayload), "utf8");
		assert.deepEqual(readVisibilityConfig(dir), legacyPayload);

		// Writing updates pi-agy.json (0o600) while leaving legacy model-effort.json untouched
		writeVisibilityConfig(dir, {
			hiddenProviders: ["openrouter", " openrouter "],
			hiddenModels: ["antigravity/default"],
			shownModels: ["openrouter/anthropic/claude-opus-4.6"],
		});

		assert.deepEqual(readVisibilityConfig(dir), {
			hiddenProviders: ["openrouter"],
			hiddenModels: ["antigravity/default"],
			shownModels: ["openrouter/anthropic/claude-opus-4.6"],
		});
		assert.deepEqual(JSON.parse(readFileSync(join(dir, "model-effort.json"), "utf8")), legacyPayload);
		const piAgyPath = join(dir, "pi-agy.json");
		assert.equal(statSync(piAgyPath).mode & 0o777, 0o600);

		writeFileSync(piAgyPath, "{invalid json", "utf8");
		assert.deepEqual(readVisibilityConfig(dir), legacyPayload);

		writeFileSync(join(dir, "model-effort.json"), "{invalid json", "utf8");
		assert.deepEqual(readVisibilityConfig(dir), DEFAULT_VISIBILITY_CONFIG);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("toggleModelVisibility, toggleProviderVisibility, and getVisibleModels fallback work cleanly", () => {
	const openRouterModel = {
		provider: "openrouter",
		id: "anthropic/claude-opus-4.6",
		name: "~anthropic/claude-opus-latest",
		reasoning: true,
	};
	const hydrogenModel = {
		provider: "antigravity",
		id: "gemini-4-hydrogen",
		name: "Gemini 4 Hydrogen",
		reasoning: true,
	};
	const catalog = [defaultModel, neonModel, hydrogenModel, openRouterModel];
	const baseConfig = {
		hiddenProviders: ["openrouter"],
		hiddenModels: ["antigravity/default", "antigravity/gemini-4-carbon", "antigravity/gemini-4-neon"],
		shownModels: [],
	};

	// Unhide single openrouter model via shownModels
	const withOneOpenRouter = toggleModelVisibility(baseConfig, openRouterModel);
	assert.deepEqual(withOneOpenRouter.shownModels, ["openrouter/anthropic/claude-opus-4.6"]);
	assert.deepEqual(
		getVisibleModels(catalog, withOneOpenRouter).map((m) => `${m.provider}/${m.id}`),
		["antigravity/gemini-4-hydrogen", "openrouter/anthropic/claude-opus-4.6"],
	);

	// Hide it again
	const reHidden = toggleModelVisibility(withOneOpenRouter, openRouterModel);
	assert.deepEqual(reHidden.shownModels, []);

	// Unhide antigravity/gemini-4-neon
	const withNeon = toggleModelVisibility(baseConfig, neonModel);
	assert.equal(withNeon.hiddenModels.includes("antigravity/gemini-4-neon"), false);
	assert.ok(getVisibleModels(catalog, withNeon).some((m) => m.id === "gemini-4-neon"));

	// Toggle whole openrouter provider on, then off
	const openRouterShown = toggleProviderVisibility(withOneOpenRouter, "openrouter");
	assert.equal(openRouterShown.hiddenProviders.includes("openrouter"), false);
	assert.deepEqual(openRouterShown.shownModels, []);

	const openRouterHiddenAgain = toggleProviderVisibility(openRouterShown, "openrouter");
	assert.equal(openRouterHiddenAgain.hiddenProviders.includes("openrouter"), true);

	// Fallback when every model in catalog is hidden
	const allHidden = getVisibleModels([neonModel, openRouterModel], baseConfig);
	assert.equal(allHidden.length, 2);
});

test("ModelEffortPicker config mode toggles models/providers, persists changes, and renders width-safely", () => {
	const openRouterModel = {
		provider: "openrouter",
		id: "anthropic/claude-opus-4.6",
		name: "~anthropic/claude-opus-latest",
		reasoning: true,
	};
	const hydrogenModel = {
		provider: "antigravity",
		id: "gemini-4-hydrogen",
		name: "Gemini 4 Hydrogen",
		reasoning: true,
	};
	const allModels = sortModelsForDisplay([defaultModel, neonModel, hydrogenModel, openRouterModel]);
	const persisted = [];
	const tui = { terminal: { rows: 30, columns: 120 }, requestRender() {} };
	const initialConfig = {
		hiddenProviders: ["openrouter"],
		hiddenModels: ["antigravity/default", "antigravity/gemini-4-carbon", "antigravity/gemini-4-neon"],
		shownModels: [],
	};

	const picker = new ModelEffortPicker({
		models: getVisibleModels(allModels, initialConfig),
		allModels,
		visibilityConfig: initialConfig,
		initialModel: hydrogenModel,
		initialEffort: "medium",
		tui,
		getTheme: () => ({ appearance: "dark" }),
		onVisibilityChange: (next) => {
			persisted.push(next);
		},
		onApply: () => {},
		onCancel: () => {},
	});

	assert.equal(picker.configMode, false);
	assert.equal(picker.selectedModel?.id, "gemini-4-hydrogen");

	// Enter config mode with 'c'
	picker.handleInput("c");
	assert.equal(picker.configMode, true);

	for (const w of [52, 84]) {
		const lines = picker.render(w);
		assert.ok(lines.length >= 8);
		for (const line of lines) {
			assert.equal(visibleWidth(line), w);
			assert.ok(line.startsWith(DARK_MODAL_BG));
			assert.ok(line.endsWith("\x1b[0m"));
		}
		const plain = lines.map(stripAnsi).join("\n");
		assert.match(plain, /\[Models\]\s+Providers/);
		assert.doesNotMatch(plain, /claude-opus-latest/);
		assert.match(plain, /Gemini 4 Neon/);
	}

	// Press 'H' on Models tab to reveal hidden providers temporarily
	picker.handleInput("H");
	assert.equal(picker.showHiddenProviders, true);
	assert.match(picker.render(84).map(stripAnsi).join("\n"), /claude-opus-latest/);
	picker.handleInput("H");
	assert.equal(picker.showHiddenProviders, false);

	// Filter for neon, lock search, toggle it visible with Space
	picker.handleInput("/");
	for (const ch of "neon") picker.handleInput(ch);
	picker.handleInput("\r");
	assert.equal(picker.selectedModel?.id, "gemini-4-neon");
	picker.handleInput(" ");
	assert.equal(picker.visibilityConfig.hiddenModels.includes("antigravity/gemini-4-neon"), false);
	assert.equal(persisted.length, 1);

	// Clear search with Esc, switch to Providers tab via Tab, search openrouter, toggle it on with Space
	picker.handleInput("\x1b");
	assert.equal(picker.configMode, true);
	assert.equal(picker.query, "");
	picker.handleInput("\t");
	assert.equal(picker.configTab, "providers");
	picker.handleInput("/");
	for (const ch of "openrouter") picker.handleInput(ch);
	picker.handleInput("\r");
	assert.equal(picker.selectedProvider, "openrouter");
	picker.handleInput(" ");
	assert.equal(picker.visibilityConfig.enabledProviders?.includes("openrouter"), true);
	assert.equal(persisted.length, 2);

	// Clear search then exit config mode with Enter -> both newly enabled models appear in normal mode
	picker.handleInput("\x1b");
	picker.handleInput("\r");
	assert.equal(picker.configMode, false);
	const normalPlain = picker.render(84).map(stripAnsi).join("\n");
	assert.match(normalPlain, /Model & Reasoning Effort/);
	assert.match(normalPlain, /Gemini 4 Neon/);
	assert.match(normalPlain, /claude-opus-latest/);

	// Re-enter config mode, verify h/l switch tabs without mutating effort,
	// search for a hidden model, lock search, and exit directly with Enter -> clears stale query
	picker.handleInput("c");
	assert.equal(picker.configMode, true);
	const effortBefore = picker.getSelectedEffort(hydrogenModel);
	picker.handleInput("l");
	assert.equal(picker.configTab, "providers");
	picker.handleInput("h");
	assert.equal(picker.configTab, "models");
	assert.equal(picker.getSelectedEffort(hydrogenModel), effortBefore);
	picker.handleInput("/");
	for (const ch of "default") picker.handleInput(ch);
	picker.handleInput("\r"); // lock search on hidden antigravity/default
	assert.equal(picker.selectedModel?.id, "default");
	picker.handleInput("\r"); // exit config mode without clearing search manually
	assert.equal(picker.configMode, false);
	assert.equal(picker.query, "");
	assert.equal(picker.selectedModel?.id, "gemini-4-hydrogen");

	// initialConfigMode opens directly in config mode and Esc exits back to normal mode
	const directConfigPicker = new ModelEffortPicker({
		models: getVisibleModels(allModels, initialConfig),
		allModels,
		visibilityConfig: initialConfig,
		initialConfigMode: true,
		initialModel: hydrogenModel,
		initialEffort: "medium",
		tui,
		getTheme: () => ({ appearance: "dark" }),
		onApply: () => {},
		onCancel: () => {},
	});
	assert.equal(directConfigPicker.configMode, true);
	directConfigPicker.handleInput("\x1b");
	assert.equal(directConfigPicker.configMode, false);
});

test("ModelEffortPicker follows live Pi Theme and handles narrow inverse chip truncation", () => {
	const makeTheme = (accentHex, borderMutedHex, appearance, bgs = {}) =>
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
				selectedBg: "#241f17",
				searchMatchBg: "#3d2f18",
				userMessageBg: "#1d1911",
				customMessageBg: "#1d1911",
				toolPendingBg: "#17130c",
				toolSuccessBg: "#1d1911",
				toolErrorBg: "#40221d",
				...bgs,
			},
			"truecolor",
			{ name: `me-${appearance}`, appearance },
		);

	let activeTheme = makeTheme("#fdce6d", "#58534a", "dark");
	const picker = new ModelEffortPicker({
		models: [defaultModel, neonModel, carbonModel],
		initialModel: neonModel,
		initialEffort: "medium",
		tui: { terminal: { rows: 30, columns: 120 }, requestRender() {} },
		getTheme: () => activeTheme,
		onApply: () => {},
		onCancel: () => {},
	});

	const darkLines = picker.render(76);
	for (const line of darkLines) assert.ok(line.startsWith(DARK_MODAL_BG));
	assert.match(stripAnsi(darkLines[0]), /^╭─+╮$/);
	assert.match(stripAnsi(darkLines[1]), /^│ .* │$/);
	assert.match(stripAnsi(darkLines.at(-1)), /^╰─+╯$/);
	const darkSelected = darkLines.find((l) => stripAnsi(l).includes("› Gemini 4 Neon"));
	assert.ok(darkSelected?.includes(DARK_SELECTED_BG));
	assert.match(darkLines.join("\n"), new RegExp(`${ESC}\\[38;2;253;206;109m`));

	activeTheme = makeTheme("#6d5000", "#a49d93", "light", {
		selectedBg: "#ebe1d4",
		userMessageBg: "#efe6da",
		toolPendingBg: "#f3ebe0",
	});
	const lightLines = picker.render(76);
	for (const line of lightLines) assert.ok(line.startsWith(`${ESC}[48;2;239;230;218m`));
	assert.match(stripAnsi(lightLines[0]), /^╭─+╮$/);
	assert.match(lightLines.join("\n"), new RegExp(`${ESC}\\[38;2;109;80;0m`));

	// Truncating inside an active inverse effort chip at narrow width never bleeds \x1b[7m onto right edge
	const narrowLines = picker.render(30);
	for (const line of narrowLines) assert.equal(visibleWidth(line), 30);
	const rowWithChip = narrowLines.find((l) => l.includes("\x1b[7m"));
	if (rowWithChip) {
		const lastInvOn = rowWithChip.lastIndexOf("\x1b[7m");
		const lastInvOff = Math.max(rowWithChip.lastIndexOf("\x1b[27m"), rowWithChip.lastIndexOf(";27"));
		assert.ok(lastInvOff > lastInvOn, "expected inverse SGR to close before right edge");
	}

	// Narrow fallback (no modal bg, active selectedBg) must reset selectedBg before trailing padding and right │
	activeTheme = makeTheme("#fdce6d", "#58534a", "dark", {
		selectedBg: "#241f17",
		searchMatchBg: "",
		userMessageBg: "",
		customMessageBg: "",
		toolPendingBg: "",
		toolSuccessBg: "",
		toolErrorBg: "",
	});
	const narrowFallback = picker.render(30);
	const narrowSel = narrowFallback.find((l) => l.includes(DARK_SELECTED_BG));
	assert.ok(narrowSel);
	assert.ok(
		narrowSel.lastIndexOf("\x1b[49m") > narrowSel.indexOf(DARK_SELECTED_BG) &&
			narrowSel.lastIndexOf("\x1b[49m") < narrowSel.lastIndexOf("│"),
		"expected \\x1b[49m to reset selectedBg before right hairline border",
	);

	// Empty-bg theme falls back cleanly to rounded box borders with zero truecolor bg
	activeTheme = makeTheme("#fdce6d", "#58534a", "dark", {
		selectedBg: "",
		searchMatchBg: "",
		userMessageBg: "",
		customMessageBg: "",
		toolPendingBg: "",
		toolSuccessBg: "",
		toolErrorBg: "",
	});
	const fallbackLines = picker.render(76);
	for (const line of fallbackLines) assert.doesNotMatch(line, BG_TRUECOLOR_RE);
	assert.match(fallbackLines[0], new RegExp(`${ESC}\\[38;2;88;83;74m╭`));
});

test("modelEffortExtension honors configurable keymaps from pi-agy.json hermetically", () => {
	const dir = mkdtempSync(join(tmpdir(), "model-effort-ext-"));
	const prevAgentDir = process.env.PI_CODING_AGENT_DIR;
	try {
		process.env.PI_CODING_AGENT_DIR = dir;
		writeFileSync(
			join(dir, "pi-agy.json"),
			JSON.stringify({
				keymaps: {
					modelPicker: "alt+m",
					nextModel: "alt+.",
					prevModel: "alt+,",
					cycleEffort: "alt+r",
				},
			}),
			"utf8",
		);
		const shortcuts = new Map();
		const commands = new Map();
		const pi = {
			events: { emit() {}, on: () => () => {} },
			on() {},
			getThinkingLevel: () => "medium",
			setThinkingLevel() {},
			setModel: async () => true,
			registerShortcut: (key, def) => shortcuts.set(key, def),
			registerCommand: (name, def) => commands.set(name, def),
		};
		modelEffortExtension(pi);
		assert.equal(shortcuts.has("alt+m"), true);
		assert.equal(shortcuts.has("alt+."), true);
		assert.equal(shortcuts.has("alt+,"), true);
		assert.equal(shortcuts.has("alt+r"), true);
		assert.equal(shortcuts.has("alt+p"), false);
		assert.equal(commands.has("models"), true);
		assert.equal(commands.has("effort"), true);
	} finally {
		if (prevAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = prevAgentDir;
		rmSync(dir, { recursive: true, force: true });
	}
});

test("resolveProviderMetaMap classifies extension, models.json, auth, env, runtime, and built-in sources", () => {
	const registry = {
		getRegisteredProviderIds: () => ["antigravity", "gemini-web"],
		getProviderDisplayName: (id) => (id === "antigravity" ? "Antigravity (ACP)" : id),
		getProviderAuthStatus: (id) => {
			if (id === "openrouter") return { configured: true, source: "models_json_key" };
			if (id === "anthropic") return { configured: true, source: "stored" };
			if (id === "openai") return { configured: true, source: "environment", label: "OPENAI_API_KEY" };
			if (id === "custom") return { configured: true, source: "runtime" };
			return { configured: false };
		},
	};
	const meta = resolveProviderMetaMap(registry, [
		"antigravity",
		"gemini-web",
		"openrouter",
		"anthropic",
		"openai",
		"custom",
		"xai",
	]);
	assert.equal(meta.get("antigravity")?.source, "extension");
	assert.equal(meta.get("antigravity")?.displayName, "Antigravity (ACP)");
	assert.equal(meta.get("gemini-web")?.source, "extension");
	assert.equal(meta.get("openrouter")?.source, "models.json");
	assert.equal(meta.get("anthropic")?.source, "auth");
	assert.equal(meta.get("openai")?.source, "env");
	assert.equal(meta.get("openai")?.sourceDetail, "OPENAI_API_KEY");
	assert.equal(meta.get("custom")?.source, "runtime");
	assert.equal(meta.get("xai")?.source, "built-in");
});

test("strict provider allowlist (enabledProviders) auto-hides new providers and supports batch setModels/setProviders", () => {
	const mAgy = { provider: "antigravity", id: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen", reasoning: true };
	const mWeb = { provider: "gemini-web", id: "neon:tasks", name: "Gemini Web Neon", reasoning: false };
	const mOpenAI = { provider: "openai", id: "gpt-5", name: "GPT-5", reasoning: true };

	const initial = { hiddenProviders: [], hiddenModels: [], shownModels: [] };
	// Toggling gemini-web off materializes strict allowlist with antigravity only
	const allowlisted = setProvidersVisibility(initial, ["gemini-web"], false, ["antigravity", "gemini-web"]);
	assert.deepEqual(allowlisted.enabledProviders, ["antigravity"]);

	// Newly discovered provider 'openai' is auto-hidden until manually enabled
	const visibleAfterNew = getVisibleModels([mAgy, mWeb, mOpenAI], allowlisted);
	assert.deepEqual(
		visibleAfterNew.map((m) => `${m.provider}/${m.id}`),
		["antigravity/gemini-4-hydrogen"],
	);

	// Enabling openai adds it while keeping gemini-web hidden
	const withOpenAI = setProvidersVisibility(allowlisted, ["openai"], true, ["antigravity", "gemini-web", "openai"]);
	assert.deepEqual(withOpenAI.enabledProviders, ["antigravity", "openai"]);
	assert.deepEqual(
		getVisibleModels([mAgy, mWeb, mOpenAI], withOpenAI).map((m) => `${m.provider}/${m.id}`),
		["antigravity/gemini-4-hydrogen", "openai/gpt-5"],
	);

	// Batch setModelsVisibility hides and shows without losing enabledProviders
	const hidBoth = setModelsVisibility(withOpenAI, [mAgy, mOpenAI], false);
	assert.deepEqual(hidBoth.enabledProviders, ["antigravity", "openai"]);
	assert.deepEqual(hidBoth.hiddenModels, ["antigravity/gemini-4-hydrogen", "openai/gpt-5"]);
	const showedBoth = setModelsVisibility(hidBoth, [mAgy, mOpenAI], true);
	assert.deepEqual(showedBoth.hiddenModels, []);

	// groupModelsByProvider places antigravity first, then extension -> models.json -> env -> built-in
	const meta = resolveProviderMetaMap(
		{
			getRegisteredProviderIds: () => ["antigravity", "gemini-web"],
			getProviderAuthStatus: (id) =>
				id === "openai"
					? { configured: true, source: "environment" }
					: { configured: true, source: "models_json_key" },
		},
		["openai", "openrouter", "gemini-web", "antigravity"],
	);
	const grouped = groupModelsByProvider(
		[mOpenAI, { provider: "openrouter", id: "r1", name: "R1", reasoning: true }, mWeb, mAgy],
		meta,
	);
	assert.deepEqual(
		grouped.map((g) => g.provider),
		["antigravity", "gemini-web", "openrouter", "openai"],
	);
});

test("ModelEffortPicker supports provider headers, Providers tab search, Vim v visual selection, Ctrl+a, g/G, PageUp/Down, and Ctrl+u", () => {
	const mAgy1 = { provider: "antigravity", id: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen", reasoning: true };
	const mAgy2 = { provider: "antigravity", id: "gemini-4-neon", name: "Gemini 4 Neon", reasoning: true };
	const mWeb1 = { provider: "gemini-web", id: "neon:tasks", name: "Web Neon", reasoning: false };
	const mEnv1 = { provider: "openai", id: "gpt-5", name: "GPT-5", reasoning: true };
	const mOr1 = { provider: "openrouter", id: "r1", name: "Router One", reasoning: true };

	const allModels = sortModelsForDisplay([mOr1, mEnv1, mWeb1, mAgy1, mAgy2]);
	const meta = resolveProviderMetaMap(
		{
			getRegisteredProviderIds: () => ["antigravity", "gemini-web"],
			getProviderAuthStatus: (id) =>
				id === "openai"
					? { configured: true, source: "environment", label: "OPENAI_API_KEY" }
					: id === "openrouter"
						? { configured: true, source: "models_json_key" }
						: { configured: false },
		},
		["antigravity", "gemini-web", "openai", "openrouter"],
	);

	const persisted = [];
	const picker = new ModelEffortPicker({
		models: allModels,
		allModels,
		providerMeta: meta,
		initialModel: mAgy1,
		initialEffort: "medium",
		tui: { terminal: { rows: 30, columns: 100 }, requestRender() {} },
		getTheme: () => ({ appearance: "dark" }),
		onVisibilityChange: (next) => {
			persisted.push(next);
		},
		onApply: () => {},
		onCancel: () => {},
	});

	// Normal mode renders grouped provider headers without per-row provider suffixes
	const normalPlain = picker.render(84).map(stripAnsi).join("\n");
	assert.match(normalPlain, /antigravity \(2\)/);
	assert.match(normalPlain, /gemini-web \(1\)/);
	assert.match(normalPlain, /openrouter \(1\)/);
	assert.match(normalPlain, /openai \(1\)/);
	assert.doesNotMatch(normalPlain, / · gemini-web/);

	// g / G and PageUp / PageDown move across grouped models
	picker.handleInput("G");
	assert.equal(picker.selectedModel?.provider, "openai");
	picker.handleInput("g");
	assert.equal(picker.selectedModel?.id, "gemini-4-hydrogen");
	picker.handleInput("\x1b[6~"); // PageDown
	assert.equal(picker.selectedModel?.provider, "openai");
	picker.handleInput("\x1b[5~"); // PageUp
	assert.equal(picker.selectedModel?.id, "gemini-4-hydrogen");

	// Ctrl+u clears query in search mode
	picker.handleInput("/");
	for (const ch of "gpt") picker.handleInput(ch);
	assert.equal(picker.query, "gpt");
	picker.handleInput("\x15"); // Ctrl+u
	assert.equal(picker.query, "");
	picker.handleInput("\x1b");

	// Enter config mode -> return to top -> Models tab -> visual 'v' range across provider boundary
	picker.handleInput("c");
	assert.equal(picker.configMode, true);
	assert.equal(picker.configTab, "models");
	picker.handleInput("g");
	assert.equal(picker.selectedModel?.id, "gemini-4-hydrogen");
	picker.handleInput("v");
	assert.equal(picker.visualActive, true);
	// Move down 2 rows (selecting 3 models across antigravity and gemini-web: mAgy1, mAgy2, mWeb1)
	picker.handleInput("j");
	picker.handleInput("j");
	const visLines = picker.render(84);
	for (const line of visLines) {
		assert.equal(visibleWidth(line), 84);
		assert.ok(line.startsWith(DARK_MODAL_BG));
		assert.ok(line.endsWith("\x1b[0m"));
	}
	assert.match(visLines.map(stripAnsi).join("\n"), /-- VISUAL \(3\) --/);

	// j at bottom clamps instead of wrapping while in visual mode
	picker.handleInput("G");
	picker.handleInput("j");
	assert.equal(picker.selectedModel?.provider, "openai");
	// k at top clamps instead of wrapping while in visual mode
	picker.handleInput("g");
	picker.handleInput("k");
	assert.equal(picker.selectedModel?.id, "gemini-4-hydrogen");
	picker.handleInput("j");
	// Esc exits visual mode without leaving config mode
	picker.handleInput("\x1b");
	assert.equal(picker.visualActive, false);
	assert.equal(picker.configMode, true);

	// Mixed shown/hidden range: hide mAgy1, check header shownCount updates immediately, then visually toggle range
	picker.handleInput("g");
	picker.handleInput(" ");
	assert.deepEqual(picker.visibilityConfig.hiddenModels, ["antigravity/gemini-4-hydrogen"]);
	assert.match(picker.render(84).map(stripAnsi).join("\n"), /antigravity \(1\/2\)/);
	picker.handleInput("v");
	picker.handleInput("j");
	picker.handleInput(" ");
	assert.deepEqual(picker.visibilityConfig.hiddenModels, [
		"antigravity/gemini-4-hydrogen",
		"antigravity/gemini-4-neon",
	]);
	assert.match(picker.render(84).map(stripAnsi).join("\n"), /antigravity \(0\/2\)/);
	picker.handleInput("v");
	picker.handleInput("k");
	picker.handleInput(" ");
	assert.deepEqual(picker.visibilityConfig.hiddenModels, []);

	// Select all with Ctrl+a -> uniform hide all 5 models, then Space again shows all 5
	picker.handleInput("\x01"); // Ctrl+a
	assert.equal(picker.visualActive, true);
	picker.handleInput(" ");
	assert.equal(picker.visualActive, false);
	assert.equal(picker.visibilityConfig.hiddenModels.length, 5);
	picker.handleInput("\x01");
	picker.handleInput(" ");
	assert.equal(picker.visibilityConfig.hiddenModels.length, 0);

	// Switch to Providers tab -> inspect source badges, search by source, visual toggle providers
	picker.handleInput("\t");
	assert.equal(picker.configTab, "providers");
	const provLines52 = picker.render(52);
	for (const line of provLines52) assert.equal(visibleWidth(line), 52);
	const provPlain = picker.render(84).map(stripAnsi).join("\n");
	assert.match(provPlain, /\[ext\]/);
	assert.match(provPlain, /\[models\.json\]/);
	assert.match(provPlain, /\[env\]/);

	// Search by source 'env' in Providers tab
	picker.handleInput("/");
	for (const ch of "env") picker.handleInput(ch);
	assert.equal(picker.selectedProvider, "openai");
	picker.handleInput("\r");
	// Toggle openai off -> materializes strict allowlist without openai
	picker.handleInput(" ");
	assert.deepEqual(picker.visibilityConfig.enabledProviders, ["antigravity", "gemini-web", "openrouter"]);

	// Clear filter -> disable remaining providers with visual range -> verify Models tab empty state
	picker.handleInput("\x1b");
	picker.handleInput("g");
	picker.handleInput("v");
	picker.handleInput("j");
	picker.handleInput("j");
	picker.handleInput(" ");
	assert.deepEqual(picker.visibilityConfig.enabledProviders, []);
	picker.handleInput("\t");
	const emptyModelsPlain = picker.render(84).map(stripAnsi).join("\n");
	assert.match(emptyModelsPlain, /All providers disabled — press Tab for Providers or H to show all\./);
});
