import { readFileSync } from "node:fs";

export const STANCES = ["fine", "concern", "against", "unsure"];
export const TAKE_MARKS = { fine: "✓", concern: "!", against: "✗", unsure: "?" };
export const STEP_STATES = ["pending", "in_progress", "completed", "skipped", "failed"];
const MAX = { wants: 160, label: 16, why: 60, step: 100, steps: 20, agents: 24 };

function str(v, max) {
	if (typeof v !== "string") return "";
	let out = "";
	let prevSpace = true;
	for (let i = 0; i < v.length; i++) {
		const code = v.charCodeAt(i);
		const isCtrlOrSpace = code <= 32 || code === 127;
		if (isCtrlOrSpace) {
			if (!prevSpace) {
				out += " ";
				prevSpace = true;
			}
		} else {
			out += v[i];
			prevSpace = false;
		}
	}
	const trimmed = out.trim();
	if (!trimmed) return "";
	return trimmed.length > max ? `${trimmed.slice(0, max - 1)}…` : trimmed;
}

export function readTake(raw) {
	if (!raw || typeof raw !== "object") return null;
	const stance = typeof raw.stance === "string" && STANCES.includes(raw.stance) ? raw.stance : null;
	const label = str(raw.label, MAX.label);
	if (!stance || !label) return null;
	return { stance, label, why: str(raw.why, MAX.why), mark: TAKE_MARKS[stance] };
}

export const enrichTake = readTake;

export function normalizeSteps(raw) {
	if (!Array.isArray(raw)) return null;
	const out = [];
	for (const item of raw) {
		if (out.length >= MAX.steps) break;
		if (typeof item === "string") {
			const text = str(item, MAX.step);
			if (text) out.push({ text, status: "pending", agents: [] });
			continue;
		}
		if (!item || typeof item !== "object") continue;
		const text = str(item.text, MAX.step);
		if (!text) continue;
		const status = typeof item.status === "string" && STEP_STATES.includes(item.status) ? item.status : "pending";
		const agents = Array.isArray(item.agents)
			? item.agents
					.map((a) => str(a, MAX.step))
					.filter(Boolean)
					.slice(0, MAX.agents)
			: [];
		out.push({ text, status, agents });
	}
	return out.length ? out : null;
}

export function readIntent(filePath) {
	try {
		const raw = JSON.parse(readFileSync(filePath, "utf8"));
		if (!raw || typeof raw !== "object") return null;
		return {
			userStep: Number.isInteger(raw.userStep) ? raw.userStep : -1,
			wants: str(raw.wants, MAX.wants),
			take: readTake(raw.take),
			steps: normalizeSteps(raw.steps) || [],
			updatedAt: typeof raw.updatedAt === "string" ? raw.updatedAt : "",
		};
	} catch {
		return null;
	}
}
