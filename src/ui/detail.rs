//! Selected-agent detail pane with a GPU-util sparkline, or live local-model
//! numbers when the agent is a Splash model server.

use crate::app::App;
use crate::collect::splash::SplashStats;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph, Sparkline};

/// Render the detail pane for the currently-selected agent into `area`.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::default().borders(Borders::ALL).title(" detail ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(a) = app.agents.get(app.selected) else {
        return;
    };

    let chunks = ratatui::layout::Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);

    let head = Paragraph::new(Line::from(format!(
        "{} · {} · gpu util last {}s",
        a.id,
        a.task,
        a.history.len()
    )));
    frame.render_widget(head, chunks[0]);

    match &a.local_model {
        Some(stats) => {
            let lines = local_model_lines(stats)
                .into_iter()
                .map(Line::from)
                .collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(lines), chunks[1]);
        }
        None => {
            let data: Vec<u64> = a.history.iter().map(|v| *v as u64).collect();
            let spark = Sparkline::default()
                .data(&data)
                .max(100)
                .style(Style::default().fg(Color::Cyan));
            frame.render_widget(spark, chunks[1]);
        }
    }

    let stats = Paragraph::new(Line::from(format!(
        "cpu {:.0}%  mem {:.1}G  vram {:.1}G  cost ${:.2}  up {}s",
        a.cpu_pct,
        a.mem_bytes as f64 / 1e9,
        a.vram_bytes as f64 / 1e9,
        a.cost_usd,
        a.since_secs
    )));
    frame.render_widget(stats, chunks[2]);
}

/// Text lines describing a local model server's live numbers (the middle of
/// the detail pane when the agent carries `local_model` stats).
pub fn local_model_lines(s: &SplashStats) -> Vec<String> {
    vec![
        format!(
            "decode {:.0} tok/s · prefill {:.0} tok/s · ttft p50 {:.1}s",
            s.decode_tps,
            s.prefill_tps,
            s.ttft_p50_ms as f64 / 1e3
        ),
        format!("requests {} active · {} waiting", s.in_flight(), s.waiting),
        format!(
            "memory experts {:.1}G · kv {:.1}G · fixed {:.1}G",
            s.experts_bytes as f64 / 1e9,
            s.kv_bytes as f64 / 1e9,
            s.fixed_bytes as f64 / 1e9
        ),
        format!(
            "pressure {} · thermal {} · context {}",
            s.memory_pressure, s.thermal_state, s.max_context
        ),
    ]
}
