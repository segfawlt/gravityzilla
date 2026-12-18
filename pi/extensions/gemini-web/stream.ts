import { DEFAULT_SERVER_URL, DEFAULT_TIMEOUT_MS, normalizeBaseUrl } from "./config.ts";
import type { OpenAIChatMessage } from "./session.ts";

export interface StreamSink {
	begin(): void;
	append(kind: "thinking" | "text", delta: string): void;
	stamp(responseId: string): void;
	finish(reason: "stop" | "length"): void;
	fail(reason: "aborted" | "error", message: string): void;
}

export interface StreamStatusComment {
	kind: "stream-open" | "keep-alive" | "status";
	cid?: string;
	requestId?: string;
	sessionId?: string;
	phase?: string;
	account?: number;
}

export interface RequestMetaInfo {
	requestId?: string;
	cid?: string;
	sessionId?: string;
}

export interface StreamTasksRequest {
	baseUrl: string;
	modelId: string;
	sessionId: string;
	nextAnchor: string;
	messages: OpenAIChatMessage[];
	apiKey?: string;
	headers?: Record<string, string | null | undefined>;
	timeoutMs?: number;
	signal?: AbortSignal;
	fetchImpl?: typeof fetch;
	onPayload?: (payload: Record<string, unknown>) => unknown | Promise<unknown>;
	onResponse?: (response: { status: number; headers: Record<string, string> }) => unknown | Promise<unknown>;
	onStreamEvent?: (data: unknown) => unknown | Promise<unknown>;
	onRequestMeta?: (meta: RequestMetaInfo) => void;
	onStatusComment?: (comment: StreamStatusComment) => void;
}

function headersToRecord(headers: Headers): Record<string, string> {
	const out: Record<string, string> = {};
	headers.forEach((value, key) => {
		out[key] = value;
	});
	return out;
}

function buildRequestHeaders(
	apiKey: string | undefined,
	extra: Record<string, string | null | undefined> | undefined,
): Record<string, string> {
	const headers: Record<string, string> = {
		"Content-Type": "application/json",
		Accept: "text/event-stream",
		"X-Detach-On-Disconnect": "1",
	};
	const trimmedKey = apiKey?.trim();
	if (trimmedKey && trimmedKey !== "unused") {
		headers.Authorization = `Bearer ${trimmedKey}`;
	}
	if (extra) {
		for (const [key, value] of Object.entries(extra)) {
			for (const existing of Object.keys(headers)) {
				if (existing.toLowerCase() === key.toLowerCase()) {
					delete headers[existing];
				}
			}
			if (value !== null && value !== undefined) {
				headers[key] = value;
			}
		}
	}
	return headers;
}

function extractResponseMeta(headers: Headers): RequestMetaInfo | undefined {
	const requestId = headers.get("x-request-id")?.trim() || headers.get("x-active-request-id")?.trim() || undefined;
	const cid = headers.get("x-active-cid")?.trim() || headers.get("x-cid")?.trim() || undefined;
	const sessionId = headers.get("x-session-id")?.trim() || undefined;
	if (!requestId && !cid && !sessionId) return undefined;
	return {
		...(requestId ? { requestId } : {}),
		...(cid ? { cid } : {}),
		...(sessionId ? { sessionId } : {}),
	};
}

function extractDetail(bodyText: string): string {
	const trimmed = bodyText.trim();
	if (!trimmed) return "";
	try {
		const parsed = JSON.parse(trimmed) as Record<string, unknown>;
		if (typeof parsed.detail === "string" && parsed.detail.trim()) {
			return parsed.detail.trim();
		}
		if (typeof parsed.error === "string" && parsed.error.trim()) {
			return parsed.error.trim();
		}
		if (parsed.error && typeof parsed.error === "object") {
			const nested = (parsed.error as Record<string, unknown>).message;
			if (typeof nested === "string" && nested.trim()) {
				return nested.trim();
			}
		}
	} catch {}
	return trimmed.slice(0, 300);
}

export function formatHttpError(status: number, headers: Headers, bodyText: string, baseUrl: string): string {
	const detail = extractDetail(bodyText);
	if (status === 409) {
		const reqId = headers.get("x-active-request-id")?.trim();
		const activeCid = headers.get("x-active-cid")?.trim();
		const parts = [detail || "A Gemini Web generation is already in progress for this session."];
		if (reqId) {
			parts.push(`Wait or cancel via 'geminiweb2api jobs wait ${reqId}' or 'geminiweb2api jobs cancel ${reqId}'.`);
		}
		if (activeCid) {
			parts.push(`(cid=${activeCid})`);
		}
		return parts.join(" ");
	}
	if (status === 503) {
		const base = detail || "Gemini Web backend is unavailable (503).";
		return `${base} Check browser bridge / account health with 'geminiweb2api doctor' or /gemini-web-config.`;
	}
	if (status === 401 || status === 403) {
		return detail
			? `Gemini Web auth rejected (${status}): ${detail}. Check GEMINI_WEB_API_KEY or cookies.`
			: `Gemini Web auth rejected (${status}). Check GEMINI_WEB_API_KEY or cookies.`;
	}
	if (status === 502) {
		return detail ? `Gemini Web upstream error (502): ${detail}` : `Gemini Web upstream error (502) at ${baseUrl}.`;
	}
	return detail ? `Gemini Web HTTP ${status}: ${detail}` : `Gemini Web HTTP ${status} from ${baseUrl}.`;
}

function isConnectionError(error: unknown): boolean {
	if (!error || typeof error !== "object") return false;
	const err = error as { message?: string; cause?: { code?: string } };
	const code = err.cause?.code;
	if (code === "ECONNREFUSED" || code === "ENOTFOUND" || code === "ECONNRESET") {
		return true;
	}
	const msg = (err.message ?? "").toLowerCase();
	return (
		msg.includes("econnrefused") ||
		msg.includes("fetch failed") ||
		msg.includes("failed to fetch") ||
		msg.includes("unable to connect")
	);
}

function parseSseErrorComment(line: string): string {
	const raw = line.slice(": error".length).trim();
	if (!raw) return "Unknown Gemini Web stream error.";
	try {
		const parsed = JSON.parse(raw) as Record<string, unknown>;
		if (typeof parsed.error === "string" && parsed.error.trim()) {
			return parsed.error.trim();
		}
	} catch {}
	return raw;
}

const STATUS_COMMENT_PREFIXES: ReadonlyArray<readonly [StreamStatusComment["kind"], string]> = [
	["stream-open", ": stream-open "],
	["keep-alive", ": keep-alive "],
	["status", ": status "],
];

function parseSseStatusComment(line: string): StreamStatusComment | undefined {
	for (const [kind, prefix] of STATUS_COMMENT_PREFIXES) {
		if (!line.startsWith(prefix)) continue;
		const raw = line.slice(prefix.length).trim();
		if (!raw) return undefined;
		try {
			const parsed = JSON.parse(raw) as Record<string, unknown>;
			if (!parsed || typeof parsed !== "object") return undefined;
			const out: StreamStatusComment = { kind };
			if (typeof parsed.cid === "string" && parsed.cid.trim()) out.cid = parsed.cid.trim();
			const reqId = parsed.request_id ?? parsed.req_id;
			if (typeof reqId === "string" && reqId.trim()) out.requestId = reqId.trim();
			if (typeof parsed.session_id === "string" && parsed.session_id.trim()) {
				out.sessionId = parsed.session_id.trim();
			}
			if (typeof parsed.phase === "string" && parsed.phase.trim()) out.phase = parsed.phase.trim();
			if (typeof parsed.account === "number" && Number.isFinite(parsed.account)) out.account = parsed.account;
			return out;
		} catch {
			return undefined;
		}
	}
	return undefined;
}

export async function streamGeminiWebTasks(req: StreamTasksRequest, sink: StreamSink): Promise<void> {
	const fetchImpl = req.fetchImpl ?? fetch;
	const timeoutMs = req.timeoutMs ?? DEFAULT_TIMEOUT_MS;
	const timeoutController = new AbortController();
	const timer = setTimeout(() => timeoutController.abort(), timeoutMs);
	timer.unref?.();

	const combinedSignal = req.signal
		? AbortSignal.any([req.signal, timeoutController.signal])
		: timeoutController.signal;

	let reader: ReadableStreamDefaultReader<Uint8Array> | undefined;
	let began = false;
	let cleanBaseUrl = DEFAULT_SERVER_URL;

	const failSafely = (reason: "aborted" | "error", message: string) => {
		if (!began) {
			began = true;
			sink.begin();
		}
		sink.fail(reason, message);
	};

	try {
		cleanBaseUrl = normalizeBaseUrl(req.baseUrl) || DEFAULT_SERVER_URL;
		if (req.signal?.aborted) {
			failSafely("aborted", "Request cancelled.");
			return;
		}

		let payload: Record<string, unknown> = {
			model: req.modelId,
			stream: true,
			session_id: req.sessionId,
			messages: req.messages,
		};
		if (req.onPayload) {
			const nextPayload = await req.onPayload(payload);
			if (nextPayload !== undefined && nextPayload !== null && typeof nextPayload === "object") {
				payload = nextPayload as Record<string, unknown>;
			}
		}

		const res = await fetchImpl(`${cleanBaseUrl}/v1/chat/completions`, {
			method: "POST",
			headers: buildRequestHeaders(req.apiKey, req.headers),
			body: JSON.stringify(payload),
			redirect: "error",
			signal: combinedSignal,
		});

		const responseMeta = extractResponseMeta(res.headers);
		if (responseMeta) {
			try {
				req.onRequestMeta?.(responseMeta);
			} catch {}
		}

		const responseHeaders = headersToRecord(res.headers);
		if (!res.ok) {
			const bodyText = await res.text().catch(() => "");
			await req.onResponse?.({ status: res.status, headers: responseHeaders });
			failSafely("error", formatHttpError(res.status, res.headers, bodyText, cleanBaseUrl));
			return;
		}

		await req.onResponse?.({ status: res.status, headers: responseHeaders });
		if (!res.body) {
			failSafely("error", "Gemini Web server returned an empty stream body.");
			return;
		}

		began = true;
		sink.begin();

		reader = res.body.getReader();
		const decoder = new TextDecoder("utf-8");
		let buffer = "";
		let doneSeen = false;
		let finishReasonSeen = false;
		let stopReason: "stop" | "length" = "stop";

		const handleLine = async (rawLine: string): Promise<"continue" | "done" | "error"> => {
			const line = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
			if (!line) return "continue";
			if (line.startsWith(":")) {
				if (line === ": error" || line.startsWith(": error ")) {
					const errMsg = parseSseErrorComment(line);
					sink.fail("error", `Gemini Web error: ${errMsg}`);
					return "error";
				}
				const statusComment = parseSseStatusComment(line);
				if (statusComment) {
					if (
						(statusComment.kind === "stream-open" || statusComment.kind === "status") &&
						(statusComment.requestId || statusComment.cid || statusComment.sessionId)
					) {
						try {
							req.onRequestMeta?.({
								...(statusComment.requestId ? { requestId: statusComment.requestId } : {}),
								...(statusComment.cid ? { cid: statusComment.cid } : {}),
								...(statusComment.sessionId ? { sessionId: statusComment.sessionId } : {}),
							});
						} catch {}
					}
					try {
						req.onStatusComment?.(statusComment);
					} catch {}
				}
				return "continue";
			}
			if (!line.startsWith("data:")) {
				return "continue";
			}
			const dataStr = line.slice(5).trimStart();
			if (!dataStr) return "continue";
			if (dataStr === "[DONE]") {
				doneSeen = true;
				return "done";
			}

			let parsed: unknown;
			try {
				parsed = JSON.parse(dataStr);
			} catch {
				return "continue";
			}
			await req.onStreamEvent?.(parsed);

			if (!parsed || typeof parsed !== "object") return "continue";
			const parsedObj = parsed as Record<string, unknown>;
			if (parsedObj.error !== undefined && parsedObj.error !== null) {
				const errDetail = extractDetail(dataStr) || "Unknown Gemini Web stream error.";
				sink.fail("error", `Gemini Web error: ${errDetail}`);
				return "error";
			}
			const choices = parsedObj.choices;
			const first = Array.isArray(choices) ? (choices[0] as Record<string, unknown> | undefined) : undefined;
			if (!first) return "continue";

			const delta = first.delta as Record<string, unknown> | undefined;
			if (delta && typeof delta === "object") {
				if (typeof delta.reasoning_content === "string" && delta.reasoning_content.length > 0) {
					sink.append("thinking", delta.reasoning_content);
				}
				if (typeof delta.content === "string" && delta.content.length > 0) {
					sink.append("text", delta.content);
				}
			}

			const finishReason = first.finish_reason;
			if (typeof finishReason === "string" && finishReason) {
				finishReasonSeen = true;
				stopReason = finishReason === "length" ? "length" : "stop";
			}
			return "continue";
		};

		while (true) {
			const { value, done } = await reader.read();
			if (done) break;
			buffer += decoder.decode(value, { stream: true });

			let cursor = 0;
			let newlineIdx = buffer.indexOf("\n", cursor);
			while (newlineIdx !== -1) {
				const line = buffer.slice(cursor, newlineIdx);
				cursor = newlineIdx + 1;
				const status = await handleLine(line);
				if (status === "error") {
					await reader.cancel().catch(() => {});
					return;
				}
				if (status === "done") {
					await reader.cancel().catch(() => {});
					break;
				}
				newlineIdx = buffer.indexOf("\n", cursor);
			}
			if (cursor > 0) {
				buffer = buffer.slice(cursor);
			}
			if (doneSeen) break;
		}

		if (!doneSeen) {
			buffer += decoder.decode();
			if (buffer.length > 0) {
				const status = await handleLine(buffer);
				if (status === "error") {
					await reader.cancel().catch(() => {});
					return;
				}
			}
		}

		if (req.signal?.aborted) {
			sink.fail("aborted", "Request cancelled.");
			return;
		}
		if (timeoutController.signal.aborted) {
			sink.fail("error", `Gemini Web Tasks request timed out after ${Math.round(timeoutMs / 1000)}s.`);
			return;
		}
		if (!doneSeen && !finishReasonSeen) {
			sink.fail("error", "Gemini Web stream ended unexpectedly before completion.");
			return;
		}

		sink.stamp(req.nextAnchor);
		sink.finish(stopReason);
	} catch (error) {
		await reader?.cancel().catch(() => {});
		if (req.signal?.aborted) {
			failSafely("aborted", "Request cancelled.");
			return;
		}
		if (timeoutController.signal.aborted) {
			failSafely("error", `Gemini Web Tasks request timed out after ${Math.round(timeoutMs / 1000)}s.`);
			return;
		}
		if (isConnectionError(error)) {
			failSafely(
				"error",
				`Cannot reach geminiweb2api at ${cleanBaseUrl}. Start it with 'geminiweb2api serve' or 'geminiweb2api'.`,
			);
			return;
		}
		failSafely("error", error instanceof Error ? error.message : String(error));
	} finally {
		clearTimeout(timer);
	}
}
