import { mkdirSync, watch } from "node:fs";
import type { Api, Model } from "@earendil-works/pi-ai";
import { type ExtensionAPI, type ExtensionContext, getAgentDir } from "@earendil-works/pi-coding-agent";
import type { KeyId } from "@earendil-works/pi-tui";
import { readPiAgyConfig } from "../_shared/config.ts";
import {
	CANONICAL_EFFORTS,
	cleanModelName,
	cycleModel,
	DEFAULT_VISIBILITY_CONFIG,
	getSupportedEfforts,
	getVisibleModels,
	hasConversationMessages,
	hasExplicitCliModel,
	type ModelVisibilityConfig,
	normalizeVisibilityConfig,
	persistLastEffort,
	persistLastModel,
	readSavedDefaultModel,
	readSavedModelThinkingLevels,
	readVisibilityConfig,
	resolveProviderMetaMap,
	shouldPersistModel,
	shouldRestoreSavedDefaultModel,
	snapEffort,
	sortModelsForDisplay,
	stepEffort,
	type ThinkingLevel,
	writeVisibilityConfig,
} from "./helpers.ts";
import type { ModelEffortPicker } from "./picker.ts";

const WATCH_DEBOUNCE_MS = 120;
const WATCHED_AGENT_FILES = new Set(["pi-agy.json", "model-effort.json", "models.json", "auth.json", "settings.json"]);
const ACP_EVENT_MODELS_CHANGED = "models:catalog-changed";

function defaultSig(saved: { provider?: string; modelId?: string; thinkingLevel?: ThinkingLevel }): string {
	return `${saved.provider ?? ""}/${saved.modelId ?? ""}:${saved.thinkingLevel ?? ""}`;
}

export default function modelEffortExtension(pi: ExtensionAPI) {
	let pickerOpen = false;
	let activePicker: ModelEffortPicker | null = null;
	let closeActivePicker: (() => void) | null = null;
	let pickerModulePromise: Promise<typeof import("./picker.ts")> | null = null;
	const loadPickerModule = (): Promise<typeof import("./picker.ts")> => {
		if (!pickerModulePromise) {
			pickerModulePromise = import("./picker.ts").catch((err) => {
				pickerModulePromise = null;
				throw err;
			});
		}
		return pickerModulePromise;
	};
	let latestCtx: ExtensionContext | null = null;
	let agentWatcher: ReturnType<typeof watch> | null = null;
	let watchedAgentDir = "";
	let watchTimer: ReturnType<typeof setTimeout> | null = null;
	const changedNames = new Set<string>();
	let modelsRegistryDirty = false;
	let applyingExternalSync = 0;
	let localPersistCount = 0;
	let pendingSettingsCheck = false;
	let agentChangeInFlight = false;
	let lastWrittenVisibilitySig = "";
	let lastPersistedProvider = "";
	let lastPersistedModelId = "";
	let lastPersistedEffort: ThinkingLevel | "" = "";
	let lastPersistedDefaultSig = "";
	let isShutDown = false;
	let unsubMuxBlur: (() => void) | null = null;
	let unsubCatalogChanged: (() => void) | null = null;
	let persistChain = Promise.resolve();
	const setExpectedPersisted = (next: { provider?: string; modelId?: string; thinkingLevel?: ThinkingLevel | "" }) => {
		if (next.provider !== undefined) lastPersistedProvider = next.provider;
		if (next.modelId !== undefined) lastPersistedModelId = next.modelId;
		if (next.thinkingLevel !== undefined) lastPersistedEffort = next.thinkingLevel;
		lastPersistedDefaultSig = defaultSig({
			provider: lastPersistedProvider || undefined,
			modelId: lastPersistedModelId || undefined,
			thinkingLevel: (lastPersistedEffort || undefined) as ThinkingLevel | undefined,
		});
	};
	const enqueuePersist = (fn: (agentDir: string) => Promise<void>, updateExpectedSig: () => void) => {
		const agentDir = getAgentDir();
		const run = async () => {
			localPersistCount += 1;
			try {
				updateExpectedSig();
				await fn(agentDir);
			} finally {
				localPersistCount = Math.max(0, localPersistCount - 1);
				if (localPersistCount === 0 && pendingSettingsCheck && !isShutDown) {
					pendingSettingsCheck = false;
					changedNames.add("settings.json");
					void runAgentDirChange().catch(() => {});
				}
			}
		};
		persistChain = persistChain.then(run, run);
	};

	const getAllAvailableModels = (ctx: ExtensionContext): Model<Api>[] => {
		const available = ctx.modelRegistry.getAvailable();
		return available.length > 0 ? available : ctx.modelRegistry.getAll();
	};

	const refreshRegistryIfNeeded = async (ctx: ExtensionContext, force = false): Promise<void> => {
		if ((!force && !modelsRegistryDirty) || typeof ctx.modelRegistry?.refresh !== "function") return;
		modelsRegistryDirty = false;
		try {
			await ctx.modelRegistry.refresh({ allowNetwork: false });
		} catch {}
	};

	const buildPickerSnapshot = (ctx: ExtensionContext, visibilityOverride?: ModelVisibilityConfig) => {
		const agentDir = getAgentDir();
		let visibilityConfig = visibilityOverride ?? DEFAULT_VISIBILITY_CONFIG;
		if (!visibilityOverride) {
			try {
				visibilityConfig = readVisibilityConfig(agentDir);
			} catch {}
		}
		const available = getAllAvailableModels(ctx);
		const allAvailable = sortModelsForDisplay(available, visibilityConfig);
		const providerMeta = resolveProviderMetaMap(ctx.modelRegistry, [...new Set(allAvailable.map((m) => m.provider))]);
		const models = getVisibleModels(allAvailable, visibilityConfig, providerMeta);
		const savedModelEfforts = readSavedModelThinkingLevels(ctx.cwd, agentDir);
		return { visibilityConfig, allAvailable, providerMeta, models, savedModelEfforts };
	};

	const getSelectableModels = (ctx: ExtensionContext): Model<Api>[] => {
		let config = DEFAULT_VISIBILITY_CONFIG;
		try {
			config = readVisibilityConfig(getAgentDir());
		} catch {}
		const all = getAllAvailableModels(ctx);
		const providerMeta = resolveProviderMetaMap(ctx.modelRegistry, [...new Set(all.map((m) => m.provider))]);
		return getVisibleModels(all, config, providerMeta);
	};

	const reloadActivePicker = (ctx: ExtensionContext, skipVisibility = false): void => {
		if (!activePicker || isShutDown) return;
		const snap = buildPickerSnapshot(ctx);
		activePicker.reloadExternal({
			models: snap.models,
			allModels: snap.allAvailable,
			providerMeta: snap.providerMeta,
			...(skipVisibility ? {} : { visibilityConfig: snap.visibilityConfig }),
			activeModel: ctx.model,
			activeEffort: pi.getThinkingLevel(),
			savedModelEfforts: snap.savedModelEfforts,
		});
	};

	const syncBlankSessionFromDisk = async (ctx: ExtensionContext): Promise<void> => {
		const branch = ctx.sessionManager?.getBranch?.() ?? [];
		const isBlank = !hasConversationMessages(branch);
		if (!isBlank || hasExplicitCliModel()) return;
		const isIdle = ctx.isIdle?.() !== false;
		if (!isIdle) return;

		const saved = readSavedDefaultModel(ctx.cwd, getAgentDir());
		const sig = defaultSig(saved);
		if (sig === lastPersistedDefaultSig) return;
		if (!saved.provider || !saved.modelId || (saved.provider === "antigravity" && saved.modelId === "default")) {
			return;
		}
		const match = getAllAvailableModels(ctx).find((m) => m.provider === saved.provider && m.id === saved.modelId);
		if (!match) return;

		const targetEffort = saved.thinkingLevel
			? snapEffort(saved.thinkingLevel, getSupportedEfforts(match))
			: undefined;
		const modelDiffers = ctx.model?.provider !== match.provider || ctx.model?.id !== match.id;
		const effortDiffers = Boolean(targetEffort && pi.getThinkingLevel() !== targetEffort);
		if (!modelDiffers && !effortDiffers) {
			setExpectedPersisted({
				provider: match.provider,
				modelId: match.id,
				thinkingLevel: targetEffort ?? "",
			});
			lastPersistedDefaultSig = sig;
			return;
		}

		applyingExternalSync += 1;
		try {
			if (modelDiffers) {
				const ok = await pi.setModel(match);
				if (!ok || isShutDown) return;
			}
			if (isShutDown) return;
			if (targetEffort && pi.getThinkingLevel() !== targetEffort) {
				pi.setThinkingLevel(targetEffort);
			}
			setExpectedPersisted({
				provider: match.provider,
				modelId: match.id,
				thinkingLevel: targetEffort ?? "",
			});
			lastPersistedDefaultSig = sig;
			pi.events.emit("model-effort:changed", undefined);
		} finally {
			applyingExternalSync = Math.max(0, applyingExternalSync - 1);
		}
	};

	const runAgentDirChange = async (): Promise<void> => {
		if (agentChangeInFlight || isShutDown) return;
		agentChangeInFlight = true;
		try {
			while (!isShutDown && changedNames.size > 0) {
				const batch = new Set(changedNames);
				changedNames.clear();
				const hasUnknown = batch.has("");
				const registryChanged = hasUnknown || batch.has("models.json") || batch.has("auth.json");
				const settingsChanged = hasUnknown || batch.has("settings.json");
				const visChanged = hasUnknown || batch.has("pi-agy.json") || batch.has("model-effort.json");
				const onlyVisChanged = visChanged && !registryChanged && !settingsChanged;

				if (registryChanged) {
					modelsRegistryDirty = true;
					if ((activePicker || settingsChanged) && latestCtx) {
						await refreshRegistryIfNeeded(latestCtx, true);
					}
				}
				if (isShutDown) return;

				if (settingsChanged) {
					if (localPersistCount > 0) {
						pendingSettingsCheck = true;
					} else if (latestCtx) {
						await syncBlankSessionFromDisk(latestCtx);
					}
				}
				if (isShutDown) return;

				if (activePicker && latestCtx) {
					if (onlyVisChanged) {
						try {
							const nextVis = readVisibilityConfig(getAgentDir());
							const nextSig = JSON.stringify(normalizeVisibilityConfig(nextVis));
							if (nextSig === lastWrittenVisibilitySig) continue;
							lastWrittenVisibilitySig = "";
						} catch {}
					}
					reloadActivePicker(latestCtx, false);
				}
			}
		} finally {
			agentChangeInFlight = false;
		}
	};

	const stopAgentWatcher = (): void => {
		changedNames.clear();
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
				changedNames.add(name);
				if (watchTimer) clearTimeout(watchTimer);
				watchTimer = setTimeout(() => {
					watchTimer = null;
					void runAgentDirChange().catch(() => {});
				}, WATCH_DEBOUNCE_MS);
				watchTimer.unref?.();
			});
			(watcher as { unref?: () => void }).unref?.();
			watcher.on("error", () => {});
			agentWatcher = watcher;
			watchedAgentDir = agentDir;
		} catch {}
	};

	const openPicker = async (ctx: ExtensionContext, initialQuery = "", initialConfigMode = false) => {
		if (ctx.mode !== "tui") {
			ctx.ui.notify("Model & effort picker requires interactive TUI mode.", "info");
			return;
		}
		if (pickerOpen) return;

		latestCtx = ctx;
		await refreshRegistryIfNeeded(ctx);
		const available = getAllAvailableModels(ctx);
		if (available.length === 0) {
			ctx.ui.notify("No models available.", "warning");
			return;
		}
		let visibilityConfig: ModelVisibilityConfig;
		try {
			visibilityConfig = readVisibilityConfig(getAgentDir());
		} catch (err) {
			const msg = err instanceof Error ? err.message : String(err);
			ctx.ui.notify(`Cannot read model-effort config: ${msg}`, "warning");
			return;
		}
		const { allAvailable, providerMeta, models, savedModelEfforts } = buildPickerSnapshot(ctx, visibilityConfig);

		pickerOpen = true;
		try {
			const { ModelEffortPicker } = await loadPickerModule();
			if (isShutDown) return;
			await ctx.ui.custom<void>(
				(tui, theme, _kb, done) => {
					closeActivePicker = () => done(undefined);
					const picker = new ModelEffortPicker({
						models,
						allModels: allAvailable,
						providerMeta,
						visibilityConfig,
						savedModelEfforts,
						initialConfigMode,
						initialModel: ctx.model,
						initialEffort: pi.getThinkingLevel(),
						initialQuery,
						tui,
						getTheme: () => ctx.ui.theme ?? theme,
						onVisibilityChange: (next) => {
							try {
								const nextSig = JSON.stringify(normalizeVisibilityConfig(next));
								writeVisibilityConfig(getAgentDir(), next);
								lastWrittenVisibilitySig = nextSig;
							} catch (err) {
								const msg = err instanceof Error ? err.message : String(err);
								ctx.ui.notify(`Failed to save model visibility config: ${msg}`, "warning");
							}
						},
						onCancel: () => done(undefined),
						onApply: async (model, effort) => {
							const ok = await pi.setModel(model);
							if (!ok) {
								ctx.ui.notify(`Cannot switch to ${model.provider}/${model.id}: missing auth.`, "warning");
								return;
							}
							if (effort) {
								pi.setThinkingLevel(effort);
							}
							if (shouldPersistModel(model)) {
								enqueuePersist(
									(agentDir) => persistLastModel(ctx.cwd, agentDir, model, effort),
									() =>
										setExpectedPersisted({
											provider: model.provider,
											modelId: model.id,
											...(effort ? { thinkingLevel: effort } : {}),
										}),
								);
							}
							pi.events.emit("model-effort:changed", undefined);
							done(undefined);
							const label = cleanModelName(model);
							ctx.ui.notify(effort ? `Model: ${label} (${effort})` : `Model: ${label}`, "info");
						},
					});
					activePicker = picker;
					return picker;
				},
				{
					overlay: true,
					overlayOptions: () => ({
						anchor: "center",
						width: "68%",
						minWidth: 52,
						maxHeight: "80%",
					}),
				},
			);
		} finally {
			activePicker = null;
			closeActivePicker = null;
			pickerOpen = false;
		}
	};

	const adjustEffort = (ctx: ExtensionContext, delta: -1 | 1) => {
		const model = ctx.model;
		if (!model) {
			ctx.ui.notify("No active model.", "warning");
			return;
		}
		const supported = getSupportedEfforts(model);
		if (supported.length === 0) {
			ctx.ui.notify(`${model.name || model.id} has no effort options.`, "info");
			return;
		}
		const current = pi.getThinkingLevel();
		const res = stepEffort(current, supported, delta);
		if (!res.ok) {
			ctx.ui.notify(`${model.name || model.id} has no effort options.`, "info");
			return;
		}
		pi.setThinkingLevel(res.level);
		pi.events.emit("model-effort:changed", undefined);
		if (!res.changed) {
			const edge = delta > 0 ? "highest" : "lowest";
			ctx.ui.notify(`Effort already at ${edge}: ${res.level}`, "info");
			return;
		}
		ctx.ui.notify(`Effort: ${res.level}`, "info");
	};

	const swapModel = async (ctx: ExtensionContext, delta: -1 | 1) => {
		latestCtx = ctx;
		await refreshRegistryIfNeeded(ctx);
		const models = getSelectableModels(ctx);
		if (models.length === 0) {
			ctx.ui.notify("No models available.", "warning");
			return;
		}
		const currentEffort = pi.getThinkingLevel();
		const next = cycleModel(models, ctx.model, delta, currentEffort);
		if (!next) return;
		const ok = await pi.setModel(next.model);
		if (!ok) {
			ctx.ui.notify(`Cannot switch to ${next.model.provider}/${next.model.id}: missing auth.`, "warning");
			return;
		}
		if (next.effort) {
			pi.setThinkingLevel(next.effort);
		}
		pi.events.emit("model-effort:changed", undefined);
		const label = cleanModelName(next.model);
		ctx.ui.notify(next.effort ? `Model: ${label} (${next.effort})` : `Model: ${label}`, "info");
	};

	const { keymaps } = readPiAgyConfig(getAgentDir());

	pi.registerShortcut(keymaps.modelPicker as KeyId, {
		description: "Open unified Model & Reasoning Effort selector",
		handler: (ctx) => openPicker(ctx),
	});

	// Default KeymapsConfig slots map alt+] (effort+), alt+[ (effort-), alt+m (next model).
	pi.registerShortcut(keymaps.nextModel as KeyId, {
		description: "Increase reasoning effort",
		handler: (ctx) => adjustEffort(ctx, 1),
	});

	pi.registerShortcut(keymaps.prevModel as KeyId, {
		description: "Decrease reasoning effort",
		handler: (ctx) => adjustEffort(ctx, -1),
	});

	pi.registerShortcut(keymaps.cycleEffort as KeyId, {
		description: "Cycle to next available model",
		handler: (ctx) => swapModel(ctx, 1),
	});

	pi.registerCommand("models", {
		description: "Open unified Model & Reasoning Effort selector (pass 'config' for visibility config)",
		handler: async (args, ctx) => {
			const trimmed = (args ?? "").trim();
			if (trimmed.toLowerCase() === "config") {
				await openPicker(ctx, "", true);
				return;
			}
			await openPicker(ctx, trimmed, false);
		},
	});

	pi.registerCommand("effort", {
		description: "Set or pick reasoning effort (off | minimal | low | medium | high | xhigh | max)",
		handler: async (args, ctx) => {
			const raw = (args ?? "").trim().toLowerCase();
			if (!raw) {
				await openPicker(ctx);
				return;
			}
			if (!CANONICAL_EFFORTS.includes(raw as ThinkingLevel)) {
				ctx.ui.notify(`Unknown effort "${raw}". Valid: ${CANONICAL_EFFORTS.join(", ")}`, "warning");
				return;
			}
			const model = ctx.model;
			if (!model) {
				ctx.ui.notify("No active model.", "warning");
				return;
			}
			const supported = getSupportedEfforts(model);
			if (supported.length === 0) {
				ctx.ui.notify(`${model.name || model.id} has no effort options.`, "info");
				return;
			}
			const requested = raw as ThinkingLevel;
			const applied = (supported.includes(requested) ? requested : snapEffort(requested, supported)) ?? requested;
			pi.setThinkingLevel(applied);
			pi.events.emit("model-effort:changed", undefined);
			if (applied !== requested) {
				ctx.ui.notify(
					`${model.name || model.id} does not support "${requested}"; set effort to ${applied}.`,
					"info",
				);
			} else {
				ctx.ui.notify(`Effort: ${applied}`, "info");
			}
		},
	});

	pi.on("model_select", (event, ctx) => {
		latestCtx = ctx;
		if (applyingExternalSync > 0) return;
		if (shouldPersistModel(event.model, event.source)) {
			enqueuePersist(
				(agentDir) => persistLastModel(ctx.cwd, agentDir, event.model),
				() => setExpectedPersisted({ provider: event.model.provider, modelId: event.model.id }),
			);
		}
	});

	pi.on("thinking_level_select", (event, ctx) => {
		latestCtx = ctx;
		if (applyingExternalSync > 0) return;
		if (ctx.model && shouldPersistModel(ctx.model)) {
			enqueuePersist(
				(agentDir) => persistLastEffort(ctx.cwd, agentDir, ctx.model, event.level),
				() => setExpectedPersisted({ thinkingLevel: event.level }),
			);
		}
	});

	const attachEventListeners = (): void => {
		unsubMuxBlur?.();
		unsubMuxBlur =
			pi.events?.on?.("mux:blur", () => {
				closeActivePicker?.();
			}) ?? null;
		unsubCatalogChanged?.();
		unsubCatalogChanged =
			pi.events?.on?.(ACP_EVENT_MODELS_CHANGED, () => {
				if (activePicker && latestCtx) {
					reloadActivePicker(latestCtx, false);
				}
			}) ?? null;
	};

	attachEventListeners();

	pi.on("session_shutdown", () => {
		isShutDown = true;
		pendingSettingsCheck = false;
		stopAgentWatcher();
		closeActivePicker?.();
		activePicker = null;
		latestCtx = null;
		unsubMuxBlur?.();
		unsubMuxBlur = null;
		unsubCatalogChanged?.();
		unsubCatalogChanged = null;
	});

	pi.on("session_start", async (event, ctx) => {
		isShutDown = false;
		pendingSettingsCheck = false;
		latestCtx = ctx;
		attachEventListeners();
		if (ctx.mode === "tui" || ctx.hasUI) {
			ensureAgentWatcher();
		}
		const saved = readSavedDefaultModel(ctx.cwd, getAgentDir());
		setExpectedPersisted({
			provider: saved.provider ?? "",
			modelId: saved.modelId ?? "",
			thinkingLevel: saved.thinkingLevel ?? "",
		});
		const branch = ctx.sessionManager?.getBranch?.() ?? [];
		if (
			!shouldRestoreSavedDefaultModel({
				reason: event.reason,
				currentModel: ctx.model,
				saved,
				branch,
			})
		) {
			return;
		}
		const available = ctx.modelRegistry.getAvailable();
		const pool = available.length > 0 ? available : ctx.modelRegistry.getAll();
		const match = pool.find((m) => m.provider === saved.provider && m.id === saved.modelId);
		if (!match) return;
		applyingExternalSync += 1;
		try {
			const ok = await pi.setModel(match);
			if (ok && !isShutDown && saved.thinkingLevel) {
				const supported = getSupportedEfforts(match);
				const snapped = snapEffort(saved.thinkingLevel, supported);
				if (snapped) {
					pi.setThinkingLevel(snapped);
				}
			}
		} finally {
			applyingExternalSync = Math.max(0, applyingExternalSync - 1);
		}
		if (!isShutDown) {
			pi.events.emit("model-effort:changed", undefined);
		}
	});
}
