//! Process-to-agent attribution.
//!
//! An *agent root* is a process that is itself an agent CLI (like `claude` or
//! `ollama`). Matching is on the program (executable) name, not on substrings of
//! the full path, so `~/.claude/...` plugin files and a `CursorUIViewService`
//! system helper no longer masquerade as agents. GUI-app helper processes and
//! system services are excluded from being roots. Non-root processes are
//! attributed to a root by walking their parent tree (done in `app::build_agents`).

use crate::model::{AgentKind, ResourceSample};

/// Known agent CLIs, matched by exact program (executable) name.
///
/// A trailing `.exe` is stripped first: on Windows the executable basename is
/// `claude.exe`, and matching it raw sends every agent to `unassigned`.
pub fn cli_signature(exe: &str) -> Option<(AgentKind, &'static str)> {
    let exe = exe.strip_suffix(".exe").unwrap_or(exe);
    match exe {
        "claude" => Some((AgentKind::Coding, "claude")),
        "aider" => Some((AgentKind::Coding, "aider")),
        "codex" => Some((AgentKind::Coding, "codex")),
        "goose" => Some((AgentKind::Coding, "goose")),
        "ollama" => Some((AgentKind::Infer, "ollama")),
        "vllm" => Some((AgentKind::Infer, "vllm")),
        "llama-server" | "llama-cli" => Some((AgentKind::Infer, "llama.cpp")),
        "laya" | "laya-serve" | "laya-mcp-server" => Some((AgentKind::Infer, "laya")),
        _ => None,
    }
}

/// True when a python command line launches Laya, the local decision model.
///
/// Laya ships as console scripts (`laya`, `laya-serve`, `laya-mcp-server`), so a
/// venv run shows up as `python .venv/bin/laya ...` and the program name is
/// `python`. Matching a bare `laya` substring would catch any path that happens
/// to contain it, so each argument's own basename must be the script, or the
/// command must be `-m laya`.
fn launches_laya(cmd: &str) -> bool {
    let mut args = cmd.split_whitespace().peekable();
    while let Some(arg) = args.next() {
        if arg == "-m" {
            return args
                .peek()
                .is_some_and(|m| *m == "laya" || m.starts_with("laya."));
        }
        let base = arg.rsplit(['/', '\\']).next().unwrap_or(arg);
        let base = base.strip_suffix(".exe").unwrap_or(base);
        if matches!(base, "laya" | "laya-serve" | "laya-mcp-server") {
            return true;
        }
    }
    false
}

/// True for processes that must never be an agent root: GUI-app helper
/// processes (Electron / `.app` bundles) and macOS system services.
///
/// One bundle is exempt. A framework Python interpreter lives at
/// `.../Python.app/Contents/MacOS/Python`, so Homebrew and python.org builds
/// carry `.app/Contents/` in every command line. Excluding those sent every
/// python-launched agent (Laya, ComfyUI, kohya) to `unassigned` on macOS.
pub fn is_excluded(sample: &ResourceSample) -> bool {
    let c = &sample.cmd;
    if c.contains("/System/Library/") {
        return true;
    }
    c.contains(".app/Contents/") && !c.contains("/Python.app/Contents/")
}

/// If this process is the root of an agent, return its `(kind, tool)`.
///
/// An explicit `AGENT_ID` env tag forces attribution regardless of program name.
pub fn agent_root(sample: &ResourceSample, env_tag: Option<&str>) -> Option<(AgentKind, String)> {
    if let Some(tag) = env_tag
        && !tag.is_empty()
    {
        let kind = cli_signature(&sample.exe_name.to_lowercase())
            .map(|(k, _)| k)
            .unwrap_or(AgentKind::Unknown);
        return Some((kind, tag.to_string()));
    }

    if is_excluded(sample) {
        return None;
    }

    let exe = sample.exe_name.to_lowercase();
    if let Some((kind, tool)) = cli_signature(&exe) {
        return Some((kind, tool.to_string()));
    }

    // Python-launched frameworks: match on args, but only for python-ish exes so
    // an arbitrary process mentioning "comfyui" in a path is not caught.
    if exe.starts_with("python") || exe == "accelerate" || exe == "torchrun" {
        let cmd = sample.cmd.to_lowercase();
        if cmd.contains("comfyui") || cmd.contains("sd-webui") || cmd.contains("a1111") {
            return Some((AgentKind::Render, "comfyui".to_string()));
        }
        if cmd.contains("kohya") || cmd.contains("train_network") {
            return Some((AgentKind::Train, "kohya".to_string()));
        }
        if launches_laya(&sample.cmd) {
            return Some((AgentKind::Infer, "laya".to_string()));
        }
    }

    None
}
