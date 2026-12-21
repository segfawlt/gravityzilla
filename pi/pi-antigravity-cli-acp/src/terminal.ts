import { type ChildProcess, spawn } from "node:child_process";
import { readdirSync, readFileSync, realpathSync } from "node:fs";
import { isAbsolute, relative, sep } from "node:path";

import {
	type CreateTerminalRequest,
	RequestError,
	type TerminalExitStatus,
	type TerminalOutputResponse,
} from "@agentclientprotocol/sdk/unstable";

const OUTPUT_LIMIT = 1024 * 1024;
const KILL_GRACE_MS = 1000;
const TRIM_FACTOR = 2;
const DRAIN_MS = 1000;
const REPORT_INTERVAL_MS = 60;
/** Process groups let a stop reach what the command started; Windows has none to signal. */
const GROUPS = process.platform !== "win32";

const DANGEROUS_ENV_VARS = new Set([
	"LD_PRELOAD",
	"LD_LIBRARY_PATH",
	"NODE_OPTIONS",
	"NODE_EXTRA_CA_CERTS",
	"PYTHONSTARTUP",
	"BASH_ENV",
	"ENV",
]);

function isDangerousEnvVar(name: string): boolean {
	const upper = name.toUpperCase();
	return DANGEROUS_ENV_VARS.has(upper) || upper.startsWith("DYLD_");
}

function canonicalRoots(workspaces: readonly string[]): string[] {
	return workspaces.flatMap((workspace) => {
		try {
			return [realpathSync(workspace)];
		} catch {
			return [];
		}
	});
}

function requireInsideWorkspaces(workspaces: readonly string[], cwd: string): string {
	let realCwd: string;
	try {
		realCwd = realpathSync(cwd);
	} catch {
		throw RequestError.invalidParams(undefined, "the working directory must exist inside the session's workspace");
	}
	const roots = canonicalRoots(workspaces);
	const within = (root: string) => {
		const rel = relative(root, realCwd);
		const above = rel === ".." || rel.startsWith(`..${sep}`);
		return !above && !isAbsolute(rel);
	};
	if (!roots.some(within)) {
		throw RequestError.invalidParams(undefined, "the working directory must be inside the session's workspace");
	}
	return realCwd;
}

type Report = (sessionId: string, terminalId: string, output: string | undefined) => void;

interface Running {
	readonly sessionId: string;
	readonly child: ChildProcess;
	readonly output: string;
	readonly bytes: number;
	readonly truncated: boolean;
	readonly limit: number;
	readonly reportTimer: ReturnType<typeof setTimeout> | undefined;
	readonly exit: TerminalExitStatus | undefined;
	readonly exited: Promise<TerminalExitStatus>;
}

function keepEnd(text: string, limit: number): string {
	const bytes = Buffer.from(text, "utf8");
	let start = bytes.length - limit;
	while (start < bytes.length && ((bytes[start] ?? 0) & 0xc0) === 0x80) start += 1;
	return bytes.subarray(start).toString("utf8");
}

function trimmed(running: Running): Running {
	if (running.bytes <= running.limit) return running;
	const output = keepEnd(running.output, running.limit);
	return { ...running, output, bytes: Buffer.byteLength(output), truncated: true };
}

function signal(child: ChildProcess, name: NodeJS.Signals) {
	if (GROUPS && child.pid !== undefined) {
		try {
			process.kill(-child.pid, name);
			return;
		} catch (error) {
			if ((error as NodeJS.ErrnoException)?.code === "ESRCH") return;
		}
	}
	child.kill(name);
}

export class Terminals {
	#all = new Map<string, Running>();
	#killTimers = new Map<string, ReturnType<typeof setTimeout>>();
	#count = 0;
	#report: Report;

	constructor(report: Report) {
		this.#report = report;
	}

	create(
		request: CreateTerminalRequest,
		sessionCwd: string,
		workspaces: readonly string[] = [sessionCwd],
	): { terminalId: string } {
		const requestedCwd = request.cwd ?? sessionCwd;
		if (!isAbsolute(requestedCwd))
			throw RequestError.invalidParams(undefined, "the working directory must be absolute");
		const cwd = requireInsideWorkspaces(workspaces, requestedCwd);
		const safeRequestEnv = (request.env ?? []).filter(({ name }) => !isDangerousEnvVar(name));
		const env = {
			...process.env,
			...Object.fromEntries(safeRequestEnv.map(({ name, value }) => [name, value])),
		};
		const child = spawn(request.command, request.args ?? [], {
			cwd,
			env,
			stdio: ["ignore", "pipe", "pipe"],
			detached: GROUPS,
		});
		this.#count += 1;
		const terminalId = `pi-terminal-${this.#count}`;
		this.#all.set(terminalId, {
			sessionId: request.sessionId,
			child,
			output: "",
			bytes: 0,
			truncated: false,
			limit: Math.max(0, Math.min(request.outputByteLimit ?? OUTPUT_LIMIT, OUTPUT_LIMIT)),
			reportTimer: undefined,
			exit: undefined,
			exited: this.#exited(terminalId, child),
		});
		const append = (text: string) => this.#append(terminalId, text);
		child.stdout?.setEncoding("utf8").on("data", append);
		child.stderr?.setEncoding("utf8").on("data", append);
		return { terminalId };
	}

	output(sessionId: string, terminalId: string): TerminalOutputResponse {
		const current = this.#get(sessionId, terminalId);
		if (current.reportTimer !== undefined) this.#reportOutput(terminalId);
		const latest = this.#get(sessionId, terminalId);
		const kept = trimmed(latest);
		if (kept !== latest) this.#all.set(terminalId, kept);
		const { output, truncated, exit } = kept;
		return { output, truncated, ...(exit ? { exitStatus: exit } : {}) };
	}

	waitForExit(sessionId: string, terminalId: string): Promise<TerminalExitStatus> {
		return this.#get(sessionId, terminalId).exited;
	}

	#clearKillTimer(terminalId: string) {
		const timer = this.#killTimers.get(terminalId);
		if (timer !== undefined) {
			clearTimeout(timer);
			this.#killTimers.delete(terminalId);
		}
	}

	kill(sessionId: string, terminalId: string): Record<string, never> {
		const running = this.#get(sessionId, terminalId);
		if (running.reportTimer !== undefined) {
			clearTimeout(running.reportTimer);
			this.#all.set(terminalId, { ...running, reportTimer: undefined });
		}
		signal(running.child, "SIGTERM");
		if (!this.#killTimers.has(terminalId)) {
			const timer = setTimeout(() => {
				this.#killTimers.delete(terminalId);
				signal(running.child, "SIGKILL");
			}, KILL_GRACE_MS);
			timer.unref();
			this.#killTimers.set(terminalId, timer);
		}
		return {};
	}

	release(sessionId: string, terminalId: string): Record<string, never> {
		const running = this.#get(sessionId, terminalId);
		if (running.reportTimer !== undefined) this.#reportOutput(terminalId);
		this.kill(sessionId, terminalId);
		this.#all.delete(terminalId);
		this.#report(sessionId, terminalId, undefined);
		return {};
	}

	releaseSession(sessionId: string) {
		for (const [terminalId, running] of [...this.#all])
			if (running.sessionId === sessionId) this.release(sessionId, terminalId);
	}

	releaseAll() {
		for (const [terminalId, running] of [...this.#all]) this.release(running.sessionId, terminalId);
	}

	#get(sessionId: string, terminalId: string): Running {
		const running = this.#all.get(terminalId);
		if (running?.sessionId !== sessionId) throw RequestError.invalidParams(undefined, `no terminal ${terminalId}`);
		return running;
	}

	#hasLiveGroupMember(pgid: number): boolean {
		try {
			process.kill(-pgid, 0);
		} catch (error) {
			if ((error as NodeJS.ErrnoException)?.code === "ESRCH") return false;
			return true;
		}
		if (process.platform !== "linux") return true;
		try {
			for (const entry of readdirSync("/proc")) {
				if (!/^\d+$/.test(entry)) continue;
				try {
					const stat = readFileSync(`/proc/${entry}/stat`, "utf8");
					const close = stat.lastIndexOf(")");
					if (close < 0) continue;
					const fields = stat
						.slice(close + 2)
						.trimStart()
						.split(/\s+/);
					const state = fields[0];
					const pgrp = Number.parseInt(fields[2] ?? "", 10);
					if (pgrp === pgid && state !== "Z") return true;
				} catch {}
			}
			return false;
		} catch {
			return true;
		}
	}

	#exited(terminalId: string, child: ChildProcess) {
		return new Promise<TerminalExitStatus>((resolve) => {
			const end = (exit: TerminalExitStatus) => {
				const running = this.#all.get(terminalId);
				if (running && !running.exit) this.#all.set(terminalId, { ...running, exit });
				resolve(running?.exit ?? exit);
			};
			const closed = new Promise<void>((done) => child.once("close", () => done()));
			child.once("exit", (exitCode, signalName) => {
				if (!GROUPS || child.pid === undefined || !this.#hasLiveGroupMember(child.pid)) {
					this.#clearKillTimer(terminalId);
				}
				let drainTimer: ReturnType<typeof setTimeout> | undefined;
				const drained = new Promise<void>((done) => {
					drainTimer = setTimeout(done, DRAIN_MS);
					drainTimer.unref();
				});
				const finish = () => {
					if (drainTimer !== undefined) clearTimeout(drainTimer);
					end({ exitCode, signal: signalName });
				};
				void Promise.race([closed, drained]).then(finish, finish);
			});
			child.once("error", (error) => {
				this.#append(terminalId, `${error.message}\n`);
				end({ exitCode: null, signal: null });
			});
		});
	}

	#append(terminalId: string, text: string) {
		const running = this.#all.get(terminalId);
		if (!running) return;
		const grown = {
			...running,
			output: running.output + text,
			bytes: running.bytes + Buffer.byteLength(text),
		};
		const kept = grown.bytes > TRIM_FACTOR * grown.limit ? trimmed(grown) : grown;
		const reportTimer =
			running.reportTimer ??
			(() => {
				const timer = setTimeout(() => this.#reportOutput(terminalId), REPORT_INTERVAL_MS);
				timer.unref?.();
				return timer;
			})();
		this.#all.set(terminalId, { ...kept, reportTimer });
	}

	#reportOutput(terminalId: string) {
		const running = this.#all.get(terminalId);
		if (!running) return;
		if (running.reportTimer !== undefined) clearTimeout(running.reportTimer);
		const current = { ...trimmed(running), reportTimer: undefined };
		this.#all.set(terminalId, current);
		this.#report(current.sessionId, terminalId, current.output);
	}
}
