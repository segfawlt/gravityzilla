import { closeSync, existsSync, openSync, readdirSync, readSync, realpathSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const ID_RE = /^[0-9a-f-]{8,64}$/i;
const BOUNDED_HEAD_BYTES = 2048;

export function parseAcpAnchor(responseId: unknown): string | null {
	if (typeof responseId !== "string" || !responseId) return null;
	const match = /^(.+)\/(\d+)\.\d+$/.exec(responseId);
	const id = match?.[1]?.trim();
	if (!id || !ID_RE.test(id)) return null;
	return id;
}

export function resolveCidFromBranch(branch: readonly unknown[]): string | null {
	if (!Array.isArray(branch)) return null;
	for (let i = branch.length - 1; i >= 0; i--) {
		const entry = branch[i] as {
			type?: unknown;
			message?: { role?: unknown; provider?: unknown; responseId?: unknown };
		} | null;
		if (entry?.type !== "message") continue;
		const msg = entry.message;
		if (msg?.role !== "assistant") continue;
		if (msg.provider && msg.provider !== "antigravity") continue;
		const cid = parseAcpAnchor(msg.responseId);
		if (cid) return cid;
	}
	return null;
}

function normDir(p: string): string {
	try {
		return realpathSync(p);
	} catch {
		return p;
	}
}

function readBoundedHead(filePath: string, maxBytes = BOUNDED_HEAD_BYTES): string {
	const fd = openSync(filePath, "r");
	try {
		const buf = Buffer.allocUnsafe(maxBytes);
		const n = readSync(fd, buf, 0, maxBytes, 0);
		return buf.toString("utf8", 0, n);
	} finally {
		closeSync(fd);
	}
}

function isMarginWorkerBrain(brainDir: string): boolean {
	try {
		const tp = join(brainDir, ".system_generated", "logs", "transcript.jsonl");
		if (!existsSync(tp)) return false;
		const stat = statSync(tp);
		if (stat.size === 0) return false;
		const head = readBoundedHead(tp, Math.min(stat.size, BOUNDED_HEAD_BYTES));
		return head.includes("[Margin Topics Worker]") || head.includes("[Margin Outcome Worker]");
	} catch {
		return false;
	}
}

/**
 * Bounded 2,048-byte check whether a brain directory belongs to an ephemeral Margin worker.
 */
export function isEphemeralBrain(brainDir: string): boolean {
	try {
		const tp = join(brainDir, ".system_generated", "logs", "transcript.jsonl");
		if (!existsSync(tp)) return true;
		const stat = statSync(tp);
		if (stat.size === 0) return true;
		return isMarginWorkerBrain(brainDir);
	} catch {
		return true;
	}
}

function listBrainParentDirs(appDataDirs: readonly string[], cache: Map<string, string[]>): Map<string, string[]> {
	for (const d of appDataDirs) {
		if (cache.has(d)) continue;
		const brainRoot = join(d, "brain");
		if (!existsSync(brainRoot)) {
			cache.set(d, []);
			continue;
		}
		try {
			const parents: string[] = [];
			for (const entry of readdirSync(brainRoot)) {
				const subDir = join(brainRoot, entry, ".system_generated", "subagents");
				if (existsSync(subDir)) parents.push(subDir);
			}
			cache.set(d, parents);
		} catch {
			cache.set(d, []);
		}
	}
	return cache;
}

export function isSubagentBrain(
	cid: string,
	appDataDirs: readonly string[],
	brainDir?: string,
	subagentDirCache?: Map<string, string[]>,
): boolean {
	if (!cid || !ID_RE.test(cid)) return false;
	const cache = listBrainParentDirs(appDataDirs, subagentDirCache ?? new Map<string, string[]>());
	for (const parents of cache.values()) {
		for (const subDir of parents) {
			if (existsSync(join(subDir, `${cid}.json`))) return true;
		}
	}
	if (brainDir) {
		try {
			const tp = join(brainDir, ".system_generated", "logs", "transcript.jsonl");
			if (existsSync(tp)) {
				const stat = statSync(tp);
				if (stat.size > 0) {
					const head = readBoundedHead(tp, Math.min(stat.size, BOUNDED_HEAD_BYTES));
					if (head.includes("[AGY_INTERNAL_WORKER]")) return true;
				}
			}
		} catch {
			// ignore unreadable transcript
		}
	}
	return false;
}

export interface ResolveTurn1CidOptions {
	home?: string;
	minEpochSec?: number;
	appDataDirs?: string[];
}

/**
 * Resolve Turn-1 Antigravity conversation ID before the first assistant message settles.
 * Pre-filters watchdog session JSONs by `mtimeMs` and uses bounded 2,048-byte `readSync`.
 */
export function resolveTurn1CidFallback(
	cwd: string,
	turnStartMs: number,
	opts?: ResolveTurn1CidOptions,
): string | null {
	const home = opts?.home ?? homedir();
	const targetCwd = cwd ? normDir(cwd) : "";
	const minEpochSec = opts?.minEpochSec ?? Math.floor(turnStartMs / 1000) - 5;
	const minMtimeMs = Math.max(0, minEpochSec * 1000 - 10_000);
	const dirs = opts?.appDataDirs?.length ? opts.appDataDirs : [join(home, ".gemini", "antigravity-cli")];
	const subagentDirCache = new Map<string, string[]>();

	// 1. Watchdog sessions/*.json (pre-filtered by mtimeMs, bounded 2KB read)
	const sessDir = join(home, ".agents", "watchdog", "sessions");
	if (existsSync(sessDir)) {
		let bestCid: string | null = null;
		let bestEpoch = -1;
		try {
			for (const file of readdirSync(sessDir)) {
				if (!file.endsWith(".json")) continue;
				const cid = file.slice(0, -5);
				if (!ID_RE.test(cid)) continue;
				const fullPath = join(sessDir, file);
				try {
					const st = statSync(fullPath);
					if (!st.isFile() || st.size === 0 || st.mtimeMs < minMtimeMs) continue;
					const raw = readBoundedHead(fullPath, Math.min(st.size, BOUNDED_HEAD_BYTES));
					const data = JSON.parse(raw) as {
						turn_started_epoch?: unknown;
						last_step?: { ts?: unknown };
						cwd?: unknown;
						is_subagent?: unknown;
						parent_cid?: unknown;
						role?: unknown;
						last_user_input?: unknown;
					};
					const epoch = Number(data?.turn_started_epoch || data?.last_step?.ts || 0);
					if (epoch < minEpochSec) continue;
					if (targetCwd && typeof data?.cwd === "string" && data.cwd) {
						if (normDir(data.cwd) !== targetCwd) continue;
					}
					if (data?.is_subagent === true) continue;
					if (typeof data?.parent_cid === "string" && data.parent_cid.trim().length > 0) continue;
					if (typeof data?.role === "string" && data.role.trim().length > 0) continue;
					if (typeof data?.last_user_input === "string") {
						const lead = data.last_user_input.trimStart();
						if (
							lead.startsWith("[AGY_INTERNAL_WORKER]") ||
							lead.startsWith("[Margin Topics Worker]") ||
							lead.startsWith("[Margin Outcome Worker]")
						) {
							continue;
						}
					}
					let existingBrainDir: string | undefined;
					for (const d of dirs) {
						const candidate = join(d, "brain", cid);
						if (existsSync(candidate)) {
							existingBrainDir = candidate;
							break;
						}
					}
					if (existingBrainDir && isMarginWorkerBrain(existingBrainDir)) continue;
					if (isSubagentBrain(cid, dirs, existingBrainDir, subagentDirCache)) continue;
					if (epoch > bestEpoch) {
						bestEpoch = epoch;
						bestCid = cid;
					}
				} catch {
					// ignore malformed or oversized session json
				}
			}
		} catch {
			// ignore readdir error
		}
		if (bestCid) return bestCid;
	}

	// 2. Fallback: newest brain dir modified after turnStartMs - 2s
	let bestCid: string | null = null;
	let bestMtime = turnStartMs > 0 ? turnStartMs - 2000 : 0;
	for (const d of dirs) {
		const brainRoot = join(d, "brain");
		if (!existsSync(brainRoot)) continue;
		try {
			for (const entry of readdirSync(brainRoot)) {
				if (!UUID_RE.test(entry)) continue;
				const brainDir = join(brainRoot, entry);
				const tp = join(brainDir, ".system_generated", "logs", "transcript.jsonl");
				try {
					const st = statSync(tp);
					if (st.mtimeMs < bestMtime) continue;
					if (isEphemeralBrain(brainDir)) continue;
					if (isSubagentBrain(entry, dirs, brainDir, subagentDirCache)) continue;
					bestMtime = st.mtimeMs;
					bestCid = entry;
				} catch {
					// ignore missing transcript
				}
			}
		} catch {
			// ignore readdir error
		}
	}

	return bestCid;
}
