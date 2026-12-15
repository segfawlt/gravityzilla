import { execFileSync } from "node:child_process";
import { link, mkdir, readFile, symlink, truncate, writeFile } from "node:fs/promises";
import { join } from "node:path";

import { RequestError } from "@agentclientprotocol/sdk/unstable";
import { expect, test } from "vitest";

import { readTextFile, writeTextFile } from "../src/fs.ts";
import { scratchDir } from "./support/scratch.ts";

const code = (promise: Promise<unknown>) =>
	promise.then(
		() => undefined,
		(error: unknown) => (error instanceof RequestError ? error.code : error),
	);

const read = (path: string, workspaces: readonly string[]) => code(readTextFile({ sessionId: "s", path }, workspaces));
const writeIn = (workspace: string | undefined, path: string) =>
	code(writeTextFile({ sessionId: "s", path, content: "x" }, workspace === undefined ? [] : [workspace]));

test("reading returns the whole file, or limit lines from a 1-based line", async () => {
	const dir = await scratchDir("fs");
	const path = join(dir, "lines.txt");
	await writeFile(path, "one\ntwo\nthree\nfour");
	const lines = (line?: number | null, limit?: number | null) =>
		readTextFile(
			{
				sessionId: "s",
				path,
				...(line === undefined ? {} : { line }),
				...(limit === undefined ? {} : { limit }),
			},
			[dir],
		).then((reply) => reply.content);
	expect(await lines()).toBe("one\ntwo\nthree\nfour");
	expect(await lines(null, null)).toBe("one\ntwo\nthree\nfour");
	expect(await lines(2, 2)).toBe("two\nthree");
	expect(await lines(3)).toBe("three\nfour");
	expect(await lines(undefined, 1)).toBe("one");
	expect(await lines(-5, 1), "a line before the first starts at the first").toBe("one");
	expect(await lines(1, -1), "a negative limit gives nothing").toBe("");
	expect(await lines(2.5, 1.5), "fractions are cut down").toBe("two");
	expect(await lines(10, 2), "a line past the end gives nothing").toBe("");
	expect(await lines(0, 1), "line 0 reads from the start").toBe("one");
});

test("reading an empty file, or zero lines, gives empty text", async () => {
	const dir = await scratchDir("fs");
	const path = join(dir, "empty.txt");
	await writeFile(path, "");
	expect((await readTextFile({ sessionId: "s", path }, [dir])).content).toBe("");
	await writeFile(path, "one\ntwo");
	expect((await readTextFile({ sessionId: "s", path, line: 1, limit: 0 }, [dir])).content).toBe("");
	expect((await readTextFile({ sessionId: "s", path, line: 9 }, [dir])).content).toBe("");
});

test("reading refuses relative paths and reports missing or unreadable files", async () => {
	const dir = await scratchDir("fs");
	const sub = join(dir, "sub");
	await mkdir(sub);
	expect(await read("relative.txt", [dir])).toBe(RequestError.invalidParams().code);
	expect(await read(join(dir, "absent.txt"), [dir])).toBe(RequestError.resourceNotFound().code);
	expect(await read(sub, [dir]), "a directory is not a text file").toBe(RequestError.internalError().code);
});

test("writing stays inside the workspace, even through a symlink", async () => {
	const dir = await scratchDir("fs");
	const work = join(dir, "work");
	await mkdir(work);
	await symlink(dir, join(work, "escape"));
	const write = (path: string) => writeIn(work, path);
	const refused = RequestError.invalidParams().code;

	expect(await write("relative.txt")).toBe(refused);
	expect(await writeIn(undefined, join(work, "a.txt")), "no workspace, no writes").toBe(refused);
	expect(await write(work), "the workspace itself is not a file").toBe(refused);
	expect(await write(join(work, "escape", "out.txt"))).toBe(refused);
	expect(await write(join(work, "..", "out.txt"))).toBe(refused);

	expect(await write(join(work, "new", "deeper", "in.txt"))).toBeUndefined();
	expect(await write(join(work, "..notes")), "a name starting with two dots is inside").toBeUndefined();
	await writeTextFile({ sessionId: "s", path: join(work, "blank.txt"), content: "" }, [work]);
	expect(await readFile(join(work, "blank.txt"), "utf8")).toBe("");
	expect(await readFile(join(work, "new", "deeper", "in.txt"), "utf8")).toBe("x");
});

test("writing through a symbolic link loop is refused with the reason", async () => {
	const work = await scratchDir("fs");
	await symlink(join(work, "loop"), join(work, "loop"));
	const failure = await writeTextFile({ sessionId: "s", path: join(work, "loop", "x.txt"), content: "x" }, [
		work,
	]).catch((error: unknown) => error);
	expect.assert(failure instanceof RequestError);
	expect(failure.message).toContain(`${join(work, "loop", "x.txt")} could not be resolved (ELOOP)`);
});

test("a file that cannot be read is named in the error with the reason", async () => {
	const dir = await scratchDir("fs");
	const sub = join(dir, "sub");
	await mkdir(sub);
	const failure = await readTextFile({ sessionId: "s", path: sub }, [dir]).catch((error: unknown) => error);
	expect.assert(failure instanceof RequestError);
	expect(failure.message).toContain(`${sub} could not be read (EISDIR)`);
});

test("reading refuses devices and files over 16 MB instead of loading them", async () => {
	const dir = await scratchDir("fs");
	const big = join(dir, "big.txt");
	await writeFile(big, "");
	await truncate(big, 16 * 1024 * 1024 + 1);
	expect(await read(big, [dir])).toBe(RequestError.invalidParams().code);
	const device = process.platform === "win32" ? "\\\\.\\NUL" : "/dev/zero";
	expect(await read(device, [dir])).toBe(RequestError.invalidParams().code);
});

test("reading stays inside the workspace, even through a symlink", async () => {
	const dir = await scratchDir("fs");
	const work = join(dir, "work");
	const extra = join(dir, "extra");
	await Promise.all([mkdir(work), mkdir(extra)]);
	await writeFile(join(dir, "secret.txt"), "top-secret");
	await writeFile(join(extra, "extra.txt"), "allowed-extra");
	await symlink(dir, join(work, "escape"));
	await symlink(join(dir, "secret.txt"), join(work, "secret-link.txt"));
	const refused = RequestError.invalidParams().code;

	expect(await read(join(work, "secret-link.txt"), []), "no workspace, no reads").toBe(refused);
	expect(await read(join(dir, "secret.txt"), [work])).toBe(refused);
	expect(await read(join(work, "..", "secret.txt"), [work])).toBe(refused);
	expect(await read(join(work, "escape", "secret.txt"), [work])).toBe(refused);
	expect(await read(join(work, "secret-link.txt"), [work])).toBe(refused);
	expect(await read(work, [work]), "the workspace root itself is not a file").toBe(refused);
	expect((await readTextFile({ sessionId: "s", path: join(extra, "extra.txt") }, [work, extra])).content).toBe(
		"allowed-extra",
	);
});

test("bounded line-slice streaming reads early lines of a >16 MiB file without buffering the whole file", async () => {
	const dir = await scratchDir("fs");
	const huge = join(dir, "huge-lines.txt");
	const padding = "x".repeat(1024);
	const prefix = "first\nsecond\nthird\n";
	const tail = `${padding}\n`.repeat(17 * 1024);
	await writeFile(huge, prefix + tail);
	const sliced = await readTextFile({ sessionId: "s", path: huge, line: 2, limit: 2 }, [dir]);
	expect(sliced.content).toBe("second\nthird");
	const singleLongLine = join(dir, "huge-single.txt");
	await writeFile(singleLongLine, "");
	await truncate(singleLongLine, 16 * 1024 * 1024 + 1);
	expect(await code(readTextFile({ sessionId: "s", path: singleLongLine, line: 2, limit: 1 }, [dir]))).toBe(
		RequestError.invalidParams().code,
	);
});

test("a write through a hard link is refused, as it could change a file outside the workspace", async () => {
	const dir = await scratchDir("fs");
	const work = join(dir, "work");
	await mkdir(work);
	await writeFile(join(dir, "outside.txt"), "keep");
	await link(join(dir, "outside.txt"), join(work, "linked.txt"));
	expect(await writeIn(work, join(work, "linked.txt"))).toBe(RequestError.invalidParams().code);
	expect(await readFile(join(dir, "outside.txt"), "utf8")).toBe("keep");
});

test("a named pipe is refused for writing at once, not waited on", async () => {
	const work = await scratchDir("fs");
	const pipe = process.platform === "win32" ? "\\\\.\\pipe\\pi-acp-file-test" : join(work, "pipe");
	if (process.platform !== "win32") execFileSync("mkfifo", [pipe]);
	expect(await writeIn(work, pipe)).toBe(RequestError.invalidParams().code);
	expect(await read(pipe, [work]), "and for reading").toBe(RequestError.invalidParams().code);
});
