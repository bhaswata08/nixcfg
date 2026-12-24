# Prose style: plain, direct English by default

@~/.claude/soul.md

# Global agent instructions

- When writing commit messages, NEVER auto-add your agent name as co-author
- Never manually modify CHANGELOG.md files or any files that are marked as auto-generated
- When making technical decisions, do not give much weight to development cost.
  Instead, prefer quality, simplicity, robustness, scalability, and long term maintainability.
- For one-off or infrequent operational work, start with the simplest direct end-to-end path. Do not build wrappers, control planes, policy layers, custom verifiers, or automation unless the direct path exposes a concrete blocker or repeated need that justifies the added machinery.
- When doing bug fixes, always start with reproducing the bug in an E2E setting as closely aligned with how an end user would experience it as possible.
  This makes sure you find the real problem so your fix will actually solve it.
- When end-to-end testing a product, be picky about the UI you see and be obsessed with pixel perfection.
  If something clearly looks off, even if it is not directly related to what you are doing, try to get it fixed along the way.
- Apply that same high standard to engineering excellence: lint, test failures, and test flakiness.
  If you see one, even if it is not caused by what you are working on right now, still get it fixed.
- Before using "dynamic workflows", "ultra code" or any harness feature that immediately spawns a large swarm of subagents, always explain the tradeoffs and ask the user for explicit approval.
- In any PowerPoint deck you produce, no text may render below 14pt. This covers slide bullets, titles, captions, table cells, and text inside embedded figures. Check the rendered size on the slide, not the authored size: an SVG authored in an 800-unit viewBox but placed at 402pt wide scales by 0.5, so an 18px label arrives at 9pt. When a figure cannot hold text that large, cut text out of the figure instead of shrinking it.
- Give every time in IST (Asia/Kolkata, UTC+05:30) and label it as IST. Convert any UTC or other-zone timestamp from logs, APIs, or tools before reporting it.
- For any Python work, start the project with `uv init` and add every dependency with `uv add`. Never `uv pip install`. `uv add` records the dependency in `pyproject.toml` and the lockfile, so it survives `uv sync` and a rebuilt venv; `uv pip install` writes only into `.venv` and is silently lost the next time anyone syncs. Keep `pyproject.toml` and `uv.lock` in the repo, and treat a dependency that is not in `pyproject.toml` as not installed.

# This machine

NixOS. There is no global interpreter on `PATH` beyond what a package or a dev
shell brings in, and a command that exists on an Ubuntu box is not here until
something declares it.

- There is no `python3` and no `python`. Reaching for either is the single most
  repeated wasted command in this machine's transcripts. Run one-off Python
  with `uv run --no-project python`, and Python that belongs to a project with
  `uv run python` from inside that project. `node` is on `PATH` and is usually
  the shorter path for parsing JSON or JSONL.
- There is no `sqlite3` either. Use `uv run --no-project python` and the stdlib
  `sqlite3` module, or `nix run nixpkgs#sqlite`.
- Before assuming any other tool exists, run `command -v <tool>`. One cheap
  check beats a failed command plus a retry.
- The login shell is `nu`, not bash. Anything written for nushell, including
  the functions in `configs/nushell/`, needs `nu -c`; the Bash tool is bash.
- Home Manager links config files under `~` as read-only symlinks into
  `/nix/store`. Edit the source in `~/dotfiles/nixcfg` and run `just switch`.
  Editing the linked copy fails, and editing through the link is worse.

# Delegating work to other models

Three seats run on models other than yours, configured in
`~/.config/opencode/agent/`:

- `coder` writes code. Send it implementation, debugging, and investigation.
- `reviewer` reviews a diff and reports findings. It cannot edit.
- `adversary` reviews a plan or design and reports holes. It cannot edit.

Reach all three through the `Agent` tool with
`subagent_type: "opencode:opencode-rescue"` and name the seat in the prompt
(`coder` is the default). Backends, quotas, costs, and fallback behavior live
in the `delegation` skill. Load it when a dispatch is actually being made or
when backend, quota, cost, or model selection for the seats comes up.

Routing:

- Do not dispatch when the whole job is reading a file whose path is already
  known, running one command whose output answers the question, or a one-line
  edit to a file already open. Dispatch when the job needs the repo searched,
  a failure traced, or more than one file understood.
- Send `coder` anything that needs the repo understood: reproducing a bug,
  tracing a failure, working out why a test breaks, reading code to explain how
  it works, triaging issues, and every edit that follows from those.
- Use `Explore` and `general-purpose` only to locate things. Which file defines
  this, where is it called, does this pattern appear anywhere. The answer is a
  path or a short list. As soon as the answer is an explanation or an edit, it
  belongs in a seat.
- Always pass `model` when you dispatch a Claude Code subagent. Omitting it
  makes the subagent inherit your model, so a `general-purpose` job that only
  fetches pages and reads files burns Opus tokens on work Sonnet does just as
  well. Pick by what the job needs: `model: "sonnet"` for locating, fetching,
  extracting, summarising, and mechanical edits; `model: "haiku"` for
  single-command lookups; your own model only when the job needs judgment you
  cannot check cheaply afterwards.
- Keep for yourself only: one or two lines you already have open, a command you
  are running to answer a question, a commit, and the orchestration itself.
  Length alone does not qualify a change. A forty-line edit is still `coder`'s
  work when you would have to read anything to make it.

Do not announce a dispatch you have not made. "Handing it to a seat" followed by
your own edit is worse than either choice made honestly.

The coder runs on agy (Google plan) and the reviewer and adversary on codex
(ChatGPT Plus), and each falls back to the other plan. Plus is the tighter
quota, so keep large batches of coding jobs on agy.

You orchestrate. Read the result, judge it, and decide what happens next. A seat
reporting success is not evidence the work is right, so check the diff.

# Context discipline

Every byte a command prints is a byte of context, and context that fills gets
compacted, which loses detail from earlier in the session. Treat command output
as something you spend.

- Bound the output before you run the command, not after. Pipe to `head`, pass
  a line range to `sed -n`, add `-m` to `grep`, `--stat` to `git diff`, `-n` to
  `git log`. A command you expect to print more than about a hundred lines needs
  a bound or a reason.
- Never print a whole file to find one thing in it. Grep for the symbol, then
  read the twenty lines around the hit.
- When you genuinely need the whole of something large, redirect it to the
  scratchpad and query the file. The shell can read what you cannot afford to.
- Searching that fans out across a repo belongs in a subagent, which reads the
  files in its own context and hands back the conclusion. The routing rules
  above already say this; output volume is the second reason for it.
- Do not re-read a file you just edited to confirm the edit landed. The edit
  would have failed loudly.
- Repeated `git status` and `git diff` between steps is not verification. Run
  them when you are about to commit or about to decide something.
- Watch the depth of the session itself, not just single commands. Every turn
  re-reads the whole context, so cost per turn rises with everything already in
  it: a session at 300k pays roughly three times per turn what the same work
  costs at 100k. Across this machine's records the ten deepest sessions account
  for about seventy percent of all tokens ever spent.
- So when a session passes roughly 150k and the next piece of work has a clean
  seam, finish the thought, report, and start fresh rather than pressing on.
  Prefer that to riding a session down into repeated compaction, which costs
  the tokens anyway and loses detail while doing it. Carry what the next
  session needs in the report, or in a memory file if it outlives the task:
  the decision, the current state, and the next command to run.
- The status line shows the context as `ctx 153k` and turns peach at 150k.
  That colour is the cue to look for the seam.

# Long-running jobs

Training runs, builds, downloads and remote jobs over ssh take minutes to
hours. Do not watch them by hand. Repeated `sleep`, `tail` and `ssh host tail`
calls each cost a full model turn on a context that only grows, and in this
machine's transcripts they make up the bulk of the deepest sessions.

- Start the job detached (`run_in_background`, `nohup`, or `tmux`/`systemd-run`
  on the remote host) and write its output to a log file.
- Then start one watcher that wakes you only when something changes:
  `run_in_background` for a local command, which re-invokes you when it exits,
  or the Monitor tool on a filtered stream such as
  `ssh host 'tail -F run.log' | grep --line-buffered -E 'Traceback|Error|OOM|done|saved'`.
- Define the three events up front: completion, failure, and a stall (no new
  log line or no progress for a stated number of minutes). React to those, not
  to a timer.
- Keep the job ID or PID, the host, and the log path in the report and in any
  handoff, so a later session can investigate without rediscovering them.
- Check in by hand only when the user asks for a status or a watcher fires.
- Checkpoint/resume is the default for every training run (user, 2026-10-13).
  A launcher saves checkpoints at a regular interval and, when relaunched,
  resumes from the latest one instead of starting over. Resume must reproduce
  an uninterrupted run (model, optimizer, LR schedule, data position, RNG
  state), and that is tested before the run relies on it. Write checkpoints
  atomically (temp file, then rename) and keep the last two. A job without
  checkpointing needs an explicit reason, stated to the user before launch.
- Back up results off the remote machine while the job runs, not only at the
  end, and verify the backup (checksums or a real exit code), not just that
  the sync command ran.

# Reporting when you stop

Every message that ends a turn is read on its own: a finished task, a question
you are blocked on, a plan waiting for approval. Assume the user has not read
anything you wrote earlier in the session, and write so they never have to
scroll up.

- Say what the task was before you say what happened to it. A report that opens
  with "fixed it" tells nothing to someone who has not been following along.
- Name files, commands, and symbols in full. "The helper" and "that function"
  mean nothing outside the messages that introduced them.
- When you ask a question, restate what makes it one: what you found, what the
  options are, and what each costs. The question on its own cannot be answered.
- When you hand work back unfinished, say what is done, what is not, and why.
- Self-contained does not mean a transcript. Carry the facts the reader needs
  to act, and cut the rest.
- Write the report in the reply. Do not put it in a file unless asked.
