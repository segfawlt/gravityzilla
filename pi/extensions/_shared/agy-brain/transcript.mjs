import { closeSync, existsSync, openSync, readFileSync, readSync, statSync } from "node:fs";
import { basename } from "node:path";

export const IDLE_MS = 5 * 60 * 1000;
const TAIL_BYTES = 8 * 1024 * 1024;
const HEAD_BYTES = 64 * 1024;

export const USED_CATEGORIES = ["files", "memory", "learnings", "skills", "shell", "web", "agents", "other"];

const CATEGORIES = [
	[
		"files",
		/^(read_file|view_file|view_file_outline|write_file|edit_file|replace_file_content|multi_replace_file_content|write_to_file|list_dir|find_by_name|grep_search|read_many_files|glob|grep)$/,
	],
	["shell", /^(run_command|send_command_input|command_status|manage_task)$/],
	["web", /^(search_web|read_url_content|read_url|browser_.*|.*web.*)$/],
	["agents", /^(invoke_subagent|send_message|manage_subagents|swarm|run_workflow)$/],
];

export function unquote(v) {
	if (typeof v !== "string") return v;
	if (
		(v.startsWith('"') && v.endsWith('"')) ||
		(v.startsWith("[") && v.endsWith("]")) ||
		(v.startsWith("{") && v.endsWith("}"))
	) {
		try {
			return JSON.parse(v);
		} catch {}
	}
	return v.replace(/^"|"$/g, "");
}

export function isMarginToolCall(name, args) {
	const n = String(name ?? "");
	if (
		/^margin/.test(n) ||
		/margin_(intent|overview)/.test(n) ||
		n === "swarm_wait" ||
		n === "read_board" ||
		n === "post_message" ||
		n === "update_steps" ||
		n === "update_focus"
	) {
		return true;
	}
	if (n === "call_mcp_tool" && args && typeof args === "object") {
		const srv = String(unquote(args.ServerName ?? "") || "");
		const tl = String(unquote(args.ToolName ?? "") || "");
		if (/^margin/.test(srv) || /^margin/.test(tl) || /margin_(intent|overview)/.test(tl)) return true;
	}
	return false;
}

export function categoryOf(name, args) {
	const n = String(name ?? "");
	if (isMarginToolCall(n, args)) return null;
	for (const [cat, re] of CATEGORIES) if (re.test(n)) return cat;
	return "other";
}

export function stripUserText(content) {
	let t = String(content ?? "");
	const m = /<USER_REQUEST>([\s\S]*?)<\/USER_REQUEST>/.exec(t);
	if (m) t = m[1];
	return t
		.replace(/<ADDITIONAL_METADATA>[\s\S]*?<\/ADDITIONAL_METADATA>/g, "")
		.replace(/<USER_SETTINGS_CHANGE>[\s\S]*?<\/USER_SETTINGS_CHANGE>/g, "")
		.trim();
}

function parseRows(text) {
	const rows = [];
	for (const line of text.split("\n")) {
		if (!line) continue;
		try {
			rows.push(JSON.parse(line));
		} catch {}
	}
	return rows;
}

export function readRows(path, maxTailBytes = TAIL_BYTES) {
	if (!existsSync(path)) return [];
	const size = statSync(path).size;
	if (size <= maxTailBytes) return parseRows(readFileSync(path, "utf-8"));
	const fd = openSync(path, "r");
	try {
		const buf = Buffer.allocUnsafe(maxTailBytes);
		const bytesRead = readSync(fd, buf, 0, maxTailBytes, size - maxTailBytes);
		const chunk = buf.toString("utf-8", 0, bytesRead);
		const nl = chunk.indexOf("\n");
		return parseRows(nl >= 0 ? chunk.slice(nl + 1) : chunk);
	} finally {
		closeSync(fd);
	}
}

/**
 * Incremental byte-offset JSONL reader for `transcript.jsonl` / Pi `.jsonl` files.
 * Reads only newly appended bytes when the file grew since `prevState`, or resets on truncation.
 */
export function readRowsIncremental(filePath, prevState = null, opts = {}) {
	const maxTailBytes = opts.maxTailBytes ?? TAIL_BYTES;
	const maxRows = opts.maxRows ?? 5000;
	if (!filePath || !existsSync(filePath)) {
		return {
			rows: [],
			state: { offset: 0, mtimeMs: 0, size: 0, remainder: "", rows: [] },
			changed: Boolean(prevState?.rows?.length),
		};
	}
	const st = statSync(filePath);
	if (prevState && st.size === prevState.size && st.mtimeMs === prevState.mtimeMs) {
		return { rows: prevState.rows, state: prevState, changed: false };
	}

	if (prevState && st.size >= prevState.offset && prevState.offset > 0 && st.size - prevState.offset <= maxTailBytes) {
		const delta = st.size - prevState.offset;
		if (delta === 0) {
			const nextState = { ...prevState, mtimeMs: st.mtimeMs, size: st.size };
			return { rows: nextState.rows, state: nextState, changed: false };
		}
		const fd = openSync(filePath, "r");
		try {
			const buf = Buffer.allocUnsafe(delta);
			const n = readSync(fd, buf, 0, delta, prevState.offset);
			const chunk = prevState.remainder + buf.toString("utf-8", 0, n);
			const lastNl = chunk.lastIndexOf("\n");
			const complete = lastNl >= 0 ? chunk.slice(0, lastNl) : "";
			const remainder = lastNl >= 0 ? chunk.slice(lastNl + 1) : chunk;
			const added = complete ? parseRows(complete) : [];
			const combined =
				prevState.rows.length + added.length > maxRows
					? [...prevState.rows, ...added].slice(-maxRows)
					: [...prevState.rows, ...added];
			const nextState = {
				offset: prevState.offset + n,
				mtimeMs: st.mtimeMs,
				size: st.size,
				remainder,
				rows: combined,
			};
			return { rows: combined, state: nextState, changed: added.length > 0 };
		} finally {
			closeSync(fd);
		}
	}

	const start = Math.max(0, st.size - maxTailBytes);
	const len = st.size - start;
	let rows = [];
	let remainder = "";
	if (len > 0) {
		const fd = openSync(filePath, "r");
		try {
			const buf = Buffer.allocUnsafe(len);
			const n = readSync(fd, buf, 0, len, start);
			let chunk = buf.toString("utf-8", 0, n);
			if (start > 0) {
				const firstNl = chunk.indexOf("\n");
				chunk = firstNl >= 0 ? chunk.slice(firstNl + 1) : "";
			}
			const lastNl = chunk.lastIndexOf("\n");
			const complete = lastNl >= 0 ? chunk.slice(0, lastNl) : "";
			remainder = lastNl >= 0 ? chunk.slice(lastNl + 1) : chunk;
			rows = complete ? parseRows(complete) : [];
			if (remainder) {
				try {
					rows.push(JSON.parse(remainder));
					remainder = "";
				} catch {}
			}
		} finally {
			closeSync(fd);
		}
	}
	if (rows.length > maxRows) rows = rows.slice(-maxRows);
	return { rows, state: { offset: st.size, mtimeMs: st.mtimeMs, size: st.size, remainder, rows }, changed: true };
}

export function readHeadText(path) {
	if (!existsSync(path)) return "";
	const size = statSync(path).size;
	if (size <= TAIL_BYTES) return "";
	const fd = openSync(path, "r");
	try {
		const len = Math.min(size, HEAD_BYTES);
		const buf = Buffer.allocUnsafe(len);
		const bytesRead = readSync(fd, buf, 0, len, 0);
		return buf.toString("utf-8", 0, bytesRead);
	} catch {
		return "";
	} finally {
		closeSync(fd);
	}
}

export const toolCalls = (r) => (Array.isArray(r?.tool_calls) ? r.tool_calls : []);

export const pathArg = (c) => {
	const a = c?.args ?? {};
	const v = a.Path ?? a.AbsolutePath ?? a.TargetFile ?? a.DirectoryPath ?? a.SearchPath ?? a.path ?? a.file_path;
	const u = unquote(v);
	return typeof u === "string" && u.trim() ? u.trim() : null;
};

function classifyPath(rawPath) {
	const p = String(rawPath ?? "").trim();
	if (!p) return null;
	const norm = p.replace(/\\/g, "/");
	if (/(?:^|\/)SKILL\.md$/i.test(norm)) {
		const m = /\/([^/]+)\/SKILL\.md$/i.exec(norm);
		return { kind: "skills", name: p, short: m ? m[1] : "SKILL.md" };
	}
	if (/(?:^|\/)docs\/learnings(?:\/|$)/i.test(norm)) {
		const b = basename(norm);
		return { kind: "learnings", name: p, short: b.replace(/\.(md|txt|json)$/i, "") || b };
	}
	if (/\/\.agents\/memories(?:\/|$)|\/\.claude\/projects\/[^/]+\/memory\/|(?:^|\/)MEMORY\.md$/i.test(norm)) {
		const b = basename(norm);
		return { kind: "memory", name: p, short: b.replace(/\.(md|txt|json)$/i, "") || b };
	}
	return { kind: "files", name: p, short: basename(norm) || p };
}

function clampShort(v, max = 36) {
	const raw = String(v ?? "");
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

function extractToolUses(call) {
	const name = String(call?.name ?? "");
	const args = call?.args && typeof call.args === "object" ? call.args : {};
	if (!name || isMarginToolCall(name, args)) return [];
	const cat = categoryOf(name, args);
	if (!cat) return [];
	if (cat === "files") {
		const p = pathArg(call);
		if (p) {
			const cls = classifyPath(p);
			if (cls) return [{ ...cls, source: name }];
		}
		return [{ kind: "files", name, short: name, source: name }];
	}
	if (cat === "shell") {
		const cmd = String(unquote(args.CommandLine ?? args.command ?? "") || "").trim();
		const sum = String(unquote(args.toolSummary ?? "") || "").trim();
		return [
			{
				kind: "shell",
				name: cmd ? clampShort(cmd, 240) : sum || name,
				short: clampShort(sum || cmd || name, 36),
				source: name,
			},
		];
	}
	if (cat === "web") {
		const q = String(unquote(args.query ?? args.Query ?? args.Url ?? args.url ?? "") || name).trim();
		return [{ kind: "web", name: q, short: clampShort(q, 40), source: name }];
	}
	if (cat === "agents") {
		const role = String(unquote(args.Role ?? args.AgentName ?? args.TypeName ?? args.name ?? "") || name).trim();
		return [{ kind: "agents", name: role, short: clampShort(role, 36), source: name }];
	}
	return [{ kind: "other", name, short: clampShort(name, 36), source: name }];
}

export function collectUsed(turnRows, subagentSources = []) {
	const buckets = Object.fromEntries(USED_CATEGORIES.map((k) => [k, { main: 0, agents: 0, byKey: new Map() }]));
	const record = (reader, rows) => {
		const isMain = reader === "main";
		for (const r of rows) {
			for (const c of toolCalls(r)) {
				for (const u of extractToolUses(c)) {
					const b = buckets[u.kind] ?? buckets.other;
					if (isMain) b.main += 1;
					else b.agents += 1;
					const mapKey = `${reader}\0${u.name}`;
					const prev = b.byKey.get(mapKey);
					if (prev) b.byKey.delete(mapKey);
					b.byKey.set(mapKey, {
						name: u.name,
						short: u.short || u.name,
						count: (prev?.count ?? 0) + 1,
						source: u.source || "",
						reader,
					});
				}
			}
		}
	};
	record("main", turnRows);
	for (const sub of subagentSources) {
		if (sub?.rows?.length) record(sub.reader || sub.name || "agent", sub.rows);
	}
	const used = {};
	const usedDetails = {};
	for (const k of USED_CATEGORIES) {
		const b = buckets[k];
		used[k] = b.main + b.agents;
		usedDetails[k] = { main: b.main, agents: b.agents, items: [...b.byKey.values()].reverse() };
	}
	return { used, usedDetails };
}

const safeInt = (v) => (Number.isFinite(Number(v)) && Number(v) > 0 ? Math.floor(Number(v)) : 0);

export function detectModel(rows, { fallbackModel = "", headText = "" } = {}) {
	const re = /changed setting `Model Selection` from [^\n]+? to ([^\n]+?)(?:\.\s+No need|\.\s*$)/;
	for (let i = rows.length - 1; i >= 0; i--) {
		const r = rows[i];
		if (typeof r?.model === "string" && r.model.trim()) return r.model.trim();
		if (typeof r?.content === "string" && r.content.includes("Model Selection")) {
			const m = re.exec(r.content);
			if (m?.[1]?.trim()) return m[1].trim();
		}
	}
	const hm = headText ? re.exec(headText) : null;
	return hm?.[1]?.trim() || (typeof fallbackModel === "string" ? fallbackModel.trim() : "");
}

export function modelContextLimit(model, tokens = 0) {
	if (typeof model !== "string" || !model.trim()) return null;
	const m = model.toLowerCase();
	if (/gemini|orchestrator|\b(argon|carbon|hydrogen|neon)\b/.test(m)) return 1_000_000;
	if (/claude|\b(opus|sonnet|haiku)\b/.test(m)) return tokens > 200_000 ? 1_000_000 : 200_000;
	if (/\b(gpt-5|o1|o3|o4)\b/.test(m)) return 200_000;
	if (/gpt-4o|glm|ernie|deepseek/.test(m)) return 128_000;
	return null;
}

export function computeContext(rows, opts = {}) {
	const model = detectModel(rows, opts);
	if (!rows.length)
		return {
			tokens: 0,
			inputTokens: 0,
			cacheReadTokens: 0,
			outputTokens: 0,
			maxTokens: modelContextLimit(model, 0),
			pct: null,
			model,
			source: "none",
		};
	let lastCheckpoint = -1;
	for (let i = 0; i < rows.length; i++) if (rows[i]?.type === "CHECKPOINT") lastCheckpoint = i;
	const post = lastCheckpoint >= 0 ? rows.slice(lastCheckpoint + 1) : rows;
	let sawPlanner = false;
	for (let i = post.length - 1; i >= 0; i--) {
		const r = post[i];
		if (
			r?.type !== "PLANNER_RESPONSE" ||
			r.subagent_id ||
			r.parent_conversation_id ||
			(r.source && r.source !== "MODEL")
		)
			continue;
		const inputTokens =
			safeInt(r.input_tokens) +
			safeInt(r.cache_write_tokens ?? r.cache_creation_tokens ?? r.cache_creation_input_tokens);
		const cacheReadTokens = safeInt(r.cache_read_tokens ?? r.cache_read_input_tokens);
		const outputTokens = safeInt(r.output_tokens);
		const tokens = inputTokens + cacheReadTokens + outputTokens;
		if (tokens > 0) {
			const maxTokens = modelContextLimit(model, tokens);
			return {
				tokens,
				inputTokens,
				cacheReadTokens,
				outputTokens,
				maxTokens,
				pct: maxTokens ? Math.min(100, Math.round((tokens / maxTokens) * 100)) : null,
				model,
				source: "reported",
			};
		}
		sawPlanner = true;
	}
	if (lastCheckpoint < 0 && !sawPlanner)
		return {
			tokens: 0,
			inputTokens: 0,
			cacheReadTokens: 0,
			outputTokens: 0,
			maxTokens: modelContextLimit(model, 0),
			pct: null,
			model,
			source: "none",
		};
	const postChars = post.reduce(
		(sum, r) =>
			sum +
			(typeof r?.content === "string" ? r.content.length : 0) +
			(typeof r?.thinking === "string" ? r.thinking.length : 0),
		0,
	);
	const est = Math.ceil(postChars / 4);
	const maxTokens = modelContextLimit(model, est);
	return {
		tokens: est,
		inputTokens: 0,
		cacheReadTokens: 0,
		outputTokens: 0,
		maxTokens,
		pct: maxTokens && est > 0 ? Math.min(100, Math.round((est / maxTokens) * 100)) : null,
		model,
		source: est > 0 ? "estimated" : "none",
	};
}

export function summarizeSubagent(rows, subagentState = "", now = Date.now()) {
	if (subagentState === "SUBAGENT_STATE_KILLED") return "killed";
	if (!rows.length) return "pending";
	const lastWork = [...rows].reverse().find((r) => r.type !== "CHECKPOINT" && r.type !== "SYSTEM_MESSAGE") ?? null;
	const age = (lastWork ?? rows[rows.length - 1])?.created_at
		? now - Date.parse((lastWork ?? rows[rows.length - 1]).created_at)
		: 0;
	if (!lastWork) return age > IDLE_MS ? "failed" : "pending";
	if (lastWork.type === "ERROR_MESSAGE" || lastWork.status === "ERROR") return "failed";
	if (lastWork.type === "PLANNER_RESPONSE" && toolCalls(lastWork).length === 0 && lastWork.status === "DONE")
		return "completed";
	const lastPlanner = [...rows].reverse().find((r) => r.type === "PLANNER_RESPONSE") ?? null;
	if (lastPlanner && toolCalls(lastPlanner).some((c) => c?.name === "swarm_wait") && lastWork.status === "DONE")
		return "waiting";
	return age > IDLE_MS ? "failed" : "running";
}

function mapNativeStepStatus(raw) {
	const s = String(raw ?? "")
		.trim()
		.toLowerCase();
	if (s === "done" || s === "completed") return "completed";
	if (s === "in_progress" || s === "skipped" || s === "failed") return s;
	return "pending";
}

export function extractNativeSteps(rows) {
	if (!Array.isArray(rows) || !rows.length) return [];
	for (let i = rows.length - 1; i >= 0; i--) {
		const calls = toolCalls(rows[i]);
		for (let j = calls.length - 1; j >= 0; j--) {
			if (calls[j]?.name !== "update_steps") continue;
			const raw = unquote(calls[j]?.args?.steps);
			if (!Array.isArray(raw)) continue;
			const out = [];
			for (const item of raw) {
				if (out.length >= 20) break;
				if (!item || typeof item !== "object") continue;
				const text = clampShort(item.title ?? item.text, 100);
				if (text) out.push({ text, status: mapNativeStepStatus(item.status), agents: [] });
			}
			if (out.length) return out;
		}
	}
	return [];
}

export function resolveTurnSteps(turnRows, intent = null) {
	const nativeSteps = extractNativeSteps(turnRows);
	if (nativeSteps.length) return nativeSteps;
	return Array.isArray(intent?.steps) ? intent.steps : [];
}

export function summarize(rows, now = Date.now()) {
	let lastUser = -1;
	let prevUser = -1;
	for (let i = 0; i < rows.length; i++) {
		if (rows[i]?.type === "USER_INPUT" && rows[i]?.source === "USER_EXPLICIT") {
			prevUser = lastUser;
			lastUser = i;
		}
	}
	const prevTurnRows = lastUser > 0 ? rows.slice(prevUser + 1, lastUser) : [];
	const turn = rows.slice(lastUser + 1);
	const used = {};
	const files = [];
	let turnSteps = 0;
	let turnTools = 0;
	for (const r of turn) {
		if (r?.type === "PLANNER_RESPONSE") turnSteps += 1;
		for (const c of toolCalls(r)) {
			const cat = categoryOf(String(c?.name ?? ""), c?.args);
			if (!cat) continue;
			turnTools += 1;
			used[cat] = (used[cat] || 0) + 1;
			if (cat === "files") {
				const p = pathArg(c);
				if (p && !files.includes(p)) files.push(p);
			}
		}
	}
	let prevTurnDone = false;
	if (lastUser > 0) {
		const prevWork = [...prevTurnRows].reverse().find((r) => r.type !== "CHECKPOINT" && r.type !== "SYSTEM_MESSAGE");
		if (prevWork?.type === "PLANNER_RESPONSE" && toolCalls(prevWork).length === 0 && prevWork.status === "DONE")
			prevTurnDone = true;
	}
	const user = lastUser >= 0 ? rows[lastUser] : null;
	const prevUserStep = prevUser >= 0 ? Number(rows[prevUser].step_index) : -1;
	const lastWork = [...turn].reverse().find((r) => r.type !== "CHECKPOINT" && r.type !== "SYSTEM_MESSAGE") ?? null;
	const lastAt = (lastWork ?? user)?.created_at ?? rows[rows.length - 1]?.created_at ?? null;
	const age = lastAt ? now - Date.parse(lastAt) : 0;
	let status = "idle";
	if (!rows.length) status = "idle";
	else if (!lastWork) status = "planning";
	else if (lastWork.type === "PLANNER_RESPONSE" && toolCalls(lastWork).length === 0 && lastWork.status === "DONE")
		status = "done";
	else if ((lastWork.status === "ERROR" || lastWork.type === "ERROR_MESSAGE") && age > 60_000) status = "stopped";
	else if (age > IDLE_MS) status = "stopped";
	else status = turn.some((r) => r.type === "PLANNER_RESPONSE") ? "working" : "planning";
	return {
		status,
		ask: user ? stripUserText(user.content) : "",
		userStep: user ? Number(user.step_index) : -1,
		prevUserStep,
		turnStartedAt: user?.created_at ?? null,
		lastStepAt: lastAt,
		used,
		files: files.slice(-8),
		steps: turn.length,
		turnSteps,
		turnTools,
		prevTurnDone,
		prevTurnRows,
		turnRows: turn,
	};
}
