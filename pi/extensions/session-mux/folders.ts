import { existsSync, readdirSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import type { SessionInfo } from "@earendil-works/pi-coding-agent";
import type { SessionHeartbeat } from "./heartbeat.ts";
import { formatDisplayPath } from "./progress.ts";

export const DEFAULT_PROJECT_ROOT_NAMES = ["Projects", "projects", "code", "src", "work", "dev"] as const;
export const PROJECT_MARKERS = [
	"AGENTS.md",
	"CLAUDE.md",
	".git",
	"package.json",
	"pyproject.toml",
	"Cargo.toml",
	"go.mod",
] as const;

const MAX_CACHE_ENTRIES = 500;
const MARKER_TTL_MS = 5_000;
const DIR_LIST_TTL_MS = 3_000;

const markerCache = new Map<string, { at: number; markers: string[] }>();
const dirListCache = new Map<string, { at: number; entries: string[] }>();

function setBounded<K, V>(map: Map<K, V>, key: K, value: V): void {
	if (map.has(key)) map.delete(key);
	else if (map.size >= MAX_CACHE_ENTRIES) {
		const oldest = map.keys().next().value;
		if (oldest !== undefined) map.delete(oldest);
	}
	map.set(key, value);
}

export interface FolderCandidate {
	cwd: string;
	displayPath: string;
	name: string;
	source: "current" | "session" | "project-root" | "path";
	sessionCount: number;
	lastModifiedMs: number;
	recentTitles: string[];
}

interface AggregatedSessionMeta {
	sessionFiles: Set<string>;
	lastModifiedMs: number;
	entries: { title: string; modifiedMs: number }[];
}

export function isHomeDir(dir: string | undefined, homeDir = homedir()): boolean {
	if (!dir) return false;
	return resolve(dir) === resolve(homeDir);
}

export function isExistingDirectory(dir: string | undefined): boolean {
	if (!dir) return false;
	try {
		return statSync(dir).isDirectory();
	} catch {
		return false;
	}
}

export function expandUserPath(input: string, baseCwd: string, homeDir = homedir()): string {
	const trimmed = input.trim();
	if (!trimmed) return resolve(baseCwd);
	if (trimmed === "~") return resolve(homeDir);
	if (trimmed.startsWith("~/")) return resolve(homeDir, trimmed.slice(2));
	return resolve(baseCwd, trimmed);
}

export function detectProjectMarkers(dir: string, nowMs = Date.now()): string[] {
	const resolved = resolve(dir);
	const cached = markerCache.get(resolved);
	if (cached && nowMs - cached.at < MARKER_TTL_MS) {
		return cached.markers;
	}
	if (!isExistingDirectory(resolved)) return [];
	const markers = PROJECT_MARKERS.filter((marker) => existsSync(join(resolved, marker)));
	setBounded(markerCache, resolved, { at: nowMs, markers });
	return markers;
}

export function clearFolderCaches(): void {
	markerCache.clear();
	dirListCache.clear();
}

function addSessionEntry(
	byDir: Map<string, AggregatedSessionMeta>,
	rawCwd: string | undefined,
	sessionFile: string,
	modifiedMs: number,
	title: string | undefined,
): void {
	if (!rawCwd) return;
	const cwd = resolve(rawCwd);
	let meta = byDir.get(cwd);
	if (!meta) {
		meta = { sessionFiles: new Set(), lastModifiedMs: 0, entries: [] };
		byDir.set(cwd, meta);
	}
	const isNewFile = !meta.sessionFiles.has(sessionFile);
	meta.sessionFiles.add(sessionFile);
	if (modifiedMs > meta.lastModifiedMs) {
		meta.lastModifiedMs = modifiedMs;
	}
	const cleanTitle = (title ?? "").replace(/\s+/g, " ").trim();
	if (cleanTitle && isNewFile) {
		meta.entries.push({ title: cleanTitle, modifiedMs });
	}
}

function readSubdirectories(parentDir: string, includeDot: boolean, prefixLower?: string): string[] {
	const resolvedParent = resolve(parentDir);
	const cacheKey = `${resolvedParent}\0${includeDot ? "1" : "0"}`;
	const now = Date.now();
	const cached = dirListCache.get(cacheKey);
	let allDirs: string[];
	if (cached && now - cached.at < DIR_LIST_TTL_MS) {
		allDirs = cached.entries;
	} else {
		if (!isExistingDirectory(resolvedParent)) return [];
		try {
			const entries = readdirSync(resolvedParent, { withFileTypes: true });
			const out: string[] = [];
			for (const entry of entries) {
				if (entry.name.startsWith(".") && !includeDot) continue;
				const childPath = join(resolvedParent, entry.name);
				if (entry.isDirectory() || (entry.isSymbolicLink() && isExistingDirectory(childPath))) {
					out.push(resolve(childPath));
				}
			}
			out.sort((a, b) => basename(a).toLowerCase().localeCompare(basename(b).toLowerCase()));
			allDirs = out;
			setBounded(dirListCache, cacheKey, { at: now, entries: allDirs });
		} catch {
			return [];
		}
	}

	if (prefixLower === undefined) return allDirs;
	return allDirs.filter((dir) => basename(dir).toLowerCase().startsWith(prefixLower));
}

export function discoverProjectFolders(opts: {
	currentCwd: string;
	live: readonly SessionHeartbeat[];
	savedSessions: readonly SessionInfo[];
	homeDir?: string;
	projectRoots?: readonly string[];
}): FolderCandidate[] {
	const home = resolve(opts.homeDir ?? homedir());
	const now = Date.now();
	const byDir = new Map<string, AggregatedSessionMeta>();

	for (const hb of opts.live) {
		addSessionEntry(byDir, hb.cwd, hb.sessionFile, now, hb.label);
	}
	for (const info of opts.savedSessions) {
		const modMs = info.modified instanceof Date ? info.modified.getTime() : 0;
		const title = info.name?.trim() || info.firstMessage?.trim() || "";
		addSessionEntry(byDir, info.cwd, info.path, modMs, title);
	}

	const candidateMap = new Map<string, FolderCandidate>();
	const register = (dir: string, source: FolderCandidate["source"]) => {
		const cwd = resolve(dir);
		if (candidateMap.has(cwd)) return;
		if (isHomeDir(cwd, home) || !isExistingDirectory(cwd)) return;
		const meta = byDir.get(cwd);
		const recentTitles = meta
			? [...meta.entries]
					.sort((a, b) => b.modifiedMs - a.modifiedMs)
					.map((e) => e.title)
					.slice(0, 4)
			: [];
		candidateMap.set(cwd, {
			cwd,
			displayPath: formatDisplayPath(cwd, home),
			name: basename(cwd) || cwd,
			source,
			sessionCount: meta?.sessionFiles.size ?? 0,
			lastModifiedMs: meta?.lastModifiedMs ?? 0,
			recentTitles,
		});
	};

	register(opts.currentCwd, "current");

	for (const dir of byDir.keys()) {
		register(dir, "session");
	}

	const roots = opts.projectRoots ?? DEFAULT_PROJECT_ROOT_NAMES.map((name) => join(home, name));
	for (const root of roots) {
		for (const child of readSubdirectories(resolve(root), false)) {
			register(child, "project-root");
		}
	}

	const list = [...candidateMap.values()];
	list.sort((a, b) => {
		if (a.source === "current" && b.source !== "current") return -1;
		if (b.source === "current" && a.source !== "current") return 1;
		if (a.sessionCount > 0 && b.sessionCount === 0) return -1;
		if (b.sessionCount > 0 && a.sessionCount === 0) return 1;
		if (a.sessionCount > 0 && b.sessionCount > 0 && b.lastModifiedMs !== a.lastModifiedMs) {
			return b.lastModifiedMs - a.lastModifiedMs;
		}
		const nameCmp = a.name.toLowerCase().localeCompare(b.name.toLowerCase());
		if (nameCmp !== 0) return nameCmp;
		return a.displayPath.toLowerCase().localeCompare(b.displayPath.toLowerCase());
	});

	return list;
}

export function filterAndAugmentFolders(
	candidates: readonly FolderCandidate[],
	query: string,
	opts: { currentCwd: string; homeDir?: string },
): FolderCandidate[] {
	const trimmed = query.trim();
	if (!trimmed) return [...candidates];

	const home = resolve(opts.homeDir ?? homedir());
	const byCwd = new Map<string, FolderCandidate>();
	for (const c of candidates) byCwd.set(c.cwd, c);

	const pathMatches: FolderCandidate[] = [];
	const seenPath = new Set<string>();
	const pushPathCandidate = (dir: string) => {
		const cwd = resolve(dir);
		if (seenPath.has(cwd)) return;
		seenPath.add(cwd);
		const existing = byCwd.get(cwd);
		if (existing) {
			pathMatches.push(existing);
			return;
		}
		pathMatches.push({
			cwd,
			displayPath: formatDisplayPath(cwd, home),
			name: basename(cwd) || cwd,
			source: "path",
			sessionCount: 0,
			lastModifiedMs: 0,
			recentTitles: [],
		});
	};

	const looksLikePath =
		trimmed === "~" ||
		trimmed.startsWith("~/") ||
		trimmed.startsWith("/") ||
		trimmed.startsWith("./") ||
		trimmed.startsWith("../") ||
		trimmed === "." ||
		trimmed.includes("/");

	if (looksLikePath) {
		const expanded = expandUserPath(trimmed, opts.currentCwd, home);
		if (isExistingDirectory(expanded)) {
			pushPathCandidate(expanded);
		}
		if (trimmed.endsWith("/") && isExistingDirectory(expanded)) {
			for (const child of readSubdirectories(expanded, false).slice(0, 50)) {
				pushPathCandidate(child);
			}
		} else if (!trimmed.endsWith("/")) {
			const parent = dirname(expanded);
			const prefix = basename(expanded).toLowerCase();
			if (isExistingDirectory(parent)) {
				for (const child of readSubdirectories(parent, prefix.startsWith("."), prefix).slice(0, 50)) {
					pushPathCandidate(child);
				}
			}
		}
	}

	const tokens = trimmed.toLowerCase().split(/\s+/).filter(Boolean);
	const merged: FolderCandidate[] = [...pathMatches];
	const seenMerged = new Set(pathMatches.map((c) => c.cwd));
	for (const c of candidates) {
		if (seenMerged.has(c.cwd)) continue;
		const hay = `${c.displayPath} ${c.name}`.toLowerCase();
		if (tokens.every((token) => hay.includes(token))) {
			seenMerged.add(c.cwd);
			merged.push(c);
		}
	}

	return merged;
}
