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
import { createPanelTheme, type PanelTheme, SAFE_RESET } from "../_shared/panel-theme.ts";
import {
	cleanModelName,
	DEFAULT_VISIBILITY_CONFIG,
	filterModels,
	getSupportedEfforts,
	getVisibleModels,
	isHiddenModel,
	type ModelVisibilityConfig,
	modelKey,
	normalizeVisibilityConfig,
	snapEffort,
	stepEffort,
	type ThinkingLevel,
	toggleModelVisibility,
	toggleProviderVisibility,
} from "./helpers.ts";

function paintRow(content: string, width: number, pt: PanelTheme): string {
	const innerW = Math.max(4, width - 4);
	const safe = truncateToWidth(content, innerW, "…").replaceAll("\x1b[0m", SAFE_RESET);
	const pad = Math.max(0, innerW - visibleWidth(safe));
	const border = pt.fg("border", "│");
	return `${border} ${safe}${" ".repeat(pad)} ${border}\x1b[0m`;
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

export interface ModelEffortPickerOptions {
	models: Model<Api>[];
	allModels?: Model<Api>[];
	visibilityConfig?: ModelVisibilityConfig;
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

export class ModelEffortPicker implements Component {
	#hasExplicitAllModels: boolean;
	#unfilteredInitialModels: Model<Api>[];
	#catalogModels: Model<Api>[];
	#visibilityConfig: ModelVisibilityConfig;
	#visibilityDirty = false;
	#configMode: boolean;
	#allModels: Model<Api>[];
	#filtered: Model<Api>[];
	#activeModelKey: string;
	#initialEffort: ThinkingLevel;
	#query: string;
	#searchMode: boolean;
	#selectedIndex = 0;
	#scrollOffset = 0;
	#effortByModel = new Map<string, ThinkingLevel>();
	#tui: TUI;
	#getTheme: () => Theme | undefined;
	#onApply: (model: Model<Api>, effort: ThinkingLevel | undefined) => void | Promise<void>;
	#onVisibilityChange?: (config: ModelVisibilityConfig) => void | Promise<void>;
	#onCancel: () => void;

	constructor(opts: ModelEffortPickerOptions) {
		this.#hasExplicitAllModels = Boolean(opts.allModels);
		this.#unfilteredInitialModels = [...opts.models];
		this.#catalogModels = opts.allModels ? [...opts.allModels] : [...opts.models];
		this.#visibilityConfig = normalizeVisibilityConfig(opts.visibilityConfig ?? DEFAULT_VISIBILITY_CONFIG);
		this.#configMode = Boolean(opts.initialConfigMode);
		this.#allModels = this.#resolveActiveModels();
		this.#initialEffort = opts.initialEffort;
		this.#activeModelKey = opts.initialModel ? modelKey(opts.initialModel) : "";
		this.#query = opts.initialQuery ?? "";
		this.#searchMode = Boolean(opts.initialQuery);
		this.#tui = opts.tui;
		this.#getTheme = opts.getTheme;
		this.#onApply = opts.onApply;
		this.#onVisibilityChange = opts.onVisibilityChange;
		this.#onCancel = opts.onCancel;

		if (opts.initialModel) {
			const initEffort = snapEffort(opts.initialEffort, getSupportedEfforts(opts.initialModel));
			if (initEffort) {
				this.#effortByModel.set(modelKey(opts.initialModel), initEffort);
			}
		}

		this.#filtered = filterModels(this.#allModels, this.#query);
		const activeIdx = this.#filtered.findIndex((m) => modelKey(m) === this.#activeModelKey);
		this.#selectedIndex = Math.max(activeIdx, 0);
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

	get visibilityConfig(): ModelVisibilityConfig {
		return this.#visibilityConfig;
	}

	get selectedModel(): Model<Api> | undefined {
		return this.#filtered[this.#selectedIndex];
	}

	#resolveActiveModels(): Model<Api>[] {
		if (this.#configMode) {
			return this.#catalogModels;
		}
		if (!this.#hasExplicitAllModels && !this.#visibilityDirty) {
			return this.#unfilteredInitialModels;
		}
		return getVisibleModels(this.#catalogModels, this.#visibilityConfig);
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
		this.#filtered = filterModels(this.#allModels, this.#query);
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

	#setConfigMode(enabled: boolean): void {
		const cur = this.selectedModel ? modelKey(this.selectedModel) : this.#activeModelKey;
		this.#configMode = enabled;
		if (!enabled) {
			this.#searchMode = false;
			this.#query = "";
			this.#syncActiveList(cur, this.#activeModelKey);
		} else {
			this.#syncActiveList(cur);
		}
		this.#tui.requestRender();
	}

	handleInput(data: string): void {
		if (isKeyRelease(data)) return;

		if (matchesKey(data, "escape")) {
			if (this.#searchMode || this.#query.length > 0) {
				const cur = this.selectedModel ? modelKey(this.selectedModel) : this.#activeModelKey;
				this.#searchMode = false;
				this.#query = "";
				this.#refreshFilter(cur);
				this.#tui.requestRender();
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

		if (matchesKey(data, "up") || matchesKey(data, "ctrl+k") || (!this.#searchMode && data === "k")) {
			if (this.#filtered.length > 0) {
				this.#selectedIndex = (this.#selectedIndex - 1 + this.#filtered.length) % this.#filtered.length;
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "down") || matchesKey(data, "ctrl+j") || (!this.#searchMode && data === "j")) {
			if (this.#filtered.length > 0) {
				this.#selectedIndex = (this.#selectedIndex + 1) % this.#filtered.length;
				this.#tui.requestRender();
			}
			return;
		}

		if (matchesKey(data, "left") || matchesKey(data, "shift+tab") || (!this.#searchMode && data === "h")) {
			if (!this.#configMode) {
				this.#stepSelectedEffort(-1);
			}
			return;
		}

		if (matchesKey(data, "right") || matchesKey(data, "tab") || (!this.#searchMode && data === "l")) {
			if (!this.#configMode) {
				this.#stepSelectedEffort(1);
			}
			return;
		}

		if (!this.#searchMode) {
			if (data === "/") {
				this.#searchMode = true;
				this.#tui.requestRender();
				return;
			}
			if (data === "c") {
				this.#setConfigMode(!this.#configMode);
				return;
			}
			if (this.#configMode) {
				if (data === " " && this.selectedModel) {
					this.#visibilityDirty = true;
					this.#visibilityConfig = toggleModelVisibility(this.#visibilityConfig, this.selectedModel);
					void this.#onVisibilityChange?.(this.#visibilityConfig);
					this.#tui.requestRender();
					return;
				}
				if (data === "p" && this.selectedModel) {
					this.#visibilityDirty = true;
					this.#visibilityConfig = toggleProviderVisibility(this.#visibilityConfig, this.selectedModel.provider);
					void this.#onVisibilityChange?.(this.#visibilityConfig);
					this.#tui.requestRender();
					return;
				}
			}
			if (data === "q") {
				this.#onCancel();
				return;
			}
			return;
		}

		if (matchesKey(data, "backspace")) {
			if (this.#query.length > 0) {
				const cur = this.selectedModel ? modelKey(this.selectedModel) : this.#activeModelKey;
				this.#query = this.#query.slice(0, -1);
				this.#refreshFilter(cur);
				this.#tui.requestRender();
			}
			return;
		}

		const printable =
			decodePrintableKey(data) ?? (data.length === 1 && data >= " " && data !== "\x7f" ? data : undefined);
		if (printable) {
			const cur = this.selectedModel ? modelKey(this.selectedModel) : undefined;
			this.#query += printable;
			this.#refreshFilter(cur);
			this.#tui.requestRender();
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

	render(width: number): string[] {
		const termRows = this.#tui?.terminal?.rows ?? 30;
		const maxOverlayRows = Math.max(12, Math.floor(termRows * 0.8));
		const pt = createPanelTheme(this.#getTheme());
		const innerW = Math.max(20, width - 4);

		const topBorder = `${pt.fg("border", `╭${"─".repeat(Math.max(0, width - 2))}╮`)}\x1b[0m`;
		const botBorder = `${pt.fg("border", `╰${"─".repeat(Math.max(0, width - 2))}╯`)}\x1b[0m`;
		const divider = `${pt.fg("border", `├${"─".repeat(Math.max(0, width - 2))}┤`)}\x1b[0m`;

		const visibleCount = this.#configMode
			? this.#catalogModels.filter((m) => !isHiddenModel(m, this.#visibilityConfig)).length
			: 0;
		const countStr = this.#configMode
			? `${visibleCount}/${this.#catalogModels.length} shown`
			: `${this.#filtered.length}/${this.#allModels.length}`;
		const titleLeft = pt.fg("title", this.#configMode ? "Configure Visible Models" : "Model & Reasoning Effort", {
			bold: true,
		});
		const titleRight = pt.fg("muted", countStr);
		const titleGap = Math.max(1, innerW - visibleWidth(titleLeft) - visibleWidth(titleRight));
		const headerLine = paintRow(`${titleLeft}${" ".repeat(titleGap)}${titleRight}`, width, pt);

		const filterText = this.#searchMode
			? `${pt.fg("active", "/ ")}${pt.fg("text", this.#query)}${pt.fg("active", "_")}`
			: this.#query
				? `${pt.fg("muted", "Filter: ")}${pt.fg("text", this.#query)}${pt.fg("faint", "  (/ edit · Esc clear)")}`
				: `${pt.fg("muted", "Search: ")}${pt.fg("faint", "press / to filter")}`;
		const filterLine = paintRow(filterText, width, pt);

		// Reserve: top(1) + header(1) + filter(1) + divider(1) + divider(1) + hint(1) + bottom(1) = 7
		const listBudget = Math.max(3, maxOverlayRows - 7);
		if (this.#selectedIndex < this.#scrollOffset) {
			this.#scrollOffset = this.#selectedIndex;
		} else if (this.#selectedIndex >= this.#scrollOffset + listBudget) {
			this.#scrollOffset = this.#selectedIndex - listBudget + 1;
		}
		this.#scrollOffset = Math.max(0, Math.min(Math.max(0, this.#filtered.length - listBudget), this.#scrollOffset));

		const providerSource = this.#configMode ? this.#catalogModels : this.#allModels;
		const multipleProviders = new Set(providerSource.map((m) => m.provider)).size > 1;
		const listLines: string[] = [];
		if (this.#filtered.length === 0) {
			listLines.push(paintRow(pt.fg("faint", "No models match filter."), width, pt));
		} else {
			const end = Math.min(this.#filtered.length, this.#scrollOffset + listBudget);
			for (let i = this.#scrollOffset; i < end; i++) {
				const model = this.#filtered[i];
				if (!model) continue;
				const isSelected = i === this.#selectedIndex;
				const isCurrent = modelKey(model) === this.#activeModelKey;

				const marker = isSelected
					? pt.fg("active", "› ", { bold: true })
					: isCurrent
						? pt.fg("success", "● ")
						: "  ";
				const nameStr = pt.fg("text", cleanModelName(model), { bold: isSelected });

				let checkbox = "";
				let providerBadge = "";
				let rightStr = "";
				if (this.#configMode) {
					const hidden = isHiddenModel(model, this.#visibilityConfig);
					const hiddenByProvider =
						hidden &&
						this.#visibilityConfig.hiddenProviders.includes(model.provider) &&
						!(this.#visibilityConfig.shownModels ?? []).includes(modelKey(model)) &&
						!this.#visibilityConfig.hiddenModels.includes(modelKey(model));
					checkbox = hidden ? pt.fg("faint", "[ ] ") : pt.fg("success", "[x] ");
					providerBadge = multipleProviders ? pt.fg("muted", ` · ${model.provider}`) : "";
					rightStr = hiddenByProvider
						? pt.fg("faint", "hidden (provider)")
						: hidden
							? pt.fg("faint", "hidden")
							: pt.fg("success", "shown");
				} else {
					const supported = getSupportedEfforts(model);
					const effort = this.getSelectedEffort(model);
					providerBadge =
						multipleProviders && model.provider !== "antigravity" ? pt.fg("muted", ` · ${model.provider}`) : "";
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
				const leftRaw = `${marker}${checkbox}${nameStr}${providerBadge}`;
				const leftSafe = truncateToWidth(leftRaw, maxLeftW, "…");
				const gap = Math.max(1, innerW - visibleWidth(leftSafe) - rightW);
				listLines.push(paintRow(`${leftSafe}${" ".repeat(gap)}${rightStr}`, width, pt));
			}
		}

		const hintStr = this.#configMode
			? this.#searchMode
				? "Type to filter  ↑↓ move  Enter lock  Esc clear"
				: "Space model  p provider  / search  Enter/Esc done"
			: this.#searchMode
				? "Type to filter  ↑↓ model  ←→/Tab effort  Enter lock  Esc clear"
				: "j/k model  h/l effort  / search  c config  Enter apply  Esc/q close";
		const hintLine = paintRow(pt.fg("muted", hintStr), width, pt);

		return [topBorder, headerLine, filterLine, divider, ...listLines, divider, hintLine, botBorder];
	}
}
