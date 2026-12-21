import { closeSync, existsSync, openSync, readSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { parentPort } from "node:worker_threads";
import {
	finalizeTurnSteps as builtinFinalizeTurnSteps,
	readOutcomeState as builtinReadOutcomeState,
	readTopicsState as builtinReadTopicsState,
	resolveTurnOutcome as builtinResolveTurnOutcome,
	readDiagnostics as readBuiltinDiagnostics,
} from "./agy-brain/overview.mjs";
import { parseAcpAnchor, resolveTurn1CidFallback } from "./cid.ts";

const HEADER_READ_BYTES = 4096;
const TAIL_READ_BYTES = 262_144;
const MAX_CACHE_ENTRIES = 500;

let libsPromise = null;
let loadedLibDir = "";

function isValidMarginLibDir(dir) {
	if (!dir || typeof dir !== "string") return false;
	return (
		existsSync(join(dir, "overview.mjs")) &&
		existsSync(join(dir, "paths.mjs")) &&
		existsSync(join(dir, "transcript.mjs")) &&
		existsSync(join(dir, "intent.mjs"))
	);
}

async function loadLibs() {
	const overrideDir = process.env.PI_AGY_MARGIN_LIB?.trim() || "";
	const useOverride = isValidMarginLibDir(overrideDir);
	const targetKey = useOverride ? overrideDir : "__builtin__";
	if (libsPromise && loadedLibDir === targetKey) {
		return libsPromise;
	}
	loadedLibDir = targetKey;
	const baseUrl = useOverride ? pathToFileURL(`${overrideDir}/`).href : new URL("./agy-brain/", import.meta.url).href;
	libsPromise = Promise.all([
		import(`${baseUrl}paths.mjs`),
		import(`${baseUrl}intent.mjs`),
		import(`${baseUrl}transcript.mjs`),
		import(`${baseUrl}overview.mjs`),
	])
		.then(([pathsMod, intentMod, transcriptMod, overviewMod]) => ({
			pathsMod,
			intentMod,
			transcriptMod,
			overviewMod,
		}))
		.catch(async (err) => {
			if (useOverride) {
				loadedLibDir = "__builtin__";
				const fallbackBase = new URL("./agy-brain/", import.meta.url).href;
				return Promise.all([
					import(`${fallbackBase}paths.mjs`),
					import(`${fallbackBase}intent.mjs`),
					import(`${fallbackBase}transcript.mjs`),
					import(`${fallbackBase}overview.mjs`),
				]).then(([pathsMod, intentMod, transcriptMod, overviewMod]) => ({
					pathsMod,
					intentMod,
					transcriptMod,
					overviewMod,
				}));
			}
			throw err;
		});
	return libsPromise;
}

function statKey(filePath) {
	try {
		const st = statSync(filePath);
		return `${st.mtimeMs}:${st.size}`;
	} catch {
		return "0:0";
	}
}

function setBounded(map, key, value) {
	if (map.has(key)) map.delete(key);
	else if (map.size >= MAX_CACHE_ENTRIES) {
		const oldest = map.keys().next().value;
		if (oldest !== undefined) map.delete(oldest);
	}
	map.set(key, value);
}

function readHeadSlice(filePath, size) {
	const len = Math.min(size, HEADER_READ_BYTES);
	if (len <= 0) return "";
	const fd = openSync(filePath, "r");
	try {
		const buf = Buffer.allocUnsafe(len);
		const n = readSync(fd, buf, 0, len, 0);
		return buf.toString("utf8", 0, n);
	} finally {
		closeSync(fd);
	}
}

function readTailSlice(filePath, size) {
	const start = Math.max(0, size - TAIL_READ_BYTES);
	const len = size - start;
	if (len <= 0) return "";
	const fd = openSync(filePath, "r");
	try {
		const buf = Buffer.allocUnsafe(len);
		const n = readSync(fd, buf, 0, len, start);
		const text = buf.toString("utf8", 0, n);
		if (start === 0) return text;
		const nl = text.indexOf("\n");
		return nl >= 0 ? text.slice(nl + 1) : text;
	} finally {
		closeSync(fd);
	}
}

const piTailMetaCache = new Map();
const brainRowsCache = new Map();
const progressResultCache = new Map();
const busyStartBySession = new Map();

function extractSessionTailMeta(sessionFile) {
	if (!sessionFile || !existsSync(sessionFile)) {
		return { cid: null, lastStopReason: null, storedCwd: null };
	}
	const key = statKey(sessionFile);
	const cached = piTailMetaCache.get(sessionFile);
	if (cached && cached.key === key) return cached.meta;

	let cid = null;
	let lastStopReason = null;
	let storedCwd = null;
	let sawNewerUserMessage = false;

	try {
		const st = statSync(sessionFile);
		const head = readHeadSlice(sessionFile, st.size);
		const firstLine = head.split("\n")[0]?.trim();
		if (firstLine) {
			try {
				const header = JSON.parse(firstLine);
				if (header?.type === "session" && typeof header.cwd === "string" && header.cwd.trim()) {
					storedCwd = header.cwd.trim();
				}
			} catch {}
		}

		const tail = st.size <= HEADER_READ_BYTES ? head : readTailSlice(sessionFile, st.size);
		const lines = tail.split("\n");
		for (let i = lines.length - 1; i >= 0; i--) {
			const raw = lines[i]?.trim();
			if (!raw) continue;
			let entry;
			try {
				entry = JSON.parse(raw);
			} catch {
				continue;
			}
			if (entry?.type !== "message") continue;
			const msg = entry.message;
			if (msg?.role === "user" && lastStopReason === null) {
				sawNewerUserMessage = true;
				continue;
			}
			if (msg?.role !== "assistant") continue;
			if (!sawNewerUserMessage && lastStopReason === null && typeof msg.stopReason === "string") {
				lastStopReason = msg.stopReason;
			}
			if (cid === null && (!msg.provider || msg.provider === "antigravity")) {
				cid = parseAcpAnchor(msg.responseId);
			}
			if (cid !== null && (lastStopReason !== null || sawNewerUserMessage)) break;
		}
	} catch {}

	const meta = { cid, lastStopReason, storedCwd };
	setBounded(piTailMetaCache, sessionFile, { key, meta });
	return meta;
}

function normalizeStepStatus(raw) {
	const s = String(raw ?? "")
		.trim()
		.toLowerCase();
	if (s === "completed" || s === "done") return "completed";
	if (s === "in_progress" || s === "failed" || s === "skipped") return s;
	return "pending";
}

function formatPill(doneCount, totalCount, stepsFromPrevTurn = false) {
	if (totalCount <= 0 || stepsFromPrevTurn) return "";
	return `${doneCount}/${totalCount}`;
}

function resolveSessionStatus({ isLive, isBusy, lastStopReason, transcriptStatus, hasCid }) {
	if (isLive && isBusy) {
		return transcriptStatus === "planning" || !hasCid ? "planning" : "working";
	}
	if (lastStopReason === "aborted") return "aborted";
	if (isLive) return transcriptStatus === "done" ? "done" : "idle";
	if (transcriptStatus === "done") return "done";
	if (transcriptStatus === "working" || transcriptStatus === "planning" || transcriptStatus === "stopped") {
		return "stopped";
	}
	return "idle";
}

const EDIT_TOOL_RE = /^(write_file|edit_file|replace_file_content|multi_replace_file_content|write_to_file)$/;

function countEditedFiles(rows, transcriptMod) {
	if (!Array.isArray(rows) || rows.length === 0) return 0;
	const files = new Set();
	for (const r of rows) {
		if (r?.type !== "PLANNER_RESPONSE") continue;
		const calls = typeof transcriptMod.toolCalls === "function" ? transcriptMod.toolCalls(r) : [];
		for (const c of calls) {
			if (!EDIT_TOOL_RE.test(String(c?.name ?? ""))) continue;
			const raw = c?.args?.Path ?? c?.args?.AbsolutePath ?? c?.args?.TargetFile ?? c?.args?.path;
			const p = typeof transcriptMod.unquote === "function" ? transcriptMod.unquote(raw) : raw;
			if (typeof p === "string" && p.trim()) files.add(p.trim());
		}
	}
	return files.size;
}

function readTranscriptRowsCached(transcriptMod, tp) {
	if (typeof transcriptMod.readRowsIncremental === "function") {
		const prev = brainRowsCache.get(tp) ?? null;
		const res = transcriptMod.readRowsIncremental(tp, prev);
		setBounded(brainRowsCache, tp, res.state);
		return res.rows;
	}
	return transcriptMod.readRows(tp);
}

let lastFingerprint = "";
let lastDiagKey = "";
let lastCid = "";

async function handlePollOverview(msg) {
	const {
		reqId,
		cid,
		etag = "",
		triggerTopics = false,
		cwd = "",
		force = false,
		appDataDirs: customDirs,
		home: msgHome,
	} = msg;

	if (!cid) {
		parentPort?.postMessage({ type: "empty", reqId, cid: null });
		return;
	}

	const { pathsMod, overviewMod } = await loadLibs();
	const home = msgHome || homedir();
	const dirs = Array.isArray(customDirs) && customDirs.length ? customDirs : pathsMod.appDataDirs({ home });
	const brain = pathsMod.brainDirOf(cid, dirs);
	if (!brain) {
		parentPort?.postMessage({ type: "empty", reqId, cid });
		return;
	}

	const diagStateFile = join(home, ".agents", "diagnostics", "state.json");
	const diagPendFile = join(home, ".agents", "diagnostics", "pending", `${cid}.json`);
	const diagKey = `${statKey(diagStateFile)}|${statKey(diagPendFile)}`;

	const fingerprint = [
		statKey(pathsMod.transcriptPath(brain)),
		statKey(pathsMod.intentPath(brain)),
		statKey(pathsMod.topicsPath(brain)),
		statKey(pathsMod.outcomePath(brain)),
		diagKey,
	].join("|");

	if (!force && cid === lastCid && fingerprint === lastFingerprint && etag) {
		parentPort?.postMessage({ type: "unchanged", reqId, cid, etag });
		return;
	}

	const diagChanged = diagKey !== lastDiagKey || cid !== lastCid;
	const workspaceUris = cwd ? [pathToFileURL(cwd).href] : [];
	const result = overviewMod.resolveOverview(
		{
			conversationId: cid,
			etag: force || diagChanged ? "" : etag,
			triggerTopics: Boolean(triggerTopics),
			workspaceUris,
		},
		dirs,
	);

	lastCid = cid;
	lastFingerprint = fingerprint;
	lastDiagKey = diagKey;

	if (result?.unchanged && !diagChanged) {
		parentPort?.postMessage({
			type: "unchanged",
			reqId,
			cid: result.conversationId || cid,
			etag: result.etag || etag,
		});
		return;
	}

	const resolvedCid = result?.conversationId || cid;
	const diagFn =
		typeof overviewMod.readDiagnostics === "function" ? overviewMod.readDiagnostics : readBuiltinDiagnostics;
	const diag = diagFn(resolvedCid, home);

	parentPort?.postMessage({
		type: "overview",
		reqId,
		cid: resolvedCid,
		overview: result?.overview ?? null,
		etag: result?.etag || "",
		diagEnabled: Boolean(diag.enabled),
		diagErrors: Number(diag.count || 0),
		diagItems: Array.isArray(diag.items) ? diag.items : [],
	});
}

function handleResolveTurn1Cid(msg) {
	const { reqId, cwd = "", turnStartMs = 0, appDataDirs: customDirs, home } = msg;
	const cid = resolveTurn1CidFallback(cwd, turnStartMs, {
		home,
		appDataDirs: Array.isArray(customDirs) && customDirs.length ? customDirs : undefined,
	});
	parentPort?.postMessage({ type: "turn1Cid", reqId, cid });
}

async function handlePollSessionsProgress(msg) {
	const { reqId, items = [], appDataDirs: customDirs, home: msgHome, nowMs = Date.now() } = msg;
	const { pathsMod, intentMod, transcriptMod, overviewMod } = await loadLibs();
	const home = msgHome || homedir();
	const dirs = Array.isArray(customDirs) && customDirs.length ? customDirs : pathsMod.appDataDirs({ home });

	const diagStateKey = statKey(join(home, ".agents", "diagnostics", "state.json"));
	const diagFn =
		typeof overviewMod.readDiagnostics === "function" ? overviewMod.readDiagnostics : readBuiltinDiagnostics;

	const results = {};
	for (const item of Array.isArray(items) ? items : []) {
		if (!item || typeof item.sessionFile !== "string" || !item.sessionFile) continue;
		const sessionFile = item.sessionFile;
		const isLive = Boolean(item.isLive);
		const isBusy = Boolean(item.isBusy);

		if (isLive && isBusy) {
			if (!busyStartBySession.has(sessionFile)) {
				busyStartBySession.set(sessionFile, item.modifiedMs ?? nowMs);
			}
		} else {
			busyStartBySession.delete(sessionFile);
		}

		const tail = extractSessionTailMeta(sessionFile);
		const cid =
			tail.cid ??
			(isLive && isBusy
				? resolveTurn1CidFallback(item.cwd || "", busyStartBySession.get(sessionFile) ?? item.modifiedMs ?? nowMs, {
						home,
						appDataDirs: dirs,
					})
				: null);

		const brainDir = cid ? pathsMod.brainDirOf(cid, dirs) : null;
		const outcomeFile = brainDir && typeof pathsMod.outcomePath === "function" ? pathsMod.outcomePath(brainDir) : "";
		const topicsFile = brainDir && typeof pathsMod.topicsPath === "function" ? pathsMod.topicsPath(brainDir) : "";
		const diagPendFile = cid ? join(home, ".agents", "diagnostics", "pending", `${cid}.json`) : "";
		const fingerprint = brainDir
			? [
					cid,
					statKey(pathsMod.transcriptPath(brainDir)),
					statKey(pathsMod.intentPath(brainDir)),
					outcomeFile ? statKey(outcomeFile) : "",
					topicsFile ? statKey(topicsFile) : "",
					diagPendFile ? `${diagStateKey}:${statKey(diagPendFile)}` : "",
					isLive ? "1" : "0",
					isBusy ? "1" : "0",
					tail.lastStopReason ?? "",
					item.label ?? "",
				].join("|")
			: [
					"no-brain",
					cid ?? "",
					isLive ? "1" : "0",
					isBusy ? "1" : "0",
					tail.lastStopReason ?? "",
					item.label ?? "",
				].join("|");

		const cached = progressResultCache.get(sessionFile);
		if (cached && cached.fingerprint === fingerprint) {
			results[sessionFile] = cached.value;
			continue;
		}

		let value;
		if (!brainDir) {
			const status = resolveSessionStatus({
				isLive,
				isBusy,
				lastStopReason: tail.lastStopReason,
				transcriptStatus: null,
				hasCid: Boolean(cid),
			});
			value = {
				cid,
				status,
				goal: String(item.label ?? "").trim(),
				steps: [],
				stepsFromPrevTurn: false,
				doneCount: 0,
				totalCount: 0,
				activeStepText: "",
				pill: "",
				outcomeKind: "",
				outcomeLabel: "",
				outcomeSummary: "",
				topicsSummary: "",
				editedCount: 0,
				diagErrors: 0,
			};
		} else {
			const intentData = intentMod.readIntent(pathsMod.intentPath(brainDir));
			const rows = readTranscriptRowsCached(transcriptMod, pathsMod.transcriptPath(brainDir));
			const summary = transcriptMod.summarize(rows, nowMs);
			const freshIntent = intentData && intentData.userStep === summary?.userStep ? intentData : null;

			let rawSteps = transcriptMod.resolveTurnSteps(summary.turnRows, freshIntent);
			let stepsFromPrevTurn = false;
			if ((!Array.isArray(rawSteps) || rawSteps.length === 0) && !isBusy) {
				const prevSteps = transcriptMod.extractNativeSteps(summary.prevTurnRows);
				if (Array.isArray(prevSteps) && prevSteps.length > 0) {
					rawSteps = prevSteps;
					stepsFromPrevTurn = true;
				}
			}

			const normalizedSteps = Array.isArray(rawSteps)
				? rawSteps.map((s, idx) => ({
						index: idx + 1,
						text: String(s?.text ?? "").trim(),
						status: normalizeStepStatus(s?.status),
					}))
				: [];
			const readOutcomeFn =
				typeof overviewMod.readOutcomeState === "function" ? overviewMod.readOutcomeState : builtinReadOutcomeState;
			const resolveOutcomeFn =
				typeof overviewMod.resolveTurnOutcome === "function"
					? overviewMod.resolveTurnOutcome
					: builtinResolveTurnOutcome;
			const finalizeStepsFn =
				typeof overviewMod.finalizeTurnSteps === "function"
					? overviewMod.finalizeTurnSteps
					: builtinFinalizeTurnSteps;
			const storedOutcome = outcomeFile ? readOutcomeFn(outcomeFile) : null;
			const latestTurnDone = !isBusy && tail.lastStopReason !== "aborted" && summary?.status === "done";
			const latestTurnOutcome = latestTurnDone
				? resolveOutcomeFn(summary.turnRows, {
						userStep: summary?.userStep ?? -1,
						storedOutcome,
						take: freshIntent?.take ? intentMod.enrichTake(freshIntent.take) : null,
					})
				: null;
			const currentTurnDone = !stepsFromPrevTurn && latestTurnDone;
			const prevTurnDone = stepsFromPrevTurn && !isBusy && Boolean(summary?.prevTurnDone);
			let steps = normalizedSteps;
			if (normalizedSteps.length > 0 && currentTurnDone) {
				steps = finalizeStepsFn(normalizedSteps, { turnDone: true, outcome: latestTurnOutcome });
			} else if (normalizedSteps.length > 0 && prevTurnDone) {
				const prevUserStep = typeof summary?.prevUserStep === "number" ? summary.prevUserStep : -1;
				const prevOutcome = resolveOutcomeFn(summary.prevTurnRows, {
					userStep: prevUserStep,
					storedOutcome,
					take:
						intentData && intentData.userStep === prevUserStep && intentData.take
							? intentMod.enrichTake(intentData.take)
							: null,
				});
				steps = finalizeStepsFn(normalizedSteps, { turnDone: true, outcome: prevOutcome });
			}
			const stats = overviewMod.computeStepProgress(steps);
			const status = resolveSessionStatus({
				isLive,
				isBusy,
				lastStopReason: tail.lastStopReason,
				transcriptStatus: summary?.status ?? null,
				hasCid: Boolean(cid),
			});
			const goal = String(freshIntent?.wants || summary?.ask || item.label || "").trim();
			const readTopicsFn =
				typeof overviewMod.readTopicsState === "function" ? overviewMod.readTopicsState : builtinReadTopicsState;
			const topicsState = topicsFile ? readTopicsFn(topicsFile) : null;
			const topicsSummary = String(topicsState?.summary ?? "").trim();
			const editedCount =
				latestTurnOutcome && typeof latestTurnOutcome.editedCount === "number"
					? latestTurnOutcome.editedCount
					: countEditedFiles(summary?.turnRows, transcriptMod);
			const diagRes = cid ? diagFn(cid, home) : null;
			const diagErrors = diagRes?.enabled ? Number(diagRes.count || 0) : 0;

			value = {
				cid,
				status,
				goal,
				steps,
				stepsFromPrevTurn,
				doneCount: stats.done,
				totalCount: stats.total,
				activeStepText: stats.activeText,
				pill: formatPill(stats.done, stats.total, stepsFromPrevTurn),
				outcomeKind: latestTurnOutcome?.kind ?? "",
				outcomeLabel: latestTurnOutcome?.label ?? "",
				outcomeSummary: latestTurnOutcome?.summary ?? "",
				topicsSummary,
				editedCount,
				diagErrors,
			};
		}

		setBounded(progressResultCache, sessionFile, { fingerprint, value });
		results[sessionFile] = value;
	}

	parentPort?.postMessage({ type: "sessionsProgress", reqId, results });
}

parentPort?.on("message", async (msg) => {
	if (!msg || typeof msg !== "object") return;
	const reqId = msg.reqId;
	try {
		if (msg.type === "pollOverview" || msg.type === "poll") {
			await handlePollOverview(msg);
		} else if (msg.type === "resolveTurn1Cid") {
			handleResolveTurn1Cid(msg);
		} else if (msg.type === "pollSessionsProgress") {
			await handlePollSessionsProgress(msg);
		} else {
			parentPort?.postMessage({
				type: "error",
				reqId,
				message: `Unknown brain-worker message type: ${String(msg.type)}`,
			});
		}
	} catch (err) {
		parentPort?.postMessage({
			type: "error",
			reqId,
			cid: msg.cid ?? null,
			message: err instanceof Error ? err.message : String(err),
		});
	}
});
