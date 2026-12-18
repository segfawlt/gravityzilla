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
	type ModelVisibilityConfig,
	persistLastEffort,
	persistLastModel,
	readSavedDefaultModel,
	readVisibilityConfig,
	resolveProviderMetaMap,
	shouldPersistModel,
	snapEffort,
	sortModelsForDisplay,
	stepEffort,
	type ThinkingLevel,
	writeVisibilityConfig,
} from "./helpers.ts";
import { ModelEffortPicker } from "./picker.ts";

export default function modelEffortExtension(pi: ExtensionAPI) {
	let pickerOpen = false;
	let persistChain = Promise.resolve();
	const enqueuePersist = (fn: () => Promise<void>) => {
		persistChain = persistChain.then(fn, fn);
	};

	const getAllAvailableModels = (ctx: ExtensionContext): Model<Api>[] => {
		const available = ctx.modelRegistry.getAvailable();
		return available.length > 0 ? available : ctx.modelRegistry.getAll();
	};

	const getSelectableModels = (ctx: ExtensionContext): Model<Api>[] => {
		let config = DEFAULT_VISIBILITY_CONFIG;
		try {
			config = readVisibilityConfig(getAgentDir());
		} catch {}
		return getVisibleModels(getAllAvailableModels(ctx), config);
	};

	const openPicker = async (ctx: ExtensionContext, initialQuery = "", initialConfigMode = false) => {
		if (ctx.mode !== "tui") {
			ctx.ui.notify("Model & effort picker requires interactive TUI mode.", "info");
			return;
		}
		if (pickerOpen) return;

		const allAvailable = sortModelsForDisplay(getAllAvailableModels(ctx));
		if (allAvailable.length === 0) {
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
		const models = getVisibleModels(allAvailable, visibilityConfig);
		const providerMeta = resolveProviderMetaMap(ctx.modelRegistry, [...new Set(allAvailable.map((m) => m.provider))]);

		pickerOpen = true;
		try {
			await ctx.ui.custom<void>(
				(tui, theme, _kb, done) =>
					new ModelEffortPicker({
						models,
						allModels: allAvailable,
						providerMeta,
						visibilityConfig,
						initialConfigMode,
						initialModel: ctx.model,
						initialEffort: pi.getThinkingLevel(),
						initialQuery,
						tui,
						getTheme: () => ctx.ui.theme ?? theme,
						onVisibilityChange: (next) => {
							try {
								writeVisibilityConfig(getAgentDir(), next);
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
								enqueuePersist(() => persistLastModel(ctx.cwd, getAgentDir(), model, effort));
							}
							pi.events.emit("model-effort:changed", undefined);
							done(undefined);
							const label = cleanModelName(model);
							ctx.ui.notify(effort ? `Model: ${label} (${effort})` : `Model: ${label}`, "info");
						},
					}),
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

	// Default KeymapsConfig slots map alt+] (effort+), alt+[ (effort-), alt+n (next model).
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
		if (shouldPersistModel(event.model, event.source)) {
			enqueuePersist(() => persistLastModel(ctx.cwd, getAgentDir(), event.model));
		}
	});

	pi.on("thinking_level_select", (event, ctx) => {
		if (ctx.model && shouldPersistModel(ctx.model)) {
			enqueuePersist(() => persistLastEffort(ctx.cwd, getAgentDir(), ctx.model, event.level));
		}
	});

	pi.on("session_start", async (event, ctx) => {
		if (
			(event.reason === "new" || event.reason === "startup") &&
			ctx.model?.provider === "antigravity" &&
			ctx.model.id === "default"
		) {
			const saved = readSavedDefaultModel(ctx.cwd, getAgentDir());
			if (saved.provider && saved.modelId && !(saved.provider === "antigravity" && saved.modelId === "default")) {
				const available = ctx.modelRegistry.getAvailable();
				const pool = available.length > 0 ? available : ctx.modelRegistry.getAll();
				const match = pool.find((m) => m.provider === saved.provider && m.id === saved.modelId);
				if (match) {
					const ok = await pi.setModel(match);
					if (ok && saved.thinkingLevel) {
						const supported = getSupportedEfforts(match);
						const snapped = snapEffort(saved.thinkingLevel, supported);
						if (snapped) {
							pi.setThinkingLevel(snapped);
						}
					}
					pi.events.emit("model-effort:changed", undefined);
				}
			}
		}
	});
}
