---
name: delegation
description: Dispatch work to the coder, reviewer, or adversary seats through the opencode-rescue subagent. Load this when making a dispatch, or when backend, quota, cost, model selection, or the reviewer/coder review loop for those seats comes up.
---

# Delegation

Call the `Agent` tool with `subagent_type: "opencode:opencode-rescue"` and put
the request in the prompt. Name the seat when it is not `coder`, the default.

## Seats and models

All three seats default to agy (the antigravity CLI, on the Jio-paid Google
plan):

- `coder`: `gemini-4-hydrogen-high`
- `reviewer`: `gemini-4-hydrogen-xhigh`, read-only (agy plan mode)
- `adversary`: `gemini-4-hydrogen-xhigh`, read-only (agy plan mode)

The plan covers only Gemini 4 Hydrogen. Neon, Carbon and the Claude models in
the agy TUI need a paid Google AI Pro or Ultra plan, and `--model` rejects them.

`--backend opencode` in the rescue prompt moves a seat to opencode, where the
seat file picks the model: `coder` muse spark, `reviewer` GLM-5.3-Flash,
`adversary` Kimi K3.1 Pro, all on OpenRouter and billed per token. The
standalone `review` and `adversarial-review` commands take no `--backend`; set
`OPENCODE_BACKEND` in the environment instead.

`--backend codex` runs a seat on the Codex CLI, on the ChatGPT plan, so it
draws on a different quota from agy. Read-only seats run under
`-s read-only` and `coder` under `-s workspace-write`. Name the model with
`--model`: `gpt-6.2-astra` scores highest (AA Intelligence 62 at xhigh, against
Hydrogen's 54), and `gpt-6.2-sol` is the faster everyday model. `CODEX_EFFORT`
sets the effort. `codex debug models` lists what the plan allows. Reach for
codex when agy's quota is spent.

`task` accepts `--agent`, `--backend`, `--background`, `--fresh`, `--model`,
`--resume-last`, `--review-rounds`, `--task-file`, `--wait`, and `--write`.

## Quota

agy is already paid for; OpenRouter is what costs money. agy quota has a
five-hour and a weekly window, and the five-hour one runs out first. All three
seats share it, so a review loop spends the coder's quota. Check the quota panel
in the agy TUI before a large batch of jobs.

## Seat prompts across backends

agy reads none of `~/.config/opencode/agent/<name>.md`. The companion passes
the prompt body across, but `variant` and `temperature` apply on opencode only.

## The review loop

A `--write` dispatch whose diff spans more than one file or 30+ changed lines
sends that diff to the reviewer, and critical and high findings go back to the
coder. At most two rounds: review, fix, then verify the fixes. The rest is
reported to you. `--review-rounds 0` turns it off; `--review-rounds N` forces it
on and caps it at N. A loop that halts (reviewer handoff, coder fallback, or an
error) is not a pass.

## Fallbacks

When agy cannot be reached, the plugin falls back by itself: `coder` to muse
spark and `adversary` to Kimi K3.1 Pro, both on OpenRouter. `reviewer` hands
back to you instead: a job that ends with a `handoff` marker wants you to run
the review on a Sonnet subagent.
