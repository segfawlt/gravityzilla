import type { ContentBlock } from "@agentclientprotocol/sdk/unstable";

import type { AcpSession, ToolView, Turn } from "./session.ts";

const ID_PREFIX_LIMIT = 40;

export function anchorFor(sessionId: string, turns: number, segment: number): string {
	return `${sessionId}/${turns}.${segment}`;
}

export function parseAnchor(anchor: string): { sessionId: string; turns: number } | undefined {
	const match = /^(.+)\/(\d+)\.\d+$/.exec(anchor);
	return match?.[1] && match[2] ? { sessionId: match[1], turns: Number(match[2]) } : undefined;
}

export class Conversation {
	readonly session: AcpSession;
	readonly accepts: { image: boolean; embeddedContext: boolean };
	readonly #idPrefix: string;
	#anchor: string | undefined;
	#segment = 0;
	#mirrored = 0;
	#toolIds = new Map<string, string>();

	constructor(session: AcpSession, accepts: Conversation["accepts"], anchor?: string) {
		this.session = session;
		this.accepts = accepts;
		this.#idPrefix = session.id.replace(/[^a-zA-Z0-9]/g, "").slice(0, ID_PREFIX_LIMIT);
		this.#anchor = anchor;
	}

	get anchor() {
		return this.#anchor;
	}

	startTurn(prompt: ContentBlock[]): Turn {
		this.#segment = 0;
		this.#toolIds.clear();
		return this.session.startTurn(prompt);
	}

	stamp(): string {
		this.#segment += 1;
		this.#anchor = anchorFor(this.session.id, this.session.turns, this.#segment);
		return this.#anchor;
	}

	mirror(tool: ToolView): string {
		this.#mirrored += 1;
		const id = `agy_${this.#idPrefix}_${this.session.turns}_${this.#mirrored}`;
		this.#toolIds.set(id, tool.id);
		return id;
	}

	watch(
		piToolId: string,
		signal: AbortSignal | undefined,
		onChange: (tool: ToolView) => void,
	): Promise<ToolView | undefined> {
		const id = this.#toolIds.get(piToolId);
		return id === undefined ? Promise.resolve(undefined) : this.session.watchTool(id, signal, onChange);
	}
}
