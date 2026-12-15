import { randomUUID } from "node:crypto";
import { constants } from "node:fs";
import { lstat, mkdir, open, realpath, rename, unlink } from "node:fs/promises";
import { basename, dirname, isAbsolute, join, normalize, relative, sep } from "node:path";
import { buffer } from "node:stream/consumers";
import { StringDecoder } from "node:string_decoder";

import {
	type ReadTextFileRequest,
	type ReadTextFileResponse,
	RequestError,
	type WriteTextFileRequest,
} from "@agentclientprotocol/sdk/unstable";

const MIB = 1024 * 1024;
const READ_LIMIT_MIB = 16;

function codeOf(error: unknown): string {
	return error instanceof Error && "code" in error ? String(error.code) : "unknown";
}

function requireAbsolute(path: string) {
	if (!isAbsolute(path)) throw RequestError.invalidParams(undefined, "path must be absolute");
	// Opening a Windows device namespace path can connect to a pipe before we can inspect it.
	if (process.platform === "win32" && normalize(path).startsWith("\\\\.\\")) throw notRegular(path);
}

function tooLarge(path: string) {
	return RequestError.invalidParams(undefined, `${path} is larger than ${READ_LIMIT_MIB} MiB`);
}

function notRegular(path: string) {
	return RequestError.invalidParams(undefined, `${path} is not a regular file`);
}

async function readChecked(path: string): Promise<string> {
	const file = await open(path, constants.O_RDONLY | constants.O_NONBLOCK).catch((error: unknown) => {
		const code = codeOf(error);
		if (code === "ENOENT") throw RequestError.resourceNotFound(path);
		throw RequestError.internalError(undefined, `${path} could not be read (${code})`);
	});
	try {
		const info = await file.stat();
		if (!info.isFile() && !info.isDirectory()) throw notRegular(path);
		if (info.size > READ_LIMIT_MIB * MIB) throw tooLarge(path);
		const bytes = await buffer(file.createReadStream({ end: READ_LIMIT_MIB * MIB, autoClose: false })).catch(
			(error: unknown) => {
				throw RequestError.internalError(undefined, `${path} could not be read (${codeOf(error)})`);
			},
		);
		if (bytes.length > READ_LIMIT_MIB * MIB) throw tooLarge(path);
		return bytes.toString("utf8");
	} finally {
		await file.close();
	}
}

async function readLineSlice(path: string, first: number | undefined, count: number | undefined): Promise<string> {
	const start = Math.max(Math.trunc(first ?? 1) - 1, 0);
	const take = count === undefined ? undefined : Math.max(Math.trunc(count), 0);
	const end = take === undefined ? Number.POSITIVE_INFINITY : start + take;
	const file = await open(path, constants.O_RDONLY | constants.O_NONBLOCK).catch((error: unknown) => {
		const code = codeOf(error);
		if (code === "ENOENT") throw RequestError.resourceNotFound(path);
		throw RequestError.internalError(undefined, `${path} could not be read (${code})`);
	});
	try {
		const info = await file.stat();
		if (!info.isFile() && !info.isDirectory()) throw notRegular(path);
		if (take === undefined && info.size > READ_LIMIT_MIB * MIB) throw tooLarge(path);
		if (end <= start) {
			if (info.isDirectory()) throw RequestError.internalError(undefined, `${path} could not be read (EISDIR)`);
			return "";
		}
		const stream = file.createReadStream({ autoClose: false });
		const decoder = new StringDecoder("utf8");
		const collected: string[] = [];
		let lineIndex = 0;
		let currentLine = "";
		let totalBytes = 0;
		let stoppedEarly = false;
		try {
			for await (const rawChunk of stream) {
				const chunk = Buffer.isBuffer(rawChunk) ? rawChunk : Buffer.from(String(rawChunk));
				totalBytes += chunk.length;
				if (totalBytes > READ_LIMIT_MIB * MIB) throw tooLarge(path);
				const text = decoder.write(chunk);
				let pos = 0;
				while (pos < text.length) {
					const nl = text.indexOf("\n", pos);
					if (nl === -1) {
						if (lineIndex >= start) currentLine += text.slice(pos);
						break;
					}
					if (lineIndex >= start) {
						collected.push(currentLine + text.slice(pos, nl));
						currentLine = "";
					}
					lineIndex += 1;
					pos = nl + 1;
					if (lineIndex >= end) {
						stoppedEarly = true;
						break;
					}
				}
				if (stoppedEarly) break;
			}
		} catch (error: unknown) {
			if (error instanceof RequestError) throw error;
			throw RequestError.internalError(undefined, `${path} could not be read (${codeOf(error)})`);
		}
		if (!stoppedEarly) {
			const tail = decoder.end();
			if (lineIndex >= start && lineIndex < end) collected.push(currentLine + tail);
		}
		return collected.join("\n");
	} finally {
		await file.close();
	}
}

export async function readTextFile(
	{ path, line, limit }: ReadTextFileRequest,
	workspaces: readonly string[],
): Promise<ReadTextFileResponse> {
	requireAbsolute(path);
	const roots = await Promise.all(workspaces.map(canonical));
	requireInside(roots, await canonical(path));
	const first = line ?? undefined;
	const count = limit ?? undefined;
	if (first === undefined && count === undefined) return { content: await readChecked(path) };
	return { content: await readLineSlice(path, first, count) };
}

async function canonical(path: string): Promise<string> {
	const real = await realpath(path).catch((error: unknown) => {
		if (codeOf(error) === "ENOENT") return undefined;
		throw RequestError.internalError(undefined, `${path} could not be resolved (${codeOf(error)})`);
	});
	if (real !== undefined) return real;
	const parent = dirname(path);
	return parent === path ? path : join(await canonical(parent), basename(path));
}

export async function writeTextFile({ path, content }: WriteTextFileRequest, workspaces: readonly string[]) {
	requireAbsolute(path);
	const roots = await Promise.all(workspaces.map(canonical));
	requireInside(roots, await canonical(path));
	await mkdir(dirname(path), { recursive: true });
	const target = join(await realpath(dirname(path)), basename(path));
	requireInside(roots, target);
	// A link at the file itself is refused here, and O_NOFOLLOW closes the moment between this check
	// and the open. Windows has no O_NOFOLLOW, so there only this check applies. A target that cannot
	// be examined is left to the open, which reports why.
	const existing = await lstat(target).catch(() => undefined);
	if (existing?.isSymbolicLink()) throw outsideWorkspace();
	if (existing && !existing.isFile()) throw notRegular(path);
	if (existing && existing.nlink > 1) throw outsideWorkspace();
	const noFollow = process.platform === "win32" ? 0 : constants.O_NOFOLLOW;
	const temp = join(dirname(target), `.${basename(target)}.${randomUUID()}.tmp`);
	const flags = constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | noFollow;
	let file: Awaited<ReturnType<typeof open>> | undefined;
	try {
		file = await open(temp, flags, existing?.mode ?? 0o666);
		await file.writeFile(content, "utf8");
		await file.close();
		file = undefined;
		await rename(temp, target);
	} catch (error: unknown) {
		if (file) {
			try {
				await file.close();
			} catch {}
		}
		try {
			await unlink(temp);
		} catch {}
		throw RequestError.internalError(undefined, `${path} could not be written (${codeOf(error)})`);
	}
	return {};
}

function outsideWorkspace() {
	return RequestError.invalidParams(undefined, "this client accesses files only inside the session's workspace");
}

function requireInside(roots: readonly string[], path: string) {
	const within = (root: string) => {
		const inside = relative(root, path);
		const above = inside === ".." || inside.startsWith(`..${sep}`);
		return inside !== "" && !above && !isAbsolute(inside);
	};
	if (!roots.some(within)) throw outsideWorkspace();
}
