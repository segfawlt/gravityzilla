import { truncateToWidth, visibleWidth } from "@earendil-works/pi-tui";
import {
	createPanelTheme,
	FULL_RESET,
	type PanelColorRole,
	type PanelTheme,
	resolveAgentRole,
	SAFE_RESET,
} from "../_shared/panel-theme.ts";

export { createPanelTheme, type PanelColorRole, type PanelTheme, resolveAgentRole };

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
	if (w <= 1 && leftChar) {
		return `${border}${FULL_RESET}`;
	}
	const prefix = leftChar ? `${border} ` : "";
	const prefixWidth = leftChar ? 2 : 0;
	const rightPad = Math.max(0, opts?.rightPad ?? 0);
	const innerWidth = Math.max(0, w - prefixWidth - rightPad);

	const truncated =
		innerWidth > 0 ? truncateToWidth(content, innerWidth, "").replaceAll(FULL_RESET, `${SAFE_RESET}\x1b[49m`) : "";
	const usedWidth = visibleWidth(truncated);
	const trailing = Math.max(0, w - prefixWidth - usedWidth);

	return `${prefix}${truncated}${" ".repeat(trailing)}${FULL_RESET}`;
}
