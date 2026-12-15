import type { PlanEntry, SessionUpdate } from "@agentclientprotocol/sdk/unstable";

const PLAN_LIMIT = 100;
const TEXT_LIMIT = 500;
const MARKDOWN_LINES = 20;
const MARK: ReadonlyMap<string, string> = new Map([
	["completed", "[x]"],
	["in_progress", "[>]"],
	["pending", "[ ]"],
]);

export interface Plan {
	readonly id: string | undefined;
	readonly lines: readonly string[];
}

type PlanUpdate = Extract<SessionUpdate, { sessionUpdate: "plan" | "plan_update" | "plan_removed" }>;

const PLAN_UPDATES: ReadonlySet<string> = new Set(["plan", "plan_update", "plan_removed"]);

export function isPlanUpdate(update: SessionUpdate): update is PlanUpdate {
	return PLAN_UPDATES.has(update.sessionUpdate);
}

function steps(id: string | undefined, entries: readonly PlanEntry[]): Plan | undefined {
	if (entries.every((entry) => entry.status === "completed")) return undefined;
	const shown = entries
		.slice(0, PLAN_LIMIT)
		.map((entry) => `${MARK.get(entry.status) ?? "[ ]"} ${entry.content.slice(0, TEXT_LIMIT)}`);
	return { id, lines: ["Antigravity plan", ...shown] };
}

export function nextPlan(current: Plan | undefined, update: PlanUpdate): Plan | undefined {
	if (update.sessionUpdate === "plan") return steps(undefined, update.entries);
	if (update.sessionUpdate === "plan_removed") return current?.id === update.planId ? undefined : current;
	const { plan } = update;
	if (plan.type === "items" && "entries" in plan) return steps(plan.planId, plan.entries);
	if (plan.type === "markdown" && "content" in plan) {
		const nonEmpty = plan.content.split("\n").filter((line) => line.trim() !== "");
		const shown = nonEmpty.slice(0, MARKDOWN_LINES).map((line) => line.slice(0, TEXT_LIMIT));
		const more = nonEmpty.length - shown.length;
		return {
			id: plan.planId,
			lines: ["Antigravity plan", ...shown, ...(more > 0 ? [`… ${more} more lines`] : [])],
		};
	}
	return current;
}
