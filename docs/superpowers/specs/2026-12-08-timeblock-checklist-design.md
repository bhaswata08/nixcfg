# Time Blocks: daily checklist

**Intent.** A checklist for today, edited in the Time Blocks panel next to the schedule. At rollover, done items drop and unfinished ones carry over to the new day.

**Approaches.** (1) Store it in `today.todos`, so the existing `ensureToday` rollover handles it with a few lines. (2) A top-level `todos` key with its own date, which duplicates the rollover logic. Picked (1).

**Design.**
- Data: `today.todos = { {id, text, done} }`, cleaned in `store.load`. A missing key loads as `{}`.
- Logic: pure `lib/todos.luau` (normalize, add, toggle, rename, remove), with luau tests.
- Panel: about 900px wide. Schedule on the left, "Today's checklist" on the right: an input that adds on Enter, then rows with checkbox, editable text and delete. Done items dimmed.
- "Reset today" keeps the checklist (Claude's call). Rollover drops done items and carries the rest over (user request, 2026-12-10).

**Non-goals.** Carry-over of unchecked items, linking todos to blocks, IPC, a bar widget count.
