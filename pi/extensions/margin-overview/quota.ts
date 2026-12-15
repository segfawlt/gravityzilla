import { spawn } from "node:child_process";
import { resolveAgyBinary } from "../_shared/bins.ts";
import { isActiveQuotaGroup } from "../_shared/models.ts";

export { isActiveQuotaGroup };

export const QUOTA_POLL_MS = 10 * 60_000;
export const QUOTA_TIMEOUT_MS = 15_000;
const MAX_QUOTA_BUFFER_BYTES = 256 * 1024;
const MAX_STDERR_BYTES = 16 * 1024;
const KILL_GRACE_MS = 1500;

export interface QuotaBucket {
	id: string;
	window: "5h" | "weekly" | string;
	pct: number;
	resetAtMs: number | null;
}

export interface QuotaGroup {
	key: string;
	name: string;
	shortName: string;
	buckets: QuotaBucket[];
}

export interface QuotaSnapshot {
	groups: QuotaGroup[];
	fetchedAtMs: number;
}

export type FetchQuotaFn = (signal?: AbortSignal) => Promise<QuotaSnapshot | null>;

function bucketPriority(window: string): number {
	if (window === "5h") return 0;
	if (window === "weekly") return 1;
	return 2;
}

function normalizeGroupIdentity(rawName: string): { key: string; shortName: string } {
	if (/gemini/i.test(rawName)) {
		return { key: "gemini", shortName: "Gemini" };
	}
	if (/claude|gpt|3p/i.test(rawName)) {
		return { key: "claude", shortName: "Claude" };
	}
	const trimmed = rawName.trim();
	return {
		key: trimmed.toLowerCase() || "quota",
		shortName: trimmed.slice(0, 8).trim() || "Quota",
	};
}

function normalizeWindow(rawWindow: unknown, id: string, name: string): string {
	const w = typeof rawWindow === "string" ? rawWindow.trim() : "";
	const combined = `${id} ${name}`;
	if (w === "5h" || /5h|five\s*hour/i.test(combined)) return "5h";
	if (w === "weekly" || /week/i.test(combined)) return "weekly";
	return w || id || "quota";
}

function parseResetTime(rawReset: unknown): number | null {
	if (typeof rawReset !== "string" || !rawReset) return null;
	const ms = Date.parse(rawReset);
	return Number.isFinite(ms) ? ms : null;
}

/** Parse `agy usage --json` output into normalized remaining-quota groups. */
export function parseAgyUsageJson(raw: string, nowMs = Date.now()): QuotaSnapshot | null {
	let parsed: unknown;
	try {
		parsed = JSON.parse(raw.trim());
	} catch {
		return null;
	}
	if (!parsed || typeof parsed !== "object") return null;
	const root = parsed as { status?: unknown; command?: { data?: { groups?: unknown } } };
	if (root.status !== "SUCCESS") return null;
	const rawGroups = root.command?.data?.groups;
	if (!Array.isArray(rawGroups)) return null;

	const groups: QuotaGroup[] = [];
	for (const g of rawGroups) {
		if (!g || typeof g !== "object") continue;
		const gRec = g as { name?: unknown; buckets?: unknown };
		const name = typeof gRec.name === "string" ? gRec.name.trim() : "";
		const { key, shortName } = normalizeGroupIdentity(name);
		const rawBuckets = Array.isArray(gRec.buckets) ? gRec.buckets : [];
		const buckets: QuotaBucket[] = [];

		for (const b of rawBuckets) {
			if (!b || typeof b !== "object") continue;
			const bRec = b as {
				remaining_fraction?: unknown;
				id?: unknown;
				name?: unknown;
				window?: unknown;
				reset_time?: unknown;
			};
			const frac = bRec.remaining_fraction;
			if (typeof frac !== "number" || !Number.isFinite(frac)) continue;
			const clamped = Math.min(1, Math.max(0, frac));
			const id = typeof bRec.id === "string" ? bRec.id : "";
			const bName = typeof bRec.name === "string" ? bRec.name : "";
			buckets.push({
				id,
				window: normalizeWindow(bRec.window, id, bName),
				pct: Math.round(clamped * 100),
				resetAtMs: parseResetTime(bRec.reset_time),
			});
		}

		if (buckets.length === 0) continue;
		buckets.sort((a, b) => bucketPriority(a.window) - bucketPriority(b.window));
		groups.push({ key, name: name || shortName, shortName, buckets });
	}

	if (groups.length === 0) return null;
	return { groups, fetchedAtMs: nowMs };
}

/** Format remaining time until quota reset, or empty string at 100%. */
export function formatQuotaReset(resetAtMs: number | null, pct: number, nowMs: number, compact: boolean): string {
	if (resetAtMs == null || pct >= 100) return "";
	const diffMs = resetAtMs - nowMs;
	if (diffMs <= 0) return "now";
	const totalMin = Math.max(1, Math.round(diffMs / 60_000));
	if (totalMin < 60) return `${totalMin}m`;
	const totalHours = Math.floor(totalMin / 60);
	const remMin = totalMin % 60;
	if (totalHours < 24) {
		return compact || remMin === 0 ? `${totalHours}h` : `${totalHours}h${remMin}m`;
	}
	const days = Math.floor(totalHours / 24);
	const remHours = totalHours % 24;
	return compact || remHours === 0 ? `${days}d` : `${days}d${remHours}h`;
}

function makeAbortError(): Error {
	const err = new Error("The operation was aborted");
	err.name = "AbortError";
	return err;
}

export function execAgyUsage(bin: string, signal?: AbortSignal, timeoutMs = QUOTA_TIMEOUT_MS): Promise<string> {
	return new Promise((resolve, reject) => {
		if (signal?.aborted) {
			reject(makeAbortError());
			return;
		}

		const detached = process.platform !== "win32";
		const child = spawn(bin, ["usage", "--json"], {
			stdio: ["ignore", "pipe", "pipe"],
			detached,
			windowsHide: true,
		});

		const stdoutChunks: Buffer[] = [];
		let stdoutBytes = 0;
		const stderrChunks: Buffer[] = [];
		let stderrBytes = 0;
		let settled = false;
		let exited = false;
		let timeoutTimer: ReturnType<typeof setTimeout> | null = null;
		let killTimer: ReturnType<typeof setTimeout> | null = null;

		const clearKillTimer = () => {
			if (killTimer) {
				clearTimeout(killTimer);
				killTimer = null;
			}
		};

		const clearTimersAndListeners = () => {
			if (timeoutTimer) {
				clearTimeout(timeoutTimer);
				timeoutTimer = null;
			}
			signal?.removeEventListener("abort", onAbort);
		};

		const killChild = (sig: NodeJS.Signals) => {
			if (detached && child.pid) {
				try {
					process.kill(-child.pid, sig);
					return;
				} catch {}
			}
			try {
				child.kill(sig);
			} catch {}
		};

		const terminateAndReject = (err: Error) => {
			if (settled) return;
			settled = true;
			clearTimersAndListeners();
			killChild("SIGTERM");
			if (!exited) {
				killTimer = setTimeout(() => {
					killTimer = null;
					if (!exited) killChild("SIGKILL");
				}, KILL_GRACE_MS);
				killTimer.unref?.();
			}
			reject(err);
		};

		const onAbort = () => {
			terminateAndReject(makeAbortError());
		};

		signal?.addEventListener("abort", onAbort, { once: true });

		if (timeoutMs > 0) {
			timeoutTimer = setTimeout(() => {
				terminateAndReject(new Error(`agy usage timed out after ${timeoutMs}ms`));
			}, timeoutMs);
			timeoutTimer.unref?.();
		}

		child.once("exit", () => {
			exited = true;
			clearKillTimer();
		});

		child.stdout.on("data", (chunk: Buffer | string) => {
			if (settled) return;
			const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
			stdoutBytes += buf.length;
			if (stdoutBytes > MAX_QUOTA_BUFFER_BYTES) {
				terminateAndReject(new Error("agy usage output exceeded maxBuffer"));
				return;
			}
			stdoutChunks.push(buf);
		});

		child.stderr.on("data", (chunk: Buffer | string) => {
			if (stderrBytes >= MAX_STDERR_BYTES) return;
			const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
			const remaining = MAX_STDERR_BYTES - stderrBytes;
			const slice = buf.length > remaining ? buf.subarray(0, remaining) : buf;
			stderrChunks.push(slice);
			stderrBytes += slice.length;
		});

		child.once("error", (err) => {
			if (settled) return;
			settled = true;
			clearTimersAndListeners();
			clearKillTimer();
			reject(err);
		});

		child.once("close", (code, sig) => {
			if (settled) return;
			settled = true;
			clearTimersAndListeners();
			clearKillTimer();
			if (code !== 0) {
				const stderrText = Buffer.concat(stderrChunks).toString("utf8").trim();
				reject(new Error(stderrText || (sig ? `agy exited with signal ${sig}` : `agy exited with code ${code}`)));
				return;
			}
			resolve(Buffer.concat(stdoutChunks).toString("utf8"));
		});
	});
}

function isAbortError(err: unknown, signal?: AbortSignal): boolean {
	if (signal?.aborted) return true;
	if (!err || typeof err !== "object") return false;
	const anyErr = err as { name?: string; code?: string };
	return anyErr.name === "AbortError" || anyErr.code === "ABORT_ERR";
}

/** Query live quota from `agy usage --json` resolved via `_shared/bins.ts`. */
export async function fetchAgyQuota(signal?: AbortSignal): Promise<QuotaSnapshot | null> {
	const resolved = resolveAgyBinary({ choice: "cli" });
	if (!resolved) return null;
	try {
		const stdout = await execAgyUsage(resolved.command, signal);
		return parseAgyUsageJson(stdout, Date.now());
	} catch (err) {
		if (isAbortError(err, signal)) throw err;
		throw err;
	}
}
