import { randomUUID } from "node:crypto";
import { mkdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";

import type { Api, Model, ThinkingLevel } from "@earendil-works/pi-ai";

import { isRecord } from "./guards.ts";
import type { AcpSession, AgentCommand, Choice } from "./session.ts";

export const PROVIDER = "antigravity";
export const API = "antigravity-acp";
export const AGENT_DEFAULT = "default";

interface CatalogModel {
	id: string;
	name: string;
	efforts: string[];
}

export interface Catalog {
	models: CatalogModel[];
	modes: Choice[];
	commands: readonly AgentCommand[];
	contextWindow: number;
}

const DEFAULT_CONTEXT_WINDOW = 1_048_576;
const MAX_OUTPUT_TOKENS = 65_536;

export const emptyCatalog: Catalog = {
	models: [],
	modes: [],
	commands: [],
	contextWindow: DEFAULT_CONTEXT_WINDOW,
};

const PI_LEVELS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"] as const;
type LevelMap = NonNullable<Model<Api>["thinkingLevelMap"]>;

const LEVELS = new Set<string>(PI_LEVELS);

function levelsByModel(variants: readonly string[]): ReadonlyMap<string, string[]> {
	const leveled = variants.flatMap((variant) => {
		const cut = variant.lastIndexOf("-");
		const level = variant.slice(cut + 1);
		return cut < 0 || !LEVELS.has(level) ? [] : [{ model: variant.slice(0, cut), level }];
	});
	const grouped = Map.groupBy(leveled, ({ model }) => model);
	return new Map([...grouped].map(([model, items]) => [model, items.map(({ level }) => level)]));
}

export function learn(catalog: Catalog, session: AcpSession): Catalog {
	const current = session.current("model");
	const efforts = session.choices("thought_level").map((c) => c.value);
	const known = new Map(catalog.models.map((m) => [m.id, m.efforts]));
	const listed = levelsByModel(session.variants);
	// The config options give levels for the selected model only. For the others, read them off the
	// per-level model ids when the agent lists those; otherwise keep what the catalog last knew for
	// that model, or assume the selected model's levels for one it has not seen.
	const others = (id: string) => (session.variants.length ? (listed.get(id) ?? []) : (known.get(id) ?? efforts));
	const models = session.choices("model").map((c) => ({
		id: c.value,
		name: c.name,
		efforts: c.value === current ? efforts : others(c.value),
	}));
	const modes = session.choices("mode");
	return {
		models: models.length ? models : catalog.models,
		modes: modes.length ? modes : catalog.modes,
		commands: session.commands ?? catalog.commands,
		contextWindow: session.usage?.size || catalog.contextWindow,
	};
}

export function piModels(catalog: Catalog): Model<typeof API>[] {
	const base = {
		provider: PROVIDER,
		api: API,
		baseUrl: "acp:antigravity",
		input: ["text" as const, "image" as const],
		contextWindow: catalog.contextWindow,
		maxTokens: MAX_OUTPUT_TOKENS,
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
	} satisfies Partial<Model<typeof API>>;
	return [
		{ ...base, id: AGENT_DEFAULT, name: "Antigravity (agent's current model)", reasoning: false },
		...catalog.models.map((model) => {
			const levels: LevelMap = Object.fromEntries(
				PI_LEVELS.map((level) => [level, model.efforts.includes(level) ? level : null]),
			);
			return model.efforts.length
				? { ...base, id: model.id, name: model.name, reasoning: true, thinkingLevelMap: levels }
				: { ...base, id: model.id, name: model.name, reasoning: false };
		}),
	];
}

export function effortFor(model: Model<string>, level: ThinkingLevel | undefined): string | undefined {
	return level === undefined ? undefined : (model.thinkingLevelMap?.[level] ?? undefined);
}

function optionalText(value: unknown): string | undefined {
	return typeof value === "string" ? value : undefined;
}

function parseModel(item: unknown): CatalogModel | undefined {
	if (!isRecord(item)) return undefined;
	const { id, name, efforts } = item;
	if (typeof id !== "string" || typeof name !== "string" || !Array.isArray(efforts)) return undefined;
	if (!efforts.every((entry): entry is string => typeof entry === "string")) return undefined;
	return { id, name, efforts: [...efforts] };
}

function parseMode(item: unknown): Choice | undefined {
	if (!isRecord(item)) return undefined;
	const { value, name, description } = item;
	if (typeof value !== "string" || typeof name !== "string") return undefined;
	return { value, name, description: optionalText(description) };
}

function parseCommand(item: unknown): AgentCommand | undefined {
	if (!isRecord(item)) return undefined;
	const { name, description, hint } = item;
	if (typeof name !== "string" || name.length === 0 || typeof description !== "string") return undefined;
	return { name, description, hint: optionalText(hint) };
}

function parseCatalog(raw: unknown): Catalog | undefined {
	if (!isRecord(raw)) return undefined;
	const { models: rawModels, modes: rawModes, commands: rawCommands, contextWindow: rawWindow } = raw;
	if (!Array.isArray(rawModels) || !Array.isArray(rawModes)) return undefined;
	const models: CatalogModel[] = [];
	for (const item of rawModels) {
		const model = parseModel(item);
		if (!model) return undefined;
		models.push(model);
	}
	const modes: Choice[] = [];
	for (const item of rawModes) {
		const mode = parseMode(item);
		if (!mode) return undefined;
		modes.push(mode);
	}
	const commands: AgentCommand[] = Array.isArray(rawCommands)
		? rawCommands.flatMap((item) => {
				const command = parseCommand(item);
				return command ? [command] : [];
			})
		: [];
	const contextWindow =
		typeof rawWindow === "number" && Number.isFinite(rawWindow) && rawWindow > 0 ? rawWindow : DEFAULT_CONTEXT_WINDOW;
	return { models, modes, commands, contextWindow };
}

export function readCatalogStrict(file: string): Catalog | undefined {
	try {
		return parseCatalog(JSON.parse(readFileSync(file, "utf8")));
	} catch {
		return undefined;
	}
}

export function readCatalog(file: string): Catalog {
	return readCatalogStrict(file) ?? emptyCatalog;
}

export function writeCatalog(file: string, catalog: Catalog) {
	const dir = dirname(file);
	mkdirSync(dir, { recursive: true });
	const temp = join(dir, `.${basename(file)}.${randomUUID()}.tmp`);
	try {
		writeFileSync(temp, `${JSON.stringify(catalog, null, 2)}\n`);
		renameSync(temp, file);
	} catch (error) {
		try {
			unlinkSync(temp);
		} catch {}
		throw error;
	}
}
