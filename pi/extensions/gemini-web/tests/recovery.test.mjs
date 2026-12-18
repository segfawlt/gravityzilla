import assert from "node:assert/strict";
import { createServer } from "node:http";
import test from "node:test";

import {
	anchorsMateriallyEqual,
	appendBoundedUnique,
	formatRecoveryWarning,
	hashText,
	MAX_RECONCILED_HASHES,
	MAX_RECONCILED_RIDS,
	MAX_WARNED_KEYS,
	normalizeTextForHash,
	planTrackerRecovery,
	planTranscriptRecovery,
	recoveryWarningKey,
	sanitizeRunAnchor,
} from "../recovery.ts";
import {
	clampWaitTimeoutSec,
	fetchChatTranscript,
	fetchRequestOutput,
	isTrackedRequestActive,
	normalizeTrackedRequest,
	resolveBackendRequest,
	waitForRequest,
} from "../status.ts";

async function withHttpServer(handler, fn) {
	const server = createServer(handler);
	await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
	const address = server.address();
	const baseUrl = `http://127.0.0.1:${address.port}`;
	try {
		return await fn(baseUrl);
	} finally {
		await new Promise((resolve) => server.close(resolve));
	}
}

async function getUnusedPortUrl() {
	const server = createServer();
	await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
	const { port } = server.address();
	await new Promise((resolve) => server.close(resolve));
	return `http://127.0.0.1:${port}`;
}

function makeTurn(overrides = {}) {
	return {
		role: "assistant",
		text: "Default reply",
		thoughts: "",
		rid: "r_1",
		rcid: "rc_1",
		ordinal: 1,
		...overrides,
	};
}

function makeTrackedReq(overrides = {}) {
	return {
		requestId: "req-1",
		sessionId: "pi-gw-1",
		cid: "c_1",
		state: "done",
		effectiveState: "done",
		phase: "idle",
		temporary: false,
		detached: false,
		text: "Tracker reply",
		thoughts: "",
		rid: "r_1",
		rcid: "rc_1",
		error: "",
		...overrides,
	};
}

test("normalizeTextForHash, hashText, appendBoundedUnique, sanitizeRunAnchor, and anchorsMateriallyEqual", () => {
	assert.equal(normalizeTextForHash("  hello \n\t  world  "), "hello world");
	// Known SHA-256 hex digest of "hello world"
	assert.equal(hashText("  hello \n  world "), "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9");

	assert.deepEqual(appendBoundedUnique(["a", "b", "c"], ["b", "d", "  "], 3), ["c", "b", "d"]);
	assert.deepEqual(appendBoundedUnique(undefined, ["x"], 0), []);

	assert.equal(sanitizeRunAnchor(null), null);
	assert.equal(sanitizeRunAnchor([]), null);
	assert.equal(sanitizeRunAnchor({ version: 2, sessionId: "s1", updatedAt: 1 }), null);
	assert.equal(sanitizeRunAnchor({ version: 1, sessionId: "   ", updatedAt: 1 }), null);

	const manyRids = Array.from({ length: 130 }, (_, i) => `rid-${i}`);
	const manyHashes = Array.from({ length: 70 }, (_, i) => `h-${i}`);
	const manyWarned = Array.from({ length: 35 }, (_, i) => `w-${i}`);

	const sanitized = sanitizeRunAnchor({
		version: 1,
		sessionId: " pi-gw-abc ",
		turn: 2,
		configFingerprint: " fp1 ",
		cid: " c_99 ",
		requestId: " req_7 ",
		temporary: true,
		aborted: false,
		streamUnfinished: true,
		awaitingReconcile: true,
		lastReconciledRid: "rid-129",
		lastReconciledRcid: "rcid-129",
		lastRemoteTurns: 4,
		reconciledRids: manyRids,
		reconciledTextHashes: manyHashes,
		warnedKeys: manyWarned,
		updatedAt: 12345,
	});
	assert.ok(sanitized);
	assert.equal(sanitized.sessionId, "pi-gw-abc");
	assert.equal(sanitized.cid, "c_99");
	assert.equal(sanitized.requestId, "req_7");
	assert.equal(sanitized.reconciledRids?.length, MAX_RECONCILED_RIDS);
	assert.equal(sanitized.reconciledRids?.[0], "rid-30");
	assert.equal(sanitized.reconciledTextHashes?.length, MAX_RECONCILED_HASHES);
	assert.equal(sanitized.reconciledTextHashes?.[0], "h-20");
	assert.equal(sanitized.warnedKeys?.length, MAX_WARNED_KEYS);
	assert.equal(sanitized.warnedKeys?.[0], "w-15");

	const updatedTimeOnly = { ...sanitized, updatedAt: 99999 };
	assert.equal(anchorsMateriallyEqual(sanitized, updatedTimeOnly), true);
	assert.equal(anchorsMateriallyEqual(sanitized, { ...sanitized, aborted: true }), false);
	assert.equal(anchorsMateriallyEqual(sanitized, { ...sanitized, streamUnfinished: false }), false);
	assert.equal(anchorsMateriallyEqual(sanitized, { ...sanitized, awaitingReconcile: false }), false);
	assert.equal(anchorsMateriallyEqual(sanitized, { ...sanitized, temporary: false }), false);
	assert.equal(anchorsMateriallyEqual(sanitized, { ...sanitized, turn: 3 }), false);
	assert.equal(anchorsMateriallyEqual(sanitized, { ...sanitized, cid: "c_100" }), false);
});

test("planTranscriptRecovery dedupes by rid/hash and slices prefix continuations safely", () => {
	// 1. Slicing strictly after lastReconciledRid
	const afterRidPlan = planTranscriptRecovery({
		remoteTurns: [
			makeTurn({ rid: "r_1", rcid: "rc_1", ordinal: 1, text: "Wave 1 plan" }),
			makeTurn({ rid: "r_2", rcid: "rc_2", ordinal: 2, text: "Wave 2 synthesis" }),
			makeTurn({ rid: "r_3", rcid: "rc_3", ordinal: 3, text: "Final summary" }),
		],
		localAssistantTexts: ["Wave 1 plan"],
		anchor: {
			version: 1,
			sessionId: "s1",
			lastReconciledRid: "r_1",
			updatedAt: 1,
		},
		totalTurns: 5,
	});
	assert.equal(afterRidPlan.kind, "recovered");
	assert.equal(afterRidPlan.source, "chat");
	assert.equal(afterRidPlan.latestRid, "r_3");
	assert.equal(afterRidPlan.remoteTurns, 5);
	assert.deepEqual(
		afterRidPlan.turns.map((t) => ({ rid: t.rid, text: t.text })),
		[
			{ rid: "r_2", text: "Wave 2 synthesis" },
			{ rid: "r_3", text: "Final summary" },
		],
	);

	// 2. When lastReconciledRid matched and streamUnfinished is false, do NOT chop r_2 starting with r_1 text
	const noFalseChop = planTranscriptRecovery({
		remoteTurns: [
			makeTurn({ rid: "r_1", text: "Summary:" }),
			makeTurn({ rid: "r_2", text: "Summary: expanded details here." }),
		],
		localAssistantTexts: ["Summary:"],
		anchor: {
			version: 1,
			sessionId: "s1",
			lastReconciledRid: "r_1",
			streamUnfinished: false,
			updatedAt: 1,
		},
	});
	assert.equal(noFalseChop.kind, "recovered");
	assert.equal(noFalseChop.turns[0]?.text, "Summary: expanded details here.");

	// 3. First recovery when lastReconciledRid didn't match: hash dedupe + prefix-continuation slicing
	const prefixPlan = planTranscriptRecovery({
		remoteTurns: [
			makeTurn({ rid: "r_1", ordinal: 1, text: "Turn 1 complete" }),
			makeTurn({ rid: "r_2", ordinal: 2, text: "Partial stream start\n- bullet 1\n- bullet 2" }),
		],
		localAssistantTexts: ["Turn 1   complete", "Partial   stream start"],
		anchor: {
			version: 1,
			sessionId: "s1",
			lastReconciledRid: "r_missing",
			streamUnfinished: true,
			updatedAt: 1,
		},
	});
	assert.equal(prefixPlan.kind, "recovered");
	assert.equal(prefixPlan.turns.length, 1);
	assert.equal(prefixPlan.turns[0]?.rid, "r_2");
	assert.equal(prefixPlan.turns[0]?.text, "- bullet 1\n- bullet 2");

	// 4. All turns already present -> kind: "none"
	const nonePlan = planTranscriptRecovery({
		remoteTurns: [makeTurn({ rid: "r_1", text: "Already local" })],
		localAssistantTexts: ["Already local"],
		anchor: null,
	});
	assert.equal(nonePlan.kind, "none");
	assert.equal(nonePlan.latestRid, "r_1");
});

test("planTrackerRecovery handles running, empty, deduped, partial, and full tracker recovery", () => {
	assert.equal(
		planTrackerRecovery({
			request: makeTrackedReq({ state: "running", effectiveState: "recovering" }),
			localAssistantTexts: [],
		}).kind,
		"running",
	);

	const emptyTemporary = planTrackerRecovery({
		request: makeTrackedReq({ text: "   ", temporary: true }),
		localAssistantTexts: [],
	});
	assert.equal(emptyTemporary.kind, "unrecoverable");
	assert.equal(emptyTemporary.reason, "temporary-chat");

	const dupHash = planTrackerRecovery({
		request: makeTrackedReq({ text: "Same   output" }),
		localAssistantTexts: ["Same output"],
	});
	assert.equal(dupHash.kind, "none");

	const dupPrefixOfLocal = planTrackerRecovery({
		request: makeTrackedReq({ text: "Wave 1" }),
		localAssistantTexts: ["Wave 1 and Wave 2"],
	});
	assert.equal(dupPrefixOfLocal.kind, "none");

	const partialTemp = planTrackerRecovery({
		request: makeTrackedReq({ text: "Partial start and detached finish", temporary: true }),
		localAssistantTexts: ["Partial start"],
		transcriptFailed: false,
	});
	assert.equal(partialTemp.kind, "partial");
	assert.equal(partialTemp.reason, "partial-tracker");
	assert.equal(partialTemp.turns[0]?.text, "and detached finish");

	const fullSaved = planTrackerRecovery({
		request: makeTrackedReq({ text: "Full saved tracker output", temporary: false }),
		localAssistantTexts: [],
		transcriptFailed: false,
	});
	assert.equal(fullSaved.kind, "recovered");
	assert.equal(fullSaved.reason, undefined);
	assert.equal(fullSaved.turns[0]?.text, "Full saved tracker output");
});

test("recoveryWarningKey and formatRecoveryWarning honor verifiedFinished invariant", () => {
	assert.equal(
		recoveryWarningKey({
			sessionId: "pi-gw-1",
			cid: "c_42",
			requestId: "req-9",
			latestRid: "r_2",
			reason: "chat-not-found",
		}),
		"pi-gw-1|c_42|req-9|r_2|chat-not-found",
	);

	const reasons = [
		"no-identity",
		"temporary-chat",
		"chat-not-found",
		"chat-empty",
		"tracker-missing",
		"tracker-history-missing",
		"status-unavailable",
		"server-unreachable",
		"auth-rejected",
		"partial-tracker",
		"no-new-turns",
	];
	for (const reason of reasons) {
		const unverified = formatRecoveryWarning({
			reason,
			cid: "c_abc",
			baseUrl: "http://127.0.0.1:8787",
			detail: "stream finished early",
			verifiedFinished: false,
		});
		assert.doesNotMatch(unverified, /\bfinished\b/i, `reason=${reason} must never claim finished when unverified`);
		assert.match(unverified, /could not verify/i, `reason=${reason} must say could not verify when unverified`);
	}

	const verified = formatRecoveryWarning({
		reason: "chat-not-found",
		cid: "c_abc",
		verifiedFinished: true,
	});
	assert.match(verified, /finished/);
	assert.match(verified, /c_abc/);
});

test("status.ts recovery HTTP clients enforce query defaults, timeout clamping, auth, and failure kinds", async () => {
	assert.equal(clampWaitTimeoutSec(0), 0.1);
	assert.equal(clampWaitTimeoutSec(-5), 0.1);
	assert.equal(clampWaitTimeoutSec(undefined), 5);
	assert.equal(clampWaitTimeoutSec(Number.NaN), 5);
	assert.equal(clampWaitTimeoutSec(120), 30);
	assert.equal(clampWaitTimeoutSec(12.5), 12.5);

	assert.equal(isTrackedRequestActive(normalizeTrackedRequest({ id: "r1", state: "running" })), true);
	assert.equal(
		isTrackedRequestActive(normalizeTrackedRequest({ id: "r1", state: "running", effective_state: "stalled" })),
		true,
	);
	assert.equal(isTrackedRequestActive(normalizeTrackedRequest({ id: "r1", state: "done" })), false);
	assert.equal(isTrackedRequestActive(normalizeTrackedRequest({ id: "r1", state: "cancelled" })), false);

	const seenRequests = [];
	await withHttpServer(
		(req, res) => {
			seenRequests.push({ url: req.url, auth: req.headers.authorization });
			const url = new URL(req.url ?? "/", "http://127.0.0.1");
			if (url.pathname === "/v1/chats/c_ok") {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						cid: "c_ok",
						total_turns: 4,
						turns: [
							{ role: "assistant", text: "Turn 1", rid: "r_1", rcid: "rc_1", ordinal: 2 },
							{ role: "assistant", text: "Turn 2", thoughts: "step", rid: "r_2", rcid: "rc_2", ordinal: 4 },
						],
					}),
				);
				return;
			}
			if (url.pathname === "/v1/chats/c_unauth") {
				res.writeHead(401, { "Content-Type": "application/json" });
				res.end(JSON.stringify({ detail: "bad token" }));
				return;
			}
			if (url.pathname === "/v1/chats/c_502") {
				res.writeHead(502, { "Content-Type": "application/json" });
				res.end(JSON.stringify({ detail: "upstream down" }));
				return;
			}
			if (url.pathname === "/v1/requests/resolve") {
				if (url.searchParams.get("session_id") === "missing") {
					res.writeHead(404, { "Content-Type": "application/json" });
					res.end(JSON.stringify({ detail: "not found" }));
					return;
				}
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						request_id: "req-42",
						session_id: url.searchParams.get("session_id") ?? "",
						cid: "c_ok",
						state: "done",
						temporary: true,
					}),
				);
				return;
			}
			if (url.pathname === "/v1/requests/req-42") {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						request_id: "req-42",
						cid: "c_ok",
						state: "done",
						temporary: true,
						text: url.searchParams.get("include_output") === "true" ? "Detached output" : "",
						thoughts: "Detached thoughts",
						rid: "r_42",
					}),
				);
				return;
			}
			if (url.pathname === "/v1/requests/req-42/wait") {
				res.writeHead(200, { "Content-Type": "application/json" });
				res.end(
					JSON.stringify({
						settled: true,
						request: {
							request_id: "req-42",
							state: "done",
							text: `waited-${url.searchParams.get("timeout")}`,
						},
					}),
				);
				return;
			}
			res.writeHead(404).end();
		},
		async (baseUrl) => {
			const txRes = await fetchChatTranscript(baseUrl, "c_ok", { apiKey: "secret-k" });
			assert.equal(txRes.ok, true);
			assert.equal(txRes.transcript.totalTurns, 4);
			assert.equal(txRes.transcript.turns.length, 2);
			assert.equal(txRes.transcript.turns[1]?.thoughts, "step");
			assert.equal(seenRequests[0]?.url, "/v1/chats/c_ok?tail=20&role=assistant&limit=200");
			assert.equal(seenRequests[0]?.auth, "Bearer secret-k");

			const authFail = await fetchChatTranscript(baseUrl, "c_unauth", { apiKey: "unused" });
			assert.equal(authFail.ok, false);
			assert.equal(authFail.failureKind, "auth");
			assert.equal(seenRequests[1]?.auth, undefined);

			const upstreamFail = await fetchChatTranscript(baseUrl, "c_502");
			assert.equal(upstreamFail.ok, false);
			assert.equal(upstreamFail.failureKind, "upstream");

			const missingResolve = await resolveBackendRequest(baseUrl, { sessionId: "missing" });
			assert.equal(missingResolve.ok, false);
			assert.equal(missingResolve.failureKind, "not-found");

			const resolved = await resolveBackendRequest(baseUrl, { sessionId: "pi-gw-42" });
			assert.equal(resolved.ok, true);
			assert.equal(resolved.request.requestId, "req-42");
			assert.equal(resolved.request.temporary, true);

			const outRes = await fetchRequestOutput(baseUrl, "req-42");
			assert.equal(outRes.ok, true);
			assert.equal(outRes.request.text, "Detached output");

			const waitZero = await waitForRequest(baseUrl, "req-42", { timeoutSec: 0 });
			assert.equal(waitZero.ok, true);
			assert.equal(waitZero.settled, true);
			assert.equal(waitZero.request.text, "waited-0.1");

			const waitDefault = await waitForRequest(baseUrl, "req-42");
			assert.equal(waitDefault.ok, true);
			assert.equal(waitDefault.request.text, "waited-5");
		},
	);

	const deadUrl = await getUnusedPortUrl();
	const unreachable = await fetchChatTranscript(deadUrl, "c_dead", { timeoutMs: 500 });
	assert.equal(unreachable.ok, false);
	assert.equal(unreachable.failureKind, "unreachable");

	const insecure = await fetchChatTranscript("http://example.com:8787", "c_bad");
	assert.equal(insecure.ok, false);
	assert.equal(insecure.failureKind, "invalid");
});
