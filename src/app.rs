//! Application state and the tick/event loop.

use crate::attribute::{agent_root, splash_server};
use crate::classify::classify_with;
use crate::collect::gpu::{GpuCollector, GpuSample, default_gpu_collector};
use crate::collect::splash::{SplashStats, probe as probe_splash};
use crate::collect::system::SystemCollector;
use crate::model::{
    Activity, Agent, AgentKind, AgentState, Event, EventKind, ResourceSample, SubAgent, SubSource,
};
use crate::session::{newest_jsonl_mtime, session_active, session_cost_usd};
use crate::socket::{EventServer, socket_path};
use crate::subagent::transcript_dir;
use crate::ui;
use anyhow::Result;
use crossterm::event::{self, Event as CEvent, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::collections::{HashMap, HashSet};
use std::io::stdout;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// Aggregate counts and totals shown in the summary strip.
#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub working: usize,
    pub idle: usize,
    pub stuck: usize,
    pub runaway_crashed: usize,
    pub total_cpu: f32,
    pub total_gpu: f32,
    pub used_mem: u64,
    pub total_mem: u64,
}

/// Column the agents table is sorted by; cycled with `s`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortKey {
    #[default]
    Gpu,
    Cpu,
    Mem,
    Cost,
    Name,
}

impl SortKey {
    /// The next key in the cycle.
    pub fn next(self) -> Self {
        match self {
            SortKey::Gpu => SortKey::Cpu,
            SortKey::Cpu => SortKey::Mem,
            SortKey::Mem => SortKey::Cost,
            SortKey::Cost => SortKey::Name,
            SortKey::Name => SortKey::Gpu,
        }
    }

    /// Short label for the footer.
    pub fn label(self) -> &'static str {
        match self {
            SortKey::Gpu => "gpu",
            SortKey::Cpu => "cpu",
            SortKey::Mem => "mem",
            SortKey::Cost => "cost",
            SortKey::Name => "name",
        }
    }
}

/// Cost of `gpu_secs` seconds of GPU time at `rate_per_hour` dollars/hour.
pub fn cost_for(gpu_secs: u64, rate_per_hour: f64) -> f64 {
    gpu_secs as f64 / 3600.0 * rate_per_hour
}

/// Sort agents in place by the given key (descending for metrics, A-Z for name).
pub fn sort_agents(agents: &mut [Agent], key: SortKey) {
    use std::cmp::Ordering;
    let is_unassigned = |x: &Agent| x.id == "unassigned";
    agents.sort_by(|a, b| {
        // The catch-all bucket always sorts last so real agents stay on top.
        is_unassigned(a)
            .cmp(&is_unassigned(b))
            .then_with(|| match key {
                SortKey::Gpu => b.gpu_pct.partial_cmp(&a.gpu_pct).unwrap_or(Ordering::Equal),
                SortKey::Cpu => b.cpu_pct.partial_cmp(&a.cpu_pct).unwrap_or(Ordering::Equal),
                SortKey::Mem => b.mem_bytes.cmp(&a.mem_bytes),
                SortKey::Cost => b
                    .cost_usd
                    .partial_cmp(&a.cost_usd)
                    .unwrap_or(Ordering::Equal),
                SortKey::Name => a.id.cmp(&b.id),
            })
    });
}

/// Top-level application state.
pub struct App {
    /// Filtered, sorted view shown in the table and used for selection.
    pub agents: Vec<Agent>,
    /// Full unfiltered agent set (summary and events are computed over this).
    pub all_agents: Vec<Agent>,
    pub selected: usize,
    pub quit: bool,
    pub summary: Summary,
    pub sort: SortKey,
    pub filter: String,
    pub filtering: bool,
    /// Whether the catch-all `unassigned` row is shown (off by default).
    pub show_unassigned: bool,
    /// Latest per-process samples from the system collector.
    pub samples: Vec<ResourceSample>,
    /// Latest per-device GPU samples.
    pub gpus: Vec<GpuSample>,
    /// Latest per-core CPU utilization (0-100).
    pub cpu_cores: Vec<f32>,
    /// System load average over 1 / 5 / 15 minutes.
    pub cpu_load: (f64, f64, f64),
    /// Rolling system-wide CPU history for the sparkline (oldest first, max 60).
    pub cpu_history: Vec<f32>,
    /// Seconds per tick (from `--interval`).
    pub interval: u64,
    /// GPU cost rate in dollars per hour (from `--gpu-hourly`).
    pub rate_per_hour: f64,
    /// True when the GPU backend reports per-process GPU/VRAM numbers.
    pub gpu_per_pid: bool,
    /// Last session cost read per cwd, with the newest transcript mtime it was
    /// read at; re-read only when that mtime changes.
    cost_cache: HashMap<String, (SystemTime, f64)>,
    gpu: Box<dyn GpuCollector>,
    system: SystemCollector,
    /// Event broadcaster; None in tests and until `run` starts it.
    pub server: Option<EventServer>,
    tick_count: u64,
}

impl App {
    pub fn new() -> Self {
        let gpu = default_gpu_collector();
        let gpu_per_pid = gpu.per_pid_supported();
        Self {
            agents: Vec::new(),
            all_agents: Vec::new(),
            selected: 0,
            quit: false,
            summary: Summary::default(),
            sort: SortKey::default(),
            filter: String::new(),
            filtering: false,
            show_unassigned: false,
            samples: Vec::new(),
            gpus: Vec::new(),
            cpu_cores: Vec::new(),
            cpu_load: (0.0, 0.0, 0.0),
            cpu_history: Vec::new(),
            interval: 1,
            rate_per_hour: 0.0,
            gpu_per_pid,
            cost_cache: HashMap::new(),
            gpu,
            system: SystemCollector::new(),
            server: None,
            tick_count: 0,
        }
    }

    /// Name of the live GPU backend (`nvml`, `macos`, `windows`, `mock`).
    pub fn gpu_backend(&self) -> &str {
        self.gpu.name()
    }

    /// True when the GPU numbers on screen are synthetic rather than read from
    /// real hardware, so the UI is able to say so instead of silently lying.
    pub fn gpu_is_synthetic(&self) -> bool {
        self.gpu_backend() == "mock"
    }

    /// Rebuild the visible `agents` from `all_agents` applying the current
    /// filter and sort. Cheap; called on tick and on key changes.
    fn refresh_view(&mut self) {
        // With no real agents (a machine not running any agent CLI), fall back to
        // showing the process list so the table is never mysteriously empty.
        let has_agents = self.all_agents.iter().any(|a| a.id != "unassigned");
        let show_all = self.show_unassigned || !has_agents;
        let f = self.filter.to_lowercase();
        let mut v: Vec<Agent> = self
            .all_agents
            .iter()
            .filter(|a| show_all || a.id != "unassigned")
            .filter(|a| f.is_empty() || a.id.to_lowercase().contains(&f))
            .cloned()
            .collect();
        sort_agents(&mut v, self.sort);
        self.agents = v;
        if !self.agents.is_empty() && self.selected >= self.agents.len() {
            self.selected = self.agents.len() - 1;
        }
    }

    /// Enrich agents with transcript (Tier 2) and socket-reported (Tier 3) subagents.
    fn attach_subagents(&mut self) {
        let reported = self
            .server
            .as_ref()
            .map(|s| s.reported_subagents())
            .unwrap_or_default();
        for a in &mut self.all_agents {
            if a.kind == AgentKind::Coding
                && let Some(cwd) = a.cwd.clone()
            {
                a.subagents
                    .extend(crate::subagent::subagents_from_transcript(&cwd));
            }
            if let Some(subs) = reported.get(&a.id) {
                a.subagents.extend(subs.iter().cloned());
            }
        }
    }

    /// Diff the previous and current full agent sets and broadcast events.
    fn emit_events_over(&self, prev: &[Agent]) {
        let Some(server) = &self.server else {
            return;
        };
        let prev_states: HashMap<&str, AgentState> =
            prev.iter().map(|a| (a.id.as_str(), a.state)).collect();
        for a in &self.all_agents {
            match prev_states.get(a.id.as_str()) {
                None => server.broadcast(&Event {
                    kind: EventKind::Started,
                    agent_id: a.id.clone(),
                    from: None,
                    to: a.state,
                    ts_secs: self.tick_count,
                }),
                Some(&ps) if ps != a.state => server.broadcast(&Event {
                    kind: EventKind::StateChanged,
                    agent_id: a.id.clone(),
                    from: Some(ps),
                    to: a.state,
                    ts_secs: self.tick_count,
                }),
                _ => {}
            }
        }
        let now_ids: HashSet<&str> = self.all_agents.iter().map(|a| a.id.as_str()).collect();
        for p in prev {
            if !now_ids.contains(p.id.as_str()) {
                server.broadcast(&Event {
                    kind: EventKind::Exited,
                    agent_id: p.id.clone(),
                    from: Some(p.state),
                    to: AgentState::Crashed,
                    ts_secs: self.tick_count,
                });
            }
        }
    }

    /// Advance one tick: sample real processes and the GPU, fold into agents,
    /// classify, and recompute the summary.
    pub fn tick(&mut self) {
        self.tick_count = self.tick_count.wrapping_add(1);

        let gpu_samples = self.gpu.sample();

        // Demo mode: curated mock agents instead of the real process table.
        if crate::demo::enabled() {
            let prev = std::mem::take(&mut self.all_agents);
            self.all_agents = crate::demo::demo_agents(self.tick_count, &prev);
            for a in &mut self.all_agents {
                a.gpu_known = true;
            }
            self.summary = summarize(
                &self.all_agents,
                crate::demo::DEMO_CPU,
                (crate::demo::DEMO_USED_MEM, crate::demo::DEMO_TOTAL_MEM),
                &gpu_samples,
            );
            self.emit_events_over(&prev);
            self.gpus = gpu_samples;
            self.cpu_cores = crate::demo::demo_cpu_cores(self.tick_count);
            self.cpu_load = (2.3, 1.8, 1.5);
            self.cpu_history.push(self.summary.total_cpu);
            if self.cpu_history.len() > 60 {
                self.cpu_history.remove(0);
            }
            self.refresh_view();
            return;
        }

        let mut samples = self.system.sample();

        // Merge any per-pid GPU data (real backends) into the process samples.
        let mut vram_by_pid: HashMap<u32, (u64, f32)> = HashMap::new();
        for g in &gpu_samples {
            for (pid, vram, util) in &g.per_pid {
                let e = vram_by_pid.entry(*pid).or_insert((0, 0.0));
                e.0 += *vram;
                e.1 = e.1.max(*util);
            }
        }
        for s in samples.iter_mut() {
            if let Some((vram, util)) = vram_by_pid.get(&s.pid) {
                s.vram_bytes = *vram;
                s.gpu_pct = *util;
            }
        }

        // Probe each distinct Splash port once per tick, not once per agent.
        let mut splash_stats: HashMap<u16, SplashStats> = HashMap::new();
        let mut probed: HashSet<u16> = HashSet::new();
        for s in &samples {
            if let Some(srv) = splash_server(&s.cmd)
                && probed.insert(srv.port)
                && let Some(stats) = probe_splash(srv.port)
            {
                splash_stats.insert(srv.port, stats);
            }
        }

        // Outside evidence of activity: a busy (or idle) model server, or a
        // fresh transcript for a coding session.
        let activity = |a: &Agent| -> Activity {
            if let Some(srv) = splash_server(&a.task) {
                return match splash_stats.get(&srv.port) {
                    Some(stats) if stats.busy() => Activity::Active,
                    Some(_) => Activity::Quiet,
                    None => Activity::Unknown,
                };
            }
            if a.kind == AgentKind::Coding {
                if let Some(cwd) = &a.cwd {
                    return if session_active(cwd, SystemTime::now()) {
                        Activity::Active
                    } else {
                        Activity::Quiet
                    };
                }
            }
            Activity::Unknown
        };

        let prev = std::mem::take(&mut self.all_agents);
        self.all_agents = build_agents_with(
            &samples,
            &prev,
            self.interval,
            self.rate_per_hour,
            &activity,
        );
        self.attach_subagents();
        for a in &mut self.all_agents {
            a.gpu_known = self.gpu_per_pid;
        }
        // Splash agents: real server numbers; GPU util is the highest reading
        // of this tick's samples while the server is busy.
        let busy_gpu = gpu_samples
            .iter()
            .map(|g| g.util_pct)
            .fold(0.0f32, f32::max);
        for a in &mut self.all_agents {
            let Some(srv) = splash_server(&a.task) else {
                continue;
            };
            let Some(stats) = splash_stats.get(&srv.port).cloned() else {
                continue;
            };
            a.gpu_known = true;
            a.gpu_pct = if stats.busy() { busy_gpu } else { 0.0 };
            a.task = format!(
                "{} · {} active · {} waiting · {:.0} tok/s",
                srv.model,
                stats.in_flight(),
                stats.waiting,
                stats.decode_tps
            );
            a.local_model = Some(stats);
        }
        // Session cost from the newest transcript, re-read only when it changed.
        for a in &mut self.all_agents {
            if a.kind != AgentKind::Coding {
                continue;
            }
            let Some(cwd) = a.cwd.clone() else {
                continue;
            };
            let Some(mtime) = transcript_dir(&cwd).and_then(|dir| newest_jsonl_mtime(&dir)) else {
                continue;
            };
            let stale = match self.cost_cache.get(&cwd) {
                Some((cached, _)) => *cached != mtime,
                None => true,
            };
            if stale && let Some(cost) = session_cost_usd(&cwd) {
                self.cost_cache.insert(cwd.clone(), (mtime, cost));
            }
            if let Some((_, cost)) = self.cost_cache.get(&cwd) {
                a.cost_usd = *cost;
            }
        }
        self.summary = summarize(
            &self.all_agents,
            self.system.total_cpu_pct(),
            self.system.total_mem(),
            &gpu_samples,
        );
        self.emit_events_over(&prev);
        self.samples = samples;
        self.gpus = gpu_samples;
        self.cpu_cores = self.system.cpu_cores();
        self.cpu_load = self.system.load_average();
        self.cpu_history.push(self.summary.total_cpu);
        if self.cpu_history.len() > 60 {
            self.cpu_history.remove(0);
        }
        self.refresh_view();
    }

    /// Handle one key press.
    pub fn on_key(&mut self, key: KeyCode) {
        if self.filtering {
            match key {
                KeyCode::Char(c) => {
                    self.filter.push(c);
                    self.refresh_view();
                }
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.refresh_view();
                }
                KeyCode::Enter | KeyCode::Esc => self.filtering = false,
                _ => {}
            }
            return;
        }
        match key {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('s') => {
                self.sort = self.sort.next();
                self.refresh_view();
            }
            KeyCode::Char('a') => {
                self.show_unassigned = !self.show_unassigned;
                self.refresh_view();
            }
            KeyCode::Char('/') => {
                self.filtering = true;
                self.filter.clear();
                self.refresh_view();
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.selected + 1 < self.agents.len() {
                    self.selected += 1;
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
            }
            _ => {}
        }
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

/// A short session label for a root: the working-directory basename, or the pid.
///
/// Splits on both separators so a Windows cwd (`C:\Users\me\proj`) yields
/// `proj` rather than the whole path.
fn session_label(sample: &ResourceSample) -> String {
    sample
        .cwd
        .as_deref()
        .and_then(|c| c.rsplit(['/', '\\']).find(|s| !s.is_empty()))
        .map(|s| s.to_string())
        .unwrap_or_else(|| sample.pid.to_string())
}

/// The nearest agent root that is a strict ancestor of `pid`, if any.
fn find_parent_root(
    pid: u32,
    by_pid: &HashMap<u32, ResourceSample>,
    roots: &HashMap<u32, (AgentKind, String)>,
) -> Option<u32> {
    let ppid = by_pid.get(&pid)?.ppid;
    find_root(ppid, by_pid, roots)
}

/// Walk `start` and its ancestors; return the pid of the nearest agent root.
fn find_root(
    start: u32,
    by_pid: &HashMap<u32, ResourceSample>,
    roots: &HashMap<u32, (AgentKind, String)>,
) -> Option<u32> {
    let mut cur = start;
    let mut hops = 0;
    loop {
        if roots.contains_key(&cur) {
            return Some(cur);
        }
        match by_pid.get(&cur) {
            Some(s) if s.ppid != 0 && s.ppid != cur && hops < 64 => {
                cur = s.ppid;
                hops += 1;
            }
            _ => return None,
        }
    }
}

/// Fold per-process samples into agents grouped by attribution, classify each
/// against its previous snapshot, and sort by GPU usage descending.
pub fn build_agents(
    samples: &[ResourceSample],
    prev: &[Agent],
    tick_secs: u64,
    rate_per_hour: f64,
) -> Vec<Agent> {
    build_agents_with(samples, prev, tick_secs, rate_per_hour, &|_| {
        Activity::Unknown
    })
}

/// `build_agents` with an outside `activity` hint per agent, fed to
/// [`classify_with`] instead of the CPU/GPU-only default.
pub fn build_agents_with(
    samples: &[ResourceSample],
    prev: &[Agent],
    tick_secs: u64,
    rate_per_hour: f64,
    activity: &dyn Fn(&Agent) -> Activity,
) -> Vec<Agent> {
    let by_pid: HashMap<u32, ResourceSample> = samples.iter().map(|s| (s.pid, s.clone())).collect();
    let prev_by_id: HashMap<&str, &Agent> = prev.iter().map(|a| (a.id.as_str(), a)).collect();

    // Pass 1: find agent roots (a process that is itself an agent CLI).
    let mut roots: HashMap<u32, (AgentKind, String)> = HashMap::new();
    for s in samples {
        if let Some((kind, tool)) = agent_root(s, s.agent_tag.as_deref()) {
            roots.insert(s.pid, (kind, tool));
        }
    }

    // Add a session discriminator only when a tool has more than one root, so a
    // lone service stays `ollama` while parallel sessions become `claude:proj`.
    let mut tool_counts: HashMap<&str, usize> = HashMap::new();
    for (_, tool) in roots.values() {
        *tool_counts.entry(tool.as_str()).or_insert(0) += 1;
    }
    let root_id: HashMap<u32, String> = roots
        .iter()
        .map(|(pid, (_, tool))| {
            let id = if tool_counts.get(tool.as_str()).copied().unwrap_or(0) > 1 {
                let label = by_pid.get(pid).map(session_label).unwrap_or_default();
                format!("{tool}:{label}")
            } else {
                tool.clone()
            };
            (*pid, id)
        })
        .collect();

    // Pass 2: group every process under its owning root, else "unassigned".
    let mut groups: HashMap<String, Agent> = HashMap::new();
    for s in samples {
        let (id, kind) = match find_root(s.pid, &by_pid, &roots) {
            Some(rp) => (root_id[&rp].clone(), roots[&rp].0),
            None => ("unassigned".to_string(), AgentKind::Unknown),
        };
        let is_root = roots.contains_key(&s.pid);
        let entry = groups.entry(id.clone()).or_insert_with(|| Agent {
            id,
            kind,
            ..Default::default()
        });
        entry.pids.push(s.pid);
        entry.cpu_pct += s.cpu_pct;
        entry.mem_bytes += s.rss_bytes;
        entry.vram_bytes += s.vram_bytes;
        entry.gpu_pct = entry.gpu_pct.max(s.gpu_pct);
        // Prefer the root process's command line and working directory.
        if is_root || entry.task.is_empty() {
            entry.task = s.cmd.clone();
        }
        if is_root {
            entry.cwd = s.cwd.clone();
        }
    }

    let mut out: Vec<Agent> = groups
        .into_values()
        .map(|mut a| {
            let prev_agent = prev_by_id.get(a.id.as_str()).copied();
            let held = prev_agent.map(|p| p.since_secs).unwrap_or(0);
            let new_state = classify_with(prev_agent, &a, held, activity(&a));
            a.since_secs = match prev_agent {
                Some(p) if p.state == new_state => p.since_secs + tick_secs,
                _ => 0,
            };
            a.state = new_state;
            let prev_cost = prev_agent.map(|p| p.cost_usd).unwrap_or(0.0);
            a.cost_usd = prev_cost
                + if a.gpu_pct > 5.0 {
                    cost_for(tick_secs, rate_per_hour)
                } else {
                    0.0
                };
            if let Some(p) = prev_agent {
                a.history = p.history.clone();
            }
            a.history.push(a.gpu_pct);
            if a.history.len() > 60 {
                a.history.remove(0);
            }
            a
        })
        .collect();

    // Tier 1: nest child agent-root agents under their parent root.
    let parent_of: HashMap<u32, u32> = roots
        .keys()
        .filter_map(|&pid| find_parent_root(pid, &by_pid, &roots).map(|pr| (pid, pr)))
        .collect();
    if !parent_of.is_empty() {
        let mut by_id: HashMap<String, Agent> = out.drain(..).map(|a| (a.id.clone(), a)).collect();
        for (child_pid, parent_pid) in &parent_of {
            let (Some(cid), Some(pid_id)) = (
                root_id.get(child_pid).cloned(),
                root_id.get(parent_pid).cloned(),
            ) else {
                continue;
            };
            if cid == pid_id {
                continue;
            }
            if let Some(child) = by_id.remove(&cid) {
                if let Some(parent) = by_id.get_mut(&pid_id) {
                    parent.subagents.push(SubAgent {
                        name: child.id.clone(),
                        state: child.state,
                        source: SubSource::Process,
                        cpu_pct: child.cpu_pct,
                        mem_bytes: child.mem_bytes,
                        task: child.task.clone(),
                    });
                    parent.cpu_pct += child.cpu_pct;
                    parent.mem_bytes += child.mem_bytes;
                    parent.gpu_pct = parent.gpu_pct.max(child.gpu_pct);
                    parent.pids.extend(child.pids);
                } else {
                    by_id.insert(cid, child);
                }
            }
        }
        out = by_id.into_values().collect();
    }

    sort_agents(&mut out, SortKey::Gpu);
    out
}

/// Compute the aggregate summary from the agent list and system totals.
pub fn summarize(agents: &[Agent], cpu: f32, mem: (u64, u64), gpus: &[GpuSample]) -> Summary {
    let mut s = Summary {
        total_cpu: cpu,
        used_mem: mem.0,
        total_mem: mem.1,
        ..Default::default()
    };
    for a in agents {
        if a.id == "unassigned" {
            continue;
        }
        match a.state {
            AgentState::Working => s.working += 1,
            AgentState::Idle => s.idle += 1,
            AgentState::Stuck => s.stuck += 1,
            AgentState::Runaway | AgentState::Crashed => s.runaway_crashed += 1,
        }
    }
    if !gpus.is_empty() {
        s.total_gpu = gpus.iter().map(|g| g.util_pct).sum::<f32>() / gpus.len() as f32;
    }
    s
}

/// Put the terminal back into a usable state.
///
/// Safe to call more than once and from a panic hook, so every step ignores
/// its error rather than unwinding a second time.
fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
}

/// Set by the SIGTERM/SIGHUP handler so the loop exits through its normal
/// path, restoring the terminal and dropping the socket server.
static TERMINATE: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_terminate(_sig: i32) {
    // Storing to an atomic is async-signal-safe; the loop does the real work.
    TERMINATE.store(true, Ordering::SeqCst);
}

/// Ask for a clean shutdown on SIGTERM/SIGHUP instead of dying mid-frame and
/// leaving raw mode on plus a stale socket behind.
#[cfg(unix)]
fn install_signal_handlers() {
    unsafe {
        libc::signal(
            libc::SIGTERM,
            on_terminate as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGHUP,
            on_terminate as *const () as libc::sighandler_t,
        );
    }
}

#[cfg(not(unix))]
fn install_signal_handlers() {}

/// Run the terminal UI loop until the user quits. Restores the terminal on exit.
pub fn run(interval_secs: u64, rate_per_hour: f64) -> Result<()> {
    // Installed before any terminal mode changes, so a failure or panic during
    // setup still hands the user back a working shell.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        prev_hook(info);
    }));
    install_signal_handlers();

    let setup = || -> Result<Terminal<CrosstermBackend<std::io::Stdout>>> {
        enable_raw_mode()?;
        let mut out = stdout();
        execute!(out, EnterAlternateScreen)?;
        Ok(Terminal::new(CrosstermBackend::new(out))?)
    };
    let mut terminal = match setup() {
        Ok(t) => t,
        Err(e) => {
            restore_terminal();
            return Err(e);
        }
    };
    let mut app = App::new();
    app.interval = interval_secs.max(1);
    app.rate_per_hour = rate_per_hour;
    app.server = EventServer::start(socket_path()).ok();
    app.tick();

    let tick_rate = Duration::from_secs(app.interval);
    let mut last_tick = Instant::now();

    let res = (|| -> Result<()> {
        loop {
            terminal.draw(|f| ui::render(f, &app))?;
            let timeout = tick_rate.saturating_sub(last_tick.elapsed());
            if event::poll(timeout)?
                && let CEvent::Key(k) = event::read()?
                && k.kind == KeyEventKind::Press
            {
                // Raw mode suppresses ISIG, so Ctrl+C arrives as a plain `c`
                // keypress. Without this the user cannot interrupt at all, and
                // in filter mode it would type a literal "c".
                if k.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(k.code, KeyCode::Char('c') | KeyCode::Char('C'))
                {
                    app.quit = true;
                } else {
                    app.on_key(k.code);
                }
            }
            if last_tick.elapsed() >= tick_rate {
                app.tick();
                last_tick = Instant::now();
            }
            if app.quit || TERMINATE.load(Ordering::SeqCst) {
                break;
            }
        }
        Ok(())
    })();

    restore_terminal();
    res
}

/// Print the attributed agents once and exit (the `agdog agents` command).
/// Useful for checking attribution without entering the TUI.
pub fn dump_agents() -> Result<()> {
    let mut app = App::new();
    app.tick();
    std::thread::sleep(Duration::from_millis(500));
    app.tick();
    println!(
        "{:<26} {:<7} {:<8} {:>4} {:>5} {:>6} {:>8}  task",
        "AGENT", "KIND", "STATE", "PROC", "GPU%", "CPU%", "MEM"
    );
    for a in &app.all_agents {
        println!(
            "{:<26} {:<7} {:<8} {:>4} {:>5} {:>5.0}% {:>7.1}G  {}",
            a.id,
            format!("{:?}", a.kind).to_lowercase(),
            format!("{:?}", a.state).to_lowercase(),
            a.pids.len(),
            crate::ui::agents::gpu_cell(a),
            a.cpu_pct,
            a.mem_bytes as f64 / 1e9,
            a.task.chars().take(60).collect::<String>(),
        );
        for s in &a.subagents {
            println!(
                "  ↳ {:<22} {:<7} {:<8} {:>4} {:>5} {:>5} {:>7}  [{}]",
                s.name,
                "sub",
                format!("{:?}", s.state).to_lowercase(),
                "",
                "",
                "",
                "",
                format!("{:?}", s.source).to_lowercase(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q_sets_quit() {
        let mut app = App::new();
        app.on_key(KeyCode::Char('q'));
        assert!(app.quit);
    }

    #[test]
    fn tick_collects_real_process_samples() {
        let mut app = App::new();
        app.tick();
        assert!(!app.samples.is_empty());
        assert!(app.samples.iter().any(|s| s.pid == std::process::id()));
    }

    #[test]
    fn tick_builds_agents_and_summary() {
        let mut app = App::new();
        app.tick();
        // `all_agents` always has at least the `unassigned` bucket; the filtered
        // `agents` view can be empty on a host with no agent CLIs (e.g. CI).
        assert!(!app.all_agents.is_empty());
        assert!(app.summary.total_mem > 0);
    }

    /// Seed `all_agents` directly so filtering tests do not depend on whether
    /// the host running them happens to have agent CLIs alive (CI does not).
    fn app_with_agents(ids: &[&str]) -> App {
        let mut app = App::new();
        app.all_agents = ids
            .iter()
            .map(|id| Agent {
                id: (*id).to_string(),
                ..Default::default()
            })
            .collect();
        app.refresh_view();
        app
    }

    #[test]
    fn others_hidden_by_default_and_toggle_with_a() {
        let mut app = app_with_agents(&["claude:proj", "unassigned"]);
        assert!(!app.show_unassigned);
        assert!(app.agents.iter().all(|a| a.id != "unassigned"));
        app.on_key(KeyCode::Char('a'));
        assert!(app.show_unassigned);
        assert!(app.agents.iter().any(|a| a.id == "unassigned"));
        // j/k must never panic regardless of how many agents are visible.
        app.on_key(KeyCode::Char('j'));
        app.on_key(KeyCode::Char('k'));
    }

    #[test]
    fn unassigned_shows_when_no_real_agents_exist() {
        // The agent-less host fallback: rather than an empty table, show the
        // process list even though `show_unassigned` is still false.
        let app = app_with_agents(&["unassigned"]);
        assert!(!app.show_unassigned);
        assert!(app.agents.iter().any(|a| a.id == "unassigned"));
    }

    #[test]
    fn session_label_uses_basename_on_both_separators() {
        let with_cwd = |cwd: Option<&str>| ResourceSample {
            pid: 42,
            cwd: cwd.map(|c| c.to_string()),
            ..Default::default()
        };
        assert_eq!(session_label(&with_cwd(Some("/Users/me/proj"))), "proj");
        assert_eq!(session_label(&with_cwd(Some("/Users/me/proj/"))), "proj");
        assert_eq!(session_label(&with_cwd(Some(r"C:\Users\me\proj"))), "proj");
        // No cwd falls back to the pid.
        assert_eq!(session_label(&with_cwd(None)), "42");
    }

    #[test]
    fn cost_for_scales_with_time_and_rate() {
        assert!((cost_for(3600, 2.0) - 2.0).abs() < 1e-9);
        assert!((cost_for(1800, 2.0) - 1.0).abs() < 1e-9);
        assert_eq!(cost_for(1000, 0.0), 0.0);
    }

    #[test]
    fn sort_agents_orders_by_key() {
        let mut v = vec![
            Agent {
                id: "b".into(),
                cpu_pct: 10.0,
                gpu_pct: 5.0,
                ..Default::default()
            },
            Agent {
                id: "a".into(),
                cpu_pct: 90.0,
                gpu_pct: 1.0,
                ..Default::default()
            },
        ];
        sort_agents(&mut v, SortKey::Cpu);
        assert_eq!(v[0].id, "a");
        sort_agents(&mut v, SortKey::Name);
        assert_eq!(v[0].id, "a");
        sort_agents(&mut v, SortKey::Gpu);
        assert_eq!(v[0].id, "b");
    }
}
