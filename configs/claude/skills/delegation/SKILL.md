---
name: delegation
description: Dispatch work to the coder, reviewer, or adversary seats through the opencode-rescue subagent. Load this when making a dispatch, or when backend, quota, cost, model selection, or the reviewer/coder review loop for those seats comes up.
---

# Delegation

Call the `Agent` tool with `subagent_type: "opencode:opencode-rescue"` and put
the request in the prompt. Name the seat when it is not `coder`, the default.

## Seats and models

Two plans carry the seats: agy (antigravity CLI, Jio-paid Google plan) and
codex (Codex CLI, ChatGPT Plus). Each seat falls back to the other plan by
itself.

| Seat | Default | Fallback |
|---|---|---|
| `coder` | agy `gemini-helium-high` | codex `gpt-6.2-sol` high |
| `reviewer` | codex `gpt-6.3-astra` xhigh, read-only | agy `gemini-helium-xhigh` |
| `adversary` | codex `gpt-6.3-astra` xhigh, read-only | agy `gemini-helium-xhigh` |

Astra is the strongest model on either plan (AA Intelligence 62, against
Helium xhigh's 54), but it spends Plus quota fastest, so it sits on the short
read-only seats and the long coder turns stay on agy. The Google plan covers
only Gemini Helium and Hydrogen; Neon, Carbon and the Claude models in the agy TUI need
a paid Google AI Pro or Ultra plan.

`--backend agy|codex` in the rescue prompt overrides a seat's default. With an
explicit backend and no `--model`, agy runs `AGY_MODEL` (Helium high) and
codex runs its own default (`gpt-6.2-sol`) at `CODEX_EFFORT`. The standalone
`review` and `adversarial-review` commands take no `--backend`; they follow the
`reviewer` and `adversary` seat defaults unless `OPENCODE_BACKEND` is set.

The opencode backend is deprecated as of 2026-12-10. Do not pass
`--backend opencode`, do not set `OPENCODE_BACKEND=opencode`, and do not
dispatch to seats that have no agy or codex default (`adversary-deep`,
`researcher-or`), because those fall through to opencode. Its seats ran on
OpenRouter and were billed per token: `coder` muse spark, `reviewer`
GLM-5.3-Flash, `adversary` Kimi K3.1 Pro. Keep `~/.config/opencode/agent/`
anyway: the companion still reads each seat's prompt from there and prepends it
to agy and codex dispatches.

`task` accepts `--agent`, `--backend`, `--background`, `--fresh`, `--model`,
`--resume-last`, `--review-rounds`, `--task-file`, `--wait`, and `--write`.

## Job state location

Every dispatch keeps its job state in `~/.local/share/opencode-companion`,
which `modules/environment.nix` exports as `OPENCODE_COMPANION_DATA`. `oco` and
`/opencode:status` read only that folder, so a job whose state is written
anywhere else does not show up in them.

- Do not set `OPENCODE_COMPANION_DATA` on a dispatch. In particular, never point
  it at a worktree or repo path such as `<repo>/.superpowers/sdd/companion`.
- If a shell has it unset, the companion falls back to a `/tmp` folder that can
  change between calls. Set it to
  `/home/bhaswata/.local/share/opencode-companion` explicitly. Use no other path.
- If the sandbox cannot write that folder, say so and ask for it to be added to
  the write allowlist. Do not move the state somewhere writable.
- A plain `status` lists only the current Claude session's jobs. Add `--all`
  to see jobs from other sessions.

## Quota

agy and codex are already paid for, so no dispatch costs money per call. agy
has a five-hour and a weekly window, and the five-hour one runs out first; check
its TUI quota panel. Plus is the tighter of the two plans, so do not move the
coder onto codex for a large batch. Codex's limit message is matched as
`usage limit` but has not been seen live yet: if a codex seat fails on its
quota without falling back to agy, capture the message and add it to
`TRANSPORT_PATTERNS` in the plugin's `fallback.mjs`.

## Seat prompts across backends

agy and codex read none of `~/.config/opencode/agent/<name>.md`. The companion
passes the prompt body across, but `variant` and `temperature` applied on the
deprecated opencode backend only and are now ignored. Read-only seats run in agy's plan mode or codex's `read-only`
sandbox.

## The review loop

A `--write` dispatch whose diff spans more than one file or 30+ changed lines
sends that diff to the reviewer, and critical and high findings go back to the
coder. At most two rounds: review, fix, then verify the fixes. The rest is
reported to you. `--review-rounds 0` turns it off; `--review-rounds N` forces it
on and caps it at N. A loop that halts (a seat used its fallback, or an error)
is not a pass.
