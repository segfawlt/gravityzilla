import { execFile } from "node:child_process";
import { closeSync, existsSync, openSync, readFileSync, readSync, statSync } from "node:fs";
import { open, stat, unlink } from "node:fs/promises";
import { join } from "node:path";
import { promisify } from "node:util";
import { resolveAgyBinary, trashOrUnlink } from "../_shared/bins.ts";
import { getPiAgyConfigPath, readPiAgyConfig, updatePiAgySection, writeFileAtomicSecure } from "../_shared/config.ts";
import { type GeminiWebDeleteMeta, getGeminiWebChatBridge, isAgyUuidCid } from "../_shared/gemini-web-bridge.ts";
import { extractSessionTailMeta, normalizeSessionPath } from "./progress.ts";

export { normalizeSessionPath };

const execFileAsync = promisify(execFile);

export const ARCHIVE_FILE_NAME = "session-mux-archive.json";

const RAW_SAFE_CID_RE = /^[a-z0-9_-]{4,128}$/i;
const CID_REF_TAIL_BYTES = 262_144;
const CID_REF_CONCURRENCY = 8;

export interface DeleteSessionOptions {
	sessionFile: string;
	otherSessionFiles: readonly string[];
	cid?: string | null;
	title?: string;
	trashFn?: (filePath: string) => Promise<{ ok: boolean; error?: string }>;
	unlinkFn?: (filePath: string) => Promise<void>;
	cleanAgyFn?: (cid: string) => Promise<{ ok: boolean; notFound?: boolean; error?: string }>;
}

export interface DeleteSessionResult {
	ok: boolean;
	method?: "trash" | "unlink" | "missing";
	agyStatus: "deleted" | "skipped-shared" | "skipped-no-cid" | "skipped-non-agy-cid" | "not-found" | "failed";
	agyError?: string;
	error?: string;
}

export function readArchivedSessions(agentDir: string): Set<string> {
	const out = new Set<string>();
	// Non-destructive legacy fallback: prefer pi-agy.json sessionMux.archivedSessions when present, else legacy file.
	if (existsSync(getPiAgyConfigPath(agentDir))) {
		try {
			const cfg = readPiAgyConfig(agentDir);
			for (const item of cfg.sessionMux.archivedSessions) {
				const normalized = normalizeSessionPath(item);
				if (normalized) out.add(normalized);
			}
			if (out.size > 0) return out;
		} catch {}
	}

	try {
		const raw = readFileSync(join(agentDir, ARCHIVE_FILE_NAME), "utf8");
		const parsed = JSON.parse(raw) as unknown;
		if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
			return new Set();
		}
		const list = (parsed as { archivedSessions?: unknown }).archivedSessions;
		if (!Array.isArray(list)) {
			return new Set();
		}
		for (const item of list) {
			if (typeof item !== "string") continue;
			const normalized = normalizeSessionPath(item);
			if (normalized) out.add(normalized);
		}
		return out;
	} catch (err) {
		const code = (err as NodeJS.ErrnoException | undefined)?.code;
		if (code === "ENOENT" || err instanceof SyntaxError) {
			return new Set();
		}
		throw err;
	}
}

export function writeArchivedSessions(agentDir: string, archived: Iterable<string>): void {
	const normalizedSet = new Set<string>();
	for (const entry of archived) {
		if (typeof entry !== "string") continue;
		const normalized = normalizeSessionPath(entry);
		if (normalized) normalizedSet.add(normalized);
	}
	const archivedSessions = [...normalizedSet].sort();
	const target = join(agentDir, ARCHIVE_FILE_NAME);
	writeFileAtomicSecure(target, `${JSON.stringify({ archivedSessions }, null, 2)}\n`);
	if (existsSync(getPiAgyConfigPath(agentDir))) {
		try {
			const cur = readPiAgyConfig(agentDir);
			updatePiAgySection(agentDir, "sessionMux", {
				...cur.sessionMux,
				archivedSessions,
			});
		} catch {}
	}
}

async function readTailContainsCid(filePath: string, needle: string): Promise<boolean> {
	try {
		const st = await stat(filePath);
		if (!st.isFile() || st.size <= 0) return false;
		const start = Math.max(0, st.size - CID_REF_TAIL_BYTES);
		const len = st.size - start;
		if (len <= 0) return false;
		const fh = await open(filePath, "r");
		try {
			const buf = Buffer.allocUnsafe(len);
			const { bytesRead } = await fh.read(buf, 0, len, start);
			const text = buf.toString("utf8", 0, bytesRead);
			return text.includes(needle);
		} finally {
			await fh.close();
		}
	} catch {
		return false;
	}
}

export async function isCidReferencedElsewhere(
	targetSessionFile: string,
	targetCid: string,
	otherSessionFiles: readonly string[],
): Promise<boolean> {
	if (!targetCid) return false;
	const normTarget = normalizeSessionPath(targetSessionFile);
	const needle = `"${targetCid}/`;
	const candidates = otherSessionFiles.filter((file) => {
		if (!file) return false;
		return normalizeSessionPath(file) !== normTarget;
	});
	if (candidates.length === 0) return false;

	let cursor = 0;
	let found = false;
	const workerCount = Math.min(CID_REF_CONCURRENCY, candidates.length);
	const workers = Array.from({ length: workerCount }, async () => {
		while (!found) {
			const idx = cursor++;
			if (idx >= candidates.length) return;
			const file = candidates[idx];
			if (!file) continue;
			if (await readTailContainsCid(file, needle)) {
				found = true;
				return;
			}
		}
	});
	await Promise.all(workers);
	return found;
}

async function defaultTrashFile(filePath: string): Promise<{ ok: boolean; error?: string }> {
	const res = await trashOrUnlink(filePath);
	return { ok: res.ok, error: res.error };
}

async function defaultCleanAgy(cid: string): Promise<{ ok: boolean; notFound?: boolean; error?: string }> {
	const bin = resolveAgyBinary({ choice: "cli" })?.command ?? "agy";
	try {
		await execFileAsync(bin, ["conversations", "clean", "--yes", cid], { timeout: 10_000 });
		return { ok: true };
	} catch (err) {
		const stderr =
			typeof (err as { stderr?: unknown })?.stderr === "string" ? (err as { stderr: string }).stderr.trim() : "";
		const stdout =
			typeof (err as { stdout?: unknown })?.stdout === "string" ? (err as { stdout: string }).stdout.trim() : "";
		const combined = `${stderr}\n${stdout}`.trim();
		if (/not found/i.test(combined)) {
			return { ok: true, notFound: true };
		}
		const firstLine = combined.split("\n").find(Boolean) || (err instanceof Error ? err.message : String(err));
		return { ok: false, error: firstLine };
	}
}

function parseAnchorSessionId(raw: unknown): string | null {
	if (typeof raw !== "string") return null;
	const pipe = raw.lastIndexOf("|");
	if (pipe <= 0) return null;
	const head = raw.slice(0, pipe);
	const slash = head.lastIndexOf("/");
	if (slash <= 0) return null;
	const sessionId = head.slice(0, slash).trim();
	return sessionId || null;
}

function extractPreDeleteGeminiWebMeta(sessionFile: string, explicitTitle?: string): GeminiWebDeleteMeta {
	const cleanedExplicit = (explicitTitle ?? "").trim();
	if (!sessionFile || !existsSync(sessionFile)) {
		return cleanedExplicit ? { title: cleanedExplicit } : {};
	}
	const sessionIds = new Set<string>();
	let fallbackTitle = "";
	let fd = -1;
	try {
		const size = statSync(sessionFile).size;
		const start = Math.max(0, size - CID_REF_TAIL_BYTES);
		const len = size - start;
		if (len <= 0) {
			return cleanedExplicit ? { title: cleanedExplicit } : {};
		}
		fd = openSync(sessionFile, "r");
		const buf = Buffer.allocUnsafe(len);
		const bytesRead = readSync(fd, buf, 0, len, start);
		const raw = buf.toString("utf8", 0, bytesRead);
		const tail = start > 0 && raw.includes("\n") ? raw.slice(raw.indexOf("\n") + 1) : raw;
		for (const line of tail.split("\n")) {
			const trimmed = line.trim();
			if (!trimmed.startsWith("{")) continue;
			let parsed: Record<string, unknown>;
			try {
				const val = JSON.parse(trimmed) as unknown;
				if (!val || typeof val !== "object" || Array.isArray(val)) continue;
				parsed = val as Record<string, unknown>;
			} catch {
				continue;
			}
			if (parsed.type === "session_info" && typeof parsed.name === "string" && parsed.name.trim()) {
				fallbackTitle = parsed.name.trim();
				continue;
			}
			if (
				parsed.type === "custom" &&
				(parsed.customType === "gemini-web:run" || parsed.customType === "gemini-web:web-binding")
			) {
				const data = parsed.data as { sessionId?: unknown } | undefined;
				if (typeof data?.sessionId === "string" && data.sessionId.trim()) {
					sessionIds.add(data.sessionId.trim());
				}
				continue;
			}
			const msg = parsed.message as
				| { provider?: unknown; responseId?: unknown; customType?: unknown; details?: unknown }
				| undefined;
			if (parsed.type === "message" && msg?.provider === "gemini-web") {
				const sid = parseAnchorSessionId(msg.responseId);
				if (sid) sessionIds.add(sid);
				continue;
			}
			if (parsed.customType === "gemini-web:recovered" || msg?.customType === "gemini-web:recovered") {
				const details = (parsed.details ?? msg?.details) as { anchor?: unknown; sessionId?: unknown } | undefined;
				const sid =
					parseAnchorSessionId(details?.anchor) ||
					(typeof details?.sessionId === "string" ? details.sessionId.trim() : "");
				if (sid) sessionIds.add(sid);
			}
		}
	} catch {
	} finally {
		if (fd >= 0) {
			try {
				closeSync(fd);
			} catch {}
		}
	}
	const title = cleanedExplicit || fallbackTitle;
	return {
		...(title ? { title } : {}),
		...(sessionIds.size > 0 ? { sessionIds: [...sessionIds] } : {}),
	};
}

export async function deleteSessionAndConversation(opts: DeleteSessionOptions): Promise<DeleteSessionResult> {
	// Resolve cid and shared-fork references before deleting the local file so realpath/tail metadata remain readable.
	const preDeleteGwMeta = extractPreDeleteGeminiWebMeta(opts.sessionFile, opts.title);
	const rawCid = opts.cid !== undefined ? opts.cid : extractSessionTailMeta(opts.sessionFile).cid;
	const safeCid = rawCid && RAW_SAFE_CID_RE.test(rawCid) && !rawCid.startsWith("-") ? rawCid : null;
	const isAgyCid = safeCid !== null && isAgyUuidCid(safeCid);
	const isShared = isAgyCid
		? await isCidReferencedElsewhere(opts.sessionFile, safeCid, opts.otherSessionFiles)
		: false;

	let method: "trash" | "unlink" | "missing";
	if (!existsSync(opts.sessionFile)) {
		method = "missing";
	} else {
		const trashFn = opts.trashFn ?? defaultTrashFile;
		let trashRes: { ok: boolean; error?: string };
		try {
			trashRes = await trashFn(opts.sessionFile);
		} catch (err) {
			trashRes = { ok: false, error: err instanceof Error ? err.message : String(err) };
		}

		if (trashRes.ok || !existsSync(opts.sessionFile)) {
			method = "trash";
		} else {
			const unlinkFn = opts.unlinkFn ?? ((filePath: string) => unlink(filePath));
			try {
				await unlinkFn(opts.sessionFile);
				method = "unlink";
			} catch (err) {
				const unlinkMsg = err instanceof Error ? err.message : String(err);
				const error = trashRes.error ? `${unlinkMsg} (trash: ${trashRes.error})` : unlinkMsg;
				return { ok: false, agyStatus: "skipped-no-cid", error };
			}
		}
	}

	try {
		await getGeminiWebChatBridge()?.onLocalSessionDeleted(opts.sessionFile, preDeleteGwMeta);
	} catch {}

	if (!safeCid) {
		return { ok: true, method, agyStatus: "skipped-no-cid" };
	}

	if (!isAgyCid) {
		return { ok: true, method, agyStatus: "skipped-non-agy-cid" };
	}

	if (isShared) {
		return { ok: true, method, agyStatus: "skipped-shared" };
	}

	const cleanAgyFn = opts.cleanAgyFn ?? defaultCleanAgy;
	try {
		const agyRes = await cleanAgyFn(safeCid);
		if (!agyRes.ok) {
			return { ok: true, method, agyStatus: "failed", agyError: agyRes.error };
		}
		return { ok: true, method, agyStatus: agyRes.notFound ? "not-found" : "deleted" };
	} catch (err) {
		return {
			ok: true,
			method,
			agyStatus: "failed",
			agyError: err instanceof Error ? err.message : String(err),
		};
	}
}
