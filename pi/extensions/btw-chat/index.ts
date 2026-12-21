import { type ExtensionAPI, type ExtensionContext, getAgentDir } from "@earendil-works/pi-coding-agent";
import type { KeyId, OverlayHandle, TUI, TuiMouseEvent } from "@earendil-works/pi-tui";
import { readPiAgyConfig } from "../_shared/config.ts";
import { cleanModelName } from "../_shared/models.ts";
import { type DockSlotHandle, getActiveTui, getOrCreateRightDock } from "../_shared/right-dock.ts";
import type { BtwSidebarComponent, BtwSidebarState, BtwThreadState } from "./render.ts";

const MIN_COLS = 60;
const MIN_ROWS = 12;

type BackendModule = typeof import("./backend.ts");
type RenderModule = typeof import("./render.ts");

function createBtwThread(id: number): BtwThreadState {
	return {
		id,
		conversationId: null,
		messages: [],
		busy: false,
		input: "",
		cursor: 0,
		scrollOffset: 0,
		follow: true,
	};
}

function getActiveBtwThread(state: BtwSidebarState): BtwThreadState {
	if (state.threads.length === 0) {
		state.threads.push(createBtwThread(1));
		state.activeThreadIndex = 0;
	}
	const clamped = Math.max(0, Math.min(state.threads.length - 1, state.activeThreadIndex));
	state.activeThreadIndex = clamped;
	return state.threads[clamped] ?? state.threads[0] ?? createBtwThread(1);
}

export default function btwChatExtension(pi: ExtensionAPI) {
	let nextThreadId = 2;
	const state: BtwSidebarState = {
		open: false,
		focused: false,
		threads: [createBtwThread(1)],
		activeThreadIndex: 0,
		modelLabel: "",
	};

	let backendMod: BackendModule | null = null;
	let backendPromise: Promise<BackendModule> | null = null;
	let renderPromise: Promise<RenderModule> | null = null;

	const loadBackend = (): Promise<BackendModule> => {
		if (backendMod) return Promise.resolve(backendMod);
		if (!backendPromise) {
			backendPromise = import("./backend.ts")
				.then((mod) => {
					backendMod = mod;
					return mod;
				})
				.catch((err) => {
					backendPromise = null;
					throw err;
				});
		}
		return backendPromise;
	};

	const loadRender = (): Promise<RenderModule> => {
		if (!renderPromise) {
			renderPromise = import("./render.ts").catch((err) => {
				renderPromise = null;
				throw err;
			});
		}
		return renderPromise;
	};

	let mounted = false;
	let isShutDown = false;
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

		const controller = new AbortController();
		abortControllers.set(thread.id, controller);

		try {
			const backend = await loadBackend();
			if (abortControllers.get(thread.id) !== controller || !state.threads.includes(thread)) return;
			const isFirstTurn = !thread.conversationId;
			const snapshot = isFirstTurn ? backend.buildMainContextSnapshot(ctx.sessionManager.getBranch()) : "";
			const prompt = backend.buildBtwPrompt(clean, snapshot, isFirstTurn);
			const result = await backend.runAgyBtwTurn({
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

	const mountDocked = (ctx: ExtensionContext, tui: TUI, renderMod: RenderModule): boolean => {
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
		const comp = new renderMod.BtwSidebarComponent(
			state,
			tui,
			() => ctx.ui.theme,
			() => compatHandle,
			makeCallbacks(ctx),
			{
				fullHeight: true,
				getRows: () => Math.max(1, (tui.terminal?.rows ?? 24) - dock.getHeaderRows("right")),
			},
		);
		component = comp;
		handle = compatHandle;
		dockHandle = dock.register({
			id: "btw-chat",
			priority: 20,
			tabLabel: "/btw",
			tabOrder: 20,
			getTheme: () => ctx.ui.theme,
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
		if (ctx.mode !== "tui" || mounted || isShutDown) return;
		if (mountPromise) return mountPromise;

		const run = async () => {
			if (mounted || isShutDown) return;
			const probeTui = async (): Promise<TUI | null> => {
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
				return tui;
			};
			const [renderMod, tui] = await Promise.all([loadRender(), probeTui()]);
			if (mounted || isShutDown) return;
			if (tui && mountDocked(ctx, tui, renderMod)) return;

			mounted = true;
			void ctx.ui
				.custom<void>(
					(t, theme, _kb, done) => {
						tuiRef = t;
						closeOverlay = () => done(undefined);
						const comp = new renderMod.BtwSidebarComponent(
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

	const openBtw = (
		ctx: ExtensionContext,
		initialQuestion?: string,
		opts?: { newThread?: boolean; focus?: boolean },
	) => {
		if (ctx.mode !== "tui") {
			ctx.ui.notify("/btw sidebar requires interactive TUI mode.", "info");
			return;
		}
		const shouldFocus = opts?.focus !== false;
		latestCtx = ctx;
		syncModelLabel(ctx);
		const targetThread = opts?.newThread ? createNewThread() : getActiveBtwThread(state);
		pi.events.emit("margin:suspend", undefined);
		state.open = true;
		state.focused = shouldFocus;
		const activate = () => {
			if (!state.open || isShutDown) return;
			if (dockHandle?.isDocked()) {
				dockHandle.sync();
				if (shouldFocus) {
					dockHandle.focus();
				}
			} else {
				handle?.setHidden(false);
				if (shouldFocus) {
					handle?.focus();
				}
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

	const unsubSelectTab = pi.events.on("right-dock:select-tab", (data) => {
		const payload = data as { id?: unknown; focus?: unknown } | undefined;
		const id = typeof payload?.id === "string" ? payload.id : "";
		if (!id) return;
		if (id === "btw-chat") {
			if (latestCtx) {
				openBtw(latestCtx, undefined, { focus: payload?.focus !== false });
			}
		} else if (state.open) {
			closeBtw();
		}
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
		isShutDown = false;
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
		isShutDown = true;
		abortAllThreads();
		backendMod?.shutdownActiveBtwProcesses();
		unsubClose();
		unsubSelectTab();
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
