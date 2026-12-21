import type { Model } from "@earendil-works/pi-ai";
import { DEFAULT_SERVER_URL, normalizeBaseUrl } from "./config.ts";

export const PROVIDER = "gemini-web";
export const API = "gemini-web-tasks";
export const DISCOVERY_TIMEOUT_MS = 4_000;

export type GeminiWebModel = Model<typeof API>;

const CONTEXT_WINDOW = 0;
const MAX_OUTPUT_TOKENS = 65_536;

const DEFAULT_FALLBACK_SPECS: ReadonlyArray<{ id: string; name: string }> = [
	{ id: "carbon:tasks", name: "Gemini 4 Carbon (Tasks)" },
	{ id: "neon:tasks", name: "Gemini 4 Neon (Tasks)" },
	{ id: "helium:tasks", name: "Gemini Helium (Tasks)" },
];

const SLUG_LABELS: Record<string, string> = {
	carbon: "Gemini 4 Carbon",
	neon: "Gemini 4 Neon",
	helium: "Gemini Helium",
	"4-hydrogen": "Gemini 4 Hydrogen",
	auto: "Gemini Auto",
};

export function makeTasksModel(id: string, name: string, baseUrl: string): GeminiWebModel {
	return {
		id,
		name,
		provider: PROVIDER,
		api: API,
		baseUrl: normalizeBaseUrl(baseUrl) || DEFAULT_SERVER_URL,
		reasoning: false,
		input: ["text"],
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
		contextWindow: CONTEXT_WINDOW,
		maxTokens: MAX_OUTPUT_TOKENS,
	};
}

export function buildFallbackTasksModels(baseUrl: string = DEFAULT_SERVER_URL): GeminiWebModel[] {
	return DEFAULT_FALLBACK_SPECS.map((spec) => makeTasksModel(spec.id, spec.name, baseUrl));
}

export const FALLBACK_TASKS_MODELS: readonly GeminiWebModel[] = buildFallbackTasksModels(DEFAULT_SERVER_URL);

function formatTasksDisplayName(id: string, rawDisplayName: unknown): string {
	const cleanId = id.trim();
	const slug = cleanId.endsWith(":tasks") ? cleanId.slice(0, -6) : cleanId;
	const raw = typeof rawDisplayName === "string" ? rawDisplayName.trim() : "";
	let base = raw || SLUG_LABELS[slug] || slug;
	base = base.replace(/\s*\(tasks\)\s*$/i, "").trim();
	if (/^h[eê]-?li$/i.test(base)) {
		base = "Helium";
	}
	return `${base} (Tasks)`;
}

function extractLiveTasksModels(payload: unknown, baseUrl: string): GeminiWebModel[] {
	if (!payload || typeof payload !== "object") return [];
	const data = (payload as Record<string, unknown>).data;
	if (!Array.isArray(data)) return [];

	const models: GeminiWebModel[] = [];
	const seen = new Set<string>();
	for (const item of data) {
		if (!item || typeof item !== "object") continue;
		const entry = item as Record<string, unknown>;
		const id = typeof entry.id === "string" ? entry.id.trim() : "";
		if (!id?.endsWith(":tasks") || seen.has(id)) continue;
		seen.add(id);
		models.push(makeTasksModel(id, formatTasksDisplayName(id, entry.display_name ?? entry.name), baseUrl));
	}
	return models;
}

export function parseTasksModelsResponse(payload: unknown, baseUrl: string = DEFAULT_SERVER_URL): GeminiWebModel[] {
	const models = extractLiveTasksModels(payload, baseUrl);
	return models.length > 0 ? models : buildFallbackTasksModels(baseUrl);
}

export interface FetchCatalogOptions {
	apiKey?: string;
	signal?: AbortSignal;
	timeoutMs?: number;
	fetchImpl?: typeof fetch;
}

export interface FetchModelsResult {
	models: GeminiWebModel[];
	live: boolean;
	error?: string;
}

export interface ServerHealthResult {
	ok: boolean;
	status?: number;
	data?: Record<string, unknown>;
	error?: string;
}

function buildHeaders(apiKey?: string): Record<string, string> {
	const headers: Record<string, string> = { Accept: "application/json" };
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

async function readErrorSnippet(res: Response): Promise<string> {
	try {
		const text = (await res.text()).trim();
		if (!text) return `HTTP ${res.status}`;
		try {
			const parsed = JSON.parse(text) as Record<string, unknown>;
			if (typeof parsed.detail === "string" && parsed.detail.trim()) {
				return `HTTP ${res.status}: ${parsed.detail.trim()}`;
			}
		} catch {}
		return `HTTP ${res.status}: ${text.slice(0, 200)}`;
	} catch {
		return `HTTP ${res.status}`;
	}
}

export function formatHealthSummary(health: ServerHealthResult, modelNames: string): string {
	const acct = health.data?.default_account;
	const hasEmail = typeof health.data?.email === "string" && health.data.email.trim().length > 0;
	const acctLabel =
		acct !== undefined ? `account /u/${acct}${hasEmail ? " (signed in)" : ""}` : hasEmail ? "signed in" : "healthy";
	return `Server OK (${acctLabel}). Models: ${modelNames}`;
}

export async function fetchTasksModels(baseUrl: string, options: FetchCatalogOptions = {}): Promise<FetchModelsResult> {
	const fetchImpl = options.fetchImpl ?? fetch;
	const timeoutMs = options.timeoutMs ?? DISCOVERY_TIMEOUT_MS;

	let cleanBaseUrl = DEFAULT_SERVER_URL;
	try {
		cleanBaseUrl = normalizeBaseUrl(baseUrl) || DEFAULT_SERVER_URL;
		const res = await fetchImpl(`${cleanBaseUrl}/v1/models`, {
			method: "GET",
			headers: buildHeaders(options.apiKey),
			redirect: "error",
			signal: combineSignal(options.signal, timeoutMs),
		});
		if (!res.ok) {
			return {
				models: buildFallbackTasksModels(cleanBaseUrl),
				live: false,
				error: await readErrorSnippet(res),
			};
		}
		const json = (await res.json()) as unknown;
		const liveModels = extractLiveTasksModels(json, cleanBaseUrl);
		if (liveModels.length === 0) {
			return {
				models: buildFallbackTasksModels(cleanBaseUrl),
				live: false,
				error: "Server returned no :tasks models.",
			};
		}
		return {
			models: liveModels,
			live: true,
		};
	} catch (error) {
		return {
			models: buildFallbackTasksModels(cleanBaseUrl),
			live: false,
			error: error instanceof Error ? error.message : String(error),
		};
	}
}

export async function fetchServerHealth(
	baseUrl: string,
	options: FetchCatalogOptions = {},
): Promise<ServerHealthResult> {
	const fetchImpl = options.fetchImpl ?? fetch;
	const timeoutMs = options.timeoutMs ?? DISCOVERY_TIMEOUT_MS;

	try {
		const cleanBaseUrl = normalizeBaseUrl(baseUrl) || DEFAULT_SERVER_URL;
		const res = await fetchImpl(`${cleanBaseUrl}/health`, {
			method: "GET",
			headers: buildHeaders(options.apiKey),
			redirect: "error",
			signal: combineSignal(options.signal, timeoutMs),
		});
		const text = await res.text();
		let parsed: Record<string, unknown> | undefined;
		try {
			const json = JSON.parse(text) as unknown;
			if (json && typeof json === "object" && !Array.isArray(json)) {
				parsed = json as Record<string, unknown>;
			}
		} catch {}

		if (!res.ok) {
			const detail = typeof parsed?.detail === "string" ? parsed.detail : text.trim().slice(0, 200);
			return {
				ok: false,
				status: res.status,
				data: parsed,
				error: detail ? `HTTP ${res.status}: ${detail}` : `HTTP ${res.status}`,
			};
		}

		return {
			ok: true,
			status: res.status,
			data: parsed,
		};
	} catch (error) {
		return {
			ok: false,
			error: error instanceof Error ? error.message : String(error),
		};
	}
}
