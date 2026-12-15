import {
	type AssistantMessage,
	createAssistantMessageEventStream,
	type Model,
	type Usage,
} from "@earendil-works/pi-ai";

import type { ToolView } from "./session.ts";
import { TOOL_NAME, toolArguments } from "./tool.ts";

export function noUsage(): Usage {
	return {
		input: 0,
		output: 0,
		cacheRead: 0,
		cacheWrite: 0,
		totalTokens: 0,
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
	};
}

type Content = AssistantMessage["content"][number];

interface OpenBlock {
	readonly kind: "text" | "thinking";
	readonly chunks: string[];
	joined: string | undefined;
}

export class Draft {
	readonly events = createAssistantMessageEventStream();
	#message: AssistantMessage;
	#open: OpenBlock | undefined;

	constructor(model: Model<string>) {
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

	update(patch: Partial<AssistantMessage>) {
		this.#message = { ...this.#message, ...patch };
	}

	append(kind: "text" | "thinking", delta: string) {
		if (this.#open?.kind !== kind) {
			this.close();
			const open: OpenBlock = { kind, chunks: [], joined: undefined };
			const read = () => {
				open.joined ??= open.chunks.join("");
				return open.joined;
			};
			const block: Content =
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

	close() {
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

	begin() {
		this.events.push({ type: "start", partial: this.#message });
	}

	finish(reason: "stop" | "length" | "toolUse") {
		this.close();
		this.update({ stopReason: reason });
		this.events.push({ type: "done", reason, message: this.#message });
	}

	fail(reason: "aborted" | "error", errorMessage: string) {
		this.close();
		this.update({ stopReason: reason, errorMessage });
		this.events.push({ type: "error", reason, error: this.#message });
	}

	call(id: string, tool: ToolView) {
		this.close();
		const toolCall = {
			type: "toolCall" as const,
			id,
			name: TOOL_NAME,
			arguments: toolArguments(tool),
		};
		this.#add(toolCall);
		const partial = this.#message;
		this.events.push({ type: "toolcall_start", contentIndex: this.#index, partial });
		this.events.push({ type: "toolcall_end", contentIndex: this.#index, toolCall, partial });
	}

	#add(block: Content) {
		this.#message.content.push(block);
	}

	get #index() {
		return this.#message.content.length - 1;
	}
}
