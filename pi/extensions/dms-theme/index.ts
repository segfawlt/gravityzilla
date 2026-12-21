import { existsSync, type FSWatcher, watch } from "node:fs";
import { dirname } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { defaultDmsPaths, defaultGhosttyPath, syncDmsThemeFile } from "./generator.ts";

const DEBOUNCE_MS = 120;

export default function dmsThemeExtension(pi: ExtensionAPI) {
	const watchers: FSWatcher[] = [];
	let debounceTimer: ReturnType<typeof setTimeout> | undefined;

	const syncNow = () => {
		try {
			syncDmsThemeFile();
		} catch {}
	};

	const scheduleSync = () => {
		if (debounceTimer) clearTimeout(debounceTimer);
		debounceTimer = setTimeout(() => {
			debounceTimer = undefined;
			syncNow();
		}, DEBOUNCE_MS);
		debounceTimer.unref?.();
	};

	const watchedDirs = new Set<string>();

	const addWatcher = (dir: string, targetFilename: string) => {
		const key = `${dir}\0${targetFilename}`;
		if (watchedDirs.has(key) || !existsSync(dir)) return;
		try {
			const watcher = watch(dir, (_eventType, filename) => {
				if (filename && filename !== targetFilename) return;
				scheduleSync();
			});
			(watcher as { unref?: () => void }).unref?.();
			watchedDirs.add(key);
			watchers.push(watcher);
			watcher.on("error", () => {
				watchedDirs.delete(key);
				const idx = watchers.indexOf(watcher);
				if (idx >= 0) watchers.splice(idx, 1);
				try {
					watcher.close();
				} catch {}
			});
		} catch {}
	};

	const ensureWatchers = () => {
		for (const dmsPath of defaultDmsPaths()) {
			addWatcher(dirname(dmsPath), "dms-colors.json");
		}
		const ghosttyPath = defaultGhosttyPath();
		addWatcher(dirname(ghosttyPath), "dankcolors");
	};

	const disposeWatchers = () => {
		if (debounceTimer) {
			clearTimeout(debounceTimer);
			debounceTimer = undefined;
		}
		watchedDirs.clear();
		while (watchers.length > 0) {
			const watcher = watchers.pop();
			try {
				watcher?.close();
			} catch {}
		}
	};

	pi.on("session_start", () => {
		scheduleSync();
		ensureWatchers();
	});

	pi.on("session_shutdown", () => {
		disposeWatchers();
	});
}
