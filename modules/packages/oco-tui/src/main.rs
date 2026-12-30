mod kill;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Stdout};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Cell, Paragraph, Row, Table, TableState},
    Frame, Terminal,
};
use serde::Deserialize;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

// Tokyo Night palette (fixed 24-bit truecolor to avoid wallust ANSI remapping)
const ACCENT: Color = Color::Rgb(125, 207, 255); // #7dcfff
const DIM: Color = Color::Rgb(86, 95, 137); // #565f89
const WARN: Color = Color::Rgb(224, 175, 104); // #e0af68
const BG_DARK: Color = Color::Rgb(26, 27, 38); // #1a1b26
const FG: Color = Color::Rgb(192, 202, 245); // #c0caf5
const ERROR: Color = Color::Rgb(247, 118, 142); // #f7768e
const OK: Color = Color::Rgb(158, 206, 106); // #9ece6a
const SPECIAL: Color = Color::Rgb(187, 154, 247); // #bb9af7
const ROW_SEL_BG: Color = Color::Rgb(47, 53, 73); // #2f3549

pub const MAX_STATE_FILE_BYTES: u64 = 10 * 1024 * 1024; // 10 MB
pub const ACTION_ERROR_TTL: Duration = Duration::from_secs(8);

/// Width of the DIRECTORY column, enough for `~/…/<repo>`.
const DIRECTORY_COL_WIDTH: usize = 22;

/// Least width REQUEST / REASON may shrink to before columns are dropped.
const REQUEST_MIN_WIDTH: u16 = 20;
pub const COMPANION_DIR: &str = "/tmp/opencode-companion";

/// Candidate state roots, in the same priority order the companion plugin's
/// `stateRoot()` uses. The plugin only lands in /tmp when the env var is unset
/// AND it cannot derive its own data dir, which is what happens when it runs
/// from a Nix store symlink. So the TUI cannot assume either location: it has
/// to look where the plugin would have written.
pub fn companion_state_candidates() -> Vec<PathBuf> {
    let mut roots = Vec::new();

    if let Ok(val) = std::env::var("OPENCODE_COMPANION_DATA") {
        if !val.trim().is_empty() {
            roots.push(expand_tilde(val.trim()).join("state"));
        }
    }

    if let Ok(val) = std::env::var("CLAUDE_PLUGIN_DATA") {
        let path = expand_tilde(val.trim());
        let names_us = path
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase().contains("opencode"))
            .unwrap_or(false);
        if names_us {
            roots.push(path.join("state"));
        }
    }

    // The plugin's self-derived dir: ~/.claude/plugins/data/<plugin>-<owner>.
    if let Ok(home) = std::env::var("HOME") {
        let data_dir = PathBuf::from(&home).join(".claude/plugins/data");
        if let Ok(entries) = std::fs::read_dir(&data_dir) {
            let mut found: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().to_lowercase().contains("opencode"))
                        .unwrap_or(false)
                })
                .map(|p| p.join("state"))
                .collect();
            found.sort();
            roots.extend(found);
        }
    }

    roots.push(PathBuf::from(COMPANION_DIR));
    roots
}

/// True when `dir` holds at least one workspace state file, which is how we
/// tell a real state root from a directory that merely exists.
fn has_workspace_state(dir: &Path) -> bool {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .any(|e| e.path().join("state.json").is_file()),
        Err(_) => false,
    }
}

pub fn resolve_companion_state_dir_with(
    opencode_companion_data: Option<&str>,
    candidates: &[PathBuf],
) -> PathBuf {
    // Match the companion's `if (process.env.OPENCODE_COMPANION_DATA)` check:
    // an explicit override always wins even if its state directory is still empty.
    if let Some(val) = opencode_companion_data.map(str::trim).filter(|v| !v.is_empty()) {
        return expand_tilde(val).join("state");
    }
    for dir in candidates {
        if has_workspace_state(dir) {
            return dir.clone();
        }
    }
    candidates
        .last()
        .cloned()
        .unwrap_or_else(|| PathBuf::from(COMPANION_DIR))
}

/// First candidate that actually holds job state, or the /tmp fallback so the
/// error path still names a concrete directory.
pub fn resolve_companion_state_dir() -> PathBuf {
    if let Ok(val) = std::env::var("OPENCODE_COMPANION_DATA") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return expand_tilde(trimmed).join("state");
        }
    }
    let candidates = companion_state_candidates();
    resolve_companion_state_dir_with(None, &candidates)
}

fn resolve_companion_path() -> Result<PathBuf, String> {
    let raw = match std::env::var("OCO_COMPANION") {
        Ok(val) if !val.trim().is_empty() => val,
        _ => "~/.claude/plugins/cache/tasict-opencode-plugin-cc/opencode/current/scripts/opencode-companion.mjs".to_string(),
    };

    let path = expand_tilde(&raw);
    if !path.exists() {
        return Err(format!(
            "opencode companion script not found at {}",
            path.display()
        ));
    }
    Ok(path)
}

fn expand_tilde(path_str: &str) -> PathBuf {
    if let Some(rest) = path_str.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    } else if path_str == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(path_str)
}

#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct StatusOutput {
    pub workspace_root: Option<String>,
    #[serde(default)]
    pub running: Vec<RawJob>,
    pub latest_finished: Option<RawJob>,
    #[serde(default)]
    pub recent: Vec<RawJob>,
}

#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct RawJob {
    #[serde(default)]
    pub id: String,
    #[serde(default, rename = "type")]
    pub job_type: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub backend: Option<String>,
    /// What the running attempt uses. Absent on records from before the
    /// companion wrote it, null when the backend picks its own model.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub completed_at: Option<String>,
    #[serde(default)]
    pub phase: Option<String>,
    #[serde(default)]
    pub elapsed: Option<String>,
    #[serde(default)]
    pub elapsed_ms: Option<i64>,
    #[serde(default)]
    pub request: Option<RawJobRequest>,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub agent_output: Option<String>,
    #[serde(default)]
    pub log_file: Option<String>,
    /// Detached worker pid, when the companion recorded one.
    #[serde(default)]
    pub pid: Option<i64>,
    /// Field 22 of /proc/<pid>/stat as recorded by the companion. A decimal
    /// string, but tolerate a bare number.
    #[serde(default)]
    pub pid_start_time: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct RawJobRequest {
    #[serde(default)]
    pub task_text: Option<String>,
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub backend: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct JobResultData {
    #[serde(default)]
    rendered: Option<String>,
}

#[derive(Debug, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct CompanionState {
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub jobs: Vec<RawJob>,
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct ClearResult {
    #[serde(default)]
    pub cleared: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceInfo {
    pub label: String,
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    Filter,
    ConfirmCancel {
        job_id: String,
        /// Workspace to pass to the companion when known, including root and
        /// nested worktree jobs in single-workspace mode.
        workspace: Option<String>,
    },
    ConfirmClear {
        count: usize,
        targets: Vec<String>,
        dry_run_errors: Vec<String>,
    },
    /// Captured at `K` press; execution acts only on this immutable target.
    ConfirmKill {
        target: kill::KillTarget,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusCategory {
    Active,
    Completed,
    Failed,
    Cancelled,
    #[default]
    Unknown,
}

impl StatusCategory {
    pub fn from_status(status: &str) -> Self {
        match status.trim().to_lowercase().as_str() {
            "pending" | "queued" | "starting" | "investigating" | "running" | "finalizing" => {
                StatusCategory::Active
            }
            "completed" => StatusCategory::Completed,
            "failed" => StatusCategory::Failed,
            "cancelled" | "canceled" => StatusCategory::Cancelled,
            _ => StatusCategory::Unknown,
        }
    }

    pub fn style(&self) -> Style {
        match self {
            StatusCategory::Active => Style::default().fg(WARN).add_modifier(Modifier::BOLD),
            StatusCategory::Completed => Style::default().fg(OK),
            StatusCategory::Failed => Style::default().fg(ERROR),
            StatusCategory::Cancelled => Style::default().fg(DIM).add_modifier(Modifier::DIM),
            StatusCategory::Unknown => Style::default().fg(FG),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct JobItem {
    pub id: String,
    pub status: String,
    pub status_category: StatusCategory,
    pub type_agent: String,
    pub backend: String,
    pub model: String,
    pub started: String,
    pub elapsed: String,
    /// Time since the log last grew, for active jobs.
    pub idle: String,
    /// Sum of log silences longer than `IDLE_GAP_MS`, including the current one
    /// for active jobs.
    pub total_idle: String,
    /// Passed tool calls, or `passed/failed` when any failed.
    pub tools: String,
    pub failure_reason: Option<String>,
    pub request_first_line: String,
    pub request_full: String,
    pub updated_at: Option<String>,
    pub created_at: Option<String>,
    pub error_message: Option<String>,
    pub agent_output: Option<String>,
    pub log_file: Option<String>,
    pub pid: Option<i64>,
    pub pid_start_time: Option<String>,
}

impl JobItem {
    pub fn from_raw(raw: RawJob) -> Self {
        Self::from_raw_at(raw, now_ms())
    }

    /// `from_raw` with the current time injected, so tests over the derived
    /// elapsed column do not depend on the wall clock.
    pub fn from_raw_at(raw: RawJob, now_ms: u64) -> Self {
        let status_str = raw.status.unwrap_or_else(|| "unknown".to_string());
        let status_category = StatusCategory::from_status(&status_str);

        let agent = raw
            .agent
            .as_deref()
            .or_else(|| raw.request.as_ref().and_then(|r| r.agent_name.as_deref()));
        let type_agent = match (
            raw.job_type.as_deref().filter(|s| !s.is_empty()),
            agent.filter(|s| !s.is_empty()),
        ) {
            (Some(t), Some(a)) => format!("{t}/{a}"),
            (Some(t), None) => t.to_string(),
            (None, Some(a)) => a.to_string(),
            (None, None) => "-".to_string(),
        };

        let is_active = status_category == StatusCategory::Active;
        let log_path = raw.log_file.as_deref().map(Path::new);
        let log = log_path
            .and_then(|path| std::fs::read(path).ok())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        let model = raw.model.filter(|m| !m.is_empty()).unwrap_or_else(|| {
            resolve_model(raw.request.as_ref(), raw.backend.as_deref(), log.as_deref())
        });
        let tools = match log.as_deref().map(count_tools) {
            Some((calls, 0)) => calls.to_string(),
            Some((calls, failures)) => format!("{}/{failures}", calls.saturating_sub(failures)),
            None => "-".to_string(),
        };
        let idle = log_path
            .filter(|_| is_active)
            .and_then(|path| std::fs::metadata(path).ok()?.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|t| format_duration_ms(now_ms.saturating_sub(t.as_millis() as u64)))
            .unwrap_or_else(|| "-".to_string());
        let total_idle = log
            .as_deref()
            .and_then(|log| total_idle_ms(log, is_active.then_some(now_ms)))
            .map(|ms| if ms == 0 { "0s".to_string() } else { format_duration_ms(ms) })
            .unwrap_or_else(|| "-".to_string());
        let started = raw
            .created_at
            .as_deref()
            .and_then(parse_rfc3339_ms)
            .and_then(|ms| Some(started_label(&local_time(ms)?, &local_time(now_ms)?)))
            .unwrap_or_else(|| "-".to_string());
        let failure_reason = raw
            .error_message
            .as_deref()
            .filter(|_| status_category == StatusCategory::Failed)
            .and_then(summarize_failure);
        let backend = raw.backend.unwrap_or_else(|| "-".to_string());

        let elapsed = derive_elapsed(
            raw.elapsed.as_deref(),
            raw.elapsed_ms,
            raw.created_at.as_deref(),
            raw.completed_at.as_deref(),
            is_active,
            now_ms,
        );

        let request_full = raw
            .request
            .and_then(|r| r.task_text)
            .map(|t| t.replace('\r', "").trim().to_string())
            .unwrap_or_default();

        let request_first_line = request_full
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .replace('\t', " ");

        Self {
            id: raw.id,
            status: status_str,
            status_category,
            type_agent,
            backend,
            model,
            started,
            elapsed,
            idle,
            total_idle,
            tools,
            failure_reason,
            request_first_line,
            request_full,
            updated_at: raw.updated_at,
            created_at: raw.created_at,
            error_message: raw.error_message,
            agent_output: raw.agent_output,
            log_file: raw.log_file,
            pid: raw.pid,
            pid_start_time: match raw.pid_start_time {
                Some(serde_json::Value::String(s)) if !s.is_empty() => Some(s),
                Some(serde_json::Value::Number(n)) => Some(n.to_string()),
                _ => None,
            },
        }
    }
}

/// The model a job ran on, for records without a top-level `model`.
///
/// The companion records the dispatched model in `request.model` and never
/// rewrites it. When a job falls back it only updates the top-level `backend`,
/// so a backend that differs from the requested one means `request.model` is
/// stale and the log holds the real name.
fn resolve_model(
    request: Option<&RawJobRequest>,
    backend: Option<&str>,
    log: Option<&str>,
) -> String {
    // Review jobs carry no request, so nothing says what they ran on.
    let Some(request) = request else {
        return "-".to_string();
    };
    if let (Some(current), Some(requested)) = (backend, request.backend.as_deref()) {
        if current != requested {
            return log
                .and_then(|log| fallback_model(log, current))
                .unwrap_or_else(|| "unknown".to_string());
        }
    }
    match request.model.as_deref().map(str::trim) {
        Some(m) if !m.is_empty() => m.to_string(),
        // An explicit --backend dispatch names no model; the backend picks it.
        _ if request.backend.is_some() => "default".to_string(),
        _ => "-".to_string(),
    }
}

/// Model named by the companion's "Falling back to <agent> on <backend>
/// (<model>)." log line. The first match is the job's own fallback; later ones
/// come from seats in the review loop.
fn fallback_model(log: &str, backend: &str) -> Option<String> {
    let on_backend = format!(" on {backend} (");
    log.lines().find_map(|line| {
        let (_, tail) = line.rsplit_once("Falling back to ")?;
        let (_, tail) = tail.split_once(&on_backend)?;
        let (model, _) = tail.split_once(')')?;
        (!model.is_empty()).then(|| model.to_string())
    })
}

/// (calls, failures) from the companion's `tool:` log lines. Each call logs a
/// start line, then a `completed` or `failed` line.
fn count_tools(log: &str) -> (usize, usize) {
    let (mut calls, mut failures) = (0, 0);
    for line in log.lines() {
        // Untimestamped lines are the tail of a multi-line message.
        let (Some(_), body) = extract_timestamp(line) else {
            continue;
        };
        let Some(rest) = body.strip_prefix("tool:") else {
            continue;
        };
        let rest = rest.trim();
        let outcome = rest.split_once(char::is_whitespace).map_or("", |(_, o)| o);
        if outcome.starts_with("failed") {
            failures += 1;
        } else if !rest.is_empty() && !outcome.starts_with("completed") {
            calls += 1;
        }
    }
    (calls, failures)
}

/// Log silences shorter than this are normal turn pacing, not idling.
const IDLE_GAP_MS: u64 = 30_000;

/// Total time the log sat silent for longer than `IDLE_GAP_MS`. With `now_ms`
/// (an active job), the silence since the last line counts too. `None` when
/// the log has no timestamped lines.
fn total_idle_ms(log: &str, now_ms: Option<u64>) -> Option<u64> {
    let mut stamps = log.lines().filter_map(|line| {
        let inside = line.trim().strip_prefix('[')?.split_once(']')?.0;
        parse_rfc3339_ms(inside)
    });
    let mut last = stamps.next()?;
    let mut idle = 0;
    let mut add_gap = |from: u64, to: u64| {
        let gap = to.saturating_sub(from);
        if gap > IDLE_GAP_MS {
            idle += gap;
        }
    };
    for t in stamps {
        add_gap(last, t);
        last = last.max(t);
    }
    if let Some(now) = now_ms {
        add_gap(last, now);
    }
    Some(idle)
}

/// Short cause for a failed job's row. The detail pane keeps the full error.
fn summarize_failure(error: &str) -> Option<String> {
    let error = error.trim();
    if let Some((primary, fallback)) = error
        .strip_prefix("Both models failed. ")
        .and_then(|e| e.split_once(". Fallback ("))
    {
        // Both halves read "<label>): <message>".
        let cause = |half: &str| summarize_failure(half.split_once("): ").map_or(half, |(_, m)| m));
        return match (cause(primary), cause(fallback)) {
            (Some(p), Some(f)) => Some(format!("{p}; fallback: {f}")),
            (p, f) => p.or(f),
        };
    }

    // The bracketed tail is ids and raw stderr, which can mention anything.
    let message = [" [conversation ", " [thread ", " [stderr: "]
        .iter()
        .filter_map(|marker| error.find(marker))
        .min()
        .map_or(error, |end| &error[..end]);
    let lower = message.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));
    let with_detail = |label: &str, detail: Option<&str>| match detail {
        Some(d) if !d.is_empty() => format!("{label} ({d})"),
        _ => label.to_string(),
    };
    let word_after = |marker: &str| {
        let (_, rest) = message.split_once(marker)?;
        rest.split_whitespace().next()
    };

    if has(&["with no stream activity"]) {
        return Some(with_detail("idle timeout", word_after("killed after ")));
    }
    if has(&["whole-job deadline exceeded"]) {
        let limit = word_after("deadline exceeded (").map(|w| w.trim_end_matches(')'));
        return Some(with_detail("job deadline", limit));
    }
    if has(&["wall-clock cap"]) {
        return Some(with_detail("time cap", word_after("cap of ")));
    }
    if has(&["quota", "rate limit", "usage limit", "resource_exhausted"]) {
        // "2h31m0s." -> "2h31m"
        let resets = word_after("Resets in ").map(|w| {
            let w = w.trim_end_matches('.');
            w.rfind('m').map_or(w, |i| &w[..=i])
        });
        return Some(match resets {
            Some(t) => format!("quota (resets {t})"),
            None => "quota".to_string(),
        });
    }
    if lower.contains("model") && has(&["not supported", "not found", "does not exist", "unsupported"])
    {
        let name = message.split(['\'', '`', '"']).nth(1);
        return Some(with_detail("bad model", name));
    }
    let first = message.lines().next().unwrap_or("").trim();
    (!first.is_empty()).then(|| first.to_string())
}

fn local_time(ms: u64) -> Option<libc::tm> {
    let secs = libc::time_t::try_from(ms / 1000).ok()?;
    let mut out = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: both pointers are valid for the call, and localtime_r fills
    // `out` whenever it returns non-null.
    unsafe {
        if libc::localtime_r(&secs, out.as_mut_ptr()).is_null() {
            return None;
        }
        Some(out.assume_init())
    }
}

/// `HH:MM:SS` in the system timezone for one of the companion's UTC timestamps.
fn local_clock(ts: &str) -> Option<String> {
    let tm = local_time(parse_rfc3339_ms(ts)?)?;
    Some(format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec))
}

/// Clock time for a job started today, the date for anything older.
fn started_label(started: &libc::tm, now: &libc::tm) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if (started.tm_year, started.tm_yday) == (now.tm_year, now.tm_yday) {
        return format!("{:02}:{:02}", started.tm_hour, started.tm_min);
    }
    let month = MONTHS.get(started.tm_mon as usize).unwrap_or(&"?");
    format!("{month} {}", started.tm_mday)
}

/// `task-my88ihs3-r2skqi` -> `my88ihs3`. The timestamp part tells rows apart;
/// the detail pane has the full ID.
fn short_id(id: &str) -> &str {
    match id.rsplit('-').nth(1) {
        Some(ts) if id.split('-').count() >= 3 && !ts.is_empty() => ts,
        _ => id,
    }
}

/// `~/self_projects/projects/torchtyc` -> `~/…/torchtyc`.
fn compact_dir(path: &str, home: Option<&str>) -> String {
    let short = abbreviate_path(path.trim_end_matches('/'), home, usize::MAX);
    let parts: Vec<&str> = short.split('/').collect();
    let short = if parts.len() > 3 || (parts.len() == 3 && parts[0] == "~") {
        format!("{}/…/{}", parts[0], parts[parts.len() - 1])
    } else {
        short
    };
    abbreviate_path(&short, None, DIRECTORY_COL_WIDTH)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    Status,
    Directory,
    Id,
    Agent,
    Backend,
    Model,
    Started,
    Elapsed,
    Idle,
    TotalIdle,
    Tools,
    Request,
}

impl Column {
    fn header_and_width(self) -> (&'static str, u16) {
        match self {
            Column::Status => ("STATUS", 13),
            Column::Directory => ("DIRECTORY", DIRECTORY_COL_WIDTH as u16),
            Column::Id => ("ID", 8),
            Column::Agent => ("AGENT", 9),
            Column::Backend => ("BACKEND", 8),
            Column::Model => ("MODEL", 15),
            Column::Started => ("STARTED", 7),
            Column::Elapsed => ("ELAPSED", 8),
            Column::Idle => ("IDLE", 7),
            Column::TotalIdle => ("TOT IDLE", 8),
            Column::Tools => ("TOOLS(PASS/FAIL)", 16),
            Column::Request => ("REQUEST / REASON", REQUEST_MIN_WIDTH),
        }
    }
}

/// Columns that fit in `width`, giving up the least useful first so that a
/// narrow terminal shows fewer columns, not a row of cut-off ones.
fn visible_columns(width: u16, show_directory: bool) -> Vec<Column> {
    use Column::*;
    let mut columns = vec![
        Status, Directory, Id, Agent, Backend, Model, Started, Elapsed, Idle, TotalIdle, Tools, Request,
    ];
    columns.retain(|c| show_directory || *c != Directory);
    for drop in [Started, Backend, TotalIdle, Model, Agent, Tools, Idle, Directory, Elapsed] {
        // One column of spacing each, plus borders and the highlight symbol.
        let needed: u16 = columns.iter().map(|c| c.header_and_width().1 + 1).sum::<u16>() + 3;
        if needed <= width {
            break;
        }
        columns.retain(|c| *c != drop);
    }
    columns
}

pub fn matches_filter(job: &JobItem, query: &str) -> bool {
    let q = query.to_lowercase();
    if q.is_empty() {
        return true;
    }
    job.id.to_lowercase().contains(&q)
        || job.status.to_lowercase().contains(&q)
        || job.type_agent.to_lowercase().contains(&q)
        || job.backend.to_lowercase().contains(&q)
        || job.model.to_lowercase().contains(&q)
        || job
            .failure_reason
            .as_deref()
            .is_some_and(|r| r.to_lowercase().contains(&q))
        || job.request_first_line.to_lowercase().contains(&q)
        || job.request_full.to_lowercase().contains(&q)
}

pub fn format_workspace_label(workspace_path: Option<&str>, dir_name: &str) -> String {
    if let Some(path_str) = workspace_path {
        let trimmed = path_str.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
            if !segments.is_empty() {
                let start = segments.len().saturating_sub(2);
                return segments[start..].join("/");
            }
        }
    }
    dir_name.to_string()
}

/// Returns true when `candidate` equals `current` or is a path-segment-aware
/// descendant of `current` (i.e. starts with `current + "/"`).
pub fn is_descendant_workspace(current: &str, candidate: &str) -> bool {
    let current = current.trim();
    let candidate = candidate.trim();
    if current.is_empty() || candidate.is_empty() {
        return false;
    }
    let current_clean = current.trim_end_matches('/');
    let candidate_clean = candidate.trim_end_matches('/');
    if current_clean.is_empty() {
        return current == candidate || candidate.starts_with('/');
    }
    candidate_clean == current_clean || candidate.starts_with(&format!("{current_clean}/"))
}

pub fn load_all_workspace_jobs_from_dir(
    dir: &Path,
) -> io::Result<(Vec<JobItem>, HashMap<String, WorkspaceInfo>)> {
    let mut all_jobs = Vec::new();
    let mut workspaces = HashMap::new();

    if !dir.exists() || !dir.is_dir() {
        return Ok((all_jobs, workspaces));
    }

    let entries = std::fs::read_dir(dir)?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        let dir_name = entry.file_name().to_string_lossy().to_string();
        let state_path = path.join("state.json");
        if !state_path.exists() {
            continue;
        }

        if let Ok(metadata) = std::fs::metadata(&state_path) {
            if metadata.len() > MAX_STATE_FILE_BYTES {
                continue;
            }
        } else {
            continue;
        }

        let content = match std::fs::read_to_string(&state_path) {
            Ok(c) => c,
            Err(_) => continue,
        };

        let state: CompanionState = match serde_json::from_str(&content) {
            Ok(s) => s,
            Err(_) => continue,
        };

        let ws_label = format_workspace_label(state.workspace_path.as_deref(), &dir_name);
        let ws_info = WorkspaceInfo {
            label: ws_label,
            path: state.workspace_path,
        };

        for raw in state.jobs {
            let item = JobItem::from_raw(raw);
            workspaces.insert(item.id.clone(), ws_info.clone());
            all_jobs.push(item);
        }
    }

    sort_jobs_newest_first(&mut all_jobs);
    Ok((all_jobs, workspaces))
}

fn format_duration_ms(ms: u64) -> String {
    if ms < 1000 {
        "<1s".to_string()
    } else if ms < 60_000 {
        format!("{}s", ms / 1000)
    } else {
        let total_sec = ms / 1000;
        let mins = total_sec / 60;
        let secs = total_sec % 60;
        format!("{mins}m {secs}s")
    }
}

/// Milliseconds since the Unix epoch for an RFC 3339 UTC timestamp, which is
/// the only shape the companion writes ("2026-09-10T11:35:56.157Z").
///
/// Hand-rolled rather than pulling in a date crate: the companion always emits
/// `toISOString()` output, so there is no zone offset, no leap second and no
/// alternate separator to handle. Anything that does not match is rejected, and
/// callers fall back to showing no elapsed time.
pub fn parse_rfc3339_ms(ts: &str) -> Option<u64> {
    let bytes = ts.as_bytes();
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    if !ts.ends_with('Z') {
        return None;
    }

    let num = |range: std::ops::Range<usize>| -> Option<i64> { ts.get(range)?.parse().ok() };
    let year = num(0..4)?;
    let month = num(5..7)?;
    let day = num(8..10)?;
    let hour = num(11..13)?;
    let minute = num(14..16)?;
    let second = num(17..19)?;

    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    // Fractional seconds are optional and of unspecified length, so take up to
    // three digits and pad rather than assuming the usual millisecond form.
    let millis = match ts.as_bytes().get(19) {
        Some(b'.') => {
            let frac: String = ts[20..ts.len() - 1]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .take(3)
                .collect();
            if frac.is_empty() {
                return None;
            }
            format!("{frac:0<3}").parse::<i64>().ok()?
        }
        Some(b'Z') => 0,
        _ => return None,
    };

    // days_from_civil, from Howard Hinnant's chrono algorithms: civil date to a
    // day count relative to 1970-01-01, correct for the proleptic Gregorian
    // calendar without a lookup table.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;

    let total = ((days * 86_400 + hour * 3600 + minute * 60 + second) * 1000) + millis;
    u64::try_from(total).ok()
}

/// Wall-clock milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The ELAPSED cell for a job.
///
/// The companion does not write `elapsed` or `elapsedMs` onto job records, so
/// reading those fields alone left the column showing "-" for every row. They
/// are still preferred when present, because a future companion that computes
/// the value itself knows more about a job than its two timestamps do. Failing
/// that the value is derived: a finished job spans createdAt to completedAt,
/// and a job still running spans createdAt to now, so its cell ticks upward
/// between refreshes.
pub fn derive_elapsed(
    explicit: Option<&str>,
    explicit_ms: Option<i64>,
    created_at: Option<&str>,
    completed_at: Option<&str>,
    is_active: bool,
    now_ms: u64,
) -> String {
    if let Some(e) = explicit.filter(|s| !s.is_empty()) {
        return e.to_string();
    }
    if let Some(ms) = explicit_ms {
        return format_duration_ms(ms.max(0) as u64);
    }

    let start = match created_at.and_then(parse_rfc3339_ms) {
        Some(s) => s,
        None => return "-".to_string(),
    };

    let end = match completed_at.and_then(parse_rfc3339_ms) {
        Some(e) => e,
        None if is_active => now_ms,
        None => return "-".to_string(),
    };

    // A clock adjustment, or a record written by a machine whose clock is
    // ahead, can put the end before the start. Showing "-" is more honest than
    // a saturated "<1s" that reads like a real measurement.
    if end < start {
        return "-".to_string();
    }
    format_duration_ms(end - start)
}

/// Shorten a path for display, replacing $HOME with "~" and, when it still does
/// not fit, dropping leading components rather than trailing ones. Paths are
/// distinguished by their tails, so the usual right truncation hides exactly
/// the part that tells two workspaces apart.
pub fn abbreviate_path(path: &str, home: Option<&str>, max_width: usize) -> String {
    let shortened = match home.filter(|h| !h.is_empty()) {
        Some(h) if path == h => "~".to_string(),
        Some(h) => match path.strip_prefix(&format!("{h}/")) {
            Some(rest) => format!("~/{rest}"),
            None => path.to_string(),
        },
        None => path.to_string(),
    };

    let chars: Vec<char> = shortened.chars().collect();
    if chars.len() <= max_width {
        return shortened;
    }
    if max_width <= 1 {
        return "…".repeat(max_width);
    }
    let tail: String = chars[chars.len() - (max_width - 1)..].iter().collect();
    format!("…{tail}")
}

// The companion's jobDataPath is jobLogPath with .json, which is why swapping the extension is safe.
pub fn result_path_from_log_path(log_path: &Path) -> PathBuf {
    log_path.with_extension("json")
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum TraceLine {
    ToolCall {
        timestamp: Option<String>,
        name: String,
        args: String,
    },
    ToolDone {
        timestamp: Option<String>,
        name: String,
        duration: Option<String>,
    },
    Thinking {
        timestamp: Option<String>,
        duration: Option<String>,
    },
    Phase {
        timestamp: Option<String>,
        phase: String,
        message: String,
    },
    Other {
        timestamp: Option<String>,
        text: String,
    },
}

impl TraceLine {
    pub fn timestamp(&self) -> Option<&str> {
        match self {
            TraceLine::ToolCall { timestamp, .. } => timestamp.as_deref(),
            TraceLine::ToolDone { timestamp, .. } => timestamp.as_deref(),
            TraceLine::Thinking { timestamp, .. } => timestamp.as_deref(),
            TraceLine::Phase { timestamp, .. } => timestamp.as_deref(),
            TraceLine::Other { timestamp, .. } => timestamp.as_deref(),
        }
    }
}

/// Splits a log line into its local clock time and body. A timestamp that is
/// not the companion's UTC form keeps the clock time as written.
pub fn extract_timestamp(line: &str) -> (Option<String>, &str) {
    let trimmed = line.trim();
    if trimmed.starts_with('[') {
        if let Some(close_bracket) = trimmed.find(']') {
            let inside = &trimmed[1..close_bracket];
            if let Some(t_idx) = inside.find('T') {
                let time_part = &inside[t_idx + 1..];
                if time_part.len() >= 8 {
                    let b = time_part.as_bytes();
                    if b[0].is_ascii_digit()
                        && b[1].is_ascii_digit()
                        && b[2] == b':'
                        && b[3].is_ascii_digit()
                        && b[4].is_ascii_digit()
                        && b[5] == b':'
                        && b[6].is_ascii_digit()
                        && b[7].is_ascii_digit()
                    {
                        let clock =
                            local_clock(inside).unwrap_or_else(|| time_part[..8].to_string());
                        let rest = trimmed[close_bracket + 1..].trim_start();
                        return (Some(clock), rest);
                    }
                }
            }
        }
    }
    (None, trimmed)
}

pub fn parse_trace_line(raw: &str) -> TraceLine {
    let (timestamp, body) = extract_timestamp(raw);

    // 1. Tool lines (matches companion progress.mjs formats):
    //    tool: <name> (<detail>)
    //    tool: <name> completed [(<detail>|<dur>)]
    //    tool: <name> failed[: <detail>]
    //    tool: <name>
    if let Some(tool_rest) = body.strip_prefix("tool:") {
        let tool_rest = tool_rest.trim();
        if !tool_rest.is_empty() {
            let name_end = tool_rest
                .find(|c: char| c.is_whitespace() || c == '(')
                .unwrap_or(tool_rest.len());
            let name = &tool_rest[..name_end];
            let after_name = tool_rest[name_end..].trim_start();

            if let Some(comp_rest) = after_name.strip_prefix("completed") {
                if comp_rest.is_empty()
                    || comp_rest.starts_with(char::is_whitespace)
                    || comp_rest.starts_with('(')
                {
                    let after = comp_rest.trim();
                    let duration = if after.starts_with('(') && after.ends_with(')') {
                        Some(after[1..after.len() - 1].trim().to_string())
                    } else if !after.is_empty() {
                        Some(after.to_string())
                    } else {
                        None
                    };
                    return TraceLine::ToolDone {
                        timestamp,
                        name: name.to_string(),
                        duration,
                    };
                }
            }

            if let Some(paren_rest) = after_name.strip_prefix('(') {
                let raw_args = paren_rest.trim();
                let args = raw_args.strip_suffix(')').unwrap_or(raw_args).to_string();
                return TraceLine::ToolCall {
                    timestamp,
                    name: name.to_string(),
                    args,
                };
            }

            if after_name.is_empty() {
                return TraceLine::ToolCall {
                    timestamp,
                    name: name.to_string(),
                    args: String::new(),
                };
            }
        }
    }

    // 2. agent thinking completed (DUR) or agent thinking completed
    if let Some(think_rest) = body.strip_prefix("agent thinking completed") {
        let after = think_rest.trim();
        let duration = if after.starts_with('(') && after.ends_with(')') {
            Some(after[1..after.len() - 1].trim().to_string())
        } else if !after.is_empty() {
            Some(after.to_string())
        } else {
            None
        };
        return TraceLine::Thinking {
            timestamp,
            duration,
        };
    }

    // 3. [phase] message
    if body.starts_with('[') {
        if let Some(close_idx) = body.find(']') {
            let phase = body[1..close_idx].trim().to_string();
            let message = body[close_idx + 1..].trim().to_string();
            return TraceLine::Phase {
                timestamp,
                phase,
                message,
            };
        }
    }

    // 4. anything else
    TraceLine::Other {
        timestamp,
        text: body.to_string(),
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct ProcessedTraceEntry {
    pub line: TraceLine,
    pub raw_body: String,
    pub count: usize,
}

pub fn collapse_trace_lines(raw_lines: &[&str]) -> Vec<ProcessedTraceEntry> {
    let mut entries: Vec<ProcessedTraceEntry> = Vec::new();

    for line in raw_lines {
        let (_ts, body) = extract_timestamp(line);
        let parsed = parse_trace_line(line);

        if let Some(last) = entries.last_mut() {
            if last.raw_body == body {
                last.count += 1;
                continue;
            }
        }

        entries.push(ProcessedTraceEntry {
            line: parsed,
            raw_body: body.to_string(),
            count: 1,
        });
    }

    entries
}

pub fn render_trace_entry(entry: &ProcessedTraceEntry, pane_width: u16) -> Line<'static> {
    let suffix = if entry.count > 1 {
        format!(" (x{})", entry.count)
    } else {
        String::new()
    };

    let mut spans = Vec::new();

    if let Some(ts) = entry.line.timestamp() {
        spans.push(Span::styled(
            format!("{ts} "),
            Style::default().add_modifier(Modifier::DIM),
        ));
    }

    let ts_len = entry
        .line
        .timestamp()
        .map(|t| t.width() + 1)
        .unwrap_or(0);

    match &entry.line {
        TraceLine::ToolCall { name, args, .. } => {
            let args_display = if args.is_empty() {
                String::new()
            } else {
                format!("({args})")
            };

            let prefix_len = ts_len + name.width() + 1 + suffix.width();
            let width = pane_width as usize;

            let final_args = if width > 0 && prefix_len + args_display.width() > width {
                let available = width.saturating_sub(prefix_len);
                if available >= 1 {
                    let mut truncated = take_width(&args_display, available.saturating_sub(1));
                    truncated.push('\u{2026}');
                    truncated
                } else {
                    "\u{2026}".to_string()
                }
            } else {
                args_display
            };

            spans.push(Span::styled(
                format!("{name} "),
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                format!("{final_args}{suffix}"),
                Style::default().add_modifier(Modifier::DIM),
            ));
        }
        TraceLine::ToolDone { name, duration, .. } => {
            let text = if let Some(dur) = duration {
                format!("{name} done {dur}{suffix}")
            } else {
                format!("{name} done{suffix}")
            };
            spans.push(Span::styled(
                text,
                Style::default().fg(OK).add_modifier(Modifier::DIM),
            ));
        }
        TraceLine::Thinking { duration, .. } => {
            let text = if let Some(dur) = duration {
                format!("agent thinking completed ({dur}){suffix}")
            } else {
                format!("agent thinking completed{suffix}")
            };
            spans.push(Span::styled(
                text,
                Style::default().fg(DIM).add_modifier(Modifier::DIM),
            ));
        }
        TraceLine::Phase { phase, message, .. } => {
            spans.push(Span::styled(
                format!("[{phase}] "),
                Style::default().fg(WARN),
            ));
            spans.push(Span::raw(format!("{message}{suffix}")));
        }
        TraceLine::Other { text, .. } => {
            spans.push(Span::raw(format!("{text}{suffix}")));
        }
    }

    Line::from(spans)
}

pub fn bound_lines(lines: &[&str], max_lines: usize) -> Vec<String> {
    let count = lines.len();
    let start = count.saturating_sub(max_lines);
    lines[start..].iter().map(|s| s.to_string()).collect()
}

pub fn clamp_scroll(scroll: usize, total_lines: usize, visible_lines: usize) -> usize {
    let max_scroll = total_lines.saturating_sub(visible_lines);
    scroll.min(max_scroll)
}

/// Longest prefix of s whose display width is at most max_width.
fn take_width(s: &str, max_width: usize) -> String {
    let mut acc = 0;
    let mut out = String::new();
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if acc + cw > max_width {
            break;
        }
        acc += cw;
        out.push(ch);
    }
    out
}

fn push_wrapped_word(
    word: &str,
    max_width: usize,
    result: &mut Vec<String>,
    cur: &mut String,
    cur_width: &mut usize,
) {
    let mut rem = word;
    while rem.width() > max_width {
        let mut acc = 0;
        let mut split = 0;
        for (idx, ch) in rem.char_indices() {
            let cw = ch.width().unwrap_or(0);
            if acc + cw > max_width {
                break;
            }
            acc += cw;
            split = idx + ch.len_utf8();
        }
        if split == 0 {
            // A single char wider than the row; emit it alone so we always
            // make progress.
            split = rem.chars().next().map(char::len_utf8).unwrap_or(rem.len());
        }
        result.push(rem[..split].to_string());
        rem = &rem[split..];
    }
    cur.push_str(rem);
    *cur_width = rem.width();
}

pub fn wrap_text(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return text.lines().map(|s| s.to_string()).collect();
    }
    let mut result = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            result.push(String::new());
            continue;
        }
        if trimmed.width() <= max_width {
            result.push(trimmed.to_string());
            continue;
        }
        let mut cur = String::new();
        let mut cur_width = 0;
        for word in trimmed.split_whitespace() {
            let word_width = word.width();
            if cur.is_empty() {
                push_wrapped_word(word, max_width, &mut result, &mut cur, &mut cur_width);
            } else if cur_width + 1 + word_width <= max_width {
                cur.push(' ');
                cur.push_str(word);
                cur_width += 1 + word_width;
            } else {
                result.push(cur);
                cur = String::new();
                cur_width = 0;
                push_wrapped_word(word, max_width, &mut result, &mut cur, &mut cur_width);
            }
        }
        if !cur.is_empty() {
            result.push(cur);
        }
    }
    result
}

/// Word-wrap a styled line so no visual row exceeds max_width display
/// columns, keeping each character's style. Used by the detail pane's wrap
/// mode, where the alternative is a trace line whose tail is cut off by the
/// pane border. Continuation rows get indent leading spaces so they read as
/// the same entry rather than as a new log line.
pub fn wrap_styled_line(
    line: &Line<'static>,
    max_width: usize,
    indent: usize,
) -> Vec<Line<'static>> {
    if max_width == 0 {
        return vec![line.clone()];
    }

    let mut chars: Vec<(char, Style)> = Vec::new();
    for span in &line.spans {
        for ch in span.content.chars() {
            chars.push((ch, span.style));
        }
    }
    let widths: Vec<usize> = chars.iter().map(|(c, _)| c.width().unwrap_or(0)).collect();

    if widths.iter().sum::<usize>() <= max_width {
        return vec![line.clone()];
    }

    // An indent wider than the pane would leave no room for text.
    let indent = indent.min(max_width.saturating_sub(1));
    let cont_width = max_width - indent;

    let mut rows: Vec<&[(char, Style)]> = Vec::new();
    let mut start = 0;
    loop {
        let width = if rows.is_empty() {
            max_width
        } else {
            cont_width
        };
        if widths[start..].iter().sum::<usize>() <= width {
            break;
        }
        // n = how many chars fit in this row (at least one, so we progress).
        let mut acc = 0;
        let mut n = 0;
        for w in &widths[start..] {
            if acc + w > width {
                break;
            }
            acc += w;
            n += 1;
        }
        let n = n.max(1);
        let rest = &chars[start..];
        // Prefer breaking at a space; fall back to a hard break when a single
        // token is wider than the pane. A space right at the edge ends the
        // row and is consumed.
        let (row_end, next_start) = if n < rest.len() && rest[n].0 == ' ' {
            (n, n + 1)
        } else if let Some(i) = rest[..n].iter().rposition(|(c, _)| *c == ' ') {
            (i + 1, i + 1)
        } else {
            (n, n)
        };
        rows.push(&rest[..row_end]);
        start += next_start;
    }
    if start < chars.len() {
        rows.push(&chars[start..]);
    }

    rows.into_iter()
        .enumerate()
        .map(|(i, row)| {
            let mut spans: Vec<Span<'static>> = Vec::new();
            if i > 0 && indent > 0 {
                spans.push(Span::raw(" ".repeat(indent)));
            }
            for (ch, style) in row {
                match spans.last_mut() {
                    Some(last) if last.style == *style => last.content.to_mut().push(*ch),
                    _ => spans.push(Span::styled(ch.to_string(), *style)),
                }
            }
            Line::from(spans)
        })
        .collect()
}

const MAX_LOG_READ_BYTES: u64 = 256 * 1024; // 256 KB
const MAX_LOG_LINES: usize = 800;

fn read_log_tail(path: &Path) -> io::Result<Vec<String>> {
    read_log_tail_with_limits(path, MAX_LOG_READ_BYTES, MAX_LOG_LINES)
}

fn read_log_tail_with_limits(
    path: &Path,
    max_read_bytes: u64,
    max_lines: usize,
) -> io::Result<Vec<String>> {
    let mut file = File::open(path)?;
    let metadata = file.metadata()?;
    let file_len = metadata.len();
    let seek_pos = file_len.saturating_sub(max_read_bytes);

    let mut buffer = Vec::with_capacity((file_len - seek_pos + u64::from(seek_pos > 0)) as usize);
    let prev_byte = if seek_pos > 0 {
        // Read the byte immediately preceding `seek_pos` so we drop the first
        // line only when `seek_pos` actually landed in the middle of a line.
        file.seek(SeekFrom::Start(seek_pos - 1))?;
        file.read_to_end(&mut buffer)?;
        buffer.first().copied()
    } else {
        file.seek(SeekFrom::Start(0))?;
        file.read_to_end(&mut buffer)?;
        None
    };

    let tail = if seek_pos > 0 && !buffer.is_empty() {
        &buffer[1..]
    } else {
        &buffer[..]
    };

    let content = String::from_utf8_lossy(tail);
    let mut raw_lines: Vec<&str> = content.lines().collect();

    if let Some(prev) = prev_byte {
        if prev != b'\n' && !raw_lines.is_empty() {
            raw_lines.remove(0);
        }
    }

    Ok(bound_lines(&raw_lines, max_lines))
}

fn detail_header_sep(inner_width: u16, label: &str) -> Line<'static> {
    let sep_width = inner_width as usize;
    let left_dash = "---";
    let used = left_dash.len() + label.len();
    let right_dash = if sep_width > used {
        "-".repeat(sep_width - used)
    } else {
        "---".to_string()
    };
    let sep_text = format!("{left_dash}{label}{right_dash}");
    Line::from(Span::styled(
        sep_text,
        Style::default().fg(WARN).add_modifier(Modifier::BOLD),
    ))
}

/// Hanging indent for wrapped trace rows, sized to line up under the
/// timestamp column so a continuation is obvious at a glance.
const TRACE_WRAP_INDENT: usize = 9;

/// Free text for the detail pane: word-wrapped, or with wrap off one row per
/// source line, cut with an ellipsis where it overflows.
fn fit_text(text: &str, max_width: usize, wrap: bool) -> Vec<String> {
    if wrap || max_width == 0 {
        return wrap_text(text, max_width);
    }
    text.lines()
        .map(|line| {
            let line = line.trim_end();
            if line.width() <= max_width {
                line.to_string()
            } else {
                format!("{}\u{2026}", take_width(line, max_width - 1))
            }
        })
        .collect()
}

fn load_detail_lines(job: &JobItem, inner_width: u16, wrap: bool) -> Vec<Line<'static>> {
    let mut lines = Vec::new();

    // Header block: full ID + full request text first, so `g`
    // (scroll_detail_top) jumps straight to the untruncated values.
    lines.push(detail_header_sep(inner_width, " Job "));
    lines.push(Line::from(vec![
        Span::styled("ID: ", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(job.id.clone()),
    ]));
    lines.push(Line::from(Span::styled(
        "Request:",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    if job.request_full.trim().is_empty() {
        lines.push(Line::from(Span::styled(
            "(no request text)",
            Style::default().fg(DIM),
        )));
    } else {
        let wrapped = fit_text(&job.request_full, inner_width as usize, wrap);
        for wrap_line in wrapped {
            lines.push(Line::from(Span::raw(wrap_line)));
        }
    }
    let body_start = lines.len();

    let log_path_buf = job.log_file.as_ref().map(PathBuf::from);
    let mut loaded_trace = false;

    if let Some(ref log_path) = log_path_buf {
        if log_path.exists() {
            if let Ok(raw_strings) = read_log_tail(log_path) {
                let slice: Vec<&str> = raw_strings.iter().map(|s| s.as_str()).collect();
                let entries = collapse_trace_lines(&slice);
                for entry in entries {
                    // pane_width 0 tells render_trace_entry not to truncate;
                    // wrap mode reflows the whole line instead.
                    let rendered = render_trace_entry(&entry, if wrap { 0 } else { inner_width });
                    if wrap {
                        lines.extend(wrap_styled_line(
                            &rendered,
                            inner_width as usize,
                            TRACE_WRAP_INDENT,
                        ));
                    } else {
                        lines.push(rendered);
                    }
                }
                loaded_trace = true;
            }
        }
    }

    if job.status_category == StatusCategory::Failed
        || job
            .error_message
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    {
        lines.push(detail_header_sep(inner_width, " Error "));
        let err_msg = job
            .error_message
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown error");
        for wrap_line in fit_text(err_msg, inner_width as usize, wrap) {
            lines.push(Line::from(Span::styled(
                wrap_line,
                Style::default().fg(ERROR),
            )));
        }
    }

    let mut showed_result = false;
    if let Some(ref log_path) = log_path_buf {
        // The companion's jobDataPath is jobLogPath with .json, which is why swapping the extension is safe.
        let result_path = result_path_from_log_path(log_path);
        if result_path.exists() {
            if let Ok(content) = std::fs::read_to_string(&result_path) {
                if let Ok(res) = serde_json::from_str::<JobResultData>(&content) {
                    if let Some(rendered) = res.rendered.filter(|r| !r.trim().is_empty()) {
                        lines.push(detail_header_sep(inner_width, " Result "));

                        let wrapped = fit_text(&rendered, inner_width as usize, wrap);
                        for wrap_line in wrapped {
                            lines.push(Line::from(Span::raw(wrap_line)));
                        }
                        showed_result = true;
                    }
                }
            }
        }
    }

    if !showed_result {
        if let Some(output) = job
            .agent_output
            .as_deref()
            .filter(|o| !o.trim().is_empty())
        {
            let label = if job.status_category == StatusCategory::Failed {
                " Agent Output (saved before failure) "
            } else {
                " Agent Output "
            };
            lines.push(detail_header_sep(inner_width, label));
            for wrap_line in fit_text(output, inner_width as usize, wrap) {
                lines.push(Line::from(Span::raw(wrap_line)));
            }
        }
    }

    if lines.len() == body_start {
        if loaded_trace {
            lines.push(Line::from(Span::styled(
                "Log file is empty.",
                Style::default().fg(DIM),
            )));
        } else {
            lines.push(Line::from(Span::styled(
                "No trace log available for this job.",
                Style::default().fg(DIM),
            )));
        }
    }

    lines
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusedPane {
    Table,
    Detail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub mtime: Option<SystemTime>,
}

fn read_file_stamp(path: &Path) -> Option<FileStamp> {
    std::fs::metadata(path).ok().map(|m| FileStamp {
        len: m.len(),
        mtime: m.modified().ok(),
    })
}

pub struct DetailCache {
    pub job_id: String,
    pub status: String,
    pub error_message: Option<String>,
    pub agent_output: Option<String>,
    pub wrap: bool,
    pub log_stamp: Option<FileStamp>,
    pub result_stamp: Option<FileStamp>,
    pub width: u16,
    pub lines: Vec<Line<'static>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshMode {
    AllWorkspaces,
    SingleWorkspace,
}

pub enum RefreshPayload {
    AllWorkspaces {
        jobs: Vec<JobItem>,
        workspaces: HashMap<String, WorkspaceInfo>,
    },
    SingleWorkspace {
        workspace_root: Option<String>,
        all_jobs: Vec<JobItem>,
        loaded_jobs: Vec<JobItem>,
        loaded_ws: HashMap<String, WorkspaceInfo>,
    },
}

pub struct RefreshResponse {
    pub generation: u64,
    pub mode: RefreshMode,
    pub outcome: Result<RefreshPayload, String>,
}

pub struct App {
    pub companion_path: PathBuf,
    pub workspace_root: String,
    pub jobs: Vec<JobItem>,
    pub running_count: usize,
    pub recent_count: usize,
    pub table_state: TableState,
    pub should_quit: bool,
    /// Error from the last background refresh. Owned and replaced only by
    /// refresh outcomes.
    pub refresh_error: Option<String>,
    /// Error from a user action (cancel, clear, refusals). Never touched by a
    /// refresh; cleared on the next keypress or after ACTION_ERROR_TTL.
    pub action_error: Option<(String, Instant)>,
    /// Non-error feedback from a user action (kill progress and success).
    /// Same lifetime rules as `action_error`.
    pub action_info: Option<(String, Instant)>,
    /// Where background kill threads report back. None until `run_app` wires it.
    pub kill_tx: Option<mpsc::Sender<kill::KillOutcome>>,
    /// Job ids with a kill thread still running.
    pub kill_in_flight: HashSet<String>,
    /// Process table used to capture a kill target (injectable for tests).
    pub proc_table: Box<dyn kill::ProcTable>,
    pub own_identity: kill::SelfIdentity,
    /// True until the first refresh response for the current mode arrives.
    pub loading: bool,
    pub visible_rows: usize,

    pub focused_pane: FocusedPane,
    pub detail_scroll: usize,
    pub detail_auto_follow: bool,
    pub detail_visible_lines: usize,
    pub detail_total_lines: usize,
    pub detail_cache: Option<DetailCache>,
    pub detail_wrap: bool,
    pub last_selected_job_id: Option<String>,

    pub all_jobs: Vec<JobItem>,
    pub filter_query: String,
    pub input_mode: InputMode,
    pub all_workspaces: bool,
    pub job_workspaces: HashMap<String, WorkspaceInfo>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            companion_path: PathBuf::new(),
            workspace_root: ".".to_string(),
            jobs: Vec::new(),
            running_count: 0,
            recent_count: 0,
            table_state: TableState::default(),
            should_quit: false,
            refresh_error: None,
            action_error: None,
            action_info: None,
            kill_tx: None,
            kill_in_flight: HashSet::new(),
            proc_table: Box::new(kill::LiveProcTable),
            own_identity: kill::SelfIdentity::current(),
            loading: true,
            visible_rows: 10,
            focused_pane: FocusedPane::Table,
            detail_scroll: 0,
            detail_auto_follow: true,
            detail_visible_lines: 10,
            detail_total_lines: 0,
            detail_cache: None,
            detail_wrap: true,
            last_selected_job_id: None,
            all_jobs: Vec::new(),
            filter_query: String::new(),
            input_mode: InputMode::Normal,
            all_workspaces: false,
            job_workspaces: HashMap::new(),
        }
    }
}

/// Ask the companion to record a killed job as failed. Runs on the kill
/// thread. Never touches the companion's state file directly.
fn run_mark_killed(companion: &Path, target: &kill::KillTarget) -> Result<String, String> {
    let out = Command::new("node")
        .arg(companion)
        .args([
            "mark-killed",
            target.job_id.as_str(),
            "--workspace",
            target.workspace_path.as_str(),
            "--json",
        ])
        .output()
        .map_err(|e| format!("failed to execute node: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(stderr.lines().next().unwrap_or("non-zero exit").trim().to_string());
    }
    let marked = serde_json::from_slice::<serde_json::Value>(&out.stdout)
        .ok()
        .and_then(|v| v.get("marked").and_then(serde_json::Value::as_bool));
    Ok(match marked {
        Some(false) => "job record was already terminal".to_string(),
        _ => "job record marked failed".to_string(),
    })
}

/// Build the companion argument list for cancelling one job.
fn cancel_command_args(job_id: &str, workspace: Option<&str>) -> Vec<String> {
    let mut args = vec!["cancel".to_string()];
    if let Some(ws) = workspace {
        args.push("--workspace".to_string());
        args.push(ws.to_string());
    }
    args.push(job_id.to_string());
    args
}

pub fn fetch_refresh_payload(
    companion_path: &Path,
    mode: RefreshMode,
) -> Result<RefreshPayload, String> {
    match mode {
        RefreshMode::AllWorkspaces => {
            let (jobs, workspaces) =
                load_all_workspace_jobs_from_dir(&resolve_companion_state_dir())
                    .map_err(|err| format!("failed to load workspaces: {err}"))?;
            Ok(RefreshPayload::AllWorkspaces { jobs, workspaces })
        }
        RefreshMode::SingleWorkspace => {
            let data = fetch_status(companion_path)?;

            let mut running: Vec<JobItem> =
                data.running.into_iter().map(JobItem::from_raw).collect();
            sort_jobs_newest_first(&mut running);

            let mut recent_raw = Vec::new();
            if let Some(lf) = data.latest_finished {
                recent_raw.push(lf);
            }
            recent_raw.extend(data.recent);

            let mut recent: Vec<JobItem> = Vec::new();
            for r in recent_raw {
                if !running.iter().any(|j| j.id == r.id) && !recent.iter().any(|j| j.id == r.id) {
                    recent.push(JobItem::from_raw(r));
                }
            }
            sort_jobs_newest_first(&mut recent);

            let mut all_jobs = running;
            all_jobs.extend(recent);

            let (loaded_jobs, loaded_ws) =
                load_all_workspace_jobs_from_dir(&resolve_companion_state_dir())
                    .unwrap_or_else(|_| (Vec::new(), HashMap::new()));

            Ok(RefreshPayload::SingleWorkspace {
                workspace_root: data.workspace_root,
                all_jobs,
                loaded_jobs,
                loaded_ws,
            })
        }
    }
}

impl App {
    pub fn new(companion_path: PathBuf) -> Self {
        Self {
            companion_path,
            ..Default::default()
        }
    }

    pub fn refresh_mode(&self) -> RefreshMode {
        if self.all_workspaces {
            RefreshMode::AllWorkspaces
        } else {
            RefreshMode::SingleWorkspace
        }
    }

    pub fn clear_job_list(&mut self) {
        self.all_jobs.clear();
        self.jobs.clear();
        self.job_workspaces.clear();
        self.running_count = 0;
        self.recent_count = 0;
        self.table_state.select(None);
        self.detail_cache = None;
        self.detail_total_lines = 0;
        self.detail_scroll = 0;
        self.last_selected_job_id = None;
    }

    pub fn toggle_all_workspaces(&mut self) {
        self.all_workspaces = !self.all_workspaces;
        self.clear_job_list();
        self.loading = true;
    }

    /// The workspace root as a real path, or None while it is still the empty
    /// or "." placeholder used before the companion reports one.
    pub fn known_workspace_root(&self) -> Option<&str> {
        let root = self.workspace_root.trim();
        if root.is_empty() || root == "." {
            None
        } else {
            Some(self.workspace_root.as_str())
        }
    }

    pub fn set_action_error(&mut self, msg: String) {
        self.action_error = Some((msg, Instant::now()));
    }

    pub fn clear_action_error(&mut self) {
        self.action_error = None;
    }

    pub fn set_action_info(&mut self, msg: String) {
        self.action_info = Some((msg, Instant::now()));
    }

    pub fn action_info_text(&self) -> Option<&str> {
        self.action_info.as_ref().map(|(m, _)| m.as_str())
    }

    pub fn action_error_text(&self) -> Option<&str> {
        self.action_error.as_ref().map(|(m, _)| m.as_str())
    }

    /// Drop the action error once it is older than ACTION_ERROR_TTL.
    pub fn expire_action_error(&mut self, now: Instant) {
        if let Some((_, at)) = &self.action_info {
            if now.saturating_duration_since(*at) >= ACTION_ERROR_TTL {
                self.action_info = None;
            }
        }
        if let Some((_, at)) = &self.action_error {
            if now.saturating_duration_since(*at) >= ACTION_ERROR_TTL {
                self.action_error = None;
            }
        }
    }

    pub fn selected_job(&self) -> Option<&JobItem> {
        self.table_state.selected().and_then(|i| self.jobs.get(i))
    }

    pub fn check_selection_changed(&mut self) {
        let current_id = self.selected_job().map(|j| j.id.clone());
        if current_id != self.last_selected_job_id {
            self.last_selected_job_id = current_id;
            self.reset_detail_to_bottom();
        }
    }

    pub fn reset_detail_to_bottom(&mut self) {
        self.detail_auto_follow = true;
        self.detail_scroll = self.max_detail_scroll();
    }

    pub fn max_detail_scroll(&self) -> usize {
        self.detail_total_lines
            .saturating_sub(self.detail_visible_lines)
    }

    pub fn scroll_detail_down(&mut self, amount: usize) {
        let max = self.max_detail_scroll();
        self.detail_scroll = clamp_scroll(
            self.detail_scroll + amount,
            self.detail_total_lines,
            self.detail_visible_lines,
        );
        if self.detail_scroll >= max {
            self.detail_auto_follow = true;
        }
    }

    pub fn scroll_detail_up(&mut self, amount: usize) {
        self.detail_scroll = self.detail_scroll.saturating_sub(amount);
        self.detail_auto_follow = false;
    }

    pub fn scroll_detail_top(&mut self) {
        self.detail_scroll = 0;
        if self.max_detail_scroll() > 0 {
            self.detail_auto_follow = false;
        }
    }

    pub fn scroll_detail_bottom(&mut self) {
        self.detail_scroll = self.max_detail_scroll();
        self.detail_auto_follow = true;
    }

    pub fn scroll_detail_half_page_down(&mut self) {
        let amount = (self.detail_visible_lines / 2).max(1);
        self.scroll_detail_down(amount);
    }

    pub fn scroll_detail_half_page_up(&mut self) {
        let amount = (self.detail_visible_lines / 2).max(1);
        self.scroll_detail_up(amount);
    }

    /// Flip the detail pane between reflowing long trace lines and letting
    /// them run off the right edge. Wrapping changes the line count, so the
    /// cached render is dropped and the scroll position re-clamped on redraw.
    pub fn toggle_detail_wrap(&mut self) {
        self.detail_wrap = !self.detail_wrap;
        self.detail_cache = None;
    }

    pub fn toggle_focus(&mut self) {
        self.focused_pane = match self.focused_pane {
            FocusedPane::Table => FocusedPane::Detail,
            FocusedPane::Detail => FocusedPane::Table,
        };
    }

    pub fn apply_filter(&mut self) {
        let prev_selected_id = self.selected_job().map(|j| j.id.clone());

        if self.filter_query.is_empty() {
            self.jobs = self.all_jobs.clone();
        } else {
            self.jobs = self
                .all_jobs
                .iter()
                .filter(|job| matches_filter(job, &self.filter_query))
                .cloned()
                .collect();
        }

        if self.jobs.is_empty() {
            self.table_state.select(None);
        } else if let Some(prev_id) = prev_selected_id {
            if let Some(pos) = self.jobs.iter().position(|j| j.id == prev_id) {
                self.table_state.select(Some(pos));
            } else {
                self.table_state.select(Some(0));
            }
        } else {
            self.table_state.select(Some(0));
        }
        self.check_selection_changed();
    }

    pub fn apply_refresh_outcome(&mut self, outcome: Result<RefreshPayload, String>) {
        match outcome {
            Ok(RefreshPayload::AllWorkspaces { jobs, workspaces }) => {
                self.job_workspaces = workspaces;
                self.running_count = jobs
                    .iter()
                    .filter(|j| j.status_category == StatusCategory::Active)
                    .count();
                self.recent_count = jobs.len().saturating_sub(self.running_count);
                self.all_jobs = jobs;
                self.refresh_error = None;
                self.loading = false;
                self.apply_filter();
            }
            Ok(RefreshPayload::SingleWorkspace {
                workspace_root,
                all_jobs,
                loaded_jobs,
                loaded_ws,
            }) => {
                if let Some(ws) = workspace_root {
                    self.workspace_root = ws;
                }
                self.all_jobs = all_jobs;
                self.job_workspaces.clear();
                self.merge_descendant_jobs(loaded_jobs, &loaded_ws);
                self.refresh_error = None;
                self.loading = false;
            }
            Err(err) => {
                self.clear_job_list();
                self.refresh_error = Some(err);
                self.loading = false;
            }
        }
    }

    pub fn refresh(&mut self) {
        let mode = self.refresh_mode();
        let outcome = fetch_refresh_payload(&self.companion_path, mode);
        self.apply_refresh_outcome(outcome);
    }

    pub fn merge_descendant_jobs(
        &mut self,
        loaded_jobs: Vec<JobItem>,
        loaded_ws: &HashMap<String, WorkspaceInfo>,
    ) {
        // Base workspace info for jobs already present from single-workspace fetch.
        // Keep the known workspace_root path if the disk state.json is a legacy
        // record lacking `workspacePath` (so loaded_ws has path: None).
        let root = self.known_workspace_root().map(str::to_string);
        for job in &self.all_jobs {
            match loaded_ws.get(&job.id) {
                Some(info) if info.path.is_some() => {
                    self.job_workspaces.insert(job.id.clone(), info.clone());
                }
                Some(info) if root.is_none() => {
                    self.job_workspaces.insert(job.id.clone(), info.clone());
                }
                _ => {
                    if let Some(root) = &root {
                        self.job_workspaces.insert(
                            job.id.clone(),
                            WorkspaceInfo {
                                label: format_workspace_label(Some(root), ""),
                                path: Some(root.clone()),
                            },
                        );
                    }
                }
            }
        }

        // Include jobs from any workspace whose recorded path is a descendant of workspace_root
        if let Some(root) = &root {
            for job in loaded_jobs {
                if let Some(ws_info) = loaded_ws.get(&job.id) {
                    if let Some(ws_path) = ws_info.path.as_deref() {
                        if is_descendant_workspace(root, ws_path)
                            && !self.all_jobs.iter().any(|j| j.id == job.id)
                        {
                            self.job_workspaces.insert(job.id.clone(), ws_info.clone());
                            self.all_jobs.push(job);
                        }
                    }
                }
            }
        }

        sort_jobs_newest_first(&mut self.all_jobs);
        self.running_count = self
            .all_jobs
            .iter()
            .filter(|j| j.status_category == StatusCategory::Active)
            .count();
        self.recent_count = self.all_jobs.len().saturating_sub(self.running_count);
        self.apply_filter();
    }

    pub fn should_show_workspace_columns(&self) -> bool {
        if self.all_workspaces {
            return true;
        }

        let job_list = if !self.jobs.is_empty() {
            &self.jobs
        } else {
            &self.all_jobs
        };

        let mut distinct = HashSet::new();
        for job in job_list {
            if let Some(info) = self.job_workspaces.get(&job.id) {
                if let Some(path) = &info.path {
                    let trimmed = path.trim_end_matches('/');
                    let p = if trimmed.is_empty() {
                        path.as_str()
                    } else {
                        trimmed
                    };
                    distinct.insert(p);
                } else {
                    distinct.insert(info.label.as_str());
                }
            } else if let Some(root) = self.known_workspace_root() {
                let trimmed = root.trim_end_matches('/');
                let p = if trimmed.is_empty() { root } else { trimmed };
                distinct.insert(p);
            } else {
                distinct.insert("-");
            }
        }
        distinct.len() > 1
    }

    pub fn request_cancel_selected(&mut self) {
        let job = match self.selected_job() {
            Some(j) => j.clone(),
            None => return,
        };

        if job.status_category != StatusCategory::Active {
            self.set_action_error(format!("Job {} is not active ({})", job.id, job.status));
            return;
        }

        // Companion's resolveCancelableJob only matches jobs with status === "running".
        if !job.status.trim().eq_ignore_ascii_case("running") {
            self.set_action_error(format!(
                "Cannot cancel job {} in '{}' status (companion only cancels 'running' jobs)",
                job.id, job.status
            ));
            return;
        }

        // Pass `--workspace <path>` whenever the job's workspace path is known
        // (both in all-workspaces mode and for worktree jobs merged into the
        // single-workspace view).
        let fallback_root = if self.all_workspaces {
            None
        } else {
            self.known_workspace_root().map(str::to_string)
        };
        let workspace = match self.job_workspaces.get(&job.id) {
            Some(info) => match &info.path {
                Some(p) => Some(p.clone()),
                None if fallback_root.is_some() => fallback_root,
                None => {
                    let msg = format!(
                        "Cannot cancel: no workspace path recorded for this job ({})",
                        info.label
                    );
                    self.set_action_error(msg);
                    return;
                }
            },
            None => fallback_root,
        };

        self.input_mode = InputMode::ConfirmCancel {
            job_id: job.id,
            workspace,
        };
    }

    /// Workspace path for a job, for companion commands that need one. Same
    /// resolution order as cancel, but an unknown workspace is a refusal.
    fn workspace_path_for(&self, job_id: &str) -> Result<String, String> {
        let fallback = if self.all_workspaces {
            None
        } else {
            self.known_workspace_root().map(str::to_string)
        };
        match self.job_workspaces.get(job_id) {
            Some(info) => match &info.path {
                Some(p) => Ok(p.clone()),
                None => fallback.ok_or_else(|| {
                    format!("no workspace path recorded for this job ({})", info.label)
                }),
            },
            None => fallback.ok_or_else(|| "no workspace path known for this job".to_string()),
        }
    }

    /// `K`: capture an immutable kill target from the selected job and open
    /// the confirm dialog. Every refusal is reported through `action_error`
    /// and no dialog opens.
    pub fn request_kill_selected(&mut self) {
        let job = match self.selected_job() {
            Some(j) => j.clone(),
            None => return,
        };
        let workspace = match self.workspace_path_for(&job.id) {
            Ok(w) => w,
            Err(e) => {
                self.set_action_error(format!("Cannot kill job {}: {e}", job.id));
                return;
            }
        };
        if self.kill_in_flight.contains(&job.id) {
            self.set_action_error(format!("A kill of job {} is already in progress", job.id));
            return;
        }
        match kill::capture_target(
            self.proc_table.as_ref(),
            &self.own_identity,
            &job.id,
            &job.status,
            &workspace,
            job.pid,
            job.pid_start_time.as_deref(),
        ) {
            Ok(target) => self.input_mode = InputMode::ConfirmKill { target },
            Err(msg) => self.set_action_error(msg),
        }
    }

    /// Confirmed kill: run SIGTERM, escalation and the record update on a
    /// background thread. Acts only on the captured `target`.
    pub fn start_kill(&mut self, target: kill::KillTarget) {
        let Some(tx) = self.kill_tx.clone() else {
            self.set_action_error("kill is unavailable (no outcome channel)".to_string());
            return;
        };
        if !self.kill_in_flight.insert(target.job_id.clone()) {
            self.set_action_error(format!("A kill of job {} is already in progress", target.job_id));
            return;
        }
        self.set_action_info(format!(
            "Killing job {} (pid {}), SIGKILL after {}s if needed...",
            target.job_id,
            target.pid,
            kill::KILL_GRACE.as_secs()
        ));
        let companion = self.companion_path.clone();
        let own = self.own_identity;
        std::thread::spawn(move || {
            let outcome = kill::execute_kill(
                &kill::LiveProcTable,
                &kill::LibcSignaler,
                &target,
                &own,
                kill::KILL_GRACE,
                &std::thread::sleep,
                &|t| run_mark_killed(&companion, t),
            );
            let _ = tx.send(outcome);
        });
    }

    /// Fold a finished kill into the UI. Errors go to `action_error` (which a
    /// refresh never touches); success goes to `action_info`.
    pub fn apply_kill_outcome(&mut self, outcome: kill::KillOutcome) {
        self.kill_in_flight.remove(&outcome.job_id);
        self.action_info = None;
        match outcome.severity {
            kill::Severity::Info => self.set_action_info(outcome.message),
            kill::Severity::Error => self.set_action_error(outcome.message),
        }
    }

    pub fn execute_cancel_no_refresh(&mut self, job_id: &str, workspace: Option<&str>) {
        let output = Command::new("node")
            .arg(&self.companion_path)
            .args(cancel_command_args(job_id, workspace))
            .output();
        match output {
            Ok(out) => {
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    self.set_action_error(format!("cancel failed: {}", stderr.trim()));
                } else {
                    self.clear_action_error();
                }
            }
            Err(e) => {
                self.set_action_error(format!("failed to execute node: {e}"));
            }
        }
    }

    pub fn execute_cancel(&mut self, job_id: &str, workspace: Option<&str>) {
        self.execute_cancel_no_refresh(job_id, workspace);
        self.refresh();
    }

    /// Collects unique workspace paths and any workspace labels lacking a path.
    ///
    /// The all-workspace view aggregates jobs across multiple repositories, where
    /// each job record may identify its workspace path. We deduplicate paths so
    /// companion operations run exactly once per repository, and collect labels of
    /// workspaces missing a filesystem path because the companion CLI requires a
    /// concrete directory target to resolve and mutate state.
    pub fn collect_workspace_targets(&self) -> (Vec<String>, Vec<String>) {
        let mut target_paths = Vec::new();
        let mut skipped_workspaces = Vec::new();
        for info in self.job_workspaces.values() {
            if let Some(p) = info.path.as_ref().filter(|p| !p.is_empty() && p.as_str() != ".") {
                target_paths.push(p.clone());
            } else {
                skipped_workspaces.push(info.label.clone());
            }
        }
        target_paths.sort();
        target_paths.dedup();
        skipped_workspaces.sort();
        skipped_workspaces.dedup();
        (target_paths, skipped_workspaces)
    }

    /// Clear targets every workspace the job list shows, in both views. The
    /// single-workspace view merges in jobs from worktrees nested under the
    /// root, and a bare `clear` would only reach the workspace the companion
    /// resolves from our working directory, leaving those jobs behind.
    pub fn request_clear(&mut self) {
        let (target_paths, skipped_workspaces) = self.collect_workspace_targets();
        let mut total_cleared = 0;
        let mut succeeded_targets = Vec::new();
        let mut errors = Vec::new();

        if !skipped_workspaces.is_empty() {
            errors.push(format!(
                "skipped workspace(s) without path (cannot be targeted): {}",
                skipped_workspaces.join(", ")
            ));
        }

        for path in target_paths {
            let output = Command::new("node")
                .arg(&self.companion_path)
                .arg("clear")
                .arg("--workspace")
                .arg(&path)
                .arg("--dry-run")
                .arg("--json")
                .output();

            match output {
                Ok(out) => {
                    if !out.status.success() {
                        let stderr = String::from_utf8_lossy(&out.stderr);
                        errors.push(format!(
                            "clear dry-run failed for {path}: {}",
                            stderr.trim()
                        ));
                    } else {
                        let stdout = String::from_utf8_lossy(&out.stdout);
                        match serde_json::from_str::<ClearResult>(&stdout) {
                            Ok(res) => {
                                total_cleared += res.cleared.len();
                                if !res.cleared.is_empty() {
                                    succeeded_targets.push(path);
                                }
                            }
                            Err(e) => {
                                errors.push(format!("invalid clear json for {path}: {e}"));
                            }
                        }
                    }
                }
                Err(e) => {
                    errors.push(format!("failed to execute node for {path}: {e}"));
                }
            }
        }

        if errors.is_empty() {
            self.clear_action_error();
        } else {
            self.set_action_error(errors.join("; "));
        }

        if total_cleared == 0 && !errors.is_empty() {
            return;
        }

        self.input_mode = InputMode::ConfirmClear {
            count: total_cleared,
            targets: succeeded_targets,
            dry_run_errors: errors,
        };
    }

    /// Run the confirmed clear. dry_run_errors are the problems found while
    /// planning it; they are reported together with any execution errors.
    pub fn execute_clear_no_refresh(&mut self, targets: &[String], dry_run_errors: &[String]) {
        let mut errors: Vec<String> = dry_run_errors.to_vec();

        for path in targets {
            let output = Command::new("node")
                .arg(&self.companion_path)
                .arg("clear")
                .arg("--workspace")
                .arg(path)
                .arg("--json")
                .output();

            match output {
                Ok(out) => {
                    if !out.status.success() {
                        let stderr = String::from_utf8_lossy(&out.stderr);
                        errors.push(format!("clear failed for {path}: {}", stderr.trim()));
                    }
                }
                Err(e) => {
                    errors.push(format!("failed to execute node for {path}: {e}"));
                }
            }
        }

        if errors.is_empty() {
            self.clear_action_error();
        } else {
            self.set_action_error(errors.join("; "));
        }
    }

    pub fn execute_clear(&mut self, targets: &[String], dry_run_errors: &[String]) {
        self.execute_clear_no_refresh(targets, dry_run_errors);
        self.refresh();
    }

    pub fn move_down(&mut self, amount: usize) {
        if self.jobs.is_empty() {
            self.table_state.select(None);
            return;
        }
        let current = self.table_state.selected().unwrap_or(0);
        let next = (current + amount).min(self.jobs.len() - 1);
        self.table_state.select(Some(next));
        self.check_selection_changed();
    }

    pub fn move_up(&mut self, amount: usize) {
        if self.jobs.is_empty() {
            self.table_state.select(None);
            return;
        }
        let current = self.table_state.selected().unwrap_or(0);
        let next = current.saturating_sub(amount);
        self.table_state.select(Some(next));
        self.check_selection_changed();
    }

    pub fn select_first(&mut self) {
        if !self.jobs.is_empty() {
            self.table_state.select(Some(0));
            self.check_selection_changed();
        }
    }

    pub fn select_last(&mut self) {
        if !self.jobs.is_empty() {
            self.table_state.select(Some(self.jobs.len() - 1));
            self.check_selection_changed();
        }
    }

    pub fn half_page_down(&mut self) {
        let amount = (self.visible_rows / 2).max(1);
        self.move_down(amount);
    }

    pub fn half_page_up(&mut self) {
        let amount = (self.visible_rows / 2).max(1);
        self.move_up(amount);
    }
}

pub fn sort_jobs_newest_first(jobs: &mut [JobItem]) {
    jobs.sort_by(|a, b| {
        let key_a = a
            .updated_at
            .as_deref()
            .or(a.created_at.as_deref())
            .unwrap_or("");
        let key_b = b
            .updated_at
            .as_deref()
            .or(b.created_at.as_deref())
            .unwrap_or("");
        key_b.cmp(key_a)
    });
}

fn fetch_status(companion: &Path) -> Result<StatusOutput, String> {
    let output = Command::new("node")
        .arg(companion)
        .arg("status")
        .arg("--json")
        .arg("--all")
        .output()
        .map_err(|e| format!("failed to execute node: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("companion failed: {}", stderr.trim()));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(&stdout).map_err(|e| format!("invalid json: {e}"))
}

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    }
}

fn setup_panic_hook() {
    let original = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
        original(info);
    }));
}

fn render_ui(frame: &mut Frame, app: &mut App) {
    let area = frame.area();

    // Guard narrow or short window against subtraction overflow
    if area.width < 10 || area.height < 4 {
        let msg = Paragraph::new("Terminal too small")
            .alignment(Alignment::Center)
            .style(Style::default().fg(DIM));
        frame.render_widget(msg, area);
        return;
    }

    let footer_height = if matches!(app.input_mode, InputMode::ConfirmKill { .. }) {
        if area.height >= 10 {
            2
        } else {
            1
        }
    } else if app.input_mode != InputMode::Normal {
        1
    } else if area.height >= 12 {
        2
    } else {
        1
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(footer_height),
        ])
        .split(area);

    let header_area = chunks[0];
    let main_area = chunks[1];
    let footer_area = chunks[2];

    let (table_area, detail_area): (Rect, Option<Rect>) = if area.height < 20 {
        (main_area, None)
    } else {
        let main_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
            .split(main_area);
        (main_chunks[0], Some(main_chunks[1]))
    };

    // Compute visible rows for half-page scrolling (excluding headers and borders)
    app.visible_rows = table_area.height.saturating_sub(3) as usize;

    let mut header_spans = Vec::new();
    if app.all_workspaces {
        header_spans.push(Span::styled(
            "Workspace: ",
            Style::default().add_modifier(Modifier::BOLD),
        ));
        header_spans.push(Span::styled(
            "ALL WORKSPACES",
            Style::default().fg(SPECIAL).add_modifier(Modifier::BOLD),
        ));
    } else {
        header_spans.push(Span::styled(
            "Workspace: ",
            Style::default().add_modifier(Modifier::BOLD),
        ));
        header_spans.push(Span::styled(
            &app.workspace_root,
            Style::default().fg(ACCENT),
        ));
    }

    header_spans.push(Span::raw("  |  "));
    if app.loading {
        header_spans.push(Span::styled(
            "Loading\u{2026}",
            Style::default().fg(DIM).add_modifier(Modifier::BOLD),
        ));
    } else {
        header_spans.push(Span::styled(
            format!("{} running", app.running_count),
            Style::default().fg(WARN).add_modifier(Modifier::BOLD),
        ));
        header_spans.push(Span::raw(", "));
        header_spans.push(Span::styled(
            format!("{} recent", app.recent_count),
            Style::default().fg(OK).add_modifier(Modifier::BOLD),
        ));
        header_spans.push(Span::raw(format!(" ({} total)", app.all_jobs.len())));
    }

    if !app.filter_query.is_empty() {
        header_spans.push(Span::raw("  |  "));
        header_spans.push(Span::styled(
            "Filter: ",
            Style::default().add_modifier(Modifier::BOLD),
        ));
        header_spans.push(Span::styled(
            format!("\"{}\"", app.filter_query),
            Style::default().fg(WARN),
        ));
        header_spans.push(Span::styled(
            format!(" ({}/{} matches)", app.jobs.len(), app.all_jobs.len()),
            Style::default().fg(WARN).add_modifier(Modifier::BOLD),
        ));
    }

    if let Some(err) = &app.refresh_error {
        header_spans.push(Span::raw("  |  "));
        header_spans.push(Span::styled(
            format!("Error: {err}"),
            Style::default().fg(ERROR),
        ));
    }
    if let Some(err) = app.action_error_text() {
        header_spans.push(Span::raw("  |  "));
        header_spans.push(Span::styled(
            format!("Error: {err}"),
            Style::default().fg(ERROR),
        ));
    }
    if let Some(info) = app.action_info_text() {
        header_spans.push(Span::raw("  |  "));
        header_spans.push(Span::styled(info.to_string(), Style::default().fg(OK)));
    }

    let header_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(" OpenCode Companion ");
    let header_paragraph = Paragraph::new(Line::from(header_spans)).block(header_block);
    frame.render_widget(header_paragraph, header_area);

    let table_border_style = if app.focused_pane == FocusedPane::Table || detail_area.is_none() {
        Style::default().fg(ACCENT)
    } else {
        Style::default().fg(DIM)
    };

    if app.jobs.is_empty() {
        let empty_block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(table_border_style)
            .title(" Jobs ");
        let empty_message = if app.loading {
            "Loading\u{2026}".to_string()
        } else if !app.filter_query.is_empty() {
            format!("No jobs match filter \"{}\".", app.filter_query)
        } else if app.all_workspaces {
            "No OpenCode jobs found across workspaces.".to_string()
        } else {
            "No OpenCode jobs found for this workspace.".to_string()
        };
        let empty_text = Paragraph::new(empty_message)
            .block(empty_block)
            .alignment(Alignment::Center)
            .style(Style::default().fg(DIM));
        frame.render_widget(empty_text, table_area);
    } else {
        let columns = visible_columns(table_area.width, app.should_show_workspace_columns());
        let widths = columns.iter().map(|c| match c {
            Column::Request => Constraint::Min(REQUEST_MIN_WIDTH),
            c => Constraint::Length(c.header_and_width().1),
        });
        let header_cells = columns.iter().map(|c| c.header_and_width().0);

        let home = std::env::var("HOME").ok();
        let rows: Vec<Row> = app
            .jobs
            .iter()
            .map(|job| {
                Row::new(columns.iter().map(|column| match column {
                    Column::Status => {
                        Cell::from(job.status.as_str()).style(job.status_category.style())
                    }
                    Column::Directory => {
                        // Jobs the companion ran here have no entry of their own.
                        let dir = match app.job_workspaces.get(&job.id) {
                            Some(info) => match info.path.as_deref() {
                                Some(p) => compact_dir(p, home.as_deref()),
                                // No recorded path is why `c` cannot clear it.
                                None => "-".to_string(),
                            },
                            None => app
                                .known_workspace_root()
                                .map_or("-".to_string(), |p| compact_dir(p, home.as_deref())),
                        };
                        Cell::from(dir).style(Style::default().fg(DIM))
                    }
                    Column::Id => Cell::from(short_id(&job.id)),
                    Column::Agent => {
                        Cell::from(job.type_agent.rsplit('/').next().unwrap_or_default())
                    }
                    Column::Backend => Cell::from(job.backend.as_str()),
                    Column::Model => {
                        Cell::from(job.model.strip_prefix("gemini-").unwrap_or(&job.model))
                    }
                    Column::Started => Cell::from(job.started.as_str()),
                    Column::Elapsed => Cell::from(job.elapsed.as_str()),
                    Column::Idle => Cell::from(job.idle.as_str()),
                    Column::TotalIdle => Cell::from(job.total_idle.as_str()),
                    Column::Tools => Cell::from(job.tools.as_str()),
                    Column::Request => match &job.failure_reason {
                        Some(reason) => {
                            Cell::from(reason.as_str()).style(Style::default().fg(ERROR))
                        }
                        None => Cell::from(job.request_first_line.as_str()),
                    },
                }))
            })
            .collect();

        let table_focused = app.focused_pane == FocusedPane::Table || detail_area.is_none();
        let (row_highlight_style, highlight_symbol) = if table_focused {
            (
                Style::default()
                    .bg(ACCENT)
                    .fg(BG_DARK)
                    .add_modifier(Modifier::BOLD),
                "> ",
            )
        } else {
            (Style::default().bg(ROW_SEL_BG).fg(FG), "  ")
        };

        let table = Table::new(rows, widths)
            .header(
                Row::new(header_cells)
                    .style(Style::default().add_modifier(Modifier::BOLD))
                    .bottom_margin(1),
            )
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(table_border_style)
                    .title(" Jobs "),
            )
            .row_highlight_style(row_highlight_style)
            .highlight_symbol(highlight_symbol);

        frame.render_stateful_widget(table, table_area, &mut app.table_state);
    }

    if let Some(d_area) = detail_area {
        let inner_width = d_area.width.saturating_sub(2);
        let inner_height = d_area.height.saturating_sub(2);
        app.detail_visible_lines = inner_height as usize;

        let (job_id, log_stamp, result_stamp, need_reload) = if let Some(job) = app.selected_job()
        {
            let p = job.log_file.as_ref().map(PathBuf::from);
            let l_stamp = p.as_deref().and_then(read_file_stamp);
            let r_stamp = p
                .as_deref()
                .map(result_path_from_log_path)
                .and_then(|rp| read_file_stamp(&rp));
            let reload = match &app.detail_cache {
                Some(cache) => {
                    cache.job_id != job.id
                        || cache.status != job.status
                        || cache.error_message != job.error_message
                        || cache.agent_output != job.agent_output
                        || cache.log_stamp != l_stamp
                        || cache.result_stamp != r_stamp
                        || cache.width != inner_width
                        || cache.wrap != app.detail_wrap
                }
                None => true,
            };
            (Some(job.id.clone()), l_stamp, r_stamp, reload)
        } else {
            (None, None, None, app.detail_cache.is_some())
        };

        if need_reload {
            let wrap = app.detail_wrap;
            if let (Some(id), Some(job)) = (job_id, app.selected_job()) {
                let lines = load_detail_lines(job, inner_width, wrap);
                app.detail_cache = Some(DetailCache {
                    job_id: id,
                    status: job.status.clone(),
                    error_message: job.error_message.clone(),
                    agent_output: job.agent_output.clone(),
                    wrap,
                    log_stamp,
                    result_stamp,
                    width: inner_width,
                    lines,
                });
            } else {
                app.detail_cache = None;
            }
        }

        app.detail_total_lines = app.detail_cache.as_ref().map(|c| c.lines.len()).unwrap_or(0);

        if app.detail_auto_follow {
            app.detail_scroll = app.max_detail_scroll();
        } else {
            app.detail_scroll = clamp_scroll(
                app.detail_scroll,
                app.detail_total_lines,
                app.detail_visible_lines,
            );
        }

        let visible_lines = match &app.detail_cache {
            Some(cache) => {
                visible_detail_slice(&cache.lines, app.detail_scroll, app.detail_visible_lines)
            }
            None => vec![Line::from(Span::styled(
                "No job selected.",
                Style::default().fg(DIM),
            ))],
        };

        let detail_border_style = if app.focused_pane == FocusedPane::Detail {
            Style::default().fg(ACCENT)
        } else {
            Style::default().fg(DIM)
        };

        let detail_block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(detail_border_style)
            .title(match app.selected_job() {
                Some(job) if !job.model.is_empty() => format!(" Detail | model: {} ", job.model),
                _ => " Detail ".to_string(),
            });

        let detail_paragraph = Paragraph::new(visible_lines).block(detail_block);

        frame.render_widget(detail_paragraph, d_area);
    }

    match &app.input_mode {
        InputMode::Filter => {
            let filter_spans = vec![
                Span::styled(
                    " / ",
                    Style::default().fg(WARN).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    &app.filter_query,
                    Style::default().fg(FG).add_modifier(Modifier::BOLD),
                ),
                Span::styled("█", Style::default().fg(WARN)),
                Span::raw("  "),
                Span::styled("(Enter: apply, Esc: cancel)", Style::default().fg(DIM)),
            ];
            let filter_paragraph =
                Paragraph::new(Line::from(filter_spans)).style(Style::default().bg(BG_DARK));
            frame.render_widget(filter_paragraph, footer_area);
        }
        InputMode::ConfirmCancel { job_id, .. } => {
            let prompt_spans = vec![
                Span::styled(
                    " Cancel job ",
                    Style::default().fg(ERROR).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    job_id.as_str(),
                    Style::default().fg(FG).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "? [y to confirm, any other key to abort] ",
                    Style::default().fg(WARN),
                ),
            ];
            let prompt_paragraph =
                Paragraph::new(Line::from(prompt_spans)).style(Style::default().bg(BG_DARK));
            frame.render_widget(prompt_paragraph, footer_area);
        }
        InputMode::ConfirmKill { target } => {
            let bold_err = Style::default().fg(ERROR).add_modifier(Modifier::BOLD);
            let bold_fg = Style::default().fg(FG).add_modifier(Modifier::BOLD);
            let lines = if footer_height >= 2 {
                vec![
                    Line::from(vec![
                        Span::styled(" Kill job ", bold_err),
                        Span::styled(target.job_id.as_str(), bold_fg),
                        Span::styled(format!(" [{}] pid {}", target.status, target.pid), bold_fg),
                    ]),
                    Line::from(vec![
                        Span::styled(
                            format!(" ws {} ", target.workspace_path),
                            Style::default().fg(DIM),
                        ),
                        Span::styled("[y: kill process tree, n/Esc: abort] ", Style::default().fg(WARN)),
                    ]),
                ]
            } else {
                vec![Line::from(vec![
                    Span::styled(" Kill ", bold_err),
                    Span::styled(format!("{} pid {}", target.job_id, target.pid), bold_fg),
                    Span::styled("? [y/n] ", Style::default().fg(WARN)),
                ])]
            };
            let prompt_paragraph = Paragraph::new(lines).style(Style::default().bg(BG_DARK));
            frame.render_widget(prompt_paragraph, footer_area);
        }
        InputMode::ConfirmClear { count, .. } => {
            let prompt_spans = vec![
                Span::styled(
                    format!(" Clear {count} finished job(s)? "),
                    Style::default().fg(ERROR).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "[y to confirm, any other key to abort] ",
                    Style::default().fg(WARN),
                ),
            ];
            let prompt_paragraph =
                Paragraph::new(Line::from(prompt_spans)).style(Style::default().bg(BG_DARK));
            frame.render_widget(prompt_paragraph, footer_area);
        }
        InputMode::Normal => {
            let line1 = Line::from(vec![
                Span::styled(
                    " Tab",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(": focus  "),
                Span::styled(
                    "j/k",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(": nav/scroll  "),
                Span::styled(
                    "g/G",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(": top/bottom  "),
                Span::styled(
                    "^d/^u",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(": half-page  "),
                Span::styled(
                    "r",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(": refresh  "),
                Span::styled(
                    "q",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(": quit"),
            ]);

            let line2 = Line::from(vec![
                Span::styled(
                    " /",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(": filter  "),
                Span::styled(
                    "c",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(": cancel  "),
                Span::styled(
                    "X",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(": clear  "),
                Span::styled(
                    "K",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(": kill  "),
                Span::styled(
                    "a",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(": toggle all ws  "),
                Span::styled(
                    "w",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(if app.detail_wrap {
                    ": wrap on"
                } else {
                    ": wrap off"
                }),
            ]);

            let footer_paragraph = if footer_height >= 2 {
                Paragraph::new(vec![line1, line2]).style(Style::default().bg(DIM).fg(FG))
            } else {
                Paragraph::new(line1).style(Style::default().bg(DIM).fg(FG))
            };
            frame.render_widget(footer_paragraph, footer_area);
        }
    }
}

pub fn visible_detail_slice<'a>(
    lines: &'a [Line<'static>],
    scroll: usize,
    visible_height: usize,
) -> Vec<Line<'a>> {
    let start = scroll.min(lines.len());
    let end = start.saturating_add(visible_height).min(lines.len());
    lines[start..end]
        .iter()
        .map(|line| {
            Line::from(
                line.spans
                    .iter()
                    .map(|s| Span::styled(s.content.as_ref(), s.style))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    None,
    Quit,
    RefreshNow,
}

impl App {
    fn cancel_filter(&mut self) {
        self.filter_query.clear();
        self.apply_filter();
        self.input_mode = InputMode::Normal;
    }

    pub fn handle_key_event(&mut self, key: KeyEvent) -> KeyAction {
        // Any user action dismisses the previous action error; handlers below
        // may set a fresh one.
        self.clear_action_error();
        self.action_info = None;
        match self.input_mode {
            InputMode::Filter => match key.code {
                KeyCode::Enter | KeyCode::Char('\n') | KeyCode::Char('\r') => {
                    self.input_mode = InputMode::Normal;
                    self.focused_pane = FocusedPane::Table;
                    KeyAction::None
                }
                KeyCode::Char('j') | KeyCode::Char('m')
                    if key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    self.input_mode = InputMode::Normal;
                    self.focused_pane = FocusedPane::Table;
                    KeyAction::None
                }
                KeyCode::Esc => {
                    self.cancel_filter();
                    KeyAction::None
                }
                KeyCode::Char('[') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.cancel_filter();
                    KeyAction::None
                }
                KeyCode::Backspace => {
                    self.filter_query.pop();
                    self.apply_filter();
                    KeyAction::None
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.cancel_filter();
                    KeyAction::None
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.filter_query.push(c);
                    self.apply_filter();
                    KeyAction::None
                }
                _ => KeyAction::None,
            },
            InputMode::ConfirmCancel {
                ref job_id,
                ref workspace,
            } => {
                let id = job_id.clone();
                let ws = workspace.clone();
                self.input_mode = InputMode::Normal;
                if key.code == KeyCode::Char('y') || key.code == KeyCode::Char('Y') {
                    self.execute_cancel_no_refresh(&id, ws.as_deref());
                    KeyAction::RefreshNow
                } else {
                    KeyAction::None
                }
            }
            InputMode::ConfirmKill { ref target } => {
                let target = target.clone();
                self.input_mode = InputMode::Normal;
                if key.code == KeyCode::Char('y') || key.code == KeyCode::Char('Y') {
                    self.start_kill(target);
                }
                KeyAction::None
            }
            InputMode::ConfirmClear {
                ref targets,
                ref dry_run_errors,
                ..
            } => {
                let targets = targets.clone();
                let dry_run_errors = dry_run_errors.clone();
                self.input_mode = InputMode::Normal;
                if key.code == KeyCode::Char('y') || key.code == KeyCode::Char('Y') {
                    self.execute_clear_no_refresh(&targets, &dry_run_errors);
                    KeyAction::RefreshNow
                } else {
                    KeyAction::None
                }
            }
            InputMode::Normal => match key.code {
                KeyCode::Char('q') => KeyAction::Quit,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    KeyAction::Quit
                }
                KeyCode::Char('/') => {
                    self.input_mode = InputMode::Filter;
                    KeyAction::None
                }
                KeyCode::Char('c') => {
                    self.request_cancel_selected();
                    KeyAction::None
                }
                KeyCode::Char('X') => {
                    self.request_clear();
                    KeyAction::None
                }
                KeyCode::Char('K') => {
                    self.request_kill_selected();
                    KeyAction::None
                }
                KeyCode::Char('a') => {
                    self.toggle_all_workspaces();
                    KeyAction::RefreshNow
                }
                KeyCode::Char('w') => {
                    self.toggle_detail_wrap();
                    KeyAction::None
                }
                KeyCode::Tab => {
                    self.toggle_focus();
                    KeyAction::None
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    if self.focused_pane == FocusedPane::Table {
                        self.move_down(1);
                    } else {
                        self.scroll_detail_down(1);
                    }
                    KeyAction::None
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    if self.focused_pane == FocusedPane::Table {
                        self.move_up(1);
                    } else {
                        self.scroll_detail_up(1);
                    }
                    KeyAction::None
                }
                KeyCode::Char('g') => {
                    if self.focused_pane == FocusedPane::Table {
                        self.select_first();
                    } else {
                        self.scroll_detail_top();
                    }
                    KeyAction::None
                }
                KeyCode::Char('G') => {
                    if self.focused_pane == FocusedPane::Table {
                        self.select_last();
                    } else {
                        self.scroll_detail_bottom();
                    }
                    KeyAction::None
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if self.focused_pane == FocusedPane::Table {
                        self.half_page_down();
                    } else {
                        self.scroll_detail_half_page_down();
                    }
                    KeyAction::None
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if self.focused_pane == FocusedPane::Table {
                        self.half_page_up();
                    } else {
                        self.scroll_detail_half_page_up();
                    }
                    KeyAction::None
                }
                KeyCode::Char('r') => KeyAction::RefreshNow,
                _ => KeyAction::None,
            },
        }
    }
}

fn spawn_refresh(
    companion_path: &Path,
    mode: RefreshMode,
    generation: u64,
    tx: &mpsc::Sender<RefreshResponse>,
) {
    let companion = companion_path.to_path_buf();
    let tx = tx.clone();
    std::thread::spawn(move || {
        let outcome = fetch_refresh_payload(&companion, mode);
        let _ = tx.send(RefreshResponse {
            generation,
            mode,
            outcome,
        });
    });
}

/// Single-flight refresh bookkeeping. At most one refresh thread runs at a
/// time; requests that arrive meanwhile are coalesced into one follow-up.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RefreshScheduler {
    pub generation: u64,
    pub in_flight: bool,
    pub pending: bool,
}

/// What to do with a refresh response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResponseDecision {
    /// Apply the response to the app (it is current and nothing newer is queued).
    pub apply: bool,
    /// Spawn a follow-up refresh now, with the scheduler's new generation.
    pub start_next: bool,
}

impl RefreshScheduler {
    /// Ask for a refresh. Returns true when the caller should spawn a thread
    /// for the (new) current generation now.
    pub fn request(&mut self) -> bool {
        if self.in_flight {
            self.pending = true;
            false
        } else {
            self.generation += 1;
            self.in_flight = true;
            true
        }
    }

    /// Record that the in-flight refresh returned.
    pub fn on_response(&mut self, response_generation: u64) -> ResponseDecision {
        self.in_flight = false;
        let current = response_generation == self.generation;
        if self.pending {
            self.pending = false;
            self.generation += 1;
            self.in_flight = true;
            ResponseDecision {
                apply: false,
                start_next: true,
            }
        } else {
            ResponseDecision {
                apply: current,
                start_next: false,
            }
        }
    }
}

fn run_app(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    mut app: App,
) -> Result<(), Box<dyn std::error::Error>> {
    let refresh_interval = Duration::from_secs(3);
    let (tx, rx) = mpsc::channel::<RefreshResponse>();
    let (kill_tx, kill_rx) = mpsc::channel::<kill::KillOutcome>();
    app.kill_tx = Some(kill_tx);
    let mut sched = RefreshScheduler::default();
    let mut last_refresh = Instant::now();
    if sched.request() {
        spawn_refresh(&app.companion_path, app.refresh_mode(), sched.generation, &tx);
    }

    loop {
        while let Ok(msg) = rx.try_recv() {
            let decision = sched.on_response(msg.generation);
            if decision.apply && msg.mode == app.refresh_mode() {
                last_refresh = Instant::now();
                app.apply_refresh_outcome(msg.outcome);
            }
            if decision.start_next {
                last_refresh = Instant::now();
                spawn_refresh(&app.companion_path, app.refresh_mode(), sched.generation, &tx);
            }
        }
        let mut kill_finished = false;
        while let Ok(outcome) = kill_rx.try_recv() {
            app.apply_kill_outcome(outcome);
            kill_finished = true;
        }
        if kill_finished {
            last_refresh = Instant::now();
            if sched.request() {
                spawn_refresh(&app.companion_path, app.refresh_mode(), sched.generation, &tx);
            }
        }
        app.expire_action_error(Instant::now());

        terminal.draw(|f| render_ui(f, &mut app))?;

        let time_until_refresh = refresh_interval.saturating_sub(last_refresh.elapsed());
        let cap = if sched.in_flight { 50 } else { 100 };
        let poll_timeout = time_until_refresh.min(Duration::from_millis(cap));

        if event::poll(poll_timeout)? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    match app.handle_key_event(key) {
                        KeyAction::Quit => break,
                        KeyAction::RefreshNow => {
                            last_refresh = Instant::now();
                            if sched.request() {
                                spawn_refresh(
                                    &app.companion_path,
                                    app.refresh_mode(),
                                    sched.generation,
                                    &tx,
                                );
                            }
                        }
                        KeyAction::None => {}
                    }
                }
            }
        }

        if !sched.in_flight && last_refresh.elapsed() >= refresh_interval {
            last_refresh = Instant::now();
            if sched.request() {
                spawn_refresh(&app.companion_path, app.refresh_mode(), sched.generation, &tx);
            }
        }

        if app.should_quit {
            break;
        }
    }

    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if !io::stdout().is_terminal() {
        eprintln!(
            "oco-tui needs an interactive terminal; use `oco status` when piping or scripting."
        );
        std::process::exit(1);
    }

    let companion_path = match resolve_companion_path() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    };

    setup_panic_hook();

    enable_raw_mode()?;
    let _guard = TerminalGuard;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, crossterm::cursor::Hide)?;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let app = App::new(companion_path);
    run_app(&mut terminal, app)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_status_category_classification() {
        assert_eq!(
            StatusCategory::from_status("pending"),
            StatusCategory::Active
        );
        assert_eq!(
            StatusCategory::from_status("queued"),
            StatusCategory::Active
        );
        assert_eq!(
            StatusCategory::from_status("starting"),
            StatusCategory::Active
        );
        assert_eq!(
            StatusCategory::from_status("investigating"),
            StatusCategory::Active
        );
        assert_eq!(
            StatusCategory::from_status("running"),
            StatusCategory::Active
        );
        assert_eq!(
            StatusCategory::from_status("finalizing"),
            StatusCategory::Active
        );
        assert_eq!(
            StatusCategory::from_status("completed"),
            StatusCategory::Completed
        );
        assert_eq!(
            StatusCategory::from_status("failed"),
            StatusCategory::Failed
        );
        assert_eq!(
            StatusCategory::from_status("cancelled"),
            StatusCategory::Cancelled
        );
        assert_eq!(
            StatusCategory::from_status("canceled"),
            StatusCategory::Cancelled
        );
        assert_eq!(
            StatusCategory::from_status("UNKNOWN_PHASE"),
            StatusCategory::Unknown
        );
    }

    #[test]
    fn test_job_item_from_raw() {
        let raw = RawJob {
            id: "task-123".to_string(),
            job_type: Some("task".to_string()),
            status: Some("running".to_string()),
            backend: Some("agy".to_string()),
            model: None,
            agent: Some("coder".to_string()),
            created_at: Some("2026-09-07T10:00:00Z".to_string()),
            updated_at: Some("2026-09-07T10:05:00Z".to_string()),
            completed_at: None,
            phase: Some("investigating".to_string()),
            elapsed: Some("5m".to_string()),
            elapsed_ms: Some(300_000),
            request: Some(RawJobRequest {
                task_text: Some("First line of task\nSecond line".to_string()),
                agent_name: Some("coder".to_string()),
                ..Default::default()
            }),
            error_message: None,
            agent_output: None,
            log_file: Some("/tmp/task-123.log".to_string()),
            pid: Some(4242),
            pid_start_time: Some(serde_json::json!("987")),
        };

        let item = JobItem::from_raw(raw);
        assert_eq!(item.id, "task-123");
        assert_eq!(item.status, "running");
        assert_eq!(item.status_category, StatusCategory::Active);
        assert_eq!(item.type_agent, "task/coder");
        assert_eq!(item.backend, "agy");
        assert_eq!(item.elapsed, "5m");
        assert_eq!(item.request_first_line, "First line of task");
        assert_eq!(item.request_full, "First line of task\nSecond line");
        assert_eq!(item.log_file, Some("/tmp/task-123.log".to_string()));
    }

    #[test]
    fn test_json_deserialization_resilience() {
        let json = r#"{
            "workspaceRoot": "/tmp/test",
            "running": [
                {
                    "id": "job-1",
                    "type": "task",
                    "status": "running",
                    "logFile": "/tmp/job-1.log"
                }
            ],
            "latestFinished": null,
            "recent": []
        }"#;

        let parsed: StatusOutput = serde_json::from_str(json).expect("should parse");
        assert_eq!(parsed.workspace_root, Some("/tmp/test".to_string()));
        assert_eq!(parsed.running.len(), 1);
        assert_eq!(parsed.running[0].id, "job-1");
        assert_eq!(
            parsed.running[0].log_file,
            Some("/tmp/job-1.log".to_string())
        );
        assert_eq!(parsed.recent.len(), 0);
    }

    #[test]
    fn test_format_duration() {
        assert_eq!(format_duration_ms(500), "<1s");
        assert_eq!(format_duration_ms(45_000), "45s");
        assert_eq!(format_duration_ms(125_000), "2m 5s");
    }

    #[test]
    fn test_render_empty_and_small_terminals() {
        use ratatui::backend::TestBackend;

        for &(w, h) in &[(5, 2), (10, 3), (15, 5), (80, 24), (200, 60)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            let mut app = App {
                companion_path: PathBuf::from("/tmp"),
                workspace_root: "/home/user/project".to_string(),
                ..Default::default()
            };
            terminal.draw(|f| render_ui(f, &mut app)).unwrap();
        }
    }

    #[test]
    fn test_extract_timestamp_uses_system_timezone() {
        let ts = "2026-12-29T11:47:45.914Z";
        let tm = local_time(parse_rfc3339_ms(ts).unwrap()).unwrap();
        let expected = format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec);
        assert_eq!(
            extract_timestamp(&format!("[{ts}] [starting] go")),
            (Some(expected), "[starting] go")
        );
        // The suite runs under whatever zone the host has, so pin the shift
        // for the zones whose offset is known.
        match tm.tm_gmtoff {
            0 => assert_eq!(local_clock(ts).as_deref(), Some("11:47:45")),
            19_800 => assert_eq!(local_clock(ts).as_deref(), Some("17:17:45")),
            _ => {}
        }
        // Not a UTC timestamp: shown as written.
        assert_eq!(
            extract_timestamp("[2026-12-29T11:47:45+02:00] go"),
            (Some("11:47:45".to_string()), "go")
        );
    }

    #[test]
    fn test_parse_five_trace_line_shapes() {
        // 1. tool: NAME (ARGS) with timestamp
        let l1 = "[2026-09-08T04:12:14.893Z] tool: run_command (gh issue view 11)";
        assert_eq!(
            parse_trace_line(l1),
            TraceLine::ToolCall {
                timestamp: local_clock("2026-09-08T04:12:14Z"),
                name: "run_command".to_string(),
                args: "gh issue view 11".to_string(),
            }
        );

        // 1b. tool: NAME (ARGS) without timestamp
        let l1_no_ts = "tool: run_command (gh issue view 11)";
        assert_eq!(
            parse_trace_line(l1_no_ts),
            TraceLine::ToolCall {
                timestamp: None,
                name: "run_command".to_string(),
                args: "gh issue view 11".to_string(),
            }
        );

        // 2. tool: NAME completed (DUR) with timestamp
        let l2 = "[2026-09-08T04:12:16.497Z] tool: run_command completed (1.66s)";
        assert_eq!(
            parse_trace_line(l2),
            TraceLine::ToolDone {
                timestamp: local_clock("2026-09-08T04:12:16Z"),
                name: "run_command".to_string(),
                duration: Some("1.66s".to_string()),
            }
        );

        // 2b. tool: NAME completed without duration and without timestamp
        let l2_no_ts = "tool: view_file completed";
        assert_eq!(
            parse_trace_line(l2_no_ts),
            TraceLine::ToolDone {
                timestamp: None,
                name: "view_file".to_string(),
                duration: None,
            }
        );

        // 3. agent thinking completed (DUR) with timestamp
        let l3 = "[2026-09-08T04:12:14.892Z] agent thinking completed (6.16s)";
        assert_eq!(
            parse_trace_line(l3),
            TraceLine::Thinking {
                timestamp: local_clock("2026-09-08T04:12:14Z"),
                duration: Some("6.16s".to_string()),
            }
        );

        // 3b. agent thinking completed without timestamp
        let l3_no_ts = "agent thinking completed (3.50s)";
        assert_eq!(
            parse_trace_line(l3_no_ts),
            TraceLine::Thinking {
                timestamp: None,
                duration: Some("3.50s".to_string()),
            }
        );

        // 4. [phase] message with timestamp
        let l4 = "[2026-09-08T04:11:37.311Z] [investigating] Running task...";
        assert_eq!(
            parse_trace_line(l4),
            TraceLine::Phase {
                timestamp: local_clock("2026-09-08T04:11:37Z"),
                phase: "investigating".to_string(),
                message: "Running task...".to_string(),
            }
        );

        // 4b. [phase] message without timestamp
        let l4_no_ts = "[starting] Job task-123 started";
        assert_eq!(
            parse_trace_line(l4_no_ts),
            TraceLine::Phase {
                timestamp: None,
                phase: "starting".to_string(),
                message: "Job task-123 started".to_string(),
            }
        );

        // 5. anything else with timestamp
        let l5 =
            "[2026-09-08T04:12:04.462Z] session started (33102552-f3a4-4dbf-bdfd-d82a91758b82)";
        assert_eq!(
            parse_trace_line(l5),
            TraceLine::Other {
                timestamp: local_clock("2026-09-08T04:12:04Z"),
                text: "session started (33102552-f3a4-4dbf-bdfd-d82a91758b82)".to_string(),
            }
        );

        // 5b. anything else without timestamp
        let l5_no_ts = "plain log line with no prefix";
        assert_eq!(
            parse_trace_line(l5_no_ts),
            TraceLine::Other {
                timestamp: None,
                text: "plain log line with no prefix".to_string(),
            }
        );
    }

    #[test]
    fn test_consecutive_duplicate_collapse() {
        let lines = [
            "[2026-09-08T04:11:34.980Z] [starting] Job task-mts5k9jg-69jhyt started",
            "[2026-09-08T04:11:34.980Z] [starting] Job task-mts5k9jg-69jhyt started",
            "[2026-09-08T04:11:35.055Z] [starting] Background worker connecting to OpenCode...",
            "[2026-09-08T04:11:35.055Z] [starting] Background worker connecting to OpenCode...",
            "[2026-09-08T04:12:14.893Z] tool: run_command (gh issue view 11)",
        ];

        let collapsed = collapse_trace_lines(&lines);
        assert_eq!(collapsed.len(), 3);
        assert_eq!(collapsed[0].count, 2);
        assert_eq!(collapsed[1].count, 2);
        assert_eq!(collapsed[2].count, 1);

        // Suffix (x2) rendered
        let rendered0 = render_trace_entry(&collapsed[0], 80);
        let text0: String = rendered0.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text0.contains("(x2)"));

        let rendered2 = render_trace_entry(&collapsed[2], 80);
        let text2: String = rendered2.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(!text2.contains("(x"));
    }

    #[test]
    fn test_tail_bound_keeps_last_n_lines() {
        let lines: Vec<String> = (1..=10).map(|i| format!("line {i}")).collect();
        let slice: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();

        let bounded = bound_lines(&slice, 4);
        assert_eq!(bounded.len(), 4);
        assert_eq!(bounded, vec!["line 7", "line 8", "line 9", "line 10"]);

        let bounded_all = bound_lines(&slice, 20);
        assert_eq!(bounded_all.len(), 10);
        assert_eq!(bounded_all[0], "line 1");
    }

    #[test]
    fn test_detail_scroll_clamping() {
        // Clamp at top: scroll 0 remains 0
        assert_eq!(clamp_scroll(0, 100, 20), 0);

        // Within range remains unchanged: 50 <= (100 - 20 = 80)
        assert_eq!(clamp_scroll(50, 100, 20), 50);

        // Clamp at bottom: scroll >= 80 clamps to 80
        assert_eq!(clamp_scroll(80, 100, 20), 80);
        assert_eq!(clamp_scroll(100, 100, 20), 80);
        assert_eq!(clamp_scroll(999, 100, 20), 80);

        // Total lines <= visible lines clamps to 0
        assert_eq!(clamp_scroll(10, 15, 20), 0);
        assert_eq!(clamp_scroll(0, 15, 20), 0);
    }

    #[test]
    fn test_render_ui_with_and_without_selection() {
        use ratatui::backend::TestBackend;

        let sample_job = JobItem {
            id: "task-test-1".to_string(),
            status: "running".to_string(),
            status_category: StatusCategory::Active,
            type_agent: "task/coder".to_string(),
            backend: "agy".to_string(),
            elapsed: "10s".to_string(),
            request_first_line: "do something".to_string(),
            request_full: "do something".to_string(),
            log_file: Some("/tmp/nonexistent-trace.log".to_string()),
            ..Default::default()
        };

        // 1. With job selected, large terminal (detail pane ON)
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App {
            companion_path: PathBuf::from("/tmp"),
            workspace_root: "/test".to_string(),
            jobs: vec![sample_job.clone()],
            running_count: 1,
            recent_count: 0,
            table_state: {
                let mut s = TableState::default();
                s.select(Some(0));
                s
            },
            focused_pane: FocusedPane::Detail,
            last_selected_job_id: Some("task-test-1".to_string()),
            all_jobs: vec![sample_job.clone()],
            ..Default::default()
        };
        terminal.draw(|f| render_ui(f, &mut app)).unwrap();

        // 2. With no job selected, large terminal
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app_no_jobs = App {
            companion_path: PathBuf::from("/tmp"),
            workspace_root: "/test".to_string(),
            ..Default::default()
        };
        terminal.draw(|f| render_ui(f, &mut app_no_jobs)).unwrap();

        // 3. Small terminal (height < 20, detail pane dropped) with job selected
        let backend = TestBackend::new(60, 15);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app_small = App {
            companion_path: PathBuf::from("/tmp"),
            workspace_root: "/test".to_string(),
            jobs: vec![sample_job.clone()],
            running_count: 1,
            recent_count: 0,
            table_state: {
                let mut s = TableState::default();
                s.select(Some(0));
                s
            },
            last_selected_job_id: Some("task-test-1".to_string()),
            all_jobs: vec![sample_job],
            ..Default::default()
        };
        terminal.draw(|f| render_ui(f, &mut app_small)).unwrap();
    }

    #[test]
    fn test_filter_matches_five_fields_case_insensitively() {
        let job = JobItem {
            id: "task-abc-123".to_string(),
            status: "running".to_string(),
            status_category: StatusCategory::Active,
            type_agent: "task/coder".to_string(),
            backend: "agy".to_string(),
            elapsed: "5m".to_string(),
            request_first_line: "Implement filter feature".to_string(),
            request_full: "Implement filter feature".to_string(),
            ..Default::default()
        };

        // 1. Job ID (case-insensitive substring)
        assert!(matches_filter(&job, "abc"));
        assert!(matches_filter(&job, "ABC"));
        assert!(matches_filter(&job, "123"));

        // 2. Status
        assert!(matches_filter(&job, "run"));
        assert!(matches_filter(&job, "RUNNING"));

        // 3. Type / Agent
        assert!(matches_filter(&job, "TASK"));
        assert!(matches_filter(&job, "coder"));
        assert!(matches_filter(&job, "CODER"));

        // 4. Backend
        assert!(matches_filter(&job, "agy"));
        assert!(matches_filter(&job, "AGY"));

        // 5. Request text
        assert!(matches_filter(&job, "implement"));
        assert!(matches_filter(&job, "FILTER"));
        assert!(matches_filter(&job, "feature"));

        // Non-match
        assert!(!matches_filter(&job, "nonexistent"));
    }

    fn job_from_json(json: serde_json::Value) -> JobItem {
        JobItem::from_raw_at(serde_json::from_value(json).unwrap(), 0)
    }

    #[test]
    fn test_model_comes_from_the_request() {
        let job = job_from_json(serde_json::json!({
            "id": "a", "backend": "agy",
            "request": {"model": "gemini-helium-high", "backend": "agy"}
        }));
        assert_eq!(job.model, "gemini-helium-high");
        assert!(matches_filter(&job, "HELIUM"));

        // The companion's own record of the attempt wins over the request.
        let job = job_from_json(serde_json::json!({
            "id": "d", "backend": "codex", "model": "gpt-6.2-sol",
            "request": {"model": "gemini-helium-high", "backend": "agy"}
        }));
        assert_eq!(job.model, "gpt-6.2-sol");

        // Explicit --backend dispatches record no model.
        let job = job_from_json(serde_json::json!({
            "id": "b", "backend": "agy", "request": {"backend": "agy"}
        }));
        assert_eq!(job.model, "default");

        // Review jobs record no request at all.
        let job = job_from_json(serde_json::json!({"id": "c", "backend": "agy"}));
        assert_eq!(job.model, "-");
    }

    #[test]
    fn test_model_after_fallback_comes_from_the_log() {
        let log = std::env::temp_dir().join(format!("oco-tui-model-{}.log", std::process::id()));
        std::fs::write(
            &log,
            "[t] Primary unreachable (quota reached.\nAGY_ERROR: {}]). Falling back to coder on codex (gpt-6.2-sol).\n\
             [t] Primary unreachable (x). Falling back to reviewer on codex (other).\n",
        )
        .unwrap();
        let raw = |path: &str| {
            serde_json::json!({
                "id": "a", "backend": "codex", "logFile": path,
                "request": {"model": "gemini-helium-high", "backend": "agy"}
            })
        };
        let found = job_from_json(raw(log.to_str().unwrap())).model;
        std::fs::remove_file(&log).unwrap();
        assert_eq!(found, "gpt-6.2-sol");
        // Without the log, never show the stale primary model.
        assert_eq!(job_from_json(raw("/nonexistent.log")).model, "unknown");
    }

    #[test]
    fn test_render_model_column_when_wide_and_always_in_detail_title() {
        use ratatui::backend::TestBackend;
        let mut app = App::default();
        app.loading = false;
        app.jobs = vec![JobItem {
            id: "task-1".to_string(),
            backend: "agy".to_string(),
            model: "gemini-4-hydrogen-high".to_string(),
            ..Default::default()
        }];
        app.table_state.select(Some(0));
        for (width, column) in [(140, true), (90, false)] {
            let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
            terminal.draw(|f| render_ui(f, &mut app)).unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect();
            assert!(text.contains("model: gemini-4-hydrogen-high"));
            assert_eq!(text.contains("MODEL"), column);
            // The column shortens the name; the title keeps it whole.
            let count = text.matches("4-hydrogen-high").count();
            assert_eq!(count, if column { 2 } else { 1 });
        }
    }

    #[test]
    fn test_summarize_failure() {
        for (error, expected) in [
            (
                "agy run killed after 10m with no stream activity (AGY_IDLE_TIMEOUT_MS=600000) \
                 [conversation c3f5] [stderr: quota\nerror: interrupted]",
                "idle timeout (10m)",
            ),
            (
                "agy run ERROR: Individual quota reached. Please upgrade your subscription to \
                 increase your limits. Resets in 2h31m0s. [conversation 0b38]",
                "quota (resets 2h31m)",
            ),
            (
                "The 'gpt-6.2-sol' model is not supported when using Codex with a ChatGPT account.",
                "bad model (gpt-6.2-sol)",
            ),
            (
                "Both models failed. Primary (coder): agy run ERROR: Individual quota reached. \
                 Resets in 2h31m0s. [conversation 0b38]. Fallback (gpt-6.2-sol): The \
                 'gpt-6.2-sol' model is not supported when using Codex. [stderr: Reading]",
                "quota (resets 2h31m); fallback: bad model (gpt-6.2-sol)",
            ),
            (
                "agy run skipped: whole-job deadline exceeded (2h)",
                "job deadline (2h)",
            ),
            (
                "codex run hit the wall-clock cap of 2h (CODEX_EXEC_TIMEOUT_MS=7200000)",
                "time cap (2h)",
            ),
            ("something else\nmore", "something else"),
        ] {
            assert_eq!(summarize_failure(error).as_deref(), Some(expected));
        }
        assert_eq!(summarize_failure("  "), None);
    }

    #[test]
    fn test_count_tools() {
        let log = "[2026-12-28T11:38:17.045Z] tool: read_file (/a)\n\
                   [2026-12-28T11:38:17.045Z] tool: read_file completed\n\
                   [2026-12-28T11:38:17.045Z] tool: update_steps\n\
                   [2026-12-28T11:38:17.045Z] tool: update_steps completed (1s)\n\
                   [2026-12-28T11:38:17.045Z] tool: read_file (/b)\n\
                   [2026-12-28T11:38:17.045Z] tool: read_file failed: nope\n\
                   tool: quoted (inside a message)\n\
                   [2026-12-28T11:38:17.045Z] [completed] Job done\n";
        assert_eq!(count_tools(log), (3, 1));
    }

    #[test]
    fn test_started_label_uses_clock_today_and_date_otherwise() {
        let now = local_time(1_798_520_000_000).unwrap();
        let mut then = now;
        (then.tm_hour, then.tm_min) = (9, 5);
        assert_eq!(started_label(&then, &now), "09:05");
        (then.tm_yday, then.tm_mon, then.tm_mday) = (now.tm_yday - 1, 11, 3);
        assert_eq!(started_label(&then, &now), "Dec 3");
        // Same day of a different year is not today.
        then = now;
        then.tm_year -= 1;
        assert!(!started_label(&then, &now).contains(':'));
    }

    #[test]
    fn test_idle_only_for_active_jobs() {
        let log = std::env::temp_dir().join(format!("oco-tui-idle-{}.log", std::process::id()));
        std::fs::write(&log, "").unwrap();
        let job = |status: &str| {
            let raw = serde_json::json!({"id": "a", "status": status, "logFile": log});
            JobItem::from_raw_at(serde_json::from_value(raw).unwrap(), now_ms() + 90_000)
        };
        let (running, completed) = (job("running"), job("completed"));
        std::fs::remove_file(&log).unwrap();
        assert!(running.idle.starts_with("1m 3"), "{}", running.idle);
        assert_eq!(completed.idle, "-");
    }

    #[test]
    fn test_total_idle_counts_only_long_silences() {
        let log = "[2026-12-30T10:00:00.000Z] [starting] Job started\n\
                   [2026-12-30T10:00:20.000Z] tool: read_file (/a)\n\
                   [2026-12-30T10:01:20.000Z] tool: read_file completed\n\
                   continuation without a timestamp\n\
                   [2026-12-30T10:01:50.000Z] agent: done\n";
        // 20s and 30s gaps are pacing; the 60s gap is idle.
        assert_eq!(total_idle_ms(log, None), Some(60_000));
        let last = parse_rfc3339_ms("2026-12-30T10:01:50.000Z").unwrap();
        assert_eq!(total_idle_ms(log, Some(last + 45_000)), Some(105_000));
        assert_eq!(total_idle_ms(log, Some(last + 10_000)), Some(60_000));
        assert_eq!(total_idle_ms("no stamps here\n", None), None);
    }

    #[test]
    fn test_short_id_and_compact_dir() {
        assert_eq!(short_id("task-my88ihs3-r2skqi"), "my88ihs3");
        assert_eq!(short_id("adversarial-review-my88ihs3-r2skqi"), "my88ihs3");
        assert_eq!(short_id("task-123"), "task-123");

        let home = Some("/home/u");
        assert_eq!(compact_dir("/home/u/a/b/repo", home), "~/…/repo");
        assert_eq!(compact_dir("/home/u/repo", home), "~/repo");
        assert_eq!(compact_dir("/home/u", home), "~");
        assert_eq!(compact_dir("/tmp/x/y/src", home), "/…/src");
        let long = compact_dir("/home/u/a/a-very-long-repository-name", home);
        assert_eq!(long.width(), DIRECTORY_COL_WIDTH);
        assert!(long.ends_with("repository-name"));
    }

    #[test]
    fn test_visible_columns_drop_by_priority() {
        assert_eq!(visible_columns(200, true).len(), 12);
        assert!(!visible_columns(200, false).contains(&Column::Directory));
        let narrow = visible_columns(110, false);
        assert!(narrow.contains(&Column::Model) && !narrow.contains(&Column::Started));
        assert!(!narrow.contains(&Column::TotalIdle));
        assert_eq!(
            visible_columns(20, true),
            [Column::Status, Column::Id, Column::Request]
        );
    }

    #[test]
    fn test_filter_empty_query_means_no_filter() {
        let job = JobItem {
            id: "task-test".to_string(),
            status: "completed".to_string(),
            status_category: StatusCategory::Completed,
            type_agent: "review".to_string(),
            backend: "opencode".to_string(),
            elapsed: "12s".to_string(),
            request_first_line: "do a review".to_string(),
            request_full: "do a review".to_string(),
            ..Default::default()
        };

        assert!(matches_filter(&job, ""));

        let mut app = App {
            jobs: vec![job.clone()],
            all_jobs: vec![job],
            filter_query: String::new(),
            ..Default::default()
        };
        app.apply_filter();
        assert_eq!(app.jobs.len(), 1);
    }

    #[test]
    fn test_filter_selection_survival() {
        let job1 = JobItem {
            id: "task-apple".to_string(),
            status: "running".to_string(),
            status_category: StatusCategory::Active,
            type_agent: "task/coder".to_string(),
            backend: "agy".to_string(),
            elapsed: "1s".to_string(),
            request_first_line: "apple task".to_string(),
            request_full: "apple task".to_string(),
            ..Default::default()
        };
        let job2 = JobItem {
            id: "task-banana".to_string(),
            status: "running".to_string(),
            status_category: StatusCategory::Active,
            type_agent: "task/coder".to_string(),
            backend: "agy".to_string(),
            elapsed: "2s".to_string(),
            request_first_line: "banana task".to_string(),
            request_full: "banana task".to_string(),
            ..Default::default()
        };

        let mut app = App {
            jobs: vec![job1.clone(), job2.clone()],
            all_jobs: vec![job1, job2],
            ..Default::default()
        };
        app.table_state.select(Some(1)); // select task-banana

        // 1. Selected job still matches: keep selected
        app.filter_query = "banana".to_string();
        app.apply_filter();
        assert_eq!(app.jobs.len(), 1);
        assert_eq!(app.selected_job().unwrap().id, "task-banana");

        // 2. Selected job stops matching: select first match
        app.filter_query = "apple".to_string();
        app.apply_filter();
        assert_eq!(app.jobs.len(), 1);
        assert_eq!(app.table_state.selected(), Some(0));
        assert_eq!(app.selected_job().unwrap().id, "task-apple");

        // 3. Nothing matches: select nothing
        app.filter_query = "orange".to_string();
        app.apply_filter();
        assert_eq!(app.jobs.len(), 0);
        assert_eq!(app.table_state.selected(), None);
        assert!(app.selected_job().is_none());
    }

    #[test]
    fn test_cancel_refused_on_terminal_status() {
        for terminal_status in &["completed", "failed", "cancelled", "canceled"] {
            let job = JobItem {
                id: "task-done".to_string(),
                status: terminal_status.to_string(),
                status_category: StatusCategory::from_status(terminal_status),
                type_agent: "task/coder".to_string(),
                backend: "agy".to_string(),
                elapsed: "10s".to_string(),
                request_first_line: "terminal job".to_string(),
                request_full: "terminal job".to_string(),
                ..Default::default()
            };

            let mut app = App {
                jobs: vec![job],
                input_mode: InputMode::Normal,
                ..Default::default()
            };
            app.table_state.select(Some(0));

            app.request_cancel_selected();
            assert_eq!(app.input_mode, InputMode::Normal);
            assert!(app.action_error.is_some());
            let err = app.action_error_text().unwrap();
            assert!(err.contains("not active"));
        }
    }

    fn running_job(id: &str) -> JobItem {
        JobItem {
            id: id.to_string(),
            status: "running".to_string(),
            status_category: StatusCategory::from_status("running"),
            type_agent: "task/coder".to_string(),
            backend: "agy".to_string(),
            elapsed: "1m".to_string(),
            request_first_line: "work".to_string(),
            request_full: "work".to_string(),
            ..Default::default()
        }
    }

    fn app_in_all_workspaces(job: JobItem, info: Option<WorkspaceInfo>) -> App {
        let mut workspaces = HashMap::new();
        if let Some(info) = info {
            workspaces.insert(job.id.clone(), info);
        }
        let mut app = App {
            jobs: vec![job],
            all_workspaces: true,
            workspace_root: "/home/me/here".to_string(),
            job_workspaces: workspaces,
            input_mode: InputMode::Normal,
            ..Default::default()
        };
        app.table_state.select(Some(0));
        app
    }

    #[test]
    fn test_cancel_targets_a_job_in_another_workspace() {
        let job = running_job("job-far");
        let mut app = app_in_all_workspaces(
            job,
            Some(WorkspaceInfo {
                label: "other/repo".to_string(),
                path: Some("/home/me/other".to_string()),
            }),
        );

        app.request_cancel_selected();

        assert_eq!(app.action_error_text(), None, "a foreign job must not be refused");
        assert_eq!(
            app.input_mode,
            InputMode::ConfirmCancel {
                job_id: "job-far".to_string(),
                workspace: Some("/home/me/other".to_string()),
            }
        );
    }

    #[test]
    fn test_cancel_in_own_workspace_passes_known_workspace() {
        let job = running_job("job-here");
        let mut app = app_in_all_workspaces(
            job,
            Some(WorkspaceInfo {
                label: "here".to_string(),
                path: Some("/home/me/here".to_string()),
            }),
        );

        app.request_cancel_selected();

        assert_eq!(
            app.input_mode,
            InputMode::ConfirmCancel {
                job_id: "job-here".to_string(),
                workspace: Some("/home/me/here".to_string()),
            }
        );
    }

    #[test]
    fn test_cancel_refused_when_the_workspace_path_is_unknown() {
        let job = running_job("job-nowhere");
        let mut app = app_in_all_workspaces(
            job,
            Some(WorkspaceInfo {
                label: "tmp/opencode-test-abc".to_string(),
                path: None,
            }),
        );

        app.request_cancel_selected();

        assert_eq!(app.input_mode, InputMode::Normal);
        let err = app.action_error_text().expect("an unlocatable job must be refused");
        assert!(err.contains("workspace"), "error should name the problem: {err}");
    }

    #[test]
    fn test_cancel_command_args_name_the_workspace() {
        let args = cancel_command_args("job-far", Some("/home/me/other"));
        assert_eq!(
            args,
            vec!["cancel", "--workspace", "/home/me/other", "job-far"]
        );
    }

    #[test]
    fn test_cancel_command_args_omit_the_flag_for_the_current_workspace() {
        assert_eq!(cancel_command_args("job-here", None), vec!["cancel", "job-here"]);
    }

    #[test]
    fn test_workspace_label_with_and_without_path() {
        // State file with workspace path
        let label_with_path =
            format_workspace_label(Some("/home/bhaswata/dotfiles/nixcfg"), "953eef822d9ac6d2");
        assert_eq!(label_with_path, "dotfiles/nixcfg");

        // Single segment path
        let label_single_segment = format_workspace_label(Some("/nixcfg"), "953eef822d9ac6d2");
        assert_eq!(label_single_segment, "nixcfg");

        // State file without workspace path
        let label_without_path = format_workspace_label(None, "ea77e5fb0e6c5447");
        assert_eq!(label_without_path, "ea77e5fb0e6c5447");

        // State file with empty workspace path
        let label_empty_path = format_workspace_label(Some(""), "ea77e5fb0e6c5447");
        assert_eq!(label_empty_path, "ea77e5fb0e6c5447");
    }

    #[test]
    fn test_malformed_state_file_skipped() {
        let temp_dir = std::env::temp_dir().join(format!("oco-tui-test-{}", std::process::id()));
        let dir1 = temp_dir.join("workspace1");
        let dir2 = temp_dir.join("workspace2");
        std::fs::create_dir_all(&dir1).unwrap();
        std::fs::create_dir_all(&dir2).unwrap();

        // Malformed state file in dir1
        std::fs::write(dir1.join("state.json"), b"{ invalid json content !!!").unwrap();

        // Valid state file in dir2
        let valid_json = r#"{
            "workspacePath": "/home/user/project",
            "jobs": [
                {
                    "id": "task-valid-1",
                    "type": "task",
                    "status": "running"
                }
            ]
        }"#;
        std::fs::write(dir2.join("state.json"), valid_json).unwrap();

        let (jobs, workspaces) = load_all_workspace_jobs_from_dir(&temp_dir).unwrap();
        // Malformed file was skipped, valid file was loaded
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, "task-valid-1");
        assert_eq!(
            workspaces.get("task-valid-1").unwrap().label,
            "user/project"
        );

        // Clean up
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_render_ui_filter_confirm_all_workspaces_small_terminal() {
        use ratatui::backend::TestBackend;

        for &(w, h) in &[(10, 3), (15, 5), (30, 10), (80, 24)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();

            // 1. Filter-input mode
            let mut app = App {
                input_mode: InputMode::Filter,
                filter_query: "test".to_string(),
                ..Default::default()
            };
            terminal.draw(|f| render_ui(f, &mut app)).unwrap();

            // 2. Confirmation prompt (Cancel)
            let mut app = App {
                input_mode: InputMode::ConfirmCancel {
                    job_id: "task-123".to_string(),
                    workspace: None,
                },
                ..Default::default()
            };
            terminal.draw(|f| render_ui(f, &mut app)).unwrap();

            // 3. Confirmation prompt (Clear)
            let mut app = App {
                input_mode: InputMode::ConfirmClear {
                    count: 4,
                    targets: vec!["/repo".to_string()],
                    dry_run_errors: Vec::new(),
                },
                ..Default::default()
            };
            terminal.draw(|f| render_ui(f, &mut app)).unwrap();

            // 4. All-workspace mode
            let mut app = App {
                all_workspaces: true,
                ..Default::default()
            };
            terminal.draw(|f| render_ui(f, &mut app)).unwrap();
        }
    }

    #[test]
    fn test_state_candidates_end_at_tmp_and_detect_real_roots() {
        let candidates = companion_state_candidates();
        assert_eq!(candidates.last().unwrap(), &PathBuf::from(COMPANION_DIR));

        let tmp = std::env::temp_dir().join(format!(
            "oco-tui-roots-{}-{}",
            std::process::id(),
            candidates.len()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("emptyws")).unwrap();
        assert!(!has_workspace_state(&tmp));

        std::fs::write(tmp.join("emptyws").join("state.json"), b"{}").unwrap();
        assert!(has_workspace_state(&tmp));

        assert!(!has_workspace_state(&tmp.join("does-not-exist")));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_wrap_styled_line_reflows_and_keeps_styles() {
        let line = Line::from(vec![
            Span::styled("17:35:45 ", Style::default().add_modifier(Modifier::DIM)),
            Span::styled("[failed] ", Style::default().fg(ERROR)),
            Span::raw("Both models failed. Primary prompt timeout, fallback quota reached."),
        ]);

        let rows = wrap_styled_line(&line, 30, 2);
        assert!(rows.len() > 1);
        for row in &rows {
            let width: usize = row.spans.iter().map(|sp| sp.content.chars().count()).sum();
            assert!(width <= 30, "row too wide: {width}");
        }

        let joined: String = rows
            .iter()
            .flat_map(|r| r.spans.iter())
            .map(|sp| sp.content.to_string())
            .collect();
        assert_eq!(joined.replace(' ', ""), {
            let orig: String = line.spans.iter().map(|sp| sp.content.to_string()).collect();
            orig.replace(' ', "")
        });

        // The timestamp stays dim and the status stays red after reflowing.
        assert_eq!(rows[0].spans[0].style.fg, None);
        assert_eq!(rows[0].spans[1].style.fg, Some(ERROR));

        // Continuation rows carry the hanging indent.
        assert!(rows[1].spans[0].content.starts_with("  "));
    }

    #[test]
    fn test_wrap_styled_line_hard_breaks_long_token() {
        let line = Line::from(Span::raw("/tmp/a-very-long-path-without-any-spaces-at-all"));
        let rows = wrap_styled_line(&line, 10, 0);
        assert_eq!(rows.len(), 5);
        for row in &rows {
            let width: usize = row.spans.iter().map(|sp| sp.content.chars().count()).sum();
            assert!(width <= 10);
        }
    }

    #[test]
    fn test_wrap_styled_line_zero_width_is_identity() {
        let line = Line::from(Span::raw("unchanged"));
        assert_eq!(wrap_styled_line(&line, 0, 2).len(), 1);
    }

    #[test]
    fn test_load_detail_lines_header_and_fallback() {
        let job_with_req = JobItem {
            id: "task-detail-header-123456789".to_string(),
            status: "running".to_string(),
            status_category: StatusCategory::Active,
            type_agent: "task/coder".to_string(),
            backend: "agy".to_string(),
            elapsed: "10s".to_string(),
            request_first_line: "line 1".to_string(),
            request_full: "line 1\nline 2\nline 3".to_string(),
            ..Default::default()
        };

        let lines = load_detail_lines(&job_with_req, 80, true);
        // Expect:
        // [0] --- Job ------------------- (detail_header_sep)
        // [1] ID: task-detail-header-123456789
        // [2] Request:
        // [3] line 1
        // [4] line 2
        // [5] line 3
        // [6] No trace log available for this job. (body_start fallback)
        assert!(lines.len() >= 6);
        let s0: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(s0.starts_with("--- Job "));

        let s1: String = lines[1].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(s1, "ID: task-detail-header-123456789");

        let s2: String = lines[2].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(s2, "Request:");

        let s3: String = lines[3].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(s3, "line 1");

        let s4: String = lines[4].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(s4, "line 2");

        let s5: String = lines[5].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(s5, "line 3");

        let last: String = lines
            .last()
            .unwrap()
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(last, "No trace log available for this job.");

        // Also test empty request fallback text
        let job_empty_req = JobItem {
            request_full: String::new(),
            ..job_with_req
        };
        let lines_empty = load_detail_lines(&job_empty_req, 80, true);
        let s3_empty: String = lines_empty[3]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(s3_empty, "(no request text)");
    }

    #[test]
    fn test_all_workspaces_collect_workspace_targets_dedup_and_missing_path() {
        let mut job_workspaces = HashMap::new();
        job_workspaces.insert(
            "job1".to_string(),
            WorkspaceInfo {
                label: "repo1".to_string(),
                path: Some("/home/user/repo1".to_string()),
            },
        );
        job_workspaces.insert(
            "job2".to_string(),
            WorkspaceInfo {
                label: "repo1".to_string(),
                path: Some("/home/user/repo1".to_string()),
            },
        );
        job_workspaces.insert(
            "job3".to_string(),
            WorkspaceInfo {
                label: "repo2".to_string(),
                path: Some("/home/user/repo2".to_string()),
            },
        );
        job_workspaces.insert(
            "job-no-path-1".to_string(),
            WorkspaceInfo {
                label: "orphan-a".to_string(),
                path: None,
            },
        );
        job_workspaces.insert(
            "job-no-path-2".to_string(),
            WorkspaceInfo {
                label: "orphan-a".to_string(),
                path: None,
            },
        );
        job_workspaces.insert(
            "job-no-path-3".to_string(),
            WorkspaceInfo {
                label: "orphan-b".to_string(),
                path: None,
            },
        );

        let app = App {
            all_workspaces: true,
            job_workspaces,
            ..Default::default()
        };

        let (targets, skipped) = app.collect_workspace_targets();
        assert_eq!(targets, vec!["/home/user/repo1", "/home/user/repo2"]);
        assert_eq!(skipped, vec!["orphan-a", "orphan-b"]);
    }

    #[test]
    fn test_all_workspaces_request_clear_sums_counts_and_skips_missing_path() {
        let temp_dir =
            std::env::temp_dir().join(format!("oco-tui-clear-sum-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let script_path = temp_dir.join("mock_companion.js");

        let script = r#"
const args = process.argv.slice(2);
const wsIdx = args.indexOf("--workspace");
const ws = wsIdx >= 0 ? args[wsIdx + 1] : "";
if (args.includes("--json")) {
    if (ws === "/repo1") {
        console.log(JSON.stringify({ cleared: ["job1", "job2"] }));
    } else if (ws === "/repo2") {
        console.log(JSON.stringify({ cleared: ["job3"] }));
    } else {
        console.log(JSON.stringify({ cleared: [] }));
    }
}
"#;
        std::fs::write(&script_path, script).unwrap();

        let mut job_workspaces = HashMap::new();
        job_workspaces.insert(
            "job1".to_string(),
            WorkspaceInfo {
                label: "repo1".to_string(),
                path: Some("/repo1".to_string()),
            },
        );
        job_workspaces.insert(
            "job2".to_string(),
            WorkspaceInfo {
                label: "repo1".to_string(),
                path: Some("/repo1".to_string()),
            },
        );
        job_workspaces.insert(
            "job3".to_string(),
            WorkspaceInfo {
                label: "repo2".to_string(),
                path: Some("/repo2".to_string()),
            },
        );
        job_workspaces.insert(
            "job-orphan".to_string(),
            WorkspaceInfo {
                label: "hash-no-path".to_string(),
                path: None,
            },
        );

        let mut app = App {
            all_workspaces: true,
            companion_path: script_path,
            job_workspaces,
            ..Default::default()
        };

        app.request_clear();

        // Count must be sum of cleared jobs from repo1 (2) + repo2 (1) = 3
        assert_eq!(
            app.input_mode,
            InputMode::ConfirmClear {
                count: 3,
                targets: vec!["/repo1".to_string(), "/repo2".to_string()],
                dry_run_errors: vec![
                    "skipped workspace(s) without path (cannot be targeted): hash-no-path"
                        .to_string()
                ],
            }
        );

        // Missing path must be reported in error line
        assert!(app.action_error.is_some());
        let err = app.action_error_text().unwrap();
        assert!(err.contains("hash-no-path"));
        assert!(err.contains("cannot be targeted"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_single_workspace_clear_reaches_descendant_workspaces() {
        // The single-workspace view merges in jobs from worktrees nested under
        // the root. Clearing must reach those workspaces too, not only the one
        // the companion resolves from the TUI's working directory.
        let temp_dir =
            std::env::temp_dir().join(format!("oco-tui-clear-desc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let script_path = temp_dir.join("mock_companion.js");
        let log_path = temp_dir.join("calls.log");

        let script = format!(
            r#"
const fs = require("fs");
const args = process.argv.slice(2);
fs.appendFileSync({log:?}, args.join(" ") + "\n");
const wsIdx = args.indexOf("--workspace");
const ws = wsIdx >= 0 ? args[wsIdx + 1] : "";
console.log(JSON.stringify({{ cleared: ws === "/root/wt" ? ["job-a", "job-b"] : [] }}));
"#,
            log = log_path.to_string_lossy()
        );
        std::fs::write(&script_path, script).unwrap();

        let mut job_workspaces = HashMap::new();
        for id in ["job-a", "job-b", "job-run"] {
            job_workspaces.insert(
                id.to_string(),
                WorkspaceInfo {
                    label: "wt".to_string(),
                    path: Some("/root/wt".to_string()),
                },
            );
        }

        let mut app = App {
            all_workspaces: false,
            workspace_root: "/root".to_string(),
            companion_path: script_path,
            job_workspaces,
            ..Default::default()
        };

        app.request_clear();
        assert_eq!(
            app.input_mode,
            InputMode::ConfirmClear {
                count: 2,
                targets: vec!["/root/wt".to_string()],
                dry_run_errors: Vec::new(),
            }
        );

        let targets = match &app.input_mode {
            InputMode::ConfirmClear { targets, .. } => targets.clone(),
            _ => panic!("expected ConfirmClear"),
        };
        app.execute_clear(&targets, &[]);
        let calls = std::fs::read_to_string(&log_path).unwrap();
        assert!(calls.contains("clear --workspace /root/wt --json"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_all_workspaces_execute_clear_tolerates_per_workspace_failure() {
        let temp_dir =
            std::env::temp_dir().join(format!("oco-tui-clear-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let script_path = temp_dir.join("mock_companion.js");

        let script = r#"
const args = process.argv.slice(2);
const wsIdx = args.indexOf("--workspace");
const ws = wsIdx >= 0 ? args[wsIdx + 1] : "";
if (ws === "/fail") {
    process.stderr.write("simulated clear failure\n");
    process.exit(1);
}
console.log(JSON.stringify({ cleared: [] }));
"#;
        std::fs::write(&script_path, script).unwrap();

        let mut job_workspaces = HashMap::new();
        job_workspaces.insert(
            "job-fail".to_string(),
            WorkspaceInfo {
                label: "fail-ws".to_string(),
                path: Some("/fail".to_string()),
            },
        );
        job_workspaces.insert(
            "job-ok".to_string(),
            WorkspaceInfo {
                label: "ok-ws".to_string(),
                path: Some("/ok".to_string()),
            },
        );
        job_workspaces.insert(
            "job-orphan".to_string(),
            WorkspaceInfo {
                label: "orphan-ws".to_string(),
                path: None,
            },
        );

        let mut app = App {
            all_workspaces: true,
            companion_path: script_path,
            job_workspaces,
            ..Default::default()
        };

        app.execute_clear(&["/fail".to_string(), "/ok".to_string()], &[]);

        // Failure on /fail should not abort execution on /ok
        assert!(app.action_error.is_some());
        let err = app.action_error_text().unwrap();
        assert!(err.contains("clear failed for /fail"));
        assert!(err.contains("simulated clear failure"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_all_workspaces_request_clear_all_fail_does_not_open_dialog() {
        let temp_dir =
            std::env::temp_dir().join(format!("oco-tui-clear-all-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let script_path = temp_dir.join("mock_companion.js");

        let script = r#"
const args = process.argv.slice(2);
process.stderr.write("simulated dry-run failure\n");
process.exit(1);
"#;
        std::fs::write(&script_path, script).unwrap();

        let mut job_workspaces = HashMap::new();
        job_workspaces.insert(
            "job1".to_string(),
            WorkspaceInfo {
                label: "repo1".to_string(),
                path: Some("/repo1".to_string()),
            },
        );
        job_workspaces.insert(
            "job2".to_string(),
            WorkspaceInfo {
                label: "repo2".to_string(),
                path: Some("/repo2".to_string()),
            },
        );

        let mut app = App {
            all_workspaces: true,
            companion_path: script_path,
            job_workspaces,
            input_mode: InputMode::Normal,
            ..Default::default()
        };

        app.request_clear();

        // Must NOT open confirm dialog
        assert_eq!(app.input_mode, InputMode::Normal);

        // Error must be recorded
        assert!(app.action_error.is_some());
        let err = app.action_error_text().unwrap();
        assert!(err.contains("clear dry-run failed for /repo1"));
        assert!(err.contains("clear dry-run failed for /repo2"));
        assert!(err.contains("simulated dry-run failure"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_all_workspaces_request_clear_clean_zero_jobs_opens_dialog() {
        let temp_dir =
            std::env::temp_dir().join(format!("oco-tui-clear-clean-zero-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let script_path = temp_dir.join("mock_companion.js");

        let script = r#"
console.log(JSON.stringify({ cleared: [] }));
"#;
        std::fs::write(&script_path, script).unwrap();

        let mut job_workspaces = HashMap::new();
        job_workspaces.insert(
            "job1".to_string(),
            WorkspaceInfo {
                label: "repo1".to_string(),
                path: Some("/repo1".to_string()),
            },
        );

        let mut app = App {
            all_workspaces: true,
            companion_path: script_path,
            job_workspaces,
            input_mode: InputMode::Normal,
            ..Default::default()
        };

        app.request_clear();

        assert_eq!(
            app.input_mode,
            InputMode::ConfirmClear {
                count: 0,
                targets: Vec::new(),
                dry_run_errors: Vec::new(),
            }
        );
        assert_eq!(app.action_error_text(), None);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_parse_rfc3339_ms_accepts_companion_shapes_and_rejects_junk() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:01Z"), Some(1000));
        // Value cross-checked against Date.parse for the same string.
        assert_eq!(
            parse_rfc3339_ms("2026-09-10T11:35:56.157Z"),
            Some(1_789_040_156_157)
        );
        // A leap day must land one day after Feb 28 in the same year.
        let feb28 = parse_rfc3339_ms("2024-02-28T00:00:00Z").unwrap();
        let feb29 = parse_rfc3339_ms("2024-02-29T00:00:00Z").unwrap();
        assert_eq!(feb29 - feb28, 86_400_000);
        // 2100 is divisible by 4 but not a leap year, so Mar 1 follows Feb 28
        // directly. This is the case a naive `year % 4` check gets wrong.
        let y2100_feb28 = parse_rfc3339_ms("2100-02-28T00:00:00Z").unwrap();
        let y2100_mar01 = parse_rfc3339_ms("2100-03-01T00:00:00Z").unwrap();
        assert_eq!(y2100_mar01 - y2100_feb28, 86_400_000);
        // Pre-epoch stamps have no u64 representation. The companion never
        // writes one, so rejecting is better than wrapping into a huge value.
        assert_eq!(parse_rfc3339_ms("1969-12-31T23:59:59Z"), None);
        // Short fractions are padded, long ones truncated to milliseconds.
        assert_eq!(
            parse_rfc3339_ms("2026-01-01T00:00:00.5Z"),
            Some(parse_rfc3339_ms("2026-01-01T00:00:00Z").unwrap() + 500)
        );
        assert_eq!(
            parse_rfc3339_ms("2026-01-01T00:00:00.123456Z"),
            Some(parse_rfc3339_ms("2026-01-01T00:00:00Z").unwrap() + 123)
        );

        assert_eq!(parse_rfc3339_ms(""), None);
        assert_eq!(parse_rfc3339_ms("not-a-date"), None);
        // No offsets: the companion only ever writes UTC, so a zoned stamp is
        // unexpected input rather than something to silently misread.
        assert_eq!(parse_rfc3339_ms("2026-09-10T11:35:56.157+05:30"), None);
        assert_eq!(parse_rfc3339_ms("2026-13-10T11:35:56Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-09-10T25:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("2026-09-10 11:35:56Z"), None);
    }

    #[test]
    fn test_derive_elapsed_prefers_explicit_then_spans_timestamps() {
        // Explicit fields win over the timestamps.
        assert_eq!(
            derive_elapsed(
                Some("5m"),
                Some(1),
                Some("2026-09-10T11:00:00Z"),
                None,
                true,
                0
            ),
            "5m"
        );
        assert_eq!(
            derive_elapsed(Some(""), Some(90_000), None, None, false, 0),
            "1m 30s"
        );

        // A finished job spans createdAt to completedAt, ignoring now.
        assert_eq!(
            derive_elapsed(
                None,
                None,
                Some("2026-09-10T11:35:56.157Z"),
                Some("2026-09-10T11:45:40.720Z"),
                false,
                9_999_999_999_999,
            ),
            "9m 44s"
        );

        // A running job spans createdAt to now. This is the case that used to
        // render "-" for every row, because the companion writes neither
        // `elapsed` nor `elapsedMs` onto job records.
        let start = parse_rfc3339_ms("2026-09-10T11:35:56.157Z").unwrap();
        assert_eq!(
            derive_elapsed(
                None,
                None,
                Some("2026-09-10T11:35:56.157Z"),
                None,
                true,
                start + 45_000,
            ),
            "45s"
        );

        // A terminal job with no completedAt has no span to report.
        assert_eq!(
            derive_elapsed(None, None, Some("2026-09-10T11:35:56.157Z"), None, false, 0),
            "-"
        );
        assert_eq!(derive_elapsed(None, None, None, None, true, 5_000), "-");
        assert_eq!(
            derive_elapsed(None, None, Some("junk"), None, true, 5_000),
            "-"
        );

        // An end before the start means a clock problem, not a zero-length job.
        assert_eq!(
            derive_elapsed(
                None,
                None,
                Some("2026-09-10T11:45:00Z"),
                Some("2026-09-10T11:35:00Z"),
                false,
                0,
            ),
            "-"
        );
    }

    #[test]
    fn test_from_raw_derives_elapsed_from_timestamps() {
        let raw = RawJob {
            id: "task-derived".to_string(),
            job_type: Some("task".to_string()),
            status: Some("completed".to_string()),
            backend: Some("agy".to_string()),
            model: None,
            agent: Some("coder".to_string()),
            created_at: Some("2026-09-10T11:35:56.157Z".to_string()),
            updated_at: Some("2026-09-10T11:45:40.721Z".to_string()),
            completed_at: Some("2026-09-10T11:45:40.720Z".to_string()),
            phase: None,
            elapsed: None,
            elapsed_ms: None,
            request: None,
            error_message: None,
            agent_output: None,
            log_file: None,
            pid: None,
            pid_start_time: None,
        };

        let item = JobItem::from_raw_at(raw, 0);
        assert_eq!(item.elapsed, "9m 44s");
    }

    #[test]
    fn test_abbreviate_path_uses_tilde_and_truncates_from_the_left() {
        let home = Some("/home/bhaswata");

        assert_eq!(
            abbreviate_path("/home/bhaswata/dotfiles/nixcfg", home, 34),
            "~/dotfiles/nixcfg"
        );
        assert_eq!(abbreviate_path("/home/bhaswata", home, 34), "~");
        // A path outside HOME keeps its leading slash.
        assert_eq!(abbreviate_path("/srv/build", home, 34), "/srv/build");
        // A directory merely prefixed by the home string is not inside it.
        assert_eq!(
            abbreviate_path("/home/bhaswata2/repo", home, 34),
            "/home/bhaswata2/repo"
        );
        assert_eq!(abbreviate_path("/srv/build", None, 34), "/srv/build");

        // Long paths keep their tail, which is what distinguishes workspaces.
        let long = "/home/bhaswata/work/projects/llmhosting/syntheticdatagen/synthdata";
        let out = abbreviate_path(long, home, 20);
        assert_eq!(out.chars().count(), 20);
        assert!(out.starts_with('…'));
        assert!(out.ends_with("synthdata"));

        // Exactly-fitting paths are left alone.
        assert_eq!(abbreviate_path("/srv/build", home, 10), "/srv/build");
        assert_eq!(abbreviate_path("/srv/build", home, 1), "…");
        assert_eq!(abbreviate_path("/srv/build", home, 0), "");
    }

    #[test]
    fn test_descendant_workspace_predicate() {
        // Equal-path case
        assert!(is_descendant_workspace("/a/b", "/a/b"));
        assert!(is_descendant_workspace("/a/b/", "/a/b"));
        assert!(is_descendant_workspace("/a/b", "/a/b/"));

        // Path-segment aware: /a/bc must NOT count as a child of /a/b
        assert!(!is_descendant_workspace("/a/b", "/a/bc"));
        assert!(!is_descendant_workspace("/a/b", "/a/bc/d"));

        // Valid descendants at arbitrary depth
        assert!(is_descendant_workspace("/a/b", "/a/b/c"));
        assert!(is_descendant_workspace("/a/b", "/a/b/c/d"));
        assert!(is_descendant_workspace(
            "/home/bhaswata/work/projects/llmhosting/syntheticdatagen/synthdata",
            "/home/bhaswata/work/projects/llmhosting/syntheticdatagen/synthdata/.claude/worktrees/s3-v4"
        ));

        // Non-descendants
        assert!(!is_descendant_workspace("/a/b", "/x/y"));
        assert!(!is_descendant_workspace("/a/b", "/a/other"));
        assert!(!is_descendant_workspace("/a/b", "/a"));
        assert!(!is_descendant_workspace("/a/b", ""));
        assert!(!is_descendant_workspace("", "/a/b"));
    }

    #[test]
    fn test_merge_descendant_jobs_dedup_by_id_and_filters_descendants() {
        let temp_dir =
            std::env::temp_dir().join(format!("oco-tui-dedup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let repo_root = "/home/user/synthdata";

        // Worktree directory: valid descendant containing duplicate job-base and new job-wt1
        let wt_dir = temp_dir.join("worktree_s3");
        std::fs::create_dir_all(&wt_dir).unwrap();
        let wt_json = r#"{
            "workspacePath": "/home/user/synthdata/.claude/worktrees/s3-v4",
            "jobs": [
                {
                    "id": "job-base",
                    "type": "task",
                    "status": "completed",
                    "createdAt": "2026-09-10T10:00:00Z"
                },
                {
                    "id": "job-wt1",
                    "type": "task",
                    "status": "running",
                    "createdAt": "2026-09-10T11:00:00Z"
                }
            ]
        }"#;
        std::fs::write(wt_dir.join("state.json"), wt_json).unwrap();

        // Sibling directory: not a descendant (/home/user/synthdata-other)
        let other_dir = temp_dir.join("other_repo");
        std::fs::create_dir_all(&other_dir).unwrap();
        let other_json = r#"{
            "workspacePath": "/home/user/synthdata-other",
            "jobs": [
                {
                    "id": "job-other",
                    "type": "task",
                    "status": "running",
                    "createdAt": "2026-09-10T12:00:00Z"
                }
            ]
        }"#;
        std::fs::write(other_dir.join("state.json"), other_json).unwrap();

        let (loaded_jobs, loaded_ws) = load_all_workspace_jobs_from_dir(&temp_dir).unwrap();

        let base_job = JobItem::from_raw(RawJob {
            id: "job-base".to_string(),
            job_type: Some("task".to_string()),
            status: Some("running".to_string()),
            created_at: Some("2026-09-10T09:00:00Z".to_string()),
            ..Default::default()
        });

        let mut app = App {
            workspace_root: repo_root.to_string(),
            all_jobs: vec![base_job],
            ..Default::default()
        };

        app.merge_descendant_jobs(loaded_jobs, &loaded_ws);

        // Deduplication by ID: job-base must appear only once (the base version with status "running")
        assert_eq!(app.all_jobs.len(), 2);
        assert_eq!(
            app.all_jobs.iter().filter(|j| j.id == "job-base").count(),
            1
        );
        let base_entry = app.all_jobs.iter().find(|j| j.id == "job-base").unwrap();
        assert_eq!(base_entry.status, "running");

        // Descendant job was added
        assert!(app.all_jobs.iter().any(|j| j.id == "job-wt1"));

        // Non-descendant job was excluded
        assert!(!app.all_jobs.iter().any(|j| j.id == "job-other"));

        // job_workspaces retains worktree's own label and directory, not rewritten
        let wt_info = app.job_workspaces.get("job-wt1").unwrap();
        assert_eq!(wt_info.label, "worktrees/s3-v4");
        assert_eq!(
            wt_info.path.as_deref(),
            Some("/home/user/synthdata/.claude/worktrees/s3-v4")
        );

        // running_count and recent_count reflect the combined list:
        // job-base is running (Active), job-wt1 is running (Active) -> 2 running, 0 recent
        assert_eq!(app.running_count, 2);
        assert_eq!(app.recent_count, 0);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_column_visibility_helper_one_workspace_hidden_two_shown() {
        let job1 = JobItem::from_raw(RawJob {
            id: "job-1".to_string(),
            status: Some("running".to_string()),
            ..Default::default()
        });
        let job2 = JobItem::from_raw(RawJob {
            id: "job-2".to_string(),
            status: Some("completed".to_string()),
            ..Default::default()
        });

        // One workspace -> hidden
        let mut ws_one = HashMap::new();
        ws_one.insert(
            "job-1".to_string(),
            WorkspaceInfo {
                label: "synthdata".to_string(),
                path: Some("/home/user/synthdata".to_string()),
            },
        );
        ws_one.insert(
            "job-2".to_string(),
            WorkspaceInfo {
                label: "synthdata".to_string(),
                path: Some("/home/user/synthdata".to_string()),
            },
        );
        let app_one = App {
            jobs: vec![job1.clone(), job2.clone()],
            job_workspaces: ws_one,
            all_workspaces: false,
            workspace_root: "/home/user/synthdata".to_string(),
            ..Default::default()
        };
        assert!(!app_one.should_show_workspace_columns());

        // Two workspaces -> shown
        let mut ws_two = HashMap::new();
        ws_two.insert(
            "job-1".to_string(),
            WorkspaceInfo {
                label: "synthdata".to_string(),
                path: Some("/home/user/synthdata".to_string()),
            },
        );
        ws_two.insert(
            "job-2".to_string(),
            WorkspaceInfo {
                label: "worktrees/s3-v4".to_string(),
                path: Some("/home/user/synthdata/.claude/worktrees/s3-v4".to_string()),
            },
        );
        let app_two = App {
            jobs: vec![job1.clone(), job2.clone()],
            job_workspaces: ws_two,
            all_workspaces: false,
            workspace_root: "/home/user/synthdata".to_string(),
            ..Default::default()
        };
        assert!(app_two.should_show_workspace_columns());

        // Fallback: job without explicit job_workspaces entry uses workspace_root
        let mut ws_fallback = HashMap::new();
        ws_fallback.insert(
            "job-2".to_string(),
            WorkspaceInfo {
                label: "worktrees/s3-v4".to_string(),
                path: Some("/home/user/synthdata/.claude/worktrees/s3-v4".to_string()),
            },
        );
        let app_fallback = App {
            jobs: vec![job1.clone(), job2.clone()],
            job_workspaces: ws_fallback,
            all_workspaces: false,
            workspace_root: "/home/user/synthdata".to_string(),
            ..Default::default()
        };
        assert!(app_fallback.should_show_workspace_columns());

        // all_workspaces view always shows columns
        let app_all = App {
            jobs: vec![job1],
            all_workspaces: true,
            ..Default::default()
        };
        assert!(app_all.should_show_workspace_columns());

        // Zero jobs -> hidden
        let app_empty = App {
            jobs: Vec::new(),
            all_workspaces: false,
            ..Default::default()
        };
        assert!(!app_empty.should_show_workspace_columns());
    }

    #[test]
    fn test_request_clear_only_targets_succeeded_nonempty_dry_runs() {
        let temp_dir =
            std::env::temp_dir().join(format!("oco-tui-clear-scope-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let script_path = temp_dir.join("mock_companion.js");
        let log_path = temp_dir.join("calls.log");

        let script = format!(
            r#"
const fs = require("fs");
const args = process.argv.slice(2);
fs.appendFileSync({log:?}, args.join(" ") + "\n");
const wsIdx = args.indexOf("--workspace");
const ws = wsIdx >= 0 ? args[wsIdx + 1] : "";
if (ws === "/fail") {{
    process.stderr.write("dry-run fail\n");
    process.exit(1);
}} else if (ws === "/empty") {{
    console.log(JSON.stringify({{ cleared: [] }}));
}} else if (ws === "/ok") {{
    console.log(JSON.stringify({{ cleared: ["job-ok-1"] }}));
}} else {{
    console.log(JSON.stringify({{ cleared: ["unexpected"] }}));
}}
"#,
            log = log_path.to_string_lossy()
        );
        std::fs::write(&script_path, script).unwrap();

        let mut job_workspaces = HashMap::new();
        job_workspaces.insert(
            "job-fail".to_string(),
            WorkspaceInfo {
                label: "fail".to_string(),
                path: Some("/fail".to_string()),
            },
        );
        job_workspaces.insert(
            "job-empty".to_string(),
            WorkspaceInfo {
                label: "empty".to_string(),
                path: Some("/empty".to_string()),
            },
        );
        job_workspaces.insert(
            "job-ok".to_string(),
            WorkspaceInfo {
                label: "ok".to_string(),
                path: Some("/ok".to_string()),
            },
        );

        let mut app = App {
            all_workspaces: true,
            companion_path: script_path,
            job_workspaces,
            ..Default::default()
        };

        app.request_clear();

        assert_eq!(
            app.input_mode,
            InputMode::ConfirmClear {
                count: 1,
                targets: vec!["/ok".to_string()],
                dry_run_errors: vec!["clear dry-run failed for /fail: dry-run fail".to_string()],
            }
        );

        // Simulate a workspace discovered while the dialog was open
        app.job_workspaces.insert(
            "job-new".to_string(),
            WorkspaceInfo {
                label: "discovered-later".to_string(),
                path: Some("/discovered-later".to_string()),
            },
        );

        let action = app.handle_key_event(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert_eq!(action, KeyAction::RefreshNow);
        assert_eq!(app.input_mode, InputMode::Normal);

        let calls = std::fs::read_to_string(&log_path).unwrap();
        let exec_lines: Vec<&str> = calls
            .lines()
            .filter(|l| !l.contains("--dry-run"))
            .collect();
        assert_eq!(exec_lines, vec!["clear --workspace /ok --json"]);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_toggle_all_workspaces_and_error_branch_clears_jobs_and_preserves_refresh_error() {
        let mut job_workspaces = HashMap::new();
        job_workspaces.insert(
            "job-other".to_string(),
            WorkspaceInfo {
                label: "other/repo".to_string(),
                path: Some("/other/repo".to_string()),
            },
        );
        let job = running_job("job-other");
        let mut app = App {
            all_workspaces: true,
            workspace_root: "/here/repo".to_string(),
            jobs: vec![job.clone()],
            all_jobs: vec![job.clone()],
            running_count: 1,
            job_workspaces: job_workspaces.clone(),
            ..Default::default()
        };
        app.table_state.select(Some(0));

        // 1. Toggling `a` clears stale global state immediately
        app.toggle_all_workspaces();
        assert!(!app.all_workspaces);
        assert!(app.jobs.is_empty());
        assert!(app.all_jobs.is_empty());
        assert!(app.job_workspaces.is_empty());
        assert_eq!(app.running_count, 0);

        // 2. Refresh error branch resets any retained jobs/workspaces
        app.jobs = vec![job.clone()];
        app.all_jobs = vec![job];
        app.job_workspaces = job_workspaces;
        app.running_count = 1;
        app.apply_refresh_outcome(Err("companion failed: boom".to_string()));
        assert!(app.jobs.is_empty());
        assert!(app.all_jobs.is_empty());
        assert!(app.job_workspaces.is_empty());
        assert_eq!(app.running_count, 0);
        assert_eq!(app.refresh_error.as_deref(), Some("companion failed: boom"));

        // 3. A subsequent clear dry-run (now over 0 targets) must not wipe the refresh error
        app.request_clear();
        assert_eq!(app.refresh_error.as_deref(), Some("companion failed: boom"));
    }

    #[test]
    fn test_merge_descendant_jobs_keeps_known_workspace_root_for_legacy_root_state() {
        let base_job = JobItem::from_raw(RawJob {
            id: "job-legacy".to_string(),
            status: Some("completed".to_string()),
            ..Default::default()
        });

        let mut loaded_ws = HashMap::new();
        loaded_ws.insert(
            "job-legacy".to_string(),
            WorkspaceInfo {
                label: "abc123def456".to_string(),
                path: None,
            },
        );

        let mut app = App {
            workspace_root: "/home/user/repo".to_string(),
            all_jobs: vec![base_job],
            ..Default::default()
        };

        app.merge_descendant_jobs(Vec::new(), &loaded_ws);

        let info = app.job_workspaces.get("job-legacy").unwrap();
        assert_eq!(info.path.as_deref(), Some("/home/user/repo"));
        assert_eq!(info.label, "user/repo");
    }

    #[test]
    fn test_wrap_text_multibyte_utf8_does_not_panic_and_respects_char_width() {
        let text = "🦀🦀🦀🦀🦀 café naïve 日本語テスト文字列";
        let wrapped = wrap_text(text, 4);
        assert!(wrapped.len() >= 4);
        for line in &wrapped {
            assert!(
                line.width() <= 4,
                "wrapped line exceeded width: {line:?}"
            );
        }
        assert_eq!(wrapped[0], "🦀🦀");
        assert_eq!(wrapped[1], "🦀🦀");

        assert_eq!(wrap_text("héllo\nwörld", 0), vec!["héllo", "wörld"]);
    }

    #[test]
    fn test_negative_elapsed_ms_deserializes_and_clamps_to_zero() {
        let json = r#"{
            "workspaceRoot": "/tmp/test",
            "running": [
                {
                    "id": "job-skew",
                    "status": "running",
                    "elapsedMs": -500
                }
            ],
            "latestFinished": null,
            "recent": []
        }"#;

        let parsed: StatusOutput = serde_json::from_str(json).expect("negative elapsedMs must parse");
        assert_eq!(parsed.running[0].elapsed_ms, Some(-500));

        let item = JobItem::from_raw_at(parsed.running[0].clone(), 0);
        assert_eq!(item.elapsed, "<1s");
        assert_eq!(derive_elapsed(None, Some(-1), None, None, false, 0), "<1s");
    }

    #[test]
    fn test_filter_mode_esc_cancels_and_plain_left_bracket_appends() {
        let mut app = App {
            input_mode: InputMode::Filter,
            filter_query: "abc".to_string(),
            ..Default::default()
        };

        // Plain `[` must type into filter_query, not cancel
        app.handle_key_event(KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE));
        assert_eq!(app.input_mode, InputMode::Filter);
        assert_eq!(app.filter_query, "abc[");

        // Plain Esc (no Ctrl modifier) must cancel and clear filter
        app.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.input_mode, InputMode::Normal);
        assert_eq!(app.filter_query, "");

        // Ctrl-[ must also cancel and clear filter
        app.input_mode = InputMode::Filter;
        app.filter_query = "xyz".to_string();
        app.handle_key_event(KeyEvent::new(KeyCode::Char('['), KeyModifiers::CONTROL));
        assert_eq!(app.input_mode, InputMode::Normal);
        assert_eq!(app.filter_query, "");
    }

    #[test]
    fn test_cancel_single_workspace_worktree_passes_workspace() {
        let job = running_job("job-wt");
        let mut job_workspaces = HashMap::new();
        job_workspaces.insert(
            "job-wt".to_string(),
            WorkspaceInfo {
                label: "worktrees/wt1".to_string(),
                path: Some("/repo/.claude/worktrees/wt1".to_string()),
            },
        );
        let mut app = App {
            all_workspaces: false,
            workspace_root: "/repo".to_string(),
            jobs: vec![job],
            job_workspaces,
            ..Default::default()
        };
        app.table_state.select(Some(0));

        app.request_cancel_selected();
        assert_eq!(app.action_error_text(), None);
        assert_eq!(
            app.input_mode,
            InputMode::ConfirmCancel {
                job_id: "job-wt".to_string(),
                workspace: Some("/repo/.claude/worktrees/wt1".to_string()),
            }
        );
    }

    #[test]
    fn test_cancel_refused_for_non_running_active_statuses() {
        for status in &["queued", "pending", "starting", "investigating", "finalizing"] {
            let job = JobItem {
                id: "job-nonrun".to_string(),
                status: (*status).to_string(),
                status_category: StatusCategory::from_status(status),
                ..Default::default()
            };
            let mut app = App {
                jobs: vec![job],
                workspace_root: "/repo".to_string(),
                ..Default::default()
            };
            app.table_state.select(Some(0));

            app.request_cancel_selected();
            assert_eq!(app.input_mode, InputMode::Normal);
            let err = app.action_error_text().expect("non-running job must be refused");
            assert!(
                err.contains("running"),
                "expected clear message mentioning 'running', got: {err}"
            );
        }
    }

    #[test]
    fn test_cancel_error_preserved_across_immediate_refresh() {
        let temp_dir =
            std::env::temp_dir().join(format!("oco-tui-cancel-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let script_path = temp_dir.join("mock_companion.js");
        std::fs::write(
            &script_path,
            "process.stderr.write('cancel boom\\n'); process.exit(1);\n",
        )
        .unwrap();

        let mut app = App {
            companion_path: script_path,
            all_workspaces: true,
            ..Default::default()
        };

        app.execute_cancel_no_refresh("job-1", Some("/repo"));
        assert!(app.action_error_text().unwrap().contains("cancel boom"));

        // Any number of refreshes must leave the action error alone
        for _ in 0..3 {
            app.apply_refresh_outcome(Ok(RefreshPayload::AllWorkspaces {
                jobs: Vec::new(),
                workspaces: HashMap::new(),
            }));
            assert!(app.action_error_text().unwrap().contains("cancel boom"));
        }

        // The next user action dismisses it
        app.handle_key_event(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(app.action_error_text(), None);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_resolve_companion_state_dir_with_env_override_even_when_empty() {
        let temp_dir =
            std::env::temp_dir().join(format!("oco-tui-env-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let empty_override = temp_dir.join("override_empty");
        let populated = temp_dir.join("populated");
        std::fs::create_dir_all(&empty_override).unwrap();
        std::fs::create_dir_all(populated.join("ws1")).unwrap();
        std::fs::write(populated.join("ws1").join("state.json"), b"{}").unwrap();

        let candidates = vec![empty_override.join("state"), populated.clone()];
        let resolved = resolve_companion_state_dir_with(
            Some(empty_override.to_str().unwrap()),
            &candidates,
        );
        assert_eq!(resolved, empty_override.join("state"));

        // When override is unset or empty string, fall back to populated candidate
        assert_eq!(
            resolve_companion_state_dir_with(None, &candidates),
            populated
        );
        assert_eq!(
            resolve_companion_state_dir_with(Some(""), &candidates),
            populated
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_raw_job_deserializes_agent_output_and_error_message() {
        let json = r#"{
            "id": "job-fail-1",
            "status": "failed",
            "errorMessage": "Canceled by user",
            "agentOutput": "Partial answer before failure"
        }"#;

        let raw: RawJob = serde_json::from_str(json).expect("should deserialize");
        let item = JobItem::from_raw_at(raw, 0);
        assert_eq!(item.error_message.as_deref(), Some("Canceled by user"));
        assert_eq!(
            item.agent_output.as_deref(),
            Some("Partial answer before failure")
        );
    }

    #[test]
    fn test_load_detail_lines_shows_error_message_and_agent_output() {
        let temp_dir =
            std::env::temp_dir().join(format!("oco-tui-detail-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let line_text = |l: &Line<'_>| -> String {
            l.spans.iter().map(|s| s.content.as_ref()).collect()
        };

        // 1. Failed job with errorMessage and agentOutput (no result JSON)
        let failed_job = JobItem {
            id: "job-failed".to_string(),
            status: "failed".to_string(),
            status_category: StatusCategory::Failed,
            request_full: "do work".to_string(),
            error_message: Some("Canceled by user".to_string()),
            agent_output: Some("Saved agent answer".to_string()),
            ..Default::default()
        };
        let lines = load_detail_lines(&failed_job, 80, true);
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        assert!(texts.iter().any(|t| t.starts_with("--- Error ")));
        assert!(texts.iter().any(|t| t == "Canceled by user"));
        assert!(texts
            .iter()
            .any(|t| t.starts_with("--- Agent Output (saved before failure) ")));
        assert!(texts.iter().any(|t| t == "Saved agent answer"));
        assert!(!texts
            .iter()
            .any(|t| t == "No trace log available for this job."));

        // 2. Completed job with agentOutput and no result JSON
        let completed_no_json = JobItem {
            id: "job-comp-no-json".to_string(),
            status: "completed".to_string(),
            status_category: StatusCategory::Completed,
            request_full: "do work".to_string(),
            agent_output: Some("Output from job record".to_string()),
            ..Default::default()
        };
        let texts_comp: Vec<String> = load_detail_lines(&completed_no_json, 80, true)
            .iter()
            .map(line_text)
            .collect();
        assert!(texts_comp.iter().any(|t| t.starts_with("--- Agent Output ")));
        assert!(texts_comp.iter().any(|t| t == "Output from job record"));

        // 3. When result JSON exists, rendered JSON wins over agentOutput
        let log_path = temp_dir.join("job-with-json.log");
        let json_path = temp_dir.join("job-with-json.json");
        std::fs::write(&json_path, r#"{"rendered":"Rendered from JSON"}"#).unwrap();
        let with_json = JobItem {
            id: "job-with-json".to_string(),
            status: "completed".to_string(),
            status_category: StatusCategory::Completed,
            request_full: "do work".to_string(),
            agent_output: Some("Record fallback".to_string()),
            log_file: Some(log_path.to_string_lossy().to_string()),
            ..Default::default()
        };
        let texts_json: Vec<String> = load_detail_lines(&with_json, 80, true)
            .iter()
            .map(line_text)
            .collect();
        assert!(texts_json.iter().any(|t| t == "Rendered from JSON"));
        assert!(!texts_json.iter().any(|t| t == "Record fallback"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_wrap_toggle_applies_to_every_text_section() {
        let long = |tag: &str| format!("{tag} {}\nshort", "word ".repeat(30));
        let job = JobItem {
            status_category: StatusCategory::Failed,
            request_full: long("request"),
            error_message: Some(long("error")),
            agent_output: Some(long("output")),
            ..Default::default()
        };
        let render = |wrap| -> Vec<String> {
            load_detail_lines(&job, 40, wrap)
                .iter()
                .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
                .collect()
        };
        let (wrapped, unwrapped) = (render(true), render(false));
        for tag in ["request ", "error ", "output "] {
            let at = |ls: &[String]| ls.iter().position(|l| l.starts_with(tag)).unwrap();
            // Off: one row per source line, cut with an ellipsis.
            let i = at(&unwrapped);
            assert!(unwrapped[i].ends_with('\u{2026}'), "{tag}");
            assert_eq!(unwrapped[i].width(), 40);
            assert_eq!(unwrapped[i + 1], "short");
            // On: the text continues on the next row.
            assert!(wrapped[at(&wrapped) + 1].starts_with("word"), "{tag}");
        }
    }

    #[test]
    fn test_visible_detail_slice_handles_large_scroll_beyond_u16_max() {
        let lines: Vec<Line<'static>> = (0..70_000)
            .map(|i| Line::from(Span::raw(format!("line-{i}"))))
            .collect();
        let slice = visible_detail_slice(&lines, 66_000, 4);
        let texts: Vec<String> = slice
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(
            texts,
            vec!["line-66000", "line-66001", "line-66002", "line-66003"]
        );
    }

    #[test]
    fn test_read_file_stamp_detects_mtime_change_with_same_length() {
        let temp_dir =
            std::env::temp_dir().join(format!("oco-tui-stamp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let file_path = temp_dir.join("same_len.log");

        std::fs::write(&file_path, b"aaaa").unwrap();
        let t1 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        File::options().write(true).open(&file_path).unwrap().set_modified(t1).unwrap();
        let stamp1 = read_file_stamp(&file_path).unwrap();

        std::fs::write(&file_path, b"bbbb").unwrap();
        let t2 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_005);
        File::options().write(true).open(&file_path).unwrap().set_modified(t2).unwrap();
        let stamp2 = read_file_stamp(&file_path).unwrap();

        assert_eq!(stamp1.len, stamp2.len);
        assert_ne!(stamp1, stamp2);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_read_log_tail_with_limits_checks_byte_before_seek_pos() {
        let temp_dir =
            std::env::temp_dir().join(format!("oco-tui-tail-seek-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let log_path = temp_dir.join("tail.log");

        // Bytes: "first\n" (6) + "second\n" (7) + "third\n" (6) = 19
        std::fs::write(&log_path, b"first\nsecond\nthird\n").unwrap();

        // seek_pos = 19 - 13 = 6; byte[5] == '\n', so "second" is complete and must be kept
        let aligned = read_log_tail_with_limits(&log_path, 13, 100).unwrap();
        assert_eq!(aligned, vec!["second", "third"]);

        // seek_pos = 19 - 11 = 8; byte[7] == 'e', so "cond" is partial and must be dropped
        let mid_line = read_log_tail_with_limits(&log_path, 11, 100).unwrap();
        assert_eq!(mid_line, vec!["third"]);

        // seek_pos = 19 - 14 = 5; byte[4] == 't', tail starts at "\nsecond\nthird\n"
        let at_newline = read_log_tail_with_limits(&log_path, 14, 100).unwrap();
        assert_eq!(at_newline, vec!["second", "third"]);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_parse_trace_line_does_not_match_completed_or_failed_inside_args() {
        assert_eq!(
            parse_trace_line("tool: bash (echo completed)"),
            TraceLine::ToolCall {
                timestamp: None,
                name: "bash".to_string(),
                args: "echo completed".to_string(),
            }
        );

        assert_eq!(
            parse_trace_line("tool: bash (echo failed: not really)"),
            TraceLine::ToolCall {
                timestamp: None,
                name: "bash".to_string(),
                args: "echo failed: not really".to_string(),
            }
        );

        assert_eq!(
            parse_trace_line("tool: bash completed (echo hi)"),
            TraceLine::ToolDone {
                timestamp: None,
                name: "bash".to_string(),
                duration: Some("echo hi".to_string()),
            }
        );

        assert_eq!(
            parse_trace_line("tool: bash failed: exit 1"),
            TraceLine::Other {
                timestamp: None,
                text: "tool: bash failed: exit 1".to_string(),
            }
        );

        assert_eq!(
            parse_trace_line("tool: completed_tool (arg)"),
            TraceLine::ToolCall {
                timestamp: None,
                name: "completed_tool".to_string(),
                args: "arg".to_string(),
            }
        );
    }

    fn refresh_ok_all() -> Result<RefreshPayload, String> {
        Ok(RefreshPayload::AllWorkspaces {
            jobs: Vec::new(),
            workspaces: HashMap::new(),
        })
    }

    #[test]
    fn test_action_error_survives_refresh_and_refresh_error_is_separate() {
        let mut app = App::default();
        app.set_action_error("clear failed".to_string());
        app.apply_refresh_outcome(refresh_ok_all());
        assert_eq!(app.action_error_text(), Some("clear failed"));
        assert_eq!(app.refresh_error, None);

        app.apply_refresh_outcome(Err("boom".to_string()));
        assert_eq!(app.action_error_text(), Some("clear failed"));
        assert_eq!(app.refresh_error.as_deref(), Some("boom"));

        // A good refresh clears only the refresh error.
        app.apply_refresh_outcome(refresh_ok_all());
        assert_eq!(app.refresh_error, None);
        assert_eq!(app.action_error_text(), Some("clear failed"));

        // Next keypress dismisses the action error.
        app.handle_key_event(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        assert_eq!(app.action_error_text(), None);
    }

    #[test]
    fn test_action_error_expires_after_ttl() {
        let mut app = App::default();
        app.set_action_error("x".to_string());
        let set_at = app.action_error.as_ref().unwrap().1;
        app.expire_action_error(set_at + ACTION_ERROR_TTL - Duration::from_millis(1));
        assert!(app.action_error.is_some());
        app.expire_action_error(set_at + ACTION_ERROR_TTL);
        assert!(app.action_error.is_none());
    }

    #[test]
    fn test_refusal_errors_survive_refresh() {
        let mut app = App {
            all_jobs: vec![JobItem {
                id: "job-done".to_string(),
                status: "completed".to_string(),
                status_category: StatusCategory::Completed,
                ..running_job("job-done")
            }],
            ..Default::default()
        };
        app.apply_filter();
        app.request_cancel_selected();
        assert!(app.action_error.is_some());
        app.apply_refresh_outcome(refresh_ok_all());
        assert!(app.action_error.is_some());
    }

    #[test]
    fn test_loading_state_until_first_refresh() {
        let mut app = App::default();
        assert!(app.loading);
        let backend = ratatui::backend::TestBackend::new(100, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render_ui(f, &mut app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("Loading"));
        assert!(!text.contains("No OpenCode jobs found"));
        assert!(!text.contains("0 running"));

        app.apply_refresh_outcome(refresh_ok_all());
        assert!(!app.loading);
        terminal.draw(|f| render_ui(f, &mut app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("No OpenCode jobs found"));
        assert!(text.contains("0 running"));

        // Toggling the mode goes back to loading; a refresh error ends it too.
        app.toggle_all_workspaces();
        assert!(app.loading);
        app.apply_refresh_outcome(Err("nope".to_string()));
        assert!(!app.loading);
    }

    #[test]
    fn test_known_workspace_root() {
        let mut app = App::default();
        assert_eq!(app.known_workspace_root(), None);
        app.workspace_root = String::new();
        assert_eq!(app.known_workspace_root(), None);
        app.workspace_root = "  ".to_string();
        assert_eq!(app.known_workspace_root(), None);
        app.workspace_root = "/repo".to_string();
        assert_eq!(app.known_workspace_root(), Some("/repo"));
    }

    #[test]
    fn test_merge_ignores_dot_sentinel_workspace_root() {
        let mut app = App {
            workspace_root: ".".to_string(),
            all_jobs: vec![running_job("job-1")],
            ..Default::default()
        };
        app.merge_descendant_jobs(Vec::new(), &HashMap::new());
        assert!(!app.job_workspaces.contains_key("job-1"));
        app.table_state.select(Some(0));
        app.request_cancel_selected();
        assert_eq!(
            app.input_mode,
            InputMode::ConfirmCancel {
                job_id: "job-1".to_string(),
                workspace: None
            }
        );
    }

    #[test]
    fn test_wrap_text_cjk_and_emoji_respect_display_width() {
        let samples = [
            "日本語テスト文字列です 日本語 テスト",
            "🦀🦀🦀🦀🦀🦀 crab 🦀 ok",
            "ＡＢＣＤＥＦ fullwidth",
            "a日b本c語d",
        ];
        for text in samples {
            for width in 1..=12usize {
                let wrapped = wrap_text(text, width);
                assert!(!wrapped.is_empty());
                if width >= 2 {
                    for row in &wrapped {
                        assert!(row.width() <= width, "{row:?} wider than {width}");
                    }
                }
                let joined: String = wrapped.concat().split_whitespace().collect();
                let orig: String = text.split_whitespace().collect();
                assert_eq!(joined, orig, "content lost at width {width}");
            }
        }
    }

    #[test]
    fn test_wrap_styled_line_cjk_width_and_boundary_space() {
        let style = Style::default();
        let cjk = Line::from(vec![Span::styled("日本語テスト文字列です日本語".to_string(), style)]);
        for width in 4..=9usize {
            for row in wrap_styled_line(&cjk, width, 2) {
                let w: usize = row.spans.iter().map(|s| s.content.width()).sum();
                assert!(w <= width, "row width {w} > {width}");
            }
        }
        // width-1 pane must terminate even with wide chars.
        assert!(!wrap_styled_line(&cjk, 1, 0).is_empty());

        // A space exactly at index width must not produce a width+1 row.
        let line = Line::from(vec![Span::styled("aaaa bbbb cccc".to_string(), style)]);
        let rows = wrap_styled_line(&line, 4, 0);
        let text: Vec<String> = rows
            .iter()
            .map(|r| r.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(text, vec!["aaaa", "bbbb", "cccc"]);
    }

    #[test]
    fn test_render_trace_entry_truncates_by_display_width() {
        let entry = ProcessedTraceEntry {
            line: parse_trace_line("tool: read (日本語日本語日本語日本語日本語)"),
            raw_body: String::new(),
            count: 1,
        };
        let line = render_trace_entry(&entry, 16);
        let w: usize = line.spans.iter().map(|s| s.content.width()).sum();
        assert!(w <= 16, "rendered width {w}");
    }

    #[test]
    fn test_refresh_scheduler_coalesces_requests() {
        let mut s = RefreshScheduler::default();
        assert!(s.request());
        assert_eq!(s.generation, 1);
        // Many requests while in flight collapse into one pending follow-up.
        assert!(!s.request());
        assert!(!s.request());
        assert!(!s.request());
        assert_eq!(s.generation, 1);
        let d = s.on_response(1);
        assert_eq!(
            d,
            ResponseDecision {
                apply: false,
                start_next: true
            }
        );
        assert_eq!(s.generation, 2);
        assert!(s.in_flight);
        assert!(!s.pending);
        // The follow-up applies and nothing further is started.
        let d = s.on_response(2);
        assert_eq!(
            d,
            ResponseDecision {
                apply: true,
                start_next: false
            }
        );
        assert!(!s.in_flight);
        assert!(s.request());
        assert_eq!(s.generation, 3);
    }

    #[test]
    fn test_refresh_scheduler_drops_stale_generation() {
        let mut s = RefreshScheduler::default();
        assert!(s.request());
        let d = s.on_response(99);
        assert!(!d.apply && !d.start_next);
    }

    // ---- kill action -------------------------------------------------------

    const KILL_WORKER_CMD: &str = "node /x/opencode-companion.mjs task-worker --job-id job-a";
    /// A pid that cannot exist on a live system, so a real kill thread started
    /// by a test finds nothing to signal.
    const GHOST_PID: i64 = 2_147_000_000;

    fn kill_job(id: &str, status: &str, pid: Option<i64>) -> JobItem {
        JobItem {
            id: id.to_string(),
            status: status.to_string(),
            status_category: StatusCategory::from_status(status),
            pid,
            pid_start_time: Some("111".to_string()),
            ..Default::default()
        }
    }

    fn kill_app(jobs: Vec<JobItem>, fake_pids: &[i64]) -> App {
        let table = kill::testing::FakeTable::default();
        for &pid in fake_pids {
            table.add(pid as i32, 1, pid as i32, "111", KILL_WORKER_CMD, false);
        }
        let mut workspaces = HashMap::new();
        for j in &jobs {
            workspaces.insert(
                j.id.clone(),
                WorkspaceInfo {
                    label: "ws".to_string(),
                    path: Some("/home/me/ws".to_string()),
                },
            );
        }
        let mut app = App {
            jobs,
            all_workspaces: true,
            job_workspaces: workspaces,
            proc_table: Box::new(table),
            own_identity: kill::SelfIdentity { pid: 500, pgid: 500 },
            ..Default::default()
        };
        app.table_state.select(Some(0));
        app
    }

    fn key(c: char) -> KeyEvent {
        let mods = if c.is_uppercase() {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        KeyEvent::new(KeyCode::Char(c), mods)
    }

    #[test]
    fn test_k_opens_confirm_kill_and_lowercase_k_still_moves_up() {
        let mut app = kill_app(
            vec![
                kill_job("job-a", "running", Some(GHOST_PID)),
                kill_job("job-b", "running", Some(GHOST_PID + 1)),
            ],
            &[GHOST_PID],
        );
        app.table_state.select(Some(1));
        app.handle_key_event(key('k'));
        assert_eq!(app.table_state.selected(), Some(0), "k is Up");
        assert_eq!(app.input_mode, InputMode::Normal);

        app.handle_key_event(key('K'));
        match &app.input_mode {
            InputMode::ConfirmKill { target } => {
                assert_eq!(target.job_id, "job-a");
                assert_eq!(target.pid, GHOST_PID as i32);
                assert_eq!(target.pid_start_time, "111");
                assert_eq!(target.workspace_path, "/home/me/ws");
                assert_eq!(target.cmdline_snapshot, KILL_WORKER_CMD);
            }
            other => panic!("expected ConfirmKill, got {other:?}"),
        }
        assert_eq!(app.action_error_text(), None);
    }

    #[test]
    fn test_kill_refusals_report_error_and_open_no_dialog() {
        let cases: Vec<(JobItem, &str)> = vec![
            (kill_job("job-a", "completed", Some(GHOST_PID)), "already completed"),
            (kill_job("job-a", "failed", Some(GHOST_PID)), "already failed"),
            (kill_job("job-a", "cancelled", Some(GHOST_PID)), "already cancelled"),
            (kill_job("job-a", "running", None), "no pid"),
            (kill_job("job-a", "running", Some(1)), "invalid pid"),
            (kill_job("job-a", "running", Some(500)), "this TUI"),
            (kill_job("job-a", "running", Some(GHOST_PID + 7)), "not running"),
        ];
        for (job, needle) in cases {
            let mut app = kill_app(vec![job], &[GHOST_PID, 500, 1]);
            app.handle_key_event(key('K'));
            assert_eq!(app.input_mode, InputMode::Normal, "{needle}");
            let err = app.action_error_text().unwrap_or_else(|| panic!("{needle}: no error"));
            assert!(err.contains(needle), "{needle} not in {err}");
        }
    }

    #[test]
    fn test_kill_without_known_workspace_is_refused() {
        let mut app = kill_app(vec![kill_job("job-a", "running", Some(GHOST_PID))], &[GHOST_PID]);
        app.job_workspaces.clear();
        app.handle_key_event(key('K'));
        assert_eq!(app.input_mode, InputMode::Normal);
        assert!(app.action_error_text().unwrap().contains("no workspace"));
    }

    #[test]
    fn test_kill_target_is_immutable_across_refresh_and_selection_change() {
        let mut app = kill_app(
            vec![
                kill_job("job-a", "running", Some(GHOST_PID)),
                kill_job("job-b", "running", Some(GHOST_PID + 1)),
            ],
            &[GHOST_PID, GHOST_PID + 1],
        );
        let (tx, rx) = mpsc::channel();
        app.kill_tx = Some(tx);
        app.handle_key_event(key('K'));
        assert!(matches!(app.input_mode, InputMode::ConfirmKill { .. }));

        // A background refresh swaps the whole list and the selection moves.
        app.apply_refresh_outcome(Ok(RefreshPayload::AllWorkspaces {
            jobs: vec![kill_job("job-z", "running", Some(GHOST_PID + 9))],
            workspaces: HashMap::new(),
        }));
        app.table_state.select(Some(0));
        match &app.input_mode {
            InputMode::ConfirmKill { target } => assert_eq!(target.job_id, "job-a"),
            other => panic!("dialog must survive a refresh: {other:?}"),
        }

        app.handle_key_event(key('y'));
        assert_eq!(app.input_mode, InputMode::Normal);
        assert!(app.action_info_text().unwrap().contains("job-a"));
        let outcome = rx.recv_timeout(Duration::from_secs(5)).expect("kill thread reports");
        assert_eq!(outcome.job_id, "job-a", "acted on the captured target only");
        // The ghost pid is not a live process, so identity verification refuses
        // and nothing is signalled.
        assert_eq!(outcome.severity, kill::Severity::Error);
        assert!(outcome.message.contains("nothing was signalled"), "{}", outcome.message);
        assert!(app.kill_in_flight.contains("job-a"));
        app.apply_kill_outcome(outcome);
        assert!(app.kill_in_flight.is_empty());
    }

    #[test]
    fn test_kill_cancelled_with_n_or_esc_starts_nothing() {
        for code in [KeyCode::Char('n'), KeyCode::Esc] {
            let mut app = kill_app(vec![kill_job("job-a", "running", Some(GHOST_PID))], &[GHOST_PID]);
            let (tx, rx) = mpsc::channel();
            app.kill_tx = Some(tx);
            app.handle_key_event(key('K'));
            app.handle_key_event(KeyEvent::new(code, KeyModifiers::NONE));
            assert_eq!(app.input_mode, InputMode::Normal);
            assert!(app.kill_in_flight.is_empty());
            assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        }
    }

    #[test]
    fn test_kill_outcomes_land_in_action_error_and_survive_refresh() {
        let mut app = App::default();
        app.kill_in_flight.insert("job-a".to_string());
        app.apply_kill_outcome(kill::KillOutcome {
            job_id: "job-a".to_string(),
            severity: kill::Severity::Error,
            message: "kill refused for job job-a: boom".to_string(),
        });
        assert!(app.kill_in_flight.is_empty());
        assert_eq!(app.action_error_text(), Some("kill refused for job job-a: boom"));
        app.apply_refresh_outcome(refresh_ok_all());
        app.apply_refresh_outcome(Err("companion down".to_string()));
        assert_eq!(app.action_error_text(), Some("kill refused for job job-a: boom"));
        assert_eq!(app.refresh_error.as_deref(), Some("companion down"));

        app.apply_kill_outcome(kill::KillOutcome {
            job_id: "job-a".to_string(),
            severity: kill::Severity::Info,
            message: "killed job job-a".to_string(),
        });
        app.apply_refresh_outcome(refresh_ok_all());
        assert_eq!(app.action_info_text(), Some("killed job job-a"));
    }

    #[test]
    fn test_render_confirm_kill_names_job_status_workspace_and_pid() {
        use ratatui::backend::TestBackend;
        let mut app = kill_app(vec![kill_job("job-a", "running", Some(GHOST_PID))], &[GHOST_PID]);
        app.handle_key_event(key('K'));
        for &(w, h) in &[(10, 3), (30, 8), (100, 12), (100, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal.draw(|f| render_ui(f, &mut app)).unwrap();
        }
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal.draw(|f| render_ui(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        for needle in ["job-a", "running", "/home/me/ws", &GHOST_PID.to_string()] {
            assert!(text.contains(needle), "dialog must show {needle}");
        }
    }

    #[test]
    fn test_job_item_carries_pid_and_start_time() {
        let raw: RawJob = serde_json::from_str(
            r#"{"id":"a","status":"running","pid":77,"pidStartTime":"12345"}"#,
        )
        .unwrap();
        let item = JobItem::from_raw(raw);
        assert_eq!(item.pid, Some(77));
        assert_eq!(item.pid_start_time.as_deref(), Some("12345"));
        let old: RawJob = serde_json::from_str(r#"{"id":"a","status":"running","pid":77}"#).unwrap();
        assert_eq!(JobItem::from_raw(old).pid_start_time, None);
    }
}
