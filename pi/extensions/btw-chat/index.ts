import type { Api, AssistantMessage, Model } from "@earendil-works/pi-ai";
import {
	copyToClipboard,
	type ExtensionAPI,
	type ExtensionCommandContext,
	type ExtensionContext,
	getAgentDir,
	SessionManager,
} from "@earendil-works/pi-coding-agent";
import {
	isKeyRelease,
	type KeyId,
	matchesKey,
	type OverlayHandle,
	type TUI,
	type TuiMouseEvent,
} from "@earendil-works/pi-tui";
import { readPiAgyConfig } from "../_shared/config.ts";
import { cleanModelName, isAgyProvider } from "../_shared/models.ts";
import {
	computeCompactLeftWidth,
	type DockSlotHandle,
	getActiveTui,
	getOrCreateRightDock,
} from "../_shared/right-dock.ts";
import {
	getSupportedEfforts,
	isHiddenModel,
	snapEffort,
	sortModelsForDisplay,
	type ThinkingLevel,
} from "../model-effort/helpers.ts";
import {
	type BtwMessage,
	type BtwSidebarComponent,
	type BtwSidebarState,
	type BtwThreadState,
	createBtwThread,
	getActiveBtwThread,
} from "./render.ts";

const MIN_COLS = 60;
const MIN_ROWS = 12;
const ZERO_USAGE = {
	input: 0,
	output: 0,
	cacheRead: 0,
	cacheWrite: 0,
	totalTokens: 0,
	cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
};

type BackendModule = typeof import("./backend.ts");
type RenderModule = typeof import("./render.ts");

function formatModelLabel(
	model: Model<Api> | { provider?: string; id?: string; name?: string; reasoning?: boolean } | undefined,
	effort: string | undefined,
): string {
	if (!model) return "";
	const name = cleanModelName(model);
	return model.reasoning && effort ? `${name} (${effort})` : name;
}

function modelIdentityKey(model: { provider?: string; id?: string } | null | undefined): string {
	return model?.provider && model?.id ? `${model.provider}/${model.id}` : "";
}

export default function btwChatExtension(pi: ExtensionAPI) {
	let nextThreadId = 2;
	let latestCtx: ExtensionContext | null = null;
	const threadModels = new Map<number, Model<Api>>();
	const { keymaps } = readPiAgyConfig(getAgentDir());
	const fullscreenKey = keymaps.fullscreenBtw || "alt+f";

	const resolveEffectiveThreadModel = (
		ctx: ExtensionContext | null,
		thread: BtwThreadState,
	): { model: Model<Api> | undefined; effort: string; isPinned: boolean } => {
		const overrideModel = threadModels.get(thread.id);
		const model = overrideModel ?? ctx?.model;
		const effort = thread.effortOverride ?? pi.getThinkingLevel();
		const isPinned = Boolean(overrideModel || thread.modelOverride || thread.effortOverride);
		return { model, effort, isPinned };
	};

	const state: BtwSidebarState = {
		open: false,
		focused: false,
		fullscreen: false,
		threads: [createBtwThread(1)],
		activeThreadIndex: 0,
		modelLabel: "",
		resolveThreadModelLabel: (thread) => {
			const { model, effort, isPinned } = resolveEffectiveThreadModel(latestCtx, thread);
			const base = formatModelLabel(model ?? thread.modelOverride ?? undefined, effort);
			if (!base) return isPinned ? "pinned" : "";
			return isPinned ? `${base} · pinned` : base;
		},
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
	let unsubTerminalInput: (() => void) | null = null;
	const abortControllers = new Map<number, AbortController>();
	const silentAborts = new WeakSet<AbortController>();

	const renderNow = () => {
		component?.invalidate();
		tuiRef?.requestRender();
	};

	const syncModelLabel = (ctx: ExtensionContext | null) => {
		state.modelLabel = formatModelLabel(ctx?.model, pi.getThinkingLevel());
	};

	const copyBtwText = async (text: string): Promise<void> => {
		const clean = text.trim();
		if (!clean) return;
		const tuiCopy = (tuiRef as { copyTextToClipboard?: (t: string) => Promise<boolean> } | null)?.copyTextToClipboard;
		if (typeof tuiCopy === "function") {
			try {
				const ok = await tuiCopy.call(tuiRef, clean);
				if (ok) return;
			} catch {
				// Fall back to system clipboard helper below.
			}
		}
		try {
			await copyToClipboard(clean);
			latestCtx?.ui.notify("Copied /btw reply to clipboard.", "info");
		} catch (err) {
			const msg = err instanceof Error ? err.message : String(err);
			latestCtx?.ui.notify(`Failed to copy /btw reply: ${msg}`, "warning");
		}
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
		active.queuedPrompts = [];
		active.conversationId = null;
		active.scrollOffset = 0;
		active.follow = true;
		component?.scrollToEnd();
		renderNow();
	};

	const resetAllThreads = () => {
		abortAllThreads();
		threadModels.clear();
		nextThreadId = 2;
		state.threads = [createBtwThread(1)];
		state.activeThreadIndex = 0;
		component?.resetScrollState();
		renderNow();
	};

	const closeBtw = () => {
		if (!state.open) return;
		state.open = false;
		state.focused = false;
		state.fullscreen = false;
		if (dockHandle?.isDocked()) {
			dockHandle.setFullscreen(false);
			dockHandle.unfocus();
			dockHandle.sync();
		} else {
			handle?.unfocus();
			handle?.setHidden(true);
		}
		pi.events.emit("margin:resume", undefined);
		renderNow();
	};

	const focusBtw = () => {
		if (!state.open) return;
		state.focused = true;
		if (dockHandle?.isDocked()) {
			dockHandle.sync();
			dockHandle.focus();
		} else {
			handle?.focus();
			renderNow();
		}
	};

	const toggleFullscreen = (ctx?: ExtensionContext | null, opts?: { openIfClosed?: boolean }) => {
		if (!state.open) {
			if (!opts?.openIfClosed) return;
			const targetCtx = ctx ?? latestCtx;
			if (targetCtx?.mode !== "tui") return;
			openBtw(targetCtx, undefined, { focus: true });
			state.fullscreen = true;
			if (dockHandle?.isDocked()) {
				dockHandle.setFullscreen(true);
				dockHandle.focus();
			}
			renderNow();
			return;
		}
		state.fullscreen = !state.fullscreen;
		if (dockHandle?.isDocked()) {
			dockHandle.setFullscreen(state.fullscreen);
			if (state.fullscreen) {
				dockHandle.focus();
			}
		} else if (state.fullscreen) {
			handle?.focus();
		}
		renderNow();
	};

	const createNewThread = (): BtwThreadState => {
		component?.syncThreadScrollBeforeSwitch();
		const thread = createBtwThread(nextThreadId++);
		state.threads.push(thread);
		state.activeThreadIndex = state.threads.length - 1;
		renderNow();
		return thread;
	};

	const selectThread = (index: number) => {
		if (index < 0 || index >= state.threads.length) return;
		if (state.activeThreadIndex === index) return;
		component?.syncThreadScrollBeforeSwitch();
		state.activeThreadIndex = index;
		renderNow();
	};

	const cycleThread = (delta: 1 | -1) => {
		if (state.threads.length <= 1) return;
		component?.syncThreadScrollBeforeSwitch();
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
		threadModels.delete(target.id);

		if (state.threads.length <= 1) {
			nextThreadId = 2;
			state.threads = [createBtwThread(1)];
			state.activeThreadIndex = 0;
			component?.resetScrollState();
			closeBtw();
			return;
		}

		component?.syncThreadScrollBeforeSwitch();
		state.threads.splice(targetIdx, 1);
		if (targetIdx < state.activeThreadIndex) {
			state.activeThreadIndex -= 1;
		} else if (state.activeThreadIndex >= state.threads.length) {
			state.activeThreadIndex = state.threads.length - 1;
		}
		renderNow();
	};

	const pickThreadModel = async (ctx: ExtensionContext | null): Promise<void> => {
		if (!ctx?.hasUI) return;
		const thread = getActiveBtwThread(state);
		const prevEff = resolveEffectiveThreadModel(ctx, thread);
		const available = ctx.modelRegistry?.getAvailable?.() ?? [];
		const cfg = readPiAgyConfig(getAgentDir()).modelEffort;
		const visible = sortModelsForDisplay(
			available.filter((m) => !isHiddenModel(m, cfg)),
			cfg,
		);
		const activeModel = prevEff.model;
		const followLabel = "Follow main chat";
		const effortLabel = activeModel?.reasoning ? "Change thinking effort…" : null;
		const modelChoices = visible.map((m) => `${cleanModelName(m)} (${m.provider}/${m.id})`);
		const options = [followLabel, ...(effortLabel ? [effortLabel] : []), ...modelChoices];

		const picked = await ctx.ui.select("Side-chat model (this tab)", options);
		if (!picked || !state.threads.includes(thread)) return;

		if (picked === followLabel) {
			const nextKey = modelIdentityKey(ctx.model);
			if (modelIdentityKey(prevEff.model) !== nextKey) {
				thread.conversationId = null;
			}
			threadModels.delete(thread.id);
			thread.modelOverride = null;
			thread.effortOverride = null;
			renderNow();
			return;
		}

		if (effortLabel && picked === effortLabel && activeModel) {
			const supported = getSupportedEfforts(activeModel);
			if (supported.length === 0) return;
			const nextEffort = await ctx.ui.select("Thinking effort (this tab)", [...supported]);
			if (!nextEffort || !state.threads.includes(thread)) return;
			thread.effortOverride = nextEffort;
			renderNow();
			return;
		}

		const idx = modelChoices.indexOf(picked);
		const chosen = idx >= 0 ? visible[idx] : undefined;
		if (!chosen) return;
		if (modelIdentityKey(prevEff.model) !== modelIdentityKey(chosen)) {
			thread.conversationId = null;
		}
		threadModels.set(thread.id, chosen);
		thread.modelOverride = {
			provider: chosen.provider,
			id: chosen.id,
			name: chosen.name,
			reasoning: chosen.reasoning,
			thinkingLevelMap: chosen.thinkingLevelMap,
		};

		const supported = getSupportedEfforts(chosen);
		if (supported.length > 1) {
			const snapped = snapEffort(prevEff.effort as ThinkingLevel, supported);
			const chosenEffort = await ctx.ui.select(`Thinking effort (${cleanModelName(chosen)})`, [...supported]);
			if (!state.threads.includes(thread)) return;
			thread.effortOverride = chosenEffort ?? snapped ?? null;
		} else {
			thread.effortOverride = supported[0] ?? null;
		}
		renderNow();
	};

	const promoteActiveThread = async (cmdCtx: ExtensionCommandContext): Promise<void> => {
		const active = getActiveBtwThread(state);
		if (active.busy) {
			abortThread(active, { silent: true });
		}
		const hasMessages = active.messages.some((m) => (m.role === "user" || m.role === "assistant") && m.text.trim());
		const draft = active.input.trim();
		if (!hasMessages && !draft) {
			cmdCtx.ui.notify("Side chat is empty — nothing to promote.", "info");
			return;
		}
		const { model: effModel, effort: effEffort } = resolveEffectiveThreadModel(cmdCtx, active);
		const manager = SessionManager.create(cmdCtx.cwd, cmdCtx.sessionManager.getSessionDir?.());
		if (effModel?.provider && effModel?.id) {
			manager.appendModelChange(effModel.provider, effModel.id);
		}
		if (effEffort && effEffort !== "off") {
			manager.appendThinkingLevelChange(effEffort as ThinkingLevel);
		}
		const now = Date.now();
		let lastAssistantIndex = -1;
		for (let i = 0; i < active.messages.length; i++) {
			const m = active.messages[i];
			if (m?.role === "assistant" && m.text.trim()) lastAssistantIndex = i;
		}
		let firstPrompt = "";
		for (let i = 0; i < active.messages.length; i++) {
			const m = active.messages[i];
			if (!m?.text.trim() || m.role === "error") continue;
			if (m.role === "user") {
				if (!firstPrompt) firstPrompt = m.text.trim();
				manager.appendMessage({ role: "user", content: m.text.trim(), timestamp: now + i });
			} else {
				const canResumeAgy =
					i === lastAssistantIndex && Boolean(active.conversationId) && (!effModel || isAgyProvider(effModel));
				const assistantMsg: AssistantMessage = {
					role: "assistant",
					api: effModel?.api ?? "pi-messages",
					provider: effModel?.provider ?? "antigravity",
					model: effModel?.id ?? "default",
					content: [{ type: "text", text: m.text.trim() }],
					usage: ZERO_USAGE,
					stopReason: "stop",
					timestamp: now + i,
					...(canResumeAgy && active.conversationId ? { responseId: active.conversationId } : {}),
				};
				manager.appendMessage(assistantMsg);
			}
		}
		const rawTitle = (firstPrompt || draft).replace(/\s+/g, " ").trim();
		if (rawTitle) {
			const clipped = rawTitle.length <= 66 ? rawTitle : `${rawTitle.slice(0, 63)}...`;
			manager.appendSessionInfo(`[btw] ${clipped}`);
		}
		const sessionFile = manager.getSessionFile();
		if (!sessionFile) {
			cmdCtx.ui.notify("Could not create session file to promote side chat.", "warning");
			return;
		}
		closeBtw();
		await cmdCtx.switchSession(
			sessionFile,
			draft
				? {
						withSession: async (nextCtx) => {
							nextCtx.ui.setEditorText(draft);
						},
					}
				: undefined,
		);
	};

	const submitQuestion = async (ctx: ExtensionContext, question: string, targetThread?: BtwThreadState) => {
		const thread = targetThread ?? getActiveBtwThread(state);
		const clean = question.trim();
		if (!clean) return;
		thread.queuedPrompts ??= [];
		if (thread.busy) {
			thread.queuedPrompts.push(clean);
			renderNow();
			return;
		}

		syncModelLabel(ctx);
		thread.messages.push({ role: "user", text: clean });
		thread.busy = true;
		thread.follow = true;
		component?.scrollToEndIfFollowing(thread.id);
		renderNow();

		const controller = new AbortController();
		abortControllers.set(thread.id, controller);
		let wasAborted = false;
		let streamingMsg: BtwMessage | null = null;

		try {
			const backend = await loadBackend();
			if (abortControllers.get(thread.id) !== controller || !state.threads.includes(thread)) {
				if (controller.signal.aborted) wasAborted = true;
				return;
			}
			const { model: effModel, effort: effEffort } = resolveEffectiveThreadModel(ctx, thread);

			if (!effModel || isAgyProvider(effModel)) {
				const isFirstTurn = !thread.conversationId;
				const snapshot = isFirstTurn ? backend.buildMainContextSnapshot(ctx.sessionManager.getBranch()) : "";
				const priorMessages = thread.messages.slice(0, -1);
				const prompt = backend.buildBtwPrompt(clean, snapshot, isFirstTurn, priorMessages);
				const blocks: NonNullable<BtwMessage["blocks"]> = [];
				streamingMsg = { role: "assistant", text: "", blocks };
				thread.messages.push(streamingMsg);
				renderNow();
				const result = await backend.runAgyBtwTurn({
					cwd: ctx.cwd,
					prompt,
					conversationId: thread.conversationId,
					model: effModel,
					effort: effEffort,
					signal: controller.signal,
					onTextDelta: (stepIndex, delta) => {
						if (abortControllers.get(thread.id) !== controller || !streamingMsg) return;
						const lastBlock = blocks.at(-1);
						let textBlock =
							stepIndex >= 0
								? blocks.find((b) => b.type === "text" && b.stepIndex === stepIndex)
								: lastBlock?.type === "text" && lastBlock.stepIndex === stepIndex
									? lastBlock
									: undefined;
						if (textBlock?.type !== "text") {
							textBlock = { type: "text", stepIndex, text: "" };
							blocks.push(textBlock);
						}
						textBlock.text += delta;
						streamingMsg.text = blocks
							.filter((b): b is Extract<typeof b, { type: "text" }> => b.type === "text")
							.map((b) => b.text)
							.join("\n\n")
							.trim();
						component?.scrollToEndIfFollowing(thread.id);
						renderNow();
					},
					onToolStep: (step) => {
						if (abortControllers.get(thread.id) !== controller || !streamingMsg) return;
						const existing =
							step.stepIndex >= 0
								? blocks.find((b) => b.type === "tool" && b.step.stepIndex === step.stepIndex)
								: undefined;
						if (existing && existing.type === "tool") {
							existing.step = step;
						} else {
							blocks.push({ type: "tool", step });
						}
						component?.scrollToEndIfFollowing(thread.id);
						renderNow();
					},
				});
				if (abortControllers.get(thread.id) !== controller || !state.threads.includes(thread)) {
					if (controller.signal.aborted) wasAborted = true;
					return;
				}
				if (result.conversationId) {
					thread.conversationId = result.conversationId;
				}
				for (const block of blocks) {
					if (block.type === "tool" && block.step.state === "ACTIVE") {
						block.step = { ...block.step, state: "DONE" };
					}
				}
				const textBlocks = blocks.filter((b): b is Extract<typeof b, { type: "text" }> => b.type === "text");
				const lastText = textBlocks.at(-1)?.text.trim() ?? "";
				const allText = textBlocks
					.map((b) => b.text.trim())
					.filter(Boolean)
					.join("\n\n");
				const finalText = result.response.trim();
				if (finalText) {
					if (textBlocks.length === 0 || (finalText !== lastText && !allText.includes(finalText))) {
						blocks.push({ type: "text", stepIndex: -1, text: finalText });
					}
					streamingMsg.text = finalText;
				} else {
					streamingMsg.text = allText || "(empty response)";
				}
				if (!blocks.some((b) => b.type === "tool")) {
					streamingMsg.blocks = undefined;
				}
			} else if (typeof ctx.modelRegistry?.streamSimple === "function") {
				const snapshot = backend.buildMainContextSnapshot(ctx.sessionManager.getBranch());
				const historySnapshot = [...thread.messages];
				streamingMsg = { role: "assistant", text: "" };
				thread.messages.push(streamingMsg);
				renderNow();
				const finalResponse = await backend.runRegistryBtwTurn({
					model: effModel,
					effort: effEffort,
					snapshot,
					messages: historySnapshot,
					signal: controller.signal,
					streamSimple: (model, context, options) =>
						ctx.modelRegistry.streamSimple(
							model,
							context,
							options as Parameters<typeof ctx.modelRegistry.streamSimple>[2],
						),
					onDelta: (delta) => {
						if (abortControllers.get(thread.id) !== controller || !streamingMsg) return;
						streamingMsg.text += delta;
						component?.scrollToEndIfFollowing(thread.id);
						renderNow();
					},
				});
				if (abortControllers.get(thread.id) !== controller || !state.threads.includes(thread)) {
					if (controller.signal.aborted) wasAborted = true;
					return;
				}
				streamingMsg.text = finalResponse || streamingMsg.text.trim() || "(empty response)";
			} else {
				thread.messages.push({
					role: "error",
					text: `Streaming is unavailable for provider "${effModel.provider}".`,
				});
			}
		} catch (err) {
			if (!state.threads.includes(thread)) return;
			if (streamingMsg) {
				const hasContent = Boolean(
					streamingMsg.text.trim() || (streamingMsg.blocks && streamingMsg.blocks.length > 0),
				);
				if (!hasContent) {
					const idx = thread.messages.indexOf(streamingMsg);
					if (idx >= 0) thread.messages.splice(idx, 1);
				} else if (streamingMsg.blocks) {
					for (const block of streamingMsg.blocks) {
						if (block.type === "tool" && block.step.state === "ACTIVE") {
							block.step = { ...block.step, state: "DONE" };
						}
					}
				}
			}
			if (controller.signal.aborted) {
				wasAborted = true;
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
				component?.scrollToEndIfFollowing(thread.id);
				renderNow();
				if (!wasAborted && thread.queuedPrompts.length > 0 && !isShutDown) {
					const nextQ = thread.queuedPrompts.shift();
					if (nextQ) {
						void submitQuestion(latestCtx ?? ctx, nextQ, thread);
					}
				}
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
		onFocus: () => focusBtw(),
		onToggleFullscreen: () => toggleFullscreen(latestCtx ?? ctx),
		onPickModel: () => {
			void pickThreadModel(latestCtx ?? ctx);
		},
		onPromoteThread: () => {
			pi.sendUserMessage("/btw promote", { expandPromptTemplates: true });
		},
		onCopyText: (text: string) => {
			void copyBtwText(text);
		},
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
				fullscreenKey,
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
			equalCenterSplit: true,
			preferredWidth: (cols, _rows, both, dockCtx) => {
				const sideRail = both || dockCtx?.farRightVisible ? computeCompactLeftWidth(cols) : 0;
				return Math.max(24, Math.floor((cols - sideRail) / 2));
			},
			getTheme: () => ctx.ui.theme,
			component: comp,
			isVisible: (w, h) => state.open && w >= MIN_COLS && h >= MIN_ROWS,
			onFocusChange: (focused) => {
				state.focused = focused;
				component?.invalidate();
			},
			onFullscreenChange: (fullscreen) => {
				if (state.fullscreen !== fullscreen) {
					state.fullscreen = fullscreen;
					component?.invalidate();
				}
			},
		});
		if (state.fullscreen) {
			dockHandle.setFullscreen(true);
		}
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
							{ fullscreenKey },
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
							width: state.fullscreen ? "100%" : "50%",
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
				dockHandle.setFullscreen(Boolean(state.fullscreen));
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
		focusBtw();
	};

	const installTerminalInput = (ctx: ExtensionContext) => {
		unsubTerminalInput?.();
		unsubTerminalInput = null;
		if (!ctx.hasUI || ctx.mode !== "tui" || typeof ctx.ui.onTerminalInput !== "function") return;
		let inBracketedPaste = false;
		unsubTerminalInput = ctx.ui.onTerminalInput((data: string) => {
			if (data.includes("\x1b[200~")) {
				inBracketedPaste = true;
			}
			if (inBracketedPaste) {
				if (data.includes("\x1b[201~")) {
					inBracketedPaste = false;
				}
				return undefined;
			}
			if (isKeyRelease(data)) return undefined;
			// Only capture Alt+F while /btw is open so the main editor keeps Alt+F word-forward otherwise.
			if (!state.open) return undefined;
			if (matchesKey(data, fullscreenKey as KeyId)) {
				toggleFullscreen(latestCtx ?? ctx);
				return { consume: true };
			}
			return undefined;
		});
	};

	const unsubClose = pi.events.on("btw:close", () => {
		closeBtw();
	});

	const unsubToggleFullscreen = pi.events.on("btw:toggle-fullscreen", () => {
		toggleFullscreen(latestCtx, { openIfClosed: true });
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
		installTerminalInput(ctx);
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
		unsubTerminalInput?.();
		unsubTerminalInput = null;
		unsubClose();
		unsubToggleFullscreen();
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
		state.fullscreen = false;
	});

	pi.registerShortcut(keymaps.toggleBtw as KeyId, {
		description: "Toggle /btw side-chat sidebar",
		handler: (ctx) => toggleBtw(ctx),
	});

	pi.registerCommand("btw", {
		description:
			"Open /btw side chat in the right sidebar (/btw [question | new [question] | fullscreen | model | promote | clear | close])",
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
			if (lower === "fullscreen" || lower === "zoom") {
				toggleFullscreen(ctx, { openIfClosed: true });
				return;
			}
			if (lower === "model" || lower === "effort") {
				if (!state.open) openBtw(ctx);
				await pickThreadModel(ctx);
				return;
			}
			if (lower === "promote") {
				await promoteActiveThread(ctx);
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
