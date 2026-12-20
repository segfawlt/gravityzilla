import type { Api, Model } from "@earendil-works/pi-ai";
import { type ExtensionAPI, type ExtensionContext, getAgentDir } from "@earendil-works/pi-coding-agent";
import { registerFooterSlot } from "../_shared/footer.ts";
import { registerGeminiWebChatBridge } from "../_shared/gemini-web-bridge.ts";
import { getActiveTui } from "../_shared/right-dock.ts";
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
import { parseAnchor } from "./session.ts";
import {
	applyRemoteStatus,
	createIdleUiState,
	extractLatestLine,
	fetchChatLiveStatus,
	formatFooterBadge,
	formatStatusNotification,
	formatStatusWidgetLines,
	formatWorkingLine,
	type GeminiWebUiState,
} from "./status.ts";
import type { StreamStatusComment } from "./stream.ts";
import {
	advanceBindingAfterPiTurn,
	createGeminiWebChatBridge,
	WEB_CHAT_BINDING_CUSTOM_TYPE,
	type WebChatBindingEntry,
} from "./web-chats.ts";

const STATUS_KEY = "gemini-web";
const WIDGET_KEY = "gemini-web-status";
const STATUS_POLL_MS = 4_000;
const FIRST_POLL_DELAY_MS = 1_500;
const MAX_POLL_BACKOFF_MS = 30_000;
const MAX_POST_STREAM_ERRORS = 5;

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

function findWebBindingEntry(ctx: ExtensionContext | undefined): WebChatBindingEntry | null {
	try {
		const branch = ctx?.sessionManager?.getBranch?.();
		if (!Array.isArray(branch)) return null;
		for (let i = branch.length - 1; i >= 0; i--) {
			const entry = branch[i] as { type?: string; customType?: string; data?: unknown };
			if (entry?.type !== "custom" || entry.customType !== WEB_CHAT_BINDING_CUSTOM_TYPE) continue;
			const data = entry.data;
			if (!data || typeof data !== "object" || Array.isArray(data)) continue;
			const rec = data as Record<string, unknown>;
			const cid = typeof rec.cid === "string" ? rec.cid.trim() : "";
			const sessionId = typeof rec.sessionId === "string" ? rec.sessionId.trim() : "";
			if (!cid || !sessionId) continue;
			const account =
				typeof rec.account === "number" && Number.isFinite(rec.account) ? Math.max(0, Math.floor(rec.account)) : 0;
			return {
				cid,
				account,
				sessionId,
				inProgressOnOpen: Boolean(rec.inProgressOnOpen),
			};
		}
	} catch {}
	return null;
}

function findLatestSessionId(ctx: ExtensionContext | undefined): string {
	try {
		const branch = ctx?.sessionManager?.getBranch?.();
		if (Array.isArray(branch)) {
			for (let i = branch.length - 1; i >= 0; i--) {
				const entry = branch[i] as {
					type?: string;
					message?: { role?: string; provider?: string; responseId?: string };
				};
				if (entry?.type !== "message" || entry.message?.role !== "assistant") continue;
				if (entry.message.provider !== PROVIDER) continue;
				const parsed = parseAnchor(entry.message.responseId);
				if (parsed?.sessionId) return parsed.sessionId;
			}
		}
	} catch {}
	return findWebBindingEntry(ctx)?.sessionId ?? "";
}

export interface GeminiWebExtensionOptions {
	pollIntervalMs?: number;
	firstPollDelayMs?: number;
}

export default function geminiWebExtension(pi: ExtensionAPI, extOpts?: GeminiWebExtensionOptions) {
	const pollIntervalMs = extOpts?.pollIntervalMs ?? STATUS_POLL_MS;
	const firstPollDelayMs = extOpts?.firstPollDelayMs ?? FIRST_POLL_DELAY_MS;
	const agentDir = getAgentDir();
	let config: GeminiWebConfig = readConfig(agentDir);
	let resetNonce = 0;
	let currentModels: GeminiWebModel[] = buildFallbackTasksModels(safeResolveServerUrl(config));
	let publishedKey = "";
	let refreshGen = 0;

	let disposed = false;
	let latestCtx: ExtensionContext | undefined;
	let uiState: GeminiWebUiState = createIdleUiState();
	let pollGen = 0;
	let pollTimer: ReturnType<typeof setTimeout> | null = null;
	let elapsedTimer: ReturnType<typeof setInterval> | null = null;
	let inFlightAbort: AbortController | null = null;
	let pollInFlight = false;
	let parkedInMux = false;
	let activeBaseUrl = "";
	let activeApiKey: string | undefined;
	let postStreamBaseline: { turnsCount: number; latestRid: string } | null = null;
	let lastWidgetKey = "";
	let lastWorkingMsg: string | undefined;
	let lastFooterBadge = "";
	let lastEmittedBusy: boolean | null = null;
	let unsubFooterSlot: (() => void) | null = null;
	let unsubMuxParked: (() => void) | null = null;
	let unsubChatBridge: (() => void) | null = null;

	const emitRemoteBusy = (busy: boolean, settled = false) => {
		if (lastEmittedBusy === busy && !settled) return;
		lastEmittedBusy = busy;
		try {
			pi.events?.emit?.("gemini-web:busy", { busy, settled });
		} catch {}
	};

	const clearPollTimer = () => {
		if (pollTimer) {
			clearTimeout(pollTimer);
			pollTimer = null;
		}
	};

	const clearElapsedTimer = () => {
		if (elapsedTimer) {
			clearInterval(elapsedTimer);
			elapsedTimer = null;
		}
	};

	const abortInFlight = () => {
		if (inFlightAbort) {
			inFlightAbort.abort();
			inFlightAbort = null;
		}
		pollInFlight = false;
	};

	const stopAllPolling = () => {
		pollGen += 1;
		clearPollTimer();
		clearElapsedTimer();
		abortInFlight();
	};

	const syncElapsedTimer = () => {
		const needsTick = !disposed && !parkedInMux && (uiState.streamActive || uiState.remoteRunning);
		if (!needsTick) {
			clearElapsedTimer();
			return;
		}
		if (elapsedTimer) return;
		elapsedTimer = setInterval(() => {
			if (disposed || parkedInMux || (!uiState.streamActive && !uiState.remoteRunning)) {
				clearElapsedTimer();
				return;
			}
			renderLiveUi(latestCtx);
		}, 1_000);
		elapsedTimer.unref?.();
	};

	const renderLiveUi = (ctx: ExtensionContext | undefined = latestCtx) => {
		const isSelected = selected(ctx);
		const showWidget =
			!disposed && (uiState.streamActive || uiState.remoteRunning) && (isSelected || uiState.manualWatch);
		const tui = getActiveTui();
		const maxWidth = Math.max(40, (tui?.terminal?.columns ?? 100) - 4);
		const nextLines = showWidget ? formatStatusWidgetLines(uiState, maxWidth) : undefined;
		const nextWidgetKey = nextLines ? nextLines.join("\n") : "";

		if (ctx?.hasUI && typeof ctx.ui?.setWidget === "function" && nextWidgetKey !== lastWidgetKey) {
			lastWidgetKey = nextWidgetKey;
			ctx.ui.setWidget(WIDGET_KEY, nextLines, { placement: "aboveEditor" });
		} else if (!showWidget) {
			lastWidgetKey = "";
		}

		if (ctx?.hasUI && typeof ctx.ui?.setWorkingMessage === "function") {
			const nextWorking = uiState.streamActive ? formatWorkingLine(uiState) : undefined;
			if (nextWorking !== lastWorkingMsg) {
				lastWorkingMsg = nextWorking;
				ctx.ui.setWorkingMessage(nextWorking);
			}
		}

		const nextBadge = isSelected ? formatFooterBadge(uiState) : "";
		if (nextBadge !== lastFooterBadge) {
			lastFooterBadge = nextBadge;
			if (ctx?.hasUI) {
				ctx.ui?.setStatus?.(STATUS_KEY, nextBadge || undefined);
			}
			tui?.requestRender();
		} else if (nextLines && tui) {
			tui.requestRender();
		}
		syncElapsedTimer();
	};

	const ensureFooterSlot = () => {
		if (unsubFooterSlot) return;
		unsubFooterSlot = registerFooterSlot({
			id: "gemini-web:status",
			side: "left",
			priority: 20,
			render: ({ snapshot, theme }) => {
				if (snapshot.provider !== PROVIDER) return "";
				const active = uiState.streamActive || uiState.remoteRunning;
				return theme.fg(active ? "warning" : "dim", formatFooterBadge(uiState));
			},
		});
	};

	const computeNextPollDelay = (consecutiveErrors: number): number => {
		if (consecutiveErrors <= 0) return pollIntervalMs;
		return Math.min(MAX_POLL_BACKOFF_MS, pollIntervalMs * 2 ** Math.min(3, consecutiveErrors));
	};

	const scheduleNextPoll = (delayMs: number) => {
		clearPollTimer();
		if (disposed || parkedInMux) return;
		if (!uiState.streamActive && !uiState.remoteRunning) return;
		if (!uiState.cid && !uiState.sessionId) return;
		const scheduledGen = pollGen;
		pollTimer = setTimeout(() => {
			pollTimer = null;
			if (disposed || parkedInMux || scheduledGen !== pollGen) return;
			void pollStatusOnce({ scheduleFollowUp: true });
		}, delayMs);
		pollTimer.unref?.();
	};

	const resolvePollAuth = async (): Promise<{ baseUrl: string; apiKey?: string }> => {
		const baseUrl = activeBaseUrl || safeResolveServerUrl(config);
		const apiKey = activeApiKey ?? (await resolveProviderApiKey(latestCtx));
		activeBaseUrl = baseUrl;
		activeApiKey = apiKey;
		return { baseUrl, apiKey };
	};

	const settleRemoteIdle = (
		opts: { notifyIfNewTurn?: boolean; latestTurnsCount?: number; latestRid?: string; headline?: string } = {},
	) => {
		const baseline = postStreamBaseline;
		const shouldNotify =
			Boolean(opts.notifyIfNewTurn && baseline) &&
			((typeof opts.latestTurnsCount === "number" && opts.latestTurnsCount > (baseline?.turnsCount ?? 0)) ||
				Boolean(opts.latestRid && opts.latestRid !== baseline?.latestRid));
		const finishedHeadline = opts.headline || uiState.headline;
		const finishedCid = uiState.cid;
		postStreamBaseline = null;
		uiState = {
			...createIdleUiState(),
			cid: finishedCid,
			sessionId: uiState.sessionId,
		};
		stopAllPolling();
		renderLiveUi(latestCtx);
		emitRemoteBusy(false, true);
		if (shouldNotify && latestCtx?.hasUI) {
			const suffix = finishedHeadline ? ` (${previewText(finishedHeadline, 60)})` : "";
			latestCtx.ui?.notify?.(`Gemini Web background task finished${suffix}.`, "info");
		}
	};

	const pollStatusOnce = async ({
		scheduleFollowUp = true,
		queryOverride,
	}: {
		scheduleFollowUp?: boolean;
		queryOverride?: { cid?: string; sessionId?: string };
	} = {}) => {
		if (disposed || pollInFlight) return;
		const queryCid = queryOverride?.cid ?? uiState.cid;
		const querySessionId = queryOverride?.sessionId ?? uiState.sessionId;
		if (!queryCid && !querySessionId) return;

		const myGen = pollGen;
		const controller = new AbortController();
		inFlightAbort = controller;
		pollInFlight = true;

		let res: Awaited<ReturnType<typeof fetchChatLiveStatus>>;
		try {
			const { baseUrl, apiKey } = await resolvePollAuth();
			if (disposed || myGen !== pollGen) return;
			res = await fetchChatLiveStatus(
				baseUrl,
				{ cid: queryCid || undefined, sessionId: querySessionId || undefined, limit: 6 },
				{ apiKey, signal: controller.signal },
			);
		} finally {
			if (inFlightAbort === controller) {
				inFlightAbort = null;
			}
			pollInFlight = false;
		}

		if (disposed || myGen !== pollGen || controller.signal.aborted) return;

		if (!res.ok) {
			const nextErrCount = uiState.consecutiveErrors + 1;
			uiState = {
				...uiState,
				consecutiveErrors: nextErrCount,
				pollError: res.error,
			};
			if (!uiState.streamActive && !uiState.remoteRunning) {
				stopAllPolling();
				renderLiveUi(latestCtx);
				emitRemoteBusy(false);
				return;
			}
			if (!uiState.streamActive && uiState.remoteRunning && nextErrCount >= MAX_POST_STREAM_ERRORS) {
				settleRemoteIdle({ notifyIfNewTurn: false });
				return;
			}
			renderLiveUi(latestCtx);
			if (scheduleFollowUp) {
				scheduleNextPoll(computeNextPollDelay(nextErrCount));
			}
			return;
		}

		const remote = res.status;
		const wasRemoteRunning = uiState.remoteRunning;
		uiState = applyRemoteStatus(uiState, remote);

		if (remote.running) {
			if (!uiState.streamActive && !postStreamBaseline) {
				postStreamBaseline = { turnsCount: remote.turnsCount, latestRid: remote.latestRid };
			}
			if (!uiState.streamActive) {
				emitRemoteBusy(true);
			}
			renderLiveUi(latestCtx);
			if (scheduleFollowUp) {
				scheduleNextPoll(pollIntervalMs);
			}
			return;
		}

		if (uiState.streamActive) {
			renderLiveUi(latestCtx);
			if (scheduleFollowUp) {
				scheduleNextPoll(pollIntervalMs);
			}
			return;
		}

		if (wasRemoteRunning || uiState.manualWatch) {
			settleRemoteIdle({
				notifyIfNewTurn: wasRemoteRunning,
				latestTurnsCount: remote.turnsCount,
				latestRid: remote.latestRid,
				headline: remote.headline,
			});
			return;
		}

		stopAllPolling();
		uiState = {
			...createIdleUiState(),
			cid: remote.cid || uiState.cid,
			sessionId: uiState.sessionId,
		};
		renderLiveUi(latestCtx);
		emitRemoteBusy(false);
	};

	const handleStatusComment = (comment: StreamStatusComment) => {
		if (disposed) return;
		const prevCid = uiState.cid;
		const nextCid = comment.cid || uiState.cid;
		const nextPhase =
			uiState.subagentsRunning > 0
				? "subagents"
				: comment.phase && comment.phase !== "idle"
					? comment.phase
					: uiState.phase;
		if (nextCid === uiState.cid && nextPhase === uiState.phase) return;
		uiState = {
			...uiState,
			cid: nextCid,
			phase: nextPhase,
		};
		renderLiveUi(latestCtx);
		if (!prevCid && nextCid && !parkedInMux && !pollInFlight) {
			clearPollTimer();
			void pollStatusOnce({ scheduleFollowUp: true });
		}
	};

	const streamHandler = createTasksStreamHandler({
		getConfig: () => config,
		getFingerprint: () => configFingerprint(config, resetNonce),
		getSeedSessionId: () => findWebBindingEntry(latestCtx)?.sessionId,
		onTurnStart: ({ sessionId, baseUrl, apiKey }) => {
			if (disposed) return;
			stopAllPolling();
			postStreamBaseline = null;
			activeBaseUrl = baseUrl;
			activeApiKey = apiKey;
			uiState = {
				...createIdleUiState(),
				streamActive: true,
				sessionId,
				phase: "connecting",
				startedAtMs: Date.now(),
			};
			renderLiveUi(latestCtx);
			scheduleNextPoll(firstPollDelayMs);
		},
		onStatusComment: handleStatusComment,
		onThinkingDelta: (delta) => {
			if (disposed) return;
			const line = extractLatestLine(delta);
			const nextPhase =
				uiState.subagentsRunning > 0 ? "subagents" : uiState.phase === "connecting" ? "thinking" : uiState.phase;
			uiState = {
				...uiState,
				phase: nextPhase,
				latestThoughtLine: line || uiState.latestThoughtLine,
				lastUpdatedAtMs: Date.now(),
			};
			renderLiveUi(latestCtx);
		},
		onTextDelta: () => {
			if (disposed) return;
			if (uiState.subagentsRunning > 0 || uiState.phase === "streaming") return;
			uiState = {
				...uiState,
				phase: "streaming",
				lastUpdatedAtMs: Date.now(),
			};
			renderLiveUi(latestCtx);
		},
		onTurnEnd: ({ sessionId, outcome }) => {
			if (disposed) return;
			if (outcome === "done") {
				try {
					advanceBindingAfterPiTurn(getAgentDir(), sessionId, { latestRid: uiState.latestRid });
				} catch {}
			}
			uiState = {
				...uiState,
				streamActive: false,
			};
			if (outcome === "aborted") {
				postStreamBaseline = null;
				stopAllPolling();
				uiState = {
					...createIdleUiState(),
					cid: uiState.cid,
					sessionId: uiState.sessionId,
				};
				renderLiveUi(latestCtx);
				emitRemoteBusy(false);
				return;
			}
			if (outcome === "error" && !uiState.cid) {
				postStreamBaseline = null;
				stopAllPolling();
				uiState = {
					...createIdleUiState(),
					sessionId: uiState.sessionId,
				};
				renderLiveUi(latestCtx);
				emitRemoteBusy(false);
				return;
			}
			if (!uiState.cid && !uiState.sessionId) {
				stopAllPolling();
				renderLiveUi(latestCtx);
				emitRemoteBusy(false);
				return;
			}
			postStreamBaseline =
				uiState.turnsCount > 0 || uiState.latestRid
					? { turnsCount: uiState.turnsCount, latestRid: uiState.latestRid }
					: null;
			renderLiveUi(latestCtx);
			clearPollTimer();
			abortInFlight();
			pollGen += 1;
			void pollStatusOnce({ scheduleFollowUp: true });
		},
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
		activeBaseUrl = baseUrl;
		activeApiKey = apiKey;
		const result = await fetchTasksModels(baseUrl, { apiKey });
		if (gen === refreshGen) {
			currentModels = result.models;
			publishProvider();
		}
		return result;
	};

	const updateStatus = (ctx: ExtensionContext | undefined) => {
		if (!ctx?.hasUI) return;
		const badge = selected(ctx) ? formatFooterBadge(uiState) : undefined;
		lastFooterBadge = badge ?? "";
		ctx.ui.setStatus(STATUS_KEY, badge);
	};

	const isExplicitlyConfigured = (): boolean => {
		return Boolean(config.serverUrl.trim() || process.env.GEMINI_SERVER_URL?.trim());
	};

	const ensureChatBridge = () => {
		if (unsubChatBridge) return;
		const bridge = createGeminiWebChatBridge({
			getAgentDir: () => getAgentDir(),
			getBaseUrl: () => safeResolveServerUrl(config),
			getApiKey: () => resolveProviderApiKey(latestCtx),
			getFingerprint: () => `${configFingerprint(config)}#${resetNonce}`,
		});
		unsubChatBridge = registerGeminiWebChatBridge(bridge);
	};

	const probeBranchSessionStatus = (ctx: ExtensionContext | undefined) => {
		if (disposed || process.env.PI_OFFLINE === "1") return;
		const binding = findWebBindingEntry(ctx);
		if (!selected(ctx) && !binding?.inProgressOnOpen) return;
		const anchorSessionId = binding?.sessionId || findLatestSessionId(ctx);
		const queryCid = binding?.inProgressOnOpen ? binding.cid : "";
		if (!anchorSessionId && !queryCid) return;
		uiState = {
			...createIdleUiState(),
			cid: queryCid,
			sessionId: anchorSessionId,
			startedAtMs: Date.now(),
		};
		void pollStatusOnce({
			scheduleFollowUp: true,
			queryOverride: { cid: queryCid || undefined, sessionId: anchorSessionId || undefined },
		});
	};

	const ensureMuxParkedSub = () => {
		if (unsubMuxParked) return;
		unsubMuxParked =
			pi.events?.on?.("mux:parked", (data) => {
				const rec = data as { parked?: unknown } | undefined;
				const nextParked = Boolean(rec?.parked);
				if (nextParked === parkedInMux) return;
				parkedInMux = nextParked;
				if (parkedInMux) {
					clearPollTimer();
					clearElapsedTimer();
					abortInFlight();
				} else if (!disposed && (uiState.streamActive || uiState.remoteRunning)) {
					syncElapsedTimer();
					void pollStatusOnce({ scheduleFollowUp: true });
				}
			}) ?? null;
	};

	ensureFooterSlot();
	ensureChatBridge();
	ensureMuxParkedSub();
	publishProvider();

	pi.on("session_start", (_event, ctx) => {
		disposed = false;
		latestCtx = ctx;
		ensureFooterSlot();
		ensureChatBridge();
		ensureMuxParkedSub();
		stopAllPolling();
		postStreamBaseline = null;
		uiState = createIdleUiState();
		emitRemoteBusy(false);
		renderLiveUi(ctx);
		updateStatus(ctx);
		if (process.env.PI_OFFLINE !== "1" && (selected(ctx) || isExplicitlyConfigured())) {
			void refreshCatalog(ctx).catch(() => {});
		}
		probeBranchSessionStatus(ctx);
	});

	pi.on("session_tree", (_event, ctx) => {
		latestCtx = ctx;
		stopAllPolling();
		postStreamBaseline = null;
		uiState = createIdleUiState();
		emitRemoteBusy(false);
		renderLiveUi(ctx);
		probeBranchSessionStatus(ctx);
	});

	pi.on("model_select", (_event, ctx) => {
		latestCtx = ctx;
		if (!selected(ctx) && !uiState.remoteRunning) {
			stopAllPolling();
		}
		renderLiveUi(ctx);
		updateStatus(ctx);
	});

	pi.on("session_shutdown", (_event, ctx) => {
		disposed = true;
		stopAllPolling();
		postStreamBaseline = null;
		uiState = createIdleUiState();
		emitRemoteBusy(false);
		const targetCtx = ctx ?? latestCtx;
		if (targetCtx?.hasUI) {
			targetCtx.ui?.setWidget?.(WIDGET_KEY, undefined);
			targetCtx.ui?.setWorkingMessage?.(undefined);
			targetCtx.ui?.setStatus?.(STATUS_KEY, undefined);
		}
		unsubFooterSlot?.();
		unsubFooterSlot = null;
		unsubChatBridge?.();
		unsubChatBridge = null;
		unsubMuxParked?.();
		unsubMuxParked = null;
		latestCtx = undefined;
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

	pi.registerCommand("gemini-web-status", {
		description: "Check or watch live Gemini Web running status (/gemini-web-status [cid-or-url | off])",
		handler: async (args, ctx) => {
			latestCtx = ctx;
			const rawArg = (args ?? "").trim();
			const lowerArg = rawArg.toLowerCase();
			if (lowerArg === "off" || lowerArg === "stop") {
				postStreamBaseline = null;
				stopAllPolling();
				uiState = createIdleUiState();
				renderLiveUi(ctx);
				emitRemoteBusy(false);
				ctx.ui.notify("Stopped Gemini Web status watch.", "info");
				return;
			}

			let baseUrl: string;
			try {
				baseUrl = resolveServerUrl(config);
			} catch (err) {
				ctx.ui.notify(err instanceof Error ? err.message : String(err), "warning");
				return;
			}
			const apiKey = await resolveProviderApiKey(ctx);
			activeBaseUrl = baseUrl;
			activeApiKey = apiKey;

			const queryCid = rawArg || uiState.cid;
			const querySessionId = rawArg ? "" : uiState.sessionId || findLatestSessionId(ctx);
			if (!queryCid && !querySessionId) {
				ctx.ui.notify("No active Gemini Web session or chat ID found.", "info");
				return;
			}

			const res = await fetchChatLiveStatus(
				baseUrl,
				{ cid: queryCid || undefined, sessionId: querySessionId || undefined, limit: 6 },
				{ apiKey },
			);
			if (!res.ok) {
				ctx.ui.notify(`Gemini Web status check failed: ${res.error}`, "warning");
				return;
			}

			const remote = res.status;
			ctx.ui.notify(formatStatusNotification(remote), "info");
			if (remote.running) {
				stopAllPolling();
				uiState = applyRemoteStatus(
					{
						...createIdleUiState(),
						manualWatch: Boolean(rawArg),
						cid: remote.cid || queryCid,
						sessionId: querySessionId,
						startedAtMs: uiState.startedAtMs || Date.now(),
					},
					remote,
				);
				postStreamBaseline = { turnsCount: remote.turnsCount, latestRid: remote.latestRid };
				emitRemoteBusy(true);
				renderLiveUi(ctx);
				scheduleNextPoll(pollIntervalMs);
			} else if (!uiState.streamActive) {
				postStreamBaseline = null;
				stopAllPolling();
				uiState = { ...createIdleUiState(), cid: remote.cid || queryCid, sessionId: querySessionId };
				renderLiveUi(ctx);
				emitRemoteBusy(false);
			}
		},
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
