import { execFileSync, spawn, spawnSync } from "node:child_process";
import { readFileSync, unlinkSync } from "node:fs";

const POOL_SESSION = "_pi-mux";

function loadAndCleanEnvFile() {
	const envFile = process.env.PI_MUX_ENV_FILE;
	if (!envFile) return;
	try {
		const raw = readFileSync(envFile, "utf8");
		const parsed = JSON.parse(raw);
		if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
			for (const [key, val] of Object.entries(parsed)) {
				if (typeof val === "string" && !key.startsWith("PI_MUX_")) {
					process.env[key] = val;
				}
			}
		}
	} catch {
		// Ignore unreadable/missing handoff file; still clean up below.
	} finally {
		try {
			unlinkSync(envFile);
		} catch {}
		delete process.env.PI_MUX_ENV_FILE;
	}
}

function tmuxArgs(args) {
	const socket = process.env.PI_MUX_TMUX_SOCKET?.trim();
	return socket ? ["-L", socket, ...args] : args;
}

loadAndCleanEnvFile();

const [, , cmd, ...args] = process.argv;
if (!cmd) {
	process.exit(1);
}

const ignoreSigint = () => {};
process.on("SIGINT", ignoreSigint);

const child = spawn(cmd, args, { stdio: "inherit" });

child.on("error", (err) => {
	process.off("SIGINT", ignoreSigint);
	process.stderr.write(`session-mux runner failed to start ${cmd}: ${err.message}\n`);
	process.exit(1);
});

child.on("exit", (code, signal) => {
	const exitCode = typeof code === "number" ? code : signal ? 1 : 0;
	const paneId = process.env.TMUX_PANE;
	if (!paneId) {
		process.off("SIGINT", ignoreSigint);
		process.exit(exitCode);
	}

	let currentSession = "";
	try {
		currentSession = execFileSync("tmux", tmuxArgs(["display-message", "-t", paneId, "-p", "#{session_name}"]), {
			encoding: "utf8",
			stdio: ["ignore", "pipe", "ignore"],
		}).trim();
	} catch {
		process.off("SIGINT", ignoreSigint);
		process.exit(exitCode);
	}

	// If this pane is already parked in the hidden pool, just close cleanly.
	if (!currentSession || currentSession === POOL_SESSION) {
		process.off("SIGINT", ignoreSigint);
		process.exit(exitCode);
	}

	// Otherwise this pane is visible in the user's window (e.g. /quit):
	// swap back to a background pool session if one exists, or drop to an interactive shell.
	let poolPanes = [];
	try {
		const out = execFileSync("tmux", tmuxArgs(["list-panes", "-s", "-t", POOL_SESSION, "-F", "#{pane_id}"]), {
			encoding: "utf8",
			stdio: ["ignore", "pipe", "ignore"],
		});
		poolPanes = out
			.split("\n")
			.map((line) => line.trim())
			.filter((id) => Boolean(id) && id !== paneId);
	} catch {
		poolPanes = [];
	}

	if (poolPanes.length > 0) {
		const targetPane = poolPanes[poolPanes.length - 1];
		try {
			execFileSync("tmux", tmuxArgs(["swap-pane", "-s", targetPane, "-t", paneId]), {
				stdio: ["ignore", "ignore", "ignore"],
			});
			process.off("SIGINT", ignoreSigint);
			process.exit(0);
		} catch {
			// Fall through to shell fallback if swap fails.
		}
	}

	// Keep ignoreSigint registered so Ctrl+C inside the fallback shell doesn't kill the runner.
	const shell = process.env.SHELL || "/bin/sh";
	const res = spawnSync(shell, ["-i"], { stdio: "inherit" });
	process.off("SIGINT", ignoreSigint);
	process.exit(typeof res.status === "number" ? res.status : exitCode);
});
