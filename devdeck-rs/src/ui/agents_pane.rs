//! Agents: launch Claude Code / Codex / Gemini runs against a project, watch
//! the agent tree and feed live, continue a run with a follow-up — plus the
//! cross-project Runs list and activity Graph.

use eframe::egui::{self, RichText};
use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::agent_setup::{self, DialogResult};
use super::kit;
use super::forcegraph::{FEdge, FNode, ForceGraph};
use super::theme::*;
use super::widgets::*;
use super::{ProjectState, Signals};
use crate::agentlog::{self, RecallHit};
use crate::agents::graph::{self, ActivityGraph, GEdgeKind, GNodeKind};
use crate::agents::inbox;
use crate::agents::manager::StartOpts;
use crate::agents::setup::{self, AgentSetup};
use crate::agents::types::*;
use crate::agents::{agents, providers};
use crate::bg::Loader;
use crate::orch::worktree;
use crate::scan::ProjectInfo;
use crate::util::{fmt_count, format_uptime, now_ms, relative_time, truncate};

/* ── Shared session view state ─────────────────────────────────────────── */

#[derive(Default)]
pub struct SessionPanel {
    id: Option<String>,
    cached: Option<(u64, AgentSession)>,
    archived: Loader<Option<AgentSession>>,
    follow_up: String,
    /// Mode for the next follow-up; None means the run's own mode.
    follow_mode: Option<Mode>,
    show_raw: bool,
    /// Raw stream of a finished run, read once from its event log.
    raw_cache: Option<Vec<(String, i64)>>,
    show_thinking: bool,
    node_filter: Option<String>,
    error: Option<String>,
    /// The whole prompt is shown, not its first lines.
    prompt_open: bool,
    /// Tool calls whose detail is open in the feed.
    open_tools: HashSet<String>,
    /// Tool groups switched away from their default (long finished groups
    /// start folded), keyed by the group's first call.
    flipped_groups: HashSet<String>,
    /// Answers typed against a finished plan's open questions, in order.
    answers: Vec<String>,
}

pub(super) const RESUME_PROMPT: &str = "DevDeck stopped while you were working, so this run was interrupted. \
Check the current state of the files, then continue the task from where you left off.";
pub(super) const APPROVE_PROMPT: &str = "Your plan is approved. Carry it out now: make the changes, then summarise what you changed.";

impl SessionPanel {
    fn close(&mut self) {
        *self = SessionPanel { show_thinking: self.show_thinking, ..Default::default() };
    }

    fn open(&mut self, id: &str) {
        if self.id.as_deref() != Some(id) {
            *self = SessionPanel { show_thinking: self.show_thinking, ..Default::default() };
            self.id = Some(id.to_string());
        }
    }

    /// Current session: a fresh clone when the live copy changed, otherwise
    /// the cached clone; archived sessions load once from disk.
    fn session(&mut self) -> Option<AgentSession> {
        let id = self.id.clone()?;
        if let Some(v) = agents().version(&id) {
            if self.cached.as_ref().map(|(cv, _)| *cv != v).unwrap_or(true) {
                self.cached = agents().snapshot(&id);
            }
            return self.cached.as_ref().map(|(_, s)| s.clone());
        }
        if let Some((_, s)) = &self.cached {
            return Some(s.clone());
        }
        let id2 = id.clone();
        self.archived.ensure(Duration::from_secs(3600), move || agents().load(&id2));
        self.archived.with(|s| s.cloned().flatten())
    }
}

/* ── Per-project agents pane ───────────────────────────────────────────── */

pub struct AgentsState {
    providers: Loader<Vec<ProviderInfo>>,
    provider: Provider,
    mode: Mode,
    prompt: String,
    recall: Loader<Vec<RecallHit>>,
    recall_for: String,
    edited_at: Option<Instant>,
    attached: HashSet<String>,
    error: Option<String>,
    history: Loader<Vec<SessionSummary>>,
    panel: SessionPanel,
    /// Optional --model for the next run; empty means the CLI default.
    model: String,
    /// Optional spending cap in dollars, as typed.
    budget: String,
    /// Run in a fresh git worktree on its own branch.
    in_worktree: bool,
    /// A launch still preparing its worktree off the UI thread.
    starting: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// Models, advisor and subagents for the next Claude run; loaded from
    /// the project's saved default on first show.
    setup: Option<AgentSetup>,
    /// The setup dialog's working copy while it is open.
    setup_draft: Option<AgentSetup>,
    /// The setup block is unfolded; otherwise it is one summary line.
    setup_open: bool,
    /// Text filter over this project's runs.
    run_query: String,
    run_filter: RunFilter,
    /// Home asked for this prompt to start as soon as the providers are known.
    auto_start: bool,
    /// The project's Access panel (what runs may do without asking).
    access: super::access::AccessPanel,
}

#[derive(Clone, Copy, PartialEq, Default)]
enum RunFilter {
    #[default]
    All,
    Live,
    Failed,
}

impl RunFilter {
    fn label(self) -> &'static str {
        match self {
            RunFilter::All => "All",
            RunFilter::Live => "Live",
            RunFilter::Failed => "Failed",
        }
    }
    fn keeps(self, s: &SessionSummary) -> bool {
        match self {
            RunFilter::All => true,
            RunFilter::Live => s.status.live(),
            RunFilter::Failed => s.status == AgentStatus::Failed,
        }
    }
}

/// Order runs so each follow-up sits under the run it continues. Input is
/// newest first; a thread takes the place of its newest run, and reads oldest
/// to newest inside. Returns each run with whether it is a follow-up.
fn thread_runs(list: &[SessionSummary]) -> Vec<(&SessionSummary, bool)> {
    use std::collections::HashMap;
    let by_id: HashMap<&str, &SessionSummary> = list.iter().map(|s| (s.id.as_str(), s)).collect();
    let root_of = |s: &SessionSummary| -> String {
        let mut cur = s;
        // Bounded: a damaged archive must not be able to loop this forever.
        for _ in 0..list.len() {
            // A follow-up continues its run; a Gemini worker serves its
            // orchestrator. Both read as part of that run's thread.
            match cur.resumed_from.as_deref().or(cur.parent_run.as_deref()).and_then(|p| by_id.get(p)) {
                Some(parent) if parent.id != cur.id => cur = parent,
                _ => break,
            }
        }
        cur.id.clone()
    };
    let mut order: Vec<String> = Vec::new();
    let mut threads: HashMap<String, Vec<&SessionSummary>> = HashMap::new();
    for s in list {
        let root = root_of(s);
        if !threads.contains_key(&root) {
            order.push(root.clone());
        }
        threads.entry(root).or_default().push(s);
    }
    let mut out = Vec::with_capacity(list.len());
    for root in order {
        let mut members = threads.remove(&root).unwrap_or_default();
        members.sort_by_key(|s| (s.id != root, s.started_at));
        for s in members {
            out.push((s, s.id != root));
        }
    }
    out
}

/// A tool call's duration: milliseconds while they mean something, then
/// seconds, then minutes.
fn fmt_dur(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format_uptime(Some(0), ms)
    }
}

impl AgentsState {
    pub fn new() -> Self {
        Self {
            providers: Loader::new(),
            provider: Provider::Claude,
            mode: Mode::Plan,
            model: String::new(),
            budget: String::new(),
            in_worktree: false,
            starting: None,
            setup: None,
            setup_draft: None,
            setup_open: false,
            run_query: String::new(),
            run_filter: RunFilter::All,
            auto_start: false,
            access: Default::default(),
            prompt: String::new(),
            recall: Loader::new(),
            recall_for: String::new(),
            edited_at: None,
            attached: HashSet::new(),
            error: None,
            history: Loader::new(),
            panel: SessionPanel { show_thinking: false, ..Default::default() },
        }
    }

    /// For the screenshot walk: unfold the composer's setup block, and
    /// optionally open the full setup dialog over it.
    pub fn shot_setup(&mut self, dialog: bool) {
        self.setup_open = true;
        self.setup_draft = if dialog { self.setup.clone() } else { None };
    }

    /// For the screenshot walk: fold the setup back and close its dialog.
    pub fn shot_clear(&mut self) {
        self.setup_open = false;
        self.setup_draft = None;
    }

    pub fn open(&mut self, id: &str) {
        self.panel.open(id);
    }

    /// Start `prompt` in `mode` with this project's saved setup, as if typed
    /// into the composer and Run pressed. Used by Home.
    pub fn queue_start(&mut self, prompt: &str, mode: Mode) {
        self.prompt = prompt.to_string();
        self.mode = mode;
        self.provider = Provider::Claude;
        self.error = None;
        self.auto_start = true;
    }

    /// Fill the prompt box (e.g. from a Memory follow-up) without starting
    /// anything; the person still picks the mode and presses Run.
    pub fn draft(&mut self, prompt: &str) {
        self.prompt = prompt.to_string();
        self.edited_at = Some(Instant::now());
        self.error = None;
    }

    fn finish_start(&mut self, r: Result<String, String>) {
        match r {
            Ok(id) => {
                self.prompt.clear();
                self.attached.clear();
                self.recall.clear();
                self.recall_for.clear();
                self.error = None;
                self.panel.open(&id);
                self.history.invalidate();
            }
            Err(e) => self.error = Some(e),
        }
    }
}

/// Dollars as typed, or None when left empty.
fn parse_budget(raw: &str) -> Result<Option<f64>, String> {
    let t = raw.trim().trim_start_matches('$').trim();
    if t.is_empty() {
        return Ok(None);
    }
    match t.parse::<f64>() {
        Ok(b) if b > 0.0 && b.is_finite() => Ok(Some(b)),
        _ => Err("Budget must be a positive number of dollars, or empty for none".into()),
    }
}

/// Start a run from the composer. With "Own worktree" on, the worktree is
/// made (and its setup run) on a background thread first.
fn launch(p: &ProjectInfo, a: &mut AgentsState) {
    let budget_usd = match parse_budget(&a.budget) {
        Ok(b) => b,
        Err(e) => {
            a.error = Some(e);
            return;
        }
    };
    let chosen: Vec<RecallHit> = a.recall.get().unwrap_or_default().into_iter().filter(|h| a.attached.contains(&h.id)).collect();
    let prompt = if chosen.is_empty() {
        a.prompt.trim().to_string()
    } else {
        format!("{}\n\n{}", a.prompt.trim(), agentlog::format_recall_context(&chosen))
    };
    let mut opts = StartOpts {
        provider: a.provider,
        project: p.name.clone(),
        cwd: p.path.clone(),
        prompt,
        mode: a.mode,
        model: if setup::supports_agents(a.provider) { None } else { Some(a.model.trim().to_string()).filter(|m| !m.is_empty()) },
        budget_usd,
        setup: a.setup.clone().filter(|_| setup::supports_agents(a.provider)),
        ..Default::default()
    };
    if !a.in_worktree {
        let r = agents().start(opts);
        a.finish_start(r);
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let (project, path, label) = (p.name.clone(), p.path.clone(), a.prompt.trim().to_string());
    std::thread::spawn(move || {
        let r = worktree::create(&project, &path, &label).and_then(|w| {
            opts.cwd = w.path.clone();
            opts.instructions = Some(worktree::instructions(&w));
            opts.worktree = Some(w.clone());
            agents().start(opts).inspect_err(|_| {
                let _ = worktree::remove(&w, true);
            })
        });
        let _ = tx.send(r);
        crate::bg::repaint();
    });
    a.error = None;
    a.starting = Some(rx);
}

pub fn show(ui: &mut egui::Ui, p: &ProjectInfo, st: &mut ProjectState, sig: &mut Signals) {
    let a = &mut st.agents;
    if a.setup.is_none() {
        a.setup = Some(setup::load(&p.name, &p.path));
    }
    if let Some(draft) = a.setup_draft.as_mut() {
        match agent_setup::dialog(ui.ctx(), &p.name, draft) {
            DialogResult::None => {}
            DialogResult::Cancel => a.setup_draft = None,
            DialogResult::Apply => a.setup = a.setup_draft.take(),
            DialogResult::Save => {
                let d = a.setup_draft.take();
                if let Some(d) = &d {
                    match setup::save(&p.name, d) {
                        Ok(()) => sig.toast(format!("Saved as the default for {}", p.name)),
                        Err(e) => sig.error(format!("Could not save the setup: {e}")),
                    }
                }
                a.setup = d;
            }
        }
    }
    super::access::dialog(ui.ctx(), &p.name, &p.path, &mut a.access);
    a.providers.ensure(Duration::from_secs(30), || providers::providers(false));
    let name = p.name.clone();
    a.history.ensure(Duration::from_secs(3), move || agents().history(Some(&name)));
    let provs = a.providers.get().unwrap_or_default();

    // A run Home queued: start it once we know whether the provider is ready.
    if a.auto_start && a.providers.has() {
        a.auto_start = false;
        match provs.iter().find(|x| x.id == a.provider) {
            Some(x) if x.ready && !a.prompt.trim().is_empty() && a.starting.is_none() => launch(p, a),
            Some(x) => a.error = Some(x.reason.clone().unwrap_or_else(|| "The provider isn't ready, so the run didn't start.".into())),
            None => a.error = Some("Claude Code isn't installed, so the run didn't start.".into()),
        }
    }

    if let Some(rx) = &a.starting {
        match rx.try_recv() {
            Ok(r) => {
                a.starting = None;
                a.finish_start(r);
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                a.starting = None;
                a.error = Some("Worktree setup stopped unexpectedly".into());
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => ui.ctx().request_repaint_after(Duration::from_millis(300)),
        }
    }

    // Land on a provider that can actually run.
    if let Some(cur) = provs.iter().find(|x| x.id == a.provider) {
        if !cur.ready {
            if let Some(ok) = provs.iter().find(|x| x.ready) {
                a.provider = ok.id;
            }
        }
    }

    // Debounced shared-memory recall as the prompt takes shape. Best-effort:
    // a dead memory DB must never get in the way of launching a run.
    let q = a.prompt.trim().to_string();
    if q.chars().count() >= 10 && q != a.recall_for && a.edited_at.map(|t| t.elapsed() > Duration::from_millis(500)).unwrap_or(false) {
        a.recall_for = q.clone();
        let project = p.name.clone();
        a.recall.force(move || agentlog::recall(&q, Some(&project), 4).unwrap_or_default());
    } else if q.chars().count() < 10 && a.recall.has() {
        a.recall.clear();
        a.recall_for.clear();
    }
    if a.edited_at.map(|t| t.elapsed() < Duration::from_millis(600)).unwrap_or(false) {
        ui.ctx().request_repaint_after(Duration::from_millis(550));
    }

    egui::SidePanel::left("agents-left")
        .resizable(true)
        .default_width(310.0)
        .width_range(260.0..=520.0)
        .frame(egui::Frame::new().fill(BG).stroke(egui::Stroke::new(1.0_f32, BORDER)).inner_margin(egui::Margin { left: 14, right: 12, top: 14, bottom: 8 }))
        .show_inside(ui, |ui| {
            let list = a.history.get().unwrap_or_default();
            let live = list.iter().filter(|s| s.status.live()).count();
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                ui.label(RichText::new(format!("Runs in {}", p.name)).size(13.5).strong().color(FG));
                if live > 0 {
                    kit::pill(ui, &format!("{live} live"), tint(AMBER, 0.16), AMBER);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if kit::action(ui, Some(kit::ph::PLUS), "New", true, true).on_hover_text("Start a new run in this project").clicked() {
                        a.panel.close();
                    }
                });
            });
            ui.add_space(6.0);
            if list.len() > 6 {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let w = (ui.available_width() - 150.0).max(80.0);
                    text_input(ui, &mut a.run_query, "Filter runs…", w);
                    for f in [RunFilter::All, RunFilter::Live, RunFilter::Failed] {
                        if chip(ui, f.label(), a.run_filter == f, PRIMARY, true).clicked() {
                            a.run_filter = f;
                        }
                    }
                });
                ui.add_space(4.0);
            }
            let q = a.run_query.trim().to_lowercase();
            let filtering = !q.is_empty() || a.run_filter != RunFilter::All;
            // Threads only make sense on the whole list: a filter can keep a
            // follow-up and drop the run it continues.
            let rows: Vec<(&SessionSummary, bool)> = if filtering {
                list.iter()
                    .filter(|s| a.run_filter.keeps(s))
                    .filter(|s| q.is_empty() || s.prompt.to_lowercase().contains(&q) || s.worktree_branch.as_deref().unwrap_or("").to_lowercase().contains(&q))
                    .map(|s| (s, false))
                    .collect()
            } else {
                thread_runs(&list)
            };
            let mut open: Option<String> = None;
            egui::ScrollArea::vertical().id_salt("agent-runs").auto_shrink([false, false]).show(ui, |ui| {
                if list.is_empty() {
                    ui.label(faint("No runs yet. Start one on the right."));
                } else if rows.is_empty() {
                    ui.label(faint("No runs match."));
                }
                for (s, follow_up) in &rows {
                    if session_row(ui, s, a.panel.id.as_deref() == Some(&s.id), false, *follow_up) {
                        open = Some(s.id.clone());
                    }
                }
            });
            if let Some(id) = open {
                a.panel.open(&id);
            }
        });

    egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show_inside(ui, |ui| {
        if a.panel.id.is_none() {
            egui::ScrollArea::vertical().id_salt("agents-new").auto_shrink([false, false]).show(ui, |ui| {
                let w = (ui.available_width() - 48.0).min(780.0);
                let side = ((ui.available_width() - w) / 2.0).max(24.0);
                let top = (ui.available_height() * 0.14).clamp(24.0, 120.0);
                ui.add_space(top);
                ui.horizontal_top(|ui| {
                    ui.add_space(side);
                    ui.allocate_ui_with_layout(egui::vec2(w, 0.0), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                        ui.set_width(w);
                        composer(ui, p, a, &provs, sig);
                        ui.add_space(24.0);
                    });
                });
            });
            return;
        }
        session_view(ui, &mut a.panel, Some(p), sig);
    });
}

fn composer(ui: &mut egui::Ui, p: &ProjectInfo, a: &mut AgentsState, provs: &[ProviderInfo], sig: &mut Signals) {
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(format!("What should happen in {}?", p.name)).size(24.0).strong().color(FG));
        ui.add_space(2.0);
        let place = if a.in_worktree { "in a separate copy of this folder (a worktree)".to_string() } else { "in this folder".to_string() };
        ui.label(RichText::new(format!("The agent works {place}. You'll see each step as it happens.")).size(13.5).color(MUTED));
    });
    ui.add_space(16.0);

    kit::panel(ui, 16, |ui| {
        ui.spacing_mut().item_spacing.y = 12.0;
        // Which CLI: quiet, at the top; most runs never change it.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if provs.is_empty() {
                spinner_label(ui, "Checking CLIs…");
            }
            for pi in provs {
                let label = if pi.ready { pi.id.short().to_string() } else { format!("{} ⚠", pi.id.short()) };
                let r = chip(ui, &label, a.provider == pi.id, PRIMARY, pi.ready);
                let tip = pi.reason.clone().unwrap_or_else(|| format!("{} {}", pi.id.label(), pi.version.clone().unwrap_or_default()));
                if r.on_hover_text(&tip).on_disabled_hover_text(&tip).clicked() {
                    a.provider = pi.id;
                }
            }
        });
        let r = ui.add(
            egui::TextEdit::multiline(&mut a.prompt)
                .frame(false)
                .font(egui::FontId::proportional(15.0))
                .hint_text(RichText::new("Describe the change, or paste an error…").size(15.0).color(MUTED_2))
                .desired_rows(3)
                .desired_width(f32::INFINITY),
        );
        if r.changed() {
            a.edited_at = Some(Instant::now());
        }
        let submit = r.has_focus() && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));

        if let Some(hits) = a.recall.get().filter(|h| !h.is_empty()) {
            egui::Frame::new().fill(BG).stroke(egui::Stroke::new(1.0_f32, BORDER)).corner_radius(8).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(format!("{}  From shared memory. Click to attach as context.", kit::ph::DATABASE)).size(12.0).color(MUTED));
                for h in &hits {
                    let on = a.attached.contains(&h.id);
                    let (resp, _) = row(ui, on, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(kit::icon(if on { kit::ph::CHECK_SQUARE } else { kit::ph::SQUARE }, 14.0, if on { PRIMARY } else { MUTED_2 }));
                            ui.vertical(|ui| {
                                ui.add(egui::Label::new(RichText::new(&h.intent).size(12.5)).truncate());
                                ui.label(faint(format!("{} · {} · {}", h.repo, h.agent, relative_time(h.created_at))));
                            });
                        });
                    });
                    if resp.on_hover_text(h.reasoning.clone().unwrap_or_else(|| h.intent.clone())).clicked() {
                        if on {
                            a.attached.remove(&h.id);
                        } else {
                            a.attached.insert(h.id.clone());
                        }
                    }
                }
            });
        }

        // How much it may do, in plain words.
        let gap = 10.0;
        let cw = ((ui.available_width() - gap * 2.0) / 3.0).floor();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (m, glyph, title, desc) in [
                (Mode::Plan, kit::ph::EYE, "Just look", "Reads and answers. Can't change files. Good for questions and plans."),
                (Mode::Edit, kit::ph::PENCIL_SIMPLE, "Make changes", "Edits files here. Asks before running commands you haven't allowed."),
                (Mode::Full, kit::ph::LIGHTNING, "Full access", "Runs anything without asking. Best with a separate worktree."),
            ] {
                let color = if m == Mode::Full { AMBER } else { PRIMARY };
                if kit::option_card(ui, glyph, title, desc, a.mode == m, cw, color).clicked() {
                    a.mode = m;
                    if m == Mode::Full && !a.in_worktree {
                        a.in_worktree = true;
                    }
                }
            }
        });

        // The team: what the next run uses, and a way to change it.
        if let Some(s) = a.setup.as_mut() {
            let line = if setup::supports_agents(a.provider) {
                s.summary()
            } else {
                match a.model.trim() {
                    "" => "CLI default model".to_string(),
                    m => m.to_string(),
                }
            };
            egui::Frame::new().fill(BG).stroke(egui::Stroke::new(1.0_f32, BORDER)).corner_radius(10).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(kit::icon(kit::ph::USERS, 15.0, MUTED));
                    ui.label(RichText::new("Team").size(13.0).color(MUTED));
                    ui.add_space(4.0);
                    for part in line.split(" · ") {
                        kit::tag(ui, part);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if a.setup_open { "Done" } else { "Change" };
                        if kit::action(ui, None, label, false, true).clicked() {
                            a.setup_open = !a.setup_open;
                        }
                        let budget = match a.budget.trim().trim_start_matches('$').trim() {
                            "" => "no limit".to_string(),
                            b => format!("limit ${b}"),
                        };
                        ui.label(RichText::new(budget).size(12.5).color(MUTED_2));
                    });
                });
                if a.setup_open {
                    ui.add_space(6.0);
                    if agent_setup::composer_block(ui, a.provider, s, &mut a.model, &mut a.budget) {
                        a.setup_draft = Some(s.clone());
                    }
                }
            });
        }

        // What it may run without asking, for Claude runs.
        if a.provider == Provider::Claude && a.mode != Mode::Full {
            egui::Frame::new().fill(BG).stroke(egui::Stroke::new(1.0_f32, BORDER)).corner_radius(10).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(kit::icon(kit::ph::SHIELD_CHECK, 15.0, MUTED));
                    ui.label(RichText::new("Access").size(13.0).color(MUTED));
                    ui.add_space(4.0);
                    let line = if a.mode == Mode::Plan {
                        "read-only commands only".to_string()
                    } else {
                        super::access::summary(&p.name, &p.path)
                    };
                    ui.label(RichText::new(line).size(12.5).color(FG_2));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if kit::action(ui, None, "Manage", false, true).clicked() {
                            a.access.open = true;
                        }
                    });
                });
            });
        }

        let active = provs.iter().find(|x| x.id == a.provider);
        let can = !a.prompt.trim().is_empty() && active.map(|x| x.ready).unwrap_or(false) && a.starting.is_none();
        ui.horizontal(|ui| {
            if a.starting.is_some() {
                spinner_label(ui, "Preparing the worktree…");
            } else {
                let wt_color = if a.in_worktree { FG } else { MUTED };
                ui.checkbox(&mut a.in_worktree, RichText::new("Work on a separate copy (worktree)").size(12.5).color(wt_color)).on_hover_text(
                    "Run on a new branch in its own git worktree, so it cannot collide with your checkout or with another run. \
                     Review, merge or discard the result from the Changes tab.",
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if (kit::action(ui, Some(kit::ph::ARROW_UP), "Start", true, can).on_hover_text(a.mode.hint()).clicked() || (submit && can)) && can {
                    launch(p, a);
                }
                ui.label(RichText::new(if cfg!(target_os = "macos") { "⌘ Enter" } else { "Ctrl Enter" }).size(12.0).color(MUTED_2));
            });
        });
        if a.mode == Mode::Full && !a.in_worktree {
            ui.label(RichText::new("Full access can run any command on your machine, in your own checkout.").size(12.0).color(AMBER));
        }
        if let Some(r) = active.and_then(|x| (!x.ready).then(|| x.reason.clone()).flatten()) {
            ui.label(RichText::new(r).size(12.0).color(AMBER));
        }
        if let Some(e) = &a.error {
            error_note(ui, e);
        }
    });

    // Somewhere to start.
    ui.add_space(14.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
        for sgg in [
            "Explain how this project is put together",
            "Review my uncommitted changes",
            "Find and fix failing tests",
            "What changed since the last release?",
        ] {
            if kit::suggestion(ui, sgg).clicked() {
                a.prompt = sgg.to_string();
                a.mode = if sgg.starts_with("Find and fix") { Mode::Edit } else { Mode::Plan };
                a.edited_at = Some(Instant::now());
            }
        }
    });
    let _ = sig;
}

/// A terminal session has no verdict to report: it is either mid-turn or
/// waiting for its next prompt.
fn status_label(status: AgentStatus, source: Source) -> &'static str {
    match (source, status) {
        (Source::Terminal, AgentStatus::Starting | AgentStatus::Running) => "active",
        (Source::Terminal, AgentStatus::Succeeded | AgentStatus::Cancelled) => "idle",
        _ => status.label(),
    }
}

fn status_color(status: AgentStatus, source: Source) -> egui::Color32 {
    if source == Source::Terminal && status == AgentStatus::Succeeded {
        MUTED_2
    } else {
        agent_color(status)
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// One row in a session list. Returns true when clicked. A follow-up is
/// indented under the run it continues.
fn session_row(ui: &mut egui::Ui, s: &SessionSummary, selected: bool, show_project: bool, follow_up: bool) -> bool {
    let indent = if follow_up { 14.0 } else { 0.0 };
    let color = status_color(s.status, s.source);
    let (resp, _) = row(ui, selected, |ui| {
        ui.horizontal(|ui| {
            ui.add_space(indent);
            if follow_up {
                // An elbow from the run above, drawn so it never depends on a glyph.
                let (r, _) = ui.allocate_exact_size(egui::vec2(8.0, 10.0), egui::Sense::hover());
                let s = egui::Stroke::new(1.0_f32, BORDER_STRONG);
                let corner = egui::pos2(r.left() + 1.0, r.center().y + 1.0);
                ui.painter().line_segment([egui::pos2(corner.x, r.top() - 4.0), corner], s);
                ui.painter().line_segment([corner, egui::pos2(r.right(), corner.y)], s);
            }
            dot(ui, color, s.status.live());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let when = if s.status.live() { format_uptime(Some(s.started_at), now_ms()) } else { relative_time(s.started_at) };
                ui.label(faint(when));
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(truncate(&s.prompt, 120)).size(12.5)).truncate());
                });
            });
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.add_space(indent + 16.0);
            match &s.noon {
                Some(n) => {
                    let c = if n.blocked() { VIOLET } else if n.live && n.needs.is_some() { BLUE } else { color };
                    ui.label(RichText::new(n.state_label()).size(11.0).color(c));
                }
                None => {
                    ui.label(RichText::new(status_label(s.status, s.source)).size(11.0).color(color));
                }
            }
            let mut meta = Vec::new();
            if show_project {
                meta.push(s.project.clone());
            }
            meta.push(s.provider.short().to_string());
            if let Some(n) = &s.noon {
                meta.push(match &n.name {
                    Some(name) => format!("Noon · {name}"),
                    None => "Noon".into(),
                });
                if let Some(k) = n.files_changed.filter(|k| *k > 0) {
                    meta.push(format!("{k} file{} changed", if k == 1 { "" } else { "s" }));
                }
            } else if s.source == Source::Terminal {
                meta.push("terminal".into());
            }
            if s.worktree_branch.is_some() {
                meta.push("worktree".into());
            }
            meta.push(format!("{} tools", s.tool_calls));
            if s.subagents > 0 {
                meta.push(format!("{} subagents", s.subagents));
            }
            match (s.cost_usd, s.budget_usd) {
                (Some(c), Some(b)) => meta.push(format!("${c:.2} / ${b:.2}")),
                (Some(c), None) => meta.push(format!("${c:.2}")),
                _ => {}
            }
            ui.add(egui::Label::new(faint(format!("· {}", meta.join(" · ")))).truncate());
        });
        if let Some(act) = &s.activity {
            ui.horizontal(|ui| {
                ui.add_space(indent + 16.0);
                ui.add(egui::Label::new(RichText::new(act).size(11.0).color(AMBER)).truncate());
            });
        }
    });
    resp.clicked()
}

/* ── Session view ──────────────────────────────────────────────────────── */

enum FeedItem<'a> {
    Msg(&'a AgentMessage),
    Tool(&'a ToolCall),
}

fn session_view(ui: &mut egui::Ui, panel: &mut SessionPanel, project: Option<&ProjectInfo>, sig: &mut Signals) {
    let Some(s) = panel.session() else {
        if panel.archived.loading() {
            spinner_label(ui, "Loading session…");
        } else {
            empty_state(ui, "Session not found", Some("It may have been archived on another machine."));
        }
        return;
    };
    if s.status.live() {
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }
    let terminal = s.source == Source::Terminal;

    // Header: what the run is, where it stands, and what you can do about it.
    let now = now_ms();
    let mut jump_to: Option<String> = None;
    egui::Frame::new().fill(BG).inner_margin(egui::Margin { left: 20, right: 16, top: 12, bottom: 12 }).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if s.ext.noon.is_none() {
                    let (glyph, label) = if panel.show_raw { (kit::ph::BOOK_OPEN, "Story") } else { (kit::ph::TERMINAL, "Raw log") };
                    if kit::action(ui, Some(glyph), label, false, true).on_hover_text("Switch between the readable story and the raw event stream").clicked() {
                        panel.show_raw = !panel.show_raw;
                    }
                }
                if s.ext.noon.is_some() {
                    if kit::action(ui, None, "Open Noon", false, true).on_hover_text("Brings Noon to the front. It cannot be opened on one task from here.").clicked() {
                        if let Err(e) = crate::agents::noon::open_app() {
                            sig.error(e);
                        }
                    }
                } else if terminal {
                    if let Some(sid) = &s.provider_session_id {
                        if kit::action(ui, Some(kit::ph::COPY), "Copy resume command", false, true).on_hover_text("Paste into a terminal to continue this session").clicked() {
                            ui.ctx().copy_text(format!("cd {} && claude --resume {sid}", shell_quote(&s.cwd)));
                            sig.toast("Resume command copied");
                        }
                    }
                } else {
                    if s.status.live() && kit::action(ui, Some(kit::ph::STOP), "Stop", false, true).clicked() && !agents().cancel(&s.id) {
                        sig.error("Session is not running");
                    }
                    if let Some(w) = &s.ext.worktree {
                        if !s.status.live() && std::path::Path::new(&w.path).is_dir() && kit::action(ui, None, "Review changes", true, true).on_hover_text("Diff, merge or discard this worktree").clicked() {
                            sig.open_worktree = Some((w.project.clone(), w.id.clone()));
                        }
                    }
                }
                let (glyph, label, color) = match (terminal, s.status) {
                    (true, AgentStatus::Starting | AgentStatus::Running) => (kit::ph::CIRCLE, "Active", AMBER),
                    (true, _) => (kit::ph::PAUSE, "Idle", MUTED),
                    (_, AgentStatus::Starting | AgentStatus::Running) => (kit::ph::CIRCLE, "Working", AMBER),
                    (_, AgentStatus::Succeeded) => (kit::ph::CHECK, "Done", ACCENT),
                    (_, AgentStatus::Failed) => (kit::ph::X, "Failed", RED),
                    (_, AgentStatus::Cancelled) => (kit::ph::STOP, "Stopped", MUTED),
                    (_, AgentStatus::Interrupted) => (kit::ph::PAUSE, "Interrupted", BLUE),
                };
                kit::state_chip(ui, Some(glyph), label, color);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let title = s.prompt.trim().lines().find(|l| !l.trim().is_empty()).unwrap_or("Untitled run").trim().to_string();
                    ui.add(egui::Label::new(RichText::new(title).size(16.0).strong().color(FG)).truncate());
                });
            });
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let mut bits = vec![s.project.clone(), format!("started {}", relative_time(s.started_at))];
            if let Some(n) = &s.ext.noon {
                bits.push(format!("Noon · {}", n.name.clone().unwrap_or_else(|| "task".into())));
                bits.push(n.state_label().to_string());
            } else if terminal {
                bits.push("from a terminal".into());
            } else if let Some(m) = s.mode {
                bits.push(match m {
                    Mode::Plan => "Just look",
                    Mode::Edit => "Make changes",
                    Mode::Full => "Full access",
                }.into());
            }
            bits.push(s.provider.label().into());
            if let Some(w) = &s.ext.worktree {
                bits.push(format!("worktree {}", w.branch));
            }
            ui.label(RichText::new(bits.join(" · ")).size(12.5).color(MUTED));
            if let Some(from) = &s.resumed_from {
                if ui.add(egui::Button::new(RichText::new(format!("{}  follows an earlier run", kit::ph::ARROW_BEND_UP_LEFT)).size(12.0).color(PRIMARY)).frame(false)).clicked() {
                    jump_to = Some(from.clone());
                }
            }
        });
    });
    if let Some(id) = jump_to {
        panel.open(&id);
        return;
    }
    horizontal_rule(ui);

    // Follow-up (each is a new run resumed from the provider's conversation).
    // Not offered for terminal sessions: the terminal may still have this
    // conversation open, and two writers would fork it.
    let can_follow = !terminal && !s.status.live() && s.provider_session_id.is_some();
    if can_follow {
        // A follow-up resumes the provider's conversation, which the CLIs
        // look up by working directory, so it must run where the original
        // did: in the run's worktree when it had one.
        let cwd = match &s.ext.worktree {
            Some(w) => w.path.clone(),
            None => project.map(|p| p.path.clone()).unwrap_or_else(|| s.cwd.clone()),
        };
        let cwd_ok = s.ext.worktree.as_ref().map(|w| std::path::Path::new(&w.path).is_dir()).unwrap_or(true);
        let follow_mode = panel.follow_mode.or(s.mode).unwrap_or(Mode::Plan);
        egui::TopBottomPanel::bottom(egui::Id::new(("follow", &s.id))).frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::symmetric(12, 8))).show_inside(ui, |ui| {
            if !cwd_ok {
                ui.label(faint("This run's worktree has been merged or discarded, so the conversation cannot be continued here."));
                return;
            }
            let mut start: Option<(String, Mode)> = None;
            if s.status == AgentStatus::Interrupted {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Interrupted when DevDeck stopped.").size(11.5).color(BLUE));
                    if button(ui, "Resume", Variant::Primary, true).on_hover_text("Continue the same conversation, in the same mode").clicked() {
                        start = Some((RESUME_PROMPT.to_string(), s.mode.unwrap_or(Mode::Plan)));
                    }
                });
                ui.add_space(4.0);
            }
            if s.mode == Some(Mode::Plan) && s.status == AgentStatus::Succeeded {
                let plan = s
                    .result
                    .clone()
                    .or_else(|| s.messages.iter().rev().find(|m| m.kind == MessageKind::Text).map(|m| m.text.clone()))
                    .unwrap_or_default();
                let questions = plan_questions(&plan);
                if !questions.is_empty() {
                    panel.answers.resize(questions.len(), String::new());
                    ui.label(RichText::new(format!("{} open question{} in the plan", questions.len(), if questions.len() == 1 { "" } else { "s" })).strong());
                    for (i, q) in questions.iter().enumerate() {
                        ui.add(egui::Label::new(RichText::new(format!("{}. {q}", i + 1)).size(12.0)).wrap());
                        let w = ui.available_width();
                        text_input(ui, &mut panel.answers[i], "Leave blank to use the suggested default", w);
                    }
                    ui.add_space(4.0);
                }
                ui.horizontal(|ui| {
                    ui.label(faint("Plan-only run finished."));
                    let label = if questions.is_empty() { "Approve plan and run" } else { "Approve with these answers" };
                    if button(ui, label, Variant::Primary, true)
                        .on_hover_text("Continue this conversation with permission to edit files, and carry out the plan")
                        .clicked()
                    {
                        start = Some((approve_prompt(&questions, &panel.answers), Mode::Edit));
                    }
                });
                ui.add_space(4.0);
            }
            ui.horizontal(|ui| {
                for m in [Mode::Plan, Mode::Edit, Mode::Full] {
                    let color = if m == Mode::Full { RED } else { ACCENT };
                    if chip(ui, m.label(), follow_mode == m, color, true).on_hover_text(m.hint()).clicked() {
                        panel.follow_mode = Some(m);
                    }
                }
                let w = (ui.available_width() - 100.0).max(120.0);
                let r = text_input(ui, &mut panel.follow_up, "Follow up on this run…", w);
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (button(ui, "Continue", Variant::Primary, !panel.follow_up.trim().is_empty()).clicked() || enter) && !panel.follow_up.trim().is_empty() {
                    start = Some((panel.follow_up.trim().to_string(), follow_mode));
                }
            });
            if let Some((prompt, mode)) = start {
                match continue_run(&s, prompt, mode, Some(cwd.clone())) {
                    Ok(id) => panel.open(&id),
                    Err(e) => panel.error = Some(e),
                }
            }
            if let Some(e) = &panel.error {
                ui.label(RichText::new(e).size(11.0).color(RED));
            }
        });
    }

    if panel.show_raw {
        // Live runs stream from memory; a finished one is read from its event
        // log once per opening.
        let raw = if s.status.live() {
            panel.raw_cache = None;
            agents().raw(&s.id)
        } else {
            panel.raw_cache.get_or_insert_with(|| agents().raw(&s.id)).clone()
        };
        egui::ScrollArea::both().id_salt("raw").auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            egui::Frame::new().inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                if raw.is_empty() {
                    ui.label(faint(if agents().has_log(&s.id) {
                        "The event log for this run is empty."
                    } else {
                        "No raw stream was saved for this run. Runs started before event logging only kept it in memory."
                    }));
                }
                for (line, _) in raw {
                    ui.add(egui::Label::new(RichText::new(truncate(&line, 2000)).monospace().size(11.0).color(if line.starts_with("stderr:") { AMBER } else { MUTED })).extend());
                }
            });
        });
        return;
    }

    // The side: numbers, what changed, and who did the work.
    let side_panel = egui::SidePanel::right(egui::Id::new(("run-side", &s.id)))
        .resizable(true)
        .default_width(290.0)
        .width_range(230.0..=420.0)
        .frame(egui::Frame::new().fill(BG).stroke(egui::Stroke::new(1.0_f32, BORDER)).inner_margin(egui::Margin { left: 16, right: 14, top: 14, bottom: 10 }))
        .show_inside(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("run-side-scroll").auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                let edited: Vec<String> = {
                    let mut seen = HashSet::new();
                    s.tool_calls.iter().filter(|c| c.effect == ToolEffect::Write).filter_map(|c| c.path.clone()).filter(|p| seen.insert(p.clone())).collect()
                };
                let failed = s.tool_calls.iter().filter(|c| c.status == ToolStatus::Error).count();

                side_label(ui, if s.status.live() { "So far" } else { "In total" });
                let w = ((ui.available_width() - 8.0) / 2.0).floor();
                let dur = format_uptime(Some(s.started_at), s.ended_at.unwrap_or(now));
                let cost = match s.usage.cost_usd {
                    Some(c) if c > 0.0 => format!("${c:.2}"),
                    _ if s.provider == Provider::Claude => "plan".to_string(),
                    _ => "n/a".to_string(),
                };
                let tiles = [
                    (s.tool_calls.len().to_string(), "steps"),
                    (dur, "elapsed"),
                    (edited.len().to_string(), "files changed"),
                    (cost, if s.ext.budget_usd.is_some() { "spent of the limit" } else { "spent" }),
                ];
                for pair in tiles.chunks(2) {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        for (v, l) in pair {
                            ui.allocate_ui_with_layout(egui::vec2(w, 0.0), egui::Layout::top_down(egui::Align::LEFT), |ui| {
                                ui.set_width(w);
                                kit::panel(ui, 10, |ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    ui.label(RichText::new(v).size(16.0).strong().color(FG));
                                    ui.label(RichText::new(*l).size(11.5).color(MUTED_2));
                                });
                            });
                        }
                    });
                }
                if failed > 0 {
                    ui.label(RichText::new(format!("{failed} step{} failed", if failed == 1 { "" } else { "s" })).size(12.0).color(RED));
                }
                timeline(ui, &s.tool_calls);

                ui.add_space(6.0);
                side_label(ui, "Files changed");
                if edited.is_empty() {
                    ui.label(RichText::new("None yet.").size(12.5).color(MUTED_2));
                }
                for f in edited.iter().take(14) {
                    let n = s.tool_calls.iter().filter(|c| c.effect == ToolEffect::Write && c.path.as_ref() == Some(f)).count();
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(plural_edits(n)).size(11.5).color(MUTED_2));
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.add(egui::Label::new(mono(crate::util::rel_display(&s.cwd, f)).size(11.5).color(FG_2)).truncate()).on_hover_text(f);
                            });
                        });
                    });
                }
                if edited.len() > 14 {
                    ui.label(faint(format!("and {} more", edited.len() - 14)));
                }

                ui.add_space(6.0);
                side_label(ui, if s.status.live() { "Who's working" } else { "Who worked" });
                fn walk(ui: &mut egui::Ui, s: &AgentSession, parent: Option<&str>, depth: usize, filter: &mut Option<String>) {
                    for n in s.nodes.iter().filter(|n| n.parent_id.as_deref() == parent) {
                        let sel = filter.as_deref() == Some(&n.id);
                        let (resp, _) = row(ui, sel, |ui| {
                            ui.horizontal(|ui| {
                                ui.add_space(depth as f32 * 14.0);
                                let c = match n.status {
                                    NodeStatus::Running => AMBER,
                                    NodeStatus::Done => ACCENT,
                                    NodeStatus::Failed => RED,
                                };
                                dot(ui, c, n.status == NodeStatus::Running);
                                let name = if agent_setup::is_advisor(&n.name) { "Second opinion".to_string() } else { n.name.clone() };
                                ui.label(RichText::new(name).size(12.5).color(FG));
                                agent_setup::node_model(ui, n.model.as_ref());
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(faint(format!("{}", n.tool_calls)));
                                });
                            });
                            if let Some(a) = n.activity.as_ref().or(n.task.as_ref()) {
                                ui.horizontal(|ui| {
                                    ui.add_space(depth as f32 * 14.0 + 14.0);
                                    let c = if n.activity.is_some() { AMBER } else { MUTED };
                                    ui.add(egui::Label::new(RichText::new(a).size(11.0).color(c)).truncate());
                                });
                            }
                        });
                        if resp.on_hover_text("Show only this agent's steps").clicked() {
                            *filter = if sel { None } else { Some(n.id.clone()) };
                        }
                        walk(ui, s, Some(&n.id), depth + 1, filter);
                    }
                }
                walk(ui, &s, None, 0, &mut panel.node_filter);
                if panel.node_filter.is_some() {
                    ui.label(faint("Showing one agent's steps. Click it again to show all."));
                }

                if let Some(setup) = &s.ext.agent_setup {
                    ui.add_space(6.0);
                    side_label(ui, "Team");
                    ui.horizontal_wrapped(|ui| {
                        for part in setup.summary().split(" · ") {
                            kit::tag(ui, part);
                        }
                    });
                }
                ui.add_space(6.0);
                let u = &s.usage;
                let mut tokens = format!("Tokens in {} · out {}", fmt_count(u.input_tokens), fmt_count(u.output_tokens));
                if u.cache_read_tokens > 0 {
                    tokens.push_str(&format!(" · cache {}", fmt_count(u.cache_read_tokens)));
                }
                ui.label(RichText::new(tokens).size(11.5).color(MUTED_2));
                if let Some(m) = &s.model {
                    ui.label(mono(m).size(11.0).color(MUTED_2));
                }
                agent_setup::spend_by_model(ui, &s);
            });
        });

    // The story, in the space left of the side panel. (A right panel shown
    // inside another area does not shrink what a CentralPanel gets, so the
    // story is placed by hand.)
    let mut story_rect = ui.available_rect_before_wrap();
    story_rect.max.x = side_panel.response.rect.min.x;
    ui.scope_builder(egui::UiBuilder::new().max_rect(story_rect), |ui| {
        ui.set_clip_rect(story_rect.intersect(ui.clip_rect()));
        let filter = panel.node_filter.clone();
        let mut items: Vec<(i64, FeedItem)> = Vec::new();
        for m in &s.messages {
            if (panel.show_thinking || m.kind != MessageKind::Thinking) && filter.as_ref().map(|f| &m.node_id == f).unwrap_or(true) {
                items.push((m.at, FeedItem::Msg(m)));
            }
        }
        for c in &s.tool_calls {
            if filter.as_ref().map(|f| &c.node_id == f).unwrap_or(true) {
                items.push((c.started_at, FeedItem::Tool(c)));
            }
        }
        items.sort_by_key(|(t, _)| *t);
        // Consecutive tool calls become one step, so what the agent said
        // stands apart from what it did.
        let mut blocks: Vec<Block> = Vec::new();
        for (_, it) in &items {
            match it {
                FeedItem::Msg(m) => blocks.push(Block::Msg(m)),
                FeedItem::Tool(c) => match blocks.last_mut() {
                    Some(Block::Tools(v)) => v.push(c),
                    _ => blocks.push(Block::Tools(vec![c])),
                },
            }
        }
        let node_name = |id: &str| s.nodes.iter().find(|n| n.id == id).map(|n| n.name.clone()).unwrap_or_default();
        let rel = |p: &str| crate::util::rel_display(&s.cwd, p);
        let has_user_msgs = s.messages.iter().any(|m| m.kind == MessageKind::User);
        let blocked = blocked_commands(&s.tool_calls);
        let last = blocks.len().saturating_sub(1);

        egui::ScrollArea::vertical().id_salt(("feed", &s.id)).auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            // Sized from the story's own rectangle, and centred with a left
            // margin (egui margins are i8, so it is clamped).
            let room = story_rect.width().min(ui.available_width());
            let col = (room - 48.0).clamp(200.0, 780.0);
            let side = ((room - col) / 2.0).clamp(20.0, 120.0);
            egui::Frame::new().inner_margin(egui::Margin { left: side as i8, right: 0, top: 16, bottom: 20 }).show(ui, |ui| {
                ui.set_max_width(col);
                ui.spacing_mut().item_spacing.y = 12.0;
                ui.horizontal(|ui| {
                    ui.checkbox(&mut panel.show_thinking, RichText::new("Show thinking").size(12.0).color(MUTED));
                });

                // Your request, as a message from you.
                if !has_user_msgs && !s.prompt.trim().is_empty() {
                    const PROMPT_CHARS: usize = 400;
                    let long = s.prompt.chars().count() > PROMPT_CHARS;
                    let shown = if long && !panel.prompt_open { truncate(&s.prompt, PROMPT_CHARS) } else { s.prompt.clone() };
                    if you_bubble(ui, &shown, long, panel.prompt_open) {
                        panel.prompt_open = !panel.prompt_open;
                    }
                }
                if blocks.is_empty() {
                    ui.label(RichText::new(if s.ext.noon.is_some() {
                        "Noon reports this task's state, not its conversation. Open Noon to read it."
                    } else if s.status.live() {
                        "Starting up…"
                    } else {
                        "No steps were recorded."
                    }).size(13.0).color(MUTED));
                }
                for (i, block) in blocks.iter().enumerate() {
                    // A box per block, so one over-wide line can never
                    // widen the column for everything after it.
                    let at = ui.cursor().min;
                    let boxed = egui::Rect::from_min_size(at, egui::vec2(col, f32::INFINITY));
                    let used = ui.scope_builder(egui::UiBuilder::new().max_rect(boxed), |ui| {
                        ui.set_clip_rect(boxed.intersect(ui.clip_rect()));
                    match block {
                        Block::Msg(m) => match m.kind {
                            MessageKind::User => {
                                you_bubble(ui, &m.text, false, false);
                            }
                            MessageKind::Thinking => {
                                ui.add(egui::Label::new(RichText::new(&m.text).size(12.5).color(MUTED_2).italics()).wrap().selectable(true));
                            }
                            MessageKind::Text => {
                                if m.node_id != "root" {
                                    ui.label(RichText::new(format!("{}  {}", kit::ph::USERS, node_name(&m.node_id))).size(11.5).color(PRIMARY));
                                }
                                super::markdown::show(ui, &m.text, 14.0, FG);
                            }
                        },
                        Block::Tools(group) => {
                            let growing = i == last && s.status.live();
                            story_step(ui, &s, group, growing, &rel, &node_name, panel, sig);
                        }
                    }
                    })
                    .response
                    .rect;
                    // Advance by the block's height only.
                    ui.advance_cursor_after_rect(egui::Rect::from_min_size(at, egui::vec2(0.0, used.height())));
                    ui.add_space(12.0);
                }

                // A question this run is paused on right now.
                for p in crate::agents::approvals::pending_for(&s.id) {
                    super::access::approval_card(ui, &p, false);
                }

                // What went wrong, said plainly at the end.
                if !blocked.is_empty() {
                    let can_retry = !terminal && !s.status.live() && s.provider_session_id.is_some();
                    let n = blocked.len();
                    let retry = note(ui, AMBER, kit::ph::SHIELD_WARNING, &format!("{n} command{} needed your approval and didn't run", if n == 1 { "" } else { "s" }), |ui| {
                        for c in blocked.iter().take(4) {
                            ui.add(egui::Label::new(mono(truncate(c, 110)).size(11.5).color(FG_2)).truncate());
                        }
                        if n > 4 {
                            ui.label(faint(format!("and {} more", n - 4)));
                        }
                        can_retry && kit::action(ui, Some(kit::ph::CHECK), &format!("Allow these in {} and set up a follow-up", s.project), true, true).on_hover_text("Saves a rule for each command in the project's Access settings, then fills in the follow-up below. Nothing runs until you press Continue.").clicked()
                    });
                    if retry {
                        for c in &blocked {
                            let _ = crate::agents::access::allow_always(&s.project, &crate::agents::access::suggest("Bash", Some(c)));
                        }
                        panel.follow_mode = Some(Mode::Edit);
                        panel.follow_up = format!(
                            "These commands were blocked earlier because they needed approval. Run them now and report the results:\n{}",
                            blocked.iter().map(|c| format!("- {c}")).collect::<Vec<_>>().join("\n")
                        );
                    }
                }
                if let Some(e) = &s.error {
                    note(ui, RED, kit::ph::WARNING_CIRCLE, "The run stopped with an error", |ui| {
                        ui.add(egui::Label::new(RichText::new(e).size(12.5).color(FG_2)).wrap().selectable(true));
                        false
                    });
                } else if let Some(r) = s.result.as_ref().filter(|r| !s.status.live() && !s.messages.iter().any(|m| m.text.trim() == r.trim())) {
                    note(ui, ACCENT, kit::ph::CHECK_CIRCLE, "Result", |ui| {
                        super::markdown::show(ui, r, 13.5, FG);
                        false
                    });
                }
                if s.status.live() && !matches!(blocks.last(), Some(Block::Tools(_))) {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(12.0).color(AMBER));
                        ui.label(RichText::new("Working…").size(12.5).color(MUTED));
                    });
                }
            });
        });
    });
}

fn side_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text.to_uppercase()).size(11.0).color(MUTED_2));
}

fn plural_edits(n: usize) -> String {
    if n == 1 { "1 edit".into() } else { format!("{n} edits") }
}

/// Your words in the story, right-aligned like a message you sent.
/// Returns true when "Show all/less" was clicked.
fn you_bubble(ui: &mut egui::Ui, text: &str, long: bool, open: bool) -> bool {
    let mut toggled = false;
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
        let max = (ui.available_width() * 0.8).max(240.0);
        egui::Frame::new()
            .fill(SURFACE_2)
            .stroke(egui::Stroke::new(1.0_f32, BORDER))
            .corner_radius(egui::CornerRadius { nw: 14, ne: 14, sw: 14, se: 4 })
            .inner_margin(egui::Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_max_width(max);
                ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                    ui.add(egui::Label::new(RichText::new(text).size(14.0).color(FG)).wrap().selectable(true));
                    if long && ui.add(egui::Button::new(RichText::new(if open { "Show less" } else { "Show all" }).size(12.0).color(PRIMARY)).frame(false)).clicked() {
                        toggled = true;
                    }
                });
            });
    });
    toggled
}

/// A highlighted note in the story: a coloured icon, a heading, and a body.
fn note(ui: &mut egui::Ui, color: egui::Color32, glyph: &str, title: &str, body: impl FnOnce(&mut egui::Ui) -> bool) -> bool {
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(egui::Stroke::new(1.0_f32, BORDER))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.label(kit::icon(glyph, 16.0, color));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.label(RichText::new(title).size(13.5).strong().color(color));
                    body(ui)
                })
                .inner
            })
            .inner
        })
        .inner
}

/// One step of the story: a marker, a sentence, a meta line, file chips.
/// Clicking it opens the tool calls behind it.
#[allow(clippy::too_many_arguments)]
fn story_step(
    ui: &mut egui::Ui,
    s: &AgentSession,
    group: &[&ToolCall],
    growing: bool,
    rel: &dyn Fn(&str) -> String,
    node_name: &dyn Fn(&str) -> String,
    panel: &mut SessionPanel,
    sig: &mut Signals,
) {
    let Some(first) = group.first() else { return };
    let step = super::story::describe(group, rel, now_ms());
    let open = panel.flipped_groups.contains(&first.id);
    let live = growing || step.running;
    let marker = if live { AMBER } else if step.failed > 0 { RED } else { ACCENT };
    let inner = egui::Frame::new().inner_margin(egui::Margin { left: 26, right: 0, top: 2, bottom: 2 }).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(kit::icon(if open { kit::ph::CARET_UP } else { kit::ph::CARET_DOWN }, 12.0, MUTED_2));
                let meta = if live { format!("{} · working", step.meta) } else { step.meta.clone() };
                ui.label(RichText::new(meta).size(12.0).color(if step.failed > 0 { RED } else { MUTED_2 }));
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(&step.title).size(13.5).color(FG)).truncate()).on_hover_text(&step.title);
                });
            });
        });
        if step.failed > 0 && !open {
            if let Some(why) = group.iter().find(|c| c.status == ToolStatus::Error).and_then(|c| c.result.as_deref()) {
                ui.add(egui::Label::new(RichText::new(crate::util::first_line(why, 240)).size(12.0).color(RED)).truncate());
            }
        }
        if !step.files.is_empty() && !open {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                for (f, edited) in step.files.iter().take(4) {
                    let name = f.rsplit('/').next().unwrap_or(f);
                    let text = if *edited { format!("{name}  edited") } else { name.to_string() };
                    file_chip(ui, &text, *edited).on_hover_text(f);
                }
                if step.files.len() > 4 {
                    ui.label(faint(format!("+{} more", step.files.len() - 4)));
                }
            });
        }
    });
    let r = inner.response.rect;
    let resp = ui.interact(r, egui::Id::new(("step", &first.id)), egui::Sense::click());
    let hover = ui.ctx().animate_bool(resp.id.with("h"), resp.hovered());
    if hover > 0.0 {
        ui.painter().rect_filled(r.expand2(egui::vec2(6.0, 2.0)), egui::CornerRadius::same(8), tint(SURFACE_2, 0.6 * hover));
    }
    let c = egui::pos2(r.left() + 7.0, r.top() + 12.0);
    if live {
        let t = ui.input(|i| i.time) as f32;
        ui.painter().circle_filled(c, 8.0, tint(AMBER, 0.15 + 0.15 * (t * 3.0).sin().abs()));
        ui.painter().circle_filled(c, 5.0, AMBER);
        ui.ctx().request_repaint_after(Duration::from_millis(50));
    } else {
        ui.painter().circle_stroke(c, 5.0, egui::Stroke::new(2.0_f32, marker));
    }
    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !panel.flipped_groups.remove(&first.id) {
        panel.flipped_groups.insert(first.id.clone());
    }
    if open {
        let inner = egui::Frame::new().inner_margin(egui::Margin { left: 26, right: 0, top: 0, bottom: 4 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 1.0;
            for c in group {
                tool_row(ui, s, c, node_name, &mut panel.open_tools, sig);
            }
        });
        let r = inner.response.rect;
        ui.painter().vline(r.left() + 7.0, r.y_range(), egui::Stroke::new(1.0_f32, BORDER_STRONG));
    }
}

fn file_chip(ui: &mut egui::Ui, text: &str, edited: bool) -> egui::Response {
    egui::Frame::new()
        .fill(SURFACE_2)
        .stroke(egui::Stroke::new(1.0_f32, BORDER))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(7, 2))
        .show(ui, |ui| ui.label(mono(text).size(11.5).color(if edited { FG } else { FG_2 })))
        .response
}

/// A strip of the run's tool calls in order: tall marks for writes,
/// commands and subagents, short ones for reads, red for failures.
fn timeline(ui: &mut egui::Ui, calls: &[ToolCall]) {
    if calls.len() < 2 {
        return;
    }
    ui.add_space(4.0);
    let w = ui.available_width().min(super::markdown::MEASURE + 140.0);
    let h = 14.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
    let n = calls.len();
    let bw = w / n as f32;
    let gap = if bw > 4.0 { 1.0 } else { 0.0 };
    let painter = ui.painter_at(rect);
    for (i, c) in calls.iter().enumerate() {
        let (color, tall) = match (c.status, c.effect) {
            (ToolStatus::Error, _) => (RED, true),
            (ToolStatus::Running, _) => (AMBER, true),
            (_, ToolEffect::Write) => (ACCENT, true),
            (_, ToolEffect::Execute) => (BLUE, true),
            (_, ToolEffect::Delegate) => (VIOLET, true),
            (_, ToolEffect::Network) => (AMBER, false),
            _ => (MUTED_2, false),
        };
        let x = rect.left() + i as f32 * bw;
        let top = if tall { rect.top() } else { rect.top() + h * 0.45 };
        let r = egui::Rect::from_min_max(egui::pos2(x, top), egui::pos2(x + (bw - gap).max(1.0), rect.bottom()));
        painter.rect_filled(r, 1.0, color);
    }
    if let Some(pos) = resp.hover_pos() {
        let i = (((pos.x - rect.left()) / bw) as usize).min(n - 1);
        let c = &calls[i];
        resp.on_hover_text(format!(
            "#{} {} · {}\n\ngreen write · blue command · violet subagent · red failed · grey read",
            i + 1,
            c.name,
            truncate(&c.summary, 90)
        ));
    }
}

/// Commands that failed because they needed a permission the run did not
/// have, as their summaries.
fn blocked_commands(calls: &[ToolCall]) -> Vec<String> {
    calls
        .iter()
        .filter(|c| c.status == ToolStatus::Error)
        .filter(|c| {
            let r = c.result.as_deref().unwrap_or("").to_lowercase();
            r.contains("requires approval")
                || r.contains("permission")
                || r.contains("was blocked")
                || r.contains("not allowed")
                || r.contains("denied")
                || r.contains("haven't granted")
        })
        .map(|c| if c.summary.is_empty() { c.name.clone() } else { c.summary.clone() })
        .collect()
}

/// The questions a plan ends on ("Two decisions I need from you: 1. …?"),
/// as one line each. Empty when the plan asks nothing.
fn plan_questions(text: &str) -> Vec<String> {
    fn item(t: &str) -> Option<&str> {
        let t = t.trim_start();
        for m in ["- ", "* ", "• "] {
            if let Some(r) = t.strip_prefix(m) {
                return Some(r);
            }
        }
        let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 && digits < 3 {
            let rest = &t[digits..];
            if let Some(r) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
                return Some(r);
            }
        }
        None
    }
    fn question(body: &str) -> String {
        let b = body.replace("**", "");
        match b.find('?') {
            Some(i) => b[..=i].trim().to_string(),
            None => truncate(b.trim(), 160),
        }
    }
    let mut out = Vec::new();
    let mut in_section = false;
    for line in text.lines() {
        let t = line.trim();
        let lower = t.to_lowercase();
        if t.ends_with(':') && ["decision", "question", "need from you", "need you to", "confirm"].iter().any(|k| lower.contains(k)) {
            in_section = true;
            out.clear();
            continue;
        }
        let indented = line.starts_with("  ") || line.starts_with('\t');
        if !in_section || t.is_empty() || (indented && item(t).is_none()) {
            continue;
        }
        match item(t) {
            Some(body) => out.push(question(body)),
            None if !out.is_empty() => in_section = false,
            None => {}
        }
    }
    if out.is_empty() {
        out = text.lines().filter_map(item).filter(|b| b.contains('?')).map(question).collect();
    }
    out.retain(|q| !q.is_empty());
    out.truncate(6);
    out
}

fn approve_prompt(questions: &[String], answers: &[String]) -> String {
    let mut p = APPROVE_PROMPT.to_string();
    if questions.is_empty() {
        return p;
    }
    let given: Vec<String> = questions
        .iter()
        .zip(answers)
        .filter(|(_, a)| !a.trim().is_empty())
        .map(|(q, a)| format!("- {q}\n  {}", a.trim()))
        .collect();
    if given.is_empty() {
        p.push_str("\n\nUse your suggested defaults for the open questions.");
    } else {
        p.push_str("\n\nMy answers to your questions:\n");
        p.push_str(&given.join("\n"));
        if given.len() < questions.len() {
            p.push_str("\n\nFor anything I didn't answer, use your suggested default.");
        }
    }
    p
}

enum Block<'a> {
    Msg(&'a AgentMessage),
    Tools(Vec<&'a ToolCall>),
}

/// Groups longer than this fold to a one-line summary once they are finished.
const FOLD_TOOLS_OVER: usize = 6;
/// Most of a tool result shown in the feed; the rest is in the raw stream.
const TOOL_RESULT_CHARS: usize = 20_000;

/// "Read 5 · Edit 3 · Bash 2", most used first.
fn tool_breakdown(group: &[&ToolCall]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for c in group {
        match counts.iter_mut().find(|(n, _)| *n == c.name) {
            Some(e) => e.1 += 1,
            None => counts.push((&c.name, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1));
    let mut parts: Vec<String> = counts.iter().take(4).map(|(n, k)| format!("{n} {k}")).collect();
    if counts.len() > 4 {
        parts.push(format!("+{} more", counts.len() - 4));
    }
    parts.join(" · ")
}

#[allow(clippy::too_many_arguments)]
fn tool_group(
    ui: &mut egui::Ui,
    s: &AgentSession,
    group: &[&ToolCall],
    growing: bool,
    node_name: &dyn Fn(&str) -> String,
    open_tools: &mut HashSet<String>,
    flipped: &mut HashSet<String>,
    sig: &mut Signals,
) {
    let Some(first) = group.first() else { return };
    let foldable = group.len() > FOLD_TOOLS_OVER;
    let folded = foldable && ((!growing) ^ flipped.contains(&first.id));
    let inner = egui::Frame::new().inner_margin(egui::Margin { left: 8, right: 0, top: 0, bottom: 0 }).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 1.0;
        if foldable {
            let failed = group.iter().filter(|c| c.status == ToolStatus::Error).count();
            let took: i64 = group.iter().filter_map(|c| c.ended_at.map(|e| e - c.started_at)).sum();
            let (resp, _) = row(ui, false, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(if folded { "⏵" } else { "⏷" }).size(10.0).color(MUTED_2));
                    ui.label(RichText::new(format!("{} tool calls", group.len())).size(11.5).color(MUTED));
                    if failed > 0 {
                        ui.label(RichText::new(format!("{failed} failed")).size(11.0).color(RED));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(faint(fmt_dur(took)));
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(faint(tool_breakdown(group))).truncate());
                        });
                    });
                });
            });
            if resp.clicked() && !flipped.remove(&first.id) {
                flipped.insert(first.id.clone());
            }
        }
        if folded {
            return;
        }
        for c in group {
            tool_row(ui, s, c, node_name, open_tools, sig);
        }
    });
    // A rule down the side marks the group as one stretch of work.
    let r = inner.response.rect;
    ui.painter().vline(r.left() + 1.0, r.y_range(), egui::Stroke::new(1.0_f32, BORDER_STRONG));
}

fn tool_row(ui: &mut egui::Ui, s: &AgentSession, c: &ToolCall, node_name: &dyn Fn(&str) -> String, open_tools: &mut HashSet<String>, sig: &mut Signals) {
    let open = open_tools.contains(&c.id);
    let (resp, _) = row(ui, open, |ui| {
        ui.horizontal(|ui| {
            let col = match c.status {
                ToolStatus::Running => AMBER,
                ToolStatus::Ok => ACCENT,
                ToolStatus::Error => RED,
            };
            dot(ui, col, c.status == ToolStatus::Running);
            let ecol = match c.effect {
                ToolEffect::Write => AMBER,
                ToolEffect::Execute => VIOLET,
                ToolEffect::Network => BLUE,
                ToolEffect::Delegate => BLUE,
                _ => MUTED,
            };
            let advisor = c.effect == ToolEffect::Delegate && s.nodes.iter().any(|n| n.id == c.id && agent_setup::is_advisor(&n.name));
            if advisor {
                ui.label(mono("Advisor").size(11.5).color(AMBER));
            } else {
                ui.label(mono(&c.name).size(11.5).color(ecol));
            }
            if c.node_id != "root" {
                ui.label(RichText::new(node_name(&c.node_id)).size(10.5).color(BLUE));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                match c.ended_at {
                    Some(end) => ui.label(faint(fmt_dur(end - c.started_at))),
                    None => ui.label(RichText::new(fmt_dur(now_ms() - c.started_at)).size(11.0).color(AMBER)),
                };
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(mono(&c.summary).size(11.5).color(FG)).truncate());
                });
            });
        });
        // A failure says why without needing to be opened.
        if c.status == ToolStatus::Error && !open {
            if let Some(res) = &c.result {
                ui.horizontal(|ui| {
                    ui.add_space(16.0);
                    ui.add(egui::Label::new(RichText::new(crate::util::first_line(res, 240)).size(11.0).color(RED)).truncate());
                });
            }
        }
    });
    if resp.clicked() && !open_tools.remove(&c.id) {
        open_tools.insert(c.id.clone());
    }
    if !open {
        return;
    }
    egui::Frame::new().inner_margin(egui::Margin { left: 24, right: 8, top: 2, bottom: 8 }).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.add(egui::Label::new(mono(&c.summary).size(11.5).color(FG)).wrap().selectable(true));
        if let Some(p) = &c.path {
            let shown = crate::util::rel_display(&s.cwd, p);
            if !c.summary.contains(&shown) {
                ui.add(egui::Label::new(mono(shown).size(11.0).color(MUTED)).wrap().selectable(true));
            }
        }
        match c.result.as_deref().filter(|r| !r.trim().is_empty()) {
            Some(res) => {
                let total = res.chars().count();
                let shown: String = res.chars().take(TOOL_RESULT_CHARS).collect();
                egui::Frame::new().fill(SURFACE).stroke(egui::Stroke::new(1.0_f32, BORDER)).corner_radius(5).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().id_salt(("tool-result", &c.id)).max_height(240.0).show(ui, |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(shown).monospace().size(11.0).color(if c.status == ToolStatus::Error { RED } else { MUTED }))
                                .wrap()
                                .selectable(true),
                        );
                    });
                });
                ui.horizontal(|ui| {
                    if small_button(ui, "Copy output").clicked() {
                        ui.ctx().copy_text(res.to_string());
                        sig.toast("Output copied");
                    }
                    if total > TOOL_RESULT_CHARS {
                        ui.label(faint(format!("Showing the first {} of {} characters. Raw has the rest.", fmt_count(TOOL_RESULT_CHARS as i64), fmt_count(total as i64))));
                    }
                });
            }
            None => {
                ui.label(faint(if c.status == ToolStatus::Running { "Still running…" } else { "No output was recorded for this call." }));
            }
        }
    });
}

trait ItalicIf {
    fn italics_if(self, b: bool) -> Self;
}
impl ItalicIf for RichText {
    fn italics_if(self, b: bool) -> Self {
        if b {
            self.italics()
        } else {
            self
        }
    }
}

/* ── All runs (cross-project) ──────────────────────────────────────────── */

#[derive(Default)]
pub struct RunsState {
    history: Loader<Vec<SessionSummary>>,
    filter: String,
    status: Option<&'static str>,
    place: Option<&'static str>,
    panel: SessionPanel,
    error: Option<String>,
}

impl RunsState {
    pub fn open(&mut self, id: &str) {
        self.panel.open(id);
    }

    /// Open the hub filtered to what is waiting on you.
    pub fn show_needs(&mut self) {
        self.status = Some("needs");
    }
}

enum CardAction {
    /// Bring Noon to the front: its tasks are answered there.
    OpenNoon,
    Open(String),
    Continue(String, &'static str, Mode),
}

fn kpi(ui: &mut egui::Ui, value: String, color: egui::Color32, label: &str) {
    egui::Frame::new().fill(SURFACE).stroke(egui::Stroke::new(1.0_f32, BORDER_STRONG)).corner_radius(8).inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
        ui.set_min_width(170.0);
        ui.vertical(|ui| {
            ui.label(RichText::new(value).monospace().size(20.0).strong().color(color));
            ui.label(faint(label));
        });
    });
}

fn need_card(ui: &mut egui::Ui, n: &inbox::Need, act: &mut Option<CardAction>) {
    let color = match n.kind {
        inbox::NeedKind::PlanReady => VIOLET,
        inbox::NeedKind::Interrupted => BLUE,
        inbox::NeedKind::BudgetReached => RED,
        inbox::NeedKind::NoonApproval | inbox::NeedKind::NoonQuestion => VIOLET,
    };
    egui::Frame::new().fill(SURFACE).stroke(egui::Stroke::new(1.0_f32, tint(color, 0.45))).corner_radius(10).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
        ui.set_width(300.0);
        ui.vertical(|ui| need_card_body(ui, n, color, act));
    });
}

fn need_card_body(ui: &mut egui::Ui, n: &inbox::Need, color: egui::Color32, act: &mut Option<CardAction>) {
    {
        ui.horizontal(|ui| {
            badge(ui, n.kind.label(), color);
            ui.label(faint(format!("{} · {}", n.run.project, relative_time(n.run.started_at))));
        });
        ui.add(egui::Label::new(RichText::new(truncate(&n.run.prompt, 90)).strong().size(13.0)).wrap());
        let detail = match n.kind {
            inbox::NeedKind::PlanReady => {
                let place = if n.run.worktree_path.is_some() { "in its worktree" } else { "in the project checkout" };
                format!("Nothing has changed yet. Approving runs the plan {place}.")
            }
            inbox::NeedKind::Interrupted => format!("DevDeck stopped {} tool calls in. The conversation can continue where it stopped.", n.run.tool_calls),
            inbox::NeedKind::BudgetReached => format!(
                "Stopped at ${:.2} of its ${:.2} budget.",
                n.run.cost_usd.unwrap_or(0.0),
                n.run.budget_usd.unwrap_or(0.0)
            ),
            inbox::NeedKind::NoonApproval => "This Noon task is stopped at a permission prompt. Only Noon can answer it.".to_string(),
            inbox::NeedKind::NoonQuestion => "This Noon task asked a question and is waiting. Only Noon can answer it.".to_string(),
        };
        ui.label(muted(detail).size(12.0));
        ui.horizontal(|ui| {
            match n.kind {
                inbox::NeedKind::PlanReady => {
                    if button(ui, "Approve and run", Variant::Primary, true).clicked() {
                        *act = Some(CardAction::Continue(n.run.id.clone(), APPROVE_PROMPT, Mode::Edit));
                    }
                }
                inbox::NeedKind::Interrupted => {
                    if button(ui, "Resume", Variant::Primary, true).clicked() {
                        *act = Some(CardAction::Continue(n.run.id.clone(), RESUME_PROMPT, n.run.mode.unwrap_or(Mode::Plan)));
                    }
                }
                inbox::NeedKind::BudgetReached => {
                    let label = format!("Continue with a new ${:.2}", n.run.budget_usd.unwrap_or(0.0));
                    if button(ui, &label, Variant::Default, n.run.resumable).on_hover_text("A follow-up run with the same budget again").clicked() {
                        *act = Some(CardAction::Continue(n.run.id.clone(), BUDGET_PROMPT, n.run.mode.unwrap_or(Mode::Edit)));
                    }
                }
                inbox::NeedKind::NoonApproval | inbox::NeedKind::NoonQuestion => {
                    if button(ui, "Open Noon", Variant::Primary, true).clicked() {
                        *act = Some(CardAction::OpenNoon);
                    }
                }
            }
            if button(ui, "Open run", Variant::Default, true).clicked() {
                *act = Some(CardAction::Open(n.run.id.clone()));
            }
        });
    }
}

pub fn all_runs(ui: &mut egui::Ui, rs: &mut RunsState, sig: &mut Signals) {
    rs.history.ensure(Duration::from_secs(3), || agents().history(None));
    let list = rs.history.get().unwrap_or_default();
    let now = now_ms();
    let stats = inbox::stats(&list, now, inbox::today_start());
    let needs = inbox::needs_you(&list, now);
    let needs_ids: HashSet<String> = needs.iter().map(|n| n.run.id.clone()).collect();
    let mut act: Option<CardAction> = None;

    // Reading a run: a slim bar back to the board, and the run gets the page.
    if rs.panel.id.is_some() {
        egui::TopBottomPanel::top("runs-hub-bar").frame(egui::Frame::new().fill(BG).stroke(egui::Stroke::new(1.0_f32, BORDER)).inner_margin(egui::Margin::symmetric(20, 10))).show_inside(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                if kit::action(ui, Some(kit::ph::ARROW_LEFT), "Back to board", false, true).clicked() {
                    rs.panel.close();
                }
                if let Some(s) = rs.panel.session() {
                    ui.label(RichText::new(format!("in {}", s.project)).size(12.5).color(MUTED));
                    if kit::quiet(ui, &format!("Open in {}", s.project)).clicked() {
                        sig.open_session = Some((s.project.clone(), s.id.clone()));
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(format!("{} live · {} waiting on you · ${:.2} today", stats.live, stats.needs_you, stats.spent_today.max(0.0))).size(12.5).color(MUTED));
                });
            });
        });
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show_inside(ui, |ui| session_view(ui, &mut rs.panel, None, sig));
        return;
    }

    egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin { left: 28, right: 28, top: 18, bottom: 12 })).show_inside(ui, |ui| {
        // Header
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new("Runs").size(20.0).strong().color(FG));
                let mut sub = format!("Every agent run across your projects · ${:.2} today · {} this week", stats.spent_today.max(0.0), stats.runs_week);
                if stats.failed_week > 0 {
                    sub.push_str(&format!(" · {} failed", stats.failed_week));
                }
                ui.label(RichText::new(sub).size(13.0).color(MUTED));
            });
        });
        ui.add_space(12.0);
        // Search and filters
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            text_input(ui, &mut rs.filter, "Search prompts, projects, branches", 300.0);
            ui.add_space(4.0);
            for (label, key) in [("Everything", None), ("From DevDeck", Some("devdeck")), ("From a terminal", Some("terminal")), ("Noon", Some("noon"))] {
                if chip(ui, label, rs.status == key, PRIMARY, true).clicked() {
                    rs.status = key;
                }
            }
            ui.add_space(6.0);
            for (label, key) in [("Anywhere", None), ("Worktrees", Some("wt")), ("Checkouts", Some("co"))] {
                if chip(ui, label, rs.place == key, PRIMARY, true).clicked() {
                    rs.place = key;
                }
            }
        });
        if let Some(e) = &rs.error {
            error_note(ui, e);
        }
        ui.add_space(12.0);

        let f = rs.filter.to_lowercase();
        let keep = |s: &SessionSummary| {
            (f.is_empty()
                || s.prompt.to_lowercase().contains(&f)
                || s.project.to_lowercase().contains(&f)
                || s.worktree_branch.as_deref().map(|b| b.to_lowercase().contains(&f)).unwrap_or(false))
                && match rs.status {
                    Some("devdeck") => s.source == Source::DevDeck,
                    Some("terminal") => s.source == Source::Terminal && s.noon.is_none(),
                    Some("noon") => s.noon.is_some(),
                    _ => true,
                }
                && match rs.place {
                    Some("wt") => s.worktree_path.is_some(),
                    Some("co") => s.worktree_path.is_none(),
                    _ => true,
                }
        };
        let today = inbox::today_start();
        let waiting: Vec<&inbox::Need> = needs.iter().filter(|n| keep(&n.run)).collect();
        let asks: Vec<_> = crate::agents::approvals::pending().into_iter().filter(|p| f.is_empty() || p.project.to_lowercase().contains(&f)).collect();
        let working: Vec<&SessionSummary> = list.iter().filter(|s| s.status.live() && !needs_ids.contains(&s.id) && keep(s)).collect();
        let finished: Vec<&SessionSummary> = list
            .iter()
            .filter(|s| !s.status.live() && !needs_ids.contains(&s.id) && s.ended_at.unwrap_or(s.started_at) >= today && keep(s))
            .collect();
        let earlier: Vec<&SessionSummary> = list
            .iter()
            .filter(|s| !s.status.live() && !needs_ids.contains(&s.id) && s.ended_at.unwrap_or(s.started_at) < today && keep(s))
            .collect();

        // The board: four columns, each scrolling on its own.
        let gap = 14.0;
        let w = ((ui.available_width() - gap * 3.0) / 4.0).floor().max(180.0);
        let h = ui.available_height();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            board_column(ui, "waiting", "Waiting on you", VIOLET, waiting.len() + asks.len(), w, h, |ui| {
                for p in &asks {
                    super::access::approval_card(ui, p, true);
                }
                if waiting.is_empty() && asks.is_empty() {
                    ui.label(RichText::new("Nothing is waiting on you.").size(12.5).color(MUTED_2));
                }
                for n in &waiting {
                    board_card(ui, &n.run, Some(n), &mut act, &mut rs.panel);
                }
            });
            board_column(ui, "working", "Working", AMBER, working.len(), w, h, |ui| {
                if working.is_empty() {
                    ui.label(RichText::new("No agents are running.").size(12.5).color(MUTED_2));
                }
                for s in &working {
                    board_card(ui, s, None, &mut act, &mut rs.panel);
                }
            });
            board_column(ui, "finished", "Finished today", ACCENT, finished.len(), w, h, |ui| {
                if finished.is_empty() {
                    ui.label(RichText::new("Nothing has finished today.").size(12.5).color(MUTED_2));
                }
                for s in &finished {
                    board_card(ui, s, None, &mut act, &mut rs.panel);
                }
            });
            board_column(ui, "earlier", "Earlier", MUTED_2, earlier.len(), w, h, |ui| {
                for s in earlier.iter().take(60) {
                    board_card(ui, s, None, &mut act, &mut rs.panel);
                }
                if earlier.len() > 60 {
                    ui.label(faint(format!("{} older runs. Search to find them.", earlier.len() - 60)));
                }
                if earlier.is_empty() {
                    match crate::agents::noon::error().filter(|_| rs.status == Some("noon")) {
                        Some(e) => warn_note(ui, &e),
                        None => {
                            ui.label(RichText::new("No earlier runs.").size(12.5).color(MUTED_2));
                        }
                    }
                }
            });
        });
    });

    match act {
        Some(CardAction::Open(id)) => rs.panel.open(&id),
        Some(CardAction::OpenNoon) => {
            if let Err(e) = crate::agents::noon::open_app() {
                sig.error(e);
            }
        }
        Some(CardAction::Continue(id, prompt, mode)) => match agents().load(&id) {
            Some(s) => match continue_run(&s, prompt.to_string(), mode, None) {
                Ok(new_id) => {
                    rs.error = None;
                    rs.panel.open(&new_id);
                    rs.history.invalidate();
                }
                Err(e) => rs.error = Some(e),
            },
            None => rs.error = Some("That run could not be loaded".into()),
        },
        None => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn board_column(ui: &mut egui::Ui, id: &str, title: &str, color: egui::Color32, count: usize, w: f32, h: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(egui::vec2(w, h), egui::Layout::top_down(egui::Align::LEFT), |ui| {
        ui.set_width(w);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 7.0;
            dot(ui, color, id == "working" && count > 0);
            ui.label(RichText::new(title).size(13.5).strong().color(FG));
            ui.label(RichText::new(count.to_string()).monospace().size(11.5).color(MUTED_2));
        });
        ui.add_space(6.0);
        egui::ScrollArea::vertical().id_salt(("board", id)).auto_shrink([false, false]).max_height(h - 30.0).show(ui, |ui| {
            ui.set_width(w - 8.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            add(ui);
        });
    });
}

/// One run on the board: its prompt, where and how it ran, and what you can do.
fn board_card(ui: &mut egui::Ui, s: &SessionSummary, need: Option<&inbox::Need>, act: &mut Option<CardAction>, panel: &mut SessionPanel) {
    let edge = match need.map(|n| n.kind) {
        Some(inbox::NeedKind::BudgetReached) => Some(AMBER),
        Some(inbox::NeedKind::Interrupted) => Some(BLUE),
        Some(_) => Some(VIOLET),
        None if s.status == AgentStatus::Failed => Some(RED),
        None => None,
    };
    let faded = !s.status.live() && need.is_none() && s.ended_at.map(|e| now_ms() - e > 86_400_000).unwrap_or(false);
    let frame = egui::Frame::new()
        .fill(SURFACE)
        .stroke(egui::Stroke::new(1.0_f32, edge.map(|c| tint(c, 0.45)).unwrap_or(BORDER)))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 10));
    let inner = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 6.0;
        let title = s.prompt.trim().lines().find(|l| !l.trim().is_empty()).unwrap_or("Untitled run");
        ui.add(egui::Label::new(RichText::new(truncate(title.trim(), 110)).size(13.5).color(if faded { FG_2 } else { FG })).wrap());
        if s.status.live() {
            kit::progress(ui, None, AMBER);
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            kit::avatar(ui, &s.project, 15.0);
            let mut meta = vec![s.project.clone()];
            if let Some(n) = need {
                meta.push(n.kind.label().to_string());
            } else if s.status.live() {
                meta.push(format!("{} · {}", short_age(s.started_at), s.activity.clone().map(|a| truncate(&a, 40)).unwrap_or_else(|| format!("{} steps", s.tool_calls))));
            } else {
                meta.push(s.provider.short().to_string());
                meta.push(format!("{} steps", s.tool_calls));
                if let Some(c) = s.cost_usd.filter(|c| *c > 0.0) {
                    meta.push(format!("${c:.2}"));
                }
                meta.push(short_age(s.ended_at.unwrap_or(s.started_at)));
            }
            ui.label(RichText::new(meta.join(" · ")).size(11.5).color(MUTED_2));
        });
        if s.status == AgentStatus::Failed && need.is_none() {
            if let Some(e) = &s.error {
                ui.add(egui::Label::new(RichText::new(crate::util::first_line(e, 140)).size(11.5).color(RED)).truncate());
            }
        }
        if let Some(n) = need {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                match n.kind {
                    inbox::NeedKind::PlanReady => {
                        if kit::action(ui, Some(kit::ph::CHECK), "Approve", true, true).clicked() {
                            *act = Some(CardAction::Continue(s.id.clone(), APPROVE_PROMPT, Mode::Edit));
                        }
                    }
                    inbox::NeedKind::Interrupted => {
                        if kit::action(ui, Some(kit::ph::PLAY), "Resume", true, true).clicked() {
                            *act = Some(CardAction::Continue(s.id.clone(), RESUME_PROMPT, s.mode.unwrap_or(Mode::Plan)));
                        }
                    }
                    inbox::NeedKind::BudgetReached => {
                        let label = format!("Add ${:.2}", s.budget_usd.unwrap_or(0.0));
                        if kit::action(ui, None, &label, false, s.resumable).clicked() {
                            *act = Some(CardAction::Continue(s.id.clone(), BUDGET_PROMPT, s.mode.unwrap_or(Mode::Edit)));
                        }
                    }
                    inbox::NeedKind::NoonApproval | inbox::NeedKind::NoonQuestion => {
                        if kit::action(ui, None, "Open Noon", true, true).clicked() {
                            *act = Some(CardAction::OpenNoon);
                        }
                    }
                }
                let read = if n.kind == inbox::NeedKind::PlanReady { "Read plan" } else { "Open" };
                if kit::quiet(ui, read).clicked() {
                    *act = Some(CardAction::Open(s.id.clone()));
                }
            });
        }
    });
    // The whole card opens the run (its buttons win over the card).
    let r = inner.response.rect;
    let resp = ui.interact(r, egui::Id::new(("board-card", &s.id)), egui::Sense::click());
    let hover = ui.ctx().animate_bool(resp.id.with("h"), resp.hovered());
    if hover > 0.0 {
        ui.painter().rect_stroke(r, egui::CornerRadius::same(10), egui::Stroke::new(1.0_f32, tint(PRIMARY, 0.5 * hover)), egui::StrokeKind::Inside);
    }
    if let Some(c) = edge {
        let bar = egui::Rect::from_min_size(r.min, egui::vec2(3.0, r.height()));
        ui.painter().rect_filled(bar, egui::CornerRadius { nw: 10, sw: 10, ne: 0, se: 0 }, c);
    }
    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && act.is_none() {
        panel.open(&s.id);
    }
}

fn short_age(at: i64) -> String {
    let mins = ((now_ms() - at) / 60_000).max(0);
    match mins {
        0 => "just now".into(),
        m if m < 60 => format!("{m}m ago"),
        m if m < 48 * 60 => format!("{}h ago", m / 60),
        m => format!("{}d ago", m / 1440),
    }
}

/// Continue a finished run's conversation as a new run with the same
/// provider, models, budget and worktree. `cwd` defaults to where the run
/// worked; the CLIs find a conversation by folder, so a run that used a
/// worktree must continue there.
pub(super) fn continue_run(s: &AgentSession, prompt: String, mode: Mode, cwd: Option<String>) -> Result<String, String> {
    let cwd = match &s.ext.worktree {
        Some(w) => {
            if !std::path::Path::new(&w.path).is_dir() {
                return Err("This run's worktree has been merged or discarded, so its conversation cannot be continued.".into());
            }
            w.path.clone()
        }
        None => cwd.unwrap_or_else(|| s.cwd.clone()),
    };
    if s.provider_session_id.is_none() {
        return Err("The provider never reported a session id for this run, so it cannot be continued.".into());
    }
    agents().start(StartOpts {
        provider: s.provider,
        project: s.project.clone(),
        cwd,
        prompt,
        mode,
        resume: s.provider_session_id.clone(),
        resumed_from: Some(s.id.clone()),
        model: s.ext.requested_model.clone(),
        budget_usd: s.ext.budget_usd,
        instructions: s.ext.worktree.as_ref().map(worktree::instructions),
        mission_id: s.ext.mission_id.clone(),
        step_id: s.ext.step_id.clone(),
        worktree: s.ext.worktree.clone(),
        setup: s.ext.agent_setup.clone(),
        parent_run: None,
    })
}

pub(super) const BUDGET_PROMPT: &str = "You reached your spending limit before finishing. Check where you got to, then finish the task.";

/* ── Activity graph (cross-project) ────────────────────────────────────── */

#[derive(Default)]
pub struct GraphState {
    graph: Loader<ActivityGraph>,
    fg: ForceGraph,
    selected: Option<String>,
}

pub fn graph(ui: &mut egui::Ui, gs: &mut GraphState, projects: &[ProjectInfo], sig: &mut Signals) {
    let refs: Vec<(String, String)> = projects.iter().map(|p| (p.name.clone(), p.path.clone())).collect();
    let live = agents().live_count() > 0;
    gs.graph.ensure(Duration::from_secs(if live { 3 } else { 15 }), move || graph::build(&agents().all_for_graph(), &refs));
    let Some(g) = gs.graph.get() else {
        spinner_label(ui, "Building activity graph…");
        return;
    };

    egui::TopBottomPanel::top("graph-head").frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::symmetric(14, 10))).show_inside(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Activity graph").size(16.0).strong());
            ui.label(faint(format!("{} runs · {} files · ", g.sessions, g.files)));
            if !g.overlaps.is_empty() {
                let n = g.overlaps.len();
                let r = badge(ui, &format!("{n} overlap{}", if n == 1 { "" } else { "s" }), RED);
                if r.on_hover_text("Files written by runs in different working trees that have not merged yet").clicked() {
                    gs.selected = None;
                }
            }
            if g.cross_project_links > 0 {
                ui.label(RichText::new(format!("{} cross-project links", g.cross_project_links)).size(11.0).color(RED));
            } else {
                ui.label(faint("no cross-project links"));
            }
            if g.truncated_files > 0 {
                ui.label(faint(format!("· {} less-touched files hidden", g.truncated_files)));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if small_button(ui, "Reset view").clicked() {
                    gs.fg.reset_view();
                    gs.fg.reheat();
                }
            });
        });
        ui.label(faint("Built from recorded tool calls and each worktree's git diff — what agents actually touched, not what they said. Dashed red is a run reaching into another project; solid red is two unmerged runs writing the same file."));
    });
    egui::TopBottomPanel::bottom("graph-legend").frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::symmetric(14, 6))).show_inside(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            for (label, c) in [("Project", ACCENT), ("Run", VIOLET), ("Subagent", BLUE), ("File", MUTED), ("External host", AMBER), ("Overlap / cross-project", RED)] {
                dot(ui, c, false);
                ui.label(faint(label));
                ui.add_space(8.0);
            }
            ui.label(faint("· write edges are amber, reads grey"));
        });
    });

    if g.nodes.is_empty() {
        empty_state(ui, "No agent activity yet", Some("Runs launched from a project's Agents tab and Claude Code sessions from your terminal show up here."));
        return;
    }

    if gs.selected.is_none() && !g.overlaps.is_empty() {
        egui::SidePanel::right("graph-overlaps").default_width(320.0).frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::same(14))).show_inside(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("overlaps").show(ui, |ui| {
                for o in &g.overlaps {
                    egui::Frame::new().fill(tint(RED, 0.07)).stroke(egui::Stroke::new(1.0_f32, tint(RED, 0.5))).corner_radius(10).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(format!("OVERLAP{}", o.project.as_ref().map(|p| format!(" · {p}")).unwrap_or_default())).size(10.5).color(RED).strong());
                        let live = o.runs.iter().filter(|r| r.live).count();
                        let head = if live > 1 { format!("{live} live runs are editing the same file") } else { format!("{} unmerged runs edited the same file", o.runs.len()) };
                        ui.label(RichText::new(head).strong().size(14.0));
                        let shown = o.project.as_ref().and_then(|p| projects.iter().find(|x| &x.name == p)).map(|x| crate::util::rel_display(&x.path, &o.file)).unwrap_or_else(|| o.file.clone());
                        ui.label(mono(shown).size(11.5).color(FG));
                        ui.label(muted("Each works in its own tree, so none sees the others' edits. Whichever merges second will need its conflict resolved.").size(12.0));
                    });
                    ui.add_space(6.0);
                    for r in &o.runs {
                        egui::Frame::new().fill(SURFACE_2).corner_radius(8).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                dot(ui, if r.live { AMBER } else { ACCENT }, r.live);
                                ui.add(egui::Label::new(RichText::new(&r.label).strong().size(12.5)).truncate());
                            });
                            ui.horizontal(|ui| {
                                ui.label(faint(format!("{} · {}", r.place, if r.live { "running" } else { "finished, not merged" })));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if small_button(ui, "Open run").clicked() {
                                        sig.open_session = Some((r.project.clone(), r.session_id.clone()));
                                    }
                                });
                            });
                        });
                        ui.add_space(4.0);
                    }
                    ui.add_space(12.0);
                }
            });
        });
    }

    if let Some(sel) = &gs.selected {
        if let Some(n) = g.nodes.iter().find(|n| &n.id == sel) {
            egui::SidePanel::right("graph-detail").default_width(260.0).frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::same(12))).show_inside(ui, |ui| {
                section_label(ui, &format!("{:?}", n.kind));
                ui.add(egui::Label::new(RichText::new(&n.label).strong()).wrap());
                if let Some(p) = &n.project {
                    ui.label(faint(format!("project {p}")));
                }
                if let Some(s) = &n.status {
                    ui.label(faint(format!("status {s}")));
                }
                ui.label(faint(format!("weight {}", n.weight)));
                if n.kind == GNodeKind::Session {
                    let id = n.id.trim_start_matches("session:").to_string();
                    if button(ui, "Open run", Variant::Default, true).clicked() {
                        sig.open_session = Some((n.project.clone().unwrap_or_default(), id));
                    }
                }
                ui.add_space(8.0);
                section_label(ui, "Connections");
                for e in g.edges.iter().filter(|e| &e.source == sel || &e.target == sel).take(40) {
                    let other = if &e.source == sel { &e.target } else { &e.source };
                    let label = g.nodes.iter().find(|n| &n.id == other).map(|n| n.label.clone()).unwrap_or_default();
                    ui.label(faint(format!("{:?} ×{} · {}", e.kind, e.count, truncate(&label, 40))));
                }
            });
        }
    }

    egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show_inside(ui, |ui| {
        let nodes: Vec<FNode> = g
            .nodes
            .iter()
            .map(|n| {
                let (color, radius) = match n.kind {
                    GNodeKind::Project => (ACCENT, 14.0),
                    GNodeKind::Session => (VIOLET, 8.0),
                    GNodeKind::Subagent => (BLUE, 5.0 + (n.weight as f32).sqrt()),
                    GNodeKind::File => (MUTED, 3.0 + (n.weight as f32).sqrt() * 1.2),
                    GNodeKind::Host => (AMBER, 6.0),
                };
                FNode {
                    id: n.id.clone(),
                    label: n.label.clone(),
                    color: if (n.kind == GNodeKind::Session && n.status.as_deref() == Some("failed")) || n.overlap { RED } else { color },
                    radius,
                    show_label: matches!(n.kind, GNodeKind::Project | GNodeKind::Host) || n.overlap,
                    pulse: n.live,
                    title: Some(format!("{:?} · {}{}", n.kind, n.label, n.status.as_ref().map(|s| format!(" · {s}")).unwrap_or_default())),
                }
            })
            .collect();
        let edges: Vec<FEdge> = g
            .edges
            .iter()
            .map(|e| {
                let (color, dashed, width) = match e.kind {
                    GEdgeKind::CrossProject => (RED, true, 2.0),
                    GEdgeKind::Overlap => (RED, false, 2.4),
                    GEdgeKind::Write => (AMBER, false, 1.2),
                    GEdgeKind::Read => (MUTED_2, false, 1.0),
                    GEdgeKind::Network => (AMBER, true, 1.0),
                    GEdgeKind::Delegated => (BLUE, false, 1.2),
                    GEdgeKind::RanIn => (BORDER_STRONG, false, 1.0),
                };
                FEdge { source: e.source.clone(), target: e.target.clone(), color, width: width + (e.count as f32).ln_1p() * 0.4, dashed, opacity: 0.8 }
            })
            .collect();
        if let Some(id) = gs.fg.show(ui, &nodes, &edges) {
            gs.selected = Some(id);
        } else if ui.input(|i| i.pointer.any_click()) && gs.fg.selected.is_none() {
            gs.selected = None;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every string egui painted in a frame.
    fn painted(out: &egui::FullOutput) -> String {
        fn walk(shape: &egui::Shape, text: &mut String) {
            match shape {
                egui::Shape::Text(t) => {
                    text.push_str(t.galley.text());
                    text.push('\n');
                }
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, text)),
                _ => {}
            }
        }
        let mut text = String::new();
        out.shapes.iter().for_each(|c| walk(&c.shape, &mut text));
        text
    }

    fn session(source: Source) -> AgentSession {
        let node = |id: &str, kind| AgentNode {
            id: id.into(),
            parent_id: (kind == NodeKind::Subagent).then(|| "root".to_string()),
            name: if kind == NodeKind::Root { "Claude Code".into() } else { "Explore".into() },
            kind,
            status: NodeStatus::Done,
            task: None,
            started_at: 1,
            ended_at: Some(9),
            activity: None,
            tool_calls: 1,
            files: vec![],
            model: None,
        };
        let msg = |id: &str, kind, text: &str, at| AgentMessage { id: id.into(), node_id: "root".into(), kind, text: text.into(), at };
        AgentSession {
            id: if source == Source::Terminal { "term-abc".into() } else { "abc".into() },
            provider: Provider::Claude,
            project: "galleries".into(),
            cwd: "/dev/it's here".into(),
            prompt: "fix the scanner".into(),
            status: AgentStatus::Succeeded,
            mode: Some(Mode::Plan),
            resumed_from: None,
            source,
            provider_session_id: Some("sid-123".into()),
            model: Some("claude-opus-5-5".into()),
            started_at: 1,
            ended_at: Some(9),
            exit_code: None,
            result: None,
            error: None,
            usage: Usage::default(),
            nodes: vec![node("root", NodeKind::Root), node("t2", NodeKind::Subagent)],
            tool_calls: vec![],
            messages: vec![msg("m1", MessageKind::User, "second prompt from the person", 2), msg("m2", MessageKind::Text, "Fixed it.", 3)],
            ext: RunExt::default(),
        }
    }

    fn render(s: AgentSession) -> String {
        let ctx = egui::Context::default();
        let mut panel = SessionPanel { id: Some(s.id.clone()), cached: Some((1, s)), ..Default::default() };
        let input = || egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 900.0))), ..Default::default() };
        let mut out = String::new();
        // Twice: egui sizes on the first pass and paints properly on the next.
        for _ in 0..2 {
            let frame = ctx.run(input(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| session_view(ui, &mut panel, None, &mut Signals::default()));
            });
            out = painted(&frame);
        }
        out
    }

    #[test]
    fn a_terminal_session_is_shown_read_only() {
        let t = render(session(Source::Terminal));
        assert!(t.contains("from a terminal"), "{t}");
        assert!(t.contains("Copy resume command"), "{t}");
        assert!(t.contains("Idle"), "{t}");
        // The person's own turns are part of the story.
        assert!(t.contains("second prompt from the person"), "{t}");
        assert!(t.contains("Explore"), "{t}");
        // Nothing that would let DevDeck write to a conversation it does not own.
        for absent in ["Follow up on this run", "Continue", "Stop", "Plan only", "Done"] {
            assert!(!t.contains(absent), "terminal session shows {absent:?}:\n{t}");
        }

        // The same session launched from DevDeck keeps its controls.
        let d = render(session(Source::DevDeck));
        for present in ["Follow up on this run", "Continue", "Raw log", "Plan only", "Done"] {
            assert!(d.contains(present), "DevDeck run is missing {present:?}:\n{d}");
        }
        assert!(!d.contains("from a terminal") && !d.contains("Copy resume command"), "{d}");
    }

    #[test]
    fn runs_hub_renders_empty() {
        let ctx = egui::Context::default();
        let mut rs = RunsState::default();
        rs.history.set(vec![]);
        let input = || egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 900.0))), ..Default::default() };
        let mut t = String::new();
        for _ in 0..2 {
            let frame = ctx.run(input(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| all_runs(ui, &mut rs, &mut Signals::default()));
            });
            t = painted(&frame);
        }
        // (Not "Nothing is waiting on you": approval tests share that list.)
        for want in ["Runs", "Waiting on you", "Working", "Finished today", "Earlier", "Worktrees"] {
            assert!(t.contains(want), "missing {want:?}:\n{t}");
        }
    }

    fn tool(id: &str, name: &str, at: i64, status: ToolStatus, result: Option<&str>) -> ToolCall {
        ToolCall {
            id: id.into(),
            node_id: "root".into(),
            name: name.into(),
            effect: ToolEffect::Read,
            summary: format!("summary-{id}"),
            started_at: at,
            ended_at: Some(at + 250),
            status,
            result: result.map(Into::into),
            path: None,
            host: None,
        }
    }

    #[test]
    fn tool_calls_between_messages_read_as_one_step() {
        let mut s = session(Source::DevDeck);
        // Eight calls between the two messages (at 2 and 3 000).
        s.messages[1].at = 3_000;
        s.tool_calls = (0..8).map(|i| tool(&format!("t{i}"), if i < 5 { "Read" } else { "Bash" }, 10 + i, ToolStatus::Ok, Some("out"))).collect();
        let t = render(s.clone());
        assert!(t.contains("Read 8 files"), "{t}");
        assert!(t.contains("8 steps"), "{t}");
        assert!(!t.contains("summary-t0"), "a step lists its calls before it is opened:\n{t}");

        // A failure explains itself without being opened.
        s.tool_calls.truncate(2);
        s.tool_calls[1].status = ToolStatus::Error;
        s.tool_calls[1].result = Some("permission denied".into());
        let t = render(s);
        assert!(t.contains("permission denied") && t.contains("1 failed"), "{t}");
    }

    /// Where a painted string starts, for layout assertions.
    fn position_of(out: &egui::FullOutput, needle: &str) -> Option<egui::Pos2> {
        fn walk(shape: &egui::Shape, needle: &str) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(t) if t.galley.text() == needle => Some(t.pos),
                egui::Shape::Vec(v) => v.iter().find_map(|s| walk(s, needle)),
                _ => None,
            }
        }
        out.shapes.iter().find_map(|c| walk(&c.shape, needle))
    }

    #[test]
    fn a_tool_row_puts_its_duration_at_the_right_edge() {
        let mut s = session(Source::DevDeck);
        s.tool_calls = vec![tool("t0", "Read", 10, ToolStatus::Ok, Some("out"))];
        let ctx = egui::Context::default();
        let mut panel = SessionPanel { id: Some(s.id.clone()), cached: Some((1, s)), ..Default::default() };
        // Open the step, so its tool rows are drawn.
        panel.flipped_groups.insert("t0".into());
        let input = || egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 900.0))), ..Default::default() };
        let mut frame = None;
        for _ in 0..3 {
            frame = Some(ctx.run(input(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| session_view(ui, &mut panel, None, &mut Signals::default()));
            }));
        }
        let frame = frame.unwrap();
        let (name, summary, took) = (position_of(&frame, "Read").unwrap(), position_of(&frame, "summary-t0").unwrap(), position_of(&frame, "250ms").unwrap());
        assert!(name.x < summary.x && summary.x < took.x, "{name:?} {summary:?} {took:?}");
        assert!(summary.x - name.x < 120.0, "summary should follow the tool name: {name:?} {summary:?}");
        // The right edge of the story column, left of the side panel.
        assert!(took.x > summary.x + 300.0 && took.x < 1400.0 - 230.0, "duration should sit at the column's right edge: {took:?}");
        assert!((name.y - took.y).abs() < 6.0 && (name.y - summary.y).abs() < 6.0, "one line: {name:?} {summary:?} {took:?}");
    }

    #[test]
    fn the_story_stays_left_of_the_side_panel() {
        let mut s = session(Source::DevDeck);
        // An edit run: a plan run would list the plan's questions in the
        // full-width follow-up panel, which is not the story.
        s.mode = Some(Mode::Edit);
        // A step with a long command title, which used to widen the column.
        s.tool_calls = vec![ToolCall { effect: ToolEffect::Execute, summary: "x".repeat(300), ..tool("t0", "Bash", 2, ToolStatus::Ok, None) }];
        s.messages[1].at = 1_000;
        s.messages[1].text = format!("Intro {}\n\n```\n{}\n```\n\n- `workers/media`: {}\n- second item with `code` {}\n\nDecisions:\n\n1. {}", "word ".repeat(80), "x".repeat(400), "word ".repeat(80), "word ".repeat(60), "word ".repeat(60));
        let ctx = egui::Context::default();
        let mut panel = SessionPanel { id: Some(s.id.clone()), cached: Some((1, s)), ..Default::default() };
        let input = || egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(820.0, 900.0))), ..Default::default() };
        let mut frame = None;
        for _ in 0..3 {
            frame = Some(ctx.run(input(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| session_view(ui, &mut panel, None, &mut Signals::default()));
            }));
        }
        let frame = frame.unwrap();
        let side = position_of(&frame, "IN TOTAL").expect("side panel label");
        fn widest(shape: &egui::Shape, right: &mut f32) {
            match shape {
                egui::Shape::Text(t) if t.galley.text().contains("word word") => *right = right.max(t.pos.x + t.galley.size().x),
                egui::Shape::Vec(v) => v.iter().for_each(|s| widest(s, right)),
                _ => {}
            }
        }
        let mut right = 0.0;
        frame.shapes.iter().for_each(|c| widest(&c.shape, &mut right));
        assert!(right > 0.0, "the message was not drawn");
        assert!(right < side.x - 10.0, "story text reaches {right}, side panel starts at {}", side.x);
    }

    #[test]
    fn a_noon_task_is_shown_as_noons_to_answer() {
        let mut s = session(Source::Terminal);
        s.ext.noon = Some(NoonRef {
            session: "n1".into(),
            name: Some("Agent 2".into()),
            title: "fix the scanner".into(),
            state: "waiting for input".into(),
            needs: Some("approval".into()),
            branch: "atlas/n1".into(),
            live: true,
            files_changed: Some(3),
        });
        let t = render(s);
        for present in ["Noon · Agent 2", "needs approval", "Open Noon"] {
            assert!(t.contains(present), "missing {present:?}:\n{t}");
        }
        // Noon owns the conversation: nothing here may continue or fork it.
        for absent in ["Copy resume command", "Follow up on this run", "Continue", "Cancel", "terminal session"] {
            assert!(!t.contains(absent), "Noon task shows {absent:?}:\n{t}");
        }
    }

    #[test]
    fn follow_ups_sit_under_the_run_they_continue() {
        let run = |id: &str, at: i64, from: Option<&str>| {
            let mut s = session(Source::DevDeck);
            s.id = id.into();
            s.started_at = at;
            s.resumed_from = from.map(Into::into);
            SessionSummary::of(&s)
        };
        // Newest first, as history() returns them.
        let list = vec![run("c", 30, Some("a")), run("b", 20, None), run("a2", 15, Some("a")), run("a", 10, None), run("orphan", 5, Some("gone"))];
        let got: Vec<(String, bool)> = thread_runs(&list).into_iter().map(|(s, f)| (s.id.clone(), f)).collect();
        let want = [("a", false), ("a2", true), ("c", true), ("b", false), ("orphan", false)];
        assert_eq!(got, want.map(|(i, f)| (i.to_string(), f)));
    }

    #[test]
    fn gemini_workers_sit_under_their_orchestrator() {
        let run = |id: &str, at: i64, parent: Option<&str>| {
            let mut s = session(Source::DevDeck);
            s.id = id.into();
            s.started_at = at;
            s.ext.parent_run = parent.map(Into::into);
            SessionSummary::of(&s)
        };
        let list = vec![run("w2", 30, Some("o")), run("x", 25, None), run("w1", 20, Some("o")), run("o", 10, None)];
        let got: Vec<(String, bool)> = thread_runs(&list).into_iter().map(|(s, f)| (s.id.clone(), f)).collect();
        assert_eq!(got, [("o", false), ("w1", true), ("w2", true), ("x", false)].map(|(i, f)| (i.to_string(), f)));
    }

    #[test]
    fn durations_keep_their_precision() {
        assert_eq!(fmt_dur(40), "40ms");
        assert_eq!(fmt_dur(1_500), "1.5s");
        assert_eq!(fmt_dur(125_000), "2m 5s");
    }

    #[test]
    fn resume_command_survives_awkward_paths() {
        assert_eq!(shell_quote("/dev/it's here"), r"'/dev/it'\''s here'");
    }

    #[test]
    fn terminal_rows_say_active_or_idle() {
        assert_eq!(status_label(AgentStatus::Running, Source::Terminal), "active");
        assert_eq!(status_label(AgentStatus::Succeeded, Source::Terminal), "idle");
        assert_eq!(status_label(AgentStatus::Failed, Source::Terminal), "failed");
        assert_eq!(status_label(AgentStatus::Succeeded, Source::DevDeck), "succeeded");
    }
}

#[cfg(test)]
mod plan_question_tests {
    use super::{approve_prompt, plan_questions};

    #[test]
    fn finds_numbered_decisions() {
        let plan = "1. Every upload goes through Bunny Stream.\n2. One overlay function.\n\nI had a second model check the design.\n\nTwo decisions I need from you:\n1. Where should the render worker run? Exporting a full lap can take longer than Vercel's limit. I'd default to Fly.io.\n2. What should the overlay show? I assumed gauges, track map and tips.\n\nThe full plan is in ~/.claude/plans/x.md.";
        let q = plan_questions(plan);
        assert_eq!(q, vec!["Where should the render worker run?".to_string(), "What should the overlay show?".to_string()]);
        let p = approve_prompt(&q, &["Fly.io".into(), String::new()]);
        assert!(p.contains("Fly.io") && p.contains("suggested default"));
    }

    #[test]
    fn no_questions_means_plain_approval() {
        assert!(plan_questions("1. Do a thing.\n2. Do another.").is_empty());
        assert_eq!(approve_prompt(&[], &[]), super::APPROVE_PROMPT);
    }
}
