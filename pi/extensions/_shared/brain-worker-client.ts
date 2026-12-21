import { Worker } from "node:worker_threads";

const SHARED_CLIENT_SYM = Symbol.for("pi.extensions.brainWorkerClient.v1");

export interface PollOverviewRequest {
	cid: string;
	etag?: string;
	cwd?: string;
	appDataDirs?: string[];
	home?: string;
	force?: boolean;
	triggerTopics?: boolean;
}

export type PollOverviewResponse =
	| {
			type: "overview";
			reqId: number;
			cid: string | null;
			overview: unknown;
			etag: string;
			diagEnabled: boolean;
			diagErrors: number;
			diagItems: Array<{ file: string; checker: string; summary: string }>;
	  }
	| { type: "unchanged"; reqId: number; cid: string | null; etag: string }
	| { type: "empty"; reqId: number; cid: string | null };

export interface ResolveTurn1CidRequest {
	cwd: string;
	turnStartMs: number;
	appDataDirs?: string[];
	home?: string;
}

export interface SessionProgressInput {
	sessionFile: string;
	cwd: string;
	label?: string;
	modifiedMs?: number;
	isLive?: boolean;
	isBusy?: boolean;
}

export interface PollSessionsProgressRequest {
	items: readonly SessionProgressInput[];
	appDataDirs?: string[];
	home?: string;
	nowMs?: number;
}

export type SessionOutcomeKind = "" | "clear" | "next_step" | "needs_input" | "caveats" | "blocked";

export interface SessionProgressItem {
	cid: string | null;
	status: "working" | "planning" | "done" | "idle" | "aborted" | "stopped";
	goal: string;
	steps: Array<{
		index: number;
		text: string;
		status: "completed" | "in_progress" | "pending" | "failed" | "skipped";
	}>;
	stepsFromPrevTurn: boolean;
	doneCount: number;
	totalCount: number;
	activeStepText: string;
	pill: string;
	outcomeKind?: SessionOutcomeKind;
	outcomeLabel?: string;
	outcomeSummary?: string;
	topicsSummary?: string;
	editedCount?: number;
	diagErrors?: number;
}

interface PendingRequest {
	resolve: (value: never) => void;
	reject: (err: Error) => void;
	timer: ReturnType<typeof setTimeout> | null;
}

export interface BrainWorkerHandle {
	pollOverview(req: PollOverviewRequest, timeoutMs?: number): Promise<PollOverviewResponse>;
	resolveTurn1Cid(req: ResolveTurn1CidRequest, timeoutMs?: number): Promise<string | null>;
	pollSessionsProgress(
		req: PollSessionsProgressRequest,
		timeoutMs?: number,
	): Promise<Record<string, SessionProgressItem>>;
	release(): void;
}

const DEFAULT_REQUEST_TIMEOUT_MS = 15_000;

export class BrainWorkerClient {
	#worker: Worker | null = null;
	#refCount = 0;
	#reqSeq = 0;
	#pending = new Map<number, PendingRequest>();
	#workerUrl: URL;

	constructor(workerUrl = new URL("./brain-worker.mjs", import.meta.url)) {
		this.#workerUrl = workerUrl;
	}

	get refCount(): number {
		return this.#refCount;
	}

	get isRunning(): boolean {
		return this.#worker !== null;
	}

	#ensureWorker(): Worker {
		if (this.#worker) return this.#worker;
		const worker = new Worker(this.#workerUrl);
		worker.unref?.();
		worker.on("message", (raw: unknown) => {
			if (this.#worker !== worker) return;
			if (!raw || typeof raw !== "object") return;
			const msg = raw as { reqId?: unknown; type?: unknown; message?: unknown };
			const reqId = typeof msg.reqId === "number" ? msg.reqId : -1;
			const pending = this.#pending.get(reqId);
			if (!pending) return;
			this.#pending.delete(reqId);
			if (pending.timer) clearTimeout(pending.timer);
			if (msg.type === "error") {
				pending.reject(new Error(typeof msg.message === "string" ? msg.message : "brain worker error"));
			} else {
				(pending.resolve as (v: unknown) => void)(raw);
			}
		});
		worker.on("error", (err) => {
			if (this.#worker !== worker) return;
			this.#worker = null;
			const error = err instanceof Error ? err : new Error(String(err));
			this.#failAllPending(error);
		});
		worker.on("exit", (code) => {
			if (this.#worker !== worker) return;
			this.#worker = null;
			this.#failAllPending(new Error(`Brain worker exited (${code})`));
		});
		this.#worker = worker;
		return worker;
	}

	#failAllPending(err: Error): void {
		for (const [id, pending] of this.#pending.entries()) {
			this.#pending.delete(id);
			if (pending.timer) clearTimeout(pending.timer);
			pending.reject(err);
		}
	}

	#request<T>(payload: Record<string, unknown>, timeoutMs = DEFAULT_REQUEST_TIMEOUT_MS): Promise<T> {
		const worker = this.#ensureWorker();
		const reqId = ++this.#reqSeq;
		return new Promise<T>((resolve, reject) => {
			const timer =
				timeoutMs > 0
					? setTimeout(() => {
							if (this.#pending.delete(reqId)) {
								reject(
									new Error(`Brain worker request ${String(payload.type)} timed out after ${timeoutMs}ms`),
								);
							}
						}, timeoutMs)
					: null;
			timer?.unref?.();
			this.#pending.set(reqId, { resolve: resolve as (v: never) => void, reject, timer });
			try {
				worker.postMessage({ ...payload, reqId });
			} catch (err) {
				this.#pending.delete(reqId);
				if (timer) clearTimeout(timer);
				reject(err instanceof Error ? err : new Error(String(err)));
			}
		});
	}

	async pollOverview(req: PollOverviewRequest, timeoutMs?: number): Promise<PollOverviewResponse> {
		return this.#request<PollOverviewResponse>({ type: "pollOverview", ...req }, timeoutMs);
	}

	async resolveTurn1Cid(req: ResolveTurn1CidRequest, timeoutMs?: number): Promise<string | null> {
		const res = await this.#request<{ type: "turn1Cid"; reqId: number; cid: string | null }>(
			{ type: "resolveTurn1Cid", ...req },
			timeoutMs,
		);
		return res?.cid ?? null;
	}

	async pollSessionsProgress(
		req: PollSessionsProgressRequest,
		timeoutMs?: number,
	): Promise<Record<string, SessionProgressItem>> {
		const res = await this.#request<{
			type: "sessionsProgress";
			reqId: number;
			results: Record<string, SessionProgressItem>;
		}>({ type: "pollSessionsProgress", ...req }, timeoutMs);
		return res?.results ?? {};
	}

	acquire(): BrainWorkerHandle {
		this.#refCount += 1;
		let released = false;
		return {
			pollOverview: (req, timeoutMs) => this.pollOverview(req, timeoutMs),
			resolveTurn1Cid: (req, timeoutMs) => this.resolveTurn1Cid(req, timeoutMs),
			pollSessionsProgress: (req, timeoutMs) => this.pollSessionsProgress(req, timeoutMs),
			release: () => {
				if (released) return;
				released = true;
				this.release();
			},
		};
	}

	release(): void {
		if (this.#refCount > 0) {
			this.#refCount -= 1;
		}
		if (this.#refCount === 0) {
			this.terminate();
		}
	}

	terminate(): void {
		const w = this.#worker;
		this.#worker = null;
		this.#failAllPending(new Error("Brain worker terminated"));
		if (w) {
			void w.terminate();
		}
	}
}

export function getSharedBrainWorkerClient(): BrainWorkerClient {
	const g = globalThis as Record<symbol, unknown>;
	let client = g[SHARED_CLIENT_SYM] as BrainWorkerClient | undefined;
	if (!client) {
		client = new BrainWorkerClient();
		g[SHARED_CLIENT_SYM] = client;
	}
	return client;
}

export function acquireBrainWorker(): BrainWorkerHandle {
	return getSharedBrainWorkerClient().acquire();
}
