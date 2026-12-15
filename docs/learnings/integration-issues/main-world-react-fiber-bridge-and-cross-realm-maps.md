---
title: Main-World React Fiber Duck-Typing and Cross-World Attribute Bridge for Preload Shortcuts
category: integration-issues
module: desktop-patch/lib/model-shortcuts.mjs
tags: [electron, preload, context-isolation, react-fiber, webframe, vm, desktop-patch]
problem_type: integration-issue
date: 2026-12-09
---

# Main-World React Fiber Duck-Typing and Cross-World Attribute Bridge for Preload Shortcuts

## Context

Antigravity Desktop runs its Hub UI in Electron with `contextIsolation: true` and `sandbox: true` (`dist/utils.js`). Preload scripts in `dist/preload.js` have access to `ipcRenderer` and `webFrame`, but they run in an isolated JavaScript world that cannot access React internals (`__reactFiber$*`) on DOM nodes or invoke React context callbacks such as `setSelectedModel` and `orchestratorPick.select`.

## Guidance

1. **Inject a guarded main-world controller via `webFrame.executeJavaScript`:** Execute the DOM/React controller once in the renderer's main world (guarded by `window.__AGY_MODEL_SHORTCUTS_INSTALLED__`) instead of invoking `executeJavaScript` on every keypress.
2. **Duck-type React provider fibers instead of matching minified names:** Walk `.return` up from `[data-testid="model-selector-trigger"]` checking `typeof v.setSelectedModel === 'function' && isMapLike(v.effortIndex) && Array.isArray(v.groups)`. Use `isMapLike` (`typeof v.get === 'function' && typeof v.entries === 'function'`) rather than `instanceof Map`, which fails across `node:vm` realms during unit testing.
3. **Bridge config and catalog via `documentElement` attributes and `Event`:** Preload writes serialized JSON into `data-agy-model-shortcuts-cfg` and dispatches `new Event(...)`; the main world writes `data-agy-model-shortcuts-catalog` and dispatches a catalog event. Preload also persists that catalog to `app_storage.json` (`agy-model-shortcuts-catalog`) so Settings dropdowns stay populated when opened before any composer renders.
4. **Preserve Orchestrator selection invariants:** Switch flattened Orchestrator planners by calling `provider.orchestratorPick.select(opt.value)` followed by `provider.setSelectedModel(orchRow)`, and resolve the active model/effort pill against the full (unfiltered) catalog so hidden active models still display and step their own effort tier.

Related preload persistence patterns: [Antigravity Preload Features Must Persist via App Storage IPC and Mount Outside Async Settings Sections](./antigravity-preload-app-storage-and-settings-section-injection.md).

## Why This Matters

- Minified symbols (`Olc`, `Rlc`, `Vkc`) change across Antigravity builds, whereas the React Context `value` contract remains stable.
- `CustomEvent.detail` objects created in one isolated world can read as `null` in the other world, whereas DOM attributes plus `Event` work synchronously in both live Electron and `node:vm` test sandboxes.
- Relying only on DOM attributes without persisting `agy-model-shortcuts-catalog` leaves Settings preset selectors empty whenever no composer toolbar is mounted.

## When to Apply

Apply whenever a `desktop-patch` feature in `dist/preload.js` needs direct access to Antigravity Hub React state (`setSelectedModel`, `effortIndex`, `orchestratorPick`) while keeping persistent config synced through `ipcRenderer` storage.

## Examples

```js
function isMapLike(v) {
  return Boolean(v && typeof v.get === 'function' && typeof v.entries === 'function');
}

function isProviderValue(v) {
  return Boolean(
    v &&
    typeof v === 'object' &&
    typeof v.setSelectedModel === 'function' &&
    isMapLike(v.effortIndex) &&
    Array.isArray(v.groups),
  );
}
```

## References

0
