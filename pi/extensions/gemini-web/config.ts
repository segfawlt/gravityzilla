import { createHash } from "node:crypto";
import {
	DEFAULT_GEMINI_WEB_TIMEOUT_MS,
	MIN_GEMINI_WEB_TIMEOUT_MS,
	normalizeGeminiWebSection,
	readPiAgyConfig,
	updatePiAgySection,
} from "../_shared/config.ts";

export const DEFAULT_SERVER_URL = "http://127.0.0.1:8787";
export const DEFAULT_TIMEOUT_MS = DEFAULT_GEMINI_WEB_TIMEOUT_MS;
export const MIN_TIMEOUT_MS = MIN_GEMINI_WEB_TIMEOUT_MS;
export const CONFIG_FILENAME = "gemini-web.json";

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "[::1]", "::1"]);

export interface GeminiWebConfig {
	serverUrl: string;
	includeSystemPrompt: boolean;
	includeProjectContext: boolean;
	customPrompt: string;
	timeoutMs: number;
}

export const DEFAULT_CONFIG: Readonly<GeminiWebConfig> = {
	serverUrl: "",
	includeSystemPrompt: false,
	includeProjectContext: false,
	customPrompt: "",
	timeoutMs: DEFAULT_TIMEOUT_MS,
};

export interface PromptContextFile {
	path: string;
	content: string;
}

export interface SystemPromptOptionsLike {
	selectedTools: string[];
	hiddenTools: string[];
	skills: unknown[];
	contextFiles: PromptContextFile[];
	appendSystemPrompt: string;
	forceSystemPrompt?: string;
}

export function normalizeConfig(raw: unknown): GeminiWebConfig {
	return normalizeGeminiWebSection(raw);
}

export function readConfig(agentDir: string): GeminiWebConfig {
	return readPiAgyConfig(agentDir).geminiWeb;
}

export function writeConfig(agentDir: string, config: GeminiWebConfig): GeminiWebConfig {
	const normalized = normalizeConfig(config);
	const updated = updatePiAgySection(agentDir, "geminiWeb", normalized);
	return updated.geminiWeb;
}

export function isLoopbackHost(hostname: string): boolean {
	return LOOPBACK_HOSTS.has(hostname.trim().toLowerCase());
}

export function normalizeBaseUrl(raw: string): string {
	let url = raw.trim();
	if (!url) return "";

	let parsed: URL;
	try {
		parsed = new URL(url);
	} catch {
		throw new Error(`Invalid Gemini Web server URL "${url}".`);
	}

	if (parsed.protocol === "http:") {
		if (!isLoopbackHost(parsed.hostname)) {
			throw new Error(
				`Disallowed insecure http:// URL for non-loopback host "${parsed.hostname}". Use https:// for remote servers.`,
			);
		}
	} else if (parsed.protocol !== "https:") {
		throw new Error(
			`Unsupported URL scheme "${parsed.protocol}" in "${url}". Use https:// (or http:// for loopback).`,
		);
	}

	while (url.endsWith("/")) {
		url = url.slice(0, -1);
	}
	if (url.toLowerCase().endsWith("/v1")) {
		url = url.slice(0, -3);
		while (url.endsWith("/")) {
			url = url.slice(0, -1);
		}
	}
	return url;
}

export function resolveServerUrl(
	config: Pick<GeminiWebConfig, "serverUrl">,
	env: NodeJS.ProcessEnv = process.env,
): string {
	const candidate = config.serverUrl.trim() || env.GEMINI_SERVER_URL?.trim() || DEFAULT_SERVER_URL;
	return normalizeBaseUrl(candidate) || DEFAULT_SERVER_URL;
}

export function configFingerprint(
	config: Pick<GeminiWebConfig, "includeSystemPrompt" | "includeProjectContext" | "customPrompt">,
	resetNonce = 0,
): string {
	const payload = JSON.stringify({
		includeSystemPrompt: Boolean(config.includeSystemPrompt),
		includeProjectContext: Boolean(config.includeProjectContext),
		customPrompt: config.customPrompt.trim(),
		resetNonce,
	});
	return createHash("sha256").update(payload).digest("hex").slice(0, 12);
}

function formatProjectContext(contextFiles: readonly PromptContextFile[]): string {
	if (contextFiles.length === 0) return "";
	return [
		"Project-specific instructions and guidelines:",
		...contextFiles.map(
			({ path, content }) => `<project_instructions path="${path}">\n${content}\n</project_instructions>`,
		),
	].join("\n\n");
}

/**
 * Compute the system prompt for a `gemini-web` turn without mutating `options` permanently,
 * so Pi's `agent.state.tools` and base prompt options remain untouched across provider switches.
 */
export function resolveTurnSystemPrompt(
	options: SystemPromptOptionsLike,
	config: Pick<GeminiWebConfig, "includeSystemPrompt" | "includeProjectContext" | "customPrompt">,
	readRenderedPrompt: () => string,
): string {
	const custom = config.customPrompt.trim();

	if (!config.includeSystemPrompt) {
		if (!config.includeProjectContext && !custom) {
			return "";
		}
		const sections: string[] = [];
		if (config.includeProjectContext) {
			const projectBlock = formatProjectContext(options.contextFiles);
			if (projectBlock) sections.push(projectBlock);
		}
		if (custom) {
			sections.push(custom);
		}
		return sections.join("\n\n");
	}

	const snapshot: SystemPromptOptionsLike = {
		selectedTools: options.selectedTools,
		hiddenTools: options.hiddenTools,
		skills: options.skills,
		contextFiles: options.contextFiles,
		appendSystemPrompt: options.appendSystemPrompt,
		forceSystemPrompt: options.forceSystemPrompt,
	};

	try {
		options.selectedTools = [];
		options.hiddenTools = [];
		options.skills = [];
		options.forceSystemPrompt = undefined;
		options.contextFiles = config.includeProjectContext ? snapshot.contextFiles : [];
		options.appendSystemPrompt = [snapshot.appendSystemPrompt.trim(), custom].filter(Boolean).join("\n\n");
		return readRenderedPrompt();
	} finally {
		options.selectedTools = snapshot.selectedTools;
		options.hiddenTools = snapshot.hiddenTools;
		options.skills = snapshot.skills;
		options.contextFiles = snapshot.contextFiles;
		options.appendSystemPrompt = snapshot.appendSystemPrompt;
		options.forceSystemPrompt = snapshot.forceSystemPrompt;
	}
}
