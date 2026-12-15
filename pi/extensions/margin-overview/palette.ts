import { truncateToWidth, visibleWidth } from "@earendil-works/pi-tui";
import {
	createPanelTheme,
	FULL_RESET,
	type PanelColorRole,
	type PanelTheme,
	resolveAgentRole,
	SAFE_RESET,
} from "../_shared/panel-theme.ts";

export { createPanelTheme, FULL_RESET, type PanelColorRole, type PanelTheme, resolveAgentRole, SAFE_RESET };

/**
 * Paint a sidebar row of exact visible terminal width on the terminal
 * default background, keeping the left hairline border.
 */
export function paintLine(
	content: string,
	width: number,
	pt: PanelTheme,
	opts?: { borderRole?: PanelColorRole; leftChar?: string; rightPad?: number },
): string {
	const w = Math.max(1, Math.floor(width));
	const leftChar = opts?.leftChar ?? "│";
	const border = leftChar ? pt.fg(opts?.borderRole ?? "border", leftChar) : "";
	const prefix = leftChar ? `${border}  ` : "";
	const prefixWidth = leftChar ? 3 : 0;
	const rightPad = Math.max(0, opts?.rightPad ?? 2);
	const innerWidth = Math.max(0, w - prefixWidth - rightPad);

	const truncated = innerWidth > 0 ? truncateToWidth(content, innerWidth, "").replaceAll("\x1b[0m", SAFE_RESET) : "";
	const usedWidth = visibleWidth(truncated);
	const trailing = Math.max(0, w - prefixWidth - usedWidth);

	return `${prefix}${truncated}${" ".repeat(trailing)}${FULL_RESET}`;
}
