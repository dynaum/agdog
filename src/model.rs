//! Core data model: agents, resource samples, and events.

use serde::{Deserialize, Serialize};

/// What kind of work an agent is doing, inferred from its command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    Render,
    Train,
    Infer,
    Coding,
    #[default]
    Unknown,
}

/// Semantic state of an agent, derived by the classifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentState {
    Working,
    #[default]
    Idle,
    Stuck,
    Runaway,
    Crashed,
}

/// A single process observation for one tick.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ResourceSample {
    pub pid: u32,
    pub ppid: u32,
    pub cpu_pct: f32,
    pub rss_bytes: u64,
    pub gpu_pct: f32,
    pub vram_bytes: u64,
    pub gpu_index: Option<u32>,
    /// Executable basename, e.g. `claude` (used for signature matching).
    pub exe_name: String,
    /// Working directory, when readable (used to name a session).
    pub cwd: Option<String>,
    /// Full command line (kept for the detail/task column).
    pub cmd: String,
    /// Value of the process's `AGENT_ID` environment variable, when set.
    ///
    /// The highest-confidence attribution signal: an agent that tags itself is
    /// grouped under that name whatever its program is called.
    pub agent_tag: Option<String>,
}

/// Where a subagent observation came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubSource {
    /// A child agent process nested under a parent (via the process tree).
    #[default]
    Process,
    /// A Claude Code Task sidechain read from the session transcript.
    Transcript,
    /// Reported by the agent itself over the socket.
    Socket,
}

/// A subagent running under a parent agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubAgent {
    pub name: String,
    pub state: AgentState,
    pub source: SubSource,
    /// CPU% attributed to this subagent (process source only; 0 when unknown).
    #[serde(default)]
    pub cpu_pct: f32,
    /// Resident memory attributed to this subagent (0 when unknown).
    #[serde(default)]
    pub mem_bytes: u64,
    /// What the subagent is doing (command line or task label; empty when unknown).
    #[serde(default)]
    pub task: String,
}

/// An agent: one or more processes grouped by attribution, with folded metrics.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    pub kind: AgentKind,
    pub state: AgentState,
    pub pids: Vec<u32>,
    pub cpu_pct: f32,
    pub mem_bytes: u64,
    pub gpu_pct: f32,
    pub vram_bytes: u64,
    /// True when `gpu_pct` and `vram_bytes` are measured for this agent. False means
    /// unknown (rendered as "–"), as on macOS where no per-process GPU API exists.
    #[serde(default)]
    pub gpu_known: bool,
    pub cost_usd: f64,
    pub since_secs: u64,
    pub task: String,
    /// Working directory of the root process, when known (maps to a transcript).
    pub cwd: Option<String>,
    /// Subagents running under this agent.
    pub subagents: Vec<SubAgent>,
    /// Recent GPU-util samples for the sparkline (oldest first).
    pub history: Vec<f32>,
    /// Live numbers of a local model server (Splash), when this agent is one and its probe answered.
    #[serde(skip)]
    pub local_model: Option<crate::collect::splash::SplashStats>,
}

/// Evidence of activity that CPU/GPU numbers cannot show (API-bound sessions, a model
/// server between requests).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Activity {
    /// No outside evidence: classify from CPU/GPU alone (the old behavior).
    #[default]
    Unknown,
    /// The agent is working (fresh transcript, or a model server decoding/prefilling).
    Active,
    /// The agent is reachable and doing nothing (stale transcript, server with no requests).
    Quiet,
}

/// The kind of lifecycle event emitted over the socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Started,
    StateChanged,
    Exited,
    PressureWarning,
}

/// A state-change event broadcast to socket subscribers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub kind: EventKind,
    pub agent_id: String,
    pub from: Option<AgentState>,
    pub to: AgentState,
    pub ts_secs: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_kind_serializes_lowercase() {
        let j = serde_json::to_string(&AgentKind::Train).unwrap();
        assert_eq!(j, "\"train\"");
    }

    #[test]
    fn state_default_is_idle() {
        assert_eq!(AgentState::default(), AgentState::Idle);
    }

    #[test]
    fn event_roundtrips_through_json() {
        let ev = Event {
            kind: EventKind::StateChanged,
            agent_id: "kohya-lora".into(),
            from: Some(AgentState::Working),
            to: AgentState::Stuck,
            ts_secs: 42,
        };
        let j = serde_json::to_string(&ev).unwrap();
        let back: Event = serde_json::from_str(&j).unwrap();
        assert_eq!(ev, back);
    }
}
