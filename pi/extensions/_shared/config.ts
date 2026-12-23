import { randomUUID } from "node:crypto";
import { chmodSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

export const PI_AGY_CONFIG_FILENAME = "pi-agy.json";

export const DEFAULT_COMPACT_THRESHOLD_TOKENS = 300_000;
export const MIN_COMPACT_THRESHOLD_TOKENS = 50_000;
export const MAX_COMPACT_THRESHOLD_TOKENS = 950_000;
export const DEFAULT_GEMINI_WEB_TIMEOUT_MS = 1_200_000;
export const MIN_GEMINI_WEB_TIMEOUT_MS = 5_000;

export type AgyPermissionMode = "auto" | "plan" | "default";

export interface AutoCompactConfig {
	enabled: boolean;
	thresholdTokens: number;
}

export interface AutoModeConfig {
	lock: boolean;
	defaultMode?: AgyPermissionMode | undefined;
}

export interface ModelEffortConfig {
	enabledProviders?: string[];
	hiddenProviders: string[];
	hiddenModels: string[];
	shownModels: string[];
	modelOrder?: string[];
	providerOrder?: string[];
}

export interface GeminiWebConfig {
	serverUrl: string;
	includeSystemPrompt: boolean;
	includeProjectContext: boolean;
	customPrompt: string;
	timeoutMs: number;
}

export interface SessionMuxConfig {
	sidebarHidden: boolean;
	archivedSessions: string[];
}

export interface MarginOverviewConfig {
	sidebarHidden: boolean;
}

export interface KeymapsConfig {
	leaderMode: string;
	switchSessions: string;
	newSession: string;
	closeSession: string;
	deleteSession: string;
	nextSession: string;
	prevSession: string;
	toggleSessionsSidebar: string;
	focusSessionsSidebar: string;
	toggleMarginSidebar: string;
	focusMarginSidebar: string;
	toggleBtw: string;
	fullscreenBtw: string;
	modelPicker: string;
	nextModel: string;
	prevModel: string;
	cycleEffort: string;
}

export interface PiAgyConfig {
	autoCompact: AutoCompactConfig;
	autoMode: AutoModeConfig;
	modelEffort: ModelEffortConfig;
	geminiWeb: GeminiWebConfig;
	sessionMux: SessionMuxConfig;
	marginOverview: MarginOverviewConfig;
	keymaps: KeymapsConfig;
}

export const DEFAULT_KEYMAPS: Readonly<KeymapsConfig> = {
	leaderMode: "alt+space",
	switchSessions: "alt+s",
	newSession: "alt+n",
	closeSession: "alt+x",
	deleteSession: "alt+d",
	nextSession: "alt+j",
	prevSession: "alt+k",
	toggleSessionsSidebar: "alt+,",
	focusSessionsSidebar: "alt+h",
	toggleMarginSidebar: "alt+.",
	focusMarginSidebar: "alt+l",
	toggleBtw: "alt+b",
	fullscreenBtw: "alt+f",
	modelPicker: "alt+p",
	nextModel: "alt+]",
	prevModel: "alt+[",
	cycleEffort: "alt+m",
};

export const DEFAULT_PI_AGY_CONFIG: Readonly<PiAgyConfig> = {
	autoCompact: {
		enabled: true,
		thresholdTokens: DEFAULT_COMPACT_THRESHOLD_TOKENS,
	},
	autoMode: {
		lock: false,
	},
	modelEffort: {
		hiddenProviders: [],
		hiddenModels: [],
		shownModels: [],
	},
	geminiWeb: {
		serverUrl: "",
		includeSystemPrompt: false,
		includeProjectContext: false,
		customPrompt: "",
		timeoutMs: DEFAULT_GEMINI_WEB_TIMEOUT_MS,
	},
	sessionMux: {
		sidebarHidden: false,
		archivedSessions: [],
	},
	marginOverview: {
		sidebarHidden: false,
	},
	keymaps: { ...DEFAULT_KEYMAPS },
};

export function resolveDefaultAgentDir(env: NodeJS.ProcessEnv = process.env, home = homedir()): string {
	const fromEnv = env.PI_CODING_AGENT_DIR?.trim();
	if (fromEnv) return fromEnv;
	return join(home, ".pi", "agent");
}

export function getPiAgyConfigPath(agentDir = resolveDefaultAgentDir()): string {
	return join(agentDir, PI_AGY_CONFIG_FILENAME);
}

function asObject(raw: unknown): Record<string, unknown> | null {
	if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
	return raw as Record<string, unknown>;
}

function readJsonObject(filePath: string, strict = false): Record<string, unknown> | null {
	try {
		const parsed = JSON.parse(readFileSync(filePath, "utf8")) as unknown;
		const obj = asObject(parsed);
		if (strict && !obj) {
			throw new Error(`Expected JSON object in ${filePath}`);
		}
		return obj;
	} catch (err) {
		if (strict && (err as NodeJS.ErrnoException)?.code !== "ENOENT") {
			throw err;
		}
		return null;
	}
}

function normalizeStringList(raw: unknown, fallback: readonly string[]): string[] {
	if (!Array.isArray(raw)) return [...fallback];
	const unique = new Set<string>();
	for (const item of raw) {
		if (typeof item !== "string") continue;
		const trimmed = item.trim();
		if (trimmed) unique.add(trimmed);
	}
	return [...unique].sort();
}

function normalizeOrderedStringList(raw: unknown): string[] | undefined {
	if (!Array.isArray(raw)) return undefined;
	const unique = new Set<string>();
	for (const item of raw) {
		if (typeof item !== "string") continue;
		const trimmed = item.trim();
		if (trimmed) unique.add(trimmed);
	}
	return unique.size > 0 ? [...unique] : undefined;
}

export function normalizeAutoCompactSection(raw: unknown): AutoCompactConfig {
	const obj = asObject(raw);
	if (!obj) return { ...DEFAULT_PI_AGY_CONFIG.autoCompact };
	const enabled = typeof obj.enabled === "boolean" ? obj.enabled : DEFAULT_PI_AGY_CONFIG.autoCompact.enabled;
	const rawThreshold = obj.thresholdTokens;
	const thresholdTokens =
		typeof rawThreshold === "number" &&
		Number.isFinite(rawThreshold) &&
		rawThreshold >= MIN_COMPACT_THRESHOLD_TOKENS &&
		rawThreshold <= MAX_COMPACT_THRESHOLD_TOKENS
			? Math.round(rawThreshold)
			: DEFAULT_COMPACT_THRESHOLD_TOKENS;
	return { enabled, thresholdTokens };
}

export function normalizeAutoModeSection(raw: unknown): AutoModeConfig {
	const obj = asObject(raw);
	if (!obj) return { lock: DEFAULT_PI_AGY_CONFIG.autoMode.lock };
	const lock = typeof obj.lock === "boolean" ? obj.lock : DEFAULT_PI_AGY_CONFIG.autoMode.lock;
	const dm = obj.defaultMode;
	if (dm === "auto" || dm === "plan" || dm === "default") {
		return { lock, defaultMode: dm };
	}
	return { lock };
}

export function normalizeModelEffortSection(raw: unknown): ModelEffortConfig {
	const obj = asObject(raw);
	if (!obj) {
		return {
			hiddenProviders: [],
			hiddenModels: [],
			shownModels: [],
		};
	}
	const enabledProviders = Array.isArray(obj.enabledProviders)
		? normalizeStringList(obj.enabledProviders, [])
		: undefined;
	const modelOrder = normalizeOrderedStringList(obj.modelOrder);
	const providerOrder = normalizeOrderedStringList(obj.providerOrder);
	return {
		...(enabledProviders !== undefined ? { enabledProviders } : {}),
		hiddenProviders: normalizeStringList(obj.hiddenProviders, []),
		hiddenModels: normalizeStringList(obj.hiddenModels, []),
		shownModels: normalizeStringList(obj.shownModels, []),
		...(modelOrder !== undefined ? { modelOrder } : {}),
		...(providerOrder !== undefined ? { providerOrder } : {}),
	};
}

export function normalizeGeminiWebSection(raw: unknown): GeminiWebConfig {
	const obj = asObject(raw);
	if (!obj) return { ...DEFAULT_PI_AGY_CONFIG.geminiWeb };
	const rawTimeout =
		typeof obj.timeoutMs === "number" && Number.isFinite(obj.timeoutMs)
			? Math.trunc(obj.timeoutMs)
			: DEFAULT_GEMINI_WEB_TIMEOUT_MS;
	return {
		serverUrl: typeof obj.serverUrl === "string" ? obj.serverUrl.trim() : "",
		includeSystemPrompt: typeof obj.includeSystemPrompt === "boolean" ? obj.includeSystemPrompt : false,
		includeProjectContext: typeof obj.includeProjectContext === "boolean" ? obj.includeProjectContext : false,
		customPrompt: typeof obj.customPrompt === "string" ? obj.customPrompt : "",
		timeoutMs: Math.max(MIN_GEMINI_WEB_TIMEOUT_MS, rawTimeout),
	};
}

export function normalizeSessionMuxSection(raw: unknown): SessionMuxConfig {
	const obj = asObject(raw);
	if (!obj) {
		return {
			sidebarHidden: false,
			archivedSessions: [],
		};
	}
	return {
		sidebarHidden: typeof obj.sidebarHidden === "boolean" ? obj.sidebarHidden : false,
		archivedSessions: normalizeStringList(obj.archivedSessions, []),
	};
}

export function normalizeMarginOverviewSection(raw: unknown): MarginOverviewConfig {
	const obj = asObject(raw);
	if (!obj) return { sidebarHidden: false };
	return {
		sidebarHidden: typeof obj.sidebarHidden === "boolean" ? obj.sidebarHidden : false,
	};
}

export function normalizeKeymapsSection(raw: unknown): KeymapsConfig {
	const obj = asObject(raw);
	if (!obj) return { ...DEFAULT_KEYMAPS };
	const pick = (key: keyof KeymapsConfig): string => {
		const val = obj[key];
		return typeof val === "string" && val.trim() ? val.trim() : DEFAULT_KEYMAPS[key];
	};
	// Legacy configs explicitly stored Alt+N for cycleEffort; move that default to Alt+M so Alt+N can start a new chat.
	const hasExplicitNewSession = typeof obj.newSession === "string" && obj.newSession.trim().length > 0;
	const migrateLegacyCycleEffort = !hasExplicitNewSession && pick("cycleEffort").toLowerCase() === "alt+n";
	const nextSession = pick("nextSession");
	const prevSession = pick("prevSession");
	const rawToggleSessions = pick("toggleSessionsSidebar");
	const rawToggleMargin = pick("toggleMarginSidebar");
	const toggleSessionsSidebar =
		rawToggleSessions.toLowerCase() === "alt+j" && nextSession.toLowerCase() === "alt+j"
			? DEFAULT_KEYMAPS.toggleSessionsSidebar
			: rawToggleSessions;
	const toggleMarginSidebar =
		rawToggleMargin.toLowerCase() === "alt+k" && prevSession.toLowerCase() === "alt+k"
			? DEFAULT_KEYMAPS.toggleMarginSidebar
			: rawToggleMargin;
	return {
		leaderMode: pick("leaderMode"),
		switchSessions: pick("switchSessions"),
		newSession: pick("newSession"),
		closeSession: pick("closeSession"),
		deleteSession: pick("deleteSession"),
		nextSession,
		prevSession,
		toggleSessionsSidebar,
		focusSessionsSidebar: pick("focusSessionsSidebar"),
		toggleMarginSidebar,
		focusMarginSidebar: pick("focusMarginSidebar"),
		toggleBtw: pick("toggleBtw"),
		fullscreenBtw: pick("fullscreenBtw"),
		modelPicker: pick("modelPicker"),
		nextModel: pick("nextModel"),
		prevModel: pick("prevModel"),
		cycleEffort: migrateLegacyCycleEffort ? DEFAULT_KEYMAPS.cycleEffort : pick("cycleEffort"),
	};
}

export function normalizePiAgyConfig(raw: unknown): PiAgyConfig {
	const obj = asObject(raw);
	if (!obj) {
		return {
			autoCompact: { ...DEFAULT_PI_AGY_CONFIG.autoCompact },
			autoMode: { lock: DEFAULT_PI_AGY_CONFIG.autoMode.lock },
			modelEffort: { hiddenProviders: [], hiddenModels: [], shownModels: [] },
			geminiWeb: { ...DEFAULT_PI_AGY_CONFIG.geminiWeb },
			sessionMux: { sidebarHidden: false, archivedSessions: [] },
			marginOverview: { sidebarHidden: false },
			keymaps: { ...DEFAULT_KEYMAPS },
		};
	}
	return {
		autoCompact: normalizeAutoCompactSection(obj.autoCompact),
		autoMode: normalizeAutoModeSection(obj.autoMode),
		modelEffort: normalizeModelEffortSection(obj.modelEffort),
		geminiWeb: normalizeGeminiWebSection(obj.geminiWeb),
		sessionMux: normalizeSessionMuxSection(obj.sessionMux),
		marginOverview: normalizeMarginOverviewSection(obj.marginOverview),
		keymaps: normalizeKeymapsSection(obj.keymaps),
	};
}

function readLegacySessionMux(agentDir: string, homeDir: string): SessionMuxConfig {
	const archiveObj = readJsonObject(join(agentDir, "session-mux-archive.json"));
	const muxUiObj =
		readJsonObject(join(agentDir, "mux", "ui-state.json")) ??
		readJsonObject(join(homeDir, ".pi-mux", "ui-state.json"));
	return normalizeSessionMuxSection({
		sidebarHidden: muxUiObj?.sidebarHidden,
		archivedSessions: archiveObj?.archivedSessions,
	});
}

export interface ReadPiAgyConfigOptions {
	homeDir?: string;
	strict?: boolean;
}

/**
 * Read `pi-agy.json` with non-destructive section-by-section fallback to legacy files.
 */
export function readPiAgyConfig(agentDir = resolveDefaultAgentDir(), opts?: ReadPiAgyConfigOptions): PiAgyConfig {
	const homeDir = opts?.homeDir ?? homedir();
	const strict = Boolean(opts?.strict);
	const primary = readJsonObject(getPiAgyConfigPath(agentDir), strict);

	const autoCompactRaw = primary?.autoCompact ?? readJsonObject(join(agentDir, "agy-autocompact.json"), strict);
	const autoModeRaw = primary?.autoMode;
	const modelEffortRaw = primary?.modelEffort ?? readJsonObject(join(agentDir, "model-effort.json"));
	const geminiWebRaw = primary?.geminiWeb ?? readJsonObject(join(agentDir, "gemini-web.json"));
	const sessionMux = primary?.sessionMux
		? normalizeSessionMuxSection(primary.sessionMux)
		: readLegacySessionMux(agentDir, homeDir);
	const marginOverview = normalizeMarginOverviewSection(primary?.marginOverview);
	const keymapsRaw = primary?.keymaps;

	return {
		autoCompact: normalizeAutoCompactSection(autoCompactRaw),
		autoMode: normalizeAutoModeSection(autoModeRaw),
		modelEffort: normalizeModelEffortSection(modelEffortRaw),
		geminiWeb: normalizeGeminiWebSection(geminiWebRaw),
		sessionMux,
		marginOverview,
		keymaps: normalizeKeymapsSection(keymapsRaw),
	};
}

export function writeFileAtomicSecure(targetPath: string, content: string): void {
	const dir = dirname(targetPath);
	mkdirSync(dir, { recursive: true, mode: 0o700 });
	try {
		chmodSync(dir, 0o700);
	} catch {}
	const tmp = join(dir, `.tmp.${process.pid}.${randomUUID().slice(0, 8)}`);
	try {
		writeFileSync(tmp, content, { encoding: "utf8", mode: 0o600 });
		chmodSync(tmp, 0o600);
		renameSync(tmp, targetPath);
	} catch (err) {
		try {
			rmSync(tmp, { force: true });
		} catch {}
		throw err;
	}
}

export function writePiAgyConfig(agentDir: string, config: PiAgyConfig): PiAgyConfig {
	const normalized = normalizePiAgyConfig(config);
	const target = getPiAgyConfigPath(agentDir);
	writeFileAtomicSecure(target, `${JSON.stringify(normalized, null, 2)}\n`);
	return normalized;
}

export function updatePiAgySection<K extends keyof PiAgyConfig>(
	agentDir: string,
	section: K,
	value: PiAgyConfig[K],
	opts?: ReadPiAgyConfigOptions,
): PiAgyConfig {
	const existingPrimary = readJsonObject(getPiAgyConfigPath(agentDir));
	const base = existingPrimary ? normalizePiAgyConfig(existingPrimary) : readPiAgyConfig(agentDir, opts);
	const merged = normalizePiAgyConfig({
		...base,
		[section]: value,
	});
	return writePiAgyConfig(agentDir, merged);
}
