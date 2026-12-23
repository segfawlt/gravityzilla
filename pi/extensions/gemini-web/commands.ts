import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, isAbsolute, resolve } from "node:path";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { DEFAULT_SERVER_URL, normalizeBaseUrl } from "./config.ts";
import { DISCOVERY_TIMEOUT_MS } from "./models.ts";
import { isRecoveredGeminiWebMessage } from "./session.ts";

export interface RemoteChatItem {
	cid: string;
	title: string;
	account?: number;
	updatedAt?: string;
}

export interface FetchChatsResult {
	ok: boolean;
	chats: RemoteChatItem[];
	error?: string;
}

export type ParsedGwCommand =
	| { sub: "status" }
	| { sub: "sync" }
	| { sub: "chats" }
	| { sub: "open" }
	| { sub: "save"; pathArg: string }
	| { sub: "unknown"; raw: string };

export function parseGwCommandArgs(rawArgs: string | undefined): ParsedGwCommand {
	const trimmed = (rawArgs ?? "").trim();
	if (!trimmed) return { sub: "status" };
	const spaceIdx = trimmed.search(/\s/);
	const head = (spaceIdx === -1 ? trimmed : trimmed.slice(0, spaceIdx)).toLowerCase();
	const rest = spaceIdx === -1 ? "" : trimmed.slice(spaceIdx + 1).trim();
	if (head === "status") return { sub: "status" };
	if (head === "sync" || head === "reload") return { sub: "sync" };
	if (head === "chats") return { sub: "chats" };
	if (head === "open") return { sub: "open" };
	if (head === "save") return { sub: "save", pathArg: rest };
	return { sub: "unknown", raw: trimmed };
}

export function toGeminiWebUrl(cid: string, account?: number): string {
	const clean = cid.trim().replace(/^c_/, "");
	if (typeof account === "number" && Number.isFinite(account) && account > 0) {
		return `https://gemini.google.com/u/${Math.floor(account)}/app/${clean}`;
	}
	return `https://gemini.google.com/app/${clean}`;
}

export function defaultSaveFilename(cid: string | undefined, nowMs: number = Date.now()): string {
	const safeCid = (cid ?? "").trim().replace(/[^a-zA-Z0-9_-]/g, "");
	const suffix = safeCid || String(Math.floor(nowMs / 1000));
	return `gemini-web-${suffix}.md`;
}

export function resolveSavePath(
	cwd: string,
	rawPath: string | undefined,
	cid: string | undefined,
	nowMs: number = Date.now(),
): string {
	const trimmed = (rawPath ?? "").trim();
	if (!trimmed) {
		return resolve(cwd, defaultSaveFilename(cid, nowMs));
	}
	return isAbsolute(trimmed) ? trimmed : resolve(cwd, trimmed);
}

function extractText(content: unknown): string {
	if (typeof content === "string") return content;
	if (!Array.isArray(content)) return "";
	const parts: string[] = [];
	for (const block of content) {
		if (!block || typeof block !== "object") continue;
		const rec = block as Record<string, unknown>;
		if (rec.type === "text" && typeof rec.text === "string" && rec.text.length > 0) {
			parts.push(rec.text);
		}
	}
	return parts.join("\n");
}

export function extractLatestReplyText(entries: readonly unknown[]): string {
	for (let i = entries.length - 1; i >= 0; i--) {
		const entry = entries[i] as
			| {
					type?: string;
					customType?: string;
					content?: unknown;
					message?: {
						role?: string;
						customType?: string;
						content?: unknown;
					};
			  }
			| undefined;
		if (!entry) continue;
		if (entry.type === "custom_message" && entry.customType === "gemini-web:recovered") {
			const det = (entry as { details?: unknown }).details;
			if (
				det &&
				typeof det === "object" &&
				!Array.isArray(det) &&
				(det as Record<string, unknown>).role === "user"
			) {
				continue;
			}
			const text = extractText(entry.content).trim();
			if (text) return text;
			continue;
		}
		if (entry.type === "message" && entry.message) {
			const msg = entry.message;
			const isRec = isRecoveredGeminiWebMessage(msg as { role: string; customType?: string });
			if (isRec) {
				const det = (msg as { details?: unknown }).details;
				if (
					det &&
					typeof det === "object" &&
					!Array.isArray(det) &&
					(det as Record<string, unknown>).role === "user"
				) {
					continue;
				}
			}
			if (msg.role === "assistant" || isRec) {
				const text = extractText(msg.content).trim();
				if (text) return text;
			}
		}
	}
	return "";
}

function buildHeaders(apiKey?: string): Record<string, string> {
	const headers: Record<string, string> = { Accept: "application/json" };
	const trimmed = apiKey?.trim();
	if (trimmed && trimmed !== "unused") {
		headers.Authorization = `Bearer ${trimmed}`;
	}
	return headers;
}

export async function fetchRecentChats(
	baseUrl: string,
	options: {
		apiKey?: string;
		limit?: number;
		timeoutMs?: number;
		signal?: AbortSignal;
		fetchImpl?: typeof fetch;
	} = {},
): Promise<FetchChatsResult> {
	const fetchImpl = options.fetchImpl ?? fetch;
	const timeoutMs = options.timeoutMs ?? DISCOVERY_TIMEOUT_MS;
	const limit = options.limit ?? 50;
	try {
		const cleanBaseUrl = normalizeBaseUrl(baseUrl) || DEFAULT_SERVER_URL;
		const timeoutSignal = AbortSignal.timeout(timeoutMs);
		const signal = options.signal ? AbortSignal.any([options.signal, timeoutSignal]) : timeoutSignal;
		const res = await fetchImpl(
			`${cleanBaseUrl}/v1/chats?limit=${encodeURIComponent(String(limit))}&all_accounts=true`,
			{
				method: "GET",
				headers: buildHeaders(options.apiKey),
				redirect: "error",
				signal,
			},
		);
		if (!res.ok) {
			return { ok: false, chats: [], error: `HTTP ${res.status}` };
		}
		const payload = (await res.json()) as unknown;
		const rawList = Array.isArray(payload)
			? payload
			: payload && typeof payload === "object"
				? ((payload as Record<string, unknown>).chats ?? (payload as Record<string, unknown>).data ?? [])
				: [];
		const chats: RemoteChatItem[] = [];
		if (Array.isArray(rawList)) {
			for (const item of rawList) {
				if (!item || typeof item !== "object") continue;
				const rec = item as Record<string, unknown>;
				const cid = typeof rec.cid === "string" ? rec.cid.trim() : typeof rec.id === "string" ? rec.id.trim() : "";
				if (!cid) continue;
				const title =
					typeof rec.title === "string" && rec.title.trim()
						? rec.title.trim()
						: typeof rec.summary === "string" && rec.summary.trim()
							? rec.summary.trim()
							: cid;
				const updatedAt = typeof rec.updated_at === "string" ? rec.updated_at : undefined;
				const account =
					typeof rec.account === "number" && Number.isFinite(rec.account)
						? Math.max(0, Math.floor(rec.account))
						: undefined;
				chats.push({
					cid,
					title,
					...(account !== undefined ? { account } : {}),
					...(updatedAt ? { updatedAt } : {}),
				});
			}
		}
		return { ok: true, chats };
	} catch (error) {
		return { ok: false, chats: [], error: error instanceof Error ? error.message : String(error) };
	}
}

export function formatChatListSummary(chats: readonly RemoteChatItem[]): string {
	if (chats.length === 0) return "No recent Gemini Web chats found.";
	const lines = chats.map(
		(chat, idx) => `${idx + 1}. ${chat.title} (${chat.cid}) - ${toGeminiWebUrl(chat.cid, chat.account)}`,
	);
	return `Recent Gemini Web chats:\n${lines.join("\n")}`;
}

export interface RegisterGwCommandDeps {
	resolveAuth: (ctx: ExtensionContext) => Promise<{ baseUrl: string; apiKey?: string } | { error: string }>;
	runStatus: (ctx: ExtensionContext) => Promise<void>;
	runSync: (ctx: ExtensionContext) => Promise<void>;
	getActiveCid: (ctx: ExtensionContext) => string;
	getActiveAccount?: (ctx: ExtensionContext) => number | undefined;
	readBranchEntries: (ctx: ExtensionContext) => unknown[];
	notify: (ctx: ExtensionContext, msg: string, level: "info" | "warning" | "error") => void;
	onSelectChat?: (chat: RemoteChatItem, ctx: ExtensionContext) => Promise<void> | void;
}

export function registerGwCommand(pi: ExtensionAPI, deps: RegisterGwCommandDeps): void {
	pi.registerCommand("gw", {
		description: "Gemini Web viewer commands (/gw [status | sync | chats | open | save [path]])",
		handler: async (args, ctx) => {
			const parsed = parseGwCommandArgs(args);
			if (parsed.sub === "unknown") {
				deps.notify(
					ctx,
					`Unknown /gw subcommand "${parsed.raw}". Use: /gw [status | sync | chats | open | save [path]]`,
					"warning",
				);
				return;
			}
			if (parsed.sub === "status") {
				await deps.runStatus(ctx);
				return;
			}
			if (parsed.sub === "sync") {
				await deps.runSync(ctx);
				return;
			}
			if (parsed.sub === "open") {
				const cid = deps.getActiveCid(ctx).trim();
				if (!cid) {
					deps.notify(ctx, "No active Gemini Web chat ID found on this branch.", "info");
					return;
				}
				deps.notify(ctx, `Gemini Web chat URL: ${toGeminiWebUrl(cid, deps.getActiveAccount?.(ctx))}`, "info");
				return;
			}
			if (parsed.sub === "save") {
				const text = extractLatestReplyText(deps.readBranchEntries(ctx));
				if (!text) {
					deps.notify(ctx, "No Gemini Web assistant reply found to save on this branch.", "info");
					return;
				}
				const cid = deps.getActiveCid(ctx).trim() || undefined;
				const targetPath = resolveSavePath(ctx.cwd, parsed.pathArg, cid);
				try {
					mkdirSync(dirname(targetPath), { recursive: true });
					writeFileSync(targetPath, text, "utf8");
					deps.notify(ctx, `Saved Gemini Web reply to ${targetPath}`, "info");
				} catch (err) {
					deps.notify(ctx, `Failed to save reply: ${err instanceof Error ? err.message : String(err)}`, "error");
				}
				return;
			}

			const auth = await deps.resolveAuth(ctx);
			if ("error" in auth) {
				deps.notify(ctx, auth.error, "warning");
				return;
			}
			const result = await fetchRecentChats(auth.baseUrl, { apiKey: auth.apiKey, limit: 50 });
			if (!result.ok) {
				deps.notify(ctx, `Failed to list Gemini Web chats: ${result.error ?? "unknown error"}`, "warning");
				return;
			}
			if (result.chats.length === 0) {
				deps.notify(ctx, "No recent Gemini Web chats found.", "info");
				return;
			}

			if (ctx.hasUI && typeof ctx.ui?.select === "function") {
				const multiAccount = new Set(result.chats.map((c) => c.account ?? 0)).size > 1;
				const labels = result.chats.map((chat) =>
					multiAccount ? `${chat.title} [/u/${chat.account ?? 0}] (${chat.cid})` : `${chat.title} (${chat.cid})`,
				);
				const picked = await ctx.ui.select("Gemini Web Chats", labels);
				if (!picked) return;
				const idx = labels.indexOf(picked);
				const chosen = idx >= 0 ? result.chats[idx] : undefined;
				if (!chosen) return;
				const url = toGeminiWebUrl(chosen.cid, chosen.account);
				await deps.onSelectChat?.(chosen, ctx);
				deps.notify(ctx, `Selected Gemini Web chat ${chosen.cid}: ${url}`, "info");
				return;
			}

			deps.notify(ctx, formatChatListSummary(result.chats), "info");
		},
	});
}
