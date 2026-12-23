import { mkdtempSync, rmSync, unlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import type { ImageContent, TextContent } from "@earendil-works/pi-ai";
import type { ExtensionAPI, ExtensionContext, Theme } from "@earendil-works/pi-coding-agent";
import { Container, isKeyRelease, matchesKey, Text, type TUI } from "@earendil-works/pi-tui";
import { getActiveTui } from "../_shared/right-dock.ts";
import {
	classifyAttachment,
	findRecentScreenshots,
	isMainEditorFocused,
	parseDroppedPaths,
	probeClipboardAttachments,
	type QueuedAttachment,
	readImageAttachmentBase64,
} from "./attachments.ts";
import { runClipCommand } from "./clip.ts";
import {
	extractAssistantText,
	extractMermaidBlocks,
	MediaRegistry,
	openMediaViewer,
	renderChafaSymbols,
	transformMediaMarkdown,
} from "./preview.ts";

const TRAY_WIDGET_ID = "chat-media-attachments";
const BRACKETED_PASTE_START = "\x1b[200~";
const BRACKETED_PASTE_END = "\x1b[201~";
const MAX_PASTE_BUFFER_CHARS = 128 * 1024;
const ATTACHED_IMAGE_MARKER_RE = /^\[Attached Image #\d+: ([^\]]+)\]$/gm;

export default function chatMediaExtension(pi: ExtensionAPI) {
	const registry = new MediaRegistry();
	const tempFiles = new Set<string>();
	let sessionTmpDir: string | null = null;
	let attachments: QueuedAttachment[] = [];
	let latestCtx: ExtensionContext | null = null;
	let unsubTerminalInput: (() => void) | null = null;
	let pasteBuffer: string | null = null;
	let warnedTextOnly = false;
	let isShutDown = false;

	const ensureSessionTmpDir = (): string => {
		if (!sessionTmpDir) {
			sessionTmpDir = mkdtempSync(join(tmpdir(), "pi-chat-media-"));
		}
		return sessionTmpDir;
	};

	const trackTempFile = (filePath: string) => {
		tempFiles.add(filePath);
	};

	const unlinkIfTemp = (att: QueuedAttachment | undefined) => {
		if (!att?.isTemp) return;
		try {
			unlinkSync(att.path);
		} catch {}
		tempFiles.delete(att.path);
	};

	const clearQueuedAttachments = (unlinkTemp: boolean) => {
		if (unlinkTemp) {
			for (const att of attachments) unlinkIfTemp(att);
		}
		attachments = [];
	};

	const cleanupTempFiles = () => {
		for (const filePath of [...tempFiles]) {
			try {
				unlinkSync(filePath);
			} catch {}
			tempFiles.delete(filePath);
		}
		if (sessionTmpDir) {
			try {
				rmSync(sessionTmpDir, { recursive: true, force: true });
			} catch {}
			sessionTmpDir = null;
		}
	};

	const renderTrayWidget = (ctx: ExtensionContext | null = latestCtx) => {
		const ui = ctx?.hasUI && ctx.mode === "tui" ? ctx.ui : null;
		if (!ui) return;
		if (attachments.length === 0) {
			ui.setWidget(TRAY_WIDGET_ID, undefined);
			return;
		}
		ui.setWidget(
			TRAY_WIDGET_ID,
			(_tui: TUI, theme: Theme) => {
				const container = new Container();
				const chips = attachments
					.map((att, idx) => `[${idx + 1}] ${basename(att.path)}${att.kind === "image" ? "" : " (file)"}`)
					.join(" · ");
				container.addChild(new Text(theme.fg("muted", `attachments: ${chips}  (/attach manage)`), 0, 0));

				const latestImage = [...attachments].reverse().find((a) => a.kind === "image");
				if (latestImage) {
					const preview = renderChafaSymbols(latestImage.path, { cols: 18, rows: 5 });
					if (preview) {
						// Cap strictly so widget height stays <= 8 rows above the editor.
						for (const line of preview.slice(0, 6)) {
							container.addChild(new Text(line, 0, 0));
						}
					}
				}
				return container;
			},
			{ placement: "aboveEditor" },
		);
	};

	const queuePaths = (paths: readonly string[], isTemp: boolean, ctx: ExtensionContext): number => {
		let added = 0;
		for (const p of paths) {
			if (attachments.some((a) => a.path === p)) continue;
			attachments.push(classifyAttachment(p, isTemp));
			added++;
		}
		if (added > 0) renderTrayWidget(ctx);
		return added;
	};

	const notifyRejected = (rejected: readonly string[], ctx: ExtensionContext) => {
		if (rejected.length === 0) return;
		const names = rejected.map((p) => basename(p)).join(", ");
		ctx.ui.notify(`Blocked protected path(s): ${names}`, "warning");
	};

	const handleClipboardProbe = (ctx: ExtensionContext, notifyIfEmpty: boolean): boolean => {
		const probed = probeClipboardAttachments({
			cwd: ctx.cwd,
			tmpDir: ensureSessionTmpDir(),
			trackTempFile,
		});
		if (!probed || (probed.paths.length === 0 && probed.rejectedProtected.length === 0)) {
			if (notifyIfEmpty) {
				ctx.ui.notify("No file or image found on clipboard.", "info");
			}
			return false;
		}
		notifyRejected(probed.rejectedProtected, ctx);
		if (probed.paths.length > 0) {
			queuePaths(probed.paths, probed.isTemp, ctx);
		}
		return true;
	};

	const buildQueueSubmission = async (
		caption: string,
		ctx: ExtensionContext,
		existingImages?: readonly ImageContent[],
	): Promise<{ text: string; images: ImageContent[] }> => {
		const vision = Boolean(ctx.model?.input?.includes("image"));
		const images: ImageContent[] = [...(existingImages ?? [])];
		const textParts: string[] = [];
		const currentQueue = attachments;
		clearQueuedAttachments(false);
		renderTrayWidget(ctx);

		let droppedVisionImage = false;
		for (const att of currentQueue) {
			if (att.kind === "image") {
				const item = registry.register({
					kind: "image",
					label: basename(att.path),
					filePath: att.path,
				});
				if (vision) {
					const payload = await readImageAttachmentBase64(att.path);
					if (payload) {
						images.push(payload);
						textParts.push(`[Attached Image #${item.id}: ${att.path}]`);
						continue;
					}
				}
				droppedVisionImage = true;
				textParts.push(`<attached_file path="${att.path}" />`);
			} else {
				textParts.push(`<attached_file path="${att.path}" />`);
			}
		}

		if (droppedVisionImage && !warnedTextOnly) {
			warnedTextOnly = true;
			ctx.ui.notify("Active model is text-only; sending image path(s) as file references.", "warning");
		}

		const suffix = textParts.join("\n");
		const nextText = caption.trim() ? `${caption}\n\n${suffix}` : suffix;
		return { text: nextText, images };
	};

	const handlePasteComplete = (
		fullContent: string,
		trailing: string,
		ctx: ExtensionContext,
		wasSingleChunk: boolean,
	) => {
		const parsed = parseDroppedPaths(fullContent, ctx.cwd);
		if (!parsed) {
			if (wasSingleChunk && !trailing) return undefined;
			return { data: `${BRACKETED_PASTE_START}${fullContent}${BRACKETED_PASTE_END}${trailing}` };
		}
		if (parsed.rejectedProtected.length > 0) {
			notifyRejected(parsed.rejectedProtected, ctx);
		}
		if (parsed.paths.length > 0) {
			const added = queuePaths(parsed.paths, false, ctx);
			if (added > 0) {
				ctx.ui.notify(`Attached ${added} item${added === 1 ? "" : "s"} (/attach manage).`, "info");
			}
		}
		return trailing ? { data: trailing } : { consume: true };
	};

	const installTerminalInput = (ctx: ExtensionContext) => {
		unsubTerminalInput?.();
		unsubTerminalInput = null;
		pasteBuffer = null;
		if (!ctx.hasUI || ctx.mode !== "tui" || typeof ctx.ui.onTerminalInput !== "function") return;
		const pasteKeys: readonly string[] = process.platform === "win32" ? ["alt+v", "ctrl+v"] : ["ctrl+v"];

		unsubTerminalInput = ctx.ui.onTerminalInput((data: string) => {
			if (pasteBuffer !== null) {
				const endIdx = data.indexOf(BRACKETED_PASTE_END);
				if (endIdx < 0) {
					pasteBuffer += data;
					if (pasteBuffer.length > MAX_PASTE_BUFFER_CHARS) {
						const flushed = `${BRACKETED_PASTE_START}${pasteBuffer}`;
						pasteBuffer = null;
						return { data: flushed };
					}
					return { consume: true };
				}
				const fullContent = pasteBuffer + data.slice(0, endIdx);
				const trailing = data.slice(endIdx + BRACKETED_PASTE_END.length);
				pasteBuffer = null;
				return handlePasteComplete(fullContent, trailing, ctx, false);
			}

			if (!isMainEditorFocused(getActiveTui())) return undefined;

			const startIdx = data.indexOf(BRACKETED_PASTE_START);
			if (startIdx >= 0) {
				const afterStart = data.slice(startIdx + BRACKETED_PASTE_START.length);
				const endIdx = afterStart.indexOf(BRACKETED_PASTE_END);
				if (endIdx < 0) {
					pasteBuffer = afterStart;
					return { consume: true };
				}
				const fullContent = afterStart.slice(0, endIdx);
				const trailing = afterStart.slice(endIdx + BRACKETED_PASTE_END.length);
				return handlePasteComplete(fullContent, trailing, ctx, startIdx === 0 && !trailing);
			}

			if (isKeyRelease(data)) return undefined;
			if (!pasteKeys.some((k) => matchesKey(data, k as Parameters<typeof matchesKey>[1]))) {
				return undefined;
			}
			return handleClipboardProbe(ctx, false) ? { consume: true } : undefined;
		});
	};

	const pickRecentScreenshot = async (ctx: ExtensionContext): Promise<void> => {
		const shots = findRecentScreenshots();
		if (shots.length === 0) {
			ctx.ui.notify("No recent screenshots found.", "info");
			return;
		}
		const labels = shots.map((p) => `${basename(p)} — ${p}`);
		const picked = await ctx.ui.select("Recent screenshots", labels);
		if (!picked) return;
		const idx = labels.indexOf(picked);
		const target = idx >= 0 ? shots[idx] : undefined;
		if (target) {
			queuePaths([target], false, ctx);
		}
	};

	const sendQueuedNow = async (caption: string, ctx: ExtensionContext): Promise<void> => {
		if (attachments.length === 0) {
			ctx.ui.notify("No queued attachments to send.", "info");
			return;
		}
		const built = await buildQueueSubmission(caption, ctx);
		const content: string | (TextContent | ImageContent)[] =
			built.images.length > 0 ? [{ type: "text", text: built.text }, ...built.images] : built.text;
		pi.sendUserMessage(content, ctx.isIdle() ? {} : { deliverAs: "followUp" });
	};

	const openAttachMenu = async (args: string, ctx: ExtensionContext): Promise<void> => {
		const sub = args.trim();
		if (sub) {
			const lower = sub.toLowerCase();
			if (lower === "clear") {
				clearQueuedAttachments(true);
				renderTrayWidget(ctx);
				ctx.ui.notify("Cleared queued attachments.", "info");
				return;
			}
			if (lower === "clipboard") {
				handleClipboardProbe(ctx, true);
				return;
			}
			if (lower === "recent") {
				await pickRecentScreenshot(ctx);
				return;
			}
			if (lower === "send" || lower.startsWith("send ")) {
				await sendQueuedNow(sub.slice(4).trim(), ctx);
				return;
			}
			const parsed = parseDroppedPaths(sub, ctx.cwd);
			if (!parsed) {
				ctx.ui.notify(`File not found: ${sub}`, "warning");
				return;
			}
			notifyRejected(parsed.rejectedProtected, ctx);
			if (parsed.paths.length > 0) {
				queuePaths(parsed.paths, false, ctx);
			}
			return;
		}

		if (!ctx.hasUI) return;
		const options = [
			"Paste from clipboard",
			"Pick recent screenshot",
			...(attachments.length > 0 ? ["Send queued attachments…", "Manage / remove queued", "Clear all queued"] : []),
		];
		const choice = await ctx.ui.select("Attachments (/attach)", options);
		if (!choice) return;

		if (choice === "Paste from clipboard") {
			handleClipboardProbe(ctx, true);
			return;
		}

		if (choice === "Pick recent screenshot") {
			await pickRecentScreenshot(ctx);
			return;
		}

		if (choice === "Send queued attachments…") {
			const caption = (await ctx.ui.input("Optional caption for attachments", "Describe or leave blank…")) ?? "";
			await sendQueuedNow(caption, ctx);
			return;
		}

		if (choice === "Clear all queued") {
			clearQueuedAttachments(true);
			renderTrayWidget(ctx);
			ctx.ui.notify("Cleared queued attachments.", "info");
			return;
		}

		if (choice === "Manage / remove queued") {
			for (;;) {
				if (attachments.length === 0) return;
				const items = [
					...attachments.map((att, i) => `Remove [${i + 1}] ${basename(att.path)} (${att.kind})`),
					"Done",
				];
				const picked = await ctx.ui.select("Queued attachments", items);
				if (!picked || picked === "Done") return;
				const idx = items.indexOf(picked);
				if (idx >= 0 && idx < attachments.length) {
					const [removed] = attachments.splice(idx, 1);
					unlinkIfTemp(removed);
					renderTrayWidget(ctx);
				}
			}
		}
	};

	const openViewCommand = async (args: string, ctx: ExtensionContext): Promise<void> => {
		const parts = args.trim().split(/\s+/).filter(Boolean);
		let openExternal = false;
		let wantLatest = false;
		let idArg = "";
		for (const p of parts) {
			const lower = p.toLowerCase();
			if (lower === "open") openExternal = true;
			else if (lower === "latest") wantLatest = true;
			else if (/^\d+$/.test(p)) idArg = p;
		}

		const items = registry.list();
		if (items.length === 0) {
			ctx.ui.notify("No images or diagrams recorded in this session yet.", "info");
			return;
		}

		const appearance: "dark" | "light" = ctx.ui.theme?.appearance === "light" ? "light" : "dark";
		const viewerOpts = { openExternal, appearance, tmpDir: ensureSessionTmpDir(), trackTempFile };
		if (wantLatest) {
			const target = registry.latest();
			if (target) {
				openMediaViewer(target, ctx, viewerOpts);
			}
			return;
		}
		if (idArg) {
			const target = registry.get(Number.parseInt(idArg, 10));
			if (!target) {
				ctx.ui.notify(`Media #${idArg} not found.`, "warning");
				return;
			}
			openMediaViewer(target, ctx, viewerOpts);
			return;
		}

		const newestFirst = [...items].reverse();
		const labels = newestFirst.map((item) => `#${item.id} (${item.kind}) ${item.label}`);
		const picked = await ctx.ui.select("View media (/view)", labels);
		if (!picked) return;
		const idx = labels.indexOf(picked);
		const target = idx >= 0 ? newestFirst[idx] : undefined;
		if (target) {
			openMediaViewer(target, ctx, viewerOpts);
		}
	};

	pi.registerMarkdownTransformer(
		(markdown, context) =>
			transformMediaMarkdown(markdown, context, {
				registry,
				cwd: latestCtx?.cwd ?? process.cwd(),
				appearance: latestCtx?.ui.theme?.appearance === "light" ? "light" : "dark",
				availableWidth: context.availableWidth,
				tmpDir: ensureSessionTmpDir(),
				trackTempFile,
			}),
		{ messageTypes: ["user", "assistant", "custom", "summary"] },
	);

	pi.on("message_end", (event) => {
		const msg = event.message as { role?: unknown; content?: unknown } | undefined;
		if (msg?.role !== "assistant") return;
		const text = extractAssistantText(msg.content);
		for (const block of extractMermaidBlocks(text)) {
			registry.register({ kind: "mermaid", label: "Mermaid diagram", source: block });
		}
	});

	pi.on("input", async (event, ctx) => {
		latestCtx = ctx;
		if (event.source === "extension") {
			return { action: "continue" };
		}
		// Never swallow queued attachments on slash commands (/compact, /status, /attach, etc.).
		if (event.text.trim().startsWith("/")) {
			return { action: "continue" };
		}

		if (attachments.length === 0) {
			const vision = Boolean(ctx.model?.input?.includes("image"));
			if (vision && !event.images?.length && event.text.includes("[Attached Image #")) {
				const restoredImages: ImageContent[] = [];
				for (const match of event.text.matchAll(ATTACHED_IMAGE_MARKER_RE)) {
					const pathStr = match[1]?.trim();
					if (!pathStr) continue;
					const payload = await readImageAttachmentBase64(pathStr);
					if (payload) restoredImages.push(payload);
				}
				if (restoredImages.length > 0) {
					return { action: "transform", text: event.text, images: restoredImages };
				}
			}
			return { action: "continue" };
		}

		const built = await buildQueueSubmission(event.text, ctx, event.images);
		return {
			action: "transform",
			text: built.text,
			...(built.images.length > 0 ? { images: built.images } : {}),
		};
	});

	const unsubAttach = pi.events.on("chat-media:attach", () => {
		if (!isShutDown) pi.sendUserMessage("/attach", { expandPromptTemplates: true });
	});
	const unsubView = pi.events.on("chat-media:view", () => {
		if (!isShutDown) pi.sendUserMessage("/view", { expandPromptTemplates: true });
	});
	const unsubClip = pi.events.on("chat-media:clip", () => {
		if (!isShutDown) pi.sendUserMessage("/clip", { expandPromptTemplates: true });
	});

	pi.registerCommand("attach", {
		description:
			"Attach clipboard image/files or recent screenshots (/attach [clipboard | recent | send [caption] | <path> | clear])",
		handler: async (args, ctx) => openAttachMenu(args ?? "", ctx),
	});
	pi.registerCommand("attachments", {
		description: "Alias for /attach — manage queued attachments",
		handler: async (args, ctx) => openAttachMenu(args ?? "", ctx),
	});
	pi.registerCommand("view", {
		description: "Open recorded image or diagram full-resolution (/view [open] [latest | <id>])",
		handler: async (args, ctx) => openViewCommand(args ?? "", ctx),
	});
	pi.registerCommand("clip", {
		description: "Copy code block or assistant reply to clipboard (/clip [code | latest | <N>])",
		handler: async (args, ctx) => runClipCommand(args ?? "", ctx),
	});

	pi.on("session_start", (_event, ctx) => {
		isShutDown = false;
		latestCtx = ctx;
		pasteBuffer = null;
		clearQueuedAttachments(true);
		registry.clear();
		warnedTextOnly = false;
		renderTrayWidget(ctx);
		installTerminalInput(ctx);
	});

	pi.on("session_shutdown", () => {
		isShutDown = true;
		pasteBuffer = null;
		unsubTerminalInput?.();
		unsubTerminalInput = null;
		unsubAttach();
		unsubView();
		unsubClip();
		clearQueuedAttachments(true);
		registry.clear();
		renderTrayWidget(latestCtx);
		cleanupTempFiles();
		latestCtx = null;
	});
}
