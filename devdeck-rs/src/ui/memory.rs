//! Memory: health of the agent-log pipeline (capture → spool → drainer →
//! database ← clawd workers), what it has recorded lately, and a recall
//! search box. Each stage can fail silently; this view exists so none do.

use eframe::egui::{self, RichText};
use std::time::Duration;

use super::theme::*;
use super::widgets::*;
use super::Signals;
use crate::agentlog::{self, Health, RecallHit, Stage, Status};
use crate::bg::{Job, Loader, Outcome};
use crate::integration::{self, IntegrationStatus};
use crate::procman::ProcStatus;
use crate::scan::ProjectInfo;
use crate::sidecars::{self, Sidecar};
use crate::util::{fmt_count, relative_time};

#[derive(Default)]
pub struct MemoryState {
    status: Loader<Status>,
    query: String,
    project: Option<String>,
    hits: Loader<Result<Vec<RecallHit>, String>>,
    searched: String,
    setup: Loader<IntegrationStatus>,
    setup_job: Job,
    setup_result: Option<Outcome>,
    confirm_install: bool,
    db_url: String,
    api_key: String,
    service_error: Option<String>,
    service_logs: Option<Sidecar>,
}

/// First-run setup for a release bundle: secrets, then Claude Code wiring.
fn setup_card(ui: &mut egui::Ui, ms: &mut MemoryState) {
    ms.setup.ensure(Duration::from_secs(15), integration::status);
    if let Some(o) = ms.setup_job.take() {
        ms.setup_result = Some(o);
        ms.setup.invalidate();
        ms.status.invalidate();
    }
    let Some(st) = ms.setup.get() else { return };
    if !st.bundled {
        return;
    }
    card(ui, |ui| {
        ui.horizontal(|ui| {
            section_label(ui, "Setup");
            if st.complete() {
                badge(ui, "done", ACCENT);
            }
        });
        if let Some(e) = &st.shim_error {
            error_note(ui, e);
        }

        // 1. Secrets
        ui.horizontal(|ui| {
            dot(ui, if st.env_file { ACCENT } else { AMBER }, false);
            ui.label(RichText::new("1. Secrets").strong());
            ui.label(faint(crate::config::agentlog_env_file().to_string_lossy().to_string()));
        });
        if !st.env_file {
            if st.checkout_env {
                ui.horizontal(|ui| {
                    ui.label(faint("Found ~/dev/agent-log-db/.env."));
                    if button(ui, "Import it", Variant::Primary, !ms.setup_job.running()).clicked() {
                        ms.setup_job.run(integration::import_env_from_checkout);
                    }
                });
            }
            ui.horizontal(|ui| {
                text_input(ui, &mut ms.db_url, "Neon connection string (agent_writer role)", 320.0);
                ui.add(
                    egui::TextEdit::singleline(&mut ms.api_key)
                        .password(true)
                        .hint_text(RichText::new("Anthropic API key (for the summarizer)").color(MUTED_2))
                        .desired_width(240.0)
                        .margin(egui::Margin::symmetric(8, 5)),
                );
                let ready = ms.db_url.trim().starts_with("postgres") && !ms.setup_job.running();
                if button(ui, "Save", Variant::Default, ready).clicked() {
                    let (db, key) = (ms.db_url.trim().to_string(), ms.api_key.trim().to_string());
                    ms.api_key.clear();
                    ms.setup_job.run(move || {
                        integration::save_env(&[
                            ("DATABASE_URL_AGENT_WRITER", db.as_str()),
                            ("DATABASE_URL_AGENT_READER", db.as_str()),
                            ("AGENT_LOG_ROLE", "writer"),
                            ("ANTHROPIC_API_KEY", key.as_str()),
                        ])
                    });
                }
            });
        }

        // 2. Claude Code
        ui.add_space(6.0);
        let wired = st.hooks_via_shim == 3 && st.mcp_via_shim;
        ui.horizontal(|ui| {
            dot(ui, if wired { ACCENT } else { AMBER }, false);
            ui.label(RichText::new("2. Claude Code").strong());
            ui.label(faint(format!(
                "hooks via DevDeck {}/3 · MCP server {}",
                st.hooks_via_shim,
                if st.mcp_via_shim { "via DevDeck" } else { "not via DevDeck" }
            )));
        });
        if !st.mcp_overrides.is_empty() {
            warn_note(ui, &format!("These projects define their own agent-log-db MCP server, which wins there: {}", st.mcp_overrides.join(", ")));
        }
        if !wired {
            if ms.confirm_install {
                warn_note(
                    ui,
                    &format!(
                        "This rewrites the agent-log hook commands in ~/.claude/settings.json (backup kept as settings.json.devdeck-bak), \
                         adds any that are missing, and re-registers the agent-log-db MCP server at user scope with `claude mcp`. \
                         All of them will run {} — a launcher DevDeck keeps pointed at this app. Running sessions keep their old hooks.",
                        integration::shim_path().display()
                    ),
                );
                ui.horizontal(|ui| {
                    if button(ui, "Install", Variant::Primary, st.env_file && !ms.setup_job.running()).clicked() {
                        ms.confirm_install = false;
                        ms.setup_job.run(integration::install);
                    }
                    if button(ui, "Cancel", Variant::Ghost, true).clicked() {
                        ms.confirm_install = false;
                    }
                });
            } else if button(ui, "Install Claude integration…", Variant::Default, st.env_file && !ms.setup_job.running()).clicked() {
                ms.confirm_install = true;
            }
        }

        if ms.setup_job.running() {
            spinner_label(ui, "Working…");
        }
        match &ms.setup_result {
            Some(Outcome::Ok(m)) => ok_note(ui, m),
            Some(Outcome::Err(e)) => error_note(ui, e),
            None => {}
        }
    });
    ui.add_space(12.0);
}

/// Start/stop the services a release bundle runs for itself.
fn services_card(ui: &mut egui::Ui, ms: &mut MemoryState) {
    if !sidecars::bundled() {
        return;
    }
    let mut any_live = false;
    card(ui, |ui| {
        section_label(ui, "Services");
        ui.label(faint("Bundled with DevDeck and stopped when it quits. DEVDECK_SIDECARS=0 skips starting them at launch."));
        for s in sidecars::ALL {
            if s.dir().is_none() {
                continue;
            }
            let state = sidecars::state(s);
            let live = state.pid.is_some();
            any_live |= live;
            let color = match state.status {
                ProcStatus::Running => ACCENT,
                ProcStatus::Starting => AMBER,
                ProcStatus::Crashed => RED,
                ProcStatus::Stopped => MUTED_2,
            };
            ui.horizontal(|ui| {
                dot(ui, color, state.status == ProcStatus::Starting);
                ui.label(RichText::new(s.title()).strong());
                ui.label(faint(format!(":{} · {}", s.port(), state.status.label().to_lowercase())));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if live {
                        if button(ui, "Stop", Variant::Default, true).clicked() {
                            sidecars::stop(s);
                            ms.status.invalidate();
                        }
                    } else if button(ui, "Start", Variant::Default, true).clicked() {
                        ms.service_error = sidecars::start(s).err();
                        ms.status.invalidate();
                    }
                    let showing = ms.service_logs == Some(s);
                    if small_button(ui, if showing { "Hide log" } else { "Log" }).clicked() {
                        ms.service_logs = if showing { None } else { Some(s) };
                    }
                });
            });
            if ms.service_logs == Some(s) {
                egui::Frame::new().fill(BG).corner_radius(6).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().id_salt(("svc-log", s.name())).max_height(180.0).stick_to_bottom(true).show(ui, |ui| {
                        for l in sidecars::logs(s) {
                            ui.label(mono(l.text).size(11.0).color(MUTED));
                        }
                    });
                });
            }
        }
        if let Some(e) = &ms.service_error {
            error_note(ui, e);
        }
    });
    if any_live {
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
    ui.add_space(12.0);
}

fn stage_card(ui: &mut egui::Ui, title: &str, h: &Health, extra: Option<String>, action: Option<(&str, bool)>) -> bool {
    let mut clicked = false;
    card(ui, |ui| ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.horizontal(|ui| {
            dot(ui, stage_color(h.status), h.status == Stage::Warn);
            ui.label(RichText::new(title).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let l = match h.status {
                    Stage::Ok => "ok",
                    Stage::Warn => "warning",
                    Stage::Down => "down",
                    Stage::Off => "off",
                };
                badge(ui, l, stage_color(h.status));
            });
        });
        if let Some(d) = &h.detail {
            ui.add(egui::Label::new(muted(d).size(12.0)).wrap());
        }
        if let Some(e) = extra {
            ui.label(faint(e));
        }
        if let Some((label, enabled)) = action {
            ui.add_space(2.0);
            clicked = button(ui, label, Variant::Default, enabled).clicked();
        }
    }));
    clicked
}

/// Lay cards out in a row with an arrow in each gap, so the pipeline reads
/// as the chain it is. Returns whatever each card returned.
fn chain<const N: usize>(ui: &mut egui::Ui, add: impl FnOnce(&mut [egui::Ui]) -> [(egui::Rect, bool); N]) -> [bool; N] {
    let normal = ui.spacing().item_spacing.x;
    ui.spacing_mut().item_spacing.x = 26.0;
    let out = ui.columns(N, |c| {
        for col in c.iter_mut() {
            col.spacing_mut().item_spacing.x = normal;
        }
        add(c)
    });
    ui.spacing_mut().item_spacing.x = normal;
    for w in out.windows(2) {
        let at = egui::pos2((w[0].0.right() + w[1].0.left()) / 2.0, w[0].0.top() + 24.0);
        ui.painter().text(at, egui::Align2::CENTER_CENTER, "→", egui::FontId::proportional(15.0), MUTED);
    }
    out.map(|(_, clicked)| clicked)
}

fn in_card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> bool) -> (egui::Rect, bool) {
    let r = ui.scope(add);
    (r.response.rect, r.inner)
}

pub fn show(ui: &mut egui::Ui, ms: &mut MemoryState, projects: &[ProjectInfo], sig: &mut Signals) {
    ms.status.ensure(Duration::from_secs(10), || agentlog::status(false));
    let drain = agentlog::drain_state();
    if drain.running {
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }

    egui::ScrollArea::vertical().id_salt("memory").auto_shrink([false, false]).show(ui, |ui| {
        egui::Frame::new().inner_margin(egui::Margin::same(18)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Shared memory").size(18.0).strong());
                ui.label(faint("agent-log pipeline"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if button(ui, "Refresh", Variant::Default, !ms.status.loading()).clicked() {
                        ms.status.force(|| agentlog::status(true));
                    }
                    if ms.status.loading() {
                        ui.add(egui::Spinner::new().size(12.0));
                    }
                    let url = agentlog::explorer_url();
                    if ui.link(RichText::new("Open explorer ↗").size(12.0)).clicked() {
                        crate::exec::open_url(&url);
                    }
                });
            });
            ui.label(mono("Stop hook > spool (~/.agent-log/spool) > drainer > Postgres < clawd workers").size(10.5).color(MUTED_2));
            ui.add_space(12.0);

            setup_card(ui, ms);

            let Some(s) = ms.status.get() else {
                spinner_label(ui, "Probing pipeline…");
                return;
            };

            // Services that are down, said once at the top with the fix.
            let down: Vec<(&str, Sidecar)> = [("clawd workers", &s.clawd, Sidecar::Clawd), ("the explorer", &s.explorer, Sidecar::Explorer)]
                .into_iter()
                .filter(|(_, h, _)| h.status == Stage::Down)
                .map(|(name, _, sc)| (name, sc))
                .collect();
            if !down.is_empty() {
                egui::Frame::new()
                    .fill(tint(RED, 0.08))
                    .stroke(egui::Stroke::new(1.0_f32, tint(RED, 0.35)))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            dot(ui, RED, false);
                            let names: Vec<&str> = down.iter().map(|(n, _)| *n).collect();
                            let n = down.len();
                            ui.vertical(|ui| {
                                ui.label(RichText::new(format!("{n} service{} down", if n == 1 { " is" } else { "s are" })).strong().color(RED));
                                ui.label(muted(format!("{} {} running.", capitalize(&names.join(" and ")), if n == 1 { "isn't" } else { "aren't" })).size(12.0));
                            });
                            let startable = down.iter().all(|(_, sc)| sc.dir().is_some());
                            if startable {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if button(ui, if n == 1 { "Start it" } else { "Start both" }, Variant::Danger, true).clicked() {
                                        for (_, sc) in &down {
                                            if let Err(e) = sidecars::start(*sc) {
                                                ms.service_error = Some(e);
                                            }
                                        }
                                        ms.status.invalidate();
                                    }
                                });
                            }
                        });
                    });
                ui.add_space(12.0);
            }

            // The pipeline, as the chain it is.
            section_label(ui, "Pipeline");
            ui.add_space(4.0);
            let drain_health = if drain.running {
                Health { status: Stage::Warn, detail: Some("Draining now…".into()) }
            } else if s.spool_waiting > 0 {
                Health { status: Stage::Warn, detail: Some(format!("{} manifests waiting", s.spool_waiting)) }
            } else {
                Health { status: Stage::Ok, detail: Some("Nothing waiting".into()) }
            };
            let db_extra = match (s.db_stats.latency_ms, s.db_stats.last_entry_at) {
                (Some(ms_), Some(t)) => Some(format!("{ms_} ms · last entry {}", relative_time(t))),
                (None, Some(t)) => Some(format!("last entry {}", relative_time(t))),
                _ => None,
            };
            let [_, _, run_drain, _] = chain(ui, |c| {
                [
                    in_card(&mut c[0], |ui| stage_card(ui, "Capture", &s.capture, None, None)),
                    in_card(&mut c[1], |ui| {
                        stage_card(ui, "Spool", &s.spool, s.drained_at.map(|t| format!("last saved a turn {}", relative_time(t))), None)
                    }),
                    in_card(&mut c[2], |ui| {
                        stage_card(
                            ui,
                            "Drainer",
                            &drain_health,
                            Some("Runs after every turn".into()),
                            Some((if drain.running { "Draining…" } else { "Run now" }, !drain.running)),
                        )
                    }),
                    in_card(&mut c[3], |ui| stage_card(ui, "Database", &s.db, db_extra, None)),
                ]
            });
            if run_drain {
                agentlog::start_drain();
            }
            ui.add_space(8.0);
            let side = |sc: Sidecar, h: &Health| -> Option<(&'static str, bool)> {
                (h.status == Stage::Down && sc.dir().is_some()).then_some(("Start", true))
            };
            let [start_clawd, start_explorer] = chain(ui, |c| {
                [
                    in_card(&mut c[0], |ui| {
                        stage_card(
                            ui,
                            "clawd workers",
                            &s.clawd,
                            Some(format!("write to the database · {} active runs", s.runs_active)),
                            side(Sidecar::Clawd, &s.clawd),
                        )
                    }),
                    in_card(&mut c[1], |ui| {
                        stage_card(ui, "Explorer", &s.explorer, Some("reads the database".into()), side(Sidecar::Explorer, &s.explorer))
                    }),
                ]
            });
            for (go, sc) in [(start_clawd, Sidecar::Clawd), (start_explorer, Sidecar::Explorer)] {
                if go {
                    ms.service_error = sidecars::start(sc).err();
                    ms.status.invalidate();
                }
            }
            if let Some(e) = &ms.service_error {
                error_note(ui, e);
            }

            // Drainer output, when it has been run from here.
            if drain.started_at.is_some() {
                ui.add_space(8.0);
                let status = if drain.running {
                    "running".to_string()
                } else {
                    format!("exited {}", drain.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "?".into()))
                };
                ui.label(faint(format!("Drainer {status} · started with {} waiting", drain.spool_before.unwrap_or(0))));
                egui::Frame::new().fill(BG).corner_radius(6).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().id_salt("drain-out").max_height(180.0).stick_to_bottom(true).show(ui, |ui| {
                        for l in &drain.lines {
                            ui.label(mono(l).size(11.0).color(MUTED));
                        }
                    });
                });
                if !drain.running {
                    ms.status.invalidate();
                }
            }
            ui.add_space(14.0);

            // Totals, as one line rather than a card.
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 18.0;
                ui.label(RichText::new(fmt_count(s.db_stats.entries)).size(22.0).strong().color(ACCENT));
                ui.label(muted("entries"));
                ui.label(RichText::new(format!("{} in 24h", s.db_stats.entries_24h)).color(FG));
                ui.label(RichText::new(format!("{} repos", s.db_stats.repos)).color(FG));
                ui.label(RichText::new(format!("{} open follow-ups", s.db_stats.open_follow_ups)).color(if s.db_stats.open_follow_ups > 0 { AMBER } else { FG }));
            });
            ui.add_space(12.0);

            services_card(ui, ms);

            // Recall
            card(ui, |ui| {
                section_label(ui, "Recall");
                ui.horizontal(|ui| {
                    let w = ui.available_width() - 260.0;
                    let r = text_input(ui, &mut ms.query, "What did agents learn about…", w.max(160.0));
                    egui::ComboBox::from_id_salt("recall-project")
                        .selected_text(ms.project.clone().unwrap_or_else(|| "any project".into()))
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut ms.project, None, "any project");
                            for p in projects {
                                ui.selectable_value(&mut ms.project, Some(p.name.clone()), &p.name);
                            }
                        });
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if (button(ui, "Search", Variant::Primary, !ms.query.trim().is_empty()).clicked() || enter) && !ms.query.trim().is_empty() {
                        let (q, p) = (ms.query.trim().to_string(), ms.project.clone());
                        ms.searched = q.clone();
                        ms.hits.force(move || agentlog::recall(&q, p.as_deref(), 10));
                    }
                });
                if ms.hits.loading() {
                    spinner_label(ui, "Searching…");
                }
                match ms.hits.get() {
                    Some(Err(e)) => error_note(ui, &e),
                    Some(Ok(h)) if h.is_empty() => {
                        ui.label(faint(format!("Nothing recorded matches \"{}\".", ms.searched)));
                    }
                    Some(Ok(hits)) => {
                        for h in &hits {
                            ui.add_space(4.0);
                            ui.label(RichText::new(&h.intent).strong().size(12.5));
                            ui.label(faint(format!("{} · {} · {}", h.repo, h.agent, relative_time(h.created_at))));
                            if let Some(r) = &h.reasoning {
                                ui.add(egui::Label::new(muted(r).size(12.0)).wrap());
                            }
                            if !h.files.is_empty() {
                                ui.label(mono(format!("↳ {}", h.files.join(", "))).size(10.5).color(MUTED_2));
                            }
                        }
                    }
                    None => {}
                }
            });
            ui.add_space(12.0);

            ui.columns(2, |c| {
                card(&mut c[0], |ui| {
                    section_label(ui, "Recent entries");
                    if s.recent_entries.is_empty() {
                        ui.label(faint("None (or the database is unreachable)."));
                    }
                    for e in &s.recent_entries {
                        ui.add(egui::Label::new(RichText::new(&e.intent).size(12.0)).truncate());
                        ui.label(faint(format!("{} · {} · {}", e.repo, e.agent, relative_time(e.created_at))));
                        ui.add_space(2.0);
                    }
                });
                card(&mut c[1], |ui| {
                    section_label(ui, "Open follow-ups");
                    if s.follow_ups.is_empty() {
                        ui.label(faint("None."));
                    }
                    for f in &s.follow_ups {
                        ui.add(egui::Label::new(RichText::new(&f.body).size(12.0)).wrap());
                        ui.horizontal(|ui| {
                            ui.label(faint(format!("{} · {}", f.repo, relative_time(f.created_at))));
                            if small_button(ui, "Start run")
                                .on_hover_text("Open this project's Agents tab with the follow-up as the prompt")
                                .clicked()
                            {
                                sig.draft_run = Some((f.repo.clone(), f.body.clone()));
                            }
                        });
                        ui.add_space(4.0);
                    }
                });
            });
            ui.add_space(12.0);

            card(ui, |ui| {
                section_label(ui, "Task queue");
                match &s.tasks {
                    None => {
                        ui.label(faint("Unavailable — the reader role may lack a grant on `tasks`."));
                    }
                    Some(t) => {
                        ui.horizontal(|ui| {
                            badge(ui, &format!("{} pending", t.pending), AMBER);
                            badge(ui, &format!("{} claimed", t.claimed), BLUE);
                            if t.stale_claims > 0 {
                                badge(ui, &format!("{} stale claims", t.stale_claims), RED);
                            }
                            if t.failed_24h > 0 {
                                badge(ui, &format!("{} failed in 24h", t.failed_24h), RED);
                            }
                        });
                        for r in &t.recent {
                            ui.horizontal(|ui| {
                                let c = match r.status.as_str() {
                                    "done" | "succeeded" | "completed" => ACCENT,
                                    "failed" => RED,
                                    "claimed" => BLUE,
                                    _ => AMBER,
                                };
                                dot(ui, c, false);
                                ui.label(mono(&r.kind).size(11.0).color(MUTED));
                                ui.add(egui::Label::new(RichText::new(r.title.clone().unwrap_or_else(|| r.id.clone())).size(12.0)).truncate());
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(faint(relative_time(r.created_at)));
                                    if let Some(w) = &r.claimed_by {
                                        ui.label(faint(w));
                                    }
                                });
                            });
                            if let Some(e) = &r.last_error {
                                ui.label(RichText::new(e).size(11.0).color(RED));
                            }
                        }
                    }
                }
            });
        });
    });
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}
