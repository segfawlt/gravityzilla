import { readFileSync } from "node:fs";
import { mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { onTestFinished } from "vitest";

export async function scratchDir(name: string): Promise<string> {
	const dir = await realpath(await mkdtemp(join(tmpdir(), `pi-acp-${name}-`)));
	onTestFinished(() => rm(dir, { recursive: true, force: true }));
	return dir;
}

export function alive(pid: number): boolean {
	try {
		process.kill(pid, 0);
		if (process.platform === "linux") {
			try {
				const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
				const close = stat.lastIndexOf(")");
				if (close >= 0) {
					const state = stat.slice(close + 2).trimStart()[0];
					if (state === "Z") return false;
				}
			} catch {
				return false;
			}
		}
		return true;
	} catch (error) {
		// EPERM: the process exists but belongs to someone else.
		return error instanceof Error && "code" in error && error.code === "EPERM";
	}
}
