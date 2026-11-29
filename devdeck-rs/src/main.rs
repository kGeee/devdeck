//! DevDeck — a local project hub, as a native desktop app.
//!
//! Dev servers, git, pull requests, agent runs, the shared agent-log memory
//! and per-project design graphs, in one window.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// Data-model structs mirror the on-disk/CLI shapes in full, including
// fields the UI does not display yet.
#![allow(dead_code)]

mod actions;
mod agentlog;
mod agents;
mod bg;
mod config;
mod design;
mod exec;
mod git;
mod integration;
mod orch;
mod github;
mod procman;
mod scan;
mod sidecars;
mod ui;
mod util;

fn main() -> eframe::Result<()> {
    // Started by Claude Code as an orchestrator run's MCP server: no window.
    if std::env::args().nth(1).as_deref() == Some(orch::bridge::SUBCOMMAND) {
        orch::bridge::mcp_main();
        return Ok(());
    }
    let migrated = config::migrate_legacy();
    // Resolve the login-shell PATH up front, off the first frame.
    std::thread::spawn(|| {
        let _ = config::login_path();
    });
    // Release bundles: keep Claude Code's launcher pointing at wherever this
    // app now lives, and start the bundled explorer and clawd.
    std::thread::spawn(|| {
        if let Err(e) = integration::ensure_shim() {
            eprintln!("devdeck: {e}");
        }
        sidecars::autostart();
    });
    std::thread::spawn(orch::bridge::serve);

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("DevDeck")
            .with_inner_size([1380.0, 860.0])
            .with_min_inner_size([820.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "DevDeck",
        options,
        Box::new(move |cc| Ok(Box::new(ui::App::new(cc, migrated)))),
    )
}
