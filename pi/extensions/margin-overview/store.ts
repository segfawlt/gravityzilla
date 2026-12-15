import { homedir } from "node:os";
import {
	acquireBrainWorker,
	type BrainWorkerHandle,
	type PollOverviewResponse,
} from "../_shared/brain-worker-client.ts";
import { resolveCidFromBranch } from "../_shared/cid.ts";
import { isAgyProvider } from "../_shared/models.ts";
import { type FetchQuotaFn, fetchAgyQuota, QUOTA_POLL_MS, type QuotaSnapshot } from "./quota.ts";

export type OverviewModalState =
	| null
	| { kind: "topics"; scroll: number }
	| { kind: "used"; category: string; scroll: number; selected: number };

export interface DiagItem {
	file: string;
	checker: string;
	summary: string;
}

export interface OverviewAgentInfo {
	id?: string;
	name?: string;
	type?: string;
	status?: string;
	description?: string;
}

export interface OverviewStep {
	index?: number;
	text?: string;
	status?: string;
	agents?: OverviewAgentInfo[];
}

export interface OverviewUsedItem {
	reader?: string;
	name?: string;
	short?: string;
	count?: number;
	group?: string;
	source?: string;
	filePath?: string;
	summary?: string;
}

export interface OverviewUsedCategory {
	main?: number;
	agents?: number;
	items?: OverviewUsedItem[];
}

export interface OverviewTake {
	stance: string;
	label: string;
	why?: string;
}

export interface OverviewOutcome {
	kind: string;
	mark?: string;
	label?: string;
	summary?: string;
}

export interface OverviewData {
	about?: {
		summary?: string;
		topics?: string[];
		running?: boolean;
		failed?: boolean;
	};
	status?: string;
	waitingAgents?: number;
	ask?: string;
	wants?: string;
	wantsSource?: string;
	take?: OverviewTake | null;
	steps?: OverviewStep[];
	stepProgress?: { done?: number; total?: number; active?: number; activeText?: string; label?: string };
	outcome?: OverviewOutcome | null;
	reported?: boolean;
	previous?: {
		wants?: string;
		take?: OverviewTake | null;
		outcome?: OverviewOutcome | null;
		steps?: OverviewStep[];
	} | null;
	watchdog?: {
		enabled?: boolean;
		status?: string;
		turnSteps?: number;
		turnTools?: number;
		elapsedMs?: number;
		alert?: string | { kind?: string; detail?: string; ageMs?: number } | null;
	};
	used?: Record<string, number>;
	usedDetails?: Record<string, OverviewUsedCategory | undefined>;
	git?: { branch?: string; dirty?: boolean };
	context?: { tokens?: number; maxTokens?: number; pct?: number };
	lastStepAt?: string;
}

export type MarginWorkerMessage =
	| PollOverviewResponse
	| { type: "error"; reqId?: number; cid?: string | null; message?: string };

export interface MarginStoreState {
	cid: string | null;
	cwd: string;
	isAgy: boolean;
	modelId: string;
	thinkingLevel: string;
	agyMode: string;
	gitBranch: string | null;
	piCtxText: string;
	diagEnabled: boolean;
	diagErrors: number;
	diagItems: DiagItem[];
	running: boolean;
	turnStartMs: number;
	userHidden: boolean;
	externalHidden: boolean;
	focused: boolean;
	overview: OverviewData | null;
	etag: string;
	error: string | null;
	scrollTop: number;
	planFollow: boolean;
	modal: OverviewModalState;
	quota: QuotaSnapshot | null;
	quotaFetchedAt: number;
	quotaLoading: boolean;
	quotaError: string | null;
}

export interface MarginStoreOptions {
	fetchQuota?: FetchQuotaFn;
	quotaPollMs?: number;
	now?: () => number;
	acquireWorker?: () => BrainWorkerHandle;
	home?: string;
}

const ACTIVE_POLL_MS = 1000;
const SETTLE_POLL_MS = 3000;
const SETTLE_WINDOW_MS = 15_000;
const TOOL_DEBOUNCE_MS = 150;

export class MarginStore {
	state: MarginStoreState;
	#workerHandle: BrainWorkerHandle | null = null;
	#acquireWorker: () => BrainWorkerHandle;
	#homeOverride?: string;
	#activeTimer: ReturnType<typeof setInterval> | null = null;
	#settleTimer: ReturnType<typeof setInterval> | null = null;
	#settleStopTimer: ReturnType<typeof setTimeout> | null = null;
	#debounceTimer: ReturnType<typeof setTimeout> | null = null;
	#quotaTimer: ReturnType<typeof setInterval> | null = null;
	#quotaAbort: AbortController | null = null;
	#quotaInFlight = false;
	#quotaActive = false;
	#timersPaused = false;
	#fetchQuota: FetchQuotaFn;
	#quotaPollMs: number;
	#now: () => number;
	#reqSeq = 0;
	#inFlight = false;
	#turn1CidInFlight = false;
	#disposed = false;
	#listeners = new Set<() => void>();

	constructor(opts?: MarginStoreOptions) {
		this.#fetchQuota = opts?.fetchQuota ?? fetchAgyQuota;
		this.#quotaPollMs = opts?.quotaPollMs ?? QUOTA_POLL_MS;
		this.#now = opts?.now ?? (() => Date.now());
		this.#acquireWorker = opts?.acquireWorker ?? acquireBrainWorker;
		this.#homeOverride = opts?.home;
		this.state = {
			cid: null,
			cwd: process.cwd(),
			isAgy: false,
			modelId: "",
			thinkingLevel: "",
			agyMode: "",
			gitBranch: null,
			piCtxText: "",
			diagEnabled: true,
			diagErrors: 0,
			diagItems: [],
			running: false,
			turnStartMs: 0,
			userHidden: false,
			externalHidden: false,
			focused: false,
			overview: null,
			etag: "",
			error: null,
			scrollTop: 0,
			planFollow: true,
			modal: null,
			quota: null,
			quotaFetchedAt: 0,
			quotaLoading: false,
			quotaError: null,
		};
	}

	get currentReqSeq(): number {
		return this.#reqSeq;
	}

	get timersPaused(): boolean {
		return this.#timersPaused;
	}

	get hasActivePollTimer(): boolean {
		return Boolean(this.#activeTimer || this.#settleTimer || this.#debounceTimer);
	}

	get hasQuotaTimer(): boolean {
		return Boolean(this.#quotaTimer);
	}

	#resolveHome(): string {
		return this.#homeOverride ?? (process.env.HOME?.trim() || homedir());
	}

	subscribe(fn: () => void): () => void {
		this.#listeners.add(fn);
		return () => this.#listeners.delete(fn);
	}

	#emit() {
		for (const fn of this.#listeners) fn();
	}

	shouldShow(): boolean {
		return this.state.isAgy && !this.state.userHidden && !this.state.externalHidden;
	}

	setTimersPaused(paused: boolean): void {
		if (this.#timersPaused === paused) return;
		this.#timersPaused = paused;
		if (paused) {
			this.#stopTimers();
			this.#stopQuotaTimer();
			return;
		}
		if (this.#disposed || !this.state.isAgy) return;
		if (this.state.running) {
			this.#startActivePoll();
			this.poll({ force: false, triggerTopics: false });
		} else if (this.state.cid) {
			this.poll({ force: false, triggerTopics: false });
		}
		if (this.#quotaActive) {
			this.#ensureQuotaTimer();
			void this.refreshQuota({ force: false });
		}
	}

	setFocused(focused: boolean) {
		if (this.state.focused === focused) return;
		this.state.focused = focused;
		this.#emit();
	}

	#setHiddenFlag(key: "userHidden" | "externalHidden", hidden: boolean) {
		if (this.state[key] === hidden) return;
		const wasShown = this.shouldShow();
		this.state[key] = hidden;
		this.#emit();
		if (!wasShown && this.shouldShow() && this.#quotaActive && !this.#timersPaused) {
			this.#ensureQuotaTimer();
			void this.refreshQuota({ force: false });
		}
	}

	setUserHidden(hidden: boolean) {
		this.#setHiddenFlag("userHidden", hidden);
	}

	setExternalHidden(hidden: boolean) {
		this.#setHiddenFlag("externalHidden", hidden);
	}

	setModal(modal: OverviewModalState) {
		this.state.modal = modal;
		this.#emit();
	}

	setFooterMeta(
		meta: {
			modelId?: string;
			thinkingLevel?: string;
			agyMode?: string;
			gitBranch?: string | null;
			piCtxText?: string;
		},
		silent = false,
	) {
		let changed = false;
		if (meta.modelId !== undefined && this.state.modelId !== meta.modelId) {
			this.state.modelId = meta.modelId;
			changed = true;
		}
		if (meta.thinkingLevel !== undefined && this.state.thinkingLevel !== meta.thinkingLevel) {
			this.state.thinkingLevel = meta.thinkingLevel;
			changed = true;
		}
		if (meta.agyMode !== undefined && this.state.agyMode !== meta.agyMode) {
			this.state.agyMode = meta.agyMode;
			changed = true;
		}
		if (meta.gitBranch !== undefined && this.state.gitBranch !== meta.gitBranch) {
			this.state.gitBranch = meta.gitBranch;
			changed = true;
		}
		if (meta.piCtxText !== undefined && this.state.piCtxText !== meta.piCtxText) {
			this.state.piCtxText = meta.piCtxText;
			changed = true;
		}
		if (changed && !silent) this.#emit();
		return changed;
	}

	syncAcpState(cid: string | null, mode?: string) {
		let changed = false;
		if (mode !== undefined && this.state.agyMode !== mode) {
			this.state.agyMode = mode;
			changed = true;
		}
		if (cid && cid !== this.state.cid) {
			this.state.cid = cid;
			this.state.etag = "";
			changed = true;
			if (this.state.isAgy && !this.#timersPaused) {
				this.poll({ force: true, triggerTopics: false });
			}
		}
		if (changed) this.#emit();
	}

	setModelProvider(provider: string | undefined, modelId?: string) {
		const isAgy = isAgyProvider(provider);
		let changed = false;
		if (modelId !== undefined && this.state.modelId !== modelId) {
			this.state.modelId = modelId;
			changed = true;
		}
		if (this.state.isAgy !== isAgy) {
			this.state.isAgy = isAgy;
			changed = true;
			if (!isAgy) {
				this.#stopTimers();
				this.#stopQuotaTimer();
			} else if (!this.#timersPaused) {
				if (this.state.cid) {
					this.poll({ force: false, triggerTopics: false });
				}
				if (this.#quotaActive) {
					this.#ensureQuotaTimer();
					void this.refreshQuota({ force: false });
				}
			}
		}
		if (changed) this.#emit();
	}

	resetSession(opts: { cwd: string; provider?: string; branch?: readonly unknown[]; cid?: string | null }) {
		this.#stopTimers();
		this.state.cwd = opts.cwd || process.cwd();
		this.state.isAgy = isAgyProvider(opts.provider);
		this.state.running = false;
		this.state.turnStartMs = 0;
		this.state.overview = null;
		this.state.etag = "";
		this.state.error = null;
		this.state.scrollTop = 0;
		this.state.planFollow = true;
		this.state.modal = null;
		this.state.diagErrors = 0;
		this.state.diagItems = [];
		this.state.cid = resolveCidFromBranch(opts.branch ?? []) ?? opts.cid ?? null;

		if (this.state.isAgy && this.state.cid && !this.#timersPaused) {
			this.poll({ force: true, triggerTopics: false });
		}
		if (!this.state.isAgy || this.#timersPaused) {
			this.#stopQuotaTimer();
		} else if (this.#quotaActive) {
			this.#ensureQuotaTimer();
			void this.refreshQuota({ force: false });
		}
		this.#emit();
	}

	syncBranch(branch: readonly unknown[]) {
		const resolved = resolveCidFromBranch(branch);
		if (resolved && resolved !== this.state.cid) {
			this.state.cid = resolved;
			this.state.etag = "";
			if (this.state.isAgy && !this.#timersPaused) {
				this.poll({ force: true, triggerTopics: false });
			}
			this.#emit();
		}
	}

	onAgentStart(cwd?: string) {
		if (cwd) this.state.cwd = cwd;
		this.state.running = true;
		this.state.turnStartMs = this.#now();
		this.state.planFollow = true;
		this.state.scrollTop = 0;

		if (!this.state.isAgy) {
			this.#emit();
			return;
		}

		if (!this.#timersPaused) {
			this.#startActivePoll();
			if (!this.state.cid) {
				this.#resolveTurn1CidAsync(true);
			} else {
				this.poll({ force: false, triggerTopics: true });
			}
		}
		this.#emit();
	}

	onActivity() {
		if (!this.state.isAgy || this.#timersPaused) return;
		if (!this.state.cid && this.state.turnStartMs > 0) {
			this.#resolveTurn1CidAsync(false);
		}
		if (this.#debounceTimer) clearTimeout(this.#debounceTimer);
		this.#debounceTimer = setTimeout(() => {
			this.#debounceTimer = null;
			this.poll({ force: false, triggerTopics: false });
		}, TOOL_DEBOUNCE_MS);
	}

	onAgentSettled(branch?: readonly unknown[]) {
		this.state.running = false;
		if (branch) {
			const resolved = resolveCidFromBranch(branch);
			if (resolved) this.state.cid = resolved;
		}
		if (!this.state.isAgy || this.#timersPaused) {
			this.#stopTimers();
			this.#emit();
			return;
		}
		this.poll({ force: true, triggerTopics: false });
		this.#startSettlePoll();
		this.#emit();
	}

	#ensureWorkerHandle(): BrainWorkerHandle | null {
		if (this.#disposed) return null;
		if (this.#workerHandle) return this.#workerHandle;
		try {
			this.#workerHandle = this.#acquireWorker();
			return this.#workerHandle;
		} catch (err) {
			const msg = err instanceof Error ? err.message : String(err);
			if (this.state.error !== msg) {
				this.state.error = msg;
			}
			return null;
		}
	}

	#resolveTurn1CidAsync(triggerTopics: boolean): void {
		if (this.#disposed || !this.state.isAgy || this.state.cid || this.#turn1CidInFlight) return;
		if (this.state.turnStartMs <= 0) return;
		const worker = this.#ensureWorkerHandle();
		if (!worker) return;

		const expectedTurnStart = this.state.turnStartMs;
		const cwd = this.state.cwd;
		this.#turn1CidInFlight = true;
		void worker
			.resolveTurn1Cid({
				cwd,
				turnStartMs: expectedTurnStart,
				home: this.#resolveHome(),
			})
			.then((cid) => {
				if (this.#disposed) return;
				if (!cid || this.state.cid || this.state.turnStartMs !== expectedTurnStart || !this.state.isAgy) return;
				this.state.cid = cid;
				this.#emit();
				if (!this.#timersPaused) {
					this.poll({ force: false, triggerTopics });
				}
			})
			.catch(() => {})
			.finally(() => {
				this.#turn1CidInFlight = false;
			});
	}

	applyWorkerMessage(msg: MarginWorkerMessage): void {
		if (!msg || this.#disposed) return;
		if (typeof msg.reqId === "number" && msg.reqId !== this.#reqSeq) return;
		this.#inFlight = false;

		if (msg.type === "overview") {
			if (msg.cid) this.state.cid = msg.cid;
			this.state.overview = (msg.overview as OverviewData | null) ?? null;
			this.state.etag = msg.etag || "";
			this.state.diagEnabled = msg.diagEnabled !== false;
			this.state.diagErrors = Number(msg.diagErrors || 0);
			this.state.diagItems = Array.isArray(msg.diagItems) ? msg.diagItems : [];
			this.state.error = null;
			this.#emit();
		} else if (msg.type === "empty") {
			if (this.state.overview !== null || this.state.error !== null) {
				this.state.overview = null;
				this.state.error = null;
				this.#emit();
			}
		} else if (msg.type === "error") {
			const nextErr = msg.message || "overview error";
			if (this.state.error !== nextErr) {
				this.state.error = nextErr;
				this.#emit();
			}
		}
	}

	poll(opts?: { force?: boolean; triggerTopics?: boolean }) {
		if (this.#disposed || !this.state.isAgy) return;
		if (!opts?.force && this.#timersPaused) return;
		if (!this.state.cid && this.state.running && this.state.turnStartMs > 0) {
			this.#resolveTurn1CidAsync(Boolean(opts?.triggerTopics));
			return;
		}
		if (!this.state.cid) return;
		if (this.#inFlight && !opts?.force) return;

		const worker = this.#ensureWorkerHandle();
		if (!worker) return;

		const reqSeq = ++this.#reqSeq;
		this.#inFlight = true;
		void worker
			.pollOverview({
				cid: this.state.cid,
				etag: this.state.etag,
				triggerTopics: Boolean(opts?.triggerTopics),
				cwd: this.state.cwd,
				force: Boolean(opts?.force),
				home: this.#resolveHome(),
			})
			.then((res) => {
				if (this.#disposed || reqSeq !== this.#reqSeq) return;
				this.applyWorkerMessage({ ...res, reqId: reqSeq });
			})
			.catch((err) => {
				if (this.#disposed || reqSeq !== this.#reqSeq) return;
				const msg = err instanceof Error ? err.message : String(err);
				this.applyWorkerMessage({ type: "error", reqId: reqSeq, message: msg });
			});
	}

	#startActivePoll() {
		this.#stopTimers();
		if (this.#timersPaused || this.#disposed || !this.state.isAgy) return;
		this.#activeTimer = setInterval(() => {
			if (!this.state.running || !this.state.isAgy || this.#timersPaused) {
				this.#stopTimers();
				return;
			}
			this.poll({ force: false, triggerTopics: false });
		}, ACTIVE_POLL_MS);
	}

	#startSettlePoll() {
		this.#stopTimers();
		if (this.#timersPaused || this.#disposed || !this.state.isAgy) return;
		this.#settleTimer = setInterval(() => {
			if (!this.state.isAgy || this.#timersPaused) {
				this.#stopTimers();
				return;
			}
			this.poll({ force: false, triggerTopics: false });
		}, SETTLE_POLL_MS);
		this.#settleStopTimer = setTimeout(() => {
			this.#stopTimers();
		}, SETTLE_WINDOW_MS);
	}

	#stopTimers() {
		if (this.#activeTimer) {
			clearInterval(this.#activeTimer);
			this.#activeTimer = null;
		}
		if (this.#settleTimer) {
			clearInterval(this.#settleTimer);
			this.#settleTimer = null;
		}
		if (this.#settleStopTimer) {
			clearTimeout(this.#settleStopTimer);
			this.#settleStopTimer = null;
		}
		if (this.#debounceTimer) {
			clearTimeout(this.#debounceTimer);
			this.#debounceTimer = null;
		}
	}

	startQuotaPolling() {
		this.#quotaActive = true;
		if (this.#disposed || !this.state.isAgy || this.#timersPaused) return;
		this.#ensureQuotaTimer();
		void this.refreshQuota({ force: false });
	}

	async refreshQuota(opts?: { force?: boolean }): Promise<void> {
		if (this.#disposed || !this.state.isAgy) return;
		if (!opts?.force && (this.#timersPaused || !this.shouldShow())) return;
		if (
			!opts?.force &&
			this.state.quotaFetchedAt > 0 &&
			this.#now() - this.state.quotaFetchedAt < this.#quotaPollMs
		) {
			return;
		}
		if (this.#quotaInFlight) return;

		this.#quotaInFlight = true;
		this.state.quotaLoading = true;
		if (!this.state.quota) this.#emit();

		const ac = new AbortController();
		this.#quotaAbort = ac;
		try {
			const snap = await this.#fetchQuota(ac.signal);
			if (this.#disposed || ac.signal.aborted) return;
			if (snap) {
				this.state.quota = snap;
				this.state.quotaFetchedAt = snap.fetchedAtMs || this.#now();
				this.state.quotaError = null;
			} else {
				this.state.quotaError = "unavailable";
			}
		} catch (err) {
			if (this.#disposed || ac.signal.aborted) return;
			const message = err instanceof Error ? err.message : String(err ?? "");
			this.state.quotaError = message || "unavailable";
		} finally {
			if (this.#quotaAbort === ac) this.#quotaAbort = null;
			if (!this.#disposed && !ac.signal.aborted) {
				this.#quotaInFlight = false;
				this.state.quotaLoading = false;
				this.#emit();
			}
		}
	}

	#ensureQuotaTimer() {
		if (this.#quotaTimer || this.#disposed || !this.state.isAgy || this.#timersPaused) return;
		this.#quotaTimer = setInterval(() => {
			if (!this.state.isAgy || this.#timersPaused) {
				this.#stopQuotaTimer();
				return;
			}
			void this.refreshQuota({ force: false });
		}, this.#quotaPollMs);
		this.#quotaTimer.unref?.();
	}

	#stopQuotaTimer() {
		if (this.#quotaTimer) {
			clearInterval(this.#quotaTimer);
			this.#quotaTimer = null;
		}
		if (this.#quotaAbort) {
			this.#quotaAbort.abort();
			this.#quotaAbort = null;
		}
		this.#quotaInFlight = false;
		this.state.quotaLoading = false;
	}

	dispose() {
		this.#disposed = true;
		this.#stopTimers();
		this.#stopQuotaTimer();
		this.#listeners.clear();
		if (this.#workerHandle) {
			this.#workerHandle.release();
			this.#workerHandle = null;
		}
	}
}
