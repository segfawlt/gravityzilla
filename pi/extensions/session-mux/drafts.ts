import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, realpathSync, unlinkSync } from "node:fs";
import { join, resolve, sep } from "node:path";
import { muxRuntimePaths } from "../_shared/bins.ts";
import { resolveDefaultAgentDir, writeFileAtomicSecure } from "../_shared/config.ts";
import { sanitizePaneId } from "./workspace.ts";

interface SessionDraftPayload {
	sessionFile: string;
	cwd: string;
	text: string;
	updatedAt: number;
}

interface PaneDraftPayload {
	paneId: string;
	sessionFile: string | null;
	cwd: string;
	text: string;
	updatedAt: number;
}

function normalizePath(targetPath: string): string {
	const trimmed = targetPath.trim();
	if (!trimmed) return "";
	try {
		return realpathSync(trimmed);
	} catch {
		return resolve(trimmed);
	}
}

function hashSessionKey(rawPath: string): string {
	return createHash("sha256").update(rawPath).digest("hex");
}

function getDraftsDir(agentDir?: string): string {
	return muxRuntimePaths(agentDir ?? resolveDefaultAgentDir()).draftsDir;
}

export function sessionDraftPath(draftsDir: string, sessionFile: string): string {
	return join(draftsDir, `session_${hashSessionKey(normalizePath(sessionFile))}.json`);
}

export function paneDraftPath(draftsDir: string, paneId: string): string {
	return join(draftsDir, `pane_${sanitizePaneId(paneId)}.json`);
}

function readJsonDraft(filePath: string): Record<string, unknown> | null {
	if (!filePath || !existsSync(filePath)) return null;
	try {
		const parsed = JSON.parse(readFileSync(filePath, "utf8")) as unknown;
		if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
		return parsed as Record<string, unknown>;
	} catch {
		return null;
	}
}

function unlinkQuiet(filePath: string): void {
	try {
		unlinkSync(filePath);
	} catch {}
}

export function clearEditorDraft(opts: { agentDir?: string; paneId?: string; sessionFile?: string }): void {
	const draftsDir = getDraftsDir(opts.agentDir);
	if (opts.paneId?.startsWith("%")) {
		unlinkQuiet(paneDraftPath(draftsDir, opts.paneId));
	}
	if (opts.sessionFile?.trim()) {
		const raw = opts.sessionFile.trim();
		const norm = normalizePath(raw);
		unlinkQuiet(join(draftsDir, `session_${hashSessionKey(raw)}.json`));
		if (norm && norm !== raw) {
			unlinkQuiet(join(draftsDir, `session_${hashSessionKey(norm)}.json`));
		}
		try {
			for (const name of readdirSync(draftsDir)) {
				if (!name.startsWith("pane_") || !name.endsWith(".json")) continue;
				const full = join(draftsDir, name);
				const data = readJsonDraft(full);
				const saved = typeof data?.sessionFile === "string" ? data.sessionFile.trim() : "";
				if (!saved) continue;
				if (saved === raw || saved === norm || normalizePath(saved) === norm) {
					unlinkQuiet(full);
				}
			}
		} catch {}
	}
}

export function writeEditorDraft(opts: {
	agentDir?: string;
	paneId?: string;
	sessionFile?: string;
	cwd: string;
	text: string;
}): void {
	if (opts.text.length === 0) {
		clearEditorDraft(opts);
		return;
	}
	const draftsDir = getDraftsDir(opts.agentDir);
	const updatedAt = Date.now();
	const cleanSessionFile = opts.sessionFile?.trim() || "";
	if (opts.paneId?.startsWith("%")) {
		const payload: PaneDraftPayload = {
			paneId: opts.paneId,
			sessionFile: cleanSessionFile || null,
			cwd: opts.cwd,
			text: opts.text,
			updatedAt,
		};
		writeFileAtomicSecure(paneDraftPath(draftsDir, opts.paneId), `${JSON.stringify(payload)}\n`);
	}
	if (cleanSessionFile) {
		const payload: SessionDraftPayload = {
			sessionFile: cleanSessionFile,
			cwd: opts.cwd,
			text: opts.text,
			updatedAt,
		};
		writeFileAtomicSecure(sessionDraftPath(draftsDir, cleanSessionFile), `${JSON.stringify(payload)}\n`);
	}
}

export function readSessionEditorDraft(opts: { agentDir?: string; sessionFile: string }): string | null {
	const cleanSessionFile = opts.sessionFile?.trim() || "";
	if (!cleanSessionFile) return null;
	const draftsDir = getDraftsDir(opts.agentDir);
	const data = readJsonDraft(sessionDraftPath(draftsDir, cleanSessionFile));
	if (data && typeof data.text === "string" && data.text.length > 0) {
		return data.text;
	}
	const rawData = readJsonDraft(join(draftsDir, `session_${hashSessionKey(cleanSessionFile)}.json`));
	if (rawData && typeof rawData.text === "string" && rawData.text.length > 0) {
		return rawData.text;
	}
	return null;
}

export function consumeRestoredEditorDraft(opts: {
	agentDir?: string;
	paneId?: string;
	sessionFile?: string;
	cwd: string;
	env?: NodeJS.ProcessEnv;
}): string | null {
	const env = opts.env ?? process.env;
	const handoffPath = env.PI_MUX_RESTORE_PANE_DRAFT?.trim();
	if (handoffPath) {
		delete env.PI_MUX_RESTORE_PANE_DRAFT;
		const draftsDir = getDraftsDir(opts.agentDir);
		const draftsPrefix = `${resolve(draftsDir)}${sep}`;
		const resolvedHandoff = resolve(handoffPath);
		if (resolvedHandoff.startsWith(draftsPrefix)) {
			const handoff = readJsonDraft(resolvedHandoff);
			unlinkQuiet(resolvedHandoff);
			if (handoff && typeof handoff.text === "string" && handoff.text.length > 0) {
				writeEditorDraft({
					agentDir: opts.agentDir,
					paneId: opts.paneId,
					sessionFile: opts.sessionFile,
					cwd: opts.cwd,
					text: handoff.text,
				});
				return handoff.text;
			}
		}
	}

	const cleanSessionFile = opts.sessionFile?.trim() || "";
	if (cleanSessionFile) {
		const sessionText = readSessionEditorDraft({ agentDir: opts.agentDir, sessionFile: cleanSessionFile });
		if (sessionText) {
			if (opts.paneId?.startsWith("%")) {
				const draftsDir = getDraftsDir(opts.agentDir);
				const payload: PaneDraftPayload = {
					paneId: opts.paneId,
					sessionFile: cleanSessionFile,
					cwd: opts.cwd,
					text: sessionText,
					updatedAt: Date.now(),
				};
				writeFileAtomicSecure(paneDraftPath(draftsDir, opts.paneId), `${JSON.stringify(payload)}\n`);
			}
			return sessionText;
		}
	}

	if (opts.paneId?.startsWith("%")) {
		const draftsDir = getDraftsDir(opts.agentDir);
		const paneData = readJsonDraft(paneDraftPath(draftsDir, opts.paneId));
		if (paneData && typeof paneData.text === "string" && paneData.text.length > 0) {
			const savedSession = typeof paneData.sessionFile === "string" ? paneData.sessionFile.trim() : "";
			const savedCwd = typeof paneData.cwd === "string" ? paneData.cwd : "";
			const matchesSession =
				Boolean(cleanSessionFile) &&
				Boolean(savedSession) &&
				(savedSession === cleanSessionFile || normalizePath(savedSession) === normalizePath(cleanSessionFile));
			const matchesBlank =
				!cleanSessionFile &&
				!savedSession &&
				Boolean(savedCwd) &&
				normalizePath(savedCwd) === normalizePath(opts.cwd);
			if (matchesSession || matchesBlank) {
				return paneData.text;
			}
		}
	}

	return null;
}
