# Time Blocks checklist Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans. Steps use checkbox (`- [ ]`) syntax.

**Goal:** A daily checklist column in the Time Blocks panel whose unfinished items carry over at rollover (done items drop).
**Architecture:** `today.todos` in state.json. Pure `lib/todos.luau` holds the list logic. `ensureToday` drops it at rollover. "Reset today" carries it over.
**Tech Stack:** Luau, noctalia v5 ui (5.6.0).
**Spec:** docs/superpowers/specs/2026-12-08-timeblock-checklist-design.md

## Global Constraints
- Inputs are uncontrolled (`value` seeds once): clear the add box by changing its `key`.
- No checkbox widget: use a ghost button with glyph `square` / `square-check`.
- Never wrap `require` in `pcall`.

## Review Focus
- Old state.json with no `todos` → loads as `{}`.
- Malformed todo entries (no text, non-string text, missing id) → dropped or repaired, never crash.
- Blank / whitespace-only add → ignored; text is trimmed.
- Reset today (panel and IPC `resetToday`) → todos kept.
- Rollover (date change) → todos empty.

### Task 1: lib/todos.luau + tests
- Create `lib/todos.luau`: `normalize(raw: any, newId) -> {Todo}`, `add(list, text, newId) -> {Todo}` (trim; blank → unchanged), `toggle(list, id)`, `rename(list, id, text)` (blank → unchanged), `remove(list, id)`. All return new lists.
- Test `tests/todos_test.luau`, covering every Review Focus line that is pure.
- Run: `nix shell nixpkgs#luau -c luau tests/todos_test.luau` → all pass.

### Task 2: store and rollover
- `store.load` reads `today.todos` via `todos.normalize`. `State.today.todos` type added. `defaultState`/`generateToday` give `todos = {}`.
- Reset today in panel.luau and service.luau copies `s.today.todos` across.
- Schedule tests: rollover gives empty todos.

### Task 3: panel column
- Panel width 900. Root becomes a row: the existing column (flexGrow 1) | separator | checklist column (width ~330): header, add input (key with nonce, onSubmit add), scroll of rows [check button, rename input, trash button], done rows at opacity 0.55.
- Verify: `just switch`, reload noctalia, journalctl shows no `[luau]` errors, and test it by hand.
