//! Home: where DevDeck opens. One place to start a run in any project, then
//! what is waiting on you, what is working, what just finished, and where
//! the projects stand. Drawn to the overhaul concept (design/concept/00-home).

use std::time::Duration;

use eframe::egui::{self, RichText};

use super::agents_pane::{continue_run, APPROVE_PROMPT, BUDGET_PROMPT, RESUME_PROMPT};
use super::kit::{self, ph};
use super::theme::*;
use super::{App, HubView, Tab};
use crate::agents::inbox::{self, NeedKind};
use crate::agents::types::{AgentStatus, Mode, SessionSummary};
use crate::agents::agents;
use crate::bg::Loader;
use crate::util::{now_ms, relative_time, truncate};

pub struct HomeState {
    prompt: String,
    /// The project a new run goes to; the selected project until changed.
    project: Option<String>,
    mode: Mode,
    history: Loader<Vec<SessionSummary>>,
    savings: Loader<crate::agents::savings::Savings>,
    /// The team line for `project`: (project, "sonnet · advisor opus · …").
    team: Option<(String, String)>,
    error: Option<String>,
}

impl Default for HomeState {
    fn default() -> Self {
        Self { prompt: String::new(), project: None, mode: Mode::Edit, history: Loader::new(), savings: Loader::new(), team: None, error: None }
    }
}

const MODES: [(&str, &str, Mode); 3] = [
    (ph::EYE, "Just look", Mode::Plan),
    (ph::PENCIL_SIMPLE, "Make changes", Mode::Edit),
    (ph::LIGHTNING, "Full access", Mode::Full),
];

enum Act {
    Start,
    Continue(String, &'static str, Mode),
    OpenRun(String),
    OpenNoon,
    OpenProject(String),
    OpenMemory,
}

impl App {
    pub(super) fn home(&mut self, ui: &mut egui::Ui) {
        let hs = &mut self.home;
        hs.history.ensure(Duration::from_secs(3), || agents().history(None));
        hs.savings.ensure(Duration::from_secs(30), || {
            let runs = agents().all_for_graph();
            crate::agents::savings::analyse(&runs, now_ms() - crate::agents::savings::WEEK_MS, &crate::orch::worktree::merged_ids())
        });
        let runs = hs.history.get().unwrap_or_default();
        let savings = hs.savings.get();
        let now = now_ms();
        let needs = inbox::needs_you(&runs, now);
        let asks = crate::agents::approvals::pending();
        let live: Vec<&SessionSummary> = runs.iter().filter(|s| s.status.live()).collect();
        let mut act: Option<Act> = None;

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            egui::Frame::new().inner_margin(egui::Margin { left: 28, right: 28, top: 20, bottom: 28 }).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;

                // Title
                ui.label(RichText::new("Home").size(20.0).strong().color(FG));
                let date = chrono::Local::now().format("%A %-d %B").to_string();
                let mut sub = date;
                if !live.is_empty() {
                    sub.push_str(&format!(" · {} agent{} working", live.len(), if live.len() == 1 { "" } else { "s" }));
                }
                if !needs.is_empty() || !asks.is_empty() {
                    sub.push_str(&format!(" · {} waiting on you", needs.len() + asks.len()));
                }
                ui.label(RichText::new(sub).size(13.0).color(MUTED));
                ui.add_space(6.0);

                self.composer(ui, &mut act);
                ui.add_space(10.0);

                let w = ui.available_width();
                let gap = 22.0;
                let left_w = ((w - gap) * 0.575).floor();
                let right_w = w - gap - left_w;
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.allocate_ui_with_layout(egui::vec2(left_w, 0.0), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                        ui.set_width(left_w);
                        ui.spacing_mut().item_spacing = egui::vec2(8.0, 10.0);
                        waiting(ui, &needs, &asks, &mut act);
                        ui.add_space(8.0);
                        working(ui, &live, &mut act);
                        ui.add_space(8.0);
                        super::savings::home_section(ui, savings.as_ref());
                    });
                    ui.add_space(gap);
                    ui.allocate_ui_with_layout(egui::vec2(right_w, 0.0), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                        ui.set_width(right_w);
                        ui.spacing_mut().item_spacing = egui::vec2(8.0, 10.0);
                        finished(ui, &runs, now, &mut act);
                        ui.add_space(8.0);
                        self.standing(ui, &mut act);
                    });
                });
            });
        });

        match act {
            Some(Act::Start) => self.start_from_home(),
            Some(Act::Continue(id, prompt, mode)) => match agents().load(&id) {
                Some(s) => match continue_run(&s, prompt.to_string(), mode, None) {
                    Ok(new_id) => {
                        self.home.history.invalidate();
                        self.view = HubView::Runs;
                        self.runs.open(&new_id);
                    }
                    Err(e) => self.home.error = Some(e),
                },
                None => self.home.error = Some("That run could not be loaded.".into()),
            },
            Some(Act::OpenRun(id)) => {
                self.view = HubView::Runs;
                self.runs.open(&id);
            }
            Some(Act::OpenNoon) => {
                if let Err(e) = crate::agents::noon::open_app() {
                    self.home.error = Some(e);
                }
            }
            Some(Act::OpenProject(name)) => self.select(&name),
            Some(Act::OpenMemory) => self.view = HubView::Memory,
            None => {}
        }
    }

    /// The big "What should an agent do?" box.
    fn composer(&mut self, ui: &mut egui::Ui, act: &mut Option<Act>) {
        let projects = self.projects.get().unwrap_or_default();
        let hs = &mut self.home;
        if hs.project.as_ref().map(|n| !projects.iter().any(|p| &p.name == n)).unwrap_or(true) {
            hs.project = self.selected.clone().or_else(|| projects.first().map(|p| p.name.clone()));
        }
        // The team line comes from the target project's saved setup.
        if let Some(name) = &hs.project {
            if hs.team.as_ref().map(|(n, _)| n != name).unwrap_or(true) {
                if let Some(p) = projects.iter().find(|p| &p.name == name) {
                    hs.team = Some((name.clone(), crate::agents::setup::load(&p.name, &p.path).summary()));
                }
            }
        }

        kit::panel(ui, 18, |ui| {
            let edit = egui::TextEdit::multiline(&mut hs.prompt)
                .frame(false)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .font(egui::FontId::proportional(16.0))
                .hint_text(RichText::new("What should an agent do?  Describe the change, paste an error, or ask a question about a project.").size(16.0).color(MUTED_2));
            let resp = ui.add(edit);
            let submit = resp.has_focus() && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                // Project picker
                let current = hs.project.clone().unwrap_or_else(|| "Pick a project".into());
                egui::ComboBox::from_id_salt("home-project")
                    .selected_text(RichText::new(format!("{}  {}", current, ph::CARET_DOWN)).size(12.5).color(FG_2))
                    .width(150.0)
                    .icon(|_, _, _, _, _| {})
                    .show_ui(ui, |ui| {
                        for p in &projects {
                            if ui.selectable_label(hs.project.as_deref() == Some(&p.name), &p.name).clicked() {
                                hs.project = Some(p.name.clone());
                            }
                        }
                    });
                let opts: Vec<(&str, &str)> = MODES.iter().map(|(g, l, _)| (*g, *l)).collect();
                let sel = MODES.iter().position(|(_, _, m)| *m == hs.mode).unwrap_or(1);
                if let Some(i) = kit::segmented(ui, "home-mode", &opts, sel) {
                    hs.mode = MODES[i].2;
                }
                if let Some((_, team)) = &hs.team {
                    ui.label(kit::icon(ph::SPARKLE, 13.0, MUTED));
                    ui.add(egui::Label::new(RichText::new(team).size(12.5).color(FG_2)).truncate());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let can = !hs.prompt.trim().is_empty() && hs.project.is_some();
                    if kit::action(ui, Some(ph::ARROW_UP), "Start", true, can).clicked() || (submit && can) {
                        *act = Some(Act::Start);
                    }
                    ui.label(RichText::new("⌘ Enter").size(12.0).color(MUTED_2));
                });
            });
            if hs.mode == Mode::Full {
                ui.label(RichText::new("Full access runs any command without asking. Prefer a worktree from the project's Agents tab.").size(12.0).color(AMBER));
            }
            if let Some(e) = &hs.error {
                ui.label(RichText::new(e).size(12.0).color(RED));
            }
        });
    }

    /// Hand the prompt to the target project's Agents tab and start it there,
    /// so worktrees, setup and budget work exactly as they do in that tab.
    fn start_from_home(&mut self) {
        let Some(name) = self.home.project.clone() else { return };
        let prompt = std::mem::take(&mut self.home.prompt);
        let mode = self.home.mode;
        self.home.error = None;
        self.select(&name);
        self.tab = Tab::Agents;
        if let Some(st) = self.state.as_mut() {
            st.agents.queue_start(prompt.trim(), mode);
        }
        self.home.history.invalidate();
    }

    /// Where the projects stand: uncommitted work, unpushed branches, servers.
    fn standing(&mut self, ui: &mut egui::Ui, act: &mut Option<Act>) {
        kit::section(ui, "Projects", "Where things stand");
        let summaries = self.summaries.get().unwrap_or_default();
        let dirty: usize = summaries.values().map(|s| s.dirty).sum();
        let dirty_projects = summaries.values().filter(|s| s.dirty > 0).count();
        let unpushed = summaries
            .values()
            .filter(|s| s.is_repo && !s.unborn && (s.ahead.map(|a| a > 0).unwrap_or(!matches!(s.branch.as_deref(), Some("main") | Some("master") | None))))
            .count();
        let servers = crate::procman::manager().running_servers();
        let w = ui.available_width();
        let tile = (w - 20.0) / 3.0;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            for (caption, value, note) in [
                ("Uncommitted", dirty.to_string(), format!("files in {dirty_projects} project{}", if dirty_projects == 1 { "" } else { "s" })),
                ("Not pushed", unpushed.to_string(), "branches with work not on a remote".to_string()),
                ("Dev servers", servers.to_string(), "running now".to_string()),
            ] {
                ui.allocate_ui_with_layout(egui::vec2(tile, 0.0), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                    ui.set_width(tile);
                    kit::stat(ui, caption, &value, &note);
                });
            }
        });
        // Busiest projects first, by uncommitted files.
        let mut busy: Vec<_> = summaries.values().filter(|s| s.dirty > 0).collect();
        busy.sort_by(|a, b| b.dirty.cmp(&a.dirty));
        if !busy.is_empty() {
            kit::panel(ui, 6, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for s in busy.iter().take(4) {
                    let hint = format!("{} changed", s.dirty);
                    if kit::project_item(ui, &s.name, false, false, None, Some(&hint)).clicked() {
                        *act = Some(Act::OpenProject(s.name.clone()));
                    }
                }
            });
        }
        if let Some(a) = self.alert.get().flatten() {
            kit::panel(ui, 14, |ui| {
                ui.horizontal(|ui| {
                    ui.label(kit::icon(ph::WARNING, 18.0, RED));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(RichText::new(&a.headline).size(13.5).color(FG));
                        ui.add(egui::Label::new(RichText::new(&a.fix).size(12.5).color(MUTED)).wrap());
                    });
                });
                if kit::action(ui, None, "Open Memory", false, true).clicked() {
                    *act = Some(Act::OpenMemory);
                }
            });
        }
    }
}

fn need_color(k: NeedKind) -> egui::Color32 {
    match k {
        NeedKind::PlanReady | NeedKind::NoonApproval | NeedKind::NoonQuestion => VIOLET,
        NeedKind::Interrupted => BLUE,
        NeedKind::BudgetReached => AMBER,
    }
}

fn need_title(k: NeedKind) -> (&'static str, &'static str) {
    match k {
        NeedKind::PlanReady => (ph::BOOK_OPEN, "Plan ready"),
        NeedKind::Interrupted => (ph::PAUSE, "Interrupted"),
        NeedKind::BudgetReached => (ph::CURRENCY_DOLLAR, "Budget reached"),
        NeedKind::NoonApproval => (ph::SHIELD_CHECK, "Needs approval in Noon"),
        NeedKind::NoonQuestion => (ph::CHAT_CIRCLE, "Question in Noon"),
    }
}

fn waiting(ui: &mut egui::Ui, needs: &[inbox::Need], asks: &[crate::agents::approvals::Pending], act: &mut Option<Act>) {
    kit::section(ui, "Waiting on you", "Nothing moves until you decide");
    // Running agents paused on a question come first: they're blocked now.
    for p in asks {
        super::access::approval_card(ui, p, true);
    }
    if needs.is_empty() && !asks.is_empty() {
        return;
    }
    if needs.is_empty() {
        kit::panel(ui, 16, |ui| {
            ui.horizontal(|ui| {
                ui.label(kit::icon(ph::CHECK_CIRCLE, 18.0, ACCENT));
                ui.label(RichText::new("Nothing is waiting on you.").size(13.5).color(FG_2));
            });
        });
        return;
    }
    for n in needs.iter().take(4) {
        let color = need_color(n.kind);
        let (glyph, label) = need_title(n.kind);
        kit::edge_panel(ui, color, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.horizontal(|ui| {
                kit::state_chip(ui, Some(glyph), label, color);
                ui.label(RichText::new(format!("{} · {}", n.run.project, relative_time(n.run.started_at))).size(12.0).color(MUTED_2));
            });
            ui.add(egui::Label::new(RichText::new(truncate(n.run.prompt.trim(), 140)).size(14.0).color(FG)).wrap());
            let detail = match n.kind {
                NeedKind::PlanReady => {
                    let place = if n.run.worktree_path.is_some() { "in its worktree" } else { "in the project folder" };
                    format!("Nothing has changed yet. Approving runs the plan {place}. {} steps so far.", n.run.tool_calls)
                }
                NeedKind::Interrupted => format!("DevDeck stopped {} steps in. It can pick up where it left off.", n.run.tool_calls),
                NeedKind::BudgetReached => format!(
                    "Stopped at ${:.2} of its ${:.2} limit after {} steps.",
                    n.run.cost_usd.unwrap_or(0.0),
                    n.run.budget_usd.unwrap_or(0.0),
                    n.run.tool_calls
                ),
                NeedKind::NoonApproval => "Stopped at a permission prompt. Only Noon can answer it.".into(),
                NeedKind::NoonQuestion => "Asked a question and is waiting. Only Noon can answer it.".into(),
            };
            ui.add(egui::Label::new(RichText::new(detail).size(13.0).color(MUTED)).wrap());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                match n.kind {
                    NeedKind::PlanReady => {
                        if kit::action(ui, Some(ph::CHECK), "Approve and run", true, true).clicked() {
                            *act = Some(Act::Continue(n.run.id.clone(), APPROVE_PROMPT, Mode::Edit));
                        }
                    }
                    NeedKind::Interrupted => {
                        if kit::action(ui, Some(ph::PLAY), "Resume", true, true).clicked() {
                            *act = Some(Act::Continue(n.run.id.clone(), RESUME_PROMPT, n.run.mode.unwrap_or(Mode::Plan)));
                        }
                    }
                    NeedKind::BudgetReached => {
                        let label = format!("Add ${:.2} and finish", n.run.budget_usd.unwrap_or(0.0));
                        if kit::action(ui, None, &label, false, n.run.resumable).clicked() {
                            *act = Some(Act::Continue(n.run.id.clone(), BUDGET_PROMPT, n.run.mode.unwrap_or(Mode::Edit)));
                        }
                    }
                    NeedKind::NoonApproval | NeedKind::NoonQuestion => {
                        if kit::action(ui, None, "Open Noon", true, true).clicked() {
                            *act = Some(Act::OpenNoon);
                        }
                    }
                }
                let second = if n.kind == NeedKind::PlanReady { "Read the plan" } else { "See what it did" };
                if kit::quiet(ui, second).clicked() {
                    *act = Some(Act::OpenRun(n.run.id.clone()));
                }
            });
        });
    }
}

fn working(ui: &mut egui::Ui, live: &[&SessionSummary], act: &mut Option<Act>) {
    let note = match live.len() {
        0 => "No agents running".to_string(),
        1 => "1 run".to_string(),
        n => format!("{n} runs"),
    };
    kit::section(ui, "Working now", &note);
    if live.is_empty() {
        return;
    }
    kit::panel(ui, 0, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for (i, s) in live.iter().take(6).enumerate() {
            if i > 0 {
                let r = ui.available_rect_before_wrap();
                ui.painter().hline(r.x_range(), r.top(), egui::Stroke::new(1.0_f32, BORDER));
            }
            let inner = egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 12)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 7.0;
                ui.horizontal(|ui| {
                    super::widgets::dot(ui, AMBER, true);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(short_elapsed(s.started_at)).monospace().size(11.5).color(MUTED_2));
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(RichText::new(s.prompt.trim().lines().next().unwrap_or("")).size(13.5).color(FG)).truncate());
                        });
                    });
                });
                kit::progress(ui, None, AMBER);
                ui.horizontal(|ui| {
                    kit::tag(ui, &s.project);
                    let doing = s.activity.clone().unwrap_or_else(|| format!("{} steps so far", s.tool_calls));
                    ui.add(egui::Label::new(RichText::new(doing).size(12.5).color(MUTED)).truncate());
                });
            });
            let resp = ui.interact(inner.response.rect, egui::Id::new(("home-live", &s.id)), egui::Sense::click());
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                *act = Some(Act::OpenRun(s.id.clone()));
            }
        }
    });
}

fn finished(ui: &mut egui::Ui, runs: &[SessionSummary], now: i64, act: &mut Option<Act>) {
    kit::section(ui, "Finished recently", "Review before you commit");
    let recent: Vec<&SessionSummary> = runs
        .iter()
        .filter(|s| matches!(s.status, AgentStatus::Succeeded | AgentStatus::Failed) && s.ended_at.map(|e| now - e < 3 * 86_400_000).unwrap_or(false))
        .take(4)
        .collect();
    kit::panel(ui, 0, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        if recent.is_empty() {
            egui::Frame::new().inner_margin(egui::Margin::same(16)).show(ui, |ui| {
                ui.label(RichText::new("Nothing has finished in the last three days.").size(13.0).color(MUTED));
            });
        }
        for (i, s) in recent.iter().enumerate() {
            if i > 0 {
                let r = ui.available_rect_before_wrap();
                ui.painter().hline(r.x_range(), r.top(), egui::Stroke::new(1.0_f32, BORDER));
            }
            egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 12)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_top(|ui| {
                    let ok = s.status == AgentStatus::Succeeded;
                    let (glyph, c) = if ok { (ph::CHECK, ACCENT) } else { (ph::X, RED) };
                    let (r, _) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::hover());
                    ui.painter().rect_filled(r, egui::CornerRadius::same(8), tint(c, 0.14));
                    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, glyph, egui::FontId::proportional(14.0), c);
                    ui.add_space(4.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        let label = if ok { "Review" } else { "See why" };
                        if kit::action(ui, None, label, false, true).clicked() {
                            *act = Some(Act::OpenRun(s.id.clone()));
                        }
                        ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.add(egui::Label::new(RichText::new(s.prompt.trim().lines().next().unwrap_or("")).size(13.5).color(FG)).truncate());
                            let mut meta = format!("{} · {} · {} steps", s.project, s.provider.label(), s.tool_calls);
                            if let Some(c) = s.cost_usd.filter(|c| *c > 0.0) {
                                meta.push_str(&format!(" · ${c:.2}"));
                            }
                            if !ok {
                                if let Some(e) = &s.error {
                                    meta = format!("{} · {}", s.project, truncate(e, 60));
                                }
                            }
                            ui.add(egui::Label::new(RichText::new(meta).size(12.0).color(MUTED_2)).truncate());
                        });
                    });
                });
            });
        }
    });
}

fn short_elapsed(started: i64) -> String {
    let mins = ((now_ms() - started) / 60_000).max(0);
    if mins < 60 {
        format!("{mins}m")
    } else if mins < 48 * 60 {
        format!("{}h", mins / 60)
    } else {
        format!("{}d", mins / 1440)
    }
}
