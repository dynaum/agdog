use agdog::attribute::{agent_root, cli_signature, is_excluded, splash_server};
use agdog::model::{AgentKind, ResourceSample};

fn proc(pid: u32, ppid: u32, exe: &str, cmd: &str) -> ResourceSample {
    ResourceSample {
        pid,
        ppid,
        exe_name: exe.to_string(),
        cmd: cmd.to_string(),
        ..Default::default()
    }
}

#[test]
fn claude_cli_is_a_coding_root() {
    let s = proc(100, 1, "claude", "claude --enable-auto-mode");
    let (kind, tool) = agent_root(&s, None).unwrap();
    assert_eq!(kind, AgentKind::Coding);
    assert_eq!(tool, "claude");
}

#[test]
fn ollama_is_an_infer_root() {
    let s = proc(
        100,
        1,
        "ollama",
        "/opt/homebrew/opt/ollama/bin/ollama serve",
    );
    assert_eq!(agent_root(&s, None).unwrap().0, AgentKind::Infer);
}

#[test]
fn gui_app_binary_is_not_a_root() {
    // Claude Desktop lives in a .app bundle and must not be an agent.
    let s = proc(
        100,
        1,
        "Claude",
        "/Applications/Claude.app/Contents/MacOS/Claude",
    );
    assert!(is_excluded(&s));
    assert!(agent_root(&s, None).is_none());
}

#[test]
fn system_cursor_service_is_not_a_root() {
    let s = proc(
        812,
        1,
        "CursorUIViewService",
        "/System/Library/PrivateFrameworks/TextInputUIMacHelper.framework/XPCServices/CursorUIViewService.xpc/Contents/MacOS/CursorUIViewService",
    );
    assert!(is_excluded(&s));
    assert!(agent_root(&s, None).is_none());
}

#[test]
fn claude_config_path_is_not_a_root() {
    // A node process whose path merely contains ".claude" must not match.
    let s = proc(
        200,
        1,
        "node",
        "/Users/x/.hermes/node/bin/node /Users/x/.claude/plugins/mcp-server.cjs",
    );
    assert!(agent_root(&s, None).is_none());
}

#[test]
fn env_tag_forces_a_root() {
    let s = proc(100, 1, "python", "python worker.py");
    let (_, tool) = agent_root(&s, Some("render-batch")).unwrap();
    assert_eq!(tool, "render-batch");
}

#[test]
fn python_comfyui_is_a_render_root() {
    let s = proc(100, 1, "python3.11", "python comfyui/main.py");
    assert_eq!(agent_root(&s, None).unwrap().0, AgentKind::Render);
}

#[test]
fn cli_signature_maps_known_tools_only() {
    assert_eq!(cli_signature("ollama").unwrap().0, AgentKind::Infer);
    assert_eq!(cli_signature("claude").unwrap().0, AgentKind::Coding);
    assert!(cli_signature("bun").is_none());
    assert!(cli_signature("node").is_none());
}

#[test]
fn windows_exe_suffix_still_matches() {
    // On Windows the executable basename carries `.exe`; without stripping it
    // every agent falls into `unassigned` and the TUI looks empty.
    assert_eq!(cli_signature("claude.exe").unwrap().0, AgentKind::Coding);
    assert_eq!(cli_signature("ollama.exe").unwrap().0, AgentKind::Infer);
    assert_eq!(cli_signature("llama-server.exe").unwrap().1, "llama.cpp");
    assert!(cli_signature("node.exe").is_none());
}

#[test]
fn windows_claude_process_is_a_coding_root() {
    let s = proc(
        100,
        1,
        "claude.exe",
        r"C:\Users\me\AppData\Local\claude\claude.exe --enable-auto-mode",
    );
    let (kind, tool) = agent_root(&s, None).unwrap();
    assert_eq!(kind, AgentKind::Coding);
    assert_eq!(tool, "claude");
}

#[test]
fn laya_console_script_is_an_infer_root() {
    // Laya ships as a console script, so a venv run execs python with the
    // script as an argument: the program name is `Python`, not `laya`.
    let s = proc(
        100,
        1,
        "Python",
        "/opt/homebrew/Cellar/python@3.14/3.14.6/Frameworks/Python.framework/Versions/3.14/Resources/Python.app/Contents/MacOS/Python .venv/bin/laya --predict --batch tickets.txt",
    );
    let (kind, tool) = agent_root(&s, None).unwrap();
    assert_eq!(kind, AgentKind::Infer);
    assert_eq!(tool, "laya");
}

#[test]
fn laya_module_and_server_forms_are_infer_roots() {
    let m = proc(101, 1, "python3.14", "python3.14 -m laya.serve --port 8080");
    assert_eq!(agent_root(&m, None).unwrap().1, "laya");

    let srv = proc(102, 1, "python3.14", "python3.14 /venv/bin/laya-serve");
    assert_eq!(agent_root(&srv, None).unwrap().1, "laya");

    assert_eq!(cli_signature("laya-serve").unwrap().0, AgentKind::Infer);
    assert_eq!(cli_signature("laya-mcp-server.exe").unwrap().1, "laya");
}

#[test]
fn a_path_containing_laya_is_not_a_laya_root() {
    // The workspace directory is `~/dev/layla`, and plenty of paths contain the
    // substring. Only an argument whose own basename is the script counts.
    let s = proc(
        103,
        1,
        "python3.14",
        "python3.14 /Users/x/dev/layla/test.py",
    );
    assert!(agent_root(&s, None).is_none());

    let t = proc(104, 1, "python3.14", "python3.14 /opt/layafoo/run.py");
    assert!(agent_root(&t, None).is_none());
}

#[test]
fn framework_python_is_not_treated_as_a_gui_app() {
    // A Homebrew or python.org interpreter lives inside `Python.app`, so the
    // `.app/Contents/` GUI-app rule matched it and sent every python-launched
    // agent to `unassigned` on macOS.
    let s = proc(
        105,
        1,
        "Python",
        "/opt/homebrew/Cellar/python@3.14/3.14.6/Frameworks/Python.framework/Versions/3.14/Resources/Python.app/Contents/MacOS/Python main.py --comfyui",
    );
    assert!(!is_excluded(&s));
    assert_eq!(agent_root(&s, None).unwrap().0, AgentKind::Render);
}

const SPLASH_WRAPPER: &str = "/opt/homebrew/Cellar/splash/1.9.1/libexec/python/bin/python3 -u -P -m server.server /Users/me/Library/Application Support/Splash/models/.selections/8d3d --model unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M --binary /opt/homebrew/Cellar/splash/1.9.1/libexec/engine/splash --port 8000 --serve-record /Users/me/Library/Application Support/Splash/runtime/serve-8000.json --max-context=131072 --max-cache-disk=0";

const SPLASH_ENGINE: &str = "/opt/homebrew/Cellar/splash/1.9.1/libexec/engine/splash serve-native /Users/me/Library/Application Support/Splash/models/.resolved/8b00 131072 auto 0";

#[test]
fn splash_wrapper_is_an_infer_root() {
    let s = proc(300, 1, "python3", SPLASH_WRAPPER);
    let (kind, tool) = agent_root(&s, None).unwrap();
    assert_eq!(kind, AgentKind::Infer);
    assert_eq!(tool, "splash:Qwen4-35B-A3B");
}

#[test]
fn splash_server_parses_model_and_default_port() {
    let s = proc(300, 1, "python3", SPLASH_WRAPPER);
    let srv = splash_server(&s.cmd).unwrap();
    assert_eq!(srv.model, "Qwen4-35B-A3B");
    assert_eq!(srv.port, 8000);
}

#[test]
fn splash_port_equals_form_and_missing_port() {
    let base = "python3 -u -P -m server.server /opt/splash/models --model unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M --binary /opt/homebrew/Cellar/splash/1.9.1/libexec/engine/splash";
    let eq = splash_server(&format!("{base} --port=8123")).unwrap();
    assert_eq!(eq.port, 8123);
    assert_eq!(splash_server(base).unwrap().port, 8000);
}

#[test]
fn splash_model_suffix_rules() {
    // Only "-GGUF" and "-MLX..." suffixes are stripped; "-4bit" stays.
    let m = splash_server(
        "python3 -m server.server /opt/splash --model mlx-community/Qwen3.6-35B-A3B-4bit",
    )
    .unwrap();
    assert_eq!(m.model, "Qwen3.6-35B-A3B-4bit");
    let mlx = splash_server(
        "python3 -m server.server /opt/splash --model mlx-community/Qwen3.6-35B-A3B-MLX-4bit",
    )
    .unwrap();
    assert_eq!(mlx.model, "Qwen3.6-35B-A3B");
}

#[test]
fn splash_engine_is_not_a_root() {
    // The engine folds under the wrapper through the parent walk in
    // app::find_root, so `splash` must not be a root on its own.
    let s = proc(301, 300, "splash", SPLASH_ENGINE);
    assert!(agent_root(&s, None).is_none());
}

#[test]
fn server_server_without_splash_is_not_a_root() {
    let s = proc(
        302,
        1,
        "python3",
        "python3 -u -P -m server.server --model x/y --port 8000",
    );
    assert!(splash_server(&s.cmd).is_none());
    assert!(agent_root(&s, None).is_none());
}
