import type { Api, AssistantMessage, Model } from "@earendil-works/pi-ai";
import { type ExtensionAPI, type ExtensionContext, getAgentDir } from "@earendil-works/pi-coding-agent";
import { Box, Container, Text } from "@earendil-works/pi-tui";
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
import {
	anchorsMateriallyEqual,
	appendBoundedUnique,
	formatRecoveryWarning,
	type GeminiWebRunAnchor,
	hashText,
	MAX_RECONCILED_HASHES,
	MAX_RECONCILED_RIDS,
	MAX_WARNED_KEYS,
	normalizeTextForHash,
	planTrackerRecovery,
	planTranscriptRecovery,
	type RecoveryReason,
	recoveryWarningKey,
	sanitizeRunAnchor,
} from "./recovery.ts";
import {
	formatAnchor,
	isRecoveredGeminiWebMessage,
	parseAnchor,
	RECOVERED_CUSTOM_TYPE,
	type TranscriptMessageLike,
} from "./session.ts";
import {
	applyRemoteStatus,
	type BackendFetchFailureKind,
	createIdleUiState,
	extractLatestLine,
	type FetchLiveStatusResult,
	fetchChatLiveStatus,
	fetchChatTranscript,
	fetchRequestOutput,
	formatFooterBadge,
	formatStatusNotification,
	formatStatusWidgetLines,
	formatWorkingLine,
	type GeminiWebTrackedRequest,
	type GeminiWebUiState,
	isTrackedRequestActive,
	resolveBackendRequest,
} from "./status.ts";
import type { RequestMetaInfo, StreamStatusComment } from "./stream.ts";
import {
	extractRecoveredContentText,
	GeminiWebActionBar,
	type GeminiWebActionId,
	renderRecoveredGeminiWebMessage,
} from "./ui.ts";
import type { WebChatBindingEntry } from "./web-chats.ts";

const WEB_CHAT_BINDING_CUSTOM_TYPE = "gemini-web:web-binding";
const STATUS_KEY = "gemini-web";
const WIDGET_KEY = "gemini-web-status";
const ACTION_BAR_WIDGET_KEY = "gemini-web-actions";
const ACTION_BAR_SHORTCUT = "alt+r";
const RUN_ANCHOR_CUSTOM_TYPE = "gemini-web:run";
const RECOVERY_WARNING_CUSTOM_TYPE = "gemini-web:recovery-warning";
const STATUS_POLL_MS = 4_000;

let commandsModulePromise: Promise<typeof import("./commands.ts")> | null = null;
const loadCommandsModule = (): Promise<typeof import("./commands.ts")> => {
	if (!commandsModulePromise) {
		commandsModulePromise = import("./commands.ts").catch((err) => {
			commandsModulePromise = null;
			throw err;
		});
	}
	return commandsModulePromise;
};

let webChatsModulePromise: Promise<typeof import("./web-chats.ts")> | null = null;
const loadWebChatsModule = (): Promise<typeof import("./web-chats.ts")> => {
	if (!webChatsModulePromise) {
		webChatsModulePromise = import("./web-chats.ts").catch((err) => {
			webChatsModulePromise = null;
			throw err;
		});
	}
	return webChatsModulePromise;
};
const PARKED_STATUS_POLL_MS = 15_000;
const FIRST_POLL_DELAY_MS = 1_500;
const MAX_POLL_BACKOFF_MS = 30_000;
const MAX_POST_STREAM_ERRORS = 5;

export const selected = (ctx: ExtensionContext | undefined): boolean => ctx?.model?.provider === PROVIDER;

type ReconcileTriggerReason = "settle" | "session-start" | "tree" | "unpark" | "manual";

interface ReconcileRequest {
	ctx: ExtensionContext | undefined;
	reason: ReconcileTriggerReason;
	forceWarn?: boolean;
	notifyResult?: boolean;
	preFetchedStatus?: FetchLiveStatusResult;
	wasRemoteRunning?: boolean;
}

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

function readBranchEntries(ctx: ExtensionContext | undefined): unknown[] {
	try {
		const sm = ctx?.sessionManager as
			| {
					getBranch?: () => unknown[];
					getEntries?: () => unknown[];
			  }
			| undefined;
		if (!sm) return [];
		if (typeof sm.getBranch === "function") {
			const branch = sm.getBranch();
			return Array.isArray(branch) ? branch : [];
		}
		if (typeof sm.getEntries === "function") {
			const entries = sm.getEntries();
			return Array.isArray(entries) ? entries : [];
		}
	} catch {}
	return [];
}

function hasConversationTurns(entries: readonly unknown[]): boolean {
	for (const raw of entries) {
		const entry = raw as
			| {
					type?: string;
					customType?: string;
					message?: { role?: string; customType?: string };
			  }
			| undefined;
		if (!entry) continue;
		if (entry.type === "custom_message" && entry.customType === RECOVERED_CUSTOM_TYPE) {
			return true;
		}
		if (entry.type === "message" && entry.message) {
			const role = entry.message.role;
			if (role === "user" || role === "assistant") {
				return true;
			}
			if (role === "custom" && entry.message.customType === RECOVERED_CUSTOM_TYPE) {
				return true;
			}
		}
	}
	return false;
}

function extractContentText(content: unknown): string {
	return extractRecoveredContentText(content);
}

function findWebBindingEntry(ctx: ExtensionContext | undefined): WebChatBindingEntry | null {
	try {
		const branch = readBranchEntries(ctx);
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

function withBindingCid(anchor: GeminiWebRunAnchor, binding: WebChatBindingEntry | null): GeminiWebRunAnchor {
	if (!anchor.cid && binding?.cid && (!anchor.sessionId || anchor.sessionId === binding.sessionId)) {
		return { ...anchor, cid: binding.cid };
	}
	return anchor;
}

function restoreBranchAnchor(ctx: ExtensionContext | undefined): {
	anchor: GeminiWebRunAnchor | null;
	persisted: GeminiWebRunAnchor | null;
} {
	const entries = readBranchEntries(ctx);
	const binding = findWebBindingEntry(ctx);
	for (let i = entries.length - 1; i >= 0; i--) {
		const entry = entries[i] as { type?: string; customType?: string; data?: unknown } | undefined;
		if (entry?.type !== "custom" || entry.customType !== RUN_ANCHOR_CUSTOM_TYPE) continue;
		const parsed = sanitizeRunAnchor(entry.data);
		if (parsed) {
			return { anchor: withBindingCid(parsed, binding), persisted: parsed };
		}
	}

	for (let i = entries.length - 1; i >= 0; i--) {
		const entry = entries[i] as {
			type?: string;
			customType?: string;
			details?: unknown;
			message?: {
				role?: string;
				provider?: string;
				responseId?: string;
				customType?: string;
				details?: unknown;
			};
		};
		if (entry?.type === "message" && entry.message?.role === "assistant" && entry.message.provider === PROVIDER) {
			const parsed = parseAnchor(entry.message.responseId);
			if (parsed?.sessionId) {
				return {
					anchor: withBindingCid(
						{
							version: 1,
							sessionId: parsed.sessionId,
							turn: parsed.turn,
							configFingerprint: parsed.configFingerprint,
							updatedAt: 0,
						},
						binding,
					),
					persisted: null,
				};
			}
		}
		const recDetails =
			entry?.type === "custom_message" && entry.customType === RECOVERED_CUSTOM_TYPE
				? entry.details
				: entry?.type === "message" &&
						entry.message?.role === "custom" &&
						entry.message.customType === RECOVERED_CUSTOM_TYPE
					? entry.message.details
					: undefined;
		if (recDetails && typeof recDetails === "object" && !Array.isArray(recDetails)) {
			const det = recDetails as Record<string, unknown>;
			const parsed = typeof det.anchor === "string" ? parseAnchor(det.anchor) : undefined;
			const sid = parsed?.sessionId || (typeof det.sessionId === "string" ? det.sessionId.trim() : "");
			if (sid) {
				return {
					anchor: withBindingCid(
						{
							version: 1,
							sessionId: sid,
							...(parsed?.turn ? { turn: parsed.turn } : {}),
							...(parsed?.configFingerprint ? { configFingerprint: parsed.configFingerprint } : {}),
							...(typeof det.cid === "string" && det.cid.trim() ? { cid: det.cid.trim() } : {}),
							updatedAt: 0,
						},
						binding,
					),
					persisted: null,
				};
			}
		}
	}

	return { anchor: null, persisted: null };
}

function findLatestSessionId(ctx: ExtensionContext | undefined): string {
	return restoreBranchAnchor(ctx).anchor?.sessionId || findWebBindingEntry(ctx)?.sessionId || "";
}

function extractBranchLocalAssistantState(
	ctx: ExtensionContext | undefined,
	targetSessionId: string,
	streamUnfinished: boolean,
	lastUnfinishedStreamText: string,
): string[] {
	const entries = readBranchEntries(ctx);
	const texts: string[] = [];
	let currentThreadSessionId = "";

	let lastPartialCandidate: { index: number; text: string; sessionId: string } | null = null;
	let lastCompletedOrUserIndex = -1;

	for (let i = 0; i < entries.length; i++) {
		const entry = entries[i] as
			| {
					type?: string;
					customType?: string;
					content?: unknown;
					details?: unknown;
					data?: unknown;
					message?: {
						role?: string;
						provider?: string;
						responseId?: string;
						stopReason?: string;
						customType?: string;
						content?: unknown;
						details?: unknown;
					};
			  }
			| undefined;
		if (!entry) continue;

		if (entry.type === "custom" && entry.customType === RUN_ANCHOR_CUSTOM_TYPE) {
			const parsedAnchor = sanitizeRunAnchor(entry.data);
			if (parsedAnchor?.sessionId) {
				currentThreadSessionId = parsedAnchor.sessionId;
			}
			continue;
		}

		const isCustomRecoveredEntry = entry.type === "custom_message" && entry.customType === RECOVERED_CUSTOM_TYPE;
		const isMessageRecoveredEntry =
			entry.type === "message" &&
			entry.message?.role === "custom" &&
			entry.message.customType === RECOVERED_CUSTOM_TYPE;

		if (isCustomRecoveredEntry || isMessageRecoveredEntry) {
			const rawDetails = isCustomRecoveredEntry ? entry.details : entry.message?.details;
			const rawContent = isCustomRecoveredEntry ? entry.content : entry.message?.content;
			const det =
				rawDetails && typeof rawDetails === "object" && !Array.isArray(rawDetails)
					? (rawDetails as Record<string, unknown>)
					: undefined;
			const parsed = typeof det?.anchor === "string" ? parseAnchor(det.anchor) : undefined;
			const msgSid =
				parsed?.sessionId ||
				(typeof det?.sessionId === "string" && det.sessionId.trim() ? det.sessionId.trim() : "") ||
				currentThreadSessionId;
			if (msgSid) currentThreadSessionId = msgSid;
			lastCompletedOrUserIndex = i;
			if (det?.role === "user") {
				continue;
			}
			if (!targetSessionId || !msgSid || msgSid === targetSessionId) {
				const text = extractContentText(rawContent);
				if (normalizeTextForHash(text).length > 0) {
					texts.push(text);
				}
			}
			continue;
		}

		if (entry.type !== "message" || !entry.message) continue;
		const msg = entry.message;

		if (msg.role === "user") {
			lastCompletedOrUserIndex = i;
			continue;
		}

		if (msg.role !== "assistant" || msg.provider !== PROVIDER) continue;
		const parsed = parseAnchor(msg.responseId);
		if (parsed?.sessionId) {
			currentThreadSessionId = parsed.sessionId;
		}
		const msgSid = parsed?.sessionId || currentThreadSessionId;
		if (msg.stopReason === "aborted") {
			continue;
		}

		const text = extractContentText(msg.content);
		if (msg.stopReason === "error" || msg.stopReason === "pending") {
			if (streamUnfinished && normalizeTextForHash(text).length > 0) {
				lastPartialCandidate = { index: i, text, sessionId: msgSid };
			}
			continue;
		}

		lastCompletedOrUserIndex = i;
		if (!targetSessionId || !msgSid || msgSid === targetSessionId) {
			if (normalizeTextForHash(text).length > 0) {
				texts.push(text);
			}
		}
	}

	if (
		streamUnfinished &&
		lastPartialCandidate &&
		lastPartialCandidate.index > lastCompletedOrUserIndex &&
		(!targetSessionId || !lastPartialCandidate.sessionId || lastPartialCandidate.sessionId === targetSessionId)
	) {
		texts.push(lastPartialCandidate.text);
	}

	if (streamUnfinished && normalizeTextForHash(lastUnfinishedStreamText).length > 0) {
		const lastExisting = texts[texts.length - 1];
		if (!lastExisting || hashText(lastExisting) !== hashText(lastUnfinishedStreamText)) {
			texts.push(lastUnfinishedStreamText);
		}
	}

	return texts;
}

function extractTrailingPendingLocalUserText(ctx: ExtensionContext | undefined): string {
	const entries = readBranchEntries(ctx);
	for (let i = entries.length - 1; i >= 0; i--) {
		const entry = entries[i] as
			| {
					type?: string;
					customType?: string;
					content?: unknown;
					details?: unknown;
					message?: {
						role?: string;
						stopReason?: string;
						customType?: string;
						content?: unknown;
						details?: unknown;
					};
			  }
			| undefined;
		if (!entry) continue;
		if (entry.type === "custom_message" && entry.customType === RECOVERED_CUSTOM_TYPE) {
			const det =
				entry.details && typeof entry.details === "object" && !Array.isArray(entry.details)
					? (entry.details as Record<string, unknown>)
					: undefined;
			return det?.role === "user" ? extractContentText(entry.content).trim() : "";
		}
		if (entry.type !== "message" || !entry.message) continue;
		const msg = entry.message;
		if (msg.role === "custom" && msg.customType === RECOVERED_CUSTOM_TYPE) {
			const det =
				msg.details && typeof msg.details === "object" && !Array.isArray(msg.details)
					? (msg.details as Record<string, unknown>)
					: undefined;
			return det?.role === "user" ? extractContentText(msg.content).trim() : "";
		}
		if (msg.role === "user") {
			return extractContentText(msg.content).trim();
		}
		if (msg.role === "assistant") {
			if (msg.stopReason === "error" || msg.stopReason === "aborted") {
				continue;
			}
			return "";
		}
	}
	return "";
}

function noUsage(): AssistantMessage["usage"] {
	return {
		input: 0,
		output: 0,
		cacheRead: 0,
		cacheWrite: 0,
		totalTokens: 0,
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
	};
}

export interface GeminiWebExtensionOptions {
	pollIntervalMs?: number;
	firstPollDelayMs?: number;
	parkedPollIntervalMs?: number;
}

export default function geminiWebExtension(pi: ExtensionAPI, extOpts?: GeminiWebExtensionOptions) {
	const pollIntervalMs = extOpts?.pollIntervalMs ?? STATUS_POLL_MS;
	const firstPollDelayMs = extOpts?.firstPollDelayMs ?? FIRST_POLL_DELAY_MS;
	const parkedPollIntervalMs = extOpts?.parkedPollIntervalMs ?? PARKED_STATUS_POLL_MS;
	const agentDir = getAgentDir();
	let config: GeminiWebConfig = readConfig(agentDir);
	let resetNonce = 0;
	let currentModels: GeminiWebModel[] = buildFallbackTasksModels(safeResolveServerUrl(config));
	let publishedKey = "";
	let refreshGen = 0;

	let disposed = false;
	let latestCtx: ExtensionContext | undefined;
	let uiState: GeminiWebUiState = createIdleUiState();
	let branchGen = 0;
	let pollGen = 0;
	let pollTimer: ReturnType<typeof setTimeout> | null = null;
	let elapsedTimer: ReturnType<typeof setInterval> | null = null;
	let inFlightAbort: AbortController | null = null;
	let pollInFlight = false;
	let reconcileAbort: AbortController | null = null;
	let reconcileInFlight = false;
	let reconcileLoopPromise: Promise<void> | null = null;
	let activeReconcileGen = -1;
	let queuedReconcile: ReconcileRequest | null = null;
	let queuedReconcileGen = -1;
	let activeAnchor: GeminiWebRunAnchor | null = null;
	let lastPersistedAnchor: GeminiWebRunAnchor | null = null;
	let lastUnfinishedStreamText = "";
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
	let unsubReconcile: (() => void) | null = null;
	let unsubAction: (() => void) | null = null;
	let unsubChatBridge: (() => void) | null = null;
	let syncingInFlight = false;
	let actionBarComp: GeminiWebActionBar | null = null;
	let actionBarMountedCtx: ExtensionContext | null = null;
	let lastActionBarSig = "";
	let lastAdvancedAnchor = "";
	let revertingModelSelect = false;

	const notifyUi = (ctx: ExtensionContext | undefined, msg: string, level: "info" | "warning" | "error") => {
		if (ctx?.hasUI) {
			ctx.ui?.notify?.(msg, level);
		}
	};

	const emitRemoteBusy = (busy: boolean, settled = false) => {
		if (lastEmittedBusy === busy && !settled) return;
		lastEmittedBusy = busy;
		try {
			pi.events?.emit?.("gemini-web:busy", { busy, settled });
		} catch {}
	};

	const persistRunAnchor = (next: GeminiWebRunAnchor) => {
		const nextUpdatedAt = Math.max(Date.now(), (activeAnchor?.updatedAt ?? 0) + 1);
		const sanitized = sanitizeRunAnchor({ ...next, updatedAt: nextUpdatedAt });
		if (!sanitized) return;
		activeAnchor = sanitized;
		if (anchorsMateriallyEqual(lastPersistedAnchor, sanitized)) {
			return;
		}
		lastPersistedAnchor = sanitized;
		try {
			pi.appendEntry?.(RUN_ANCHOR_CUSTOM_TYPE, sanitized);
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

	const abortReconcile = () => {
		queuedReconcile = null;
		if (reconcileAbort) {
			reconcileAbort.abort();
			reconcileAbort = null;
		}
	};

	const stopStatusPolling = () => {
		pollGen += 1;
		clearPollTimer();
		clearElapsedTimer();
		abortInFlight();
	};

	const stopAllPolling = () => {
		stopStatusPolling();
		abortReconcile();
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

	const getActionBarState = () => {
		const hasChat = Boolean(
			uiState.cid ||
				activeAnchor?.cid ||
				activeAnchor?.sessionId ||
				activeAnchor?.requestId ||
				findWebBindingEntry(latestCtx)?.cid,
		);
		return {
			running: uiState.streamActive || uiState.remoteRunning,
			syncing: syncingInFlight,
			hasChat,
		};
	};

	const unmountActionBar = (ctx: ExtensionContext | undefined = actionBarMountedCtx ?? latestCtx) => {
		if (actionBarMountedCtx?.hasUI && typeof actionBarMountedCtx.ui?.setWidget === "function") {
			actionBarMountedCtx.ui.setWidget(ACTION_BAR_WIDGET_KEY, undefined);
		} else if (actionBarMountedCtx && ctx?.hasUI && typeof ctx.ui?.setWidget === "function") {
			ctx.ui.setWidget(ACTION_BAR_WIDGET_KEY, undefined);
		}
		actionBarMountedCtx = null;
		lastActionBarSig = "";
	};

	const syncActionBar = (ctx: ExtensionContext | undefined = latestCtx) => {
		const shouldMount =
			!disposed &&
			selected(ctx) &&
			Boolean(ctx?.hasUI && ctx.mode === "tui" && typeof ctx.ui?.setWidget === "function");
		if (!shouldMount || !ctx) {
			unmountActionBar(ctx);
			return;
		}
		if (!actionBarComp) {
			actionBarComp = new GeminiWebActionBar({
				getTheme: () => latestCtx?.ui?.theme,
				getState: getActionBarState,
				onAction: (action) => {
					void dispatchGeminiWebAction(action, latestCtx ?? ctx);
				},
			});
		}
		const st = getActionBarState();
		const sig = `${st.running ? 1 : 0}|${st.syncing ? 1 : 0}|${st.hasChat ? 1 : 0}`;
		if (actionBarMountedCtx !== ctx) {
			actionBarMountedCtx = ctx;
			lastActionBarSig = sig;
			actionBarComp.invalidate();
			ctx.ui.setWidget(ACTION_BAR_WIDGET_KEY, () => actionBarComp as GeminiWebActionBar, {
				placement: "aboveEditor",
			});
			return;
		}
		if (sig !== lastActionBarSig) {
			lastActionBarSig = sig;
			actionBarComp.invalidate();
			getActiveTui()?.requestRender();
		}
	};

	const renderLiveUi = (ctx: ExtensionContext | undefined = latestCtx) => {
		if (parkedInMux && (uiState.streamActive || uiState.remoteRunning)) {
			clearElapsedTimer();
			return;
		}
		syncActionBar(ctx);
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
		const base = parkedInMux ? parkedPollIntervalMs : pollIntervalMs;
		if (consecutiveErrors <= 0) return base;
		return Math.min(Math.max(MAX_POLL_BACKOFF_MS, base), base * 2 ** Math.min(3, consecutiveErrors));
	};

	const scheduleNextPoll = (delayMs: number) => {
		clearPollTimer();
		if (disposed) return;
		const hasActiveRun =
			uiState.streamActive ||
			uiState.remoteRunning ||
			(parkedInMux && Boolean(activeAnchor && !activeAnchor.aborted && activeAnchor.awaitingReconcile));
		if (!hasActiveRun) return;
		const hasIdentity = Boolean(
			uiState.cid || uiState.sessionId || activeAnchor?.cid || activeAnchor?.sessionId || activeAnchor?.requestId,
		);
		if (!hasIdentity) return;
		const effectiveDelay = parkedInMux ? Math.max(delayMs, parkedPollIntervalMs) : delayMs;
		const scheduledGen = pollGen;
		pollTimer = setTimeout(() => {
			pollTimer = null;
			if (disposed || scheduledGen !== pollGen) return;
			void pollStatusOnce({ scheduleFollowUp: true });
		}, effectiveDelay);
		pollTimer.unref?.();
	};

	const resolvePollAuth = async (
		ctx: ExtensionContext | undefined = latestCtx,
	): Promise<{ baseUrl: string; apiKey?: string }> => {
		const baseUrl = activeBaseUrl || safeResolveServerUrl(config);
		const apiKey = activeApiKey ?? (await resolveProviderApiKey(ctx));
		activeBaseUrl = baseUrl;
		activeApiKey = apiKey;
		return { baseUrl, apiKey };
	};

	const settleRemoteIdle = (
		opts: {
			notifyIfNewTurn?: boolean;
			forceNotify?: boolean;
			latestTurnsCount?: number;
			latestRid?: string;
			headline?: string;
			emitSettledEvent?: boolean;
		} = {},
	) => {
		const baseline = postStreamBaseline;
		const shouldNotify =
			Boolean(opts.forceNotify) ||
			(Boolean(opts.notifyIfNewTurn && baseline) &&
				((typeof opts.latestTurnsCount === "number" && opts.latestTurnsCount > (baseline?.turnsCount ?? 0)) ||
					Boolean(opts.latestRid && opts.latestRid !== baseline?.latestRid)));
		const finishedHeadline = opts.headline || uiState.headline;
		const finishedCid = uiState.manualWatch ? (activeAnchor?.cid ?? "") : uiState.cid || activeAnchor?.cid || "";
		const finishedSessionId = uiState.manualWatch
			? (activeAnchor?.sessionId ?? "")
			: uiState.sessionId || activeAnchor?.sessionId || "";
		postStreamBaseline = null;
		uiState = {
			...createIdleUiState(),
			cid: finishedCid,
			sessionId: finishedSessionId,
		};
		stopStatusPolling();
		renderLiveUi(latestCtx);
		emitRemoteBusy(false, opts.emitSettledEvent ?? true);
		if (shouldNotify) {
			const suffix = finishedHeadline ? ` (${previewText(finishedHeadline, 60)})` : "";
			notifyUi(latestCtx, `Gemini Web background task finished${suffix}.`, "info");
		}
	};

	const emitRecoveryWarning = (
		anchor: GeminiWebRunAnchor,
		opts: {
			reason: RecoveryReason;
			cid?: string;
			requestId?: string;
			latestRid?: string;
			detail?: string;
			baseUrl: string;
			verifiedFinished: boolean;
			forceWarn?: boolean;
			ctx: ExtensionContext | undefined;
		},
	): GeminiWebRunAnchor => {
		const key = recoveryWarningKey({
			sessionId: anchor.sessionId,
			cid: opts.cid,
			requestId: opts.requestId,
			latestRid: opts.latestRid,
			reason: opts.reason,
		});
		const alreadyWarned = (anchor.warnedKeys ?? []).includes(key);
		if (alreadyWarned && !opts.forceWarn) {
			return anchor;
		}
		const message = formatRecoveryWarning({
			reason: opts.reason,
			cid: opts.cid,
			baseUrl: opts.baseUrl,
			detail: opts.detail,
			verifiedFinished: opts.verifiedFinished,
		});
		try {
			pi.appendEntry?.(RECOVERY_WARNING_CUSTOM_TYPE, {
				version: 1,
				cid: opts.cid || undefined,
				sessionId: anchor.sessionId || undefined,
				requestId: opts.requestId || undefined,
				reason: opts.reason,
				detail: opts.detail || undefined,
				latestRid: opts.latestRid || undefined,
				message,
				createdAt: Date.now(),
			});
		} catch {}
		notifyUi(opts.ctx, message, "warning");
		return {
			...anchor,
			warnedKeys: appendBoundedUnique(anchor.warnedKeys, [key], MAX_WARNED_KEYS),
		};
	};

	const executeReconcilePass = async (req: ReconcileRequest): Promise<void> => {
		const targetCtx = req.ctx ?? latestCtx;
		if (disposed || uiState.streamActive) return;

		const myBranchGen = branchGen;
		const restored = restoreBranchAnchor(targetCtx);
		const binding = findWebBindingEntry(targetCtx);
		let workingAnchor = activeAnchor ?? restored.anchor;
		if (!workingAnchor && binding) {
			workingAnchor = {
				version: 1,
				sessionId: binding.sessionId,
				cid: binding.cid,
				updatedAt: 0,
			};
		}
		if (workingAnchor) {
			workingAnchor = withBindingCid(workingAnchor, binding);
		}
		if (!activeAnchor && workingAnchor) {
			activeAnchor = workingAnchor;
			lastPersistedAnchor = restored.anchor ? restored.persisted : null;
		}

		if (workingAnchor?.aborted && req.reason !== "manual") {
			return;
		}

		const initialCid = workingAnchor?.cid || (!uiState.manualWatch ? uiState.cid : "") || "";
		const sessionId = workingAnchor?.sessionId || (!uiState.manualWatch ? uiState.sessionId : "") || "";
		const initialRequestId = workingAnchor?.requestId || "";
		if (!initialCid && !sessionId && !initialRequestId) {
			return;
		}

		let nextAnchor: GeminiWebRunAnchor = workingAnchor ?? {
			version: 1,
			sessionId,
			...(initialCid ? { cid: initialCid } : {}),
			...(initialRequestId ? { requestId: initialRequestId } : {}),
			updatedAt: Date.now(),
		};

		const controller = new AbortController();
		reconcileAbort = controller;
		const signal = controller.signal;
		const isStale = () => disposed || signal.aborted || myBranchGen !== branchGen || uiState.streamActive;

		try {
			const { baseUrl, apiKey } = await resolvePollAuth(targetCtx);
			if (isStale()) return;

			let statusOk = false;
			let verifiedFinished = false;
			let statusFailureKind: BackendFetchFailureKind | undefined;
			let statusErrorDetail = "";
			let resolvedCid = initialCid;
			let latestStatusRid = "";
			let latestStatusTurns = 0;
			let statusHeadline = "";
			const wasRemoteRunning = Boolean(req.wasRemoteRunning || uiState.remoteRunning);

			if (resolvedCid || sessionId) {
				const statusRes =
					req.preFetchedStatus ??
					(await fetchChatLiveStatus(
						baseUrl,
						{
							cid: resolvedCid || undefined,
							sessionId: sessionId || undefined,
							...(binding ? { account: binding.account } : {}),
							limit: 6,
						},
						{ apiKey, signal },
					));
				if (isStale()) return;

				if (statusRes.ok) {
					statusOk = true;
					const remote = statusRes.status;
					resolvedCid = remote.cid || resolvedCid;
					latestStatusRid = remote.latestRid;
					latestStatusTurns = remote.turnsCount;
					statusHeadline = remote.headline;

					if (resolvedCid && resolvedCid !== nextAnchor.cid) {
						nextAnchor = { ...nextAnchor, cid: resolvedCid };
					}

					if (remote.running) {
						uiState = applyRemoteStatus(
							{
								...uiState,
								cid: resolvedCid || uiState.cid,
								sessionId: sessionId || uiState.sessionId,
								startedAtMs: uiState.startedAtMs || Date.now(),
							},
							remote,
						);
						if (!postStreamBaseline && (remote.turnsCount > 0 || remote.latestRid)) {
							postStreamBaseline = { turnsCount: remote.turnsCount, latestRid: remote.latestRid };
						}
						if (nextAnchor.sessionId) {
							persistRunAnchor(nextAnchor);
						}
						emitRemoteBusy(true, false);
						renderLiveUi(targetCtx);
						if (req.notifyResult) {
							notifyUi(targetCtx, "Gemini Web task is still running — live watch attached.", "info");
						}
						scheduleNextPoll(parkedInMux ? parkedPollIntervalMs : pollIntervalMs);
						return;
					}

					verifiedFinished = true;
				} else {
					statusFailureKind = statusRes.failureKind;
					statusErrorDetail = statusRes.error;
				}
			}

			const localAssistantTexts = extractBranchLocalAssistantState(
				targetCtx,
				sessionId,
				Boolean(nextAnchor.streamUnfinished),
				lastUnfinishedStreamText,
			);

			const baseline = postStreamBaseline;
			const remoteNewerKnown =
				Boolean(
					baseline &&
						((latestStatusTurns > 0 && latestStatusTurns > baseline.turnsCount) ||
							(latestStatusRid && latestStatusRid !== baseline.latestRid)),
				) ||
				Boolean(
					nextAnchor.lastReconciledRid &&
						latestStatusRid &&
						latestStatusRid !== nextAnchor.lastReconciledRid &&
						!(nextAnchor.reconciledRids ?? []).includes(latestStatusRid),
				) ||
				(typeof nextAnchor.lastRemoteTurns === "number" &&
					latestStatusTurns > nextAnchor.lastRemoteTurns &&
					latestStatusTurns > localAssistantTexts.length) ||
				(statusOk && latestStatusTurns > localAssistantTexts.length) ||
				(statusOk && localAssistantTexts.length === 0 && (latestStatusTurns > 0 || Boolean(latestStatusRid)));

			if (statusFailureKind === "unreachable" || statusFailureKind === "auth") {
				const warnReason: RecoveryReason = statusFailureKind === "auth" ? "auth-rejected" : "server-unreachable";
				nextAnchor = emitRecoveryWarning(nextAnchor, {
					reason: warnReason,
					cid: resolvedCid || undefined,
					requestId: nextAnchor.requestId,
					latestRid: latestStatusRid || nextAnchor.lastReconciledRid,
					detail: statusErrorDetail,
					baseUrl,
					verifiedFinished: false,
					forceWarn: req.forceWarn,
					ctx: targetCtx,
				});
				if (nextAnchor.sessionId) {
					persistRunAnchor(nextAnchor);
				}
				settleRemoteIdle({ notifyIfNewTurn: false, emitSettledEvent: false });
				return;
			}

			const anchorTag = nextAnchor.sessionId
				? formatAnchor(
						nextAnchor.sessionId,
						nextAnchor.turn ?? 1,
						nextAnchor.configFingerprint || configFingerprint(config, resetNonce),
					)
				: undefined;

			let transcriptFailed = !resolvedCid;
			let transcriptFailureKind: BackendFetchFailureKind | undefined;
			let transcriptErrorDetail = "";
			let transcriptCandidateReason: RecoveryReason | undefined;

			if (resolvedCid) {
				const txRes = await fetchChatTranscript(baseUrl, resolvedCid, {
					tail: 80,
					role: "",
					limit: 500,
					...(binding ? { account: binding.account } : {}),
					apiKey,
					signal,
				});
				if (isStale()) return;

				if (txRes.ok) {
					const tx = txRes.transcript;
					const transcriptPlan = planTranscriptRecovery({
						remoteTurns: tx.turns,
						localAssistantTexts,
						pendingLocalUserText: extractTrailingPendingLocalUserText(targetCtx),
						anchor: nextAnchor,
						totalTurns: tx.totalTurns || latestStatusTurns,
					});
					const hasUserTurns = tx.turns.some((t) => t.role === "user");
					const assistantCount = tx.turns.filter((t) => !t.role || t.role === "assistant").length;
					const remoteExchangeCount =
						binding || hasUserTurns ? assistantCount : Math.max(assistantCount, transcriptPlan.remoteTurns ?? 0);

					if (transcriptPlan.kind === "recovered" && transcriptPlan.turns.length > 0) {
						for (const turn of transcriptPlan.turns) {
							try {
								if (turn.userText) {
									pi.sendMessage?.(
										{
											customType: RECOVERED_CUSTOM_TYPE,
											content: turn.userText,
											display: true,
											details: {
												cid: resolvedCid || undefined,
												sessionId: sessionId || undefined,
												anchor: anchorTag,
												source: "chat",
												role: "user",
												rid: turn.rid,
												ordinal: turn.ordinal && turn.ordinal > 1 ? turn.ordinal - 1 : undefined,
												recoveredAt: Date.now(),
											},
										},
										{ triggerTurn: false },
									);
								}
								pi.sendMessage?.(
									{
										customType: RECOVERED_CUSTOM_TYPE,
										content: turn.text,
										display: true,
										details: {
											cid: resolvedCid || undefined,
											sessionId: sessionId || undefined,
											anchor: anchorTag,
											source: "chat",
											rid: turn.rid,
											rcid: turn.rcid,
											ordinal: turn.ordinal,
											recoveredAt: Date.now(),
										},
									},
									{ triggerTurn: false },
								);
							} catch {}
						}

						if (binding) {
							try {
								const { readWebChatBindings, writeWebChatBindings } = await loadWebChatsModule();
								if (!isStale()) {
									const bindings = readWebChatBindings(agentDir);
									const bKey = `${binding.account}:${binding.cid}`;
									const record = bindings[bKey];
									if (record) {
										const hasFreshTxRid = Boolean(transcriptPlan.latestRid);
										const nextRid = hasFreshTxRid
											? (transcriptPlan.latestRid ?? record.lastRid)
											: record.lastRid;
										const nextRcid = hasFreshTxRid ? (transcriptPlan.latestRcid ?? "") : record.lastRcid;
										bindings[bKey] = {
											...record,
											lastRid: nextRid,
											lastRcid: nextRcid,
											lastRemoteOrdinal: Math.max(
												record.lastRemoteOrdinal,
												latestStatusTurns,
												remoteExchangeCount,
											),
											updatedAt: Date.now(),
										};
										writeWebChatBindings(agentDir, bindings);
									}
								}
							} catch {}
						}

						const allRids = [
							...tx.turns.map((t) => t.rid).filter(Boolean),
							...(latestStatusRid ? [latestStatusRid] : []),
						];
						const allHashes = [
							...tx.turns
								.map((t) => t.text)
								.filter((t) => normalizeTextForHash(t).length > 0)
								.map(hashText),
							...transcriptPlan.turns.map((t) => hashText(t.text)),
						];
						nextAnchor = {
							...nextAnchor,
							cid: resolvedCid,
							temporary: false,
							streamUnfinished: false,
							awaitingReconcile: false,
							lastReconciledRid: transcriptPlan.latestRid || latestStatusRid || nextAnchor.lastReconciledRid,
							lastReconciledRcid: transcriptPlan.latestRcid || nextAnchor.lastReconciledRcid,
							lastRemoteTurns: Math.max(nextAnchor.lastRemoteTurns ?? 0, remoteExchangeCount, latestStatusTurns),
							reconciledRids: appendBoundedUnique(nextAnchor.reconciledRids, allRids, MAX_RECONCILED_RIDS),
							reconciledTextHashes: appendBoundedUnique(
								nextAnchor.reconciledTextHashes,
								allHashes,
								MAX_RECONCILED_HASHES,
							),
						};
						lastUnfinishedStreamText = "";
						if (nextAnchor.sessionId) {
							persistRunAnchor(nextAnchor);
						}
						settleRemoteIdle({
							notifyIfNewTurn: wasRemoteRunning,
							forceNotify: req.reason === "settle" && wasRemoteRunning,
							latestTurnsCount: latestStatusTurns || remoteExchangeCount,
							latestRid: transcriptPlan.latestRid || latestStatusRid,
							headline: statusHeadline,
							emitSettledEvent: wasRemoteRunning || req.reason === "settle",
						});
						if (req.notifyResult) {
							const count = transcriptPlan.turns.length;
							notifyUi(targetCtx, `Synced ${count} new Gemini Web ${count === 1 ? "turn" : "turns"}.`, "info");
						}
						return;
					}

					const hasNewTranscriptRid = Boolean(
						transcriptPlan.latestRid &&
							transcriptPlan.latestRid !== nextAnchor.lastReconciledRid &&
							!(nextAnchor.reconciledRids ?? []).includes(transcriptPlan.latestRid),
					);
					const statusRidMissing = Boolean(
						latestStatusRid && remoteNewerKnown && !tx.turns.some((t) => t.rid === latestStatusRid),
					);
					const unfinishedWithoutNewRid = Boolean(nextAnchor.streamUnfinished && !hasNewTranscriptRid);
					const emptyWithExpectedOutput =
						tx.turns.length === 0 && (remoteNewerKnown || Boolean(nextAnchor.streamUnfinished));

					if (!unfinishedWithoutNewRid && !emptyWithExpectedOutput && !statusRidMissing) {
						const allRids = [
							...tx.turns.map((t) => t.rid).filter(Boolean),
							...(latestStatusRid ? [latestStatusRid] : []),
						];
						const allHashes = tx.turns
							.map((t) => t.text)
							.filter((t) => normalizeTextForHash(t).length > 0)
							.map(hashText);
						nextAnchor = {
							...nextAnchor,
							cid: resolvedCid,
							streamUnfinished: false,
							awaitingReconcile: false,
							lastReconciledRid: transcriptPlan.latestRid || latestStatusRid || nextAnchor.lastReconciledRid,
							lastReconciledRcid: transcriptPlan.latestRcid || nextAnchor.lastReconciledRcid,
							lastRemoteTurns: Math.max(nextAnchor.lastRemoteTurns ?? 0, remoteExchangeCount, latestStatusTurns),
							reconciledRids: appendBoundedUnique(nextAnchor.reconciledRids, allRids, MAX_RECONCILED_RIDS),
							reconciledTextHashes: appendBoundedUnique(
								nextAnchor.reconciledTextHashes,
								allHashes,
								MAX_RECONCILED_HASHES,
							),
						};
						lastUnfinishedStreamText = "";
						if (nextAnchor.sessionId) {
							persistRunAnchor(nextAnchor);
						}
						settleRemoteIdle({
							notifyIfNewTurn: wasRemoteRunning,
							latestTurnsCount: latestStatusTurns,
							latestRid: transcriptPlan.latestRid || latestStatusRid,
							headline: statusHeadline,
							emitSettledEvent: wasRemoteRunning,
						});
						if (req.notifyResult) {
							notifyUi(targetCtx, "Gemini Web chat is already up to date.", "info");
						}
						return;
					}

					transcriptFailed = true;
					transcriptCandidateReason = nextAnchor.temporary ? "temporary-chat" : "chat-empty";
				} else {
					transcriptFailed = true;
					transcriptFailureKind = txRes.failureKind;
					transcriptErrorDetail = txRes.error;
					if (txRes.failureKind === "unreachable") {
						transcriptCandidateReason = "server-unreachable";
					} else if (txRes.failureKind === "auth") {
						transcriptCandidateReason = "auth-rejected";
					} else if (txRes.failureKind === "not-found") {
						transcriptCandidateReason = nextAnchor.temporary ? "temporary-chat" : "chat-not-found";
					} else {
						transcriptCandidateReason = nextAnchor.temporary ? "temporary-chat" : "status-unavailable";
					}
				}
			}

			if (transcriptFailureKind === "unreachable" || transcriptFailureKind === "auth") {
				const warnReason: RecoveryReason =
					transcriptFailureKind === "auth" ? "auth-rejected" : "server-unreachable";
				nextAnchor = emitRecoveryWarning(nextAnchor, {
					reason: warnReason,
					cid: resolvedCid || undefined,
					requestId: nextAnchor.requestId,
					latestRid: latestStatusRid || nextAnchor.lastReconciledRid,
					detail: transcriptErrorDetail,
					baseUrl,
					verifiedFinished: false,
					forceWarn: req.forceWarn,
					ctx: targetCtx,
				});
				if (nextAnchor.sessionId) {
					persistRunAnchor(nextAnchor);
				}
				settleRemoteIdle({ notifyIfNewTurn: false, emitSettledEvent: false });
				return;
			}

			let trackedRequest: GeminiWebTrackedRequest | null = null;
			let trackerFailureKind: BackendFetchFailureKind | undefined;
			let trackerErrorDetail = "";

			if (nextAnchor.requestId) {
				const outRes = await fetchRequestOutput(baseUrl, nextAnchor.requestId, {
					includeOutput: true,
					apiKey,
					signal,
				});
				if (isStale()) return;
				if (outRes.ok) {
					trackedRequest = outRes.request;
				} else {
					trackerFailureKind = outRes.failureKind;
					trackerErrorDetail = outRes.error;
				}
			}

			if (
				!trackedRequest &&
				(resolvedCid || sessionId) &&
				trackerFailureKind !== "unreachable" &&
				trackerFailureKind !== "auth"
			) {
				const resolvedRes = await resolveBackendRequest(
					baseUrl,
					{ cid: resolvedCid || undefined, sessionId: sessionId || undefined },
					{ apiKey, signal },
				);
				if (isStale()) return;
				if (resolvedRes.ok) {
					const candidate = resolvedRes.request;
					resolvedCid = candidate.cid || resolvedCid;
					nextAnchor = {
						...nextAnchor,
						...(resolvedCid ? { cid: resolvedCid } : {}),
						requestId: candidate.requestId || nextAnchor.requestId,
						...(candidate.temporary ? { temporary: true } : {}),
					};
					if (isTrackedRequestActive(candidate)) {
						trackedRequest = candidate;
					} else {
						const fullRes = await fetchRequestOutput(baseUrl, candidate.requestId, {
							includeOutput: true,
							apiKey,
							signal,
						});
						if (isStale()) return;
						if (fullRes.ok) {
							trackedRequest = {
								...fullRes.request,
								text: fullRes.request.text || candidate.text,
								thoughts: fullRes.request.thoughts || candidate.thoughts,
							};
						} else if (candidate.text) {
							trackedRequest = candidate;
						} else {
							trackerFailureKind = fullRes.failureKind;
							trackerErrorDetail = fullRes.error;
						}
					}
				} else {
					trackerFailureKind = resolvedRes.failureKind;
					trackerErrorDetail = resolvedRes.error;
				}
			}

			if (trackedRequest) {
				resolvedCid = trackedRequest.cid || resolvedCid;
				if (resolvedCid && resolvedCid !== nextAnchor.cid) {
					nextAnchor = { ...nextAnchor, cid: resolvedCid };
				}
				if (trackedRequest.requestId && trackedRequest.requestId !== nextAnchor.requestId) {
					nextAnchor = { ...nextAnchor, requestId: trackedRequest.requestId };
				}
				if (trackedRequest.temporary && !nextAnchor.temporary) {
					nextAnchor = { ...nextAnchor, temporary: true };
				}
			}

			const trackerPlan = planTrackerRecovery({
				request: trackedRequest,
				localAssistantTexts,
				anchor: nextAnchor,
				transcriptFailed,
			});

			if (trackerPlan.kind === "running") {
				uiState = {
					...uiState,
					remoteRunning: true,
					cid: resolvedCid || uiState.cid,
					sessionId: sessionId || uiState.sessionId,
					phase: trackedRequest?.phase || "working",
					startedAtMs: uiState.startedAtMs || Date.now(),
				};
				if (nextAnchor.sessionId) {
					persistRunAnchor(nextAnchor);
				}
				emitRemoteBusy(true, false);
				renderLiveUi(targetCtx);
				if (req.notifyResult) {
					notifyUi(targetCtx, "Gemini Web task is still running — live watch attached.", "info");
				}
				scheduleNextPoll(parkedInMux ? parkedPollIntervalMs : pollIntervalMs);
				return;
			}

			if (trackerPlan.kind === "recovered" || trackerPlan.kind === "partial") {
				for (const turn of trackerPlan.turns) {
					try {
						pi.sendMessage?.(
							{
								customType: RECOVERED_CUSTOM_TYPE,
								content: turn.text,
								display: true,
								details: {
									cid: resolvedCid || undefined,
									sessionId: sessionId || undefined,
									anchor: anchorTag,
									source: "tracker",
									rid: turn.rid,
									rcid: turn.rcid,
									ordinal: turn.ordinal,
									recoveredAt: Date.now(),
								},
							},
							{ triggerTurn: false },
						);
					} catch {}
				}

				const hashesToRecord = [trackedRequest?.text ?? "", ...trackerPlan.turns.map((t) => t.text)]
					.filter((t) => normalizeTextForHash(t).length > 0)
					.map(hashText);
				const ridsToRecord = [trackerPlan.latestRid ?? "", latestStatusRid].filter(Boolean);

				nextAnchor = {
					...nextAnchor,
					...(resolvedCid ? { cid: resolvedCid } : {}),
					streamUnfinished: false,
					awaitingReconcile: false,
					lastReconciledRid: trackerPlan.latestRid || latestStatusRid || nextAnchor.lastReconciledRid,
					lastReconciledRcid: trackerPlan.latestRcid || nextAnchor.lastReconciledRcid,
					lastRemoteTurns: Math.max(nextAnchor.lastRemoteTurns ?? 0, latestStatusTurns),
					reconciledRids: appendBoundedUnique(nextAnchor.reconciledRids, ridsToRecord, MAX_RECONCILED_RIDS),
					reconciledTextHashes: appendBoundedUnique(
						nextAnchor.reconciledTextHashes,
						hashesToRecord,
						MAX_RECONCILED_HASHES,
					),
				};

				if (trackerPlan.kind === "partial") {
					nextAnchor = emitRecoveryWarning(nextAnchor, {
						reason: "partial-tracker",
						cid: resolvedCid || undefined,
						requestId: nextAnchor.requestId,
						latestRid: trackerPlan.latestRid || latestStatusRid,
						baseUrl,
						verifiedFinished: true,
						forceWarn: req.forceWarn,
						ctx: targetCtx,
					});
				}

				lastUnfinishedStreamText = "";
				if (nextAnchor.sessionId) {
					persistRunAnchor(nextAnchor);
				}
				settleRemoteIdle({
					notifyIfNewTurn: wasRemoteRunning,
					forceNotify: req.reason === "settle" && wasRemoteRunning,
					latestTurnsCount: latestStatusTurns,
					latestRid: trackerPlan.latestRid || latestStatusRid,
					headline: statusHeadline,
					emitSettledEvent: wasRemoteRunning || req.reason === "settle",
				});
				if (req.notifyResult && trackerPlan.kind === "recovered") {
					const count = trackerPlan.turns.length;
					notifyUi(targetCtx, `Synced ${count} new Gemini Web ${count === 1 ? "turn" : "turns"}.`, "info");
				}
				return;
			}

			if (trackerPlan.kind === "none") {
				const missingPostTrackerTurn = Boolean(
					remoteNewerKnown && latestStatusRid && trackedRequest?.rid && trackedRequest.rid !== latestStatusRid,
				);
				if (!missingPostTrackerTurn) {
					nextAnchor = {
						...nextAnchor,
						...(resolvedCid ? { cid: resolvedCid } : {}),
						streamUnfinished: false,
						awaitingReconcile: false,
						lastReconciledRid: trackerPlan.latestRid || latestStatusRid || nextAnchor.lastReconciledRid,
						lastReconciledRcid: trackerPlan.latestRcid || nextAnchor.lastReconciledRcid,
						lastRemoteTurns: Math.max(nextAnchor.lastRemoteTurns ?? 0, latestStatusTurns),
						reconciledRids: appendBoundedUnique(
							nextAnchor.reconciledRids,
							[trackerPlan.latestRid ?? "", latestStatusRid].filter(Boolean),
							MAX_RECONCILED_RIDS,
						),
					};
					lastUnfinishedStreamText = "";
					if (nextAnchor.sessionId) {
						persistRunAnchor(nextAnchor);
					}
					settleRemoteIdle({
						notifyIfNewTurn: wasRemoteRunning,
						latestTurnsCount: latestStatusTurns,
						latestRid: trackerPlan.latestRid || latestStatusRid,
						headline: statusHeadline,
						emitSettledEvent: wasRemoteRunning,
					});
					if (req.notifyResult) {
						notifyUi(targetCtx, "Gemini Web chat is already up to date.", "info");
					}
					return;
				}
			}

			const shouldWarnUnrecoverable =
				!statusOk ||
				remoteNewerKnown ||
				Boolean(nextAnchor.streamUnfinished) ||
				localAssistantTexts.length === 0 ||
				Boolean(req.forceWarn);

			if (!shouldWarnUnrecoverable) {
				nextAnchor = {
					...nextAnchor,
					...(resolvedCid ? { cid: resolvedCid } : {}),
					streamUnfinished: false,
					awaitingReconcile: false,
					...(latestStatusRid ? { lastReconciledRid: latestStatusRid } : {}),
					...(latestStatusTurns > 0 ? { lastRemoteTurns: latestStatusTurns } : {}),
				};
				if (nextAnchor.sessionId) {
					persistRunAnchor(nextAnchor);
				}
				settleRemoteIdle({
					notifyIfNewTurn: wasRemoteRunning,
					latestTurnsCount: latestStatusTurns,
					latestRid: latestStatusRid,
					headline: statusHeadline,
					emitSettledEvent: wasRemoteRunning,
				});
				if (req.notifyResult) {
					notifyUi(targetCtx, "Gemini Web chat is already up to date.", "info");
				}
				return;
			}

			let failureReason: RecoveryReason;
			if (trackerFailureKind === "unreachable") {
				failureReason = "server-unreachable";
			} else if (trackerFailureKind === "auth") {
				failureReason = "auth-rejected";
			} else if (transcriptCandidateReason === "chat-empty") {
				failureReason = "chat-empty";
			} else if (nextAnchor.temporary || trackedRequest?.temporary) {
				failureReason = "temporary-chat";
			} else if (transcriptCandidateReason === "chat-not-found") {
				failureReason = "chat-not-found";
			} else if (trackedRequest && normalizeTextForHash(trackedRequest.text).length === 0) {
				failureReason = "tracker-history-missing";
			} else if (!statusOk && trackerFailureKind === "not-found") {
				failureReason = "tracker-missing";
			} else {
				failureReason = transcriptCandidateReason ?? (!statusOk ? "status-unavailable" : "tracker-missing");
			}

			const detail = transcriptErrorDetail || trackerErrorDetail || statusErrorDetail || undefined;
			nextAnchor = emitRecoveryWarning(nextAnchor, {
				reason: failureReason,
				cid: resolvedCid || undefined,
				requestId: nextAnchor.requestId,
				latestRid: latestStatusRid || nextAnchor.lastReconciledRid,
				detail,
				baseUrl,
				verifiedFinished,
				forceWarn: req.forceWarn,
				ctx: targetCtx,
			});
			if (nextAnchor.sessionId) {
				persistRunAnchor(nextAnchor);
			}
			settleRemoteIdle({
				notifyIfNewTurn: verifiedFinished && wasRemoteRunning,
				latestTurnsCount: latestStatusTurns,
				latestRid: latestStatusRid,
				headline: statusHeadline,
				emitSettledEvent: verifiedFinished && wasRemoteRunning,
			});
		} finally {
			if (reconcileAbort === controller) {
				reconcileAbort = null;
			}
		}
	};

	const reconcileRemoteRun = (
		ctx: ExtensionContext | undefined,
		opts: {
			reason: ReconcileTriggerReason;
			forceWarn?: boolean;
			notifyResult?: boolean;
			preFetchedStatus?: FetchLiveStatusResult;
			wasRemoteRunning?: boolean;
		},
	): Promise<void> => {
		if (disposed || uiState.streamActive) {
			return Promise.resolve();
		}

		const incoming: ReconcileRequest = {
			ctx: ctx ?? latestCtx,
			reason: opts.reason,
			forceWarn: opts.forceWarn,
			notifyResult: opts.notifyResult,
			preFetchedStatus: opts.preFetchedStatus,
			wasRemoteRunning: opts.wasRemoteRunning,
		};

		if (reconcileInFlight) {
			if (
				activeReconcileGen === branchGen &&
				incoming.reason === "manual" &&
				!incoming.preFetchedStatus &&
				syncingInFlight &&
				!queuedReconcile
			) {
				return reconcileLoopPromise ?? Promise.resolve();
			}
			const sameQueuedGen = queuedReconcile !== null && queuedReconcileGen === branchGen;
			queuedReconcile =
				sameQueuedGen && queuedReconcile
					? {
							ctx: incoming.ctx ?? queuedReconcile.ctx,
							reason:
								incoming.reason === "manual" || queuedReconcile.reason === "manual"
									? "manual"
									: incoming.reason,
							forceWarn: Boolean(incoming.forceWarn || queuedReconcile.forceWarn),
							notifyResult: Boolean(incoming.notifyResult || queuedReconcile.notifyResult),
							preFetchedStatus: incoming.preFetchedStatus,
							wasRemoteRunning: Boolean(incoming.wasRemoteRunning || queuedReconcile.wasRemoteRunning),
						}
					: incoming;
			queuedReconcileGen = branchGen;
			if (incoming.reason === "manual" && !syncingInFlight) {
				syncingInFlight = true;
				syncActionBar(incoming.ctx);
			}
			return reconcileLoopPromise ?? Promise.resolve();
		}

		reconcileInFlight = true;
		if (incoming.reason === "manual") {
			syncingInFlight = true;
			syncActionBar(incoming.ctx);
		}
		const loop = (async () => {
			let current: ReconcileRequest | null = incoming;
			let currentGen = branchGen;
			activeReconcileGen = currentGen;
			try {
				while (current && !disposed && !uiState.streamActive && currentGen === branchGen) {
					const pass = current;
					current = null;
					await executeReconcilePass(pass);
					if (queuedReconcile && !disposed && !uiState.streamActive && queuedReconcileGen === branchGen) {
						current = queuedReconcile;
						currentGen = queuedReconcileGen;
						activeReconcileGen = currentGen;
						queuedReconcile = null;
						queuedReconcileGen = -1;
						const nextSyncing = current.reason === "manual";
						if (nextSyncing !== syncingInFlight) {
							syncingInFlight = nextSyncing;
							syncActionBar(current.ctx);
						}
					} else {
						queuedReconcile = null;
						queuedReconcileGen = -1;
					}
				}
			} finally {
				reconcileInFlight = false;
				reconcileLoopPromise = null;
				activeReconcileGen = -1;
				if (syncingInFlight) {
					syncingInFlight = false;
					syncActionBar(latestCtx);
				}
			}
		})();
		reconcileLoopPromise = loop;
		return loop;
	};

	const pollStatusOnce = async ({
		scheduleFollowUp = true,
		queryOverride,
	}: {
		scheduleFollowUp?: boolean;
		queryOverride?: { cid?: string; sessionId?: string };
	} = {}) => {
		if (disposed || pollInFlight) return;
		const queryCid = queryOverride?.cid ?? (uiState.cid || activeAnchor?.cid || "");
		const querySessionId = queryOverride?.sessionId ?? (uiState.sessionId || activeAnchor?.sessionId || "");
		if (!queryCid && !querySessionId) {
			if (!uiState.streamActive && activeAnchor?.requestId && activeAnchor.streamUnfinished) {
				await reconcileRemoteRun(latestCtx, { reason: "settle" });
			}
			return;
		}

		const myGen = pollGen;
		const controller = new AbortController();
		inFlightAbort = controller;
		pollInFlight = true;

		let res: Awaited<ReturnType<typeof fetchChatLiveStatus>>;
		try {
			const { baseUrl, apiKey } = await resolvePollAuth();
			if (disposed || myGen !== pollGen) return;
			const binding = findWebBindingEntry(latestCtx);
			res = await fetchChatLiveStatus(
				baseUrl,
				{
					cid: queryCid || undefined,
					sessionId: querySessionId || undefined,
					...(binding && !uiState.manualWatch ? { account: binding.account } : {}),
					limit: 6,
				},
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
				if (!uiState.manualWatch && activeAnchor && !activeAnchor.aborted && activeAnchor.streamUnfinished) {
					stopStatusPolling();
					await reconcileRemoteRun(latestCtx, { reason: "settle", preFetchedStatus: res });
					return;
				}
				stopStatusPolling();
				renderLiveUi(latestCtx);
				emitRemoteBusy(false);
				return;
			}
			if (!uiState.streamActive && uiState.remoteRunning && nextErrCount >= MAX_POST_STREAM_ERRORS) {
				if (!uiState.manualWatch && activeAnchor && !activeAnchor.aborted) {
					stopStatusPolling();
					await reconcileRemoteRun(latestCtx, {
						reason: "settle",
						preFetchedStatus: res,
						wasRemoteRunning: true,
					});
					return;
				}
				settleRemoteIdle({ notifyIfNewTurn: false, emitSettledEvent: false });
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

		if (!uiState.manualWatch && activeAnchor && remote.cid && remote.cid !== activeAnchor.cid) {
			persistRunAnchor({ ...activeAnchor, cid: remote.cid });
		}

		if (remote.running) {
			if (!uiState.streamActive && !postStreamBaseline) {
				postStreamBaseline = { turnsCount: remote.turnsCount, latestRid: remote.latestRid };
			}
			if (!uiState.streamActive) {
				emitRemoteBusy(true);
			}
			renderLiveUi(latestCtx);
			if (scheduleFollowUp) {
				scheduleNextPoll(parkedInMux ? parkedPollIntervalMs : pollIntervalMs);
			}
			return;
		}

		if (uiState.streamActive) {
			renderLiveUi(latestCtx);
			if (scheduleFollowUp) {
				scheduleNextPoll(parkedInMux ? parkedPollIntervalMs : pollIntervalMs);
			}
			return;
		}

		if (uiState.manualWatch) {
			settleRemoteIdle({
				notifyIfNewTurn: wasRemoteRunning,
				latestTurnsCount: remote.turnsCount,
				latestRid: remote.latestRid,
				headline: remote.headline,
			});
			return;
		}

		if (activeAnchor && !activeAnchor.aborted && (wasRemoteRunning || activeAnchor.awaitingReconcile)) {
			stopStatusPolling();
			await reconcileRemoteRun(latestCtx, {
				reason: "settle",
				preFetchedStatus: res,
				wasRemoteRunning,
			});
			return;
		}

		if (wasRemoteRunning) {
			settleRemoteIdle({
				notifyIfNewTurn: true,
				latestTurnsCount: remote.turnsCount,
				latestRid: remote.latestRid,
				headline: remote.headline,
			});
			return;
		}

		stopStatusPolling();
		uiState = {
			...createIdleUiState(),
			cid: remote.cid || uiState.cid,
			sessionId: uiState.sessionId,
		};
		renderLiveUi(latestCtx);
		emitRemoteBusy(false);
	};

	const handleRequestMeta = (meta: RequestMetaInfo) => {
		if (disposed) return;
		const prevCid = uiState.cid;
		const nextCid = meta.cid || uiState.cid;
		if (nextCid !== uiState.cid) {
			uiState = {
				...uiState,
				cid: nextCid,
			};
			renderLiveUi(latestCtx);
		}
		if (activeAnchor && (!meta.sessionId || meta.sessionId === activeAnchor.sessionId)) {
			persistRunAnchor({
				...activeAnchor,
				...(meta.cid ? { cid: meta.cid } : {}),
				...(meta.requestId ? { requestId: meta.requestId } : {}),
			});
		}
		if (!prevCid && nextCid && !parkedInMux && !pollInFlight) {
			clearPollTimer();
			void pollStatusOnce({ scheduleFollowUp: true });
		}
	};

	const handleStatusComment = (comment: StreamStatusComment) => {
		if (disposed) return;
		if (activeAnchor && (comment.cid || comment.requestId)) {
			if (!comment.sessionId || comment.sessionId === activeAnchor.sessionId) {
				persistRunAnchor({
					...activeAnchor,
					...(comment.cid ? { cid: comment.cid } : {}),
					...(comment.requestId ? { requestId: comment.requestId } : {}),
				});
			}
		}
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
		getActiveAnchor: () => activeAnchor,
		onTurnStart: ({ sessionId, turn, configFingerprint: turnFp, baseUrl, apiKey }) => {
			if (disposed) return;
			branchGen += 1;
			queuedReconcile = null;
			stopAllPolling();
			postStreamBaseline = null;
			lastUnfinishedStreamText = "";
			activeBaseUrl = baseUrl;
			activeApiKey = apiKey;

			const baseAnchor: GeminiWebRunAnchor =
				activeAnchor && activeAnchor.sessionId === sessionId
					? {
							...activeAnchor,
							requestId: undefined,
						}
					: {
							version: 1,
							sessionId,
							updatedAt: Date.now(),
						};

			persistRunAnchor({
				...baseAnchor,
				turn,
				configFingerprint: turnFp,
				aborted: false,
				streamUnfinished: true,
				awaitingReconcile: true,
			});

			uiState = {
				...createIdleUiState(),
				streamActive: true,
				cid: baseAnchor.cid ?? "",
				sessionId,
				phase: "connecting",
				startedAtMs: Date.now(),
			};
			renderLiveUi(latestCtx);
			scheduleNextPoll(parkedInMux ? parkedPollIntervalMs : firstPollDelayMs);
		},
		onRequestMeta: handleRequestMeta,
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
		onTurnEnd: ({ sessionId, nextAnchor, outcome, streamedText }) => {
			if (disposed) return;
			if (outcome === "done" && (!nextAnchor || nextAnchor !== lastAdvancedAnchor)) {
				lastAdvancedAnchor = nextAnchor || lastAdvancedAnchor;
				void loadWebChatsModule()
					.then(({ advanceBindingAfterPiTurn }) => {
						if (disposed) return;
						try {
							advanceBindingAfterPiTurn(getAgentDir(), sessionId, {
								latestRid: uiState.latestRid,
								latestRcid: uiState.latestRcid,
							});
						} catch {}
					})
					.catch(() => {});
			}
			uiState = {
				...uiState,
				streamActive: false,
			};

			if (outcome === "aborted") {
				lastUnfinishedStreamText = "";
				postStreamBaseline = null;
				stopAllPolling();
				if (activeAnchor && activeAnchor.sessionId === sessionId) {
					persistRunAnchor({
						...activeAnchor,
						...(uiState.cid ? { cid: uiState.cid } : {}),
						aborted: true,
						streamUnfinished: false,
						awaitingReconcile: false,
					});
				}
				uiState = {
					...createIdleUiState(),
					cid: uiState.cid,
					sessionId: uiState.sessionId,
				};
				renderLiveUi(latestCtx);
				emitRemoteBusy(false);
				return;
			}

			const knownCid = uiState.cid || activeAnchor?.cid || "";
			const knownReqId = activeAnchor?.requestId || "";

			if (outcome === "error") {
				if (!knownCid && !knownReqId) {
					lastUnfinishedStreamText = "";
					postStreamBaseline = null;
					stopAllPolling();
					if (activeAnchor && activeAnchor.sessionId === sessionId) {
						persistRunAnchor({
							...activeAnchor,
							streamUnfinished: false,
							awaitingReconcile: false,
						});
					}
					uiState = {
						...createIdleUiState(),
						sessionId: uiState.sessionId,
					};
					renderLiveUi(latestCtx);
					emitRemoteBusy(false);
					return;
				}

				lastUnfinishedStreamText = streamedText;
				if (activeAnchor && activeAnchor.sessionId === sessionId) {
					persistRunAnchor({
						...activeAnchor,
						...(knownCid ? { cid: knownCid } : {}),
						streamUnfinished: true,
						awaitingReconcile: true,
					});
				}
				postStreamBaseline =
					uiState.turnsCount > 0 || uiState.latestRid
						? { turnsCount: uiState.turnsCount, latestRid: uiState.latestRid }
						: null;
				renderLiveUi(latestCtx);
				clearPollTimer();
				abortInFlight();
				pollGen += 1;
				if (knownCid || uiState.sessionId) {
					void pollStatusOnce({ scheduleFollowUp: true });
				} else {
					void reconcileRemoteRun(latestCtx, { reason: "settle" });
				}
				return;
			}

			lastUnfinishedStreamText = "";
			if (activeAnchor && activeAnchor.sessionId === sessionId) {
				const nextHashes =
					normalizeTextForHash(streamedText).length > 0
						? appendBoundedUnique(
								activeAnchor.reconciledTextHashes,
								[hashText(streamedText)],
								MAX_RECONCILED_HASHES,
							)
						: activeAnchor.reconciledTextHashes;
				persistRunAnchor({
					...activeAnchor,
					...(knownCid ? { cid: knownCid } : {}),
					reconciledTextHashes: nextHashes,
					streamUnfinished: false,
					awaitingReconcile: true,
				});
			}

			if (!knownCid && !uiState.sessionId && !knownReqId) {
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
		syncActionBar(ctx);
		if (!ctx?.hasUI) return;
		const badge = selected(ctx) ? formatFooterBadge(uiState) : undefined;
		lastFooterBadge = badge ?? "";
		ctx.ui.setStatus(STATUS_KEY, badge);
	};

	const isExplicitlyConfigured = (): boolean => {
		return Boolean(config.serverUrl.trim() || process.env.GEMINI_SERVER_URL?.trim());
	};

	let resolvedChatBridgePromise: Promise<
		ReturnType<typeof import("./web-chats.ts").createGeminiWebChatBridge>
	> | null = null;
	const getOrCreateChatBridge = () => {
		if (!resolvedChatBridgePromise) {
			resolvedChatBridgePromise = loadWebChatsModule()
				.then(({ createGeminiWebChatBridge }) =>
					createGeminiWebChatBridge({
						getAgentDir: () => getAgentDir(),
						getBaseUrl: () => safeResolveServerUrl(config),
						getApiKey: () => resolveProviderApiKey(latestCtx),
						getFingerprint: () => configFingerprint(config, resetNonce),
					}),
				)
				.catch((err) => {
					resolvedChatBridgePromise = null;
					throw err;
				});
		}
		return resolvedChatBridgePromise;
	};
	const ensureChatBridge = () => {
		if (unsubChatBridge) return;
		unsubChatBridge = registerGeminiWebChatBridge({
			listChats: async (opts) => (await getOrCreateChatBridge()).listChats(opts),
			openOrMaterializeChat: async (opts) => (await getOrCreateChatBridge()).openOrMaterializeChat(opts),
			onLocalSessionDeleted: async (sessionFile, meta) =>
				(await getOrCreateChatBridge()).onLocalSessionDeleted(sessionFile, meta),
		});
	};

	const syncBranchAnchorAndReconcile = (ctx: ExtensionContext | undefined, reason: "session-start" | "tree") => {
		if (disposed) return;
		const restored = restoreBranchAnchor(ctx);
		const binding = findWebBindingEntry(ctx);
		const baseAnchor =
			restored.anchor ??
			(binding
				? {
						version: 1 as const,
						sessionId: binding.sessionId,
						cid: binding.cid,
						updatedAt: 0,
					}
				: null);
		if (!baseAnchor) {
			activeAnchor = null;
			lastPersistedAnchor = null;
			return;
		}

		const enrichedBaseAnchor = withBindingCid(baseAnchor, binding);
		const keepNewerInMemoryAnchor =
			reason === "session-start" &&
			activeAnchor !== null &&
			activeAnchor.sessionId === enrichedBaseAnchor.sessionId &&
			activeAnchor.updatedAt > enrichedBaseAnchor.updatedAt;
		let resolvedAnchor = keepNewerInMemoryAnchor && activeAnchor ? activeAnchor : enrichedBaseAnchor;
		resolvedAnchor = withBindingCid(resolvedAnchor, binding);
		if (!keepNewerInMemoryAnchor) {
			activeAnchor = resolvedAnchor;
			lastPersistedAnchor = restored.anchor ? restored.persisted : null;
		} else if (activeAnchor !== resolvedAnchor) {
			activeAnchor = resolvedAnchor;
		}

		if (resolvedAnchor.aborted) {
			return;
		}

		if (!restored.persisted && process.env.PI_OFFLINE === "1" && !isExplicitlyConfigured()) {
			return;
		}

		uiState = {
			...createIdleUiState(),
			cid: resolvedAnchor.cid ?? "",
			sessionId: resolvedAnchor.sessionId,
			startedAtMs: Date.now(),
		};
		void reconcileRemoteRun(ctx, { reason });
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
					if (
						!disposed &&
						(uiState.streamActive ||
							uiState.remoteRunning ||
							Boolean(activeAnchor && !activeAnchor.aborted && activeAnchor.awaitingReconcile))
					) {
						scheduleNextPoll(parkedPollIntervalMs);
					}
				} else if (!disposed) {
					syncElapsedTimer();
					renderLiveUi(latestCtx);
					if (uiState.streamActive) {
						scheduleNextPoll(pollIntervalMs);
					} else if (uiState.manualWatch && uiState.remoteRunning) {
						clearPollTimer();
						void pollStatusOnce({ scheduleFollowUp: true });
					} else if (activeAnchor && !activeAnchor.aborted) {
						clearPollTimer();
						void reconcileRemoteRun(latestCtx, {
							reason: "unpark",
							wasRemoteRunning: uiState.remoteRunning,
						});
					} else if (findWebBindingEntry(latestCtx)) {
						clearPollTimer();
						void reconcileRemoteRun(latestCtx, {
							reason: "unpark",
							wasRemoteRunning: uiState.remoteRunning,
						});
					} else if (uiState.remoteRunning) {
						clearPollTimer();
						void pollStatusOnce({ scheduleFollowUp: true });
					}
				}
			}) ?? null;
		if (!unsubReconcile) {
			unsubReconcile =
				pi.events?.on?.("gemini-web:reconcile", () => {
					if (!disposed && !uiState.streamActive) {
						void reconcileRemoteRun(latestCtx, { reason: "manual" });
					}
				}) ?? null;
		}
		if (!unsubAction) {
			unsubAction =
				pi.events?.on?.("gemini-web:action", (data) => {
					if (disposed || !latestCtx) return;
					const action = (data as { action?: unknown } | undefined)?.action;
					if (
						action === "reload" ||
						action === "status" ||
						action === "chats" ||
						action === "open" ||
						action === "save" ||
						action === "config"
					) {
						void dispatchGeminiWebAction(action, latestCtx);
					}
				}) ?? null;
		}
	};

	pi.registerMessageRenderer?.(RECOVERED_CUSTOM_TYPE, (message, options, theme) =>
		renderRecoveredGeminiWebMessage(message, options, theme),
	);

	pi.registerEntryRenderer?.(RECOVERY_WARNING_CUSTOM_TYPE, (entry, _options, theme) => {
		const data =
			entry.data && typeof entry.data === "object" && !Array.isArray(entry.data)
				? (entry.data as Record<string, unknown>)
				: {};
		const messageText =
			typeof data.message === "string" && data.message.trim()
				? data.message.trim()
				: formatRecoveryWarning({
						reason:
							typeof data.reason === "string" && data.reason
								? (data.reason as RecoveryReason)
								: "status-unavailable",
						cid: typeof data.cid === "string" ? data.cid : undefined,
						detail: typeof data.detail === "string" ? data.detail : undefined,
						verifiedFinished: false,
					});
		const header = theme.fg("warning", theme.bold("! Gemini Web recovery warning"));
		const container = new Container();
		const box = new Box(1, 0);
		box.addChild(new Text(header, 0, 0));
		box.addChild(new Text(theme.fg("muted", messageText), 0, 0));
		container.addChild(box);
		return container;
	});

	ensureFooterSlot();
	ensureChatBridge();
	ensureMuxParkedSub();
	publishProvider();

	pi.on("context", (event, ctx) => {
		if (!selected(ctx) || !Array.isArray(event.messages)) return undefined;
		let changed = false;
		let runningParsed = activeAnchor?.sessionId
			? {
					sessionId: activeAnchor.sessionId,
					turn: activeAnchor.turn ?? 1,
					configFingerprint: activeAnchor.configFingerprint || configFingerprint(config, resetNonce),
				}
			: undefined;
		const projected = event.messages.map((msg) => {
			const asLike = msg as unknown as TranscriptMessageLike;
			if (asLike?.role === "assistant" && asLike.provider === PROVIDER) {
				const parsed = parseAnchor(asLike.responseId);
				if (parsed) runningParsed = parsed;
				return msg;
			}
			if (!isRecoveredGeminiWebMessage(asLike)) {
				return msg;
			}
			changed = true;
			const rawRec = msg as unknown as {
				content?: unknown;
				details?: unknown;
				timestamp?: unknown;
			};
			const det =
				rawRec.details && typeof rawRec.details === "object" && !Array.isArray(rawRec.details)
					? (rawRec.details as Record<string, unknown>)
					: undefined;
			const text = extractContentText(rawRec.content);
			if (det?.role === "user") {
				return {
					role: "user" as const,
					content: text,
					timestamp: typeof rawRec.timestamp === "number" ? rawRec.timestamp : Date.now(),
				};
			}
			const explicitAnchor = typeof det?.anchor === "string" && det.anchor.trim() ? det.anchor.trim() : undefined;
			const detSid = typeof det?.sessionId === "string" && det.sessionId.trim() ? det.sessionId.trim() : undefined;
			const fallbackSid = detSid || runningParsed?.sessionId;
			const anchor =
				explicitAnchor ||
				(fallbackSid
					? formatAnchor(
							fallbackSid,
							runningParsed?.sessionId === fallbackSid ? runningParsed.turn : 1,
							runningParsed?.configFingerprint || configFingerprint(config, resetNonce),
						)
					: undefined);
			const parsedNext = parseAnchor(anchor);
			if (parsedNext) runningParsed = parsedNext;
			const assistantMsg: AssistantMessage = {
				role: "assistant",
				api: ctx.model?.api ?? "gemini-web-tasks",
				provider: PROVIDER,
				model: ctx.model?.id ?? "auto:tasks",
				timestamp: typeof rawRec.timestamp === "number" ? rawRec.timestamp : Date.now(),
				content: [{ type: "text", text }],
				usage: noUsage(),
				stopReason: "stop",
				...(anchor ? { responseId: anchor } : {}),
			};
			return assistantMsg;
		});
		return changed ? { messages: projected } : undefined;
	});

	pi.on("session_start", (_event, ctx) => {
		disposed = false;
		latestCtx = ctx;
		branchGen += 1;
		queuedReconcile = null;
		queuedReconcileGen = -1;
		syncingInFlight = false;
		lastAdvancedAnchor = "";
		ensureFooterSlot();
		ensureChatBridge();
		ensureMuxParkedSub();
		stopAllPolling();
		postStreamBaseline = null;
		lastUnfinishedStreamText = "";
		uiState = createIdleUiState();
		emitRemoteBusy(false);
		renderLiveUi(ctx);
		updateStatus(ctx);
		if (process.env.PI_OFFLINE !== "1" && (selected(ctx) || isExplicitlyConfigured())) {
			void refreshCatalog(ctx).catch(() => {});
		}
		syncBranchAnchorAndReconcile(ctx, "session-start");
		syncActionBar(ctx);
	});

	pi.on("session_tree", (_event, ctx) => {
		latestCtx = ctx;
		branchGen += 1;
		queuedReconcile = null;
		queuedReconcileGen = -1;
		syncingInFlight = false;
		lastAdvancedAnchor = "";
		stopAllPolling();
		postStreamBaseline = null;
		lastUnfinishedStreamText = "";
		uiState = createIdleUiState();
		emitRemoteBusy(false);
		renderLiveUi(ctx);
		syncBranchAnchorAndReconcile(ctx, "tree");
		syncActionBar(ctx);
	});

	pi.on("model_select", async (event, ctx) => {
		latestCtx = ctx;
		if (revertingModelSelect) return;
		if (
			event.source !== "restore" &&
			event.previousModel &&
			(event.previousModel.provider === PROVIDER) !== (event.model.provider === PROVIDER)
		) {
			const entries = readBranchEntries(ctx);
			if (hasConversationTurns(entries) && typeof pi.setModel === "function") {
				let reverted: boolean | undefined;
				revertingModelSelect = true;
				try {
					reverted = await pi.setModel(event.previousModel);
				} finally {
					revertingModelSelect = false;
				}
				if (reverted !== false) {
					notifyUi(
						ctx,
						"Gemini Web runs in dedicated display chats. Use /new or /gw chats to open one.",
						"warning",
					);
					return;
				}
			}
		}
		if (!selected(ctx) && !uiState.remoteRunning) {
			stopStatusPolling();
		}
		renderLiveUi(ctx);
		updateStatus(ctx);
	});

	pi.on("session_shutdown", (_event, ctx) => {
		disposed = true;
		branchGen += 1;
		queuedReconcile = null;
		queuedReconcileGen = -1;
		syncingInFlight = false;
		stopAllPolling();
		postStreamBaseline = null;
		activeAnchor = null;
		lastPersistedAnchor = null;
		lastUnfinishedStreamText = "";
		lastAdvancedAnchor = "";
		uiState = createIdleUiState();
		emitRemoteBusy(false);
		const targetCtx = ctx ?? latestCtx;
		unmountActionBar(targetCtx);
		actionBarComp = null;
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
		unsubReconcile?.();
		unsubReconcile = null;
		unsubAction?.();
		unsubAction = null;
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
			notifyUi(ctx, "Gemini Web owns conversation memory, so Pi compaction is skipped.", "info");
		}
		return { cancel: true };
	});

	const runGeminiWebStatus = async (args: string | undefined, ctx: ExtensionContext): Promise<void> => {
		latestCtx = ctx;
		const rawArg = (args ?? "").trim();
		const lowerArg = rawArg.toLowerCase();
		if (lowerArg === "off" || lowerArg === "stop") {
			postStreamBaseline = null;
			stopAllPolling();
			uiState = createIdleUiState();
			renderLiveUi(ctx);
			emitRemoteBusy(false);
			notifyUi(ctx, "Stopped Gemini Web status watch.", "info");
			return;
		}

		let baseUrl: string;
		try {
			baseUrl = resolveServerUrl(config);
		} catch (err) {
			notifyUi(ctx, err instanceof Error ? err.message : String(err), "warning");
			return;
		}
		const apiKey = await resolveProviderApiKey(ctx);
		activeBaseUrl = baseUrl;
		activeApiKey = apiKey;

		if (!activeAnchor) {
			const restored = restoreBranchAnchor(ctx);
			const binding = findWebBindingEntry(ctx);
			activeAnchor =
				restored.anchor ??
				(binding
					? {
							version: 1,
							sessionId: binding.sessionId,
							cid: binding.cid,
							updatedAt: 0,
						}
					: null);
			lastPersistedAnchor = restored.persisted;
		}

		const isForeignArg = Boolean(rawArg && rawArg !== activeAnchor?.cid);
		const binding = findWebBindingEntry(ctx);
		const queryCid = rawArg || activeAnchor?.cid || uiState.cid;
		const querySessionId = rawArg ? "" : activeAnchor?.sessionId || uiState.sessionId || findLatestSessionId(ctx);
		const hasRequestHandle = !rawArg && Boolean(activeAnchor?.requestId);

		if (!queryCid && !querySessionId && !hasRequestHandle) {
			notifyUi(ctx, "No active Gemini Web session or chat ID found.", "info");
			return;
		}

		if (!queryCid && !querySessionId && hasRequestHandle) {
			await reconcileRemoteRun(ctx, { reason: "manual", forceWarn: true });
			return;
		}

		const res = await fetchChatLiveStatus(
			baseUrl,
			{
				cid: queryCid || undefined,
				sessionId: querySessionId || undefined,
				...(binding && !isForeignArg ? { account: binding.account } : {}),
				limit: 6,
			},
			{ apiKey },
		);

		if (!res.ok) {
			if (!isForeignArg && activeAnchor && !uiState.streamActive) {
				await reconcileRemoteRun(ctx, {
					reason: "manual",
					forceWarn: true,
					preFetchedStatus: res,
				});
				return;
			}
			notifyUi(ctx, `Gemini Web status check failed: ${res.error}`, "warning");
			return;
		}

		const remote = res.status;
		const matchesBranchCid = Boolean(
			!rawArg || (activeAnchor?.cid && (rawArg === activeAnchor.cid || remote.cid === activeAnchor.cid)),
		);
		const foreignWatch = Boolean(rawArg && !matchesBranchCid);

		notifyUi(ctx, formatStatusNotification(remote), "info");

		if (remote.running) {
			stopStatusPolling();
			if (!foreignWatch && activeAnchor && remote.cid && remote.cid !== activeAnchor.cid) {
				persistRunAnchor({ ...activeAnchor, cid: remote.cid });
			}
			uiState = applyRemoteStatus(
				{
					...createIdleUiState(),
					manualWatch: foreignWatch,
					cid: remote.cid || queryCid,
					sessionId: foreignWatch ? "" : querySessionId,
					startedAtMs: uiState.startedAtMs || Date.now(),
				},
				remote,
			);
			postStreamBaseline = { turnsCount: remote.turnsCount, latestRid: remote.latestRid };
			emitRemoteBusy(true);
			renderLiveUi(ctx);
			scheduleNextPoll(parkedInMux ? parkedPollIntervalMs : pollIntervalMs);
			return;
		}

		if (uiState.streamActive) {
			return;
		}

		if (foreignWatch) {
			postStreamBaseline = null;
			stopStatusPolling();
			uiState = {
				...createIdleUiState(),
				cid: activeAnchor?.cid ?? "",
				sessionId: activeAnchor?.sessionId ?? "",
			};
			renderLiveUi(ctx);
			emitRemoteBusy(false);
			return;
		}

		await reconcileRemoteRun(ctx, {
			reason: "manual",
			forceWarn: true,
			preFetchedStatus: res,
		});
	};

	const runGeminiWebSync = async (ctx: ExtensionContext | undefined): Promise<void> => {
		const targetCtx = ctx ?? latestCtx;
		if (disposed || !targetCtx) return;
		latestCtx = targetCtx;
		if (uiState.streamActive) {
			notifyUi(targetCtx, "Gemini Web reply is already streaming.", "info");
			return;
		}
		if (!activeAnchor) {
			const restored = restoreBranchAnchor(targetCtx);
			const binding = findWebBindingEntry(targetCtx);
			activeAnchor =
				restored.anchor ??
				(binding
					? {
							version: 1,
							sessionId: binding.sessionId,
							cid: binding.cid,
							updatedAt: 0,
						}
					: null);
			lastPersistedAnchor = restored.persisted;
		}
		const hasTarget = Boolean(
			activeAnchor?.cid ||
				activeAnchor?.sessionId ||
				activeAnchor?.requestId ||
				uiState.cid ||
				uiState.sessionId ||
				findWebBindingEntry(targetCtx)?.cid,
		);
		if (!hasTarget) {
			notifyUi(targetCtx, "No active Gemini Web chat to reload.", "info");
			return;
		}
		await reconcileRemoteRun(targetCtx, { reason: "manual", forceWarn: true, notifyResult: true });
	};

	const runGwCommand = async (args: string | undefined, ctx: ExtensionContext): Promise<void> => {
		const { registerGwCommand } = await loadCommandsModule();
		if (disposed) return;
		const holder: {
			handler: ((args: string, ctx: Parameters<typeof runGeminiWebStatus>[1]) => Promise<void>) | null;
		} = { handler: null };
		registerGwCommand(
			{
				registerCommand: (_name, def) => {
					holder.handler = def.handler as typeof holder.handler;
				},
			} as ExtensionAPI,
			{
				resolveAuth: async (authCtx) => {
					let baseUrl: string;
					try {
						baseUrl = resolveServerUrl(config);
					} catch (err) {
						return { error: err instanceof Error ? err.message : String(err) };
					}
					const apiKey = await resolveProviderApiKey(authCtx);
					activeBaseUrl = baseUrl;
					activeApiKey = apiKey;
					return { baseUrl, apiKey };
				},
				runStatus: async (statusCtx) => {
					await runGeminiWebStatus("", statusCtx);
				},
				runSync: async (syncCtx) => {
					await runGeminiWebSync(syncCtx);
				},
				getActiveCid: (cidCtx) => {
					const restored = activeAnchor ?? restoreBranchAnchor(cidCtx).anchor;
					return uiState.cid || restored?.cid || findWebBindingEntry(cidCtx)?.cid || "";
				},
				getActiveAccount: (acctCtx) => findWebBindingEntry(acctCtx)?.account,
				readBranchEntries: (branchCtx) => readBranchEntries(branchCtx),
				notify: (notifyCtx, msg, level) => notifyUi(notifyCtx, msg, level),
				onSelectChat: async (chat, selectCtx) => {
					const cid = chat.cid.trim();
					if (!cid) return;
					const switchFn = (selectCtx as { switchSession?: (path: string) => Promise<unknown> }).switchSession;
					if (typeof switchFn === "function") {
						const mat = await (await getOrCreateChatBridge()).openOrMaterializeChat({
							cid,
							account: chat.account ?? 0,
							targetCwd: selectCtx.cwd,
							title: chat.title,
						});
						await switchFn.call(selectCtx, mat.sessionFile);
						return;
					}
					const maybeNewSession = (selectCtx as { newSession?: () => Promise<unknown> }).newSession;
					if (typeof maybeNewSession !== "function") {
						notifyUi(selectCtx, "Run /gw chats from the command bar to switch sessions.", "warning");
						return;
					}
					await maybeNewSession.call(selectCtx);
					stopAllPolling();
					postStreamBaseline = null;
					lastUnfinishedStreamText = "";
					uiState = { ...createIdleUiState(), cid, manualWatch: true };
					persistRunAnchor({
						version: 1,
						sessionId: cid,
						cid,
						updatedAt: Date.now(),
					});
					renderLiveUi(selectCtx);
					updateStatus(selectCtx);
				},
			},
		);
		await holder.handler?.(args ?? "", ctx);
	};

	const runGeminiWebConfig = async (ctx: ExtensionContext): Promise<void> => {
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
				const [health, catalog] = await Promise.all([fetchServerHealth(baseUrl, { apiKey }), refreshCatalog(ctx)]);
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
	};

	const dispatchGeminiWebAction = async (
		action: GeminiWebActionId,
		ctx: ExtensionContext | undefined,
	): Promise<void> => {
		if (disposed || !ctx) return;
		if (action === "reload") {
			await runGeminiWebSync(ctx);
			return;
		}
		if (action === "status") {
			await runGeminiWebStatus("", ctx);
			return;
		}
		if (action === "chats") {
			const req = { handled: false };
			pi.events?.emit?.("session-mux:open-web-chats", req);
			if (!req.handled) {
				await runGwCommand("chats", ctx);
			}
			return;
		}
		if (action === "open") {
			await runGwCommand("open", ctx);
			return;
		}
		if (action === "save") {
			await runGwCommand("save", ctx);
			return;
		}
		if (action === "config") {
			await runGeminiWebConfig(ctx);
		}
	};

	pi.registerCommand("gemini-web-status", {
		description: "Check or watch live Gemini Web running status (/gemini-web-status [cid-or-url | off])",
		handler: async (args, ctx) => {
			await runGeminiWebStatus(args, ctx);
		},
	});

	pi.registerCommand("gw", {
		description: "Gemini Web viewer commands (/gw [status | sync | chats | open | save [path]])",
		handler: async (args, ctx) => {
			await runGwCommand(args, ctx);
		},
	});

	pi.registerCommand("gemini-web-config", {
		description: "Configure Gemini Web Tasks prompt toggles, server URL, and thread state",
		handler: async (_args, ctx) => {
			await runGeminiWebConfig(ctx);
		},
	});

	pi.registerShortcut?.(ACTION_BAR_SHORTCUT, {
		description: "Reload/sync latest Gemini Web chat turns",
		handler: async (ctx) => {
			if (selected(ctx) || findWebBindingEntry(ctx)) {
				await runGeminiWebSync(ctx);
			}
		},
	});
}
