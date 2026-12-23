import { createHash } from "node:crypto";
import { closeSync, existsSync, openSync, readFileSync, readSync, realpathSync, statSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import type { AssistantMessage, Usage } from "@earendil-works/pi-ai";
import { SessionManager } from "@earendil-works/pi-coding-agent";
import { writeFileAtomicSecure } from "../_shared/config.ts";
import { stripTerminalAnsi } from "../_shared/details-parser.ts";
import type {
	GeminiWebChatBridge,
	GeminiWebChatListOptions,
	GeminiWebChatListResult,
	GeminiWebChatSummary,
	GeminiWebDeleteMeta,
	GeminiWebMaterializeOptions,
	GeminiWebMaterializeResult,
} from "../_shared/gemini-web-bridge.ts";
import { DEFAULT_SERVER_URL, normalizeBaseUrl } from "./config.ts";
import { PROVIDER } from "./models.ts";
import { formatAnchor, parseAnchor } from "./session.ts";

export const WEB_CHAT_BINDING_CUSTOM_TYPE = "gemini-web:web-binding";
export const BINDINGS_FILENAME = "gemini-web-chats.json";

const CHAT_REQUEST_TIMEOUT_MS = 15_000;
const DELETE_SESSION_TIMEOUT_MS = 1_500;
const DELETE_TAIL_BYTES = 262_144;
const HISTORY_FETCH_LIMIT = 500;
const DEFAULT_TASKS_BASE_MODEL = "gemini-2.5-pro";

export interface WebChatBindingRecord {
	cid: string;
	account: number;
	sessionId: string;
	sessionFile: string;
	cwd: string;
	title: string;
	model: string;
	lastRemoteOrdinal: number;
	lastRid: string;
	lastRcid: string;
	lastUserText: string;
	lastAssistantText: string;
	updatedAt: number;
}

export interface WebChatBindingStore {
	version: 1;
	bindings: Record<string, WebChatBindingRecord>;
}

export interface WebChatBindingEntry {
	cid: string;
	account: number;
	sessionId: string;
	inProgressOnOpen: boolean;
}

interface ParsedRemoteTurn {
	hasUser: boolean;
	user: string;
	hasAssistant: boolean;
	assistant: string;
	thought: string;
	rid: string;
	rcid: string;
	timestamp: number;
}

interface LocalBranchExchange {
	user: string;
	hasAssistant: boolean;
	assistant: string;
}

interface ParsedRemoteChatDetail {
	cid: string;
	account: number;
	title: string;
	model: string;
	isPinned: boolean;
	inProgress: boolean;
	webUrl: string;
	turns: ParsedRemoteTurn[];
	remoteOrdinal: number;
}

export interface GeminiWebChatBridgeDeps {
	getAgentDir: () => string;
	getBaseUrl: () => string;
	getApiKey: () => Promise<string | undefined>;
	getFingerprint: () => string;
	sessionDirOverride?: string;
	fetchImpl?: typeof fetch;
}

function sanitizeRemoteLine(raw: string): string {
	return stripTerminalAnsi(raw)
		.replace(/[\r\n\t]+/g, " ")
		.replace(/\p{Cc}/gu, "");
}

export function canonicalizeSessionPath(rawPath: string): string {
	const trimmed = rawPath.trim();
	if (!trimmed) return "";
	const abs = resolve(trimmed);
	try {
		return realpathSync(abs);
	} catch {
		try {
			return join(realpathSync(dirname(abs)), basename(abs));
		} catch {
			return abs;
		}
	}
}

function asObject(value: unknown): Record<string, unknown> | null {
	if (!value || typeof value !== "object" || Array.isArray(value)) return null;
	return value as Record<string, unknown>;
}

function asString(value: unknown): string {
	return typeof value === "string" ? value : "";
}

function asTrimmedString(value: unknown): string {
	return typeof value === "string" ? value.trim() : "";
}

function asFiniteNumber(value: unknown, fallback = 0): number {
	return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

function asNonNegativeInt(value: unknown, fallback = 0): number {
	return typeof value === "number" && Number.isFinite(value) ? Math.max(0, Math.floor(value)) : fallback;
}

function normalizeTimestampMs(raw: unknown): number {
	const num = asFiniteNumber(raw, 0);
	if (num <= 0) return Date.now();
	return num < 10_000_000_000 ? Math.floor(num * 1000) : Math.floor(num);
}

function zeroUsage(): Usage {
	return {
		input: 0,
		output: 0,
		cacheRead: 0,
		cacheWrite: 0,
		totalTokens: 0,
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
	};
}

function bindingKey(account: number, cid: string): string {
	return `${account}:${cid}`;
}

export function deriveWebChatSessionId(account: number, cid: string): string {
	return `pi-gw-${createHash("sha256").update(`${account}:${cid}`).digest("hex").slice(0, 24)}`;
}

function getBindingsPath(agentDir: string): string {
	return join(agentDir, BINDINGS_FILENAME);
}

function parseBindingRecord(raw: unknown): WebChatBindingRecord | null {
	const obj = asObject(raw);
	if (!obj) return null;
	const cid = asTrimmedString(obj.cid);
	const sessionId = asTrimmedString(obj.sessionId);
	const sessionFile = asTrimmedString(obj.sessionFile);
	if (!cid || !sessionId || !sessionFile) return null;
	const lastRemoteOrdinal = asNonNegativeInt(obj.lastRemoteOrdinal, 0);
	return {
		cid,
		account: asNonNegativeInt(obj.account, 0),
		sessionId,
		sessionFile: canonicalizeSessionPath(sessionFile),
		cwd: asString(obj.cwd),
		title: sanitizeRemoteLine(asString(obj.title)),
		model: sanitizeRemoteLine(asString(obj.model)),
		lastRemoteOrdinal,
		lastRid: asTrimmedString(obj.lastRid),
		lastRcid: asTrimmedString(obj.lastRcid),
		lastUserText: asString(obj.lastUserText),
		lastAssistantText: asString(obj.lastAssistantText),
		updatedAt: asFiniteNumber(obj.updatedAt, 0),
	};
}

export function readWebChatBindings(agentDir: string): Record<string, WebChatBindingRecord> {
	try {
		const rawText = readFileSync(getBindingsPath(agentDir), "utf8");
		const parsed = asObject(JSON.parse(rawText));
		const rawBindings = asObject(parsed?.bindings);
		if (!rawBindings) return {};
		const out: Record<string, WebChatBindingRecord> = {};
		for (const [key, value] of Object.entries(rawBindings)) {
			const record = parseBindingRecord(value);
			if (record) out[key] = record;
		}
		return out;
	} catch {
		return {};
	}
}

export function writeWebChatBindings(agentDir: string, bindings: Record<string, WebChatBindingRecord>): void {
	const payload: WebChatBindingStore = { version: 1, bindings };
	writeFileAtomicSecure(getBindingsPath(agentDir), `${JSON.stringify(payload, null, 2)}\n`);
}

export function findBindingBySessionFile(agentDir: string, sessionFile: string): WebChatBindingRecord | null {
	const target = canonicalizeSessionPath(sessionFile);
	if (!target) return null;
	const bindings = readWebChatBindings(agentDir);
	for (const record of Object.values(bindings)) {
		if (canonicalizeSessionPath(record.sessionFile) === target) return record;
	}
	return null;
}

export function findBindingBySessionId(agentDir: string, sessionId: string): WebChatBindingRecord | null {
	const target = sessionId.trim();
	if (!target) return null;
	const bindings = readWebChatBindings(agentDir);
	for (const record of Object.values(bindings)) {
		if (record.sessionId === target) return record;
	}
	return null;
}

export function advanceBindingAfterPiTurn(
	agentDir: string,
	sessionId: string,
	patch?: { latestRid?: string; latestRcid?: string },
): WebChatBindingRecord | null {
	const target = sessionId.trim();
	if (!target) return null;
	const bindings = readWebChatBindings(agentDir);
	for (const [key, record] of Object.entries(bindings)) {
		if (record.sessionId !== target) continue;
		const providedRid = patch?.latestRid?.trim() ?? "";
		const providedRcid = patch?.latestRcid?.trim() ?? "";
		const hasFreshRid = Boolean(providedRid && providedRid !== record.lastRid);
		const nextRid = hasFreshRid ? providedRid : providedRid && providedRcid ? providedRid : "";
		const nextRcid = hasFreshRid ? providedRcid : providedRid && providedRcid ? providedRcid : "";
		const updated: WebChatBindingRecord = {
			...record,
			lastRemoteOrdinal: record.lastRemoteOrdinal + 1,
			lastRid: nextRid,
			lastRcid: nextRcid,
			updatedAt: Date.now(),
		};
		bindings[key] = updated;
		writeWebChatBindings(agentDir, bindings);
		return updated;
	}
	return null;
}

export function extractGeminiWebDeleteTargetsFromJsonl(rawTail: string): {
	sessionIds: string[];
	title: string;
} {
	const sessionIds = new Set<string>();
	let title = "";
	for (const line of rawTail.split("\n")) {
		const trimmed = line.trim();
		if (!trimmed.startsWith("{")) continue;
		let parsed: Record<string, unknown>;
		try {
			const val = JSON.parse(trimmed) as unknown;
			if (!val || typeof val !== "object" || Array.isArray(val)) continue;
			parsed = val as Record<string, unknown>;
		} catch {
			continue;
		}
		if (parsed.type === "session_info" && typeof parsed.name === "string") {
			const clean = sanitizeRemoteLine(parsed.name).trim();
			if (clean) title = clean;
			continue;
		}
		if (
			parsed.type === "custom" &&
			(parsed.customType === "gemini-web:run" || parsed.customType === WEB_CHAT_BINDING_CUSTOM_TYPE)
		) {
			const data = asObject(parsed.data);
			const sid = asTrimmedString(data?.sessionId);
			if (sid) sessionIds.add(sid);
			continue;
		}
		const msg = asObject(parsed.message);
		if (parsed.type === "message" && msg?.provider === PROVIDER && typeof msg.responseId === "string") {
			const sid = parseAnchor(msg.responseId)?.sessionId;
			if (sid) sessionIds.add(sid);
			continue;
		}
		if (parsed.customType === "gemini-web:recovered" || msg?.customType === "gemini-web:recovered") {
			const details = asObject(parsed.details ?? msg?.details);
			const fromAnchor = typeof details?.anchor === "string" ? parseAnchor(details.anchor)?.sessionId : undefined;
			const sid = fromAnchor || asTrimmedString(details?.sessionId);
			if (sid) sessionIds.add(sid);
		}
	}
	return { sessionIds: [...sessionIds], title };
}

export function extractGeminiWebDeleteTargetsFromFile(sessionFile: string): {
	sessionIds: string[];
	title: string;
} {
	if (!sessionFile || !existsSync(sessionFile)) {
		return { sessionIds: [], title: "" };
	}
	let fd = -1;
	try {
		const size = statSync(sessionFile).size;
		const start = Math.max(0, size - DELETE_TAIL_BYTES);
		const len = size - start;
		if (len <= 0) return { sessionIds: [], title: "" };
		fd = openSync(sessionFile, "r");
		const buf = Buffer.allocUnsafe(len);
		const bytesRead = readSync(fd, buf, 0, len, start);
		const raw = buf.toString("utf8", 0, bytesRead);
		const tail = start > 0 && raw.includes("\n") ? raw.slice(raw.indexOf("\n") + 1) : raw;
		return extractGeminiWebDeleteTargetsFromJsonl(tail);
	} catch {
		return { sessionIds: [], title: "" };
	} finally {
		if (fd >= 0) {
			try {
				closeSync(fd);
			} catch {}
		}
	}
}

export function removeBindingBySessionFile(agentDir: string, sessionFile: string): WebChatBindingRecord[] {
	const target = canonicalizeSessionPath(sessionFile);
	if (!target) return [];
	const bindings = readWebChatBindings(agentDir);
	const removed: WebChatBindingRecord[] = [];
	let changed = false;
	for (const [key, record] of Object.entries(bindings)) {
		if (canonicalizeSessionPath(record.sessionFile) === target) {
			removed.push(record);
			delete bindings[key];
			changed = true;
		}
	}
	if (changed) {
		writeWebChatBindings(agentDir, bindings);
	}
	return removed;
}

function buildHeaders(apiKey: string | undefined, hasJsonBody = false): Record<string, string> {
	const headers: Record<string, string> = { Accept: "application/json" };
	if (hasJsonBody) {
		headers["Content-Type"] = "application/json";
	}
	const trimmed = apiKey?.trim();
	if (trimmed && trimmed !== "unused") {
		headers.Authorization = `Bearer ${trimmed}`;
	}
	return headers;
}

function combineSignal(signal: AbortSignal | undefined, timeoutMs: number): AbortSignal {
	const timeoutSignal = AbortSignal.timeout(timeoutMs);
	return signal ? AbortSignal.any([signal, timeoutSignal]) : timeoutSignal;
}

function resolveTasksModelId(rawModel: string): string {
	const cleaned = sanitizeRemoteLine(rawModel)
		.trim()
		.replace(/:tasks$/i, "")
		.trim();
	return `${cleaned || DEFAULT_TASKS_BASE_MODEL}:tasks`;
}

function parseChatSummary(raw: unknown, fallbackAccount = 0): GeminiWebChatSummary | null {
	const obj = asObject(raw);
	if (!obj) return null;
	const cid = sanitizeRemoteLine(asTrimmedString(obj.cid)).trim();
	if (!cid) return null;
	return {
		cid,
		title: sanitizeRemoteLine(asString(obj.title)),
		account: asNonNegativeInt(obj.account, fallbackAccount),
		model: sanitizeRemoteLine(asString(obj.model)),
		timestamp: asFiniteNumber(obj.timestamp, 0),
		isPinned: Boolean(obj.is_pinned ?? obj.isPinned),
		inProgress: Boolean(obj.in_progress ?? obj.inProgress),
		source: sanitizeRemoteLine(asString(obj.source)) || "web",
		webUrl: asString(obj.web_url ?? obj.webUrl),
	};
}

function parseChatListResponse(
	raw: unknown,
	fallbackCached: boolean,
	requestedAccount?: number,
): Omit<GeminiWebChatListResult, "items"> & {
	items: GeminiWebChatSummary[];
} {
	const obj = asObject(raw);
	const fallbackAccount =
		typeof obj?.account === "number" && Number.isFinite(obj.account)
			? Math.max(0, Math.floor(obj.account))
			: Math.max(0, Math.floor(requestedAccount ?? 0));
	const rawChats = Array.isArray(obj?.chats) ? obj.chats : [];
	const items: GeminiWebChatSummary[] = [];
	for (const entry of rawChats) {
		const summary = parseChatSummary(entry, fallbackAccount);
		if (summary) items.push(summary);
	}
	const accounts: number[] = [];
	if (Array.isArray(obj?.accounts)) {
		for (const item of obj.accounts) {
			if (typeof item === "number" && Number.isFinite(item)) {
				accounts.push(Math.max(0, Math.floor(item)));
			}
		}
	} else if (typeof obj?.account === "number" && Number.isFinite(obj.account)) {
		accounts.push(Math.max(0, Math.floor(obj.account)));
	}
	const errorsByAccount: Record<string, string> = {};
	const rawErrors = asObject(obj?.errors_by_account ?? obj?.errorsByAccount);
	if (rawErrors) {
		for (const [k, v] of Object.entries(rawErrors)) {
			if (typeof v === "string" && v.trim()) {
				errorsByAccount[sanitizeRemoteLine(k)] = sanitizeRemoteLine(v.trim());
			}
		}
	}
	return {
		items,
		accounts,
		errorsByAccount,
		fromCache: typeof obj?.cached === "boolean" ? obj.cached : fallbackCached,
	};
}

function parseChatDetailTurns(
	rawTurns: readonly unknown[],
	inProgress: boolean,
): { turns: ParsedRemoteTurn[]; remoteOrdinal: number } {
	const firstObj = rawTurns.length > 0 ? asObject(rawTurns[0]) : null;
	const isRoleTagged = firstObj !== null && typeof firstObj.role === "string";

	if (!isRoleTagged) {
		const turns: ParsedRemoteTurn[] = [];
		for (let idx = 0; idx < rawTurns.length; idx++) {
			const obj = asObject(rawTurns[idx]);
			if (!obj) continue;
			const user = asString(obj.user);
			const assistant = asString(obj.assistant);
			const thought = asString(obj.thought ?? obj.thoughts);
			const rid = asTrimmedString(obj.rid);
			const rcid = asTrimmedString(obj.rcid);
			const isLast = idx === rawTurns.length - 1;
			const hasAssistant = !(inProgress && isLast);
			turns.push({
				hasUser: true,
				user,
				hasAssistant,
				assistant,
				thought,
				rid,
				rcid,
				timestamp: normalizeTimestampMs(obj.timestamp),
			});
		}
		return { turns, remoteOrdinal: turns.length };
	}

	const turns: ParsedRemoteTurn[] = [];
	let i = 0;
	while (i < rawTurns.length) {
		const obj = asObject(rawTurns[i]);
		if (!obj) {
			i += 1;
			continue;
		}
		const role = asTrimmedString(obj.role).toLowerCase();

		if (role === "user") {
			const userText = asString(obj.text);
			const ts = normalizeTimestampMs(obj.timestamp);
			const nextObj = i + 1 < rawTurns.length ? asObject(rawTurns[i + 1]) : null;
			const nextRole = nextObj ? asTrimmedString(nextObj.role).toLowerCase() : "";
			if (nextObj && nextRole === "assistant") {
				const assistantText = asString(nextObj.text);
				const thoughtText = asString(nextObj.thoughts ?? nextObj.thought);
				const isLastPair = i + 1 === rawTurns.length - 1;
				const hasAssistant = !(inProgress && isLastPair);
				turns.push({
					hasUser: true,
					user: userText,
					hasAssistant,
					assistant: assistantText,
					thought: thoughtText,
					rid: asTrimmedString(nextObj.rid),
					rcid: asTrimmedString(nextObj.rcid),
					timestamp: normalizeTimestampMs(nextObj.timestamp ?? obj.timestamp),
				});
				i += 2;
				continue;
			}
			turns.push({
				hasUser: true,
				user: userText,
				hasAssistant: false,
				assistant: "",
				thought: "",
				rid: "",
				rcid: "",
				timestamp: ts,
			});
			i += 1;
			continue;
		}

		if (role === "assistant") {
			if (inProgress && i === rawTurns.length - 1) {
				i += 1;
				continue;
			}
			turns.push({
				hasUser: false,
				user: "",
				hasAssistant: true,
				assistant: asString(obj.text),
				thought: asString(obj.thoughts ?? obj.thought),
				rid: asTrimmedString(obj.rid),
				rcid: asTrimmedString(obj.rcid),
				timestamp: normalizeTimestampMs(obj.timestamp),
			});
		}
		i += 1;
	}

	return { turns, remoteOrdinal: turns.length };
}

function parseChatDetailResponse(raw: unknown, fallbackAccount: number): ParsedRemoteChatDetail {
	const obj = asObject(raw);
	if (!obj) {
		throw new Error("Invalid Gemini Web chat detail response.");
	}
	const cid = sanitizeRemoteLine(asTrimmedString(obj.cid)).trim();
	if (!cid) {
		throw new Error("Gemini Web chat detail is missing cid.");
	}
	const inProgress = Boolean(obj.in_progress ?? obj.inProgress);
	const rawTurns = Array.isArray(obj.turns) ? obj.turns : [];
	const { turns, remoteOrdinal } = parseChatDetailTurns(rawTurns, inProgress);
	return {
		cid,
		account: asNonNegativeInt(obj.account, fallbackAccount),
		title: sanitizeRemoteLine(asString(obj.title)),
		model: sanitizeRemoteLine(asString(obj.model)),
		isPinned: Boolean(obj.is_pinned ?? obj.isPinned),
		inProgress,
		webUrl: asString(obj.web_url ?? obj.webUrl),
		turns,
		remoteOrdinal,
	};
}

function extractMessageText(content: unknown): string {
	if (typeof content === "string") return content.trim();
	if (!Array.isArray(content)) return "";
	const parts: string[] = [];
	for (const block of content) {
		const item = asObject(block);
		if (item?.type === "text" && typeof item.text === "string") {
			parts.push(item.text);
		}
	}
	return parts.join("\n").trim();
}

function extractLocalBranchExchanges(branch: readonly unknown[]): LocalBranchExchange[] {
	const out: LocalBranchExchange[] = [];
	for (const rawEntry of branch) {
		const entry = asObject(rawEntry);
		if (entry?.type !== "message") continue;
		const message = asObject(entry.message);
		if (!message) continue;
		const role = asString(message.role);
		if (role === "user") {
			out.push({
				user: extractMessageText(message.content),
				hasAssistant: false,
				assistant: "",
			});
		} else if (role === "assistant") {
			if (message.stopReason === "error" || message.stopReason === "aborted") continue;
			const text = extractMessageText(message.content);
			const last = out[out.length - 1];
			if (last && !last.hasAssistant) {
				last.hasAssistant = true;
				last.assistant = text;
			} else {
				out.push({
					user: "",
					hasAssistant: true,
					assistant: text,
				});
			}
		}
	}
	return out;
}

function extractLatestAnchorTurn(branch: readonly unknown[]): number {
	for (let i = branch.length - 1; i >= 0; i--) {
		const entry = asObject(branch[i]);
		if (entry?.type !== "message") continue;
		const message = asObject(entry.message);
		if (message?.role !== "assistant" || message.provider !== PROVIDER) continue;
		const responseId = typeof message.responseId === "string" ? message.responseId : undefined;
		const parsed = parseAnchor(responseId);
		if (parsed) return parsed.turn;
	}
	return 0;
}

function exchangeMatches(local: LocalBranchExchange, remote: ParsedRemoteTurn): boolean {
	const localUser = local.user === "(attachment)" ? "" : local.user.trim();
	const remoteUser = remote.user.trim();
	if (localUser !== remoteUser) return false;
	if (!local.hasAssistant) return true;
	return local.assistant.trim() === remote.assistant.trim();
}

function findSyncPlan(
	remoteTurns: readonly ParsedRemoteTurn[],
	binding: WebChatBindingRecord,
	localExchanges: readonly LocalBranchExchange[],
): { startIndex: number; skipFirstUser: boolean } {
	const lastLocal = localExchanges[localExchanges.length - 1];
	const hasPendingLocalUser = Boolean(lastLocal && !lastLocal.hasAssistant);

	if (binding.lastRid) {
		for (let i = remoteTurns.length - 1; i >= 0; i--) {
			const turn = remoteTurns[i];
			if (!turn) continue;
			if (turn.rid === binding.lastRid && (!binding.lastRcid || !turn.rcid || turn.rcid === binding.lastRcid)) {
				const nextTurn = remoteTurns[i + 1];
				const lastLocalUser = lastLocal ? (lastLocal.user === "(attachment)" ? "" : lastLocal.user.trim()) : "";
				if (hasPendingLocalUser && lastLocal && nextTurn && nextTurn.user.trim() === lastLocalUser) {
					return { startIndex: i + 1, skipFirstUser: true };
				}
				return { startIndex: i + 1, skipFirstUser: false };
			}
		}
	}

	const expectedCount = binding.lastRemoteOrdinal;
	if (hasPendingLocalUser && lastLocal && expectedCount > 0 && expectedCount <= remoteTurns.length) {
		const candidate = remoteTurns[expectedCount - 1];
		if (candidate && candidate.user.trim() === lastLocal.user.trim()) {
			if (candidate.hasAssistant && (candidate.assistant.trim() || candidate.thought.trim())) {
				return { startIndex: expectedCount - 1, skipFirstUser: true };
			}
			return { startIndex: expectedCount, skipFirstUser: false };
		}
	}

	if (expectedCount > 0 && expectedCount <= remoteTurns.length && localExchanges.length > 0 && lastLocal) {
		const atExpected = remoteTurns[expectedCount - 1];
		if (atExpected && exchangeMatches(lastLocal, atExpected)) {
			return { startIndex: expectedCount, skipFirstUser: false };
		}
	}

	if (localExchanges.length > 0) {
		const maxOverlap = Math.min(localExchanges.length, remoteTurns.length);
		for (let len = maxOverlap; len >= 1; len--) {
			let allMatch = true;
			const localStart = localExchanges.length - len;
			for (let offset = 0; offset < len; offset++) {
				const loc = localExchanges[localStart + offset];
				const rem = remoteTurns[offset];
				if (!loc || !rem || !exchangeMatches(loc, rem)) {
					allMatch = false;
					break;
				}
			}
			if (allMatch) {
				const tailLocal = localExchanges[localExchanges.length - 1];
				const tailRemote = remoteTurns[len - 1];
				if (tailLocal && !tailLocal.hasAssistant && tailRemote?.hasAssistant) {
					return { startIndex: len - 1, skipFirstUser: true };
				}
				return { startIndex: len, skipFirstUser: false };
			}
		}
	}

	return {
		startIndex: Math.max(0, Math.min(expectedCount, remoteTurns.length)),
		skipFirstUser: false,
	};
}

function findLatestIds(turns: readonly ParsedRemoteTurn[]): { rid: string; rcid: string } {
	for (let i = turns.length - 1; i >= 0; i--) {
		const turn = turns[i];
		if (!turn?.hasAssistant) continue;
		if (turn.rid || turn.rcid) {
			return { rid: turn.rid, rcid: turn.rcid };
		}
	}
	return { rid: "", rcid: "" };
}

function buildAssistantMessage(turn: ParsedRemoteTurn, resolvedModelId: string, responseId: string): AssistantMessage {
	const content: AssistantMessage["content"] = [];
	if (turn.thought.trim()) {
		content.push({ type: "thinking", thinking: turn.thought });
	}
	content.push({ type: "text", text: turn.assistant });
	return {
		role: "assistant",
		api: "openai-completions",
		provider: PROVIDER,
		model: resolvedModelId,
		content,
		usage: zeroUsage(),
		stopReason: "stop",
		timestamp: turn.timestamp,
		responseId,
	};
}

function appendTurnsSlice(
	manager: SessionManager,
	slice: readonly ParsedRemoteTurn[],
	opts: {
		sessionId: string;
		resolvedModelId: string;
		fingerprint: string;
		initialAnchorTurn: number;
		skipFirstUser: boolean;
	},
): number {
	let anchorTurn = opts.initialAnchorTurn;
	let appendedTurns = 0;
	for (let i = 0; i < slice.length; i++) {
		const turn = slice[i];
		if (!turn) continue;
		const skipUser = (i === 0 && opts.skipFirstUser) || !turn.hasUser;
		let appendedSomething = false;
		if (!skipUser) {
			const userText = turn.user.trim() ? turn.user : "(attachment)";
			manager.appendMessage({ role: "user", content: userText, timestamp: turn.timestamp });
			appendedSomething = true;
		}
		if (turn.hasAssistant) {
			anchorTurn += 1;
			manager.appendMessage(
				buildAssistantMessage(
					turn,
					opts.resolvedModelId,
					formatAnchor(opts.sessionId, anchorTurn, opts.fingerprint),
				),
			);
			appendedSomething = true;
		}
		if (appendedSomething) {
			appendedTurns += 1;
		}
	}
	return appendedTurns;
}

function deriveFallbackTitle(turns: readonly ParsedRemoteTurn[]): string {
	for (const turn of turns) {
		const text = sanitizeRemoteLine(turn.user).replace(/\s+/g, " ").trim();
		if (text) {
			return text.length <= 72 ? text : `${text.slice(0, 69)}...`;
		}
	}
	return "";
}

function enrichWithMaterializedPaths(
	items: readonly GeminiWebChatSummary[],
	bindings: Record<string, WebChatBindingRecord>,
): GeminiWebChatSummary[] {
	return items.map((item) => {
		const binding = bindings[bindingKey(item.account, item.cid)];
		if (binding && existsSync(binding.sessionFile)) {
			return { ...item, materializedSessionFile: canonicalizeSessionPath(binding.sessionFile) };
		}
		return item;
	});
}

function filterByQuery(items: readonly GeminiWebChatSummary[], query: string): GeminiWebChatSummary[] {
	const needle = query.trim().toLowerCase();
	if (!needle) return [...items];
	return items.filter(
		(item) =>
			item.title.toLowerCase().includes(needle) ||
			item.cid.toLowerCase().includes(needle) ||
			item.model.toLowerCase().includes(needle),
	);
}

export function createGeminiWebChatBridge(deps: GeminiWebChatBridgeDeps): GeminiWebChatBridge {
	const fetchImpl = deps.fetchImpl ?? fetch;

	const resolveBaseUrl = (): string => normalizeBaseUrl(deps.getBaseUrl()) || DEFAULT_SERVER_URL;

	const fetchChatsPage = async (opts: GeminiWebChatListOptions | undefined, cached: boolean) => {
		const baseUrl = resolveBaseUrl();
		const apiKey = await deps.getApiKey();
		const hasQuery = Boolean(opts?.query?.trim());
		const limit = Math.max(opts?.limit ?? 50, hasQuery ? 100 : 50);
		const allAccounts = Boolean(opts?.allAccounts && opts?.account === undefined);
		const params = new URLSearchParams({
			limit: String(limit),
			cached: String(cached),
			all_accounts: String(allAccounts),
		});
		if (opts?.account !== undefined) {
			params.set("account", String(opts.account));
		}
		const res = await fetchImpl(`${baseUrl}/v1/chats?${params.toString()}`, {
			method: "GET",
			headers: buildHeaders(apiKey),
			redirect: "error",
			signal: combineSignal(opts?.signal, CHAT_REQUEST_TIMEOUT_MS),
		});
		if (!res.ok) {
			const text = (await res.text().catch(() => "")).trim();
			throw new Error(text ? `HTTP ${res.status}: ${text.slice(0, 160)}` : `HTTP ${res.status}`);
		}
		const json = (await res.json()) as unknown;
		return parseChatListResponse(json, cached, opts?.account);
	};

	return {
		async listChats(opts?: GeminiWebChatListOptions): Promise<GeminiWebChatListResult> {
			const initialCached = !opts?.refresh;
			let page = await fetchChatsPage(opts, initialCached);
			if (initialCached && page.items.length === 0 && !(opts?.allAccounts && page.accounts.length === 0)) {
				page = await fetchChatsPage(opts, false);
			}
			const bindings = readWebChatBindings(deps.getAgentDir());
			const filtered = opts?.query?.trim() ? filterByQuery(page.items, opts.query) : page.items;
			return {
				...page,
				items: enrichWithMaterializedPaths(filtered, bindings),
			};
		},

		async openOrMaterializeChat(opts: GeminiWebMaterializeOptions): Promise<GeminiWebMaterializeResult> {
			const baseUrl = resolveBaseUrl();
			const apiKey = await deps.getApiKey();
			const detailParams = new URLSearchParams({
				limit: String(HISTORY_FETCH_LIMIT),
				account: String(opts.account),
			});
			const detailRes = await fetchImpl(
				`${baseUrl}/v1/chats/${encodeURIComponent(opts.cid)}?${detailParams.toString()}`,
				{
					method: "GET",
					headers: buildHeaders(apiKey),
					redirect: "error",
					signal: combineSignal(opts.signal, CHAT_REQUEST_TIMEOUT_MS),
				},
			);
			if (!detailRes.ok) {
				const text = (await detailRes.text().catch(() => "")).trim();
				throw new Error(text ? `HTTP ${detailRes.status}: ${text.slice(0, 160)}` : `HTTP ${detailRes.status}`);
			}
			const chat = parseChatDetailResponse((await detailRes.json()) as unknown, opts.account);
			if (chat.turns.length === 0) {
				throw new Error("Selected Gemini Web chat has no messages yet.");
			}

			const sessionId = deriveWebChatSessionId(chat.account, chat.cid);
			const { rid: latestRid, rcid: latestRcid } = findLatestIds(chat.turns);

			const seedRes = await fetchImpl(`${baseUrl}/v1/sessions/${encodeURIComponent(sessionId)}`, {
				method: "PUT",
				headers: buildHeaders(apiKey, true),
				body: JSON.stringify({
					cid: chat.cid,
					rid: latestRid,
					rcid: latestRcid,
					account: chat.account,
					model: chat.model,
					mode: "tasks",
					temporary: false,
					last_remote_ordinal: chat.remoteOrdinal,
				}),
				redirect: "error",
				signal: combineSignal(opts.signal, CHAT_REQUEST_TIMEOUT_MS),
			});
			if (!seedRes.ok) {
				const text = (await seedRes.text().catch(() => "")).trim();
				throw new Error(text ? `HTTP ${seedRes.status}: ${text.slice(0, 160)}` : `HTTP ${seedRes.status}`);
			}

			const agentDir = deps.getAgentDir();
			const bindings = readWebChatBindings(agentDir);
			const key = bindingKey(chat.account, chat.cid);
			const existing = bindings[key];
			const resolvedModelId = resolveTasksModelId(chat.model);
			const fingerprint = deps.getFingerprint();
			const lastTurn = chat.turns[chat.turns.length - 1];
			const effectiveTitle =
				chat.title.trim() ||
				sanitizeRemoteLine(opts.title ?? "").trim() ||
				existing?.title.trim() ||
				deriveFallbackTitle(chat.turns);
			const bindingData: WebChatBindingEntry = {
				cid: chat.cid,
				account: chat.account,
				sessionId,
				inProgressOnOpen: chat.inProgress,
			};

			if (existing && existsSync(existing.sessionFile)) {
				const canonicalFile = canonicalizeSessionPath(existing.sessionFile);
				const manager = SessionManager.open(canonicalFile, deps.sessionDirOverride, existing.cwd || opts.targetCwd);
				const branch = manager.getBranch();
				const initialAnchorTurn = extractLatestAnchorTurn(branch);
				const localExchanges = extractLocalBranchExchanges(branch);
				const { startIndex, skipFirstUser } = findSyncPlan(chat.turns, existing, localExchanges);
				const deltaTurns = chat.turns.slice(startIndex);
				const appendedTurns = appendTurnsSlice(manager, deltaTurns, {
					sessionId,
					resolvedModelId,
					fingerprint,
					initialAnchorTurn,
					skipFirstUser,
				});

				if (effectiveTitle && !manager.getSessionName()) {
					manager.appendSessionInfo(effectiveTitle);
				}
				manager.appendCustomEntry(WEB_CHAT_BINDING_CUSTOM_TYPE, bindingData);

				bindings[key] = {
					...existing,
					sessionId,
					sessionFile: canonicalFile,
					cwd: manager.getCwd(),
					title: effectiveTitle,
					model: chat.model || existing.model,
					lastRemoteOrdinal: chat.remoteOrdinal,
					lastRid: latestRid,
					lastRcid: latestRcid,
					lastUserText: lastTurn?.user ?? existing.lastUserText,
					lastAssistantText: lastTurn?.assistant ?? existing.lastAssistantText,
					updatedAt: Date.now(),
				};
				writeWebChatBindings(agentDir, bindings);

				return {
					sessionFile: canonicalFile,
					cwd: manager.getCwd(),
					sessionId,
					title: effectiveTitle,
					created: false,
					appendedTurns,
					inProgress: chat.inProgress,
				};
			}

			const manager = SessionManager.create(opts.targetCwd, deps.sessionDirOverride);
			manager.appendModelChange(PROVIDER, resolvedModelId);
			const appendedTurns = appendTurnsSlice(manager, chat.turns, {
				sessionId,
				resolvedModelId,
				fingerprint,
				initialAnchorTurn: 0,
				skipFirstUser: false,
			});

			if (effectiveTitle) {
				manager.appendSessionInfo(effectiveTitle);
			}
			manager.appendCustomEntry(WEB_CHAT_BINDING_CUSTOM_TYPE, bindingData);

			const rawSessionFile = manager.getSessionFile();
			if (!rawSessionFile || !existsSync(rawSessionFile)) {
				throw new Error("Failed to persist materialized Gemini Web session file.");
			}
			const sessionFile = canonicalizeSessionPath(rawSessionFile);

			bindings[key] = {
				cid: chat.cid,
				account: chat.account,
				sessionId,
				sessionFile,
				cwd: opts.targetCwd,
				title: effectiveTitle,
				model: chat.model,
				lastRemoteOrdinal: chat.remoteOrdinal,
				lastRid: latestRid,
				lastRcid: latestRcid,
				lastUserText: lastTurn?.user ?? "",
				lastAssistantText: lastTurn?.assistant ?? "",
				updatedAt: Date.now(),
			};
			writeWebChatBindings(agentDir, bindings);

			return {
				sessionFile,
				cwd: opts.targetCwd,
				sessionId,
				title: effectiveTitle,
				created: true,
				appendedTurns,
				inProgress: chat.inProgress,
			};
		},

		async onLocalSessionDeleted(sessionFile: string, meta?: GeminiWebDeleteMeta): Promise<void> {
			const removed = removeBindingBySessionFile(deps.getAgentDir(), sessionFile);
			const fromFile = existsSync(sessionFile)
				? extractGeminiWebDeleteTargetsFromFile(sessionFile)
				: { sessionIds: [], title: "" };
			const fallbackTitle = sanitizeRemoteLine(meta?.title || fromFile.title).trim();
			const targets = new Map<string, string>();
			for (const sid of fromFile.sessionIds) {
				const cleanSid = sid.trim();
				if (cleanSid) targets.set(cleanSid, fallbackTitle);
			}
			for (const record of removed) {
				targets.set(record.sessionId, fallbackTitle || sanitizeRemoteLine(record.title).trim());
			}
			for (const sid of meta?.sessionIds ?? []) {
				const cleanSid = typeof sid === "string" ? sid.trim() : "";
				if (cleanSid && !targets.has(cleanSid)) {
					targets.set(cleanSid, fallbackTitle);
				}
			}
			if (targets.size === 0) return;
			const baseUrl = resolveBaseUrl();
			const apiKey = await deps.getApiKey().catch(() => undefined);
			await Promise.all(
				[...targets.entries()].map(async ([sessionId, title]) => {
					const qs = title ? `?title=${encodeURIComponent(title.slice(0, 80))}` : "";
					try {
						await fetchImpl(`${baseUrl}/v1/sessions/${encodeURIComponent(sessionId)}${qs}`, {
							method: "DELETE",
							headers: buildHeaders(apiKey),
							redirect: "error",
							signal: AbortSignal.timeout(DELETE_SESSION_TIMEOUT_MS),
						});
					} catch {}
				}),
			);
		},
	};
}
