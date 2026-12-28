---
name: lens-ui-a11y-i18n
description: "[lens:review] Audit whole-page keyboard navigation, shortcut/focus steals and focus restoration, accessible names and contrast, reduced-motion compliance, hardcoded UI copy, and locale-safe formatting."
lens: review
disable-slash-command: true
---

# UI Accessibility & i18n Review Lens (`[lens:review]`)

Verify whole-page keyboard flow, focus capture/return, accessible names, contrast, reduced motion, localized copy, and locale-safe formatting across every user-facing surface.

## When to Attach

- New or edited pages, dialogs, drawers, menus, popovers, forms, tables, or async loading flows.
- Changes to global/window shortcuts, key handlers, focus management, or custom clickable containers.
- Theme, color, icon-button, animation/transition, layout-width, or touch-target changes.
- Added or edited user-facing copy, errors, notifications, emails, push messages, AI/tool output, or exports.
- Locale catalogs, pluralization branches, fallback rules, or date/number/percent/currency formatting.
- Any UI change writing translated strings into storage or seeded catalog tables.

## Candidate-Ledger Protocol

1. Read repo UI/style/a11y/translation rules, touched components, shared primitives, and locale config first.
2. Log every suspected hazard in a numbered **Candidate Ledger** (`# | Surface / Files | Hypothesis | Status | Evidence`).
3. Mark an entry `FALSIFIED` **only** with exact `file:line` proof (or live snapshot/computed output):
   - Keyboard, shortcut, and focus checks: enumerate the full focusable control set `[A, B]` (buttons, inputs, sliders, menus) and trace both open and close or partial-update transitions.
   - Multi-surface/theme checks: check at least two surfaces or themes `[A, B]` (light/dark, web/API, mobile/narrow width).
   - Locale/i18n checks: trace at least two locale variants `[A, B]` (including a plural or non-English length/word-order case) and check with fallback disabled.
4. Tag surviving findings `Observed` (live browser/runtime snapshot, screenshot, or locale render) or `Inferred` (`file:line` source trace — source reading alone cannot prove focus, contrast, or announcements).
5. Prefer shared-component fixes over per-page patches; record exact pages/surfaces walked and report `Dropped: N (reasons)`.

## Core Defect Table

| Hazard | Concrete Evidence to Trace | Minimal Structural Fix |
| --- | --- | --- |
| Non-semantic clickable control | Click/press handler on `div`, `span`, or generic container lacking keyboard role/activation outside a real button | Use native button/link semantics or add role, `tabIndex`, and `Enter`/`Space` handling in shared control |
| Broken keyboard / focus trap | Action unreachable via `Tab`/`Enter`/`Space`/arrows/`Escape`, positive `tabindex`, or focus trapped inside widget | Restore natural DOM/reading order, remove positive `tabindex`, and support `Escape` exit |
| Shortcut or live-update focus steal | Global/window shortcut intercepts `Space`/`Enter`/`Escape`/arrows from focused control `[A, B]`, pointer click/outside press leaves stale keyboard focus, or async list steals focus | Scope shortcuts away from interactive controls, clear/park stale focus on pointer presses, and announce async changes without moving focus |
| Missing focus capture / return | Sheet, modal, or menu fails to focus on open, fails to return to trigger on close, or loses focus on partial update | Capture opener on open, move focus into overlay, restore on close, and keep stable keys on updates |
| Missing focus indicator | Outline removed (`outline: none` / zero ring) with no high-contrast visible replacement across themes `[A, B]` | Add a visible focus-visible ring meeting contrast against both light and dark surfaces |
| Missing accessible name | Icon-only button, input, image, or figure lacks accessible name, label, or `alt` (decorative image lacks empty `alt`) | Add localized accessible name, explicit label binding, figure label, or `alt=""` if decorative |
| Broken headings / landmarks | Missing or duplicate `h1`, skipped heading levels, missing nav/main landmarks, or visual list/table lacking semantics | Use one `h1`, ordered headings, landmarks, and semantic list/table markup |
| Unlinked or silent form errors | Error lacks text tied to its field, required/invalid states unexposed, or submission failure is unannounced | Tie error text via `aria-describedby` / label ref, set `aria-invalid`/`required`, and announce errors |
| Low contrast / color-only cue | Text or control contrast below WCAG AA in any theme `[A, B]`; status or delta signaled solely by hue | Adjust theme tokens to WCAG AA and pair color with text, icon, or sign cue |
| Ignored reduced motion | Non-essential transitions/animations run when `prefers-reduced-motion: reduce` is active | Gate non-essential motion off inside reduced-motion preference rule in shared primitives |
| Small or overlapping target | Touch target under `24 px` or hitbox overlaps neighboring control at `320 px` width or `200%` zoom | Enlarge target/padding to `>= 24 px` and add spacing in shared layout component |
| Mismatched page language | Document/root `lang` attribute missing or disagrees with rendered locale `[A, B]` | Bind root `lang` dynamically from the active resolved locale |
| Hardcoded user-facing copy | Literal text in template, flash, error, notification, or a11y attribute bypassing translation lookup | Look up copy at the transport layer across every supported locale in the same change |
| Empty, fuzzy, or missing surface | Fallback-off render shows key/empty/fuzzy entry, or web is localized while API/GraphQL/email/AI tool is not | Fill every locale catalog entry, review fuzzy matches, and localize each user-facing transport |
| Concatenated sentence or naive plural | Strings assembled from translated fragments or `count == 1` branching around two literals | Replace with one keyed message containing named bindings and locale-aware plural rules |
| Hand-formatted locale values | Dates, numbers, percentages, or currencies formatted via string templates or fixed separators | Route through the shared formatter accepting resolved locale and display currency |
| Stored text or wrong locale source | Translated string saved to DB; email/push/chat rendered with process locale instead of recipient locale | Store `{kind, native values}` and translate on read using the recipient's stored locale |
| Single-language catalog copy | Seeded catalog names/descriptions exist only in default language | Key each record to a message ID or store per-locale values read through fallback chain |

For full static-lead probes, 10-lens page walkthroughs, i18n surface matrices, and verification recipes, read [references/deep-checks.md](references/deep-checks.md).
