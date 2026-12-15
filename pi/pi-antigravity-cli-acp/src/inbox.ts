import type { ContentBlock, SessionUpdate } from "@agentclientprotocol/sdk/unstable";

const EARLY_UPDATE_LIMIT = 64;
const EARLY_SESSION_LIMIT = 16;

export interface Exchange {
	readonly user: string;
	readonly agent: string;
}

interface MutableExchange {
	user: string;
	agent: string;
}

interface MutableReplay {
	turns: number;
	userSpeaking: boolean;
	readonly exchanges: MutableExchange[] | undefined;
}

export interface Replay {
	readonly turns: number;
	readonly userSpeaking: boolean;
	readonly exchanges: readonly Exchange[] | undefined;
}

function chunkText(content: ContentBlock): string {
	return content.type === "text" ? content.text : "";
}

const AGENT_TURN: ReadonlySet<string> = new Set([
	"agent_message_chunk",
	"agent_thought_chunk",
	"tool_call",
	"tool_call_update",
	"plan",
	"plan_update",
	"plan_removed",
]);

function isReplayOnly(update: SessionUpdate): boolean {
	return update.sessionUpdate === "user_message_chunk" || AGENT_TURN.has(update.sessionUpdate);
}

function recordReplay(replay: MutableReplay, update: SessionUpdate) {
	if (update.sessionUpdate === "user_message_chunk") {
		if (!replay.userSpeaking) {
			replay.turns += 1;
			replay.userSpeaking = true;
			replay.exchanges?.push({ user: "", agent: "" });
		}
		const last = replay.exchanges?.at(-1);
		if (last) last.user += chunkText(update.content);
		return;
	}
	if (update.sessionUpdate === "agent_message_chunk") {
		const last = replay.exchanges?.at(-1);
		if (last) last.agent += chunkText(update.content);
	}
	if (AGENT_TURN.has(update.sessionUpdate)) replay.userSpeaking = false;
}

export class Inbox {
	#early = new Map<string, SessionUpdate[]>();
	#replays = new Map<string, MutableReplay>();

	startReplay(sessionId: string, keepText: boolean) {
		this.#early.delete(sessionId);
		this.#replays.set(sessionId, { turns: 0, userSpeaking: false, exchanges: keepText ? [] : undefined });
	}

	isReplaying(sessionId: string): boolean {
		return this.#replays.has(sessionId);
	}

	endReplay(sessionId: string): Replay | undefined {
		const replay = this.#replays.get(sessionId);
		this.#replays.delete(sessionId);
		if (!replay) return undefined;
		return {
			turns: replay.turns,
			userSpeaking: replay.userSpeaking,
			exchanges: replay.exchanges?.map(({ user, agent }) => ({ user, agent })),
		};
	}

	hold(sessionId: string, update: SessionUpdate) {
		const replay = this.#replays.get(sessionId);
		if (replay) {
			recordReplay(replay, update);
			if (isReplayOnly(update)) return;
		}
		const held = this.#early.get(sessionId) ?? [];
		if (held.length >= EARLY_UPDATE_LIMIT) return;
		held.push(update);
		this.#early.delete(sessionId);
		this.#early.set(sessionId, held);
		if (this.#early.size > EARLY_SESSION_LIMIT) {
			const oldest = this.#early.keys().next().value;
			if (oldest !== undefined) this.#early.delete(oldest);
		}
	}

	take(sessionId: string): readonly SessionUpdate[] {
		const held = this.#early.get(sessionId) ?? [];
		this.#early.delete(sessionId);
		return held;
	}
}
