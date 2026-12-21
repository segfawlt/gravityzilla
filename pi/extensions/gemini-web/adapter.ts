import {
	type Api,
	type ApiStreamOptions,
	type AssistantMessage,
	type AssistantMessageEventStream,
	createAssistantMessageEventStream,
	getCurrentSystemPrompt,
	type Model,
	type SimpleStreamOptions,
	type TranscriptContext,
	type Usage,
} from "@earendil-works/pi-ai";
import { type GeminiWebConfig, resolveServerUrl } from "./config.ts";
import { parseAnchor, planTasksTurn, type TranscriptMessageLike } from "./session.ts";
import { type RequestMetaInfo, type StreamSink, type StreamStatusComment, streamGeminiWebTasks } from "./stream.ts";

type ContentBlock = AssistantMessage["content"][number];

interface OpenBlock {
	readonly kind: "text" | "thinking";
	readonly chunks: string[];
	joined: string | undefined;
}

function noUsage(): Usage {
	return {
		input: 0,
		output: 0,
		cacheRead: 0,
		cacheWrite: 0,
		totalTokens: 0,
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
	};
}

export class PiDraftSink implements StreamSink {
	readonly events = createAssistantMessageEventStream();
	#message: AssistantMessage;
	#open: OpenBlock | undefined;
	#closed = false;

	constructor(model: Model<Api>) {
		this.#message = {
			role: "assistant",
			api: model.api,
			provider: model.provider,
			model: model.id,
			timestamp: Date.now(),
			content: [],
			usage: noUsage(),
			stopReason: "pending",
		};
	}

	get message(): AssistantMessage {
		return this.#message;
	}

	begin(): void {
		this.events.push({ type: "start", partial: this.#message });
	}

	append(kind: "thinking" | "text", delta: string): void {
		if (!delta) return;
		if (this.#open?.kind !== kind) {
			this.#closeBlock();
			const open: OpenBlock = { kind, chunks: [], joined: undefined };
			const read = () => {
				open.joined ??= open.chunks.join("");
				return open.joined;
			};
			const block: ContentBlock =
				kind === "text"
					? {
							type: "text",
							get text() {
								return read();
							},
						}
					: {
							type: "thinking",
							get thinking() {
								return read();
							},
						};
			this.#open = open;
			this.#message.content.push(block);
			this.events.push({
				type: `${kind}_start`,
				contentIndex: this.#index,
				partial: this.#message,
			});
		}
		this.#open.chunks.push(delta);
		this.#open.joined = undefined;
		this.events.push({
			type: `${kind}_delta`,
			contentIndex: this.#index,
			delta,
			partial: this.#message,
		});
	}

	stamp(responseId: string): void {
		this.#update({ responseId });
	}

	finish(reason: "stop" | "length"): void {
		if (this.#closed) return;
		this.#closed = true;
		this.#closeBlock();
		this.#update({ stopReason: reason });
		this.events.push({ type: "done", reason, message: this.#message });
	}

	fail(reason: "aborted" | "error", errorMessage: string): void {
		if (this.#closed) return;
		this.#closed = true;
		this.#closeBlock();
		this.#update({ stopReason: reason, errorMessage });
		this.events.push({ type: "error", reason, error: this.#message });
	}

	end(): void {
		this.events.end();
	}

	#closeBlock(): void {
		const open = this.#open;
		if (!open) return;
		const content = open.joined ?? open.chunks.join("");
		const index = this.#index;
		this.#message.content[index] =
			open.kind === "text" ? { type: "text", text: content } : { type: "thinking", thinking: content };
		this.#open = undefined;
		const partial = this.#message;
		this.events.push({
			type: open.kind === "text" ? "text_end" : "thinking_end",
			contentIndex: index,
			content,
			partial,
		});
	}

	#update(patch: Partial<AssistantMessage>): void {
		this.#message = { ...this.#message, ...patch };
	}

	get #index(): number {
		return this.#message.content.length - 1;
	}
}

export interface TasksTurnStartInfo {
	sessionId: string;
	turn: number;
	configFingerprint: string;
	nextAnchor: string;
	baseUrl: string;
	apiKey?: string;
	modelId: string;
}

export interface TasksTurnEndInfo {
	sessionId: string;
	nextAnchor: string;
	outcome: "done" | "aborted" | "error";
	streamedText: string;
}

export interface TasksStreamAdapterDeps {
	getConfig: () => GeminiWebConfig;
	getFingerprint: () => string;
	getSeedSessionId?: (piSessionId?: string) => string | undefined;
	onTurnStart?: (info: TasksTurnStartInfo) => void;
	onRequestMeta?: (meta: RequestMetaInfo) => void;
	onStatusComment?: (comment: StreamStatusComment) => void;
	onThinkingDelta?: (delta: string) => void;
	onTextDelta?: (delta: string) => void;
	onTurnEnd?: (info: TasksTurnEndInfo) => void;
	getActiveAnchor?: () => { sessionId: string; turn?: number; configFingerprint?: string; cid?: string } | null;
}

export function createTasksStreamHandler(deps: TasksStreamAdapterDeps) {
	return <TApi extends Api>(
		model: Model<TApi>,
		context: TranscriptContext,
		options?: SimpleStreamOptions | ApiStreamOptions<TApi>,
	): AssistantMessageEventStream => {
		const baseSink = new PiDraftSink(model);
		const config = deps.getConfig();
		const fingerprint = deps.getFingerprint();
		const allowSystemPrompt =
			config.includeSystemPrompt || config.includeProjectContext || config.customPrompt.trim().length > 0;
		const systemPrompt = allowSystemPrompt ? getCurrentSystemPrompt(context.messages) : "";
		const plan = planTasksTurn({
			messages: context.messages as readonly TranscriptMessageLike[],
			piSessionId: options?.sessionId,
			seedSessionId: deps.getSeedSessionId?.(options?.sessionId),
			configFingerprint: fingerprint,
			systemPrompt,
			fallbackAnchor: deps.getActiveAnchor?.() ?? null,
		});
		const turn = parseAnchor(plan.nextAnchor)?.turn ?? 1;

		const onPayload = options?.onPayload;
		const onResponse = options?.onResponse;
		const onProviderStreamEvent = options?.onProviderStreamEvent;

		const textChunks: string[] = [];
		let outcome: TasksTurnEndInfo["outcome"] | undefined;
		const finalizeTurn = (nextOutcome: TasksTurnEndInfo["outcome"]) => {
			if (outcome !== undefined) return;
			outcome = nextOutcome;
			try {
				deps.onTurnEnd?.({
					sessionId: plan.sessionId,
					nextAnchor: plan.nextAnchor,
					outcome: nextOutcome,
					streamedText: textChunks.join(""),
				});
			} catch {}
		};

		const sink: StreamSink = {
			begin() {
				baseSink.begin();
			},
			append(kind, delta) {
				baseSink.append(kind, delta);
				if (delta) {
					if (kind === "text") {
						textChunks.push(delta);
					}
					try {
						if (kind === "thinking") deps.onThinkingDelta?.(delta);
						else deps.onTextDelta?.(delta);
					} catch {}
				}
			},
			stamp(responseId) {
				baseSink.stamp(responseId);
			},
			finish(reason) {
				baseSink.finish(reason);
				finalizeTurn("done");
			},
			fail(reason, message) {
				baseSink.fail(reason, message);
				finalizeTurn(reason === "aborted" ? "aborted" : "error");
			},
		};

		let baseUrl: string;
		try {
			baseUrl = resolveServerUrl(config);
		} catch (error) {
			sink.begin();
			sink.fail("error", error instanceof Error ? error.message : String(error));
			baseSink.end();
			return baseSink.events;
		}

		const apiKey = options?.apiKey ?? process.env.GEMINI_WEB_API_KEY;
		const timeoutMs = options?.timeoutMs ?? config.timeoutMs;

		try {
			deps.onTurnStart?.({
				sessionId: plan.sessionId,
				turn,
				configFingerprint: fingerprint,
				nextAnchor: plan.nextAnchor,
				baseUrl,
				apiKey,
				modelId: model.id,
			});
		} catch {}

		void streamGeminiWebTasks(
			{
				baseUrl,
				modelId: model.id,
				sessionId: plan.sessionId,
				nextAnchor: plan.nextAnchor,
				messages: plan.requestMessages,
				apiKey,
				headers: options?.headers,
				timeoutMs,
				signal: options?.signal,
				onPayload: onPayload ? (payload) => onPayload(payload, model) : undefined,
				onResponse: onResponse ? (resp) => onResponse(resp, model) : undefined,
				onStreamEvent: onProviderStreamEvent ? (data) => onProviderStreamEvent(data, model) : undefined,
				onRequestMeta: deps.onRequestMeta,
				onStatusComment: deps.onStatusComment,
			},
			sink,
		)
			.catch((error: unknown) => {
				sink.fail("error", error instanceof Error ? error.message : String(error));
			})
			.finally(() => {
				finalizeTurn("error");
				baseSink.end();
			});

		return baseSink.events;
	};
}
