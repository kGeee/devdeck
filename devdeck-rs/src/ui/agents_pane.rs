//! Agents: launch Claude Code / Codex / Gemini runs against a project, watch
//! the agent tree and feed live, continue a run with a follow-up — plus the
//! cross-project Runs list and activity Graph.

use eframe::egui::{self, RichText};
use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::agent_setup::{self, DialogResult};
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
}

const RESUME_PROMPT: &str = "DevDeck stopped while you were working, so this run was interrupted. \
Check the current state of the files, then continue the task from where you left off.";
const APPROVE_PROMPT: &str = "Your plan is approved. Carry it out now: make the changes, then summarise what you changed.";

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
            match cur.resumed_from.as_deref().and_then(|p| by_id.get(p)) {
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

    pub fn open(&mut self, id: &str) {
        self.panel.open(id);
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
    a.providers.ensure(Duration::from_secs(30), || providers::providers(false));
    let name = p.name.clone();
    a.history.ensure(Duration::from_secs(3), move || agents().history(Some(&name)));
    let provs = a.providers.get().unwrap_or_default();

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
        .default_width(400.0)
        .width_range(300.0..=640.0)
        .frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::same(12)))
        .show_inside(ui, |ui| {
            composer(ui, p, a, &provs, sig);
            ui.add_space(10.0);
            horizontal_rule(ui);
            ui.add_space(8.0);
            let list = a.history.get().unwrap_or_default();
            let live = list.iter().filter(|s| s.status.live()).count();
            ui.horizontal(|ui| {
                section_label(ui, "Runs in this project");
                if !list.is_empty() {
                    ui.label(faint(if live > 0 { format!("{} · {live} live", list.len()) } else { list.len().to_string() }));
                }
            });
            if !list.is_empty() {
                ui.horizontal(|ui| {
                    let w = (ui.available_width() - 168.0).max(90.0);
                    text_input(ui, &mut a.run_query, "Filter runs…", w);
                    for f in [RunFilter::All, RunFilter::Live, RunFilter::Failed] {
                        if chip(ui, f.label(), a.run_filter == f, ACCENT, true).clicked() {
                            a.run_filter = f;
                        }
                    }
                });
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
                    ui.label(faint("No runs yet."));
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
            empty_state(ui, "Start a run, or pick one from the list", Some("Each run streams its agent tree, tool calls and messages here as they happen."));
            return;
        }
        session_view(ui, &mut a.panel, Some(p), sig);
    });
}

fn composer(ui: &mut egui::Ui, p: &ProjectInfo, a: &mut AgentsState, provs: &[ProviderInfo], sig: &mut Signals) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if provs.is_empty() {
            spinner_label(ui, "Checking CLIs…");
        }
        for pi in provs {
            let label = if pi.ready { pi.id.short().to_string() } else { format!("{} ⚠", pi.id.short()) };
            let r = chip(ui, &label, a.provider == pi.id, ACCENT, pi.ready);
            let tip = pi.reason.clone().unwrap_or_else(|| format!("{} {}", pi.id.label(), pi.version.clone().unwrap_or_default()));
            if r.on_hover_text(&tip).on_disabled_hover_text(&tip).clicked() {
                a.provider = pi.id;
            }
        }
        // Access sits at the right edge, so the two choices read as two
        // controls and never wrap into each other.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            for m in [Mode::Full, Mode::Edit, Mode::Plan] {
                let color = if m == Mode::Full { RED } else { ACCENT };
                let short = match m {
                    Mode::Plan => "Plan",
                    Mode::Edit => "Edit",
                    Mode::Full => "Full",
                };
                if chip(ui, short, a.mode == m, color, true).on_hover_text(format!("{}. {}", m.label(), m.hint())).clicked() {
                    a.mode = m;
                }
            }
        });
    });
    ui.add_space(4.0);
    let r = ui.add(
        egui::TextEdit::multiline(&mut a.prompt)
            .hint_text(RichText::new(format!("Ask {} to do something in {}…", a.provider.short(), p.name)).color(MUTED_2))
            .desired_rows(5)
            .desired_width(f32::INFINITY),
    );
    if r.changed() {
        a.edited_at = Some(Instant::now());
    }
    let submit = r.has_focus() && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));

    if let Some(hits) = a.recall.get().filter(|h| !h.is_empty()) {
        egui::Frame::new().fill(BG).stroke(egui::Stroke::new(1.0_f32, BORDER)).corner_radius(6).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(faint("FROM SHARED MEMORY — CLICK TO ATTACH AS CONTEXT"));
            for h in &hits {
                let on = a.attached.contains(&h.id);
                let (resp, _) = row(ui, on, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(if on { "☑" } else { "☐" }).color(if on { ACCENT } else { MUTED_2 }));
                        ui.vertical(|ui| {
                            ui.add(egui::Label::new(RichText::new(&h.intent).size(12.0)).truncate());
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

    // Setup is one line until it is wanted: what the next run will use, and
    // a click to change it.
    if let Some(s) = a.setup.as_mut() {
        let mut line = if setup::supports_agents(a.provider) {
            s.summary()
        } else {
            match a.model.trim() {
                "" => "CLI default model".to_string(),
                m => m.to_string(),
            }
        };
        match a.budget.trim().trim_start_matches('$').trim() {
            "" => line.push_str(" · no budget"),
            b => line.push_str(&format!(" · budget ${b}")),
        }
        let open = a.setup_open;
        let (resp, _) = row(ui, false, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(if open { "⏷" } else { "⏵" }).size(10.0).color(MUTED_2));
                ui.label(RichText::new("SETUP").size(10.5).color(MUTED_2).strong());
                ui.add(egui::Label::new(mono(&line).size(11.5).color(FG)).truncate());
            });
        });
        if resp.on_hover_text("Model, advisor, subagents and budget for the next run").clicked() {
            a.setup_open = !open;
        }
        if a.setup_open && agent_setup::composer_block(ui, a.provider, s, &mut a.model, &mut a.budget) {
            a.setup_draft = Some(s.clone());
        }
    }

    let active = provs.iter().find(|x| x.id == a.provider);
    let can = !a.prompt.trim().is_empty() && active.map(|x| x.ready).unwrap_or(false) && a.starting.is_none();
    if a.mode == Mode::Full {
        ui.label(RichText::new("⚠ Full access — the agent can run any command on your machine.").size(11.0).color(RED));
    }
    ui.horizontal(|ui| {
        if a.starting.is_some() {
            spinner_label(ui, "Preparing worktree…");
        } else {
            let wt_color = if a.in_worktree { FG } else { MUTED };
            ui.checkbox(&mut a.in_worktree, RichText::new("Own worktree").size(12.0).color(wt_color)).on_hover_text(
                "Run on a new branch in its own git worktree, so it cannot collide with your checkout or with another run. \
                 Review, merge or discard the result from the Changes tab. Start a Plan run here too if you mean to approve it later: \
                 follow-ups continue in the same folder.",
            );
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if (button(ui, "Run", Variant::Primary, can).on_hover_text(a.mode.hint()).clicked() || (submit && can)) && can {
                launch(p, a);
            }
            ui.label(faint(if cfg!(target_os = "macos") { "⌘ Enter" } else { "Ctrl Enter" }));
        });
    });
    if let Some(r) = active.and_then(|x| (!x.ready).then(|| x.reason.clone()).flatten()) {
        ui.label(RichText::new(r).size(11.0).color(AMBER));
    }
    if let Some(e) = &a.error {
        error_note(ui, e);
    }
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

    // Header
    egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let color = status_color(s.status, s.source);
            dot(ui, color, s.status.live());
            ui.label(RichText::new(status_label(s.status, s.source)).color(color).strong());
            badge(ui, s.provider.label(), VIOLET);
            if let Some(n) = &s.ext.noon {
                let label = match &n.name {
                    Some(name) => format!("Noon · {name}"),
                    None => "Noon task".into(),
                };
                badge(ui, &label, VIOLET).on_hover_text(format!("Launched by Noon on {}. Noon owns this task: answer, review and merge it there.", n.branch));
                let c = if n.blocked() { VIOLET } else { MUTED };
                badge(ui, n.state_label(), c);
            } else if terminal {
                badge(ui, "terminal session", BLUE).on_hover_text("Read from Claude Code's own transcript. DevDeck did not launch this session, so it cannot cancel or steer it.");
            } else {
                let mb = badge(ui, s.mode_label(), if s.mode == Some(Mode::Full) { RED } else { MUTED });
                if s.mode.is_none() {
                    mb.on_hover_text("Recorded before DevDeck saved each run's mode. It may have written files.");
                }
                if let Some(w) = &s.ext.worktree {
                    badge(ui, "worktree", BLUE).on_hover_text(format!("Worked in its own worktree on {}\n{}", w.branch, w.path));
                }
            }
            if let Some(from) = &s.resumed_from {
                if ui.add(egui::Button::new(RichText::new("↩ follow-up of earlier run").size(11.0).color(BLUE)).frame(false)).clicked() {
                    let f = from.clone();
                    panel.open(&f);
                    return;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if s.ext.noon.is_some() {
                    if small_button(ui, "Open Noon").on_hover_text("Brings Noon to the front. It cannot be opened on one task from here.").clicked() {
                        if let Err(e) = crate::agents::noon::open_app() {
                            sig.error(e);
                        }
                    }
                    return;
                }
                if terminal {
                    if let Some(sid) = &s.provider_session_id {
                        if small_button(ui, "Copy resume command").on_hover_text("Paste into a terminal to continue this session").clicked() {
                            ui.ctx().copy_text(format!("cd {} && claude --resume {sid}", shell_quote(&s.cwd)));
                            sig.toast("Resume command copied");
                        }
                    }
                    return;
                }
                if s.status.live() && button(ui, "Cancel", Variant::Danger, true).clicked() && !agents().cancel(&s.id) {
                    sig.error("Session is not running");
                }
                if let Some(w) = &s.ext.worktree {
                    if !s.status.live() && std::path::Path::new(&w.path).is_dir() && small_button(ui, "Review changes").on_hover_text("Diff, merge or discard this worktree").clicked() {
                        sig.open_worktree = Some((w.project.clone(), w.id.clone()));
                    }
                }
                if chip(ui, "Raw", panel.show_raw, ACCENT, true).clicked() {
                    panel.show_raw = !panel.show_raw;
                }
            });
        });
        // A long prompt is a paragraph or more; the header shows its start
        // and the rest on request, so the feed keeps the room.
        const PROMPT_CHARS: usize = 220;
        let long = s.prompt.chars().count() > PROMPT_CHARS;
        ui.scope(|ui| {
            ui.set_max_width(ui.available_width().min(super::markdown::MEASURE + 140.0));
            let shown = if long && !panel.prompt_open { truncate(&s.prompt, PROMPT_CHARS) } else { s.prompt.clone() };
            ui.add(egui::Label::new(RichText::new(shown).size(13.5).color(FG)).wrap().selectable(true));
            if long && ui.add(egui::Button::new(RichText::new(if panel.prompt_open { "Show less" } else { "Show all" }).size(11.0).color(BLUE)).frame(false)).clicked() {
                panel.prompt_open = !panel.prompt_open;
            }
        });
        if s.model.is_some() || s.ext.agent_setup.is_some() {
            ui.horizontal_wrapped(|ui| {
            if let Some(m) = &s.model {
                ui.label(mono(m).size(11.0).color(MUTED_2));
            }
            if let Some(setup) = &s.ext.agent_setup {
                let mut tip = format!("Main: {}", setup.model.clone().unwrap_or_else(|| "CLI default".into()));
                if let Some(a) = &setup.advisor {
                    tip.push_str(&format!("\nAdvisor: {} (up to {} consults)", a.model, a.max_consults));
                }
                let subs: Vec<String> = setup.enabled().map(|x| match &x.model {
                    Some(m) => format!("{} ({m})", x.name),
                    None => x.name.clone(),
                }).collect();
                tip.push_str(&format!("\nSubagents: {}", if subs.is_empty() { "none".into() } else { subs.join(", ") }));
                badge(ui, &setup.summary(), MUTED).on_hover_text(tip);
            }
            });
        }
        ui.horizontal_wrapped(|ui| {
            let dur = format_uptime(Some(s.started_at), s.ended_at.unwrap_or_else(now_ms));
            let u = &s.usage;
            let mut parts = vec![
                format!("{} · {}", s.project, dur),
                format!("{} tool calls", s.tool_calls.len()),
                format!("in {} · out {}", fmt_count(u.input_tokens), fmt_count(u.output_tokens)),
            ];
            if u.cache_read_tokens > 0 {
                parts.push(format!("cache {}", fmt_count(u.cache_read_tokens)));
            }
            if let Some(c) = u.cost_usd {
                parts.push(format!("${c:.3}"));
            }
            if let Some(b) = s.ext.budget_usd {
                parts.push(format!("budget ${b:.2}"));
            }
            if let Some(m) = s.ext.requested_model.as_ref().filter(|_| s.model.is_none()) {
                parts.push(format!("model {m}"));
            }
            if let Some(code) = s.exit_code {
                parts.push(format!("exit {code}"));
            }
            ui.label(faint(parts.join("  ·  ")));
        });
        if let Some(e) = &s.error {
            ui.add_space(4.0);
            error_note(ui, e);
        } else if let Some(r) = s.result.as_ref().filter(|r| !s.status.live() && !s.messages.iter().any(|m| m.text.trim() == r.trim())) {
            ui.add_space(4.0);
            egui::CollapsingHeader::new(RichText::new("Result").size(12.0).color(ACCENT)).default_open(true).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("result").max_height(160.0).show(ui, |ui| {
                    super::markdown::show(ui, r, 12.5, FG);
                });
            });
        }
    });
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
                ui.horizontal(|ui| {
                    ui.label(faint("Plan-only run finished."));
                    if button(ui, "Approve plan and run", Variant::Primary, true)
                        .on_hover_text("Continue this conversation with permission to edit files, and carry out the plan")
                        .clicked()
                    {
                        start = Some((APPROVE_PROMPT.to_string(), Mode::Edit));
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

    // Agent tree
    egui::SidePanel::left(egui::Id::new(("tree", &s.id)))
        .resizable(true)
        .default_width(210.0)
        .frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::same(10)))
        .show_inside(ui, |ui| {
            section_label(ui, "Agent tree");
            egui::ScrollArea::vertical().id_salt("tree-scroll").show(ui, |ui| {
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
                                if agent_setup::is_advisor(&n.name) {
                                    ui.label(RichText::new("Advisor").strong().size(12.5).color(AMBER));
                                } else {
                                    ui.label(RichText::new(&n.name).strong().size(12.5));
                                }
                                agent_setup::node_model(ui, n.model.as_ref());
                                ui.label(faint(format!("{} tools", n.tool_calls)));
                            });
                            if let Some(t) = &n.task {
                                ui.horizontal(|ui| {
                                    ui.add_space(depth as f32 * 14.0 + 14.0);
                                    ui.add(egui::Label::new(RichText::new(t).size(11.0).color(MUTED)).truncate());
                                });
                            }
                            if let Some(a) = &n.activity {
                                ui.horizontal(|ui| {
                                    ui.add_space(depth as f32 * 14.0 + 14.0);
                                    ui.add(egui::Label::new(RichText::new(a).size(11.0).color(AMBER)).truncate());
                                });
                            }
                        });
                        if resp.clicked() {
                            *filter = if sel { None } else { Some(n.id.clone()) };
                        }
                        walk(ui, s, Some(&n.id), depth + 1, filter);
                    }
                }
                walk(ui, &s, None, 0, &mut panel.node_filter);
                if panel.node_filter.is_some() {
                    ui.label(faint("Filtering the feed to the selected node — click it again to clear."));
                }
                let files: Vec<&String> = {
                    let mut seen = HashSet::new();
                    s.nodes.iter().flat_map(|n| n.files.iter()).filter(|f| seen.insert(f.as_str())).collect()
                };
                if !files.is_empty() {
                    ui.add_space(10.0);
                    section_label(ui, &format!("Files touched · {}", files.len()));
                    for f in files.iter().take(60) {
                        ui.add(egui::Label::new(mono(crate::util::rel_display(&s.cwd, f)).size(11.0).color(MUTED)).truncate());
                    }
                }
                agent_setup::spend_by_model(ui, &s);
            });
        });

    // Feed
    egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show_inside(ui, |ui| {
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

        // Consecutive tool calls become one group, so what the agent said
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
        let (calls, failed) = items.iter().fold((0, 0), |(n, f), (_, it)| match it {
            FeedItem::Tool(c) => (n + 1, f + (c.status == ToolStatus::Error) as usize),
            _ => (n, f),
        });

        ui.horizontal(|ui| {
            ui.add_space(10.0);
            ui.checkbox(&mut panel.show_thinking, RichText::new("Show thinking").size(11.5).color(MUTED));
            if calls > 0 {
                ui.label(faint(format!("{calls} tool call{}", if calls == 1 { "" } else { "s" })));
            }
            if failed > 0 {
                ui.label(RichText::new(format!("{failed} failed")).size(11.0).color(RED));
            }
            if !panel.open_tools.is_empty() && small_button(ui, "Collapse all").clicked() {
                panel.open_tools.clear();
            }
        });
        let node_name = |id: &str| s.nodes.iter().find(|n| n.id == id).map(|n| n.name.clone()).unwrap_or_default();
        let last = blocks.len().saturating_sub(1);

        egui::ScrollArea::vertical().id_salt(("feed", &s.id)).auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 6)).show(ui, |ui| {
                ui.set_max_width(ui.available_width());
                if blocks.is_empty() {
                    ui.label(faint(if s.ext.noon.is_some() {
                        "Noon reports this task's state, not its conversation. Open Noon to read it."
                    } else if s.status.live() {
                        "Waiting for the first event…"
                    } else {
                        "No events recorded."
                    }));
                }
                for (i, block) in blocks.iter().enumerate() {
                    match block {
                        Block::Msg(m) => {
                            let thinking = m.kind == MessageKind::Thinking;
                            let user = m.kind == MessageKind::User;
                            egui::Frame::new()
                                .fill(if user { tint(BLUE, 0.07) } else if thinking { SURFACE } else { SURFACE_2 })
                                .stroke(egui::Stroke::new(1.0_f32, if user { tint(BLUE, 0.22) } else { egui::Color32::TRANSPARENT }))
                                .corner_radius(6)
                                .inner_margin(egui::Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    if user {
                                        ui.label(RichText::new("you").size(10.5).color(BLUE));
                                    } else if m.node_id != "root" {
                                        ui.label(RichText::new(format!("from {}", node_name(&m.node_id))).size(10.5).color(BLUE));
                                    }
                                    if thinking {
                                        ui.scope(|ui| {
                                            ui.set_max_width(ui.available_width().min(super::markdown::MEASURE));
                                            ui.add(egui::Label::new(RichText::new(&m.text).size(12.5).color(MUTED).italics_if(true)).wrap().selectable(true));
                                        });
                                    } else {
                                        super::markdown::show(ui, &m.text, 13.0, FG);
                                    }
                                });
                            ui.add_space(4.0);
                        }
                        Block::Tools(group) => {
                            // The group still being added to stays open.
                            let growing = i == last && s.status.live();
                            tool_group(ui, &s, group, growing, &node_name, &mut panel.open_tools, &mut panel.flipped_groups, sig);
                            ui.add_space(4.0);
                        }
                    }
                }
            });
        });
    });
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

    // Reading a run: the hub's numbers shrink to one line so the run has the page.
    let reading = rs.panel.id.is_some();
    if reading {
        egui::TopBottomPanel::top("runs-hub-bar").frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::symmetric(18, 8))).show_inside(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                ui.label(RichText::new("Runs").size(15.0).strong());
                let stat = |ui: &mut egui::Ui, n: String, color: egui::Color32, what: &str| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.label(RichText::new(n).monospace().size(12.0).color(color));
                        ui.label(faint(what));
                    });
                };
                stat(ui, stats.live.to_string(), if stats.live > 0 { AMBER } else { MUTED }, "live");
                stat(ui, stats.needs_you.to_string(), if stats.needs_you > 0 { VIOLET } else { MUTED }, "waiting on you");
                stat(ui, format!("${:.2}", stats.spent_today.max(0.0)), FG, "today");
                stat(ui, stats.runs_week.to_string(), FG, "this week");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if small_button(ui, "Close run").on_hover_text("Back to the overview and what needs you").clicked() {
                        rs.panel.close();
                    }
                });
            });
        });
    }
    egui::TopBottomPanel::top("runs-hub-head").frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::symmetric(18, 14))).show_animated_inside(ui, !reading, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new("Runs").size(20.0).strong());
                ui.label(faint("Every agent run across your projects, launched here or from a terminal."));
            });
        });
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            kpi(ui, stats.live.to_string(), AMBER, &format!("live now · {} in worktrees", stats.live_in_worktrees));
            kpi(ui, stats.needs_you.to_string(), VIOLET, "waiting on you");
            kpi(ui, format!("${:.2}", stats.spent_today.max(0.0)), FG, "spent today");
            kpi(ui, stats.runs_week.to_string(), FG, &format!("runs this week · {} failed", stats.failed_week));
        });
        if !needs.is_empty() {
            ui.add_space(10.0);
            section_label(ui, "Needs you");
            egui::ScrollArea::horizontal().id_salt("needs-cards").show(ui, |ui| {
                ui.horizontal(|ui| {
                    for n in needs.iter().take(6) {
                        need_card(ui, n, &mut act);
                    }
                });
            });
        }
        if let Some(e) = &rs.error {
            error_note(ui, e);
        }
    });

    egui::SidePanel::left("all-runs")
        .resizable(true)
        .default_width(460.0)
        .frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::same(12)))
        .show_inside(ui, |ui| {
            text_input(ui, &mut rs.filter, "Filter by prompt, project or branch", ui.available_width());
            ui.horizontal_wrapped(|ui| {
                for (label, key) in [("All", None), ("Live", Some("live")), ("Needs you", Some("needs")), ("Failed", Some("failed")), ("Terminal", Some("terminal")), ("Noon", Some("noon"))] {
                    if chip(ui, label, rs.status == key, ACCENT, true).clicked() {
                        rs.status = key;
                    }
                }
                ui.separator();
                for (label, key) in [("Anywhere", None), ("Worktrees", Some("wt")), ("Checkouts", Some("co"))] {
                    if chip(ui, label, rs.place == key, BLUE, true).clicked() {
                        rs.place = key;
                    }
                }
            });
            ui.add_space(6.0);
            let f = rs.filter.to_lowercase();
            egui::ScrollArea::vertical().id_salt("all-runs-scroll").auto_shrink([false, false]).show(ui, |ui| {
                let mut shown = 0;
                for s in list.iter().filter(|s| {
                    (f.is_empty()
                        || s.prompt.to_lowercase().contains(&f)
                        || s.project.to_lowercase().contains(&f)
                        || s.worktree_branch.as_deref().map(|b| b.to_lowercase().contains(&f)).unwrap_or(false))
                        && match rs.status {
                            Some("live") => s.status.live(),
                            Some("needs") => needs_ids.contains(&s.id),
                            Some("failed") => s.status == AgentStatus::Failed,
                            Some("terminal") => s.source == Source::Terminal && s.noon.is_none(),
                            Some("noon") => s.noon.is_some(),
                            _ => true,
                        }
                        && match rs.place {
                            Some("wt") => s.worktree_path.is_some(),
                            Some("co") => s.worktree_path.is_none(),
                            _ => true,
                        }
                }) {
                    shown += 1;
                    if session_row(ui, s, rs.panel.id.as_deref() == Some(&s.id), true, false) {
                        rs.panel.open(&s.id);
                    }
                }
                if shown == 0 {
                    // Say why Noon's tasks are missing when that is fixable.
                    match crate::agents::noon::error().filter(|_| rs.status == Some("noon")) {
                        Some(e) => warn_note(ui, &e),
                        None => {
                            ui.label(faint("No runs match."));
                        }
                    }
                }
            });
        });
    egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show_inside(ui, |ui| {
        if rs.panel.id.is_none() {
            empty_state(ui, "Pick a run to inspect it", Some("Every agent run across every project — launched here or from a terminal — newest first."));
            return;
        }
        if let Some(s) = rs.panel.session() {
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                if small_button(ui, &format!("Open in {}", s.project)).clicked() {
                    sig.open_session = Some((s.project.clone(), s.id.clone()));
                }
            });
        }
        session_view(ui, &mut rs.panel, None, sig);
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
    })
}

const BUDGET_PROMPT: &str = "You reached your spending limit before finishing. Check where you got to, then finish the task.";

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
        assert!(t.contains("terminal session"), "{t}");
        assert!(t.contains("Copy resume command"), "{t}");
        assert!(t.contains("idle"), "{t}");
        // The person's own turns are part of the feed.
        assert!(t.contains("you") && t.contains("second prompt from the person"), "{t}");
        assert!(t.contains("Explore"), "{t}");
        // Nothing that would let DevDeck write to a conversation it does not own.
        for absent in ["Follow up on this run", "Continue", "Cancel", "Raw", "Plan only", "succeeded"] {
            assert!(!t.contains(absent), "terminal session shows {absent:?}:\n{t}");
        }

        // The same session launched from DevDeck keeps its controls.
        let d = render(session(Source::DevDeck));
        for present in ["Follow up on this run", "Continue", "Raw", "Plan only", "succeeded"] {
            assert!(d.contains(present), "DevDeck run is missing {present:?}:\n{d}");
        }
        assert!(!d.contains("terminal session") && !d.contains("Copy resume command"), "{d}");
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
        for want in ["Runs", "waiting on you", "spent today", "Needs you", "Worktrees", "Pick a run"] {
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
    fn a_long_finished_tool_group_folds_to_a_summary() {
        let mut s = session(Source::DevDeck);
        // Eight calls between the two messages (at 2 and 3 000).
        s.messages[1].at = 3_000;
        s.tool_calls = (0..8).map(|i| tool(&format!("t{i}"), if i < 5 { "Read" } else { "Bash" }, 10 + i, ToolStatus::Ok, Some("out"))).collect();
        let t = render(s.clone());
        assert!(t.contains("8 tool calls"), "{t}");
        assert!(t.contains("Read 5 · Bash 3"), "{t}");
        assert!(!t.contains("summary-t0"), "folded group still lists its calls:\n{t}");

        // A short group is listed in full, and a failure explains itself.
        s.tool_calls.truncate(2);
        s.tool_calls[1].status = ToolStatus::Error;
        s.tool_calls[1].result = Some("permission denied".into());
        let t = render(s);
        assert!(t.contains("summary-t0") && t.contains("summary-t1"), "{t}");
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
        assert!(took.x > 1300.0 && took.x < 1400.0, "duration should sit at the right edge: {took:?}");
        assert!((name.y - took.y).abs() < 6.0 && (name.y - summary.y).abs() < 6.0, "one line: {name:?} {summary:?} {took:?}");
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
