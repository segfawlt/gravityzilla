import type { Api, Model } from "@earendil-works/pi-ai";
import type { Theme } from "@earendil-works/pi-coding-agent";
import {
	type Component,
	decodePrintableKey,
	isKeyRelease,
	matchesKey,
	type TUI,
	truncateToWidth,
	visibleWidth,
} from "@earendil-works/pi-tui";
import { createPanelTheme, type PanelTheme } from "../_shared/panel-theme.ts";
import { VisualRangeSelection } from "../_shared/visual-select.ts";
import { deleteWordBackward } from "../_shared/word-edit.ts";
import {
	cleanModelName,
	DEFAULT_VISIBILITY_CONFIG,
	filterModels,
	getSupportedEfforts,
	getVisibleModels,
	groupModelsByProvider,
	isHiddenModel,
	isProviderHidden,
	type ModelVisibilityConfig,
	modelKey,
	normalizeVisibilityConfig,
	type ProviderMeta,
	type ProviderSourceKind,
	reorderModelsInProvider,
	reorderProviders,
	resetModelOrder,
	resetProviderOrder,
	setModelsVisibility,
	setProvidersVisibility,
	snapEffort,
	sortModelsForDisplay,
	stepEffort,
	type ThinkingLevel,
	toggleProviderVisibility,
} from "./helpers.ts";

function paintRow(content: string, width: number, pt: PanelTheme): string {
	const innerW = Math.max(4, width - 4);
	const truncated = truncateToWidth(content, innerW, "…");
	const pad = Math.max(0, innerW - visibleWidth(truncated));
	const border = pt.fg("border", "│");
	return pt.paintSurface("modal", `${border} ${truncated}${" ".repeat(pad)} ${border}`);
}

function decodedChar(data: string): string | undefined {
	return decodePrintableKey(data) ?? (data.length === 1 && data >= " " && data !== "\x7f" ? data : undefined);
}

const EFFORT_SHORT: Record<ThinkingLevel, string> = {
	off: "off",
	minimal: "min",
	low: "low",
	medium: "med",
	high: "high",
	xhigh: "xhigh",
	max: "max",
};

const SOURCE_BADGE_LABEL: Record<ProviderSourceKind, string> = {
	extension: "ext",
	"models.json": "models.json",
	auth: "auth",
	env: "env",
	runtime: "runtime",
	"built-in": "built-in",
};

const PAGE_STEP = 6;

interface ProviderEntry {
	id: string;
	displayName: string;
	source: ProviderSourceKind;
	sourceDetail?: string;
	models: Model<Api>[];
}

type ModelDisplayRow =
	| {
			kind: "header";
			provider: string;
			count: number;
			shownCount: number;
			providerHidden: boolean;
	  }
	| { kind: "model"; model: Model<Api>; modelIndex: number };

export interface ModelEffortPickerOptions {
	models: Model<Api>[];
	allModels?: Model<Api>[];
	providerMeta?: ReadonlyMap<string, ProviderMeta>;
	visibilityConfig?: ModelVisibilityConfig;
	savedModelEfforts?: ReadonlyMap<string, ThinkingLevel>;
	initialConfigMode?: boolean;
	initialModel?: Model<Api>;
	initialEffort: ThinkingLevel;
	initialQuery?: string;
	tui: TUI;
	getTheme: () => Theme | undefined;
	onApply: (model: Model<Api>, effort: ThinkingLevel | undefined) => void | Promise<void>;
	onVisibilityChange?: (config: ModelVisibilityConfig) => void | Promise<void>;
	onCancel: () => void;
}

export interface ModelEffortExternalReload {
	models: Model<Api>[];
	allModels?: Model<Api>[];
	providerMeta?: ReadonlyMap<string, ProviderMeta>;
	visibilityConfig?: ModelVisibilityConfig;
	activeModel?: Model<Api>;
	activeEffort?: ThinkingLevel;
	savedModelEfforts?: ReadonlyMap<string, ThinkingLevel>;
}

export class ModelEffortPicker implements Component {
	#hasExplicitAllModels: boolean;
	#unfilteredInitialModels: Model<Api>[];
	#catalogModels: Model<Api>[];
	#providerMeta?: ReadonlyMap<string, ProviderMeta>;
	#visibilityConfig: ModelVisibilityConfig;
	#visibilityDirty = false;
	#configMode: boolean;
	#configTab: "models" | "providers" = "models";
	#showHiddenProviders = false;
	#allModels: Model<Api>[];
	#filtered: Model<Api>[] = [];
	#displayRows: ModelDisplayRow[] = [];
	#activeModelKey: string;
	#initialEffort: ThinkingLevel;
	#lastActiveModelKey: string;
	#lastActiveEffort: ThinkingLevel;
	#query: string;
	#searchMode: boolean;
	#selectedIndex = 0;
	#scrollOffset = 0;
	#providerSelectedIndex = 0;
	#providerScrollOffset = 0;
	#visual = new VisualRangeSelection();
	#effortByModel = new Map<string, ThinkingLevel>();
	#diskModelEfforts = new Map<string, ThinkingLevel>();
	#tui: TUI;
	#getTheme: () => Theme | undefined;
	#onApply: (model: Model<Api>, effort: ThinkingLevel | undefined) => void | Promise<void>;
	#onVisibilityChange?: (config: ModelVisibilityConfig) => void | Promise<void>;
	#onCancel: () => void;

	constructor(opts: ModelEffortPickerOptions) {
		this.#hasExplicitAllModels = Boolean(opts.allModels);
		this.#unfilteredInitialModels = [...opts.models];
		this.#catalogModels = opts.allModels ? [...opts.allModels] : [...opts.models];
		this.#providerMeta = opts.providerMeta;
		this.#visibilityConfig = normalizeVisibilityConfig(opts.visibilityConfig ?? DEFAULT_VISIBILITY_CONFIG);
		this.#configMode = Boolean(opts.initialConfigMode);
		this.#allModels = this.#resolveActiveModels();
		this.#initialEffort = opts.initialEffort;
		this.#activeModelKey = opts.initialModel ? modelKey(opts.initialModel) : "";
		this.#lastActiveModelKey = this.#activeModelKey;
		this.#lastActiveEffort = opts.initialEffort;
		this.#query = opts.initialQuery ?? "";
		this.#searchMode = Boolean(opts.initialQuery);
		this.#tui = opts.tui;
		this.#getTheme = opts.getTheme;
		this.#onApply = opts.onApply;
		this.#onVisibilityChange = opts.onVisibilityChange;
		this.#onCancel = opts.onCancel;

		if (opts.savedModelEfforts) {
			for (const [key, level] of opts.savedModelEfforts) {
				this.#diskModelEfforts.set(key, level);
				const model = this.#catalogModels.find((m) => modelKey(m) === key);
				const snapped = model ? snapEffort(level, getSupportedEfforts(model)) : level;
				if (snapped) {
					this.#effortByModel.set(key, snapped);
				}
			}
		}

		if (opts.initialModel) {
			const initEffort = snapEffort(opts.initialEffort, getSupportedEfforts(opts.initialModel));
			if (initEffort) {
				this.#effortByModel.set(modelKey(opts.initialModel), initEffort);
			}
		}

		this.#refreshFilter(this.#activeModelKey);
	}

	reloadExternal(update: ModelEffortExternalReload): void {
		const prevSelectedModelKey = this.selectedModel ? modelKey(this.selectedModel) : undefined;
		const prevSelectedProvider = this.selectedProvider;

		this.#hasExplicitAllModels = Boolean(update.allModels);
		this.#unfilteredInitialModels = [...update.models];
		this.#catalogModels = update.allModels ? [...update.allModels] : [...update.models];
		if (update.providerMeta !== undefined) {
			this.#providerMeta = update.providerMeta;
		}
		if (update.visibilityConfig !== undefined) {
			this.#visibilityConfig = normalizeVisibilityConfig(update.visibilityConfig);
			this.#visibilityDirty = true;
		}
		const nextActiveKey =
			update.activeModel !== undefined
				? update.activeModel
					? modelKey(update.activeModel)
					: ""
				: this.#activeModelKey;
		const nextActiveEffort = update.activeEffort !== undefined ? update.activeEffort : this.#initialEffort;
		const activeChanged = nextActiveKey !== this.#lastActiveModelKey || nextActiveEffort !== this.#lastActiveEffort;
		this.#activeModelKey = nextActiveKey;
		this.#initialEffort = nextActiveEffort;
		this.#lastActiveModelKey = nextActiveKey;
		this.#lastActiveEffort = nextActiveEffort;

		if (activeChanged && update.activeModel) {
			const snapped = snapEffort(nextActiveEffort, getSupportedEfforts(update.activeModel));
			if (snapped) {
				this.#effortByModel.set(modelKey(update.activeModel), snapped);
			}
		}
		if (update.savedModelEfforts) {
			for (const existingKey of [...this.#diskModelEfforts.keys()]) {
				if (!update.savedModelEfforts.has(existingKey)) {
					this.#diskModelEfforts.delete(existingKey);
				}
			}
			for (const [key, level] of update.savedModelEfforts) {
				if (this.#diskModelEfforts.get(key) === level) continue;
				this.#diskModelEfforts.set(key, level);
				if (activeChanged && key === this.#activeModelKey) continue;
				const model = this.#catalogModels.find((m) => modelKey(m) === key);
				const snapped = model ? snapEffort(level, getSupportedEfforts(model)) : level;
				if (snapped) {
					this.#effortByModel.set(key, snapped);
				}
			}
		}

		this.#syncActiveList(prevSelectedModelKey, this.#activeModelKey);
		this.#refreshProviderSelection(prevSelectedProvider);

		if (this.#visual.active) {
			const anchor = this.#visual.anchorKey;
			const keys =
				this.#configMode && this.#configTab === "providers"
					? this.#filteredProviders().map((p) => p.id)
					: this.#filtered.map(modelKey);
			if (!anchor || keys.length === 0 || !keys.includes(anchor)) {
				this.#visual.clear();
			}
		}

		this.#tui.requestRender();
	}

	get query(): string {
		return this.#query;
	}

	get searchMode(): boolean {
		return this.#searchMode;
	}

	get configMode(): boolean {
		return this.#configMode;
	}

	get configTab(): "models" | "providers" {
		return this.#configTab;
	}

	get visualActive(): boolean {
		return this.#visual.active;
	}

	get showHiddenProviders(): boolean {
		return this.#showHiddenProviders;
	}

	get visibilityConfig(): ModelVisibilityConfig {
		return this.#visibilityConfig;
	}

	get selectedModel(): Model<Api> | undefined {
		return this.#filtered[this.#selectedIndex];
	}

	get selectedProvider(): string | undefined {
		return this.#filteredProviders()[this.#providerSelectedIndex]?.id;
	}

	#resolveActiveModels(): Model<Api>[] {
		if (!this.#configMode) {
			if (!this.#hasExplicitAllModels && !this.#visibilityDirty) {
				const hasCustomOrder =
					Boolean(this.#visibilityConfig.modelOrder?.length) ||
					Boolean(this.#visibilityConfig.providerOrder?.length);
				if (!hasCustomOrder) return this.#unfilteredInitialModels;
				return groupModelsByProvider(
					this.#unfilteredInitialModels,
					this.#providerMeta,
					this.#visibilityConfig,
				).flatMap((g) => sortModelsForDisplay(g.models, this.#visibilityConfig));
			}
			return getVisibleModels(this.#catalogModels, this.#visibilityConfig, this.#providerMeta);
		}
		if (this.#showHiddenProviders) {
			return sortModelsForDisplay(this.#catalogModels, this.#visibilityConfig);
		}
		const pinned = new Set(this.#visibilityConfig.shownModels ?? []);
		return sortModelsForDisplay(
			this.#catalogModels.filter(
				(m) => !isProviderHidden(m.provider, this.#visibilityConfig) || pinned.has(modelKey(m)),
			),
			this.#visibilityConfig,
		);
	}

	#allKnownProviders(): ProviderEntry[] {
		return groupModelsByProvider(this.#catalogModels, this.#providerMeta, this.#visibilityConfig).map(
			({ provider, models }) => {
				const meta = this.#providerMeta?.get(provider);
				return {
					id: provider,
					displayName: meta?.displayName ?? provider,
					source: meta?.source ?? "built-in",
					...(meta?.sourceDetail ? { sourceDetail: meta.sourceDetail } : {}),
					models,
				};
			},
		);
	}

	#filteredProviders(): ProviderEntry[] {
		const all = this.#allKnownProviders();
		const tokens = this.#query.trim().toLowerCase().split(/\s+/).filter(Boolean);
		if (tokens.length === 0) return all;
		return all.filter((entry) => {
			const badge = SOURCE_BADGE_LABEL[entry.source];
			const hay =
				`${entry.id} ${entry.displayName} ${entry.source} ${badge} ${entry.sourceDetail ?? ""}`.toLowerCase();
			return tokens.every((tok) => hay.includes(tok));
		});
	}

	#syncActiveList(preferredKey?: string, fallbackKey?: string): void {
		this.#allModels = this.#resolveActiveModels();
		this.#refreshFilter(preferredKey, fallbackKey);
	}

	getSelectedEffort(model: Model<Api> | undefined): ThinkingLevel | undefined {
		if (!model) return undefined;
		const supported = getSupportedEfforts(model);
		if (supported.length === 0) return undefined;
		const key = modelKey(model);
		const stored = this.#effortByModel.get(key);
		if (stored && supported.includes(stored)) return stored;
		const snapped = snapEffort(this.#initialEffort, supported);
		if (snapped) this.#effortByModel.set(key, snapped);
		return snapped;
	}

	invalidate(): void {}

	#refreshFilter(preferredKey?: string, fallbackKey?: string): void {
		const rawFiltered = filterModels(this.#allModels, this.#query);
		const groups = groupModelsByProvider(rawFiltered, this.#providerMeta, this.#visibilityConfig);
		const nextFiltered: Model<Api>[] = [];
		const nextRows: ModelDisplayRow[] = [];

		for (const group of groups) {
			const shownCount = group.models.filter((m) => !isHiddenModel(m, this.#visibilityConfig)).length;
			nextRows.push({
				kind: "header",
				provider: group.provider,
				count: group.models.length,
				shownCount,
				providerHidden: isProviderHidden(group.provider, this.#visibilityConfig),
			});
			for (const model of group.models) {
				nextRows.push({ kind: "model", model, modelIndex: nextFiltered.length });
				nextFiltered.push(model);
			}
		}

		this.#filtered = nextFiltered;
		this.#displayRows = nextRows;

		if (this.#filtered.length === 0) {
			this.#selectedIndex = 0;
			this.#scrollOffset = 0;
			return;
		}
		for (const key of [preferredKey, fallbackKey]) {
			if (!key) continue;
			const idx = this.#filtered.findIndex((m) => modelKey(m) === key);
			if (idx >= 0) {
				this.#selectedIndex = idx;
				return;
			}
		}
		this.#selectedIndex = Math.max(0, Math.min(this.#filtered.length - 1, this.#selectedIndex));
	}

	#refreshProviderSelection(preferredId?: string): void {
		const providers = this.#filteredProviders();
		if (providers.length === 0) {
			this.#providerSelectedIndex = 0;
			this.#providerScrollOffset = 0;
			return;
		}
		if (preferredId) {
			const idx = providers.findIndex((p) => p.id === preferredId);
			if (idx >= 0) {
				this.#providerSelectedIndex = idx;
				return;
			}
		}
		this.#providerSelectedIndex = Math.max(0, Math.min(providers.length - 1, this.#providerSelectedIndex));
	}

	#setConfigMode(enabled: boolean): void {
		const cur = this.selectedModel ? modelKey(this.selectedModel) : this.#activeModelKey;
		this.#configMode = enabled;
		this.#visual.clear();
		this.#searchMode = false;
		this.#query = "";
		this.#configTab = "models";
		if (!enabled) {
			this.#showHiddenProviders = false;
		}
		this.#syncActiveList(cur, this.#activeModelKey);
		this.#tui.requestRender();
	}

	#switchConfigTab(nextTab: "models" | "providers"): void {
		if (this.#configTab === nextTab) return;
		const curProvider = this.selectedModel?.provider;
		const curModelKey = this.selectedModel ? modelKey(this.selectedModel) : this.#activeModelKey;
		this.#visual.clear();
		this.#searchMode = false;
		this.#query = "";
		this.#configTab = nextTab;
		if (nextTab === "providers") {
			this.#providerScrollOffset = 0;
			this.#refreshProviderSelection(curProvider);
		} else {
			this.#syncActiveList(curModelKey, this.#activeModelKey);
		}
		this.#tui.requestRender();
	}

	#moveIndex(delta: number, wrapWhenNotVisual: boolean): void {
		if (this.#configMode && this.#configTab === "providers") {
			const providers = this.#filteredProviders();
			if (providers.length === 0) return;
			if (this.#visual.active || !wrapWhenNotVisual) {
				this.#providerSelectedIndex = Math.max(
					0,
					Math.min(providers.length - 1, this.#providerSelectedIndex + delta),
				);
			} else {
				this.#providerSelectedIndex =
					(((this.#providerSelectedIndex + delta) % providers.length) + providers.length) % providers.length;
			}
			this.#tui.requestRender();
			return;
		}
		const len = this.#filtered.length;
		if (len === 0) return;
		if (this.#visual.active || !wrapWhenNotVisual) {
			this.#selectedIndex = Math.max(0, Math.min(len - 1, this.#selectedIndex + delta));
		} else {
			this.#selectedIndex = (((this.#selectedIndex + delta) % len) + len) % len;
		}
		this.#tui.requestRender();
	}

	#jumpEdge(edge: "top" | "bottom"): void {
		if (this.#configMode && this.#configTab === "providers") {
			const providers = this.#filteredProviders();
			if (providers.length === 0) return;
			this.#providerSelectedIndex = edge === "top" ? 0 : providers.length - 1;
			this.#tui.requestRender();
			return;
		}
		if (this.#filtered.length === 0) return;
		this.#selectedIndex = edge === "top" ? 0 : this.#filtered.length - 1;
		this.#tui.requestRender();
	}

	#toggleVisual(): void {
		if (!this.#configMode) return;
		if (this.#configTab === "providers") {
			const cur = this.#filteredProviders()[this.#providerSelectedIndex];
			if (!cur) return;
			this.#visual.toggle(cur.id);
			this.#tui.requestRender();
			return;
		}
		const cur = this.selectedModel;
		if (!cur) return;
		this.#visual.toggle(modelKey(cur));
		this.#tui.requestRender();
	}

	#selectAllVisual(): void {
		if (!this.#configMode) return;
		if (this.#configTab === "providers") {
			const providers = this.#filteredProviders();
			const first = providers[0];
			if (!first) return;
			this.#visual.enter(first.id);
			this.#providerSelectedIndex = providers.length - 1;
			this.#tui.requestRender();
			return;
		}
		const first = this.#filtered[0];
		if (!first) return;
		this.#visual.enter(modelKey(first));
		this.#selectedIndex = this.#filtered.length - 1;
		this.#tui.requestRender();
	}

	#applySpaceToggle(): void {
		if (this.#configTab === "providers") {
			const providers = this.#filteredProviders();
			const cur = providers[this.#providerSelectedIndex];
			const targets = this.#visual.active
				? this.#visual.resolveItems(providers, (p) => p.id, this.#providerSelectedIndex)
				: cur
					? [cur]
					: [];
			if (targets.length === 0) return;
			const allKnown = this.#allKnownProviders().map((p) => p.id);
			const shouldEnable = targets.every((p) => isProviderHidden(p.id, this.#visibilityConfig));
			this.#visibilityDirty = true;
			this.#visibilityConfig = setProvidersVisibility(
				this.#visibilityConfig,
				targets.map((p) => p.id),
				shouldEnable,
				allKnown,
			);
			this.#visual.clear();
			void this.#onVisibilityChange?.(this.#visibilityConfig);
			this.#tui.requestRender();
			return;
		}

		const cur = this.selectedModel;
		const targets = this.#visual.active
			? this.#visual.resolveItems(this.#filtered, modelKey, this.#selectedIndex)
			: cur
				? [cur]
				: [];
		if (targets.length === 0) return;
		const shouldShow = targets.every((m) => isHiddenModel(m, this.#visibilityConfig));
		this.#visibilityDirty = true;
		this.#visibilityConfig = setModelsVisibility(this.#visibilityConfig, targets, shouldShow);
		this.#visual.clear();
		this.#refreshFilter(cur ? modelKey(cur) : undefined, this.#activeModelKey);
		void this.#onVisibilityChange?.(this.#visibilityConfig);
		this.#tui.requestRender();
	}

	#moveOrder(delta: -1 | 1): void {
		if (this.#configMode && this.#configTab === "providers") {
			const displayed = this.#filteredProviders();
			const cur = displayed[this.#providerSelectedIndex];
			if (!cur) return;
			const targets = this.#visual.active
				? this.#visual.resolveItems(displayed, (p) => p.id, this.#providerSelectedIndex)
				: [cur];
			const allOrdered = this.#allKnownProviders().map((p) => p.id);
			const res = reorderProviders(
				this.#visibilityConfig,
				allOrdered,
				displayed.map((p) => p.id),
				targets.map((p) => p.id),
				delta,
			);
			if (!res.changed) return;
			this.#visibilityDirty = true;
			this.#visibilityConfig = res.config;
			this.#refreshProviderSelection(cur.id);
			void this.#onVisibilityChange?.(this.#visibilityConfig);
			this.#tui.requestRender();
			return;
		}

		const cur = this.selectedModel;
		if (!cur) return;
		const targets =
			this.#configMode && this.#visual.active
				? this.#visual.resolveItems(this.#filtered, modelKey, this.#selectedIndex)
				: [cur];
		const displayedProviderModels = this.#filtered.filter((m) => m.provider === cur.provider);
		const res = reorderModelsInProvider(
			this.#visibilityConfig,
			this.#catalogModels,
			displayedProviderModels,
			targets,
			delta,
		);
		if (!res.changed) return;
		this.#visibilityDirty = true;
		this.#visibilityConfig = res.config;
		this.#syncActiveList(modelKey(cur), this.#activeModelKey);
		void this.#onVisibilityChange?.(this.#visibilityConfig);
		this.#tui.requestRender();
	}

	#resetOrder(): void {
		if (!this.#configMode) return;
		if (this.#configTab === "providers") {
			const curId = this.selectedProvider;
			const res = resetProviderOrder(this.#visibilityConfig);
			if (!res.changed) return;
			this.#visual.clear();
			this.#visibilityDirty = true;
			this.#visibilityConfig = res.config;
			this.#refreshProviderSelection(curId);
			void this.#onVisibilityChange?.(this.#visibilityConfig);
			this.#tui.requestRender();
			return;
		}
		const cur = this.selectedModel;
		if (!cur) return;
		const res = resetModelOrder(this.#visibilityConfig, cur.provider);
		if (!res.changed) return;
		this.#visual.clear();
		this.#visibilityDirty = true;
		this.#visibilityConfig = res.config;
		this.#syncActiveList(cur ? modelKey(cur) : undefined, this.#activeModelKey);
		void this.#onVisibilityChange?.(this.#visibilityConfig);
		this.#tui.requestRender();
	}

	#updateSearchQuery(nextQuery: string): void {
		if (this.#configMode && this.#configTab === "providers") {
			const curId = this.selectedProvider;
			this.#query = nextQuery;
			this.#refreshProviderSelection(curId);
			this.#tui.requestRender();
			return;
		}
		const cur = this.selectedModel ? modelKey(this.selectedModel) : undefined;
		this.#query = nextQuery;
		this.#refreshFilter(cur, this.#activeModelKey);
		this.#tui.requestRender();
	}

	handleInput(data: string): void {
		if (isKeyRelease(data)) return;

		if (matchesKey(data, "escape")) {
			if (this.#visual.active) {
				this.#visual.clear();
				this.#tui.requestRender();
				return;
			}
			if (this.#searchMode || this.#query.length > 0) {
				this.#searchMode = false;
				this.#updateSearchQuery("");
				return;
			}
			if (this.#configMode) {
				this.#setConfigMode(false);
				return;
			}
			this.#onCancel();
			return;
		}

		if (matchesKey(data, "ctrl+c")) {
			this.#onCancel();
			return;
		}

		if (matchesKey(data, "enter") || matchesKey(data, "return")) {
			if (this.#searchMode) {
				this.#searchMode = false;
				this.#tui.requestRender();
				return;
			}
			if (this.#configMode) {
				this.#setConfigMode(false);
				return;
			}
			const selected = this.selectedModel;
			if (!selected) {
				this.#onCancel();
				return;
			}
			const effort = this.getSelectedEffort(selected);
			void this.#onApply(selected, effort);
			return;
		}

		const ch = decodedChar(data);

		if (!this.#searchMode && (matchesKey(data, "shift+up") || matchesKey(data, "alt+up") || ch === "K")) {
			this.#moveOrder(-1);
			return;
		}

		if (!this.#searchMode && (matchesKey(data, "shift+down") || matchesKey(data, "alt+down") || ch === "J")) {
			this.#moveOrder(1);
			return;
		}

		if (matchesKey(data, "up") || matchesKey(data, "ctrl+k") || (!this.#searchMode && ch === "k")) {
			this.#moveIndex(-1, true);
			return;
		}

		if (matchesKey(data, "down") || matchesKey(data, "ctrl+j") || (!this.#searchMode && ch === "j")) {
			this.#moveIndex(1, true);
			return;
		}

		if (matchesKey(data, "pageUp")) {
			this.#moveIndex(-PAGE_STEP, false);
			return;
		}

		if (matchesKey(data, "pageDown")) {
			this.#moveIndex(PAGE_STEP, false);
			return;
		}

		if (matchesKey(data, "left") || matchesKey(data, "shift+tab") || (!this.#searchMode && ch === "h")) {
			if (this.#configMode && !this.#searchMode) {
				this.#switchConfigTab(this.#configTab === "models" ? "providers" : "models");
			} else if (!this.#configMode) {
				this.#stepSelectedEffort(-1);
			}
			return;
		}

		if (matchesKey(data, "right") || matchesKey(data, "tab") || (!this.#searchMode && ch === "l")) {
			if (this.#configMode && !this.#searchMode) {
				this.#switchConfigTab(this.#configTab === "models" ? "providers" : "models");
			} else if (!this.#configMode) {
				this.#stepSelectedEffort(1);
			}
			return;
		}

		if (!this.#searchMode) {
			if (ch === "/") {
				this.#visual.clear();
				this.#searchMode = true;
				this.#tui.requestRender();
				return;
			}
			if (ch === "g") {
				this.#jumpEdge("top");
				return;
			}
			if (ch === "G") {
				this.#jumpEdge("bottom");
				return;
			}
			if (ch === "c") {
				this.#setConfigMode(!this.#configMode);
				return;
			}
			if (this.#configMode) {
				if (ch === "v") {
					this.#toggleVisual();
					return;
				}
				if (matchesKey(data, "ctrl+a")) {
					this.#selectAllVisual();
					return;
				}
				if (ch === " ") {
					this.#applySpaceToggle();
					return;
				}
				if (ch === "R") {
					this.#resetOrder();
					return;
				}
				if (this.#configTab === "models" && ch === "H") {
					const cur = this.selectedModel ? modelKey(this.selectedModel) : this.#activeModelKey;
					this.#visual.clear();
					this.#showHiddenProviders = !this.#showHiddenProviders;
					this.#syncActiveList(cur, this.#activeModelKey);
					this.#tui.requestRender();
					return;
				}
				if (this.#configTab === "models" && ch === "p" && this.selectedModel) {
					const cur = modelKey(this.selectedModel);
					const allKnown = this.#allKnownProviders().map((p) => p.id);
					this.#visual.clear();
					this.#visibilityDirty = true;
					this.#visibilityConfig = toggleProviderVisibility(
						this.#visibilityConfig,
						this.selectedModel.provider,
						allKnown,
					);
					this.#syncActiveList(cur, this.#activeModelKey);
					void this.#onVisibilityChange?.(this.#visibilityConfig);
					this.#tui.requestRender();
					return;
				}
			}
			if (ch === "q") {
				this.#onCancel();
				return;
			}
			return;
		}

		if (matchesKey(data, "ctrl+u")) {
			if (this.#query.length > 0) {
				this.#updateSearchQuery("");
			}
			return;
		}

		if (
			matchesKey(data, "ctrl+backspace") ||
			matchesKey(data, "ctrl+h") ||
			matchesKey(data, "alt+backspace") ||
			matchesKey(data, "ctrl+w")
		) {
			if (this.#query.length > 0) {
				this.#updateSearchQuery(deleteWordBackward(this.#query).input);
			}
			return;
		}

		if (matchesKey(data, "backspace")) {
			if (this.#query.length > 0) {
				this.#updateSearchQuery(this.#query.slice(0, -1));
			}
			return;
		}

		if (ch) {
			this.#updateSearchQuery(this.#query + ch);
		}
	}

	#stepSelectedEffort(delta: -1 | 1): void {
		const model = this.selectedModel;
		if (!model) return;
		const supported = getSupportedEfforts(model);
		if (supported.length === 0) return;
		const current = this.getSelectedEffort(model);
		const res = stepEffort(current, supported, delta);
		if (res.ok) {
			this.#effortByModel.set(modelKey(model), res.level);
			this.#tui.requestRender();
		}
	}

	#renderEffortChips(
		supported: readonly ThinkingLevel[],
		activeEffort: ThinkingLevel | undefined,
		pt: PanelTheme,
		compact: boolean,
	): string {
		if (supported.length === 0) {
			return pt.fg("faint", "no effort");
		}
		return supported
			.map((level) => {
				const label = compact ? (EFFORT_SHORT[level] ?? level) : level;
				if (level === activeEffort) {
					return `\x1b[7m${pt.fg("active", ` ${label} `, { bold: true })}\x1b[27m`;
				}
				return pt.fg("muted", ` ${label} `);
			})
			.join(" ");
	}

	#adjustModelScroll(listBudget: number): void {
		if (this.#displayRows.length === 0 || listBudget <= 0) {
			this.#scrollOffset = 0;
			return;
		}
		const selectedRowIdx = this.#displayRows.findIndex(
			(r) => r.kind === "model" && r.modelIndex === this.#selectedIndex,
		);
		if (selectedRowIdx < 0) {
			this.#scrollOffset = 0;
			return;
		}
		let minTop = selectedRowIdx;
		if (minTop > 0 && this.#displayRows[minTop - 1]?.kind === "header") {
			minTop -= 1;
		}
		if (minTop < this.#scrollOffset) {
			this.#scrollOffset = minTop;
		} else if (selectedRowIdx >= this.#scrollOffset + listBudget) {
			this.#scrollOffset = selectedRowIdx - listBudget + 1;
		}
		const maxScroll = Math.max(0, this.#displayRows.length - listBudget);
		this.#scrollOffset = Math.max(0, Math.min(maxScroll, this.#scrollOffset));
	}

	#renderProvidersTabBody(
		width: number,
		innerW: number,
		listBudget: number,
		pt: PanelTheme,
	): { listLines: string[]; visualCount: number; enabledCount: number; totalProviders: number } {
		const allProviders = this.#allKnownProviders();
		const enabledCount = allProviders.filter((p) => !isProviderHidden(p.id, this.#visibilityConfig)).length;
		const filtered = this.#filteredProviders();

		if (filtered.length === 0) {
			return {
				listLines: [paintRow(pt.fg("faint", "No providers match filter."), width, pt)],
				visualCount: 0,
				enabledCount,
				totalProviders: allProviders.length,
			};
		}

		if (this.#providerSelectedIndex < this.#providerScrollOffset) {
			this.#providerScrollOffset = this.#providerSelectedIndex;
		} else if (this.#providerSelectedIndex >= this.#providerScrollOffset + listBudget) {
			this.#providerScrollOffset = this.#providerSelectedIndex - listBudget + 1;
		}
		this.#providerScrollOffset = Math.max(
			0,
			Math.min(Math.max(0, filtered.length - listBudget), this.#providerScrollOffset),
		);

		const visualIndices = this.#visual.active
			? this.#visual.resolveIndices(
					filtered.map((p) => p.id),
					this.#providerSelectedIndex,
				)
			: new Set<number>();

		const listLines: string[] = [];
		const end = Math.min(filtered.length, this.#providerScrollOffset + listBudget);
		for (let i = this.#providerScrollOffset; i < end; i++) {
			const entry = filtered[i];
			if (!entry) continue;
			const isSelected = i === this.#providerSelectedIndex;
			const inVisual = visualIndices.has(i);
			const providerHidden = isProviderHidden(entry.id, this.#visibilityConfig);
			const shownInProv = entry.models.filter((m) => !isHiddenModel(m, this.#visibilityConfig)).length;
			const pinnedCount = (this.#visibilityConfig.shownModels ?? []).filter((k) =>
				k.startsWith(`${entry.id}/`),
			).length;

			const marker = isSelected ? pt.fg("active", "› ", { bold: true }) : inVisual ? pt.fg("active", "▌ ") : "  ";
			const checkbox = providerHidden ? pt.fg("faint", "[ ] ") : pt.fg("success", "[x] ");
			const nameStr = pt.fg("text", entry.id, { bold: isSelected });
			const sourceLabel = SOURCE_BADGE_LABEL[entry.source];
			const sourceBadge = pt.fg("muted", ` [${sourceLabel}]`);

			let rightStr: string;
			if (!providerHidden) {
				rightStr = pt.fg(shownInProv > 0 ? "success" : "muted", `${shownInProv}/${entry.models.length} shown`);
			} else if (pinnedCount > 0) {
				rightStr = pt.fg("faint", `hidden (+${pinnedCount} pinned)`);
			} else {
				rightStr = pt.fg("faint", `hidden (0/${entry.models.length})`);
			}

			const rightW = visibleWidth(rightStr);
			const maxLeftW = Math.max(10, innerW - rightW - 2);
			const leftRaw = `${marker}${checkbox}${nameStr}${sourceBadge}`;
			const leftSafe = truncateToWidth(leftRaw, maxLeftW, "…");
			const gap = Math.max(1, innerW - visibleWidth(leftSafe) - rightW);
			const rowText = `${leftSafe}${" ".repeat(gap)}${rightStr}`;
			const styledRow = (isSelected || inVisual) && pt.hasSelectedBg() ? pt.bgSelected(rowText) : rowText;
			listLines.push(paintRow(styledRow, width, pt));
		}

		return {
			listLines,
			visualCount: visualIndices.size,
			enabledCount,
			totalProviders: allProviders.length,
		};
	}

	render(width: number): string[] {
		const termRows = this.#tui?.terminal?.rows ?? 30;
		const maxOverlayRows = Math.max(12, Math.floor(termRows * 0.8));
		const pt = createPanelTheme(this.#getTheme());
		const innerW = Math.max(20, width - 4);

		const topBorder = pt.paintSurface("modal", pt.fg("border", `╭${"─".repeat(Math.max(0, width - 2))}╮`));
		const botBorder = pt.paintSurface("modal", pt.fg("border", `╰${"─".repeat(Math.max(0, width - 2))}╯`));
		const divider = pt.paintSurface("modal", pt.fg("border", `├${"─".repeat(Math.max(0, width - 2))}┤`));

		// Reserve: top(1) + header(1) + filter(1) + divider(1) + divider(1) + hint(1) + bottom(1) = 7
		const listBudget = Math.max(3, maxOverlayRows - 7);

		let titleLeft: string;
		let countStr: string;
		let listLines: string[] = [];
		let visualCount = 0;

		if (this.#configMode && this.#configTab === "providers") {
			const res = this.#renderProvidersTabBody(width, innerW, listBudget, pt);
			listLines = res.listLines;
			visualCount = res.visualCount;
			const allowlistTag =
				!visualCount && innerW >= 58 && Array.isArray(this.#visibilityConfig.enabledProviders)
					? pt.fg("faint", " · allowlist")
					: "";
			titleLeft = `${pt.fg("muted", "Models")}  ${pt.fg("title", "[Providers]", { bold: true })}${allowlistTag}`;
			countStr = `${res.enabledCount}/${res.totalProviders} on${visualCount > 0 ? ` · VISUAL (${visualCount})` : ""}`;
		} else {
			this.#adjustModelScroll(listBudget);
			const visualIndices =
				this.#configMode && this.#visual.active
					? this.#visual.resolveIndices(this.#filtered.map(modelKey), this.#selectedIndex)
					: new Set<number>();
			visualCount = visualIndices.size;

			if (this.#configMode) {
				const visibleCount = this.#catalogModels.filter((m) => !isHiddenModel(m, this.#visibilityConfig)).length;
				const allowlistTag =
					!visualCount && innerW >= 58 && Array.isArray(this.#visibilityConfig.enabledProviders)
						? pt.fg("faint", " · allowlist")
						: "";
				titleLeft = `${pt.fg("title", "[Models]", { bold: true })}  ${pt.fg("muted", "Providers")}${allowlistTag}`;
				countStr = `${visibleCount}/${this.#catalogModels.length} shown${visualCount > 0 ? ` · VISUAL (${visualCount})` : ""}`;
			} else {
				titleLeft = pt.fg("title", "Model & Reasoning Effort", { bold: true });
				countStr = `${this.#filtered.length}/${this.#allModels.length}`;
			}

			if (this.#displayRows.length === 0) {
				const emptyMsg =
					this.#configMode && !this.#query && !this.#showHiddenProviders
						? "All providers disabled — press Tab for Providers or H to show all."
						: "No models match filter.";
				listLines.push(paintRow(pt.fg("faint", emptyMsg), width, pt));
			} else {
				const end = Math.min(this.#displayRows.length, this.#scrollOffset + listBudget);
				for (let rowIdx = this.#scrollOffset; rowIdx < end; rowIdx++) {
					const row = this.#displayRows[rowIdx];
					if (!row) continue;

					if (row.kind === "header") {
						const headerLabel = this.#configMode
							? `${row.provider} (${row.shownCount}/${row.count})`
							: `${row.provider} (${row.count})`;
						const suffix = this.#configMode && row.providerHidden ? pt.fg("faint", " · provider off") : "";
						listLines.push(paintRow(`${pt.fg("text", headerLabel, { bold: true })}${suffix}`, width, pt));
						continue;
					}

					const { model, modelIndex } = row;
					const isSelected = modelIndex === this.#selectedIndex;
					const inVisual = visualIndices.has(modelIndex);
					const isCurrent = modelKey(model) === this.#activeModelKey;

					const marker = isSelected
						? pt.fg("active", "› ", { bold: true })
						: inVisual
							? pt.fg("active", "▌ ")
							: isCurrent
								? pt.fg("success", "● ")
								: "  ";
					const nameStr = pt.fg("text", cleanModelName(model), { bold: isSelected });

					let checkbox = "";
					let rightStr = "";
					if (this.#configMode) {
						const hidden = isHiddenModel(model, this.#visibilityConfig);
						const hiddenByProvider =
							hidden &&
							isProviderHidden(model.provider, this.#visibilityConfig) &&
							!(this.#visibilityConfig.shownModels ?? []).includes(modelKey(model)) &&
							!this.#visibilityConfig.hiddenModels.includes(modelKey(model));
						checkbox = hidden ? pt.fg("faint", "[ ] ") : pt.fg("success", "[x] ");
						rightStr = hiddenByProvider
							? pt.fg("faint", "hidden (provider)")
							: hidden
								? pt.fg("faint", "hidden")
								: pt.fg("success", "shown");
					} else {
						const supported = getSupportedEfforts(model);
						const effort = this.getSelectedEffort(model);
						if (isSelected) {
							rightStr = this.#renderEffortChips(supported, effort, pt, innerW < 74);
						} else if (supported.length > 0 && effort) {
							rightStr = pt.fg("muted", `[${effort}]`);
						} else {
							rightStr = pt.fg("faint", "—");
						}
					}

					const rightW = visibleWidth(rightStr);
					const maxLeftW = Math.max(10, innerW - rightW - 2);
					const leftRaw = `${marker}${checkbox}${nameStr}`;
					const leftSafe = truncateToWidth(leftRaw, maxLeftW, "…");
					const gap = Math.max(1, innerW - visibleWidth(leftSafe) - rightW);
					const rowText = `${leftSafe}${" ".repeat(gap)}${rightStr}`;
					const styledRow = (isSelected || inVisual) && pt.hasSelectedBg() ? pt.bgSelected(rowText) : rowText;
					listLines.push(paintRow(styledRow, width, pt));
				}
			}
		}

		const titleRight = pt.fg("muted", countStr);
		const titleGap = Math.max(1, innerW - visibleWidth(titleLeft) - visibleWidth(titleRight));
		const headerLine = paintRow(`${titleLeft}${" ".repeat(titleGap)}${titleRight}`, width, pt);

		const filterText = this.#searchMode
			? `${pt.fg("active", "/ ")}${pt.fg("text", this.#query)}${pt.fg("active", "_")}`
			: this.#query
				? `${pt.fg("muted", "Filter: ")}${pt.fg("text", this.#query)}${pt.fg("faint", "  (/ edit · Esc clear)")}`
				: `${pt.fg("muted", "Search: ")}${pt.fg("faint", "press / to filter")}`;
		const filterLine = paintRow(filterText, width, pt);

		let hintStr: string;
		if (this.#configMode) {
			if (this.#searchMode) {
				hintStr = "Type to filter  ↑↓ move  Enter lock  Esc clear";
			} else if (this.#visual.active) {
				hintStr = `-- VISUAL (${visualCount}) --  j/k ext  J/K ord  Space tog  Esc/v`;
			} else if (this.#configTab === "providers") {
				hintStr = "Space tog  J/K ord  R rst  v sel  Tab models  / find  Esc";
			} else {
				hintStr = "Space tog  J/K ord  R rst  v sel  Tab prov  H hid  / find";
			}
		} else {
			hintStr = this.#searchMode
				? "Type to filter  ↑↓ model  ←→/Tab effort  Enter lock  Esc clear"
				: "j/k nav  J/K order  h/l effort  / find  c cfg  Enter  q";
		}
		const hintLine = paintRow(pt.fg("muted", hintStr), width, pt);

		return [topBorder, headerLine, filterLine, divider, ...listLines, divider, hintLine, botBorder];
	}
}
