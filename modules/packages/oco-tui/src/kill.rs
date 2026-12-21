//! Kill one companion job's process tree, safely.
//!
//! The logic here is pure and injectable: [`ProcTable`] reads the process
//! table, [`Signaler`] sends signals, and the caller supplies the sleep and
//! the "mark the job record" step. Production wiring ([`LiveProcTable`],
//! [`LibcSignaler`]) lives at the bottom; unit tests use in-memory fakes.
//!
//! Safety rules, all enforced in this file:
//! * the target is captured once, at request time, into an immutable
//!   [`KillTarget`]; execution never looks at the job list again;
//! * identity (exists, start time, cmdline) is re-verified immediately before
//!   every signal, and any mismatch skips the signal;
//! * the TUI's own pid and process group are never signalled;
//! * pids <= 1 are never signalled.

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::time::Duration;

/// How long SIGTERM gets before escalating to SIGKILL.
pub const KILL_GRACE: Duration = Duration::from_secs(5);
/// Poll interval while waiting for the tree to exit.
pub const KILL_POLL: Duration = Duration::from_millis(100);
/// Extra wait after SIGKILL before declaring survivors.
pub const KILL_FINAL_WAIT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcStat {
    pub state: char,
    pub ppid: i32,
    pub pgid: i32,
    /// Field 22 of /proc/<pid>/stat, as the decimal string the companion records.
    pub start_time: String,
}

impl ProcStat {
    fn is_dead_state(&self) -> bool {
        matches!(self.state, 'Z' | 'X')
    }
}

/// Parse the contents of `/proc/<pid>/stat`. The comm field is parenthesised
/// and may itself contain spaces and parentheses, so split after the LAST ')'.
pub fn parse_stat(content: &str) -> Option<ProcStat> {
    let rparen = content.rfind(')')?;
    let fields: Vec<&str> = content.get(rparen + 1..)?.split_whitespace().collect();
    // fields[0]=state [1]=ppid [2]=pgrp ... [19]=starttime
    let start_time = fields.get(19)?;
    if start_time.is_empty() || !start_time.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(ProcStat {
        state: fields.first()?.chars().next()?,
        ppid: fields.get(1)?.parse().ok()?,
        pgid: fields.get(2)?.parse().ok()?,
        start_time: (*start_time).to_string(),
    })
}

pub trait ProcTable {
    fn list_pids(&self) -> Vec<i32>;
    fn stat(&self, pid: i32) -> Option<ProcStat>;
    /// NUL-separated argv joined with single spaces.
    fn cmdline(&self, pid: i32) -> Option<String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sig {
    Term,
    Kill,
}

pub trait Signaler {
    fn signal(&self, pid: i32, sig: Sig) -> io::Result<()>;
    fn signal_group(&self, pgid: i32, sig: Sig) -> io::Result<()>;
}

/// The TUI's own identity, never to be signalled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelfIdentity {
    pub pid: i32,
    pub pgid: i32,
}

/// Immutable description of the one process being killed, captured when `K`
/// is pressed. Execution acts on this and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KillTarget {
    pub job_id: String,
    pub status: String,
    pub workspace_path: String,
    pub pid: i32,
    pub pid_start_time: String,
    pub cmdline_snapshot: String,
}

pub fn is_terminal_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "completed" | "failed" | "cancelled" | "canceled"
    )
}

pub fn looks_like_companion(cmdline: &str) -> bool {
    cmdline.contains("opencode-companion")
}

fn short(s: &str) -> String {
    let mut out: String = s.chars().take(100).collect();
    if s.chars().count() > 100 {
        out.push_str("...");
    }
    out
}

/// Validate the request and snapshot the live process. Every refusal is an
/// `Err` with a user-facing message; the dialog never opens for them.
pub fn capture_target(
    table: &dyn ProcTable,
    own: &SelfIdentity,
    job_id: &str,
    status: &str,
    workspace_path: &str,
    pid: Option<i64>,
    recorded_start: Option<&str>,
) -> Result<KillTarget, String> {
    if is_terminal_status(status) {
        return Err(format!("Job {job_id} is already {status}; nothing to kill"));
    }
    let raw = pid.ok_or_else(|| format!("Job {job_id} has no pid recorded; cannot kill"))?;
    if raw <= 1 {
        return Err(format!("Job {job_id} has invalid pid {raw}; refusing"));
    }
    let pid = i32::try_from(raw).map_err(|_| format!("Job {job_id} has out-of-range pid {raw}"))?;
    if pid == own.pid {
        return Err(format!("Job {job_id} pid {pid} is this TUI; refusing"));
    }
    let live = table
        .stat(pid)
        .filter(|s| !s.is_dead_state())
        .ok_or_else(|| {
            format!("pid {pid} (job {job_id}) is not running; the record is stale and status will auto-heal it")
        })?;
    if let Some(rec) = recorded_start.filter(|s| !s.is_empty()) {
        if rec != live.start_time {
            return Err(format!(
                "pid {pid} was reused (recorded start {rec}, live {}); refusing to kill an unrelated process",
                live.start_time
            ));
        }
    }
    let cmdline = table
        .cmdline(pid)
        .filter(|c| !c.is_empty())
        .ok_or_else(|| format!("cannot read cmdline of pid {pid}; refusing"))?;
    if !looks_like_companion(&cmdline) {
        return Err(format!(
            "pid {pid} is not an opencode-companion process ({}); refusing",
            short(&cmdline)
        ));
    }
    Ok(KillTarget {
        job_id: job_id.to_string(),
        status: status.to_string(),
        workspace_path: workspace_path.to_string(),
        pid,
        pid_start_time: recorded_start
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(live.start_time),
        cmdline_snapshot: cmdline,
    })
}

/// Re-check, right now, that `target.pid` is still the process we captured.
pub fn verify_identity(table: &dyn ProcTable, target: &KillTarget) -> Result<(), String> {
    let pid = target.pid;
    let live = table
        .stat(pid)
        .filter(|s| !s.is_dead_state())
        .ok_or_else(|| format!("pid {pid} is no longer running"))?;
    if live.start_time != target.pid_start_time {
        return Err(format!(
            "pid {pid} start time changed (captured {}, now {}); it was reused",
            target.pid_start_time, live.start_time
        ));
    }
    let cmdline = table
        .cmdline(pid)
        .ok_or_else(|| format!("cannot read cmdline of pid {pid}"))?;
    if cmdline != target.cmdline_snapshot {
        return Err(format!(
            "pid {pid} cmdline changed (now: {})",
            short(&cmdline)
        ));
    }
    if !looks_like_companion(&cmdline) {
        return Err(format!("pid {pid} is not an opencode-companion process"));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub pid: i32,
    pub pgid: i32,
    pub start_time: String,
}

/// All descendants of `root` (not including it), found by walking ppid links.
/// Detached children are found because parentage, not process groups, is
/// followed. The TUI's own pid is excluded.
pub fn collect_descendants(table: &dyn ProcTable, root: i32, own: &SelfIdentity) -> Vec<Member> {
    let mut by_parent: HashMap<i32, Vec<(i32, ProcStat)>> = HashMap::new();
    for pid in table.list_pids() {
        if let Some(st) = table.stat(pid) {
            by_parent.entry(st.ppid).or_default().push((pid, st));
        }
    }
    let mut out = Vec::new();
    let mut seen: BTreeSet<i32> = BTreeSet::from([root]);
    let mut queue = vec![root];
    while let Some(cur) = queue.pop() {
        for (pid, st) in by_parent.get(&cur).into_iter().flatten() {
            if !seen.insert(*pid) {
                continue;
            }
            queue.push(*pid);
            if *pid == own.pid || *pid <= 1 {
                continue;
            }
            out.push(Member {
                pid: *pid,
                pgid: st.pgid,
                start_time: st.start_time.clone(),
            });
        }
    }
    out.sort_by_key(|m| m.pid);
    out
}

fn member_alive(table: &dyn ProcTable, m: &Member) -> bool {
    table
        .stat(m.pid)
        .is_some_and(|s| !s.is_dead_state() && s.start_time == m.start_time)
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct KillReport {
    /// Set when the root failed verification before anything was sent.
    pub refused: Option<String>,
    pub tree_size: usize,
    pub term_sent: Vec<i32>,
    pub kill_sent: Vec<i32>,
    pub skipped: Vec<String>,
    pub survivors: Vec<i32>,
    pub root_gone: bool,
}

/// Re-verify a member and signal it (and the group it leads, when that is not
/// our own). Returns whether the pid itself was signalled.
fn signal_member(
    table: &dyn ProcTable,
    signaler: &dyn Signaler,
    target: &KillTarget,
    m: &Member,
    own: &SelfIdentity,
    sig: Sig,
    skipped: &mut Vec<String>,
) -> bool {
    if m.pid <= 1 || m.pid == own.pid {
        skipped.push(format!("pid {} is protected", m.pid));
        return false;
    }
    if m.pid == target.pid {
        if let Err(e) = verify_identity(table, target) {
            skipped.push(e);
            return false;
        }
    }
    let Some(fresh) = table.stat(m.pid).filter(|s| !s.is_dead_state()) else {
        return false;
    };
    if fresh.start_time != m.start_time {
        skipped.push(format!(
            "pid {} start time changed ({} -> {}); not signalled",
            m.pid, m.start_time, fresh.start_time
        ));
        return false;
    }
    // The group signal can already have taken the pid down, so a NotFound on
    // the follow-up pid signal still counts as delivered.
    let mut delivered = false;
    if fresh.pgid == m.pid && m.pid != own.pgid && m.pid > 1 {
        match signaler.signal_group(m.pid, sig) {
            Ok(()) => delivered = true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => skipped.push(format!("group {}: {e}", m.pid)),
        }
    }
    match signaler.signal(m.pid, sig) {
        Ok(()) => true,
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                skipped.push(format!("pid {}: {e}", m.pid));
            }
            delivered
        }
    }
}

fn wait_until_gone(
    table: &dyn ProcTable,
    members: &[Member],
    limit: Duration,
    sleep: &dyn Fn(Duration),
) {
    let mut waited = Duration::ZERO;
    while members.iter().any(|m| member_alive(table, m)) && waited < limit {
        sleep(KILL_POLL);
        waited += KILL_POLL;
    }
}

/// Verify, SIGTERM the whole tree, wait up to `grace`, SIGKILL survivors whose
/// start time still matches. Blocking: call from a background thread.
pub fn kill_tree(
    table: &dyn ProcTable,
    signaler: &dyn Signaler,
    target: &KillTarget,
    own: &SelfIdentity,
    grace: Duration,
    sleep: &dyn Fn(Duration),
) -> KillReport {
    let mut report = KillReport::default();
    if let Err(e) = verify_identity(table, target) {
        report.refused = Some(e);
        return report;
    }
    let root = Member {
        pid: target.pid,
        pgid: table.stat(target.pid).map(|s| s.pgid).unwrap_or(target.pid),
        start_time: target.pid_start_time.clone(),
    };
    let mut members = vec![root.clone()];
    members.extend(collect_descendants(table, target.pid, own));
    report.tree_size = members.len();

    for m in &members {
        if signal_member(table, signaler, target, m, own, Sig::Term, &mut report.skipped) {
            report.term_sent.push(m.pid);
        }
    }
    wait_until_gone(table, &members, grace, sleep);

    // Pick up anything spawned during the grace period, then escalate.
    if member_alive(table, &root) {
        for extra in collect_descendants(table, target.pid, own) {
            if !members.iter().any(|m| m.pid == extra.pid && m.start_time == extra.start_time) {
                members.push(extra);
            }
        }
    }
    let alive: Vec<Member> = members
        .iter()
        .filter(|m| member_alive(table, m))
        .cloned()
        .collect();
    if !alive.is_empty() {
        for m in &alive {
            if signal_member(table, signaler, target, m, own, Sig::Kill, &mut report.skipped) {
                report.kill_sent.push(m.pid);
            }
        }
        wait_until_gone(table, &alive, KILL_FINAL_WAIT, sleep);
    }

    report.survivors = members
        .iter()
        .filter(|m| member_alive(table, m))
        .map(|m| m.pid)
        .collect();
    report.root_gone = !member_alive(table, &root);
    report
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Info,
    Error,
}

/// Result of one kill request, sent back to the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KillOutcome {
    pub job_id: String,
    pub severity: Severity,
    pub message: String,
}

fn pid_list(pids: &[i32]) -> String {
    pids.iter().map(i32::to_string).collect::<Vec<_>>().join(",")
}

/// Full kill flow: kill the tree, then record it via `mark` (the companion's
/// `mark-killed`). `mark` is only called once the worker itself is gone.
pub fn execute_kill(
    table: &dyn ProcTable,
    signaler: &dyn Signaler,
    target: &KillTarget,
    own: &SelfIdentity,
    grace: Duration,
    sleep: &dyn Fn(Duration),
    mark: &dyn Fn(&KillTarget) -> Result<String, String>,
) -> KillOutcome {
    let report = kill_tree(table, signaler, target, own, grace, sleep);
    let mk = |severity, message: String| KillOutcome {
        job_id: target.job_id.clone(),
        severity,
        message,
    };
    if let Some(why) = &report.refused {
        return mk(
            Severity::Error,
            format!("kill refused for job {}: {why}; nothing was signalled", target.job_id),
        );
    }
    let mut problems = Vec::new();
    if !report.root_gone {
        problems.push(format!("worker pid {} is still alive", target.pid));
    }
    if !report.survivors.is_empty() {
        problems.push(format!("survivors: {}", pid_list(&report.survivors)));
    }
    if !report.skipped.is_empty() {
        problems.push(format!("skipped: {}", report.skipped.join("; ")));
    }
    if !report.root_gone {
        return mk(
            Severity::Error,
            format!(
                "kill of job {} incomplete ({}); job record not updated",
                target.job_id,
                problems.join(" | ")
            ),
        );
    }
    let mark_result = mark(target);
    let escalated = if report.kill_sent.is_empty() { "" } else { ", SIGKILL needed" };
    match (problems.is_empty(), mark_result) {
        (true, Ok(note)) => mk(
            Severity::Info,
            format!(
                "killed job {} (pid {}, {} process(es){escalated}); {note}",
                target.job_id, target.pid, report.tree_size
            ),
        ),
        (true, Err(why)) => mk(
            Severity::Error,
            format!(
                "killed pid {}; job record not updated (companion too old?), auto-heal will mark it on next status [{}]",
                target.pid,
                short(&why)
            ),
        ),
        (false, Ok(note)) => mk(
            Severity::Error,
            format!(
                "partial kill of job {} (pid {}): {}; {note}",
                target.job_id,
                target.pid,
                problems.join(" | ")
            ),
        ),
        (false, Err(why)) => mk(
            Severity::Error,
            format!(
                "partial kill of job {} (pid {}): {}; job record not updated (companion too old?), auto-heal will mark it on next status [{}]",
                target.job_id,
                target.pid,
                problems.join(" | "),
                short(&why)
            ),
        ),
    }
}

// ---------------------------------------------------------------------------
// Production implementations
// ---------------------------------------------------------------------------

pub struct LiveProcTable;

impl ProcTable for LiveProcTable {
    fn list_pids(&self) -> Vec<i32> {
        std::fs::read_dir("/proc")
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn stat(&self, pid: i32) -> Option<ProcStat> {
        parse_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
    }

    fn cmdline(&self, pid: i32) -> Option<String> {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let text = String::from_utf8_lossy(&raw);
        Some(text.split('\0').filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" "))
    }
}

pub struct LibcSignaler;

impl LibcSignaler {
    fn raw(sig: Sig) -> libc::c_int {
        match sig {
            Sig::Term => libc::SIGTERM,
            Sig::Kill => libc::SIGKILL,
        }
    }

    fn send(target: i32, sig: Sig) -> io::Result<()> {
        // SAFETY: kill(2) takes plain integers and has no memory effects.
        if unsafe { libc::kill(target, Self::raw(sig)) } == 0 {
            Ok(())
        } else {
            let err = io::Error::last_os_error();
            // Rust does not map ESRCH to NotFound; callers rely on that kind
            // to treat "already exited" as success.
            if err.raw_os_error() == Some(libc::ESRCH) {
                Err(io::Error::from(io::ErrorKind::NotFound))
            } else {
                Err(err)
            }
        }
    }
}

impl Signaler for LibcSignaler {
    fn signal(&self, pid: i32, sig: Sig) -> io::Result<()> {
        if pid <= 1 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "refusing pid <= 1"));
        }
        Self::send(pid, sig)
    }

    fn signal_group(&self, pgid: i32, sig: Sig) -> io::Result<()> {
        if pgid <= 1 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "refusing pgid <= 1"));
        }
        Self::send(-pgid, sig)
    }
}

impl SelfIdentity {
    pub fn current() -> Self {
        // SAFETY: getpid/getpgid(0) take no pointers and cannot fail for self.
        unsafe {
            SelfIdentity {
                pid: libc::getpid(),
                pgid: libc::getpgid(0),
            }
        }
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;

    #[derive(Clone)]
    pub struct FakeProc {
        pub stat: ProcStat,
        pub cmdline: String,
        pub ignores_term: bool,
    }

    #[derive(Default)]
    pub struct FakeTable {
        pub procs: RefCell<BTreeMap<i32, FakeProc>>,
        pub log: RefCell<Vec<(i32, Sig, bool)>>,
    }

    impl ProcTable for FakeTable {
        fn list_pids(&self) -> Vec<i32> {
            self.procs.borrow().keys().copied().collect()
        }
        fn stat(&self, pid: i32) -> Option<ProcStat> {
            self.procs.borrow().get(&pid).map(|p| p.stat.clone())
        }
        fn cmdline(&self, pid: i32) -> Option<String> {
            self.procs.borrow().get(&pid).map(|p| p.cmdline.clone())
        }
    }

    impl FakeTable {
        pub fn add(&self, pid: i32, ppid: i32, pgid: i32, start: &str, cmd: &str, ignores_term: bool) {
            self.procs.borrow_mut().insert(
                pid,
                FakeProc {
                    stat: ProcStat {
                        state: 'S',
                        ppid,
                        pgid,
                        start_time: start.to_string(),
                    },
                    cmdline: cmd.to_string(),
                    ignores_term,
                },
            );
        }
        pub fn signals(&self) -> Vec<(i32, Sig, bool)> {
            self.log.borrow().clone()
        }
    }

    pub struct FakeSignaler(pub Rc<FakeTable>);

    impl FakeSignaler {
        fn apply(&self, pid: Option<i32>, pgid: Option<i32>, sig: Sig) {
            let mut procs = self.0.procs.borrow_mut();
            let doomed: Vec<i32> = procs
                .iter()
                .filter(|(p, v)| {
                    (pid == Some(**p) || pgid == Some(v.stat.pgid))
                        && (sig == Sig::Kill || !v.ignores_term)
                })
                .map(|(p, _)| *p)
                .collect();
            for p in doomed {
                procs.remove(&p);
            }
        }
    }

    impl Signaler for FakeSignaler {
        fn signal(&self, pid: i32, sig: Sig) -> io::Result<()> {
            self.0.log.borrow_mut().push((pid, sig, false));
            if !self.0.procs.borrow().contains_key(&pid) {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
            self.apply(Some(pid), None, sig);
            Ok(())
        }
        fn signal_group(&self, pgid: i32, sig: Sig) -> io::Result<()> {
            self.0.log.borrow_mut().push((pgid, sig, true));
            self.apply(None, Some(pgid), sig);
            Ok(())
        }
    }

}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use std::cell::RefCell;
    use std::io;
    use std::rc::Rc;

    const WORKER_CMD: &str = "node /x/opencode-companion.mjs task-worker --job-id task-1";
    const OWN: SelfIdentity = SelfIdentity { pid: 500, pgid: 500 };

    /// worker 1000 (group 1000) -> cli 1001 (own group 1001) -> sh 1002 (group 1001)
    /// -> sleep 1003 (group 1001); plus an unrelated bystander 2000.
    fn fixture() -> Rc<FakeTable> {
        let t = Rc::new(FakeTable::default());
        t.add(1000, 1, 1000, "111", WORKER_CMD, false);
        t.add(1001, 1000, 1001, "112", "agy --print", false);
        t.add(1002, 1001, 1001, "113", "sh -c foo", false);
        t.add(1003, 1002, 1001, "114", "sleep 60", false);
        t.add(2000, 1, 2000, "50", "vim", false);
        t
    }

    fn target() -> KillTarget {
        KillTarget {
            job_id: "task-1".into(),
            status: "running".into(),
            workspace_path: "/ws".into(),
            pid: 1000,
            pid_start_time: "111".into(),
            cmdline_snapshot: WORKER_CMD.into(),
        }
    }

    fn noop(_: Duration) {}

    #[test]
    fn parse_stat_handles_parens_and_spaces_in_comm() {
        let line = "42 (we ird) name) S 7 42 42 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 10 0";
        let st = parse_stat(line).unwrap();
        assert_eq!((st.state, st.ppid, st.pgid), ('S', 7, 42));
        assert_eq!(st.start_time, "987654");
        assert!(parse_stat("garbage").is_none());
    }

    #[test]
    fn capture_refusals() {
        let t = fixture();
        let cap = |status: &str, pid: Option<i64>, start: Option<&str>| {
            capture_target(&*t, &OWN, "task-1", status, "/ws", pid, start)
        };
        for st in ["completed", "failed", "cancelled"] {
            assert!(cap(st, Some(1000), None).unwrap_err().contains("already"));
        }
        assert!(cap("running", None, None).unwrap_err().contains("no pid"));
        assert!(cap("running", Some(1), None).unwrap_err().contains("invalid pid"));
        assert!(cap("running", Some(0), None).unwrap_err().contains("invalid pid"));
        assert!(cap("running", Some(-5), None).unwrap_err().contains("invalid pid"));
        assert!(cap("running", Some(500), None).unwrap_err().contains("this TUI"));
        assert!(cap("running", Some(9999), None).unwrap_err().contains("not running"));
        assert!(cap("running", Some(1000), Some("999")).unwrap_err().contains("reused"));
        assert!(cap("running", Some(2000), None).unwrap_err().contains("not an opencode-companion"));
        let ok = cap("queued", Some(1000), None).unwrap();
        assert_eq!(ok.pid_start_time, "111", "falls back to the live start time");
        assert_eq!(ok.cmdline_snapshot, WORKER_CMD);
        assert_eq!(cap("running", Some(1000), Some("111")).unwrap().pid_start_time, "111");
    }

    #[test]
    fn descendant_tree_follows_ppid_across_process_groups() {
        let t = fixture();
        let pids: Vec<i32> = collect_descendants(&*t, 1000, &OWN).iter().map(|m| m.pid).collect();
        assert_eq!(pids, vec![1001, 1002, 1003]);
        assert!(!pids.contains(&2000));
    }

    #[test]
    fn kills_whole_tree_with_term_only_when_everyone_obeys() {
        let t = fixture();
        let r = kill_tree(&*t, &FakeSignaler(t.clone()), &target(), &OWN, KILL_GRACE, &noop);
        assert_eq!(r.refused, None);
        assert!(r.root_gone && r.survivors.is_empty());
        assert!(r.kill_sent.is_empty(), "no escalation needed");
        assert_eq!(r.tree_size, 4);
        assert!(t.procs.borrow().contains_key(&2000), "bystander untouched");
        assert!(t.signals().iter().all(|(_, s, _)| *s == Sig::Term));
        // The CLI's own group (1001) was signalled as a group.
        assert!(t.signals().contains(&(1001, Sig::Term, true)));
    }

    #[test]
    fn identity_mismatch_refuses_without_any_signal() {
        for tweak in ["start", "cmdline", "notcompanion", "gone"] {
            let t = fixture();
            {
                let mut procs = t.procs.borrow_mut();
                let p = procs.get_mut(&1000).unwrap();
                match tweak {
                    "start" => p.stat.start_time = "999".into(),
                    "cmdline" => p.cmdline = format!("{WORKER_CMD} --extra"),
                    "notcompanion" => p.cmdline = "vim".into(),
                    _ => {
                        procs.remove(&1000);
                    }
                }
            }
            let mut tgt = target();
            if tweak == "notcompanion" {
                tgt.cmdline_snapshot = "vim".into();
            }
            let r = kill_tree(&*t, &FakeSignaler(t.clone()), &tgt, &OWN, KILL_GRACE, &noop);
            assert!(r.refused.is_some(), "{tweak} must refuse");
            assert!(t.signals().is_empty(), "{tweak} must not signal");
        }
    }

    #[test]
    fn never_signals_own_pid_or_group() {
        let t = fixture();
        // The TUI is (impossibly) a descendant leading its own group 1001.
        t.add(1001, 1000, 1001, "112", "oco-tui", false);
        let own = SelfIdentity { pid: 1001, pgid: 1001 };
        let r = kill_tree(&*t, &FakeSignaler(t.clone()), &target(), &own, KILL_GRACE, &noop);
        assert!(r.refused.is_none());
        assert!(t.signals().iter().all(|(p, _, _)| *p != 1001), "{:?}", t.signals());
        assert!(t.procs.borrow().contains_key(&1001));
    }

    #[test]
    fn never_signals_own_group_even_when_a_member_leads_it() {
        // The TUI sits in group 1001, which the CLI (pid 1001) leads. The CLI
        // pid may be signalled; the group, which contains the TUI, must not.
        let t = fixture();
        let own = SelfIdentity { pid: 500, pgid: 1001 };
        let r = kill_tree(&*t, &FakeSignaler(t.clone()), &target(), &own, KILL_GRACE, &noop);
        assert!(r.refused.is_none());
        assert!(
            t.signals().iter().all(|(p, _, grp)| !(*grp && *p == 1001)),
            "{:?}",
            t.signals()
        );
        assert!(t.signals().contains(&(1001, Sig::Term, false)));
    }

    #[test]
    fn escalation_only_sigkills_matching_start_time() {
        let t = fixture();
        // CLI and shell ignore SIGTERM.
        for pid in [1001, 1002] {
            t.procs.borrow_mut().get_mut(&pid).unwrap().ignores_term = true;
        }
        let t2 = t.clone();
        // While we wait out the grace period, pid 1002 dies and its pid is
        // reused by an unrelated process with a different start time.
        let swapped = RefCell::new(false);
        let sleep = move |_: Duration| {
            if !*swapped.borrow() {
                *swapped.borrow_mut() = true;
                t2.add(1002, 1, 1002, "9999", "innocent", false);
            }
        };
        let r = kill_tree(&*t, &FakeSignaler(t.clone()), &target(), &OWN, KILL_GRACE, &sleep);
        assert!(r.kill_sent.contains(&1001), "obstinate CLI gets SIGKILL");
        assert!(!r.kill_sent.contains(&1002), "reused pid must not get SIGKILL");
        assert!(t.procs.borrow().contains_key(&1002), "innocent process survives");
        assert!(!t.signals().iter().any(|(p, s, _)| *p == 1002 && *s == Sig::Kill));
        assert!(r.root_gone);
    }

    #[test]
    fn survivors_are_reported_when_sigkill_fails_to_land() {
        let t = fixture();
        t.add(1000, 1, 1000, "111", WORKER_CMD, true);
        struct Useless(Rc<FakeTable>);
        impl Signaler for Useless {
            fn signal(&self, pid: i32, sig: Sig) -> io::Result<()> {
                self.0.log.borrow_mut().push((pid, sig, false));
                Ok(())
            }
            fn signal_group(&self, _: i32, _: Sig) -> io::Result<()> {
                Ok(())
            }
        }
        let r = kill_tree(&*t, &Useless(t.clone()), &target(), &OWN, KILL_GRACE, &noop);
        assert!(!r.root_gone);
        assert!(r.survivors.contains(&1000));
    }

    fn mark_ok(_: &KillTarget) -> Result<String, String> {
        Ok("job record marked failed".into())
    }

    #[test]
    fn execute_kill_success_marks_record() {
        let t = fixture();
        let o = execute_kill(&*t, &FakeSignaler(t.clone()), &target(), &OWN, KILL_GRACE, &noop, &mark_ok);
        assert_eq!(o.severity, Severity::Info);
        assert!(o.message.contains("killed job task-1"), "{}", o.message);
    }

    #[test]
    fn execute_kill_refusal_does_not_mark_or_signal() {
        let t = fixture();
        t.procs.borrow_mut().get_mut(&1000).unwrap().stat.start_time = "7".into();
        let called = RefCell::new(false);
        let mark = |_: &KillTarget| {
            *called.borrow_mut() = true;
            Ok(String::new())
        };
        let o = execute_kill(&*t, &FakeSignaler(t.clone()), &target(), &OWN, KILL_GRACE, &noop, &mark);
        assert_eq!(o.severity, Severity::Error);
        assert!(o.message.contains("refused") && o.message.contains("nothing was signalled"));
        assert!(!*called.borrow());
        assert!(t.signals().is_empty());
    }

    #[test]
    fn execute_kill_old_companion_reports_stale_record() {
        let t = fixture();
        let mark = |_: &KillTarget| Err::<String, String>("Unknown subcommand: mark-killed".into());
        let o = execute_kill(&*t, &FakeSignaler(t.clone()), &target(), &OWN, KILL_GRACE, &noop, &mark);
        assert_eq!(o.severity, Severity::Error);
        assert!(o.message.starts_with("killed pid 1000; job record not updated (companion too old?), auto-heal will mark it on next status"));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod live_tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::Instant;

    fn mark_ok(_: &KillTarget) -> Result<String, String> {
        Ok("marked".into())
    }

    fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn alive(pid: i32) -> bool {
        LiveProcTable.stat(pid).is_some_and(|s| !s.is_dead_state())
    }

    /// Kills whatever is left on drop so a failing test never leaks processes.
    struct Guard {
        child: Option<Child>,
        pids: Vec<(i32, String)>,
        pgid: Option<i32>,
        dir: Option<std::path::PathBuf>,
    }

    impl Guard {
        fn new() -> Self {
            Guard { child: None, pids: Vec::new(), pgid: None, dir: None }
        }
        fn track(&mut self, pid: i32) {
            if let Some(s) = LiveProcTable.stat(pid) {
                self.pids.push((pid, s.start_time));
            }
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            for (pid, start) in &self.pids {
                // Only signal if it is still the process we recorded.
                if LiveProcTable.stat(*pid).is_some_and(|s| &s.start_time == start) {
                    // SAFETY: plain kill(2).
                    unsafe { libc::kill(*pid, libc::SIGKILL) };
                }
            }
            if let Some(c) = self.child.as_mut() {
                let _ = c.kill();
                if let Some(pg) = self.pgid {
                    // SAFETY: plain kill(2) on the group this test created.
                    unsafe { libc::kill(-pg, libc::SIGKILL) };
                }
                let _ = c.wait();
            }
            if let Some(d) = &self.dir {
                let _ = std::fs::remove_dir_all(d);
            }
        }
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("oco-tui-kill-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn run_tree_kill(tag: &str, ignore_term: bool) {
        let mut g = Guard::new();
        let dir = temp_dir(tag);
        g.dir = Some(dir.clone());
        let script = dir.join("opencode-companion-fake.sh");
        let trap = if ignore_term { "trap 'echo ignoring TERM' TERM\n" } else { "" };
        std::fs::write(
            &script,
            format!("{trap}setsid sleep 300 &\nsleep 300 &\nwhile true; do wait; done\n"),
        )
        .unwrap();
        let child = Command::new("bash")
            .arg(&script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("spawn bash");
        let root = child.id() as i32;
        g.pgid = Some(root);
        g.child = Some(child);
        g.track(root);

        // Wait for both sleeps: one in the root's group, one detached.
        let (near, far) = wait_for("fake worker tree", || {
            let mut kids = Vec::new();
            for pid in LiveProcTable.list_pids() {
                let Some(st) = LiveProcTable.stat(pid) else { continue };
                if st.ppid == root
                    && !st.is_dead_state()
                    && LiveProcTable.cmdline(pid).as_deref() == Some("sleep 300")
                {
                    kids.push((pid, st.pgid));
                }
            }
            let near = kids.iter().find(|k| k.1 == root)?.0;
            let far = kids.iter().find(|k| k.1 != root)?.0;
            Some((near, far))
        });
        g.track(near);
        g.track(far);

        let own = SelfIdentity::current();
        let root_stat = LiveProcTable.stat(root).unwrap();
        let target = capture_target(
            &LiveProcTable,
            &own,
            "task-live",
            "running",
            "/ws",
            Some(root as i64),
            Some(&root_stat.start_time),
        )
        .expect("capture_target");

        let outcome = execute_kill(
            &LiveProcTable,
            &LibcSignaler,
            &target,
            &own,
            Duration::from_millis(500),
            &std::thread::sleep,
            &mark_ok,
        );
        assert_eq!(outcome.severity, Severity::Info, "{}", outcome.message);
        if ignore_term {
            assert!(outcome.message.contains("SIGKILL needed"), "{}", outcome.message);
        }

        // Reap the root so it is not left as a zombie.
        if let Some(c) = g.child.as_mut() {
            wait_for("root reap", || c.try_wait().ok().flatten());
        }
        for pid in [root, near, far] {
            wait_for(&format!("pid {pid} to be gone"), || (!alive(pid)).then_some(()));
        }
        assert!(alive(own.pid), "the test process must survive");
    }

    #[test]
    fn real_tree_dies_on_sigterm() {
        run_tree_kill("plain", false);
    }

    #[test]
    fn real_tree_dies_via_sigkill_escalation() {
        run_tree_kill("trap", true);
    }

    #[test]
    fn non_companion_process_is_refused_and_untouched() {
        let mut g = Guard::new();
        let child = Command::new("sleep")
            .arg("300")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let pid = child.id() as i32;
        g.child = Some(child);
        g.track(pid);
        let own = SelfIdentity::current();
        wait_for("sleep to exec", || (LiveProcTable.cmdline(pid).as_deref() == Some("sleep 300")).then_some(()));
        let start = LiveProcTable.stat(pid).unwrap().start_time;
        let err = capture_target(&LiveProcTable, &own, "j", "running", "/ws", Some(pid as i64), Some(&start))
            .expect_err("must refuse");
        assert!(err.contains("not an opencode-companion"), "{err}");
        assert!(alive(pid));
        // g's drop kills and reaps it.
    }

    #[test]
    fn libc_signaler_maps_esrch_to_not_found() {
        let mut child = Command::new("true").spawn().expect("spawn true");
        let pid = child.id() as i32;
        child.wait().unwrap();
        for r in [
            LibcSignaler.signal(pid, Sig::Term),
            LibcSignaler.signal_group(pid, Sig::Kill),
        ] {
            assert_eq!(r.expect_err("pid is gone").kind(), io::ErrorKind::NotFound);
        }
    }
}
