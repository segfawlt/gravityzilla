import { existsSync, readFileSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { getAgentDir } from "@earendil-works/pi-coding-agent";
import { writeFileAtomicSecure } from "../_shared/config.ts";

export type ThemeMode = "dark" | "light";

export interface DmsPaletteInput {
	mode: ThemeMode;
	surface: string;
	surface_container_low: string;
	surface_container: string;
	surface_container_high: string;
	surface_container_highest: string;
	on_surface: string;
	on_surface_variant: string;
	outline: string;
	outline_variant: string;
	primary: string;
	secondary: string;
	tertiary: string;
	error: string;
	color0: string;
	color1: string;
	color2: string;
	color3: string;
	color4: string;
	color5: string;
	color6: string;
	color7: string;
}

export interface SyncDmsThemeOptions {
	dmsPaths?: readonly string[];
	ghosttyPath?: string;
	outputPath?: string;
}

export interface SyncDmsThemeResult {
	written: boolean;
	source: string | null;
	outputPath: string;
	mode?: ThemeMode;
}

function normalizeHex(value: unknown): string | null {
	if (typeof value !== "string") return null;
	const trimmed = value.trim();
	if (/^#[0-9a-fA-F]{6}$/.test(trimmed)) return trimmed.toLowerCase();
	if (/^#[0-9a-fA-F]{3}$/.test(trimmed)) {
		const [, r, g, b] = trimmed.toLowerCase();
		return `#${r}${r}${g}${g}${b}${b}`;
	}
	return null;
}

function parseHexRgb(hex: string): [number, number, number] {
	const clean = hex.startsWith("#") ? hex.slice(1) : hex;
	const n = Number.parseInt(clean, 16);
	return [(n >> 16) & 0xff, (n >> 8) & 0xff, n & 0xff];
}

function rgbToHex(r: number, g: number, b: number): string {
	return (
		"#" +
		[r, g, b]
			.map((ch) =>
				Math.max(0, Math.min(255, Math.round(ch)))
					.toString(16)
					.padStart(2, "0"),
			)
			.join("")
	);
}

export function mixHex(base: string, tint: string, weight: number): string {
	const [r1, g1, b1] = parseHexRgb(base);
	const [r2, g2, b2] = parseHexRgb(tint);
	const w = Math.max(0, Math.min(1, weight));
	return rgbToHex(r1 * (1 - w) + r2 * w, g1 * (1 - w) + g2 * w, b1 * (1 - w) + b2 * w);
}

const REQUIRED_COLOR_KEYS = [
	"surface",
	"surface_container_low",
	"surface_container",
	"surface_container_high",
	"surface_container_highest",
	"on_surface",
	"on_surface_variant",
	"outline",
	"outline_variant",
	"primary",
	"secondary",
	"tertiary",
	"error",
] as const;

export function parseDmsColorsJson(raw: string, modeOverride?: ThemeMode): DmsPaletteInput | null {
	let parsed: Record<string, unknown>;
	try {
		parsed = JSON.parse(raw) as Record<string, unknown>;
	} catch {
		return null;
	}
	if (!parsed || typeof parsed !== "object") return null;

	const rawMode = modeOverride ?? parsed.mode;
	if (rawMode !== "dark" && rawMode !== "light") return null;
	const mode: ThemeMode = rawMode;

	const colorsRoot = parsed.colors as Record<string, unknown> | undefined;
	const modeColors = colorsRoot?.[mode] as Record<string, unknown> | undefined;
	if (!modeColors || typeof modeColors !== "object") return null;

	const extractedColors: Record<string, string> = {};
	for (const key of REQUIRED_COLOR_KEYS) {
		const hex = normalizeHex(modeColors[key]);
		if (!hex) return null;
		extractedColors[key] = hex;
	}

	const dank16 = parsed.dank16 as Record<string, Record<string, unknown>> | undefined;
	if (!dank16 || typeof dank16 !== "object") return null;

	const ansiColors: Record<string, string> = {};
	for (let i = 0; i <= 7; i++) {
		const key = `color${i}`;
		const entry = dank16[key];
		const hex = normalizeHex(entry?.[mode] ?? entry?.default);
		if (!hex) return null;
		ansiColors[key] = hex;
	}

	return {
		mode,
		surface: extractedColors.surface ?? "",
		surface_container_low: extractedColors.surface_container_low ?? "",
		surface_container: extractedColors.surface_container ?? "",
		surface_container_high: extractedColors.surface_container_high ?? "",
		surface_container_highest: extractedColors.surface_container_highest ?? "",
		on_surface: extractedColors.on_surface ?? "",
		on_surface_variant: extractedColors.on_surface_variant ?? "",
		outline: extractedColors.outline ?? "",
		outline_variant: extractedColors.outline_variant ?? "",
		primary: extractedColors.primary ?? "",
		secondary: extractedColors.secondary ?? "",
		tertiary: extractedColors.tertiary ?? "",
		error: extractedColors.error ?? "",
		color0: ansiColors.color0 ?? "",
		color1: ansiColors.color1 ?? "",
		color2: ansiColors.color2 ?? "",
		color3: ansiColors.color3 ?? "",
		color4: ansiColors.color4 ?? "",
		color5: ansiColors.color5 ?? "",
		color6: ansiColors.color6 ?? "",
		color7: ansiColors.color7 ?? "",
	};
}

function buildSurfaceRamp(bgHex: string, isDark: boolean): string[] {
	const [r, g, b] = parseHexRgb(bgHex);
	const l = 0.299 * r + 0.587 * g + 0.114 * b;
	const ramp: string[] = [bgHex];
	for (let k = 1; k <= 12; k++) {
		const f = k / 12;
		if (isDark && l < 10) {
			const m = Math.floor(f * 0.4 * 255);
			ramp[k] = rgbToHex(m, m, m);
			continue;
		}
		if (!isDark && l > 245) {
			const m = Math.floor(255 - f * 0.4 * 255);
			ramp[k] = rgbToHex(m, m, m);
			continue;
		}
		const factor = (isDark ? l + (255 - l) * f * 0.4 : l * (1 - f * 0.4)) / l;
		ramp[k] = rgbToHex(
			Math.floor(Math.min(Math.max(r * factor, 0), 255)),
			Math.floor(Math.min(Math.max(g * factor, 0), 255)),
			Math.floor(Math.min(Math.max(b * factor, 0), 255)),
		);
	}
	return ramp;
}

export function parseGhosttyTheme(raw: string): DmsPaletteInput | null {
	let background: string | null = null;
	let foreground: string | null = null;
	const palette: Record<number, string> = {};

	for (const rawLine of raw.split(/\r?\n/)) {
		const line = rawLine.trim();
		if (!line || line.startsWith("#")) continue;
		const eqIdx = line.indexOf("=");
		if (eqIdx === -1) continue;
		const key = line.slice(0, eqIdx).trim();
		const value = line.slice(eqIdx + 1).trim();
		if (key === "background") {
			background = normalizeHex(value);
		} else if (key === "foreground") {
			foreground = normalizeHex(value);
		} else if (key === "palette") {
			const palMatch = /^(\d+)\s*=\s*(.+)$/.exec(value);
			if (palMatch?.[1]) {
				const idx = Number.parseInt(palMatch[1], 10);
				const hex = normalizeHex(palMatch[2]);
				if (hex) palette[idx] = hex;
			}
		}
	}

	if (!background || !foreground) return null;
	for (let i = 1; i <= 6; i++) {
		if (!palette[i]) return null;
	}

	const [r, g, b] = parseHexRgb(background);
	const isDark = 0.299 * r + 0.587 * g + 0.114 * b <= 127.5;
	const mode: ThemeMode = isDark ? "dark" : "light";
	const ramp = buildSurfaceRamp(background, isDark);

	const c1 = palette[1] ?? foreground;
	const c2 = palette[2] ?? foreground;
	const c3 = palette[3] ?? foreground;
	const c4 = palette[4] ?? foreground;
	const c5 = palette[5] ?? foreground;
	const c6 = palette[6] ?? foreground;

	return {
		mode,
		surface: background,
		surface_container_low: ramp[1] ?? background,
		surface_container: ramp[2] ?? background,
		surface_container_high: ramp[3] ?? background,
		surface_container_highest: ramp[4] ?? background,
		on_surface: foreground,
		on_surface_variant: mixHex(foreground, background, 0.32),
		outline: ramp[7] ?? foreground,
		outline_variant: ramp[6] ?? foreground,
		primary: c6,
		secondary: c4,
		tertiary: c5,
		error: c1,
		color0: palette[0] ?? background,
		color1: c1,
		color2: c2,
		color3: c3,
		color4: c4,
		color5: c5,
		color6: c6,
		color7: palette[7] ?? foreground,
	};
}

export function buildPiThemeDocument(p: DmsPaletteInput) {
	const isDark = p.mode === "dark";
	return {
		$schema: "https://pi.dev/schemas/theme.schema.json",
		name: "dms-matugen",
		appearance: p.mode,
		colors: {
			accent: p.primary,
			border: p.outline,
			borderAccent: p.primary,
			borderMuted: p.outline_variant,
			success: p.color2,
			error: p.color1,
			warning: p.color3,
			muted: p.on_surface_variant,
			dim: p.outline,
			text: "",
			thinkingText: p.outline,
			scrollbarTrack: p.surface_container_highest,
			scrollbarThumb: p.outline,
			selectedBg: p.surface_container_high,
			searchMatchBg: mixHex(p.surface_container_high, p.primary, isDark ? 0.24 : 0.2),
			searchMatchText: "",
			userMessageBg: p.surface_container,
			userMessageText: "",
			customMessageBg: p.surface_container,
			customMessageText: p.on_surface_variant,
			customMessageLabel: p.tertiary,
			toolPendingBg: p.surface_container_low,
			toolSuccessBg: p.surface_container,
			toolErrorBg: mixHex(p.surface_container, p.color1, isDark ? 0.18 : 0.12),
			toolTitle: "",
			toolOutput: p.on_surface_variant,
			mdHeading: p.primary,
			mdLink: p.color4,
			mdLinkUrl: p.outline,
			mdCode: p.tertiary,
			mdCodeBlock: p.color2,
			mdCodeBlockBorder: p.outline_variant,
			mdQuote: p.on_surface_variant,
			mdQuoteBorder: p.outline_variant,
			mdHr: p.outline_variant,
			mdListBullet: p.primary,
			toolDiffAdded: p.color2,
			toolDiffRemoved: p.color1,
			toolDiffContext: p.on_surface_variant,
			syntaxComment: p.outline,
			syntaxKeyword: p.primary,
			syntaxFunction: p.color4,
			syntaxVariable: p.tertiary,
			syntaxString: p.color2,
			syntaxNumber: p.color3,
			syntaxType: p.secondary,
			syntaxOperator: p.on_surface_variant,
			syntaxPunctuation: p.on_surface_variant,
			thinkingOff: p.outline_variant,
			thinkingMinimal: p.outline,
			thinkingLow: p.on_surface_variant,
			thinkingMedium: p.color4,
			thinkingHigh: p.primary,
			thinkingXhigh: p.tertiary,
			thinkingMax: p.color1,
			bashMode: p.color2,
		},
		export: {
			pageBg: p.surface,
			cardBg: p.surface_container,
			infoBg: p.surface_container_high,
		},
	};
}

function resolveHomeDir(): string {
	return process.env.HOME?.trim() || process.env.USERPROFILE?.trim() || homedir();
}

export function defaultDmsPaths(): string[] {
	const home = resolveHomeDir();
	const cacheBase = process.env.XDG_CACHE_HOME?.trim() || join(home, ".cache");
	const stateBase = process.env.XDG_STATE_HOME?.trim() || join(home, ".local", "state");
	const cachePath = join(cacheBase, "dms", "dms-colors.json");
	const statePath = join(stateBase, "dms", "dms-colors.json");
	return cachePath === statePath ? [cachePath] : [cachePath, statePath];
}

export function defaultGhosttyPath(): string {
	const home = resolveHomeDir();
	const configBase = process.env.XDG_CONFIG_HOME?.trim() || join(home, ".config");
	return join(configBase, "ghostty", "themes", "dankcolors");
}

export function defaultOutputPath(): string {
	return join(getAgentDir(), "themes", "dms-matugen.json");
}

export function syncDmsThemeFile(opts?: SyncDmsThemeOptions): SyncDmsThemeResult {
	const dmsPaths = opts?.dmsPaths ?? defaultDmsPaths();
	const ghosttyPath = opts?.ghosttyPath ?? defaultGhosttyPath();
	const outputPath = opts?.outputPath ?? defaultOutputPath();

	let palette: DmsPaletteInput | null = null;
	let source: string | null = null;
	let bestMtimeMs = Number.NEGATIVE_INFINITY;

	for (const candidate of dmsPaths) {
		if (!existsSync(candidate)) continue;
		try {
			const raw = readFileSync(candidate, "utf8");
			const parsed = parseDmsColorsJson(raw);
			if (!parsed) continue;
			const mtimeMs = statSync(candidate).mtimeMs;
			if (mtimeMs > bestMtimeMs) {
				palette = parsed;
				source = candidate;
				bestMtimeMs = mtimeMs;
			}
		} catch {}
	}

	if (!palette && ghosttyPath && existsSync(ghosttyPath)) {
		try {
			const raw = readFileSync(ghosttyPath, "utf8");
			const parsed = parseGhosttyTheme(raw);
			if (parsed) {
				palette = parsed;
				source = ghosttyPath;
			}
		} catch {}
	}

	if (!palette || !source) {
		return { written: false, source: null, outputPath };
	}

	const doc = buildPiThemeDocument(palette);
	const nextContent = `${JSON.stringify(doc, null, 2)}\n`;

	try {
		if (existsSync(outputPath)) {
			const existing = readFileSync(outputPath, "utf8");
			if (existing === nextContent) {
				return { written: false, source, outputPath, mode: palette.mode };
			}
		}
	} catch {}

	writeFileAtomicSecure(outputPath, nextContent);

	return { written: true, source, outputPath, mode: palette.mode };
}
