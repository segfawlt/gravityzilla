import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { getMarkdownTheme, initTheme, Theme } from "@earendil-works/pi-coding-agent";
import {
	buildPiThemeDocument,
	defaultDmsPaths,
	defaultGhosttyPath,
	parseDmsColorsJson,
	parseGhosttyTheme,
	syncDmsThemeFile,
} from "../generator.ts";
import dmsThemeExtension from "../index.ts";

const ESC = "\x1b";
const HEADING_ANSI_RE = new RegExp(`^${ESC}\\[38;(?:2;253;206;109|5;221)m`);

const BG_KEYS = new Set([
	"selectedBg",
	"searchMatchBg",
	"userMessageBg",
	"customMessageBg",
	"toolPendingBg",
	"toolSuccessBg",
	"toolErrorBg",
]);

function themeFromDoc(doc) {
	const fg = {};
	const bg = {};
	for (const [k, v] of Object.entries(doc.colors)) {
		if (BG_KEYS.has(k)) bg[k] = v;
		else fg[k] = v;
	}
	return new Theme(fg, bg, "truecolor", {
		name: doc.name,
		appearance: doc.appearance,
	});
}

function makeDmsDarkAndLightFixture() {
	return JSON.stringify({
		mode: "dark",
		dank16: {
			color0: { dark: "#110e08", light: "#fef5ea" },
			color1: { dark: "#ff6c5f", light: "#790a00" },
			color2: { dark: "#82fd6d", light: "#0d5f00" },
			color3: { dark: "#ffe45f", light: "#826b00" },
			color4: { dark: "#f0ba4c", light: "#725400" },
			color5: { dark: "#c49a3f", light: "#88681c" },
			color6: { dark: "#fdce6d", light: "#6d5000" },
			color7: { dark: "#fff9ed", light: "#232220" },
		},
		colors: {
			dark: {
				surface: "#110e08",
				surface_container_low: "#17130c",
				surface_container: "#1d1911",
				surface_container_high: "#241f17",
				surface_container_highest: "#2a251c",
				on_surface: "#fff7ee",
				on_surface_variant: "#b5ada3",
				outline: "#827b72",
				outline_variant: "#58534a",
				primary: "#fdce6d",
				secondary: "#fedb98",
				tertiary: "#ffb786",
				error: "#ff7351",
			},
			light: {
				surface: "#fef5ea",
				surface_container_low: "#f9efe3",
				surface_container: "#f1e7da",
				surface_container_high: "#ebe1d4",
				surface_container_highest: "#e6dbcd",
				on_surface: "#2f2b24",
				on_surface_variant: "#59544c",
				outline: "#766f66",
				outline_variant: "#a49d93",
				primary: "#6d5000",
				secondary: "#69511c",
				tertiary: "#7f461b",
				error: "#a42200",
			},
		},
	});
}

function makeDmsDarkJson(primary) {
	return JSON.stringify({
		mode: "dark",
		dank16: {
			color0: { dark: "#0c0e12" },
			color1: { dark: "#ff729a" },
			color2: { dark: "#7ffe91" },
			color3: { dark: "#fff872" },
			color4: { dark: "#7fa9f1" },
			color5: { dark: "#7ca2de" },
			color6: { dark: primary },
			color7: { dark: "#eff5ff" },
		},
		colors: {
			dark: {
				surface: "#0c0e12",
				surface_container_low: "#111317",
				surface_container: "#171a1e",
				surface_container_high: "#1d2025",
				surface_container_highest: "#23262b",
				on_surface: "#f8f7fd",
				on_surface_variant: "#adadb3",
				outline: "#7b7c81",
				outline_variant: "#525358",
				primary,
				secondary: "#bfd5ff",
				tertiary: "#d9c6ff",
				error: "#ff716c",
			},
		},
	});
}

function withIsolatedEnv(fn) {
	const root = mkdtempSync(join(tmpdir(), "dms-theme-hermetic-"));
	const home = join(root, "home");
	const agentDir = join(root, "agent");
	const xdgCache = join(home, ".cache");
	const xdgState = join(home, ".local", "state");
	const xdgConfig = join(home, ".config");
	mkdirSync(home, { recursive: true });
	mkdirSync(agentDir, { recursive: true });

	const saved = {
		HOME: process.env.HOME,
		USERPROFILE: process.env.USERPROFILE,
		PI_CODING_AGENT_DIR: process.env.PI_CODING_AGENT_DIR,
		XDG_CACHE_HOME: process.env.XDG_CACHE_HOME,
		XDG_STATE_HOME: process.env.XDG_STATE_HOME,
		XDG_CONFIG_HOME: process.env.XDG_CONFIG_HOME,
	};

	process.env.HOME = home;
	process.env.USERPROFILE = home;
	process.env.PI_CODING_AGENT_DIR = agentDir;
	process.env.XDG_CACHE_HOME = xdgCache;
	process.env.XDG_STATE_HOME = xdgState;
	process.env.XDG_CONFIG_HOME = xdgConfig;

	return Promise.resolve()
		.then(() => fn({ root, home, agentDir, xdgCache, xdgState, xdgConfig }))
		.finally(() => {
			for (const [k, v] of Object.entries(saved)) {
				if (v === undefined) delete process.env[k];
				else process.env[k] = v;
			}
			rmSync(root, { recursive: true, force: true });
		});
}

test("parseDmsColorsJson parses dark and light modes from fixture dms-colors.json", () => {
	const raw = makeDmsDarkAndLightFixture();

	const dark = parseDmsColorsJson(raw, "dark");
	assert.ok(dark);
	assert.equal(dark.mode, "dark");
	assert.match(dark.primary, /^#[0-9a-f]{6}$/);
	assert.match(dark.outline_variant, /^#[0-9a-f]{6}$/);
	assert.match(dark.color1, /^#[0-9a-f]{6}$/);

	const light = parseDmsColorsJson(raw, "light");
	assert.ok(light);
	assert.equal(light.mode, "light");
	assert.notEqual(light.surface, dark.surface);
	assert.notEqual(light.primary, dark.primary);
});

test("parseGhosttyTheme derives surface ramp from fixture Ghostty dankcolors", () => {
	const sample = `
# sample ghostty palette
background = #110e08
foreground = #fff7ee
palette = 0=#110e08
palette = 1=#ff6c5f
palette = 2=#82fd6d
palette = 3=#ffe45f
palette = 4=#f0ba4c
palette = 5=#c49a3f
palette = 6=#fdce6d
palette = 7=#fff9ed
`;
	const parsed = parseGhosttyTheme(sample);
	assert.ok(parsed);
	assert.equal(parsed.mode, "dark");
	assert.equal(parsed.surface, "#110e08");
	assert.equal(parsed.primary, "#fdce6d");
	assert.equal(parsed.color1, "#ff6c5f");
	assert.equal(parsed.color2, "#82fd6d");
	assert.match(parsed.surface_container_high, /^#[0-9a-f]{6}$/);
	assert.notEqual(parsed.surface_container_high, parsed.surface);
});

test("buildPiThemeDocument emits all 56 Pi tokens and constructs a live Pi Theme hermetically", async () => {
	await withIsolatedEnv(({ agentDir }) => {
		const palette = parseDmsColorsJson(makeDmsDarkAndLightFixture(), "dark");
		assert.ok(palette);
		const doc = buildPiThemeDocument(palette);
		assert.equal(doc.name, "dms-matugen");
		assert.equal(doc.appearance, "dark");
		assert.equal(Object.keys(doc.colors).length, 56);
		assert.equal(doc.colors.text, "");

		const live = themeFromDoc(doc);
		assert.equal(live.appearance, "dark");
		assert.equal(live.getFgAnsi("accent"), "\x1b[38;2;253;206;109m");
		assert.equal(live.getFgAnsi("borderMuted"), "\x1b[38;2;88;83;74m");
		assert.equal(live.getBgAnsi("selectedBg"), "\x1b[48;2;36;31;23m");

		const themesDir = join(agentDir, "themes");
		mkdirSync(themesDir, { recursive: true });
		writeFileSync(join(themesDir, "dms-matugen.json"), JSON.stringify(doc), "utf8");

		initTheme("dms-matugen");
		const md = getMarkdownTheme();
		assert.match(md.heading("Hi"), HEADING_ANSI_RE);
	});
});

test("syncDmsThemeFile writes atomically with 0o700/0o600 perms and skips redundant or missing writes", () => {
	const dir = mkdtempSync(join(tmpdir(), "dms-theme-sync-"));
	try {
		const ghosttyFile = join(dir, "dankcolors");
		const dmsMissing = join(dir, "missing-dms.json");
		const outDir = join(dir, "themes");
		const outFile = join(outDir, "dms-matugen.json");

		// When neither DMS nor Ghostty palette exists, nothing is written
		const noSource = syncDmsThemeFile({
			dmsPaths: [dmsMissing],
			ghosttyPath: join(dir, "missing-ghostty"),
			outputPath: outFile,
		});
		assert.equal(noSource.written, false);
		assert.equal(noSource.source, null);
		assert.equal(existsSync(outFile), false);

		writeFileSync(
			ghosttyFile,
			[
				"background = #110e08",
				"foreground = #fff7ee",
				"palette = 0=#110e08",
				"palette = 1=#ff6c5f",
				"palette = 2=#82fd6d",
				"palette = 3=#ffe45f",
				"palette = 4=#f0ba4c",
				"palette = 5=#c49a3f",
				"palette = 6=#fdce6d",
				"palette = 7=#fff9ed",
			].join("\n"),
		);

		const first = syncDmsThemeFile({
			dmsPaths: [dmsMissing],
			ghosttyPath: ghosttyFile,
			outputPath: outFile,
		});
		assert.equal(first.written, true);
		assert.equal(first.source, ghosttyFile);
		assert.equal(first.mode, "dark");
		assert.equal(existsSync(outFile), true);
		assert.equal(statSync(outDir).mode & 0o777, 0o700);
		assert.equal(statSync(outFile).mode & 0o777, 0o600);

		const second = syncDmsThemeFile({
			dmsPaths: [dmsMissing],
			ghosttyPath: ghosttyFile,
			outputPath: outFile,
		});
		assert.equal(second.written, false);
		assert.equal(second.source, ghosttyFile);

		// Switching source to DMS light json rewrites atomically
		const dmsLight = join(dir, "dms-colors.json");
		writeFileSync(dmsLight, JSON.stringify({ ...JSON.parse(makeDmsDarkAndLightFixture()), mode: "light" }));

		const third = syncDmsThemeFile({
			dmsPaths: [dmsLight],
			ghosttyPath: ghosttyFile,
			outputPath: outFile,
		});
		assert.equal(third.written, true);
		assert.equal(third.source, dmsLight);
		assert.equal(third.mode, "light");
		const parsedOut = JSON.parse(readFileSync(outFile, "utf8"));
		assert.equal(parsedOut.appearance, "light");
		assert.equal(parsedOut.colors.accent, "#6d5000");
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("defaultDmsPaths respects XDG env hermetically and syncDmsThemeFile picks newest valid dms-colors.json", async () => {
	await withIsolatedEnv(({ xdgCache, xdgState, xdgConfig }) => {
		const paths = defaultDmsPaths();
		assert.equal(paths[0], join(xdgCache, "dms", "dms-colors.json"));
		assert.equal(paths[1], join(xdgState, "dms", "dms-colors.json"));
		assert.equal(defaultGhosttyPath(), join(xdgConfig, "ghostty", "themes", "dankcolors"));

		const dir = mkdtempSync(join(tmpdir(), "dms-theme-newest-"));
		try {
			const staleState = join(dir, "state-dms-colors.json");
			const freshCache = join(dir, "cache-dms-colors.json");
			const brokenNewer = join(dir, "broken-dms-colors.json");
			const outFile = join(dir, "themes", "dms-matugen.json");

			writeFileSync(staleState, makeDmsDarkJson("#fdce6d"));
			utimesSync(staleState, 1_700_000_000, 1_700_000_000);

			writeFileSync(freshCache, makeDmsDarkJson("#9abffe"));
			utimesSync(freshCache, 1_700_001_000, 1_700_001_000);

			const res = syncDmsThemeFile({
				dmsPaths: [staleState, freshCache],
				ghosttyPath: join(dir, "missing"),
				outputPath: outFile,
			});
			assert.equal(res.written, true);
			assert.equal(res.source, freshCache);
			assert.equal(JSON.parse(readFileSync(outFile, "utf8")).colors.accent, "#9abffe");

			writeFileSync(brokenNewer, "{bad");
			utimesSync(brokenNewer, 1_700_002_000, 1_700_002_000);

			const res2 = syncDmsThemeFile({
				dmsPaths: [staleState, freshCache, brokenNewer],
				ghosttyPath: join(dir, "missing"),
				outputPath: outFile,
			});
			assert.equal(res2.source, freshCache);
			assert.equal(res2.written, false);
		} finally {
			rmSync(dir, { recursive: true, force: true });
		}
	});
});

test("dmsThemeExtension defers sync out of factory load and syncs debounced on session_start", async () => {
	await withIsolatedEnv(async ({ agentDir, xdgCache }) => {
		const dmsDir = join(xdgCache, "dms");
		mkdirSync(dmsDir, { recursive: true });
		writeFileSync(join(dmsDir, "dms-colors.json"), makeDmsDarkJson("#abcdef"), "utf8");

		const handlers = new Map();
		const pi = {
			on(event, fn) {
				if (!handlers.has(event)) handlers.set(event, []);
				handlers.get(event).push(fn);
			},
		};

		const themeOut = join(agentDir, "themes", "dms-matugen.json");
		dmsThemeExtension(pi);
		// Must NOT perform synchronous syncNow() at factory load
		assert.equal(existsSync(themeOut), false);

		for (const fn of handlers.get("session_start") ?? []) {
			fn({}, {});
		}
		// Debounced sync runs after ~120ms
		await new Promise((r) => setTimeout(r, 200));
		assert.equal(existsSync(themeOut), true);
		assert.equal(JSON.parse(readFileSync(themeOut, "utf8")).colors.accent, "#abcdef");

		for (const fn of handlers.get("session_shutdown") ?? []) {
			fn({}, {});
		}
	});
});
