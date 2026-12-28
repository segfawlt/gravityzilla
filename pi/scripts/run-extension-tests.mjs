import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const root = process.cwd();
const extensionsDir = resolve(root, "pi/extensions");

function collectExtensionTestFiles(dir) {
	const results = [];
	const entries = readdirSync(dir).sort();
	for (const entry of entries) {
		if (entry === "node_modules") continue;
		const entryPath = join(dir, entry);
		let stats;
		try {
			stats = statSync(entryPath);
		} catch {
			continue;
		}
		if (stats.isFile()) {
			if (entry.endsWith(".test.mjs")) {
				results.push(entryPath);
			}
			continue;
		}
		if (!stats.isDirectory()) continue;
		const testsDir = join(entryPath, "tests");
		let hasTestsDir = false;
		try {
			hasTestsDir = statSync(testsDir).isDirectory();
		} catch {
			hasTestsDir = false;
		}
		if (!hasTestsDir) continue;
		for (const file of readdirSync(testsDir).sort()) {
			if (!file.endsWith(".test.mjs")) continue;
			const filePath = join(testsDir, file);
			try {
				if (statSync(filePath).isFile()) {
					results.push(filePath);
				}
			} catch {
				// Ignore unreadable or vanishing test entries
			}
		}
	}
	return results;
}

const testFiles = collectExtensionTestFiles(extensionsDir);
if (testFiles.length === 0) {
	process.stderr.write("No extension test files found under pi/extensions/\n");
	process.exit(1);
}

let failures = 0;

for (const file of testFiles) {
	const tempRoot = mkdtempSync(join(tmpdir(), "pi-ext-test-"));
	const homeDir = join(tempRoot, "home");
	const agentDir = join(tempRoot, "pi-agent");
	const xdgConfig = join(homeDir, ".config");
	const xdgData = join(homeDir, ".local", "share");
	const xdgState = join(homeDir, ".local", "state");
	const xdgCache = join(homeDir, ".cache");
	const tmpDir = join(tempRoot, "tmp");

	mkdirSync(homeDir, { recursive: true });
	mkdirSync(agentDir, { recursive: true });
	mkdirSync(xdgConfig, { recursive: true });
	mkdirSync(xdgData, { recursive: true });
	mkdirSync(xdgState, { recursive: true });
	mkdirSync(xdgCache, { recursive: true });
	mkdirSync(tmpDir, { recursive: true });

	const env = {
		...process.env,
		HOME: homeDir,
		USERPROFILE: homeDir,
		PI_CODING_AGENT_DIR: agentDir,
		PI_OFFLINE: "1",
		XDG_CONFIG_HOME: xdgConfig,
		XDG_DATA_HOME: xdgData,
		XDG_STATE_HOME: xdgState,
		XDG_CACHE_HOME: xdgCache,
		TMPDIR: tmpDir,
		TEMP: tmpDir,
		TMP: tmpDir,
	};
	delete env.TMUX;
	delete env.TMUX_PANE;
	delete env.PI_MUX_TMUX_SOCKET;

	try {
		const res = spawnSync(process.execPath, ["--test", file], {
			cwd: root,
			env,
			stdio: "inherit",
		});
		if (res.status !== 0) {
			failures++;
		}
	} finally {
		rmSync(tempRoot, { recursive: true, force: true, maxRetries: 3 });
	}
}

if (failures > 0) {
	process.stderr.write(`${failures} extension test suite(s) failed.\n`);
	process.exit(1);
}
