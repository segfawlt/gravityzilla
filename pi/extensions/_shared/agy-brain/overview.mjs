import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join } from "node:path";
import { enrichTake, readIntent } from "./intent.mjs";
import { appDataDirs, brainDirOf, ID_RE, intentPath, outcomePath, topicsPath, transcriptPath } from "./paths.mjs";
import {
	collectUsed,
	computeContext,
	extractNativeSteps,
	readHeadText,
	readRows,
	resolveTurnSteps,
	summarize,
	toolCalls,
	unquote,
} from "./transcript.mjs";

const OUTCOME_KINDS = ["clear", "needs_input", "caveats", "blocked"];
const OUTCOME_MARKS = { clear: "✓", needs_input: "?", caveats: "!", blocked: "✗" };
const OUTCOME_LABELS = { clear: "clear", needs_input: "needs input", caveats: "caveats", blocked: "blocked" };

function readJsonSafe(filePath) {
	try {
		return JSON.parse(readFileSync(filePath, "utf8"));
	} catch {
		return null;
	}
}

function clamp(v, max) {
	if (typeof v !== "string") return "";
	const raw = v;
	let out = "";
	let prevSpace = true;
	for (let i = 0; i < raw.length; i++) {
		const code = raw.charCodeAt(i);
		if (code <= 32 || code === 127) {
			if (!prevSpace) {
				out += " ";
				prevSpace = true;
			}
		} else {
			out += raw[i];
			prevSpace = false;
		}
	}
	const s = out.trim();
	return s.length > max ? `${s.slice(0, max - 1)}…` : s;
}

export function newestConversation(dirs = appDataDirs()) {
	let best = null;
	for (const d of dirs) {
		const root = join(d, "brain");
		let names = [];
		try {
			names = readdirSync(root);
		} catch {
			continue;
		}
		for (const n of names) {
			if (!ID_RE.test(n)) continue;
			const t = transcriptPath(join(root, n));
			if (!existsSync(t)) continue;
			const m = statSync(t).mtimeMs;
			if (!best || m > best.m) best = { id: n, m };
		}
	}
	return best?.id ?? null;
}

export function computeStepProgress(steps) {
	const list = Array.isArray(steps) ? steps : [];
	const total = list.length;
	if (!total) return { done: 0, active: null, activeText: "", total: 0, label: "" };
	const done = list.filter((s) => s.status === "completed").length;
	const activeIdx = list.findIndex((s) => s.status === "in_progress");
	if (activeIdx >= 0) {
		return {
			done,
			active: activeIdx + 1,
			activeText: list[activeIdx].text || "",
			total,
			label: `${done} done · on ${activeIdx + 1} of ${total}`,
		};
	}
	return { done, active: null, activeText: "", total, label: `${done}/${total} steps` };
}

export function hang(steps, spawns = []) {
	if (!Array.isArray(steps) || !steps.length) return [];
	const left = [...spawns];
	const perStep = steps.map((step) =>
		(Array.isArray(step.agents) ? step.agents : []).map((spec) => {
			const s = String(spec ?? "").trim();
			const idx = left.findIndex(
				(o) =>
					String(o.name ?? "")
						.trim()
						.toLowerCase() === s.toLowerCase(),
			);
			if (idx < 0)
				return { id: null, name: s.replace(/^@/, ""), description: "", status: "planned", type: "", model: "" };
			const [m] = left.splice(idx, 1);
			return {
				id: m.id ?? null,
				name: m.name || "agent",
				description: m.description || "",
				status: m.status || "running",
				type: m.type || "",
				model: m.model || "",
			};
		}),
	);
	const curIdx = steps.findIndex((s) => s.status === "in_progress");
	for (const o of left) {
		const target = curIdx >= 0 ? curIdx : steps.length - 1;
		perStep[target]?.push({
			id: o.id ?? null,
			name: o.name || "agent",
			description: o.description || "",
			status: o.status || "running",
			type: o.type || "",
			model: o.model || "",
		});
	}
	return steps.map((s, idx) => ({ index: idx + 1, text: s.text, status: s.status, agents: perStep[idx] ?? [] }));
}

export function readTopicsState(filePath) {
	const raw = readJsonSafe(filePath);
	if (!raw || typeof raw !== "object") return null;
	return {
		at: Number.isInteger(raw.at) ? raw.at : 0,
		summary: typeof raw.summary === "string" ? raw.summary : "",
		topics: Array.isArray(raw.topics) ? raw.topics.filter((t) => typeof t === "string" && t.trim()) : [],
		ask: typeof raw.ask === "string" ? raw.ask : "",
		askUserStep: Number.isInteger(raw.askUserStep) ? raw.askUserStep : -1,
		running: Boolean(raw.running),
		failed: Boolean(raw.failed),
	};
}

export function readOutcomeState(filePath) {
	const raw = readJsonSafe(filePath);
	if (!raw || typeof raw !== "object") return null;
	return {
		userStep: Number.isInteger(raw.userStep) ? raw.userStep : -1,
		finalStep: Number.isInteger(raw.finalStep) ? raw.finalStep : -1,
		kind: typeof raw.kind === "string" && OUTCOME_KINDS.includes(raw.kind) ? raw.kind : "",
		label: typeof raw.label === "string" ? clamp(raw.label, 18) : "",
		summary: typeof raw.summary === "string" ? clamp(raw.summary, 100) : "",
		items: Array.isArray(raw.items)
			? raw.items
					.filter((x) => typeof x === "string")
					.map((x) => clamp(x, 85))
					.filter(Boolean)
					.slice(0, 3)
			: [],
		running: Boolean(raw.running),
		failed: Boolean(raw.failed),
	};
}

export function buildHeuristicOutcome(turnRows, { take = null } = {}) {
	const rows = Array.isArray(turnRows) ? turnRows : [];
	const lastReplyRow =
		[...rows]
			.reverse()
			.find((r) => r?.type === "PLANNER_RESPONSE" && r?.status === "DONE" && toolCalls(r).length === 0) ?? null;
	const finalStep = typeof lastReplyRow?.step_index === "number" ? lastReplyRow.step_index : -1;
	const finalReply = String(lastReplyRow?.content ?? "");
	const editedFiles = [];
	let shellErrors = 0;
	let failedCheck = false;
	let unresolvedErrors = false;
	let askedQuestion = false;
	let lastEditIdx = -1;
	let passedAfterEdit = false;

	for (let i = 0; i < rows.length; i++) {
		const r = rows[i];
		if (!r) continue;
		if (r.type === "ERROR_MESSAGE") {
			unresolvedErrors = true;
			continue;
		}
		if (r.type !== "PLANNER_RESPONSE") continue;
		let hasCmd = false;
		let hasCheck = false;
		for (const c of toolCalls(r)) {
			const name = String(c?.name ?? "");
			if (/^(write_file|edit_file|replace_file_content|multi_replace_file_content|write_to_file)$/.test(name)) {
				lastEditIdx = i;
				passedAfterEdit = false;
				const p = unquote(c?.args?.Path ?? c?.args?.AbsolutePath ?? c?.args?.TargetFile ?? c?.args?.path);
				if (typeof p === "string" && p.trim() && !editedFiles.includes(p.trim())) editedFiles.push(p.trim());
			} else if (name === "ask_question") askedQuestion = true;
			else if (name === "run_command") {
				hasCmd = true;
				if (
					/\b(test|vitest|pytest|typecheck|tsc|check|lint)\b/i.test(
						String(unquote(c?.args?.CommandLine ?? c?.args?.command ?? "")),
					)
				)
					hasCheck = true;
			}
		}
		const err = r.status === "ERROR";
		if (hasCmd && !err) {
			unresolvedErrors = false;
			if (lastEditIdx >= 0 && i > lastEditIdx && hasCheck) passedAfterEdit = true;
		} else if (hasCmd && err) {
			shellErrors += 1;
			if (hasCheck) failedCheck = true;
			unresolvedErrors = true;
		} else if (err) unresolvedErrors = true;
	}

	const verifyState =
		failedCheck || (editedFiles.length > 0 && shellErrors > 0 && unresolvedErrors)
			? "failed"
			: editedFiles.length === 0
				? "none"
				: passedAfterEdit
					? "passed"
					: "unverified";
	const prose = finalReply.replace(/```[\s\S]*?```/g, "\n");
	let kind = "clear";
	if (verifyState === "failed" || (unresolvedErrors && /\b(blocked|cannot proceed|permission denied)\b/i.test(prose)))
		kind = "blocked";
	else if (askedQuestion || /^\s*\*\*Next:\*\*/im.test(prose) || /\?["'”’)]*$/.test(prose.trim()))
		kind = "needs_input";
	else if (verifyState === "unverified" || unresolvedErrors || /\*\*Not covered:\*\*/i.test(prose)) kind = "caveats";
	else if (take?.stance === "against" && editedFiles.length === 0) kind = "needs_input";

	return {
		finalStep,
		kind,
		mark: OUTCOME_MARKS[kind],
		label:
			kind === "blocked" && verifyState === "failed"
				? "check failed"
				: kind === "caveats" && verifyState === "unverified"
					? "unverified"
					: OUTCOME_LABELS[kind],
		summary: clamp(prose.split("\n").find((l) => l.trim() && !/^#|^---/.test(l.trim())) || "", 95),
		items: [],
		evidence: editedFiles.length ? `${editedFiles.length} file${editedFiles.length === 1 ? "" : "s"} edited` : "",
		editedCount: editedFiles.length,
		verifyState,
		source: "heuristic",
		running: false,
		failed: false,
		archiveSafe: kind === "clear" && verifyState !== "failed" && verifyState !== "unverified" && !unresolvedErrors,
	};
}

export function readDiagnostics(cid, home = homedir()) {
	const diagRoot = join(home, ".agents", "diagnostics");
	const stateFile = join(diagRoot, "state.json");
	const pendDir = join(diagRoot, "pending");
	if (!existsSync(diagRoot) || (!existsSync(stateFile) && !existsSync(pendDir))) {
		return { enabled: false, count: 0, items: [] };
	}
	try {
		if (existsSync(stateFile)) {
			const st = readJsonSafe(stateFile);
			if (st?.enabled === false) return { enabled: false, count: 0, items: [] };
		}
		const pendFile = cid ? join(pendDir, `${cid}.json`) : "";
		if (!pendFile || !existsSync(pendFile)) return { enabled: true, count: 0, items: [] };
		const pend = readJsonSafe(pendFile);
		const unfixed = pend?.active_unfixed;
		const items = [];
		if (Array.isArray(unfixed)) {
			for (const entry of unfixed) {
				if (!entry || typeof entry !== "object" || Array.isArray(entry)) continue;
				const f = typeof entry.file === "string" ? entry.file : typeof entry.path === "string" ? entry.path : "";
				const checker = typeof entry.checker === "string" ? entry.checker : "";
				const rawSummary =
					typeof entry.summary === "string"
						? entry.summary
						: typeof entry.message === "string"
							? entry.message
							: "";
				const summary = rawSummary.trim();
				if (!f && !checker && !summary) continue;
				items.push({
					file: f ? basename(f) : "unknown",
					checker,
					summary,
				});
			}
		} else if (unfixed && typeof unfixed === "object") {
			for (const [f, entry] of Object.entries(unfixed)) {
				if (!entry || typeof entry !== "object" || Array.isArray(entry)) continue;
				const checker = typeof entry.checker === "string" ? entry.checker : "";
				const rawSummary =
					typeof entry.summary === "string"
						? entry.summary
						: typeof entry.message === "string"
							? entry.message
							: "";
				const summary = rawSummary.trim();
				items.push({
					file: typeof f === "string" && f ? basename(f) : "unknown",
					checker,
					summary,
				});
			}
		}
		return { enabled: true, count: items.length, items };
	} catch {
		return { enabled: false, count: 0, items: [] };
	}
}

export function resolveTurnOutcome(turnRows, { userStep = -1, storedOutcome = null, take = null } = {}) {
	const heuristic = buildHeuristicOutcome(turnRows, { take });
	const same = Boolean(
		storedOutcome?.kind &&
			storedOutcome.finalStep === heuristic.finalStep &&
			(userStep >= 0 ? storedOutcome.userStep === userStep : heuristic.finalStep >= 0),
	);
	return same
		? {
				...heuristic,
				kind: storedOutcome.kind,
				mark: OUTCOME_MARKS[storedOutcome.kind] || heuristic.mark,
				label: storedOutcome.label || OUTCOME_LABELS[storedOutcome.kind],
				summary: storedOutcome.summary || heuristic.summary,
				items: storedOutcome.items,
				source: "worker",
			}
		: heuristic;
}

export function finalizeTurnSteps(steps, { turnDone = false, outcome = null } = {}) {
	const list = Array.isArray(steps) ? steps : [];
	if (!turnDone || !list.length || outcome?.kind === "needs_input" || outcome?.kind === "blocked") {
		return list;
	}
	return list.map((s) => (s.status === "skipped" || s.status === "failed" ? s : { ...s, status: "completed" }));
}

export function buildOverview(brain, now = Date.now()) {
	const conv = basename(brain);
	const geminiDir = dirname(dirname(dirname(brain)));
	const home = basename(geminiDir) === ".gemini" ? dirname(geminiDir) : homedir();
	const tp = transcriptPath(brain);
	const rows = readRows(tp);
	const headText = readHeadText(tp);
	const facts = summarize(rows, now);
	const stored = readIntent(intentPath(brain));
	const topicsState = readTopicsState(topicsPath(brain));
	const about = {
		summary: topicsState?.summary || "",
		topics: Array.isArray(topicsState?.topics) ? topicsState.topics : [],
		running: Boolean(topicsState?.running),
		failed: Boolean(topicsState?.failed && !topicsState?.running),
	};
	const fresh = stored && stored.userStep === facts.userStep ? stored : null;
	const workerAsk =
		topicsState && topicsState.askUserStep === facts.userStep && topicsState.ask ? topicsState.ask : "";
	const rawSteps = resolveTurnSteps(facts.turnRows, fresh);
	const hungSteps = hang(rawSteps);

	let outcome = null;
	if (facts.status === "done") {
		outcome = resolveTurnOutcome(facts.turnRows, {
			userStep: facts.userStep,
			storedOutcome: readOutcomeState(outcomePath(brain)),
			take: fresh?.take ? enrichTake(fresh.take) : null,
		});
	}
	const steps = finalizeTurnSteps(hungSteps, { turnDone: facts.status === "done", outcome });
	const stepProgress = computeStepProgress(steps);

	const wdDir = join(home, ".agents", "watchdog");
	const wdEnabled = existsSync(wdDir) && readJsonSafe(join(wdDir, "state.json"))?.enabled !== false;
	const wdSess = conv ? readJsonSafe(join(wdDir, "sessions", `${conv}.json`)) : null;
	const startMs = facts.turnStartedAt ? Date.parse(facts.turnStartedAt) : 0;
	const lastMs = facts.lastStepAt ? Date.parse(facts.lastStepAt) : 0;
	const active = facts.status === "planning" || facts.status === "working";
	const elapsedMs = startMs > 0 ? Math.max(0, Math.round((active ? now : lastMs || startMs) - startMs)) : 0;
	const watchdog = {
		enabled: wdEnabled,
		status: wdEnabled ? "ok" : "off",
		turnSteps: facts.turnSteps,
		turnTools: facts.turnTools,
		turnStartedAt: facts.turnStartedAt,
		lastStepAt: facts.lastStepAt,
		elapsedMs,
		alert: null,
	};

	const context = computeContext(rows, {
		fallbackModel: typeof wdSess?.model === "string" ? wdSess.model : "",
		headText,
	});
	const { used, usedDetails } = collectUsed(facts.turnRows);
	const prevNative = extractNativeSteps(facts.prevTurnRows);
	let previous = null;
	if (active && !fresh?.take && (stored?.wants || prevNative.length)) {
		const prevUserStep = typeof facts.prevUserStep === "number" ? facts.prevUserStep : -1;
		const prevRawSteps = prevNative.length ? prevNative : stored?.steps || [];
		const prevStepsMatchPrevTurn = prevNative.length > 0 || (prevUserStep >= 0 && stored?.userStep === prevUserStep);
		const prevDone = Boolean(facts.prevTurnDone && prevStepsMatchPrevTurn);
		const prevOutcome =
			prevDone && prevRawSteps.length > 0
				? resolveTurnOutcome(facts.prevTurnRows, {
						userStep: prevUserStep,
						storedOutcome: readOutcomeState(outcomePath(brain)),
						take: stored && stored.userStep === prevUserStep && stored.take ? enrichTake(stored.take) : null,
					})
				: null;
		previous = {
			wants: stored?.wants || "",
			take: stored?.take ? enrichTake(stored.take) : null,
			steps: finalizeTurnSteps(hang(prevRawSteps), { turnDone: prevDone, outcome: prevOutcome }),
		};
	}

	return {
		about,
		status: facts.status,
		waitingAgents: 0,
		ask: facts.ask,
		wants: fresh?.wants || workerAsk || "",
		wantsSource: fresh?.wants ? "agent" : workerAsk ? "worker" : "",
		take: fresh?.take ? enrichTake(fresh.take) : null,
		steps,
		stepProgress,
		done: stepProgress.done,
		outcome,
		reported: Boolean(fresh?.take || fresh?.wants || rawSteps.length > 0),
		previous,
		context,
		watchdog,
		git: { branch: null, dirty: false },
		used,
		usedDetails,
		files: facts.files,
		turnStartedAt: facts.turnStartedAt,
		lastStepAt: facts.lastStepAt,
		stepCount: facts.steps,
	};
}

export function resolveOverview({ conversationId = "", etag = "" } = {}, dirs = appDataDirs()) {
	const raw = String(conversationId ?? "");
	const conv = ID_RE.test(raw) && brainDirOf(raw, dirs) ? raw : newestConversation(dirs);
	const brain = brainDirOf(conv, dirs);
	if (!brain) return { conversationId: conv || null, overview: null };
	const overview = buildOverview(brain, Date.now());
	const stable = { ...overview, watchdog: overview.watchdog ? { ...overview.watchdog, elapsedMs: 0 } : null };
	const nextEtag = createHash("sha1").update(JSON.stringify(stable)).digest("hex").slice(0, 16);
	if (etag && etag === nextEtag) return { conversationId: conv, unchanged: true, etag: nextEtag };
	return { conversationId: conv, overview, etag: nextEtag };
}
