use agdog::app::App;
use agdog::demo;
use agdog::model::Agent;
use agdog::ui;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

#[test]
fn renders_full_ui_without_panicking() {
    let mut app = App::new();
    app.tick();

    let backend = TestBackend::new(140, 44);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| ui::render(f, &app)).unwrap();

    let buf = terminal.backend().buffer().clone();
    let content: String = buf.content().iter().map(|c| c.symbol()).collect();

    // Summary title, a GPU panel, and the footer keybinds should all be present.
    assert!(content.contains("agdog"));
    assert!(content.contains("GPU"));
    assert!(content.contains("quit"));
}

#[test]
fn gpu_and_vram_cells_show_dash_when_gpu_unknown() {
    let a = Agent {
        gpu_pct: 42.0,
        vram_bytes: 3_200_000_000,
        ..Default::default()
    };
    assert_eq!(ui::agents::gpu_cell(&a), "–");
    assert_eq!(ui::agents::vram_cell(&a), "–");
}

#[test]
fn gpu_and_vram_cells_show_measured_numbers_when_gpu_known() {
    let a = Agent {
        gpu_known: true,
        gpu_pct: 42.4,
        vram_bytes: 3_200_000_000,
        ..Default::default()
    };
    assert_eq!(ui::agents::gpu_cell(&a), "42");
    assert_eq!(ui::agents::vram_cell(&a), "3.2G");
}

#[test]
fn local_model_lines_show_demo_stats() {
    let agents = demo::demo_agents(0, &[]);
    let stats = agents
        .iter()
        .find(|a| a.id == "splash:Qwen4-35B-A3B")
        .and_then(|a| a.local_model.clone())
        .expect("demo splash agent with local_model");
    let joined = ui::detail::local_model_lines(&stats).join("\n");
    assert!(joined.contains("decode 46 tok/s"), "{}", joined);
    assert!(joined.contains("1 active"), "{}", joined);
    assert!(joined.contains("experts 15.2G"), "{}", joined);
    assert!(joined.contains("context 131072"), "{}", joined);
}

#[test]
fn demo_agents_include_splash_with_local_model() {
    let agents = demo::demo_agents(0, &[]);
    let a = agents
        .iter()
        .find(|a| a.id == "splash:Qwen4-35B-A3B")
        .expect("splash demo agent");
    assert!(a.local_model.is_some());
}
