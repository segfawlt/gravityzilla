# UI Accessibility & i18n Deep Checks

Exhaustive whole-page accessibility and localization audit guide for deep reviews and `/interrogate` seats. Read `AGENTS.md`, UI/style/motion/color rules, modal and menu conventions, and translation guidelines first.

## 1. Accessibility Scope and Static Leads

A single-component audit checks one control; this audit checks the whole page and flow a person crosses. Source inspection generates leads only — it never proves focus order, computed contrast, layout overflow, or screen-reader announcements. Always verify on the running app via browser/accessibility tools (snapshot + screenshot) when available.

Rank pages by user flow:
1. Sign-in / authentication.
2. Onboarding / first run.
3. Core daily task.
4. Checkout, billing, or irreversible action.

Static search leads (open every hit; a hit inside a real button or fixed in a shared primitive changes the verdict):
- Click or pointer handlers attached to non-interactive containers (`div`, `span`, generic box/card items).
- Buttons or controls whose only child is an icon/SVG with no text or accessible-name attribute.
- Images lacking `alt` (or equivalent description), and form controls lacking an associated label.
- CSS/style rules clearing focus outlines (`outline: none`, `outline: 0`, suppressed focus ring) without a visible replacement.
- Positive `tabindex` values (`tabindex="1"`, `tabindex="2"`, etc.) overriding natural reading order.
- Global/window keydown listeners or shortcut bindings without guards checking whether focus sits inside an input, button, slider, dropdown, or dialog.

## 2. Whole-Page Keyboard, Focus, and Shortcut Checks

Walk every target page first with keyboard only across all themes, at `320 px` narrow width, and at `200%` text zoom, then run a pointer-to-keyboard pass to confirm clicks do not leave stale keyboard focus. Record every page walked; never certify the whole app from one screen.

Trace these concrete scenarios:
- **Reach and operate:** traverse every control with `Tab` / `Shift+Tab`, activate with `Enter` and `Space`, step composite widgets (tabs, menus, listboxes, sliders, radio groups) with arrow keys, and dismiss overlays with `Escape`.
- **No keyboard traps:** verify focus can enter and leave every modal, popover, editor, embedded frame, and drawer intentionally; verify hidden/collapsed panels are unfocusable (`inert` / `display: none` / disabled).
- **Reading order & visibility:** compare visual reading order against actual `Tab` stop order; confirm every focused stop renders a visible indicator in every theme `[A, B]`.
- **Shortcut steals & stale pointer focus:** with focus placed on `[A]` text input and `[B]` button/slider/dropdown, press `Space`, `Enter`, `Escape`, and arrow keys; confirm window-level shortcuts do not hijack control input. Then click non-text canvas/handle/backdrop areas after focusing `[A, B]` and confirm stale keyboard focus clears or parks so subsequent keys do not fire the prior control.
- **Open capture and close return:** open a dialog, sheet, or menu via keyboard trigger; verify focus moves inside immediately, stays scoped while open, and returns to the exact opener on `Escape`, cancel, or confirm.
- **Partial-update survival:** trigger an inline validation error, filter update, pagination change, or async refresh; verify focus stays on the active control (or moves deliberately if removed) rather than resetting to document root.

## 3. Semantics, Forms, Contrast, Live Updates, Motion, Targets, and Language

| Lens | Pass Condition | Common Failure Trap |
| --- | --- | --- |
| Names | Every control, icon button, input, image, and figure announces what it does | Generic `"Close"`/`"More"` ambiguity in repeated rows, raw icon names, decorative icons read aloud |
| Structure | Exactly one `h1`, monotonic heading levels, landmarks (`nav`, `main`), real lists and tables | Skipping `h2` -> `h4` for styling, `div` grids impersonating tables, multiple `main` landmarks |
| Forms | Error text tied to its field, required/invalid states exposed, error summary/live announcement | Color-only red border, placeholder used as label, error cleared silently without announcing |
| Color | Text and non-text control contrast meets WCAG AA in every theme `[A, B]`; meaning never by color alone | Disabled-looking body text, muted placeholder/label failing AA, status dots or `+/-` deltas using only hue |
| Live updates | Toasts, loading states, and async results announced via live region; live list updates never steal focus | Ephemeral toast disappears before reading, aggressive `assertive` region spamming, focus pulled to new row |
| Motion | `prefers-reduced-motion: reduce` disables or simplifies non-essential motion | JS-driven transitions/spinners ignoring media query, parallax/slide loops running unconditionally |
| Target | Touch targets `>= 24 px` with no overlap against neighboring controls | Dense icon rows, tiny clear `x` buttons, or narrow `320 px` wrapping overlapping hitboxes |
| Language | Page/root `lang` matches the rendered locale | Hardcoded `lang="en"` when viewing translated routes, different-language embedded block lacking local `lang` |

Edge-case traps:
- Verify disabled/read-only controls do not leave phantom clickable handlers or misleading descriptions.
- Verify dark-mode and high-contrast themes independently; passing light mode proves nothing about dark mode.
- Check `200%` zoom and `320 px` viewport for horizontal scroll clipping, hidden sticky headers, or obscured focus rings.
- Fix root causes inside shared components so every consuming page inherits the repair.

Report each a11y failure with: page + step, WCAG criterion, owner component, minimal repair, and proof (snapshot/DOM/screenshot).

## 4. i18n Discovery and Classification

Identify supported locales, fallback chains, and catalog formats from configuration first. Cover **every** user-facing surface:
- Web/desktop/mobile UI templates and accessibility attributes (`aria-label`, `alt`, `title`, placeholders).
- HTTP, RPC, and GraphQL error messages.
- Email, push notifications, SMS/chat/messaging channels.
- AI/agent/MCP tool user-facing output, exports (CSV/PDF), and share pages.

Out of scope (skip unless explicitly requested): internal log lines, developer docs, operator-only debug views, and opaque provider IDs. Legal documents follow the repository's own approval process.

Search leads:
- Hardcoded UI literals in templates, flash messages, error builders, toast calls, and accessibility props.
- String concatenation/interpolation wrapping translated fragments.
- Hand-rolled date, time, number, percentage, or currency format calls (`toFixed`, manual `/`, `-`, `$`, `%`, custom month maps).
- Catalog diff across every locale: keys present in default locale but missing, empty, or marked fuzzy in another; missing plural categories for non-English locales.
- Render paths executed with fallback **disabled** to expose hidden leaks masked by default-language fallback.

Classify every candidate:

| Class | Evidence | Repair |
| --- | --- | --- |
| Hard-coded copy | Literal user text in template, flash, error, notification, or a11y prop | Move to transport lookup across all supported locales in the same change |
| Empty or fuzzy entry | Fallback-off render prints raw key, blank string, or unreviewed guess | Translate entry and confirm fuzzy matches with reviewer |
| Built sentence | Concatenation/interpolation of translated fragments | One keyed message with named bindings (word order differs per locale) |
| Plural bug | `count == 1` ternary/branch over two literals | Use locale-aware plural rules covering all categories of supported locales |
| Hand formatting | Manual date, number, percent, or currency formatting | Use shared locale formatter with resolved locale and display currency |
| Stored text | Translated string written to DB/storage column | Store `{kind, native values}`; translate on read (flag existing rows for decision) |
| Wrong locale source | Email, push, or chat message rendered in process/default locale | Resolve and pass the recipient's stored locale |
| Catalog copy | Seeded record name/description exists in one language only | Key records to message IDs or store per-locale values |
| Missing surface | Web translated, API/GraphQL error or AI tool untranslated | Localize at each transport that reaches users |

## 5. Locale Matrix, Verification Recipes, and Reporting

Rank i18n findings by reach:
1. Onboarding and authentication.
2. Checkout / billing / core actions.
3. Notifications (email, push, chat, async alerts).
4. Settings and secondary screens.

Verification recipes (run against real render paths, not key-existence grep alone):
- **Fallback-off render:** render each changed route, error, email, export, and tool message across every supported locale `[A, B, ...]` with fallback disabled; assert no raw keys, blank strings, or default-locale leaks.
- **Plural and binding check:** test `0`, `1`, `2`, and a large count (plus locale-specific few/many categories where supported) with non-trivial named bindings.
- **Formatting parity:** render a sample date, decimal, percent, and multi-currency amount in at least two locales `[A, B]` (different decimal/thousand separators and symbol placement).
- **Length/overflow check:** inspect the longest supported translation (or expanded pseudo-locale) inside fixed buttons, tabs, nav items, and `320 px` containers for clipping, overlap, or broken wrapping.
- **Recipient-locale check:** trigger a background email/notification for a non-default-locale recipient while the worker/process default stays on another locale; assert recipient language.

Report each i18n site with: surface, expected string per locale (or missing plural/format spec), message key, owner file, and test assertion. Separate `Observed` live-render failures from `Inferred` static leads; route domain-layer copy back to presentation-boundary checks.

<!-- Distilled and adapted from gkpacker/skills (MIT License, Copyright (c) 2026 Gabriel Packer). -->
