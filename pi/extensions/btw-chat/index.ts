import { type ExtensionAPI, type ExtensionContext, getAgentDir } from "@earendil-works/pi-coding-agent";
import type { KeyId, OverlayHandle, TUI, TuiMouseEvent } from "@earendil-works/pi-tui";
import { readPiAgyConfig } from "../_shared/config.ts";
import { cleanModelName } from "../_shared/models.ts";
import { type DockSlotHandle, getActiveTui, getOrCreateRightDock } from "../_shared/right-dock.ts";
import { buildBtwPrompt, buildMainContextSnapshot, runAgyBtwTurn, shutdownActiveBtwProcesses } from "./backend.ts";
import {
	BtwSidebarComponent,
	type BtwSidebarState,
	type BtwThreadState,
	createBtwThread,
	getActiveBtwThread,
} from "./render.ts";

const MIN_COLS = 60;
const MIN_ROWS = 12;

export default function btwChatExtension(pi: ExtensionAPI) {
	let nextThreadId = 2;
	const state: BtwSidebarState = {
		open: false,
		focused: false,
		threads: [createBtwThread(1)],
		activeThreadIndex: 0,
		modelLabel: "",
	};

	let mounted = false;
	let mountPromise: Promise<void> | null = null;
	let handle: OverlayHandle | null = null;
	let dockHandle: DockSlotHandle | null = null;
	let component: BtwSidebarComponent | null = null;
	let tuiRef: TUI | null = null;
	let closeOverlay: (() => void) | null = null;
	let latestCtx: ExtensionContext | null = null;
	const abortControllers = new Map<number, AbortController>();
	const silentAborts = new WeakSet<AbortController>();

	const renderNow = () => {
		component?.invalidate();
		tuiRef?.requestRender();
	};

	const syncModelLabel = (ctx: ExtensionContext | null) => {
		const m = ctx?.model;
		if (!m) {
			state.modelLabel = "";
			return;
		}
		const effort = pi.getThinkingLevel();
		const name = cleanModelName(m);
		state.modelLabel = m.reasoning && effort ? `${name} (${effort})` : name;
	};

	const abortThread = (thread: BtwThreadState, opts?: { silent?: boolean }) => {
		const controller = abortControllers.get(thread.id);
		if (controller) {
			if (opts?.silent) {
				silentAborts.add(controller);
			}
			abortControllers.delete(thread.id);
			controller.abort();
		}
		if (thread.busy) {
			thread.busy = false;
			renderNow();
		}
	};

	const abortAllThreads = () => {
		for (const thread of state.threads) {
			abortThread(thread, { silent: true });
		}
		for (const controller of abortControllers.values()) {
			silentAborts.add(controller);
			controller.abort();
		}
		abortControllers.clear();
	};

	const clearActiveThread = () => {
		const active = getActiveBtwThread(state);
		abortThread(active, { silent: true });
		active.messages = [];
		active.conversationId = null;
		active.scrollOffset = 0;
		active.follow = true;
		renderNow();
	};

	const resetAllThreads = () => {
		abortAllThreads();
		nextThreadId = 2;
		state.threads = [createBtwThread(1)];
		state.activeThreadIndex = 0;
		renderNow();
	};

	const closeBtw = () => {
		if (!state.open) return;
		state.open = false;
		state.focused = false;
		if (dockHandle?.isDocked()) {
			dockHandle.unfocus();
			dockHandle.sync();
		} else {
			handle?.unfocus();
			handle?.setHidden(true);
		}
		pi.events.emit("margin:resume", undefined);
		renderNow();
	};

	const createNewThread = (): BtwThreadState => {
		const thread = createBtwThread(nextThreadId++);
		state.threads.push(thread);
		state.activeThreadIndex = state.threads.length - 1;
		renderNow();
		return thread;
	};

	const selectThread = (index: number) => {
		if (index < 0 || index >= state.threads.length) return;
		if (state.activeThreadIndex === index) return;
		state.activeThreadIndex = index;
		renderNow();
	};

	const cycleThread = (delta: 1 | -1) => {
		if (state.threads.length <= 1) return;
		const len = state.threads.length;
		state.activeThreadIndex = (state.activeThreadIndex + delta + len) % len;
		renderNow();
	};

	const closeThread = (index?: number) => {
		const targetIdx = index ?? state.activeThreadIndex;
		if (targetIdx < 0 || targetIdx >= state.threads.length) return;
		const target = state.threads[targetIdx];
		if (!target) return;
		abortThread(target, { silent: true });

		if (state.threads.length <= 1) {
			nextThreadId = 2;
			state.threads = [createBtwThread(1)];
			state.activeThreadIndex = 0;
			closeBtw();
			return;
		}

		state.threads.splice(targetIdx, 1);
		if (targetIdx < state.activeThreadIndex) {
			state.activeThreadIndex -= 1;
		} else if (state.activeThreadIndex >= state.threads.length) {
			state.activeThreadIndex = state.threads.length - 1;
		}
		renderNow();
	};

	const submitQuestion = async (ctx: ExtensionContext, question: string, targetThread?: BtwThreadState) => {
		const thread = targetThread ?? getActiveBtwThread(state);
		const clean = question.trim();
		if (!clean || thread.busy) return;

		syncModelLabel(ctx);
		thread.messages.push({ role: "user", text: clean });
		thread.busy = true;
		thread.follow = true;
		renderNow();

		const isFirstTurn = !thread.conversationId;
		const snapshot = isFirstTurn ? buildMainContextSnapshot(ctx.sessionManager.getBranch()) : "";
		const prompt = buildBtwPrompt(clean, snapshot, isFirstTurn);

		const controller = new AbortController();
		abortControllers.set(thread.id, controller);

		try {
			const result = await runAgyBtwTurn({
				cwd: ctx.cwd,
				prompt,
				conversationId: thread.conversationId,
				model: ctx.model,
				effort: pi.getThinkingLevel(),
				signal: controller.signal,
			});
			if (abortControllers.get(thread.id) !== controller || !state.threads.includes(thread)) return;
			if (result.conversationId) {
				thread.conversationId = result.conversationId;
			}
			thread.messages.push({
				role: "assistant",
				text: result.response || "(empty response)",
			});
		} catch (err) {
			if (!state.threads.includes(thread)) return;
			if (controller.signal.aborted) {
				if (!silentAborts.has(controller)) {
					thread.messages.push({ role: "error", text: "Cancelled." });
				}
			} else if (abortControllers.get(thread.id) === controller) {
				const msg = err instanceof Error ? err.message : String(err);
				thread.messages.push({ role: "error", text: msg });
			}
		} finally {
			if (abortControllers.get(thread.id) === controller) {
				abortControllers.delete(thread.id);
			}
			if (state.threads.includes(thread)) {
				thread.busy = false;
				thread.follow = true;
				renderNow();
			}
		}
	};

	const makeCallbacks = (ctx: ExtensionContext) => ({
		onSubmit: (text: string) => {
			void submitQuestion(latestCtx ?? ctx, text);
		},
		onClose: () => closeBtw(),
		onClear: () => clearActiveThread(),
		onAbort: () => abortThread(getActiveBtwThread(state), { silent: false }),
		onNewThread: () => {
			createNewThread();
		},
		onSelectThread: (index: number) => selectThread(index),
		onCycleThread: (delta: 1 | -1) => cycleThread(delta),
		onCloseThread: (index?: number) => closeThread(index),
	});

	const mountDocked = (ctx: ExtensionContext, tui: TUI): boolean => {
		const dock = getOrCreateRightDock(tui);
		if (!dock) return false;
		tuiRef = tui;
		mounted = true;
		const compatHandle: OverlayHandle = {
			hide: () => closeBtw(),
			setHidden: (hidden: boolean) => {
				if (hidden) closeBtw();
				else {
					state.open = true;
					dockHandle?.sync();
				}
			},
			isHidden: () => !state.open,
			focus: () => dockHandle?.focus(),
			unfocus: () => dockHandle?.unfocus(),
			isFocused: () => dockHandle?.isFocused() ?? false,
			getBounds: () => undefined,
		};
		const comp = new BtwSidebarComponent(
			state,
			tui,
			() => ctx.ui.theme,
			() => compatHandle,
			makeCallbacks(ctx),
			{ fullHeight: true },
		);
		component = comp;
		handle = compatHandle;
		dockHandle = dock.register({
			id: "btw-chat",
			priority: 20,
			component: comp,
			isVisible: (w, h) => state.open && w >= MIN_COLS && h >= MIN_ROWS,
			onFocusChange: (focused) => {
				state.focused = focused;
				component?.invalidate();
			},
		});
		closeOverlay = () => {
			dockHandle?.dispose();
			dockHandle = null;
			component = null;
			handle = null;
			mounted = false;
		};
		return true;
	};

	const mountSidebar = async (ctx: ExtensionContext): Promise<void> => {
		if (ctx.mode !== "tui" || mounted) return;
		if (mountPromise) return mountPromise;

		const run = async () => {
			if (mounted) return;
			let tui = tuiRef ?? getActiveTui();
			if (!tui) {
				try {
					tui = await ctx.ui.custom<TUI>(
						(t, _theme, _kb, done) => {
							done(t);
							return { render: () => [], invalidate() {} };
						},
						{ overlay: true, overlayOptions: { visible: () => false } },
					);
				} catch {
					tui = null;
				}
			}
			if (mounted) return;
			if (tui && mountDocked(ctx, tui)) return;

			mounted = true;
			void ctx.ui
				.custom<void>(
					(t, theme, _kb, done) => {
						tuiRef = t;
						closeOverlay = () => done(undefined);
						const comp = new BtwSidebarComponent(
							state,
							t,
							() => ctx.ui.theme ?? theme,
							() => handle,
							makeCallbacks(ctx),
						);
						component = comp;
						return {
							render: (w: number) => comp.render(w),
							handleInput: (data: string) => comp.handleInput(data),
							handleMouse: (event: TuiMouseEvent) => comp.handleMouse(event),
							invalidate: () => comp.invalidate(),
							dispose: () => {
								component = null;
								tuiRef = null;
								handle = null;
								closeOverlay = null;
								mounted = false;
							},
						};
					},
					{
						overlay: true,
						overlayOptions: () => ({
							anchor: "top-right",
							width: "34%",
							minWidth: 34,
							maxHeight: "100%",
							nonCapturing: true,
							visible: (w: number, h: number) => state.open && w >= MIN_COLS && h >= MIN_ROWS,
						}),
						onHandle: (h) => {
							handle = h;
							h.setHidden(!state.open);
							if (state.open && state.focused) {
								h.focus();
							}
							tuiRef?.requestRender();
						},
					},
				)
				.catch(() => {
					mounted = false;
					handle = null;
					component = null;
				});
		};

		mountPromise = run().finally(() => {
			mountPromise = null;
		});
		return mountPromise;
	};

	const openBtw = (ctx: ExtensionContext, initialQuestion?: string, opts?: { newThread?: boolean }) => {
		if (ctx.mode !== "tui") {
			ctx.ui.notify("/btw sidebar requires interactive TUI mode.", "info");
			return;
		}
		latestCtx = ctx;
		syncModelLabel(ctx);
		const targetThread = opts?.newThread ? createNewThread() : getActiveBtwThread(state);
		pi.events.emit("margin:suspend", undefined);
		state.open = true;
		state.focused = true;
		const activate = () => {
			if (!state.open) return;
			if (dockHandle?.isDocked()) {
				dockHandle.sync();
				dockHandle.focus();
			} else {
				handle?.setHidden(false);
				handle?.focus();
				renderNow();
			}
		};
		if (mounted) {
			activate();
		} else {
			void mountSidebar(ctx).then(activate);
		}
		if (initialQuestion?.trim()) {
			void submitQuestion(ctx, initialQuestion, targetThread);
		}
	};

	const toggleBtw = (ctx: ExtensionContext) => {
		if (ctx.mode !== "tui") return;
		if (!state.open) {
			openBtw(ctx);
			return;
		}
		if (handle?.isFocused()) {
			closeBtw();
			return;
		}
		state.focused = true;
		if (dockHandle?.isDocked()) {
			dockHandle.sync();
			dockHandle.focus();
		} else {
			handle?.focus();
			renderNow();
		}
	};

	const unsubClose = pi.events.on("btw:close", () => {
		closeBtw();
	});

	const unsubMuxBlur = pi.events.on("mux:blur", () => {
		if (!state.focused) return;
		state.focused = false;
		if (dockHandle?.isDocked()) {
			dockHandle.unfocus();
		} else {
			handle?.unfocus();
		}
		renderNow();
	});

	pi.on("session_start", (_event, ctx) => {
		latestCtx = ctx;
		resetAllThreads();
		closeBtw();
		syncModelLabel(ctx);
	});

	pi.on("session_tree", (_event, ctx) => {
		latestCtx = ctx;
		resetAllThreads();
		closeBtw();
		syncModelLabel(ctx);
	});

	pi.on("model_select", (_event, ctx) => {
		latestCtx = ctx;
		syncModelLabel(ctx);
		renderNow();
	});

	pi.on("session_shutdown", () => {
		abortAllThreads();
		shutdownActiveBtwProcesses();
		unsubClose();
		unsubMuxBlur();
		closeOverlay?.();
		dockHandle = null;
		handle = null;
		component = null;
		tuiRef = null;
		latestCtx = null;
		mounted = false;
		state.open = false;
		state.focused = false;
	});

	const { keymaps } = readPiAgyConfig(getAgentDir());

	pi.registerShortcut(keymaps.toggleBtw as KeyId, {
		description: "Toggle /btw side-chat sidebar",
		handler: (ctx) => toggleBtw(ctx),
	});

	pi.registerCommand("btw", {
		description: "Open /btw side chat in the right sidebar (/btw [question | new [question] | clear | close])",
		handler: async (args, ctx) => {
			const trimmed = (args ?? "").trim();
			const lower = trimmed.toLowerCase();
			if (lower === "close") {
				closeBtw();
				return;
			}
			if (lower === "clear") {
				clearActiveThread();
				ctx.ui.notify("Cleared active /btw side chat.", "info");
				return;
			}
			if (lower === "new" || lower.startsWith("new ")) {
				const rest = trimmed.slice(3).trim();
				openBtw(ctx, rest || undefined, { newThread: true });
				return;
			}
			openBtw(ctx, trimmed || undefined);
		},
	});
}
