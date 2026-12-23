import { createHash } from "node:crypto";
import type { GeminiWebTrackedRequest, GeminiWebTranscriptTurn } from "./status.ts";
import { isTrackedRequestActive } from "./status.ts";

export const MAX_RECONCILED_RIDS = 100;
export const MAX_RECONCILED_HASHES = 50;
export const MAX_WARNED_KEYS = 20;

export type RecoverySource = "chat" | "tracker";
export type RecoveryOutcomeKind = "none" | "running" | "recovered" | "partial" | "unrecoverable";

export type RecoveryReason =
	| "no-identity"
	| "temporary-chat"
	| "chat-not-found"
	| "chat-empty"
	| "tracker-missing"
	| "tracker-history-missing"
	| "status-unavailable"
	| "server-unreachable"
	| "auth-rejected"
	| "partial-tracker"
	| "no-new-turns";

export interface GeminiWebRunAnchor {
	version: 1;
	sessionId: string;
	turn?: number;
	configFingerprint?: string;
	cid?: string;
	requestId?: string;
	temporary?: boolean;
	aborted?: boolean;
	streamUnfinished?: boolean;
	awaitingReconcile?: boolean;
	lastReconciledRid?: string;
	lastReconciledRcid?: string;
	lastRemoteTurns?: number;
	reconciledRids?: string[];
	reconciledTextHashes?: string[];
	warnedKeys?: string[];
	updatedAt: number;
}

export interface RecoveredTurn {
	rid?: string;
	rcid?: string;
	ordinal?: number;
	userText?: string;
	text: string;
	thoughts?: string;
}

export interface RecoveryPlan {
	kind: RecoveryOutcomeKind;
	source?: RecoverySource;
	turns: RecoveredTurn[];
	reason?: RecoveryReason;
	detail?: string;
	latestRid?: string;
	latestRcid?: string;
	remoteTurns?: number;
}

export interface PlanTranscriptRecoveryInput {
	remoteTurns: readonly GeminiWebTranscriptTurn[];
	localAssistantTexts: readonly string[];
	pendingLocalUserText?: string;
	anchor?: GeminiWebRunAnchor | null;
	totalTurns?: number;
}

export interface PlanTrackerRecoveryInput {
	request: GeminiWebTrackedRequest | null | undefined;
	localAssistantTexts: readonly string[];
	anchor?: GeminiWebRunAnchor | null;
	transcriptFailed?: boolean;
}

export interface RecoveryWarningKeyInput {
	sessionId?: string;
	cid?: string;
	requestId?: string;
	latestRid?: string;
	reason: RecoveryReason;
}

export interface FormatRecoveryWarningInput {
	reason: RecoveryReason;
	cid?: string;
	baseUrl?: string;
	detail?: string;
	verifiedFinished?: boolean;
}

export function normalizeTextForHash(text: string): string {
	return text.replace(/\s+/g, " ").trim();
}

const ACTION_CARD_URL_LINE_RE = /^https?:\/\/googleusercontent\.com\/action_card_content\/[a-zA-Z0-9_-]+\/?$/i;
const AUTO_ALLOWED_ACTION_LINE_RE = /^\[Auto-allowed action #\d+\]$/i;
const ACTION_CONFIRM_PROMPT_LINE = "are you sure you want to proceed with this action?";

export function isActionCardConfirmationStub(text: string): boolean {
	const lines = text
		.split(/\r?\n/)
		.map((line) => line.trim())
		.filter((line) => line.length > 0 && !AUTO_ALLOWED_ACTION_LINE_RE.test(line));
	if (lines.length === 0) return false;
	let sawActionUrl = false;
	for (const line of lines) {
		if (ACTION_CARD_URL_LINE_RE.test(line)) {
			sawActionUrl = true;
			continue;
		}
		if (line.toLowerCase() === ACTION_CONFIRM_PROMPT_LINE) {
			continue;
		}
		return false;
	}
	return sawActionUrl;
}

export function hashText(text: string): string {
	return createHash("sha256").update(normalizeTextForHash(text), "utf8").digest("hex");
}

export function appendBoundedUnique(
	existing: readonly string[] | undefined,
	additions: readonly string[],
	maxLen: number,
): string[] {
	const limit = Math.floor(maxLen);
	if (!Number.isFinite(limit) || limit <= 0) return [];
	const items: string[] = [];
	const pushUnique = (raw: unknown) => {
		if (typeof raw !== "string") return;
		const val = raw.trim();
		if (!val) return;
		const prevIdx = items.indexOf(val);
		if (prevIdx !== -1) {
			items.splice(prevIdx, 1);
		}
		items.push(val);
	};
	if (Array.isArray(existing)) {
		for (const item of existing) pushUnique(item);
	}
	for (const item of additions) pushUnique(item);
	return items.length > limit ? items.slice(items.length - limit) : items;
}

function asOptionalNonEmpty(val: unknown): string | undefined {
	if (typeof val !== "string") return undefined;
	const trimmed = val.trim();
	return trimmed ? trimmed : undefined;
}

function asStringArray(val: unknown): string[] {
	if (!Array.isArray(val)) return [];
	return val.filter((item): item is string => typeof item === "string");
}

export function sanitizeRunAnchor(raw: unknown): GeminiWebRunAnchor | null {
	if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
	const rec = raw as Record<string, unknown>;
	if (rec.version !== 1) return null;
	const sessionId = asOptionalNonEmpty(rec.sessionId);
	if (!sessionId) return null;

	const anchor: GeminiWebRunAnchor = {
		version: 1,
		sessionId,
		updatedAt: typeof rec.updatedAt === "number" && Number.isFinite(rec.updatedAt) ? Math.floor(rec.updatedAt) : 0,
	};

	if (typeof rec.turn === "number" && Number.isInteger(rec.turn) && rec.turn >= 1) {
		anchor.turn = rec.turn;
	}
	const configFingerprint = asOptionalNonEmpty(rec.configFingerprint);
	if (configFingerprint) anchor.configFingerprint = configFingerprint;
	const cid = asOptionalNonEmpty(rec.cid);
	if (cid) anchor.cid = cid;
	const requestId = asOptionalNonEmpty(rec.requestId);
	if (requestId) anchor.requestId = requestId;

	if (typeof rec.temporary === "boolean") anchor.temporary = rec.temporary;
	if (typeof rec.aborted === "boolean") anchor.aborted = rec.aborted;
	if (typeof rec.streamUnfinished === "boolean") anchor.streamUnfinished = rec.streamUnfinished;
	if (typeof rec.awaitingReconcile === "boolean") anchor.awaitingReconcile = rec.awaitingReconcile;

	const lastReconciledRid = asOptionalNonEmpty(rec.lastReconciledRid);
	if (lastReconciledRid) anchor.lastReconciledRid = lastReconciledRid;
	const lastReconciledRcid = asOptionalNonEmpty(rec.lastReconciledRcid);
	if (lastReconciledRcid) anchor.lastReconciledRcid = lastReconciledRcid;

	if (typeof rec.lastRemoteTurns === "number" && Number.isFinite(rec.lastRemoteTurns) && rec.lastRemoteTurns >= 0) {
		anchor.lastRemoteTurns = Math.floor(rec.lastRemoteTurns);
	}

	const reconciledRids = appendBoundedUnique([], asStringArray(rec.reconciledRids), MAX_RECONCILED_RIDS);
	if (reconciledRids.length > 0) anchor.reconciledRids = reconciledRids;

	const reconciledTextHashes = appendBoundedUnique([], asStringArray(rec.reconciledTextHashes), MAX_RECONCILED_HASHES);
	if (reconciledTextHashes.length > 0) anchor.reconciledTextHashes = reconciledTextHashes;

	const warnedKeys = appendBoundedUnique([], asStringArray(rec.warnedKeys), MAX_WARNED_KEYS);
	if (warnedKeys.length > 0) anchor.warnedKeys = warnedKeys;

	return anchor;
}

function stringArraysEqual(a: readonly string[] | undefined, b: readonly string[] | undefined): boolean {
	const left = a ?? [];
	const right = b ?? [];
	if (left.length !== right.length) return false;
	for (let i = 0; i < left.length; i++) {
		if (left[i] !== right[i]) return false;
	}
	return true;
}

export function anchorsMateriallyEqual(
	a: GeminiWebRunAnchor | null | undefined,
	b: GeminiWebRunAnchor | null | undefined,
): boolean {
	if (a === b) return true;
	if (!a || !b) return false;
	return (
		a.version === b.version &&
		a.sessionId === b.sessionId &&
		(a.turn ?? undefined) === (b.turn ?? undefined) &&
		(a.configFingerprint || undefined) === (b.configFingerprint || undefined) &&
		(a.cid || undefined) === (b.cid || undefined) &&
		(a.requestId || undefined) === (b.requestId || undefined) &&
		a.temporary === b.temporary &&
		Boolean(a.aborted) === Boolean(b.aborted) &&
		Boolean(a.streamUnfinished) === Boolean(b.streamUnfinished) &&
		Boolean(a.awaitingReconcile) === Boolean(b.awaitingReconcile) &&
		(a.lastReconciledRid || undefined) === (b.lastReconciledRid || undefined) &&
		(a.lastReconciledRcid || undefined) === (b.lastReconciledRcid || undefined) &&
		(a.lastRemoteTurns ?? undefined) === (b.lastRemoteTurns ?? undefined) &&
		stringArraysEqual(a.reconciledRids, b.reconciledRids) &&
		stringArraysEqual(a.reconciledTextHashes, b.reconciledTextHashes) &&
		stringArraysEqual(a.warnedKeys, b.warnedKeys)
	);
}

function slicePrefixContinuation(remoteText: string, localPrefix: string): string | null {
	if (!localPrefix) return null;
	if (remoteText.startsWith(localPrefix)) {
		const rawRest = remoteText.slice(localPrefix.length);
		return normalizeTextForHash(rawRest).length === 0 ? "" : rawRest.trimStart();
	}

	const normLocal = normalizeTextForHash(localPrefix);
	const normRemote = normalizeTextForHash(remoteText);
	if (!normLocal || !normRemote.startsWith(normLocal)) {
		return null;
	}
	if (normRemote.length === normLocal.length) {
		return "";
	}

	let rIdx = 0;
	while (rIdx < remoteText.length && /\s/.test(remoteText[rIdx] ?? "")) {
		rIdx++;
	}
	let lIdx = 0;
	while (lIdx < normLocal.length && rIdx < remoteText.length) {
		const lCh = normLocal[lIdx];
		if (lCh === " ") {
			if (!/\s/.test(remoteText[rIdx] ?? "")) return null;
			while (rIdx < remoteText.length && /\s/.test(remoteText[rIdx] ?? "")) {
				rIdx++;
			}
			lIdx++;
		} else {
			if (remoteText[rIdx] !== lCh) return null;
			rIdx++;
			lIdx++;
		}
	}
	if (lIdx < normLocal.length) return null;
	const rest = remoteText.slice(rIdx);
	return normalizeTextForHash(rest).length === 0 ? "" : rest.trimStart();
}

function findNewestNonEmptyText(texts: readonly string[]): string {
	for (let i = texts.length - 1; i >= 0; i--) {
		const item = texts[i] ?? "";
		if (normalizeTextForHash(item).length > 0) {
			return item;
		}
	}
	return "";
}

export function planTranscriptRecovery(input: PlanTranscriptRecoveryInput): RecoveryPlan {
	const { remoteTurns, localAssistantTexts, pendingLocalUserText, anchor, totalTurns } = input;
	const remoteCount =
		typeof totalTurns === "number" && Number.isFinite(totalTurns) && totalTurns > 0
			? Math.floor(totalTurns)
			: remoteTurns.length;

	const assistantTurns: Array<{ turn: GeminiWebTranscriptTurn; userText: string }> = [];
	for (let i = 0; i < remoteTurns.length; i++) {
		const turn = remoteTurns[i];
		if (!turn || (turn.role && turn.role !== "assistant") || normalizeTextForHash(turn.text).length === 0) {
			continue;
		}
		const prev = i > 0 ? remoteTurns[i - 1] : undefined;
		const userText = prev && prev.role === "user" && normalizeTextForHash(prev.text).length > 0 ? prev.text : "";
		assistantTurns.push({ turn, userText });
	}
	if (assistantTurns.length === 0) {
		return {
			kind: "none",
			source: "chat",
			turns: [],
			reason: "no-new-turns",
			remoteTurns: remoteCount,
		};
	}

	const newestTurn = assistantTurns[assistantTurns.length - 1]?.turn;
	const latestRid = newestTurn?.rid || undefined;
	const latestRcid = newestTurn?.rcid || undefined;

	const knownRids = new Set<string>(anchor?.reconciledRids ?? []);
	if (anchor?.lastReconciledRid) {
		knownRids.add(anchor.lastReconciledRid);
	}

	const anchorHashes = new Set<string>(anchor?.reconciledTextHashes ?? []);
	const knownHashes = new Set<string>(anchorHashes);
	for (const localText of localAssistantTexts) {
		if (normalizeTextForHash(localText).length > 0) {
			knownHashes.add(hashText(localText));
		}
	}

	let lastMatchedIdx = -1;
	if (anchor?.lastReconciledRid) {
		for (let i = assistantTurns.length - 1; i >= 0; i--) {
			if (assistantTurns[i]?.turn.rid === anchor.lastReconciledRid) {
				lastMatchedIdx = i;
				break;
			}
		}
	}

	const candidates = lastMatchedIdx >= 0 ? assistantTurns.slice(lastMatchedIdx + 1) : assistantTurns;
	const newestLocal = findNewestNonEmptyText(localAssistantTexts);
	const newestLocalHash = newestLocal ? hashText(newestLocal) : "";
	const normPendingUser = normalizeTextForHash(pendingLocalUserText ?? "");
	let pendingUserMatched = false;

	const priorTurnHashes = new Set<string>();
	if (lastMatchedIdx >= 0) {
		for (let i = 0; i <= lastMatchedIdx; i++) {
			const prior = assistantTurns[i]?.turn;
			if (prior) priorTurnHashes.add(hashText(prior.text));
		}
	}

	const canSlicePrefix =
		Boolean(newestLocal) &&
		!anchorHashes.has(newestLocalHash) &&
		(lastMatchedIdx === -1 || (Boolean(anchor?.streamUnfinished) && !priorTurnHashes.has(newestLocalHash)));

	let prefixConsumed = false;
	let pendingStubUserText = "";
	const recovered: RecoveredTurn[] = [];

	for (const { turn, userText } of candidates) {
		if (turn.rid && knownRids.has(turn.rid)) {
			if (userText) pendingStubUserText = "";
			continue;
		}
		if (isActionCardConfirmationStub(turn.text)) {
			if (userText && !pendingStubUserText) pendingStubUserText = userText;
			continue;
		}
		const effectiveUserText = userText || pendingStubUserText;
		pendingStubUserText = "";
		const turnHash = hashText(turn.text);
		if (knownHashes.has(turnHash)) {
			continue;
		}

		let textToInject = turn.text;
		if (canSlicePrefix && !prefixConsumed) {
			const sliced = slicePrefixContinuation(turn.text, newestLocal);
			if (sliced !== null) {
				prefixConsumed = true;
				if (sliced.length === 0) {
					continue;
				}
				textToInject = sliced;
			}
		}

		let attachedUserText: string | undefined;
		if (effectiveUserText) {
			if (!pendingUserMatched && normPendingUser && normalizeTextForHash(effectiveUserText) === normPendingUser) {
				pendingUserMatched = true;
			} else {
				attachedUserText = effectiveUserText;
			}
		}

		recovered.push({
			...(turn.rid ? { rid: turn.rid } : {}),
			...(turn.rcid ? { rcid: turn.rcid } : {}),
			...(turn.ordinal > 0 ? { ordinal: turn.ordinal } : {}),
			...(attachedUserText ? { userText: attachedUserText } : {}),
			text: textToInject,
			...(turn.thoughts ? { thoughts: turn.thoughts } : {}),
		});
	}

	if (recovered.length === 0) {
		return {
			kind: "none",
			source: "chat",
			turns: [],
			reason: "no-new-turns",
			latestRid,
			latestRcid,
			remoteTurns: remoteCount,
		};
	}

	return {
		kind: "recovered",
		source: "chat",
		turns: recovered,
		latestRid,
		latestRcid,
		remoteTurns: remoteCount,
	};
}

export function planTrackerRecovery(input: PlanTrackerRecoveryInput): RecoveryPlan {
	const { request, localAssistantTexts, anchor, transcriptFailed } = input;
	if (!request) {
		return {
			kind: "unrecoverable",
			source: "tracker",
			turns: [],
			reason: anchor?.temporary ? "temporary-chat" : "tracker-missing",
		};
	}

	const latestRid = request.rid || undefined;
	const latestRcid = request.rcid || undefined;

	if (isTrackedRequestActive(request)) {
		return {
			kind: "running",
			source: "tracker",
			turns: [],
			latestRid,
			latestRcid,
		};
	}

	const normReq = normalizeTextForHash(request.text);
	if (!normReq) {
		return {
			kind: "unrecoverable",
			source: "tracker",
			turns: [],
			reason: request.temporary || anchor?.temporary ? "temporary-chat" : "tracker-history-missing",
			detail: request.error || undefined,
			latestRid,
			latestRcid,
		};
	}

	if (
		request.rid &&
		(request.rid === anchor?.lastReconciledRid || (anchor?.reconciledRids ?? []).includes(request.rid))
	) {
		return {
			kind: "none",
			source: "tracker",
			turns: [],
			reason: "no-new-turns",
			latestRid,
			latestRcid,
		};
	}

	const reqHash = hashText(request.text);
	const anchorHashes = new Set<string>(anchor?.reconciledTextHashes ?? []);
	if (anchorHashes.has(reqHash)) {
		return {
			kind: "none",
			source: "tracker",
			turns: [],
			reason: "no-new-turns",
			latestRid,
			latestRcid,
		};
	}

	for (const localText of localAssistantTexts) {
		const normLocal = normalizeTextForHash(localText);
		if (!normLocal) continue;
		if (hashText(localText) === reqHash || normLocal.startsWith(normReq)) {
			return {
				kind: "none",
				source: "tracker",
				turns: [],
				reason: "no-new-turns",
				latestRid,
				latestRcid,
			};
		}
	}

	let textToInject = request.text;
	const newestLocal = findNewestNonEmptyText(localAssistantTexts);
	if (newestLocal && !anchorHashes.has(hashText(newestLocal))) {
		const sliced = slicePrefixContinuation(request.text, newestLocal);
		if (sliced !== null) {
			if (sliced.length === 0) {
				return {
					kind: "none",
					source: "tracker",
					turns: [],
					reason: "no-new-turns",
					latestRid,
					latestRcid,
				};
			}
			textToInject = sliced;
		}
	}

	const isPartial = Boolean(transcriptFailed || request.temporary);
	return {
		kind: isPartial ? "partial" : "recovered",
		source: "tracker",
		turns: [
			{
				...(latestRid ? { rid: latestRid } : {}),
				...(latestRcid ? { rcid: latestRcid } : {}),
				text: textToInject,
				...(request.thoughts ? { thoughts: request.thoughts } : {}),
			},
		],
		...(isPartial ? { reason: "partial-tracker" } : {}),
		latestRid,
		latestRcid,
	};
}

export function recoveryWarningKey(input: RecoveryWarningKeyInput): string {
	return [
		input.sessionId?.trim() ?? "",
		input.cid?.trim() ?? "",
		input.requestId?.trim() ?? "",
		input.latestRid?.trim() ?? "",
		input.reason,
	].join("|");
}

function sanitizeDetail(detail: string | undefined, verifiedFinished: boolean): string {
	if (!detail) return "";
	let clean = detail.replace(/\s+/g, " ").trim();
	if (!clean) return "";
	if (!verifiedFinished) {
		clean = clean.replace(/\bfinished\b/gi, "ended");
	}
	return clean.length <= 120 ? clean : `${clean.slice(0, 117)}...`;
}

export function formatRecoveryWarning(input: FormatRecoveryWarningInput): string {
	const verified = input.verifiedFinished === true;
	const cid = input.cid?.trim() ?? "";
	const cidSuffix = cid ? ` (${cid})` : "";
	const baseUrl = input.baseUrl?.trim() ?? "";
	const cleanDetail = sanitizeDetail(input.detail, verified);
	const detailSuffix = cleanDetail ? ` (${cleanDetail})` : "";

	switch (input.reason) {
		case "partial-tracker": {
			const base = `Gemini Web task output${cidSuffix} recovered from the local request tracker. Later cloud-side continuation turns may be missing because the chat is temporary or was deleted.`;
			return verified ? base : `${base} Pi could not verify whether remote continuation completed.`;
		}
		case "chat-not-found":
		case "temporary-chat": {
			const reasonNote =
				input.reason === "temporary-chat"
					? `temporary chat${cidSuffix} history is unavailable`
					: `its chat${cidSuffix} is no longer available`;
			return verified
				? `Gemini Web task finished, but ${reasonNote}. Pi could not recover the final turns.`
				: `Pi could not verify whether the Gemini Web task completed because ${reasonNote}, and could not recover the final turns.`;
		}
		case "tracker-missing":
		case "tracker-history-missing": {
			return verified
				? `Gemini Web task finished, but the local request record${cidSuffix} is gone (the server may have restarted). Pi could not recover the final turns.`
				: `Pi could not verify the Gemini Web task${cidSuffix} because the local request record is gone (the server may have restarted), and could not recover the final turns.`;
		}
		case "server-unreachable": {
			const atUrl = baseUrl ? ` at ${baseUrl}` : "";
			return `Could not reach geminiweb2api${atUrl} to recover the Gemini Web task${cidSuffix}; Pi could not verify remote status. Start the server, then run /gemini-web-status.`;
		}
		case "auth-rejected": {
			return `Gemini Web credentials were rejected while recovering the task${cidSuffix}; Pi could not verify remote status. Check GEMINI_WEB_API_KEY or cookies.`;
		}
		case "chat-empty": {
			return verified
				? `Gemini Web task finished and reports newer output${cidSuffix}, but no readable assistant turns were returned.`
				: `Pi could not verify the latest Gemini Web output${cidSuffix} because no readable assistant turns were returned.`;
		}
		default: {
			return verified
				? `Gemini Web task finished${cidSuffix}, but Pi could not recover the remote output${detailSuffix}.`
				: `Pi could not verify the Gemini Web task${cidSuffix} or recover its remote output${detailSuffix}.`;
		}
	}
}
