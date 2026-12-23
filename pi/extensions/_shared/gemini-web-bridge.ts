export const GEMINI_WEB_CHAT_BRIDGE_SYMBOL = Symbol.for("pi.extensions.geminiWebChatBridge.v1");

const AGY_UUID_CID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export interface GeminiWebChatSummary {
	readonly cid: string;
	readonly title: string;
	readonly account: number;
	readonly model: string;
	readonly timestamp: number;
	readonly isPinned: boolean;
	readonly inProgress: boolean;
	readonly source: string;
	readonly webUrl: string;
	readonly materializedSessionFile?: string;
}

export interface GeminiWebChatListOptions {
	readonly account?: number;
	readonly allAccounts?: boolean;
	readonly query?: string;
	readonly refresh?: boolean;
	readonly limit?: number;
	readonly signal?: AbortSignal;
}

export interface GeminiWebChatListResult {
	readonly items: readonly GeminiWebChatSummary[];
	readonly accounts: readonly number[];
	readonly errorsByAccount: Readonly<Record<string, string>>;
	readonly fromCache: boolean;
}

export interface GeminiWebMaterializeOptions {
	readonly cid: string;
	readonly account: number;
	readonly targetCwd: string;
	readonly title?: string;
	readonly signal?: AbortSignal;
}

export interface GeminiWebMaterializeResult {
	readonly sessionFile: string;
	readonly cwd: string;
	readonly sessionId: string;
	readonly title: string;
	readonly created: boolean;
	readonly appendedTurns: number;
	readonly inProgress: boolean;
}

export interface GeminiWebDeleteMeta {
	readonly title?: string;
	readonly sessionIds?: readonly string[];
}

export interface GeminiWebChatBridge {
	listChats(opts?: GeminiWebChatListOptions): Promise<GeminiWebChatListResult>;
	openOrMaterializeChat(opts: GeminiWebMaterializeOptions): Promise<GeminiWebMaterializeResult>;
	onLocalSessionDeleted(sessionFile: string, meta?: GeminiWebDeleteMeta): Promise<void>;
}

export function isAgyUuidCid(cid: string | null | undefined): cid is string {
	return typeof cid === "string" && AGY_UUID_CID_RE.test(cid);
}

function getBridgeSlot(): Record<symbol, unknown> {
	return globalThis as Record<symbol, unknown>;
}

function isGeminiWebChatBridge(value: unknown): value is GeminiWebChatBridge {
	if (!value || typeof value !== "object" || Array.isArray(value)) {
		return false;
	}
	const candidate = value as Partial<Record<keyof GeminiWebChatBridge, unknown>>;
	return (
		typeof candidate.listChats === "function" &&
		typeof candidate.openOrMaterializeChat === "function" &&
		typeof candidate.onLocalSessionDeleted === "function"
	);
}

export function registerGeminiWebChatBridge(bridge: GeminiWebChatBridge): () => void {
	const slot = getBridgeSlot();
	slot[GEMINI_WEB_CHAT_BRIDGE_SYMBOL] = bridge;
	let unregistered = false;
	return () => {
		if (unregistered) return;
		unregistered = true;
		if (slot[GEMINI_WEB_CHAT_BRIDGE_SYMBOL] === bridge) {
			delete slot[GEMINI_WEB_CHAT_BRIDGE_SYMBOL];
		}
	};
}

export function getGeminiWebChatBridge(): GeminiWebChatBridge | null {
	const raw = getBridgeSlot()[GEMINI_WEB_CHAT_BRIDGE_SYMBOL];
	return isGeminiWebChatBridge(raw) ? raw : null;
}

export function resetGeminiWebChatBridge(): void {
	delete getBridgeSlot()[GEMINI_WEB_CHAT_BRIDGE_SYMBOL];
}
