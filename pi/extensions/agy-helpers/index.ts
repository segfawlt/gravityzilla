import { mkdirSync, watch } from "node:fs";
import { type ExtensionAPI, type ExtensionContext, getAgentDir } from "@earendil-works/pi-coding-agent";
import {
	type AcpBridgeState,
	createDefaultAcpBridgeState,
	emitAcpCompact,
	requestAcpMode,
	subscribeAcpBridge,
} from "../_shared/acp-bridge.ts";
import { DEFAULT_PI_AGY_CONFIG, type PiAgyConfig, readPiAgyConfig, updatePiAgySection } from "../_shared/config.ts";
import {
	AGY_ALIASES,
	AutoCompactTracker,
	AutoModeEnforcer,
	buildDeferredUserMessageContent,
	type DeferredPromptImage,
	didLastCompactTurnSucceed,
	extractAssistantTotalTokens,
	formatAliasMessage,
	formatTokenCount,
	isCompactCommandText,
	isPostCompactStaleUsage,
	MAX_THRESHOLD_TOKENS,
	MIN_THRESHOLD_TOKENS,
	parseModeCommand,
	parseThreshold,
	wasLastUserMessageCompact,
} from "./helpers.ts";

const WATCH_DEBOUNCE_MS = 120;
const WATCHED_AGENT_FILES = new Set(["pi-agy.json", "agy-autocompact.json"]);

interface DeferredPrompt {
	text: string;
	images?: readonly DeferredPromptImage[];
	expandPromptTemplates: boolean;
}

export default function agyHelpersExtension(pi: ExtensionAPI) {
	let config: PiAgyConfig = {
		...DEFAULT_PI_AGY_CONFIG,
		autoCompact: { ...DEFAULT_PI_AGY_CONFIG.autoCompact },
		autoMode: { ...DEFAULT_PI_AGY_CONFIG.autoMode },
	};
	let configLoaded = false;

	const reloadConfig = (): PiAgyConfig => {
		config = readPiAgyConfig(getAgentDir());
		configLoaded = true;
		return config;
	};

	const ensureConfig = (): PiAgyConfig => {
		return configLoaded ? config : reloadConfig();
	};

	const tracker = new AutoCompactTracker();
	const enforcer = new AutoModeEnforcer();
	let latestCtx: ExtensionContext | null = null;
	let latestBridgeState: AcpBridgeState = createDefaultAcpBridgeState();
	let modeRequestedForSession = false;
	let pendingDeferredPrompt: DeferredPrompt | null = null;
	let inFlightCompactDeferred: DeferredPrompt | null = null;
	let isShutDown = false;
	let agentWatcher: ReturnType<typeof watch> | null = null;
	let watchedAgentDir = "";
	let watchTimer: ReturnType<typeof setTimeout> | null = null;

	const applyExternalConfigSync = (): void => {
		if (isShutDown) return;
		let nextCfg: PiAgyConfig;
		try {
			nextCfg = readPiAgyConfig(getAgentDir(), { strict: true });
		} catch {
			return;
		}
		const enabledChanged = !configLoaded || nextCfg.autoCompact.enabled !== config.autoCompact.enabled;
		const thresholdChanged =
			!configLoaded || nextCfg.autoCompact.thresholdTokens !== config.autoCompact.thresholdTokens;
		const lockEnabledNow = nextCfg.autoMode.lock && (!configLoaded || !config.autoMode.lock);
		config = nextCfg;
		configLoaded = true;
		if (enabledChanged || thresholdChanged) {
			pi.events.emit("autocompact:changed", { ...config.autoCompact });
		}
		if (thresholdChanged) {
			emitAcpCompact(pi, { thresholdTokens: config.autoCompact.thresholdTokens });
		}
		if (lockEnabledNow) {
			maybeEnforceLockedAuto(latestBridgeState.mode);
		}
	};

	const stopAgentWatcher = (): void => {
		if (watchTimer) {
			clearTimeout(watchTimer);
			watchTimer = null;
		}
		try {
			agentWatcher?.close();
		} catch {}
		agentWatcher = null;
		watchedAgentDir = "";
	};

	const ensureAgentWatcher = (): void => {
		if (isShutDown) return;
		const agentDir = getAgentDir();
		if (agentWatcher && watchedAgentDir === agentDir) return;
		stopAgentWatcher();
		try {
			mkdirSync(agentDir, { recursive: true, mode: 0o700 });
		} catch {}
		try {
			const watcher = watch(agentDir, (_eventType, filename) => {
				const name = filename ? String(filename) : "";
				if (name && !WATCHED_AGENT_FILES.has(name)) return;
				if (watchTimer) clearTimeout(watchTimer);
				watchTimer = setTimeout(() => {
					watchTimer = null;
					applyExternalConfigSync();
				}, WATCH_DEBOUNCE_MS);
				watchTimer.unref?.();
			});
			(watcher as { unref?: () => void }).unref?.();
			watcher.on("error", () => {});
			agentWatcher = watcher;
			watchedAgentDir = agentDir;
		} catch {}
	};

	const readExplicitAgyModeFlag = (): string | undefined => {
		try {
			const flag = pi.getFlag("agy-mode");
			if (typeof flag === "string" && flag.trim()) {
				return flag.trim();
			}
		} catch {}
		return undefined;
	};

	const maybeRequestDefaultModeLazily = (ctx: ExtensionContext) => {
		if (modeRequestedForSession) return;
		if (ctx.model?.provider !== "antigravity") return;
		const flagMode = readExplicitAgyModeFlag();
		if (flagMode !== undefined) {
			modeRequestedForSession = true;
			return;
		}
		const { autoMode } = ensureConfig();
		const targetMode = autoMode.lock ? "auto" : autoMode.defaultMode;
		if (!targetMode) return;
		modeRequestedForSession = true;
		requestAcpMode(pi, targetMode);
	};

	const maybeEnforceLockedAuto = (observedMode: string | undefined) => {
		if (latestCtx?.model?.provider !== "antigravity") return;
		const { autoMode } = ensureConfig();
		if (!autoMode.lock) return;
		if (readExplicitAgyModeFlag() !== undefined) return;
		if (
			enforcer.shouldCorrectDrift({
				mode: latestCtx.mode,
				isAgy: true,
				observedMode,
				now: Date.now(),
			})
		) {
			requestAcpMode(pi, "auto");
		}
	};

	const evaluatePrePromptCompact = (ctx: ExtensionContext, text: string) => {
		const { autoCompact } = ensureConfig();
		const isAgy = ctx.model?.provider === "antigravity";
		const tokens = ctx.getContextUsage()?.tokens ?? null;
		const branch = ctx.sessionManager.getBranch();
		const decision = tracker.shouldCompactBeforePrompt({
			enabled: autoCompact.enabled,
			isAgy,
			tokens,
			threshold: autoCompact.thresholdTokens,
			isCompactInput: isCompactCommandText(text),
			isPostCompactStale: isPostCompactStaleUsage(branch),
		});
		return { decision, tokens, isAgy, branch, thresholdTokens: autoCompact.thresholdTokens };
	};

	for (const [name, description] of Object.entries(AGY_ALIASES)) {
		pi.registerCommand(name, {
			description,
			handler: async (args, ctx: ExtensionContext) => {
				if (ctx.model?.provider !== "antigravity") {
					ctx.ui.notify(`/${name} requires an Antigravity model (select one with Alt+P or /model).`, "warning");
					return;
				}
				const message = formatAliasMessage(name, args);
				if (ctx.isIdle()) {
					pendingDeferredPrompt = null;
					const { decision, tokens, thresholdTokens } = evaluatePrePromptCompact(ctx, message);
					if (decision.trigger && tokens != null) {
						pendingDeferredPrompt = { text: message, expandPromptTemplates: false };
						ctx.ui.notify(
							`Auto-compacting at ${formatTokenCount(tokens)} tokens (threshold ${formatTokenCount(thresholdTokens)}) before sending your message…`,
							"info",
						);
						pi.sendUserMessage("/compact");
						return;
					}
				}
				pi.sendUserMessage(message, ctx.isIdle() ? {} : { deliverAs: "followUp" });
			},
		});
	}

	pi.registerCommand("autocompact", {
		description: "Configure Antigravity 300k auto-compact (/autocompact [on | off | status | <tokens>])",
		handler: async (args, ctx: ExtensionContext) => {
			const cfg = ensureConfig();
			const raw = (args ?? "").trim().toLowerCase();
			if (!raw || raw === "status") {
				if (ctx.model?.provider === "gemini-web") {
					ctx.ui.notify("Gemini Web owns conversation memory (no Pi context meter or compaction).", "info");
					return;
				}
				const isAgy = ctx.model?.provider === "antigravity";
				const tokens = ctx.getContextUsage()?.tokens ?? null;
				const staleCompact = isAgy && isPostCompactStaleUsage(ctx.sessionManager.getBranch());
				const willCompactNext =
					!staleCompact &&
					tracker.shouldCompactBeforePrompt({
						enabled: cfg.autoCompact.enabled,
						isAgy,
						tokens,
						threshold: cfg.autoCompact.thresholdTokens,
						isCompactInput: false,
						isPostCompactStale: false,
					}).trigger;
				const currentStr = staleCompact
					? "compacted (updates next turn)"
					: tokens != null
						? `${formatTokenCount(tokens)}${willCompactNext ? " (will compact on next prompt)" : ""}`
						: "unknown";
				ctx.ui.notify(
					`Auto-compact: ${cfg.autoCompact.enabled ? "on" : "off"} · threshold: ${formatTokenCount(cfg.autoCompact.thresholdTokens)} · current: ${currentStr}`,
					"info",
				);
				return;
			}
			if (raw === "on") {
				config = updatePiAgySection(getAgentDir(), "autoCompact", { ...cfg.autoCompact, enabled: true });
				pi.events.emit("autocompact:changed", { ...config.autoCompact });
				ctx.ui.notify(
					`Auto-compact enabled (threshold ${formatTokenCount(config.autoCompact.thresholdTokens)}).`,
					"info",
				);
				return;
			}
			if (raw === "off") {
				config = updatePiAgySection(getAgentDir(), "autoCompact", { ...cfg.autoCompact, enabled: false });
				pi.events.emit("autocompact:changed", { ...config.autoCompact });
				ctx.ui.notify("Auto-compact disabled.", "info");
				return;
			}
			const parsed = parseThreshold(raw);
			if (parsed == null) {
				ctx.ui.notify(
					`Invalid threshold "${args.trim()}". Use e.g. 250k, 300k, or 400000 (${formatTokenCount(MIN_THRESHOLD_TOKENS)}–${formatTokenCount(MAX_THRESHOLD_TOKENS)}).`,
					"warning",
				);
				return;
			}
			config = updatePiAgySection(getAgentDir(), "autoCompact", { ...cfg.autoCompact, thresholdTokens: parsed });
			pi.events.emit("autocompact:changed", { ...config.autoCompact });
			emitAcpCompact(pi, { thresholdTokens: config.autoCompact.thresholdTokens });
			ctx.ui.notify(`Auto-compact threshold set to ${formatTokenCount(parsed)}.`, "info");
		},
	});

	pi.registerCommand("mode", {
		description: "Antigravity permission mode (/mode [auto | plan | default | lock | unlock | status])",
		handler: async (args, ctx: ExtensionContext) => {
			if (ctx.model?.provider !== "antigravity") {
				ctx.ui.notify("/mode requires an Antigravity model (select one with Alt+P or /model).", "warning");
				return;
			}
			const cfg = ensureConfig();
			const parsed = parseModeCommand(args);
			if (parsed.kind === "invalid") {
				ctx.ui.notify(
					`Unknown mode "${parsed.raw}". Usage: /mode [auto | plan | default | lock | unlock | status]`,
					"warning",
				);
				return;
			}
			if (parsed.kind === "status") {
				const currentMode = latestBridgeState.mode ?? latestBridgeState.wantedMode ?? "default";
				const lockStr = cfg.autoMode.lock ? "locked to auto" : "unlocked";
				ctx.ui.notify(`Antigravity permission mode: ${currentMode} (${lockStr}).`, "info");
				return;
			}
			if (parsed.kind === "lock") {
				config = updatePiAgySection(getAgentDir(), "autoMode", { ...cfg.autoMode, lock: true });
				requestAcpMode(pi, "auto");
				if (latestBridgeState.connected && latestBridgeState.cid) {
					pi.sendUserMessage(
						"/agy mode auto",
						ctx.isIdle()
							? { expandPromptTemplates: true }
							: { deliverAs: "followUp", expandPromptTemplates: true },
					);
				}
				ctx.ui.notify("Antigravity permission mode locked to auto.", "info");
				return;
			}
			if (parsed.kind === "unlock") {
				config = updatePiAgySection(getAgentDir(), "autoMode", { ...cfg.autoMode, lock: false });
				ctx.ui.notify("Antigravity permission mode unlocked (auto/plan/default allowed).", "info");
				return;
			}

			if (cfg.autoMode.lock && parsed.kind !== "auto") {
				ctx.ui.notify(
					`Antigravity permission mode is locked to auto. Run /mode unlock before switching to ${parsed.kind}.`,
					"info",
				);
				return;
			}

			requestAcpMode(pi, parsed.kind);
			if (latestBridgeState.connected && latestBridgeState.cid) {
				pi.sendUserMessage(
					`/agy mode ${parsed.kind}`,
					ctx.isIdle() ? { expandPromptTemplates: true } : { deliverAs: "followUp", expandPromptTemplates: true },
				);
				ctx.ui.notify(`Antigravity permission mode: ${parsed.kind}.`, "info");
			} else {
				ctx.ui.notify(`Antigravity permission mode set to ${parsed.kind} (applied on next connect).`, "info");
			}
		},
	});

	const unsubBridge = subscribeAcpBridge(
		pi,
		(bridgeState) => {
			latestBridgeState = bridgeState;
			maybeEnforceLockedAuto(bridgeState.mode);
		},
		{ emitInitial: true },
	);

	const unsubEnforceAuto = pi.events.on("agy:enforce-auto-mode", (data: unknown) => {
		const observedMode =
			data && typeof data === "object" && typeof (data as { observedMode?: unknown }).observedMode === "string"
				? (data as { observedMode: string }).observedMode
				: undefined;
		maybeEnforceLockedAuto(observedMode);
	});

	pi.on("session_start", (_event, ctx) => {
		isShutDown = false;
		latestCtx = ctx;
		reloadConfig();
		tracker.reset();
		enforcer.resetSession();
		modeRequestedForSession = false;
		pendingDeferredPrompt = null;
		inFlightCompactDeferred = null;
		if (ctx.mode === "tui" || ctx.hasUI) {
			ensureAgentWatcher();
		}
		emitAcpCompact(pi, { thresholdTokens: config.autoCompact.thresholdTokens });
		maybeRequestDefaultModeLazily(ctx);
	});

	pi.on("model_select", (_event, ctx) => {
		latestCtx = ctx;
		maybeRequestDefaultModeLazily(ctx);
	});

	pi.on("session_tree", (_event, ctx) => {
		latestCtx = ctx;
		tracker.reset();
		enforcer.resetSession();
		modeRequestedForSession = false;
		pendingDeferredPrompt = null;
		inFlightCompactDeferred = null;
		maybeRequestDefaultModeLazily(ctx);
	});

	pi.on("input", (event, ctx) => {
		latestCtx = ctx;
		if (event.source === "extension") return { action: "continue" };
		if (event.streamingBehavior !== undefined || !ctx.isIdle()) return { action: "continue" };
		if (!event.text.trim()) return { action: "continue" };

		pendingDeferredPrompt = null;
		const { decision, tokens, thresholdTokens } = evaluatePrePromptCompact(ctx, event.text);
		if (!decision.trigger || tokens == null) return { action: "continue" };

		pendingDeferredPrompt = {
			text: event.text,
			images: event.images,
			expandPromptTemplates: true,
		};
		ctx.ui.notify(
			`Auto-compacting at ${formatTokenCount(tokens)} tokens (threshold ${formatTokenCount(thresholdTokens)}) before sending your message…`,
			"info",
		);
		return { action: "transform", text: "/compact", images: [] };
	});

	pi.on("before_agent_start", async (event, ctx) => {
		latestCtx = ctx;
		const deferred = pendingDeferredPrompt;
		if (!deferred) return;
		if (
			ctx.model?.provider !== "antigravity" ||
			event.messageType !== "user" ||
			!isCompactCommandText(event.prompt)
		) {
			return;
		}

		pendingDeferredPrompt = null;
		inFlightCompactDeferred = deferred;
		tracker.markTriggered();
	});

	pi.on("turn_end", (event, ctx) => {
		latestCtx = ctx;
		if (ctx.model?.provider !== "antigravity") return;
		const branch = ctx.sessionManager.getBranch();
		if (wasLastUserMessageCompact(branch)) {
			tracker.onCompactTurnEnd();
			return;
		}
		const msgTokens = extractAssistantTotalTokens(event.message);
		if (msgTokens != null && msgTokens < ensureConfig().autoCompact.thresholdTokens) {
			tracker.noteObservedBelowThreshold();
		}
	});

	pi.on("agent_end", (_event, ctx) => {
		latestCtx = ctx;
		const cfg = ensureConfig();
		const isAgy = ctx.model?.provider === "antigravity";
		const tokens = ctx.getContextUsage()?.tokens ?? null;
		const branch = ctx.sessionManager.getBranch();
		if (wasLastUserMessageCompact(branch)) {
			tracker.onCompactTurnEnd();
			const deferred = inFlightCompactDeferred ?? pendingDeferredPrompt;
			inFlightCompactDeferred = null;
			pendingDeferredPrompt = null;

			if (isAgy && didLastCompactTurnSucceed(branch)) {
				const now = Date.now();
				pi.events.emit("autocompact:completed", { timestamp: now });
				emitAcpCompact(pi, {
					action: "completed",
					stale: true,
					thresholdTokens: cfg.autoCompact.thresholdTokens,
					lastCompactedAt: now,
				});
				ctx.ui.notify("Antigravity compacted context (token meter refreshes on next turn).", "info");
				if (deferred) {
					const content = buildDeferredUserMessageContent(deferred.text, deferred.images);
					pi.sendUserMessage(content, {
						...(ctx.isIdle() ? {} : { deliverAs: "followUp" as const }),
						expandPromptTemplates: deferred.expandPromptTemplates,
					});
				}
			} else if (isAgy) {
				emitAcpCompact(pi, {
					action: "failed",
					stale: false,
					reason: "compact_failed",
				});
				if (deferred) {
					if (typeof ctx.ui.setEditorText === "function") {
						ctx.ui.setEditorText(deferred.text);
					}
					const imgCount = deferred.images?.length ?? 0;
					const imgNote =
						imgCount > 0
							? ` (${imgCount} image attachment${imgCount === 1 ? "" : "s"} could not be restored to editor)`
							: "";
					ctx.ui.notify(`Auto-compact failed; restored prompt without auto-sending${imgNote}.`, "warning");
				} else {
					ctx.ui.notify("Antigravity compact did not complete.", "warning");
				}
			}
			return;
		}
		inFlightCompactDeferred = null;
		tracker.onNonCompactAgentEnd({ tokens, threshold: cfg.autoCompact.thresholdTokens });
	});

	pi.on("session_shutdown", () => {
		isShutDown = true;
		stopAgentWatcher();
		unsubBridge();
		unsubEnforceAuto();
		latestCtx = null;
		modeRequestedForSession = false;
		pendingDeferredPrompt = null;
		inFlightCompactDeferred = null;
	});
}
