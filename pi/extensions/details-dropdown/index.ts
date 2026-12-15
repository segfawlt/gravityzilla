import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import type { TUI } from "@earendil-works/pi-tui";
import { getActiveTui, setActiveTui } from "../_shared/right-dock.ts";
import { DetailsDropdownController } from "./controller.ts";

export default function detailsDropdownExtension(pi: ExtensionAPI) {
	const controller = new DetailsDropdownController({ hint: "click" });
	let attachPromise: Promise<void> | null = null;

	const ensureAttached = async (ctx: ExtensionContext): Promise<void> => {
		if (ctx.mode !== "tui") return;
		let tui = getActiveTui();
		if (tui && controller.attach(tui)) return;
		if (attachPromise) return attachPromise;

		attachPromise = (async () => {
			try {
				tui = await ctx.ui.custom<TUI>(
					(t, _theme, _kb, done) => {
						done(t);
						return { render: () => [], invalidate() {} };
					},
					{ overlay: true, overlayOptions: { visible: () => false } },
				);
				if (tui) {
					setActiveTui(tui);
					controller.attach(tui);
				}
			} catch {
				// Non-interactive or UI unavailable
			} finally {
				attachPromise = null;
			}
		})();

		return attachPromise;
	};

	pi.registerMarkdownTransformer((markdown, context) => controller.transform(markdown, context.isStreaming), {
		messageTypes: ["assistant", "custom", "summary"],
	});

	pi.registerCommand("details", {
		description: "Toggle collapsible <details> blocks (/details [latest | expand | collapse])",
		handler: async (args, ctx) => {
			await ensureAttached(ctx);
			const sub = (args ?? "").trim().toLowerCase();
			if (sub === "expand" || sub === "open" || sub === "all") {
				const count = controller.setAll(true);
				ctx.ui.notify(
					count > 0
						? `Expanded ${count} details block${count === 1 ? "" : "s"}.`
						: "Details blocks set to expanded.",
					"info",
				);
				return;
			}
			if (sub === "collapse" || sub === "close" || sub === "none") {
				const count = controller.setAll(false);
				ctx.ui.notify(
					count > 0
						? `Collapsed ${count} details block${count === 1 ? "" : "s"}.`
						: "Details blocks set to collapsed.",
					"info",
				);
				return;
			}
			const res = controller.toggleLatest();
			if (!res.toggled) {
				ctx.ui.notify("No collapsible details blocks in this chat.", "info");
			}
		},
	});

	pi.on("session_start", (_event, ctx) => {
		controller.reset();
		void ensureAttached(ctx);
	});

	pi.on("session_tree", (_event, ctx) => {
		void ensureAttached(ctx);
	});

	pi.on("agent_end", (_event, ctx) => {
		void ensureAttached(ctx);
	});

	pi.on("session_shutdown", () => {
		controller.detach();
	});
}
