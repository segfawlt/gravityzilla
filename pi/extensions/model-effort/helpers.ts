import type { Api, Model } from "@earendil-works/pi-ai";
import { SettingsManager } from "@earendil-works/pi-coding-agent";
import { normalizeModelEffortSection, readPiAgyConfig, updatePiAgySection } from "../_shared/config.ts";
import {
	CLEAN_NAME_OVERRIDES,
	PREFERRED_ANTIGRAVITY_ORDER,
	CANONICAL_EFFORTS as SHARED_CANONICAL_EFFORTS,
	cleanModelName as sharedCleanModelName,
	type CanonicalEffort as ThinkingLevel,
} from "../_shared/models.ts";

export type { ThinkingLevel };

export const CANONICAL_EFFORTS: readonly ThinkingLevel[] = SHARED_CANONICAL_EFFORTS;
export { CLEAN_NAME_OVERRIDES, PREFERRED_ANTIGRAVITY_ORDER };

export interface ModelVisibilityConfig {
	hiddenProviders: string[];
	hiddenModels: string[];
	shownModels?: string[];
}

export const DEFAULT_VISIBILITY_CONFIG: ModelVisibilityConfig = {
	hiddenProviders: [],
	hiddenModels: [],
	shownModels: [],
};

export type EffortStepResult =
	| { ok: true; level: ThinkingLevel; changed: boolean }
	| { ok: false; reason: "unsupported" };

export interface ModelCycleResult {
	model: Model<Api>;
	effort: ThinkingLevel | undefined;
	supported: ThinkingLevel[];
}

export function modelKey(model: Pick<Model<Api>, "provider" | "id">): string {
	return `${model.provider}/${model.id}`;
}

export function normalizeVisibilityConfig(raw: unknown): ModelVisibilityConfig {
	return normalizeModelEffortSection(raw);
}

export function readVisibilityConfig(agentDir: string): ModelVisibilityConfig {
	return readPiAgyConfig(agentDir).modelEffort;
}

export function writeVisibilityConfig(agentDir: string, config: ModelVisibilityConfig): void {
	const normalized = normalizeVisibilityConfig(config);
	updatePiAgySection(agentDir, "modelEffort", {
		hiddenProviders: normalized.hiddenProviders,
		hiddenModels: normalized.hiddenModels,
		shownModels: normalized.shownModels ?? [],
	});
}

export function isHiddenModel(
	model: Pick<Model<Api>, "provider" | "id">,
	config: ModelVisibilityConfig = DEFAULT_VISIBILITY_CONFIG,
): boolean {
	const key = modelKey(model);
	if (config.hiddenModels.includes(key)) return true;
	if (config.shownModels?.includes(key)) return false;
	return config.hiddenProviders.includes(model.provider);
}

export function sortModelsForDisplay(models: readonly Model<Api>[]): Model<Api>[] {
	return [...models].sort((a, b) => {
		const aOrder = a.provider === "antigravity" ? PREFERRED_ANTIGRAVITY_ORDER.indexOf(a.id) : -1;
		const bOrder = b.provider === "antigravity" ? PREFERRED_ANTIGRAVITY_ORDER.indexOf(b.id) : -1;
		if (aOrder >= 0 && bOrder >= 0) return aOrder - bOrder;
		if (aOrder >= 0) return -1;
		if (bOrder >= 0) return 1;
		return 0;
	});
}

export function getVisibleModels(
	models: readonly Model<Api>[],
	config: ModelVisibilityConfig = DEFAULT_VISIBILITY_CONFIG,
): Model<Api>[] {
	const visible = models.filter((m) => !isHiddenModel(m, config));
	const base = visible.length > 0 ? visible : [...models];
	return sortModelsForDisplay(base);
}

export function toggleModelVisibility(
	config: ModelVisibilityConfig,
	model: Pick<Model<Api>, "provider" | "id">,
): ModelVisibilityConfig {
	const key = modelKey(model);
	const hidden = isHiddenModel(model, config);
	const hiddenProviders = [...config.hiddenProviders];
	const hiddenModels = new Set(config.hiddenModels);
	const shownModels = new Set(config.shownModels ?? []);

	if (hidden) {
		hiddenModels.delete(key);
		if (hiddenProviders.includes(model.provider)) {
			shownModels.add(key);
		}
	} else {
		shownModels.delete(key);
		if (!hiddenProviders.includes(model.provider)) {
			hiddenModels.add(key);
		}
	}

	return normalizeVisibilityConfig({
		hiddenProviders,
		hiddenModels: [...hiddenModels],
		shownModels: [...shownModels],
	});
}

export function toggleProviderVisibility(config: ModelVisibilityConfig, provider: string): ModelVisibilityConfig {
	const hiddenProviders = new Set(config.hiddenProviders);
	if (hiddenProviders.has(provider)) {
		hiddenProviders.delete(provider);
	} else {
		hiddenProviders.add(provider);
	}
	const prefix = `${provider}/`;
	const shownModels = (config.shownModels ?? []).filter((key) => !key.startsWith(prefix));
	return normalizeVisibilityConfig({
		hiddenProviders: [...hiddenProviders],
		hiddenModels: [...config.hiddenModels],
		shownModels,
	});
}

export function cleanModelName(model: Pick<Model<Api>, "provider" | "id" | "name">): string {
	return sharedCleanModelName(model);
}

export function getSupportedEfforts(
	model: Pick<Model<Api>, "reasoning" | "thinkingLevelMap"> | null | undefined,
): ThinkingLevel[] {
	if (!model?.reasoning) return [];
	const map = model.thinkingLevelMap;
	if (!map) return [...CANONICAL_EFFORTS];
	return CANONICAL_EFFORTS.filter((level) => map[level] != null);
}

export function snapEffort(
	current: ThinkingLevel | undefined,
	supported: readonly ThinkingLevel[],
): ThinkingLevel | undefined {
	if (supported.length === 0) return undefined;
	if (current && supported.includes(current)) return current;
	const targetIdx = current ? CANONICAL_EFFORTS.indexOf(current) : -1;
	if (targetIdx < 0) {
		return supported.includes("medium") ? "medium" : supported[0];
	}
	const first = supported[0];
	if (!first) return undefined;
	let best: ThinkingLevel = first;
	let bestDist = Number.POSITIVE_INFINITY;
	for (const candidate of supported) {
		const dist = Math.abs(CANONICAL_EFFORTS.indexOf(candidate) - targetIdx);
		if (dist < bestDist) {
			bestDist = dist;
			best = candidate;
		}
	}
	return best;
}

export function stepEffort(
	current: ThinkingLevel | undefined,
	supported: readonly ThinkingLevel[],
	delta: -1 | 1,
): EffortStepResult {
	if (supported.length === 0) return { ok: false, reason: "unsupported" };
	let idx = current ? supported.indexOf(current) : -1;
	if (idx < 0) {
		const snapped = snapEffort(current, supported);
		idx = snapped ? supported.indexOf(snapped) : 0;
	}
	const nextIdx = Math.max(0, Math.min(supported.length - 1, idx + delta));
	const level = supported[nextIdx];
	if (!level) return { ok: false, reason: "unsupported" };
	return {
		ok: true,
		level,
		changed: level !== current,
	};
}

export function cycleModel(
	models: readonly Model<Api>[],
	currentModel: Pick<Model<Api>, "provider" | "id"> | null | undefined,
	delta: -1 | 1,
	currentEffort?: ThinkingLevel,
): ModelCycleResult | null {
	if (models.length === 0) return null;
	const currentKey = currentModel ? modelKey(currentModel) : "";
	const curIdx = models.findIndex((m) => modelKey(m) === currentKey);
	const baseIdx = Math.max(curIdx, 0);
	const nextIdx = (((baseIdx + delta) % models.length) + models.length) % models.length;
	const model = models[nextIdx];
	if (!model) return null;
	const supported = getSupportedEfforts(model);
	const effort = snapEffort(currentEffort, supported);
	return { model, effort, supported };
}

export function filterModels(models: readonly Model<Api>[], query: string): Model<Api>[] {
	const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
	if (tokens.length === 0) return [...models];
	return models.filter((m) => {
		const hay = `${cleanModelName(m)} ${m.provider} ${m.id} ${m.name}`.toLowerCase();
		return tokens.every((tok) => hay.includes(tok));
	});
}

export function shouldPersistModel(
	model: Pick<Model<Api>, "provider" | "id"> | null | undefined,
	source?: string,
): boolean {
	if (!model || source === "restore") return false;
	if (model.provider === "antigravity" && model.id === "default") return false;
	return true;
}

export async function persistLastModel(
	cwd: string,
	agentDir: string,
	model: Pick<Model<Api>, "provider" | "id">,
	effort?: ThinkingLevel,
): Promise<void> {
	try {
		const sm = SettingsManager.create(cwd, agentDir);
		sm.setDefaultModelAndProvider(model.provider, model.id);
		if (effort) {
			sm.setModelThinkingLevel(model.provider, model.id, effort);
			sm.setDefaultThinkingLevel(effort);
		}
		await sm.flush();
	} catch {}
}

export async function persistLastEffort(
	cwd: string,
	agentDir: string,
	model: Pick<Model<Api>, "provider" | "id"> | null | undefined,
	effort: ThinkingLevel,
): Promise<void> {
	try {
		const sm = SettingsManager.create(cwd, agentDir);
		if (model && shouldPersistModel(model)) {
			sm.setModelThinkingLevel(model.provider, model.id, effort);
		}
		sm.setDefaultThinkingLevel(effort);
		await sm.flush();
	} catch {}
}

export function readSavedDefaultModel(
	cwd: string,
	agentDir: string,
): { provider?: string; modelId?: string; thinkingLevel?: ThinkingLevel } {
	try {
		const sm = SettingsManager.create(cwd, agentDir);
		const provider = sm.getDefaultProvider();
		const modelId = sm.getDefaultModel();
		const perModel = provider && modelId ? sm.getModelThinkingLevel(provider, modelId) : undefined;
		const thinkingLevel = perModel ?? sm.getDefaultThinkingLevel();
		return { provider, modelId, thinkingLevel };
	} catch {
		return {};
	}
}
