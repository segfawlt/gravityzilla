import type { Theme } from "@earendil-works/pi-coding-agent";
import {
	type Component,
	type KeyId,
	matchesKey,
	type OverlayHandle,
	type TUI,
	type TuiMouseEvent,
	type TuiMouseEventResult,
	truncateToWidth,
	visibleWidth,
	wrapTextWithAnsi,
} from "@earendil-works/pi-tui";
import { DEFAULT_KEYMAPS } from "../_shared/config.ts";
import { buildUsedEntries, renderTopicsModal, renderUsedModal, shortUsedName, USED_CATEGORIES } from "./modals.ts";
import { createPanelTheme, type PanelColorRole, type PanelTheme, paintLine, resolveAgentRole } from "./palette.ts";
import { formatQuotaReset, isActiveQuotaGroup, type QuotaSnapshot } from "./quota.ts";
import type { MarginStore, OverviewData, OverviewStep } from "./store.ts";

const LABEL_COL = 6;

interface PlanRow {
	body: string;
	isActive: boolean;
}

export interface MarginOverviewRenderOptions {
	fullHeight?: boolean;
	toggleKey?: string;
	focusKey?: string;
	onHide?: () => void;
	getRows?: () => number;
}

function formatDuration(ms: number): string {
	const totalSec = Math.max(0, Math.floor(ms / 1000));
	if (totalSec < 60) return `${totalSec}s`;
	const min = Math.floor(totalSec / 60);
	const sec = totalSec % 60;
	return sec > 0 ? `${min}m ${sec}s` : `${min}m`;
}

function formatClock(isoOrMs: string | number | null | undefined): string {
	if (!isoOrMs) return "";
	const d = typeof isoOrMs === "number" ? new Date(isoOrMs) : new Date(isoOrMs);
	if (Number.isNaN(d.getTime())) return "";
	const hh = String(d.getHours()).padStart(2, "0");
	const mm = String(d.getMinutes()).padStart(2, "0");
	return `${hh}:${mm}`;
}

function formatWatchdogAlert(alert: NonNullable<OverviewData["watchdog"]>["alert"]): string {
	if (typeof alert === "string") return alert.trim();
	if (!alert || typeof alert !== "object") return "";
	const detail = typeof alert.detail === "string" ? alert.detail.trim() : "";
	if (detail) return detail;
	const kind = typeof alert.kind === "string" ? alert.kind.trim() : "";
	return kind;
}

function buildQuotaRows(
	quota: QuotaSnapshot | null,
	quotaLoading: boolean,
	quotaError: string | null,
	quotaFetchedAt: number,
	modelId: string,
	innerWidth: number,
	totalHeight: number,
	pt: PanelTheme,
	dimmedAll: boolean,
): string[] {
	if ((!quota && !quotaLoading && !quotaError) || totalHeight < 16) return [];
	const tone = (c: PanelColorRole): PanelColorRole => (dimmedAll ? "faint" : c);
	if (!quota) {
		const statusText = quotaLoading ? "quota · fetching…" : "quota · unavailable";
		return wrapTextWithAnsi(pt.fg(tone("faint"), statusText), innerWidth);
	}

	const firstGroup = quota.groups[0];
	const activeGroup = quota.groups.find((g) => isActiveQuotaGroup(g.key, modelId)) ?? firstGroup;
	const candidateGroups = totalHeight < 20 ? (activeGroup ? [activeGroup] : []) : quota.groups;
	const groupsToShow = candidateGroups
		.map((group) => ({ group, buckets: group.buckets.filter((b) => b.window === "weekly") }))
		.filter((entry) => entry.buckets.length > 0);
	if (groupsToShow.length === 0) return [];

	const compact = innerWidth < 28;
	const nowMs = Date.now();
	const rawClock = formatClock(quotaFetchedAt);
	const clockText = rawClock ? (quotaError ? `${rawClock}?` : rawClock) : quotaError ? "?" : "";
	const clockRole = quotaError ? tone("warning") : tone("faint");
	const rows: string[] = [];

	groupsToShow.forEach(({ group, buckets }, idx) => {
		const active = isActiveQuotaGroup(group.key, modelId);
		const labelPad = innerWidth >= 32 ? `${group.shortName.padEnd(6)}  ` : `${group.shortName.padEnd(6)} `;
		const labelPart = pt.fg(active ? tone("text") : tone("muted"), labelPad);
		const bucketParts = buckets.map((b) => {
			const winLabel = b.window === "weekly" ? "wk" : b.window;
			const pctRole = tone(b.pct >= 50 ? "success" : b.pct >= 20 ? "warning" : "error");
			const reset = formatQuotaReset(b.resetAtMs, b.pct, nowMs, compact);
			return `${pt.fg(tone("faint"), `${winLabel} `)}${pt.fg(pctRole, `${b.pct}%`)}${reset ? pt.fg(tone("faint"), ` ${reset}`) : ""}`;
		});
		let line = `${labelPart}${bucketParts.join(pt.fg("faint", " · "))}`;
		if (idx === 0 && clockText && visibleWidth(line) + 1 + visibleWidth(clockText) <= innerWidth) {
			const gap = innerWidth - visibleWidth(line) - visibleWidth(clockText);
			line = `${line}${" ".repeat(gap)}${pt.fg(clockRole, clockText)}`;
		}
		if (visibleWidth(line) > innerWidth) {
			rows.push(...wrapTextWithAnsi(line, innerWidth));
		} else {
			rows.push(line);
		}
	});

	return rows;
}

function labelledRows(
	label: string,
	text: string,
	role: PanelColorRole,
	innerWidth: number,
	pt: PanelTheme,
	rightTag?: { text: string; role: PanelColorRole },
): string[] {
	const lbl = pt.fg("label", label.padEnd(LABEL_COL));
	const textW = Math.max(8, innerWidth - LABEL_COL);
	const wrapped = wrapTextWithAnsi(text, textW);
	if (wrapped.length === 0) return [lbl];

	let tagPlaced = false;
	const lines = wrapped.map((chunk, idx) => {
		const prefix = idx === 0 ? lbl : " ".repeat(LABEL_COL);
		const isLast = idx === wrapped.length - 1;
		if (
			!tagPlaced &&
			rightTag &&
			(idx === 0 || isLast) &&
			visibleWidth(chunk) + 2 + visibleWidth(rightTag.text) <= textW
		) {
			tagPlaced = true;
			const gap = textW - visibleWidth(chunk) - visibleWidth(rightTag.text);
			return `${prefix}${pt.fg(role, chunk)}${" ".repeat(gap)}${pt.fg(rightTag.role, rightTag.text)}`;
		}
		return `${prefix}${pt.fg(role, chunk)}`;
	});
	if (rightTag && !tagPlaced && visibleWidth(rightTag.text) <= textW) {
		const gap = textW - visibleWidth(rightTag.text);
		lines.push(`${" ".repeat(LABEL_COL)}${" ".repeat(gap)}${pt.fg(rightTag.role, rightTag.text)}`);
	}
	return lines;
}

function buildPlanRows(steps: readonly OverviewStep[], innerWidth: number, pt: PanelTheme, dimmed: boolean): PlanRow[] {
	const rows: PlanRow[] = [];
	const textW = Math.max(8, innerWidth - LABEL_COL);

	steps.forEach((step, idx) => {
		const status = String(step?.status || "pending");
		const markMap: Record<string, [string, PanelColorRole]> = {
			completed: ["✓", "success"],
			in_progress: ["●", "active"],
			pending: ["○", "faint"],
			failed: ["✗", "error"],
			skipped: ["–", "faint"],
		};
		const [mark, rawMarkRole] = markMap[status] ?? ["○", "faint"];
		const markRole: PanelColorRole = dimmed ? "faint" : rawMarkRole;
		const textRole: PanelColorRole = dimmed
			? "faint"
			: status === "in_progress"
				? "active"
				: status === "completed"
					? "muted"
					: status === "failed"
						? "error"
						: "text";

		const stepPrefix = `${pt.fg(markRole, mark)} `;
		const stepText = String(step?.text || `Step ${idx + 1}`);
		const wrapped = wrapTextWithAnsi(stepText, Math.max(6, textW - 2));
		wrapped.forEach((chunk, lineIdx) => {
			const lead = lineIdx === 0 ? stepPrefix : "  ";
			rows.push({
				body: `${lead}${pt.fg(textRole, chunk)}`,
				isActive: status === "in_progress" && lineIdx === 0,
			});
		});

		const agents = Array.isArray(step?.agents) ? step.agents : [];
		for (const agent of agents) {
			const aStatus = String(agent?.status || "pending");
			const agentMarkMap: Record<string, [string, PanelColorRole]> = {
				planned: ["○", "faint"],
				pending: ["◌", "faint"],
				running: ["◌", "active"],
				waiting: ["◌", "waiting"],
				idle: ["✓", "success"],
				completed: ["✓", "success"],
				failed: ["✗", "error"],
				killed: ["■", "faint"],
			};
			const [aMark, rawAMarkRole] = agentMarkMap[aStatus] ?? ["◌", "faint"];
			const aMarkRole: PanelColorRole = dimmed ? "faint" : rawAMarkRole;
			const name = String(agent?.name || agent?.type || "agent");
			const aRole: PanelColorRole = dimmed ? "faint" : resolveAgentRole(agent?.type || name);
			const desc = agent?.description ? ` ${String(agent.description)}` : "";
			const descRole: PanelColorRole = dimmed
				? "faint"
				: aStatus === "running" || aStatus === "waiting"
					? "text"
					: "muted";

			const agentWrapW = Math.max(6, textW - 4);
			const rawAgent = `${pt.fg(aRole, name)}${desc ? pt.fg(descRole, desc) : ""}`;
			const agentWrapped = wrapTextWithAnsi(rawAgent, agentWrapW);
			agentWrapped.forEach((chunk, lineIdx) => {
				const lead = lineIdx === 0 ? `  ${pt.fg(aMarkRole, aMark)} ` : "    ";
				rows.push({
					body: `${lead}${chunk}`,
					isActive: aStatus === "running" && lineIdx === 0,
				});
			});
		}
	});

	return rows;
}

export class MarginOverviewComponent implements Component {
	#store: MarginStore;
	#tui: TUI;
	#getTheme: () => Theme;
	#getHandle: () => OverlayHandle | null;
	#pasteToEditor: (text: string) => void;
	#fullHeight: boolean;
	#toggleKey: string;
	#focusKey: string;
	#onHide?: () => void;
	#getRows?: () => number;
	#cachedWidth = -1;
	#cachedRows = -1;
	#cachedThemeSig = "";
	#cachedLines: string[] | null = null;
	#lastUsedCategories: string[] = [];

	constructor(
		store: MarginStore,
		tui: TUI,
		getTheme: () => Theme,
		getHandle: () => OverlayHandle | null,
		pasteToEditor: (text: string) => void,
		opts?: MarginOverviewRenderOptions,
	) {
		this.#store = store;
		this.#tui = tui;
		this.#getTheme = getTheme;
		this.#getHandle = getHandle;
		this.#pasteToEditor = pasteToEditor;
		this.#fullHeight = Boolean(opts?.fullHeight);
		this.#toggleKey = opts?.toggleKey !== undefined ? opts.toggleKey.trim() : DEFAULT_KEYMAPS.toggleMarginSidebar;
		this.#focusKey = opts?.focusKey?.trim() || DEFAULT_KEYMAPS.focusMarginSidebar;
		this.#onHide = opts?.onHide;
		this.#getRows = opts?.getRows;
	}

	invalidate() {
		this.#cachedWidth = -1;
		this.#cachedRows = -1;
		this.#cachedThemeSig = "";
		this.#cachedLines = null;
	}

	#visibleHeight(): number {
		const rows = this.#getRows ? this.#getRows() : (this.#tui?.terminal?.rows ?? 32);
		return this.#fullHeight ? Math.max(14, rows) : Math.max(14, rows - 1);
	}

	handleMouse(event: TuiMouseEvent): TuiMouseEventResult | undefined {
		if (event.type === "press" && event.button === "left") {
			return { handled: true, render: false };
		}
		if (event.type === "wheel" && event.wheelDelta) {
			const { modal } = this.#store.state;
			if (modal?.kind === "topics") {
				this.#store.setModal({ kind: "topics", scroll: Math.max(0, modal.scroll + event.wheelDelta) });
			} else if (modal?.kind === "used") {
				this.#store.setModal({ ...modal, scroll: Math.max(0, modal.scroll + event.wheelDelta) });
			} else {
				this.#store.state.planFollow = false;
				this.#store.state.scrollTop = Math.max(0, this.#store.state.scrollTop + event.wheelDelta);
			}
			this.invalidate();
			return { handled: true, render: true };
		}
		return undefined;
	}

	handleInput(data: string): void {
		const { modal } = this.#store.state;
		const ov = this.#store.state.overview;

		if (this.#toggleKey && matchesKey(data, this.#toggleKey as KeyId)) {
			if (this.#onHide) {
				this.#onHide();
				return;
			}
			this.#store.setModal(null);
			this.#store.setUserHidden(true);
			this.#store.setFocused(false);
			this.#getHandle()?.setHidden(true);
			this.#getHandle()?.unfocus();
			this.#tui.requestRender();
			return;
		}

		if (modal) {
			if (matchesKey(data, "escape") || data === "q") {
				this.#store.setModal(null);
				this.invalidate();
				this.#tui.requestRender();
				return;
			}
			if (modal.kind === "topics") {
				if (matchesKey(data, "down") || data === "j") {
					this.#store.setModal({ kind: "topics", scroll: modal.scroll + 1 });
				} else if (matchesKey(data, "up") || data === "k") {
					this.#store.setModal({ kind: "topics", scroll: Math.max(0, modal.scroll - 1) });
				}
				this.invalidate();
				this.#tui.requestRender();
				return;
			}
			if (modal.kind === "used") {
				const detail = ov?.usedDetails?.[modal.category];
				const entries = buildUsedEntries(modal.category, detail, this.#store.state.cwd);
				const selectable = entries.filter((e) => e.kind === "item");
				if (matchesKey(data, "down") || data === "j") {
					const next = selectable.length > 0 ? Math.min(selectable.length - 1, modal.selected + 1) : 0;
					this.#store.setModal({ ...modal, selected: next });
				} else if (matchesKey(data, "up") || data === "k") {
					this.#store.setModal({ ...modal, selected: Math.max(0, modal.selected - 1) });
				} else if (data === "@" || data === "y") {
					const chosen = selectable[Math.min(Math.max(0, modal.selected), Math.max(0, selectable.length - 1))];
					if (chosen?.pastePath) {
						this.#pasteToEditor(`@${chosen.pastePath} `);
						this.#store.setModal(null);
						this.#store.setFocused(false);
						this.#getHandle()?.unfocus();
					}
				}
				this.invalidate();
				this.#tui.requestRender();
				return;
			}
		}

		if (matchesKey(data, "escape") || data === "q" || matchesKey(data, this.#focusKey as KeyId)) {
			this.#store.setFocused(false);
			this.#getHandle()?.unfocus();
			this.invalidate();
			this.#tui.requestRender();
			return;
		}
		if (matchesKey(data, "down") || data === "j") {
			this.#store.state.planFollow = false;
			this.#store.state.scrollTop += 1;
			this.invalidate();
			this.#tui.requestRender();
			return;
		}
		if (matchesKey(data, "up") || data === "k") {
			this.#store.state.planFollow = false;
			this.#store.state.scrollTop = Math.max(0, this.#store.state.scrollTop - 1);
			this.invalidate();
			this.#tui.requestRender();
			return;
		}
		if (data === "g") {
			this.#store.state.planFollow = false;
			this.#store.state.scrollTop = 0;
			this.invalidate();
			this.#tui.requestRender();
			return;
		}
		if (data === "G") {
			this.#store.state.planFollow = true;
			this.invalidate();
			this.#tui.requestRender();
			return;
		}
		if (data === "t") {
			const topics = Array.isArray(ov?.about?.topics) ? ov.about.topics : [];
			if (topics.length > 0) {
				this.#store.setModal({ kind: "topics", scroll: 0 });
				this.invalidate();
				this.#tui.requestRender();
			}
			return;
		}
		if (data === "r") {
			this.#store.poll({ force: true, triggerTopics: false });
			void this.#store.refreshQuota({ force: true });
			return;
		}
		if (data >= "1" && data <= "7") {
			const idx = Number(data) - 1;
			const cat = this.#lastUsedCategories[idx];
			if (cat) {
				this.#store.setModal({ kind: "used", category: cat, scroll: 0, selected: 0 });
				this.invalidate();
				this.#tui.requestRender();
			}
		}
	}

	render(width: number): string[] {
		const totalHeight = this.#visibleHeight();
		const pt = createPanelTheme(this.#getTheme());
		if (
			this.#cachedLines &&
			this.#cachedWidth === width &&
			this.#cachedRows === totalHeight &&
			this.#cachedThemeSig === pt.signature
		) {
			return this.#cachedLines;
		}

		const innerWidth = Math.max(8, width - 2);
		const borderRole: PanelColorRole = this.#store.state.focused ? "focusBorder" : "border";
		const ruleStr = `${" ".repeat(LABEL_COL)}${pt.fg("border", "─".repeat(Math.max(4, innerWidth - LABEL_COL)))}`;
		const fullRule = pt.fg("border", "─".repeat(Math.max(4, innerWidth)));
		const ov = this.#store.state.overview;
		const dimmedAll = Boolean(this.#store.state.modal);
		const tone = (c: PanelColorRole): PanelColorRole => (dimmedAll ? "faint" : c);

		const sessRows: string[] = [];
		const topicRows: string[] = [];
		const askRows: string[] = [];
		const takeRows: string[] = [];

		if (!ov) {
			const msg = !this.#store.state.isAgy
				? "Margin Overview tracks Antigravity models."
				: this.#store.state.error
					? `Margin unavailable: ${this.#store.state.error}`
					: this.#store.state.running
						? "Waiting for Antigravity transcript…"
						: "Waiting for Antigravity turn…";
			sessRows.push(...labelledRows("SESS", msg, tone("faint"), innerWidth, pt));
			askRows.push(...labelledRows("ASK", "—", tone("faint"), innerWidth, pt));
			takeRows.push(...labelledRows("TAKE", "—", tone("faint"), innerWidth, pt));
		} else {
			const about = ov.about ?? {};
			const topics: string[] = Array.isArray(about.topics) ? about.topics : [];
			const sessionText =
				about.summary || (about.running ? "skimming the story so far…" : "New Antigravity session");
			const sessionRole = about.summary ? tone("text") : tone("faint");
			sessRows.push(...labelledRows("SESS", sessionText, sessionRole, innerWidth, pt));

			const topicText = topics[0] || (about.running ? "skimming…" : about.failed ? "update failed" : "—");
			const topicRole = topics[0] ? tone("muted") : tone("faint");
			const rightTag =
				topics.length >= 2
					? { text: this.#store.state.focused ? "[t] all" : "show all", role: tone("label") }
					: undefined;
			topicRows.push(...labelledRows("TOPIC", topicText, topicRole, innerWidth, pt, rightTag));

			const usingPrev = Boolean(!ov.reported && ov.previous);
			const askText =
				ov.wants ||
				(usingPrev ? ov.previous?.wants : "") ||
				(ov.status === "planning" ? "parsing the ask…" : ov.ask || "—");
			const askRole = ov.wants && !usingPrev ? tone("text") : tone("faint");
			askRows.push(...labelledRows("ASK", askText, askRole, innerWidth, pt));

			const takeObj = ov.take || (usingPrev ? ov.previous?.take : null);
			if (takeObj) {
				const takeMarks: Record<string, [string, PanelColorRole]> = {
					fine: ["✓", "success"],
					concern: ["!", "warning"],
					against: ["✗", "error"],
					unsure: ["?", "faint"],
				};
				const [tMark, rawTRole] = takeMarks[takeObj.stance] ?? ["?", "faint"];
				const tRole: PanelColorRole = usingPrev || dimmedAll ? "faint" : rawTRole;
				const labelText = takeObj.why ? `${takeObj.label}: ${takeObj.why}` : takeObj.label;
				const takeTextRole: PanelColorRole = usingPrev || dimmedAll ? "faint" : "text";
				const takeWrapW = Math.max(6, innerWidth - LABEL_COL - 2);
				const wrappedTake = wrapTextWithAnsi(labelText || "", takeWrapW);
				wrappedTake.forEach((chunk, idx) => {
					const prefix =
						idx === 0
							? `${pt.fg("label", "TAKE".padEnd(LABEL_COL))}${pt.fg(tRole, tMark)} `
							: " ".repeat(LABEL_COL + 2);
					takeRows.push(`${prefix}${pt.fg(takeTextRole, chunk)}`);
				});
			} else {
				const placeholder = ov.status === "planning" ? "weighing the ask…" : "—";
				takeRows.push(...labelledRows("TAKE", placeholder, tone("faint"), innerWidth, pt));
			}
		}

		// RES placed AFTER PLAN
		const resultRows: string[] = [];
		if (ov) {
			const usingPrev = Boolean(!ov.reported && ov.previous);
			const outcomeObj = ov.outcome || (usingPrev ? ov.previous?.outcome : null);
			if (outcomeObj) {
				const outRoles: Record<string, PanelColorRole> = {
					clear: "success",
					next_step: "muted",
					needs_input: "warning",
					caveats: "warning",
					unverified: "warning",
					blocked: "error",
					check_failed: "error",
				};
				const oRole: PanelColorRole = usingPrev || dimmedAll ? "faint" : (outRoles[outcomeObj.kind] ?? "text");
				const summary = outcomeObj.summary ? ` · ${outcomeObj.summary}` : "";
				const summaryRole: PanelColorRole = usingPrev || dimmedAll ? "faint" : "muted";
				const styled = `${pt.fg(oRole, outcomeObj.label || outcomeObj.kind)}${pt.fg(summaryRole, summary)}`;
				const resWrapW = Math.max(6, innerWidth - LABEL_COL - 2);
				const wrappedResult = wrapTextWithAnsi(styled, resWrapW);
				wrappedResult.forEach((chunk, idx) => {
					const prefix =
						idx === 0
							? `${pt.fg("label", "RES".padEnd(LABEL_COL))}${pt.fg(oRole, outcomeObj.mark || "✓")} `
							: " ".repeat(LABEL_COL + 2);
					resultRows.push(`${prefix}${chunk}`);
				});
			}
		}

		// USED placed after RES
		const activeCats: string[] = [];
		const usedTextW = Math.max(8, innerWidth - LABEL_COL);
		if (ov?.used) {
			for (const cat of USED_CATEGORIES) {
				if (Number(ov.used[cat] || 0) > 0) activeCats.push(cat);
			}
		}
		this.#lastUsedCategories = activeCats;

		const buildUsedLines = (compactPreview: boolean): string[] => {
			const lines: string[] = [];
			if (!ov?.used) return lines;
			activeCats.forEach((cat, idx) => {
				const count = Number(ov.used?.[cat] || 0);
				const detail = ov.usedDetails?.[cat];
				const agentsCount = Number(detail?.agents || 0);
				const items = Array.isArray(detail?.items) ? detail.items : [];
				const names = items
					.slice(0, 3)
					.map((it) => shortUsedName(cat, it))
					.filter(Boolean);
				const numHint = this.#store.state.focused ? pt.fg("label", `[${idx + 1}]`) : "";
				const lead = lines.length === 0 ? pt.fg("label", "USED".padEnd(LABEL_COL)) : " ".repeat(LABEL_COL);
				const catLabel = (cat === "learnings" ? "learn" : cat).padEnd(6);
				const catStr = `${numHint}${numHint ? " " : ""}${pt.fg(tone("text"), catLabel)} ${pt.fg(tone("muted"), String(count))}${agentsCount > 0 ? pt.fg("faint", `+${agentsCount}`) : ""}`;
				if (names.length === 0) {
					lines.push(`${lead}${catStr}`);
				} else {
					const previewText = names.join(", ");
					if (visibleWidth(catStr) + 2 + visibleWidth(previewText) <= usedTextW) {
						lines.push(`${lead}${catStr}  ${pt.fg(tone("faint"), previewText)}`);
					} else if (compactPreview) {
						const availW = Math.max(0, usedTextW - visibleWidth(catStr) - 2);
						lines.push(
							availW >= 4
								? `${lead}${catStr}  ${pt.fg(tone("faint"), truncateToWidth(previewText, availW, "…"))}`
								: `${lead}${catStr}`,
						);
					} else {
						lines.push(`${lead}${catStr}`);
						const wrappedPreview = wrapTextWithAnsi(previewText, Math.max(6, usedTextW - 2));
						for (const chunk of wrappedPreview) {
							lines.push(`${" ".repeat(LABEL_COL + 2)}${pt.fg(tone("faint"), chunk)}`);
						}
					}
				}
			});
			return lines;
		};
		const usedCompactLines = buildUsedLines(true);
		const usedWrappedLines = buildUsedLines(false);

		// Bottom Bar (status + steps + diag/watch + quota + hint)
		const statusRoles: Record<string, PanelColorRole> = {
			planning: "active",
			working: "active",
			waiting_agents: "waiting",
			done: "success",
			stopped: "muted",
		};
		const rawStatus = ov?.status || (this.#store.state.running ? "working" : "idle");
		const statusWord = rawStatus === "waiting_agents" ? "waiting" : rawStatus;
		const statusRole = tone(statusRoles[rawStatus] ?? "faint");
		const elapsed = ov?.watchdog?.elapsedMs ? ` · ${formatDuration(ov.watchdog.elapsedMs)}` : "";
		const doneAt = rawStatus === "done" && ov?.lastStepAt ? ` · at ${formatClock(ov.lastStepAt)}` : "";
		const leftFoot = pt.fg(statusRole, `${statusWord}${rawStatus === "done" ? doneAt : elapsed}`);
		const totalSteps = Number(ov?.stepProgress?.total ?? ov?.steps?.length ?? 0);
		const doneSteps = Number(ov?.stepProgress?.done ?? 0);
		const fullRightText =
			totalSteps > 0 ? `${doneSteps}/${totalSteps} steps` : rawStatus === "planning" ? "… steps" : "";
		const shortRightText = totalSteps > 0 ? `${doneSteps}/${totalSteps}` : rawStatus === "planning" ? "…" : "";
		const rightFootFull = fullRightText ? pt.fg(tone("muted"), fullRightText) : "";
		const rightFootShort = shortRightText ? pt.fg(tone("muted"), shortRightText) : "";

		const diagEnabled = this.#store.state.diagEnabled;
		const diagErr = this.#store.state.diagErrors;
		const diagItems = this.#store.state.diagItems ?? [];
		const diagPart = !diagEnabled
			? pt.fg(tone("faint"), innerWidth >= 46 ? "diag off" : "d–")
			: diagErr > 0
				? pt.fg(tone("error"), innerWidth >= 46 ? `diag ✗${diagErr}` : `d✗${diagErr}`)
				: pt.fg(tone("success"), innerWidth >= 46 ? "diag ✓" : "d✓");
		const wdStatus = ov?.watchdog?.status;
		const wdEnabled = ov?.watchdog?.enabled !== false;
		const watchPart = !wdEnabled
			? pt.fg(tone("faint"), innerWidth >= 46 ? "watch off" : "w–")
			: wdStatus === "stall"
				? pt.fg(tone("error"), innerWidth >= 46 ? "watch ⚠" : "w⚠")
				: wdStatus === "loop"
					? pt.fg(tone("warning"), innerWidth >= 46 ? "watch ↻" : "w↻")
					: pt.fg(tone("success"), innerWidth >= 46 ? "watch ✓" : "w✓");

		const leftBarParts = [diagPart, watchPart].filter(Boolean);
		const leftBar = leftBarParts.join(pt.fg("faint", " · "));
		const compactHud = leftBarParts.join(" ");
		const mergedFullLeft = leftBar ? `${leftFoot}${pt.fg("faint", " · ")}${leftBar}` : leftFoot;
		const mergedCompactLeft = compactHud ? `${leftFoot}${pt.fg("faint", " · ")}${compactHud}` : leftFoot;

		let statusHudRows: string[];
		if (visibleWidth(mergedFullLeft) + (rightFootFull ? 2 + visibleWidth(rightFootFull) : 0) <= innerWidth) {
			const gap = Math.max(0, innerWidth - visibleWidth(mergedFullLeft) - visibleWidth(rightFootFull));
			statusHudRows = [`${mergedFullLeft}${" ".repeat(gap)}${rightFootFull}`];
		} else if (
			visibleWidth(mergedCompactLeft) + (rightFootShort ? 2 + visibleWidth(rightFootShort) : 0) <=
			innerWidth
		) {
			const gap = Math.max(0, innerWidth - visibleWidth(mergedCompactLeft) - visibleWidth(rightFootShort));
			statusHudRows = [`${mergedCompactLeft}${" ".repeat(gap)}${rightFootShort}`];
		} else {
			const rightFootFallback =
				visibleWidth(leftFoot) + 1 + visibleWidth(rightFootFull) <= innerWidth ? rightFootFull : rightFootShort;
			const footGap = Math.max(1, innerWidth - visibleWidth(leftFoot) - visibleWidth(rightFootFallback));
			const stepStatusRow = `${leftFoot}${" ".repeat(footGap)}${rightFootFallback}`;
			statusHudRows = [stepStatusRow, leftBar];
		}

		const alertRows: string[] = [];
		const alertWrapW = Math.max(8, innerWidth - 2);
		if (diagEnabled && diagItems.length > 0) {
			for (const item of diagItems.slice(0, 2)) {
				const reason = item.summary || item.checker || "error";
				const wrapped = wrapTextWithAnsi(`✗ ${item.file}: ${reason}`, alertWrapW);
				wrapped.slice(0, 2).forEach((chunk, idx) => {
					alertRows.push(pt.fg(tone("error"), idx === 0 ? chunk : `  ${chunk}`));
				});
			}
			if (diagItems.length > 2) {
				alertRows.push(pt.fg(tone("error"), `✗ +${diagItems.length - 2} more diag errors`));
			}
		} else if (diagEnabled && diagErr > 0) {
			alertRows.push(pt.fg(tone("error"), `✗ ${diagErr} unfixed diagnostic error${diagErr === 1 ? "" : "s"}`));
		}
		if (wdEnabled && (wdStatus === "stall" || wdStatus === "loop")) {
			const alertRole: PanelColorRole = wdStatus === "stall" ? "error" : "warning";
			const alertMsg = formatWatchdogAlert(ov?.watchdog?.alert) || `watchdog ${wdStatus}`;
			const wrapped = wrapTextWithAnsi(`⚠ ${alertMsg}`, alertWrapW);
			wrapped.slice(0, 2).forEach((chunk, idx) => {
				alertRows.push(pt.fg(tone(alertRole), idx === 0 ? chunk : `  ${chunk}`));
			});
		}

		const quotaRows = buildQuotaRows(
			this.#store.state.quota,
			this.#store.state.quotaLoading,
			this.#store.state.quotaError,
			this.#store.state.quotaFetchedAt,
			this.#store.state.modelId,
			innerWidth,
			totalHeight,
			pt,
			dimmedAll,
		);

		let hintText = "";
		if (this.#store.state.focused) {
			hintText =
				innerWidth >= 43
					? "j/k scroll · 1-7 used · t topics · Esc back"
					: innerWidth >= 26
						? "j/k scroll · 1-7 · t · Esc"
						: innerWidth >= 22
							? "j/k scroll · 1-7 · Esc"
							: "j/k · 1-7 · Esc";
		} else if (this.#toggleKey) {
			const full = `${this.#focusKey} focus · ${this.#toggleKey} hide`;
			const short = `${this.#focusKey} · ${this.#toggleKey} hide`;
			hintText = innerWidth >= full.length ? full : innerWidth >= short.length ? short : "";
		} else {
			const full = `${this.#focusKey} focus`;
			hintText = innerWidth >= full.length ? full : innerWidth >= this.#focusKey.length ? this.#focusKey : "";
		}
		const hintLines = hintText ? [pt.fg("faint", truncateToWidth(hintText, innerWidth, "…"))] : [];

		const bottomRows = [fullRule, ...alertRows, ...statusHudRows, ...quotaRows, ...hintLines];

		// PLAN rows
		const steps = ov?.steps?.length ? ov.steps : (ov?.previous?.steps ?? []);
		const usingPrevSteps = Boolean(ov && !ov.steps?.length && ov.previous?.steps?.length);
		const allPlanRows: PlanRow[] =
			steps.length > 0
				? buildPlanRows(steps, innerWidth, pt, dimmedAll || usingPrevSteps)
				: [{ body: pt.fg("faint", ov?.status === "planning" ? "… steps" : "—"), isActive: false }];

		// Allocate optional vertical spacing strictly from leftover slack so PLAN never scrolls before blanks collapse.
		const bodyCapTotal = Math.max(1, totalHeight - bottomRows.length);
		const topBaseRows = sessRows.length + topicRows.length + 1 + askRows.length + takeRows.length + 1;
		const hasUsed = usedCompactLines.length > 0;
		const usedCompactBlockLen = hasUsed ? 1 + usedCompactLines.length : 0;
		const minFullBody = topBaseRows + allPlanRows.length + resultRows.length + usedCompactBlockLen;
		let rem = Math.max(0, bodyCapTotal - minFullBody);

		const usedWrapExtra = hasUsed ? usedWrappedLines.length - usedCompactLines.length : 0;
		let chosenUsedLines = usedCompactLines;
		if (hasUsed && usedWrapExtra > 0 && rem >= usedWrapExtra) {
			rem -= usedWrapExtra;
			chosenUsedLines = usedWrappedLines;
		}
		const gapBeforeRes = resultRows.length > 0 && rem >= 1;
		if (gapBeforeRes) rem -= 1;
		const ruleCount = 2 + (hasUsed ? 1 : 0);
		const blankAfterRule = rem >= ruleCount;
		if (blankAfterRule) rem -= ruleCount;
		const pairCost = (topicRows.length > 0 ? 1 : 0) + 1;
		const blankBetweenPairs = rem >= pairCost;
		if (blankBetweenPairs) rem -= pairCost;

		const topLines: string[] = [...sessRows];
		if (topicRows.length > 0) {
			if (blankBetweenPairs) topLines.push("");
			topLines.push(...topicRows);
		}
		topLines.push(ruleStr);
		if (blankAfterRule) topLines.push("");
		topLines.push(...askRows);
		if (blankBetweenPairs) topLines.push("");
		topLines.push(...takeRows);
		topLines.push(ruleStr);
		if (blankAfterRule) topLines.push("");

		const postPlanResult: string[] = gapBeforeRes ? ["", ...resultRows] : [...resultRows];
		const usedBlock: string[] = hasUsed
			? blankAfterRule
				? [ruleStr, "", ...chosenUsedLines]
				: [ruleStr, ...chosenUsedLines]
			: [];

		const availAfterTop = Math.max(1, totalHeight - topLines.length - postPlanResult.length - bottomRows.length);
		const showUsed = usedBlock.length > 0 && availAfterTop - usedBlock.length >= Math.min(3, allPlanRows.length);
		const planBudget = Math.max(
			1,
			totalHeight - topLines.length - postPlanResult.length - (showUsed ? usedBlock.length : 0) - bottomRows.length,
		);

		const planLabel = pt.fg("label", "PLAN".padEnd(LABEL_COL));
		const planPad = " ".repeat(LABEL_COL);
		const planBodies: string[] = [];

		if (allPlanRows.length <= planBudget) {
			for (const r of allPlanRows) planBodies.push(r.body);
		} else {
			let start = this.#store.state.scrollTop;
			if (this.#store.state.planFollow) {
				const activeIdx = allPlanRows.findIndex((r) => r.isActive);
				if (activeIdx >= 0) {
					start = Math.max(0, activeIdx - 1);
				}
			}
			const hasScrollChrome = planBudget >= 4;
			if (!hasScrollChrome) {
				const maxStart = Math.max(0, allPlanRows.length - planBudget);
				start = Math.min(Math.max(0, start), maxStart);
				this.#store.state.scrollTop = start;
				for (const r of allPlanRows.slice(start, start + planBudget)) {
					planBodies.push(r.body);
				}
			} else {
				const maxStart = Math.max(0, allPlanRows.length - (planBudget - 2));
				start = Math.min(Math.max(0, start), maxStart);
				this.#store.state.scrollTop = start;

				const hasTop = start > 0;
				const tentativeEnd = start + (planBudget - (hasTop ? 1 : 0));
				const hasBottom = tentativeEnd < allPlanRows.length;
				const bodyCap = Math.max(1, planBudget - (hasTop ? 1 : 0) - (hasBottom ? 1 : 0));
				const end = Math.min(allPlanRows.length, start + bodyCap);

				if (hasTop) {
					planBodies.push(pt.fg("faint", `── ↑ ${start} more ──`));
				}
				for (let i = start; i < end; i++) {
					const row = allPlanRows[i];
					if (row) planBodies.push(row.body);
				}
				const rem = allPlanRows.length - end;
				if (hasBottom && rem > 0) {
					planBodies.push(pt.fg("faint", `↓ ${rem} more`));
				}
			}
		}

		const planLines = planBodies.map((body, idx) => `${idx === 0 ? planLabel : planPad}${body}`);

		const body: string[] = [...topLines, ...planLines, ...postPlanResult];
		if (showUsed) body.push(...usedBlock);

		const fillerCount = Math.max(0, totalHeight - body.length - bottomRows.length);
		for (let i = 0; i < fillerCount; i++) body.push("");
		const fullContent = [...body.slice(0, Math.max(0, totalHeight - bottomRows.length)), ...bottomRows];

		if (this.#store.state.modal) {
			const modal = this.#store.state.modal;
			let modalLines: string[] = [];
			if (modal.kind === "topics") {
				const topics: string[] = Array.isArray(ov?.about?.topics) ? ov.about.topics : [];
				const res = renderTopicsModal(topics, modal.scroll, innerWidth, Math.max(8, totalHeight - 5), pt);
				modal.scroll = Math.min(modal.scroll, res.maxScroll);
				modalLines = res.lines;
			} else if (modal.kind === "used") {
				const detail = ov?.usedDetails?.[modal.category];
				const res = renderUsedModal(
					modal.category,
					detail,
					this.#store.state.cwd,
					modal.selected,
					modal.scroll,
					innerWidth,
					Math.max(8, totalHeight - 5),
					pt,
				);
				modal.scroll = res.scroll;
				modalLines = res.lines;
			}
			const startRow = Math.max(2, Math.floor((fullContent.length - modalLines.length) / 2));
			for (let i = 0; i < modalLines.length && startRow + i < fullContent.length - bottomRows.length; i++) {
				const line = modalLines[i];
				if (line !== undefined) fullContent[startRow + i] = line;
			}
		}

		this.#cachedWidth = width;
		this.#cachedRows = totalHeight;
		this.#cachedThemeSig = pt.signature;
		this.#cachedLines = fullContent.map((line) => paintLine(line, width, pt, { borderRole }));
		return this.#cachedLines;
	}
}
