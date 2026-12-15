import type { Api, Model } from "@earendil-works/pi-ai";
import { type ExtensionAPI, type ExtensionContext, getAgentDir } from "@earendil-works/pi-coding-agent";
import { createTasksStreamHandler } from "./adapter.ts";
import {
	configFingerprint,
	DEFAULT_SERVER_URL,
	type GeminiWebConfig,
	normalizeBaseUrl,
	readConfig,
	resolveServerUrl,
	resolveTurnSystemPrompt,
	writeConfig,
} from "./config.ts";
import {
	buildFallbackTasksModels,
	fetchServerHealth,
	fetchTasksModels,
	formatHealthSummary,
	type GeminiWebModel,
	PROVIDER,
} from "./models.ts";

const STATUS_KEY = "gemini-web";

export const selected = (ctx: ExtensionContext | undefined): boolean => ctx?.model?.provider === PROVIDER;

function previewText(text: string, maxLen = 40): string {
	const single = text.replace(/\s+/g, " ").trim();
	if (!single) return "(empty)";
	return single.length <= maxLen ? single : `${single.slice(0, maxLen - 3)}...`;
}

function safeResolveServerUrl(config: Pick<GeminiWebConfig, "serverUrl">): string {
	try {
		return resolveServerUrl(config);
	} catch {
		return DEFAULT_SERVER_URL;
	}
}

async function resolveProviderApiKey(ctx: ExtensionContext | undefined): Promise<string | undefined> {
	try {
		const fromRegistry = await ctx?.modelRegistry?.getApiKeyForProvider?.(PROVIDER);
		if (typeof fromRegistry === "string" && fromRegistry.trim()) {
			return fromRegistry.trim();
		}
	} catch {}
	const fromEnv = process.env.GEMINI_WEB_API_KEY?.trim();
	return fromEnv || undefined;
}

export default function geminiWebExtension(pi: ExtensionAPI) {
	const agentDir = getAgentDir();
	let config: GeminiWebConfig = readConfig(agentDir);
	let resetNonce = 0;
	let currentModels: GeminiWebModel[] = buildFallbackTasksModels(safeResolveServerUrl(config));
	let publishedKey = "";
	let refreshGen = 0;

	const streamHandler = createTasksStreamHandler({
		getConfig: () => config,
		getFingerprint: () => configFingerprint(config, resetNonce),
	});

	const publishProvider = () => {
		const baseUrl = safeResolveServerUrl(config);
		const key = JSON.stringify({ baseUrl, models: currentModels });
		if (key === publishedKey) return;
		publishedKey = key;

		pi.registerProvider({
			id: PROVIDER,
			name: "Gemini Web (Tasks)",
			baseUrl,
			auth: {
				apiKey: {
					name: "Local geminiweb2api server (optional GEMINI_WEB_API_KEY)",
					resolve: async ({ ctx, credential }) => {
						const keyVal = credential?.key?.trim() || (await ctx.env("GEMINI_WEB_API_KEY"))?.trim() || "";
						return {
							auth: keyVal ? { apiKey: keyVal } : {},
							source: keyVal ? "GEMINI_WEB_API_KEY" : "Local geminiweb2api server",
						};
					},
				},
			},
			getModels: () => currentModels as readonly Model<Api>[],
			stream: streamHandler,
			streamSimple: streamHandler,
		});
	};

	const refreshCatalog = async (ctx?: ExtensionContext) => {
		const gen = ++refreshGen;
		const baseUrl = resolveServerUrl(config);
		const apiKey = await resolveProviderApiKey(ctx);
		const result = await fetchTasksModels(baseUrl, { apiKey });
		if (gen === refreshGen) {
			currentModels = result.models;
			publishProvider();
		}
		return result;
	};

	const updateStatus = (ctx: ExtensionContext | undefined) => {
		if (!ctx?.hasUI) return;
		ctx.ui.setStatus(STATUS_KEY, selected(ctx) ? "gw: tasks" : undefined);
	};

	const isExplicitlyConfigured = (): boolean => {
		return Boolean(config.serverUrl.trim() || process.env.GEMINI_SERVER_URL?.trim());
	};

	publishProvider();

	pi.on("session_start", (_event, ctx) => {
		updateStatus(ctx);
		if (process.env.PI_OFFLINE !== "1" && (selected(ctx) || isExplicitlyConfigured())) {
			void refreshCatalog(ctx).catch(() => {});
		}
	});

	pi.on("model_select", (_event, ctx) => {
		updateStatus(ctx);
	});

	pi.on("before_agent_start", (event, ctx) => {
		if (!selected(ctx)) return;
		const systemPrompt = resolveTurnSystemPrompt(event.systemPromptOptions, config, () => event.systemPrompt);
		return { systemPrompt };
	});

	pi.on("session_before_compact", (event, ctx) => {
		if (!selected(ctx)) return undefined;
		if (event.reason === "manual") {
			ctx.ui.notify("Gemini Web owns conversation memory, so Pi compaction is skipped.", "info");
		}
		return { cancel: true };
	});

	pi.registerCommand("gemini-web-config", {
		description: "Configure Gemini Web Tasks prompt toggles, server URL, and thread state",
		handler: async (_args, ctx) => {
			const effectiveUrl = () => safeResolveServerUrl(config);

			if (!ctx.hasUI) {
				ctx.ui.notify(
					`gemini-web: url=${effectiveUrl()} system=${config.includeSystemPrompt ? "ON" : "OFF"} project=${config.includeProjectContext ? "ON" : "OFF"} custom=${previewText(config.customPrompt)}`,
					"info",
				);
				return;
			}

			while (true) {
				const urlLabel = config.serverUrl.trim() ? config.serverUrl.trim() : `${effectiveUrl()} (default/env)`;
				const items = [
					`Base system prompt: ${config.includeSystemPrompt ? "ON" : "OFF"}`,
					`Project rules (AGENTS.md/GEMINI.md): ${config.includeProjectContext ? "ON" : "OFF"}`,
					`Custom instruction: ${previewText(config.customPrompt)}`,
					`Server URL: ${urlLabel}`,
					"Reset Gemini Web thread (next turn starts fresh)",
					"Refresh models & check server health",
					"Done",
				];
				const choice = await ctx.ui.select("Gemini Web Config (Tasks)", items);
				if (!choice || choice === "Done") break;

				if (choice.startsWith("Base system prompt:")) {
					config = writeConfig(agentDir, { ...config, includeSystemPrompt: !config.includeSystemPrompt });
					ctx.ui.notify(`Base system prompt: ${config.includeSystemPrompt ? "ON" : "OFF"}`, "info");
				} else if (choice.startsWith("Project rules")) {
					config = writeConfig(agentDir, { ...config, includeProjectContext: !config.includeProjectContext });
					ctx.ui.notify(`Project rules: ${config.includeProjectContext ? "ON" : "OFF"}`, "info");
				} else if (choice.startsWith("Custom instruction:")) {
					const edited = await ctx.ui.editor("Gemini Web custom instruction", config.customPrompt);
					if (edited !== undefined) {
						config = writeConfig(agentDir, { ...config, customPrompt: edited });
						ctx.ui.notify(edited.trim() ? "Saved custom instruction." : "Cleared custom instruction.", "info");
					}
				} else if (choice.startsWith("Server URL:")) {
					const entered = await ctx.ui.input(
						"geminiweb2api server URL (blank = GEMINI_SERVER_URL or http://127.0.0.1:8787)",
						config.serverUrl,
					);
					if (entered !== undefined) {
						const trimmed = entered.trim();
						try {
							if (trimmed) {
								normalizeBaseUrl(trimmed);
							}
						} catch (err) {
							ctx.ui.notify(err instanceof Error ? err.message : String(err), "warning");
							continue;
						}
						config = writeConfig(agentDir, { ...config, serverUrl: trimmed });
						currentModels = buildFallbackTasksModels(effectiveUrl());
						publishProvider();
						const catalog = await refreshCatalog(ctx);
						ctx.ui.notify(
							catalog.live
								? `Server URL set to ${effectiveUrl()} (${catalog.models.length} Tasks models loaded).`
								: `Server URL set to ${effectiveUrl()} (offline fallback active: ${catalog.error ?? "unreachable"}).`,
							catalog.live ? "info" : "warning",
						);
					}
				} else if (choice.startsWith("Reset Gemini Web thread")) {
					resetNonce += 1;
					ctx.ui.notify("Next Gemini Web turn will start a fresh backend thread.", "info");
				} else if (choice.startsWith("Refresh models")) {
					let baseUrl: string;
					try {
						baseUrl = resolveServerUrl(config);
					} catch (err) {
						ctx.ui.notify(err instanceof Error ? err.message : String(err), "warning");
						continue;
					}
					const apiKey = await resolveProviderApiKey(ctx);
					const [health, catalog] = await Promise.all([
						fetchServerHealth(baseUrl, { apiKey }),
						refreshCatalog(ctx),
					]);
					const modelNames = catalog.models.map((m) => m.id).join(", ");
					if (health.ok && catalog.live) {
						ctx.ui.notify(formatHealthSummary(health, modelNames), "info");
					} else {
						const reason = health.error ?? catalog.error ?? "unreachable";
						ctx.ui.notify(
							`Server check failed at ${baseUrl}: ${reason}. Using fallback models: ${modelNames}`,
							"warning",
						);
					}
				}
			}

			updateStatus(ctx);
		},
	});
}
