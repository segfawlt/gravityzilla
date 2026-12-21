export const CANONICAL_EFFORTS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"] as const;

export type CanonicalEffort = (typeof CANONICAL_EFFORTS)[number];

export const PREFERRED_ANTIGRAVITY_ORDER: readonly string[] = [
	"gemini-4-hydrogen",
	"gemini-helium",
	"gemini-pro-orchestrator-neon",
	"gemini-pro-orchestrator",
	"gemini-pro-orchestrator-argon",
	"claude-opus-5-5",
	"claude-sonnet-5-5",
];

export const CLEAN_NAME_OVERRIDES: Readonly<Record<string, string>> = {
	default: "Auto",
	"gemini-4-hydrogen": "Gemini 4 Hydrogen",
	"gemini-helium": "Gemini Helium",
	"gemini-4-neon": "Gemini 4 Neon",
	"gemini-4-carbon": "Gemini 4 Carbon",
	"gemini-pro-orchestrator-neon": "Orchestrator (Neon)",
	"gemini-pro-orchestrator": "Orchestrator (Carbon)",
	"gemini-pro-orchestrator-argon": "Orchestrator (Argon)",
	"claude-opus-5-5": "Claude Opus 5.5",
	"claude-sonnet-5-5": "Claude Sonnet 5.5",
};

export interface ModelIdentityLike {
	provider?: string;
	id?: string;
	name?: string;
}

export function isAgyProvider(
	providerOrModel: string | Pick<ModelIdentityLike, "provider"> | null | undefined,
): boolean {
	if (!providerOrModel) return false;
	const provider = typeof providerOrModel === "string" ? providerOrModel : providerOrModel.provider;
	return provider === "antigravity";
}

export function cleanModelName(model: ModelIdentityLike | null | undefined): string {
	if (!model) return "no-model";
	const id = model.id ?? "";
	const override = id ? CLEAN_NAME_OVERRIDES[id] : undefined;
	if (isAgyProvider(model) && override) {
		return override;
	}
	const raw = (model.name || id || "").trim();
	const cleaned = raw
		.replace(/^~/, "")
		.replace(/^[a-z0-9_-]+\//i, "")
		.trim();
	return cleaned || id || "no-model";
}

export function isActiveQuotaGroup(groupKey: string, modelId: string): boolean {
	const clean = String(modelId ?? "")
		.replace(/^antigravity\//i, "")
		.trim();
	if (!clean) return false;
	const isThirdParty = /claude|gpt|opus|sonnet/i.test(clean);
	if (groupKey === "claude") return isThirdParty;
	if (groupKey === "gemini") return !isThirdParty;
	return false;
}

export function mapEffortToAgy(effort: string | undefined): string | undefined {
	if (!effort) return undefined;
	const clean = effort.trim().toLowerCase();
	if (!clean) return undefined;
	if (clean === "off") return "none";
	if (clean === "minimal") return "low";
	return clean;
}
