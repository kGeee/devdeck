//! The window: project rail on the left, the selected project's header and
//! tabbed panes in the middle, a log dock at the bottom — plus three
//! cross-project views (Runs, Graph, Memory) reachable from the rail.

mod agent_setup;
mod agents_pane;
mod changes;
mod design_pane;
mod forcegraph;
mod git_panes;
mod logview;
mod markdown;
mod memory;
mod overview;
mod scripts;
mod shots;
mod theme;
mod widgets;

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::agentlog::{self, PipelineAlert};
use crate::agents::transcripts;
use crate::bg::{self, Every, Job, Loader, Outcome};
use crate::git::{self, Branch, GitOverview, GitSummary};
use crate::github::{self, GitHubView};
use crate::procman::{manager, ProcStatus, StartOpts};
use crate::scan::{self, ProjectInfo};
use crate::util::format_uptime;
use theme::*;
use widgets::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Overview,
    Changes,
    Branches,
    Prs,
    Scripts,
    Design,
    Agents,
}

const TABS: [(Tab, &str); 7] = [
    (Tab::Overview, "Overview"),
    (Tab::Changes, "Changes"),
    (Tab::Branches, "Branches"),
    (Tab::Prs, "Pull Requests"),
    (Tab::Scripts, "Scripts"),
    (Tab::Design, "Design"),
    (Tab::Agents, "Agents"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum HubView {
    Workspace,
    Runs,
    Graph,
    Memory,
}

/* ── Shared per-project state ──────────────────────────────────────────── */

/// Data and pane state for the selected project. Rebuilt on every project
/// switch so no pane can show the previous project's state.
pub struct ProjectState {
    pub name: String,
    pub git: Loader<GitOverview>,
    pub github: Loader<GitHubView>,
    pub branches: Loader<Vec<Branch>>,
    pub changes: changes::ChangesState,
    pub git_panes: git_panes::GitPanesState,
    pub scripts: scripts::ScriptsState,
    pub design: design_pane::DesignState,
    pub agents: agents_pane::AgentsState,
}

impl ProjectState {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            git: Loader::new(),
            github: Loader::new(),
            branches: Loader::new(),
            changes: Default::default(),
            git_panes: Default::default(),
            scripts: Default::default(),
            design: Default::default(),
            agents: agents_pane::AgentsState::new(),
        }
    }

    pub fn ensure_git(&self, p: &ProjectInfo) {
        let path = p.path.clone();
        self.git.ensure(Duration::from_secs(4), move || git::overview(std::path::Path::new(&path)));
    }

    pub fn ensure_github(&self, p: &ProjectInfo) {
        let path = p.path.clone();
        self.github.ensure(Duration::from_secs(60), move || github::view(std::path::Path::new(&path)));
    }

    pub fn ensure_branches(&self, p: &ProjectInfo) {
        let path = p.path.clone();
        self.branches.ensure(Duration::from_secs(4), move || git::branches(std::path::Path::new(&path)));
    }

    /// After any write: drop cached git state so the next read is fresh.
    pub fn invalidate_git(&self) {
        self.git.invalidate();
        self.branches.invalidate();
    }
}

/// Cross-cutting signals a pane can raise during a frame.
#[derive(Default)]
pub struct Signals {
    pub git_changed: bool,
    pub goto_tab: Option<Tab>,
    pub open_dock: bool,
    pub toasts: Vec<(String, bool)>,
    pub open_session: Option<(String, String)>,
    /// (project, worktree id): open the Changes tab on that worktree.
    pub open_worktree: Option<(String, String)>,
}

impl Signals {
    pub fn toast(&mut self, text: impl Into<String>) {
        self.toasts.push((text.into(), false));
    }
    pub fn error(&mut self, text: impl Into<String>) {
        self.toasts.push((text.into(), true));
    }
    pub fn outcome(&mut self, o: Option<Outcome>) -> bool {
        match o {
            Some(Outcome::Ok(m)) => {
                if !m.is_empty() {
                    self.toast(m);
                }
                true
            }
            Some(Outcome::Err(e)) => {
                self.error(e);
                false
            }
            None => false,
        }
    }
}

struct Toast {
    text: String,
    error: bool,
    at: Instant,
}

/* ── App ───────────────────────────────────────────────────────────────── */

pub struct App {
    projects: Loader<Vec<ProjectInfo>>,
    summaries: Loader<HashMap<String, GitSummary>>,
    project_poll: Every,
    summary_poll: Every,
    terminal_poll: Every,
    noon_poll: Every,
    /// Captured turns that are not reaching memory. Shown on every view:
    /// this failure is silent everywhere else.
    alert: Loader<Option<PipelineAlert>>,
    selected: Option<String>,
    tab: Tab,
    view: HubView,
    state: Option<ProjectState>,

    dock_open: bool,
    dock_log: logview::LogView,

    add_path: String,
    add_job: Job,
    add_error: Option<String>,
    rail_filter: String,

    settings_open: bool,
    root_input: String,
    root_error: Option<String>,

    port_editing: bool,
    port_input: String,

    remove_confirm: widgets::Confirm,
    toasts: Vec<Toast>,

    runs: agents_pane::RunsState,
    graph: agents_pane::GraphState,
    memory: memory::MemoryState,

    /// DevDeck runs in flight per project, refreshed on the project poll
    /// rather than by locking every session each frame.
    live_by_project: HashMap<String, usize>,
    /// Rail numbers: runs waiting on you, today's spend, overlaps.
    hub: Loader<HubStats>,
    /// The screenshot walk, when DEVDECK_SHOTS asks for one.
    shots: Option<shots::Shots>,
    /// The ⌘K switcher, while it is open.
    palette: Option<Palette>,
}

/// Jump anywhere by typing: a project, a hub view, a tab of this project.
#[derive(Default)]
struct Palette {
    query: String,
    at: usize,
}

#[derive(Clone)]
enum Jump {
    Project(String),
    View(HubView),
    Tab(Tab),
}

/// Whether every character of `needle` appears in `hay`, in order.
fn fuzzy(hay: &str, needle: &str) -> bool {
    let mut chars = hay.chars().flat_map(char::to_lowercase);
    needle.chars().flat_map(char::to_lowercase).filter(|c| !c.is_whitespace()).all(|n| chars.any(|h| h == n))
}

#[derive(Clone, Default)]
struct HubStats {
    needs_you: usize,
    spent_today: f64,
    overlaps: usize,
}

fn hub_stats(projects: Vec<(String, String)>) -> HubStats {
    let agents = crate::agents::agents();
    let runs = agents.history(None);
    let s = crate::agents::inbox::stats(&runs, crate::util::now_ms(), crate::agents::inbox::today_start());
    let overlaps = crate::agents::graph::build(&agents.all_for_graph(), &projects).overlaps.len();
    HubStats { needs_you: s.needs_you, spent_today: s.spent_today, overlaps }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, migrated: Option<String>) -> Self {
        bg::set_ctx(&cc.egui_ctx);
        theme::install(&cc.egui_ctx);
        let mut app = Self {
            projects: Loader::new(),
            summaries: Loader::new(),
            project_poll: Every::new(Duration::from_secs(2)),
            summary_poll: Every::new(Duration::from_secs(20)),
            terminal_poll: Every::new(transcripts::POLL),
            noon_poll: Every::new(crate::agents::noon::POLL),
            alert: Loader::new(),
            selected: None,
            tab: Tab::Overview,
            view: HubView::Workspace,
            state: None,
            dock_open: false,
            dock_log: Default::default(),
            add_path: String::new(),
            add_job: Job::default(),
            add_error: None,
            rail_filter: String::new(),
            settings_open: false,
            root_input: crate::config::scan_root().to_string_lossy().to_string(),
            root_error: None,
            port_editing: false,
            port_input: String::new(),
            remove_confirm: Default::default(),
            toasts: vec![],
            runs: Default::default(),
            graph: Default::default(),
            memory: Default::default(),
            live_by_project: HashMap::new(),
            hub: Loader::new(),
            shots: shots::Shots::from_env(),
            palette: None,
        };
        if let Some(m) = migrated {
            app.toasts.push(Toast { text: m, error: false, at: Instant::now() });
        }
        // Runs DevDeck lost when it last stopped become Interrupted, with a
        // Resume button, instead of staying "running" forever.
        bg::spawn(|| {
            if crate::agents::agents().recover_interrupted() > 0 {
                bg::repaint();
            }
        });
        app
    }

    fn load_projects(&self) {
        self.projects.request(|| {
            let projects = scan::scan_projects();
            transcripts::set_roots(projects.iter().map(|p| (p.name.clone(), p.path.clone())).collect());
            projects
        });
    }

    fn load_summaries(&self) {
        let projects = self.projects.get().unwrap_or_default();
        self.summaries.request(move || {
            let projects = if projects.is_empty() { scan::scan_projects() } else { projects };
            git::summaries(&projects).into_iter().map(|s| (s.name.clone(), s)).collect()
        });
    }

    fn project(&self) -> Option<ProjectInfo> {
        let name = self.selected.as_ref()?;
        self.projects.with(|ps| ps.and_then(|ps| ps.iter().find(|p| &p.name == name).cloned()))
    }

    /// ⌘K opens the switcher; ⌘1–7 pick a tab of the open project.
    fn shortcuts(&mut self, ctx: &egui::Context) {
        use egui::{Key, KeyboardShortcut, Modifiers};
        if ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::K))) {
            self.palette = if self.palette.is_some() { None } else { Some(Palette::default()) };
        }
        const DIGITS: [Key; 7] = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7];
        for (key, (tab, _)) in DIGITS.iter().zip(TABS) {
            if ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, *key))) && self.selected.is_some() {
                self.view = HubView::Workspace;
                self.tab = tab;
            }
        }
        self.show_palette(ctx);
    }

    fn show_palette(&mut self, ctx: &egui::Context) {
        let Some(pal) = self.palette.as_mut() else { return };
        // Everything reachable, most specific first: this project's tabs,
        // then the hub views, then every project.
        let mut items: Vec<(String, &'static str, Jump)> = Vec::new();
        if self.selected.is_some() {
            for (i, (t, label)) in TABS.iter().enumerate() {
                items.push((label.to_string(), ["⌘1", "⌘2", "⌘3", "⌘4", "⌘5", "⌘6", "⌘7"][i], Jump::Tab(*t)));
            }
        }
        for (v, label) in [(HubView::Runs, "Runs"), (HubView::Graph, "Graph"), (HubView::Memory, "Memory")] {
            items.push((label.to_string(), "view", Jump::View(v)));
        }
        for p in self.projects.get().unwrap_or_default() {
            items.push((p.name.clone(), "project", Jump::Project(p.name)));
        }
        let q = pal.query.trim().to_string();
        // With something typed, projects come first: that is what is usually meant.
        let mut shown: Vec<&(String, &'static str, Jump)> = items.iter().filter(|(label, _, _)| q.is_empty() || fuzzy(label, &q)).collect();
        if !q.is_empty() {
            shown.sort_by_key(|(label, kind, _)| (!label.to_lowercase().starts_with(&q.to_lowercase()), *kind != "project"));
        }
        pal.at = pal.at.min(shown.len().saturating_sub(1));
        let (up, down, enter) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
            )
        });
        if down && pal.at + 1 < shown.len() {
            pal.at += 1;
        }
        if up {
            pal.at = pal.at.saturating_sub(1);
        }
        let mut chosen: Option<Jump> = enter.then(|| shown.get(pal.at).map(|x| x.2.clone())).flatten();
        let at = pal.at;
        let modal = egui::Modal::new(egui::Id::new("palette")).show(ctx, |ui| {
            ui.set_width(460.0);
            let r = ui.add(
                egui::TextEdit::singleline(&mut pal.query)
                    .hint_text(RichText::new("Go to a project, view or tab…").color(MUTED_2))
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(10, 8))
                    .frame(false),
            );
            r.request_focus();
            if r.changed() {
                pal.at = 0;
            }
            horizontal_rule(ui);
            egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                if shown.is_empty() {
                    ui.label(faint("Nothing matches."));
                }
                for (i, (label, kind, jump)) in shown.iter().enumerate() {
                    let (resp, _) = row(ui, i == at, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(label).color(FG));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(faint(*kind));
                            });
                        });
                    });
                    if i == at && (up || down) {
                        resp.scroll_to_me(None);
                    }
                    if resp.clicked() {
                        chosen = Some(jump.clone());
                    }
                }
            });
        });
        if let Some(j) = chosen {
            self.palette = None;
            match j {
                Jump::Project(name) => self.select(&name),
                Jump::View(v) => self.view = v,
                Jump::Tab(t) => {
                    self.view = HubView::Workspace;
                    self.tab = t;
                }
            }
        } else if modal.should_close() {
            self.palette = None;
        }
    }

    /// Step the screenshot walk: show its next screen, and let it capture.
    fn drive_shots(&mut self, ctx: &egui::Context) {
        use shots::Screen;
        let Some(sh) = self.shots.as_mut() else { return };
        if !self.projects.has() {
            return;
        }
        let wanted = sh.project.clone();
        let screen = sh.enter();
        sh.drive(ctx);
        let Some(screen) = screen else { return };
        if let Some(name) = wanted.filter(|n| self.selected.as_deref() != Some(n.as_str())) {
            self.select(&name);
        }
        // DEVDECK_SHOT_RUN picks the run to open by a piece of its prompt.
        let pick = std::env::var("DEVDECK_SHOT_RUN").ok().map(|p| p.to_lowercase());
        let newest = |project: Option<&str>| {
            let runs = crate::agents::agents().history(project);
            let chosen = pick.as_ref().and_then(|p| runs.iter().find(|s| s.prompt.to_lowercase().contains(p)));
            chosen.or(runs.first()).map(|s| s.id.clone())
        };
        match screen {
            Screen::Tab(t) => {
                self.view = HubView::Workspace;
                self.tab = t;
            }
            Screen::AgentsRun => {
                self.view = HubView::Workspace;
                self.tab = Tab::Agents;
                let id = newest(self.selected.as_deref());
                if let (Some(st), Some(id)) = (self.state.as_mut(), id) {
                    st.agents.open(&id);
                }
            }
            Screen::Runs => self.view = HubView::Runs,
            Screen::RunsRun => {
                self.view = HubView::Runs;
                if let Some(id) = newest(None) {
                    self.runs.open(&id);
                }
            }
            Screen::Graph => self.view = HubView::Graph,
            Screen::Memory => self.view = HubView::Memory,
        }
    }

    fn select(&mut self, name: &str) {
        if self.selected.as_deref() != Some(name) {
            self.selected = Some(name.to_string());
            self.state = Some(ProjectState::new(name));
            self.port_editing = false;
            bg::repaint();
        }
        self.view = HubView::Workspace;
    }

    fn start(&mut self, p: &ProjectInfo) {
        let Some(script) = p.dev_script.clone() else {
            self.push_toast("No runnable dev script for this project", true);
            return;
        };
        let port = p.port_override;
        let extra = port.map(|pt| scan::dev_port_args(p.framework.as_deref(), pt)).unwrap_or_default();
        manager().start(StartOpts { key: &p.name, cwd: &p.path, pm: p.pm(), script: &script, port, extra_args: extra });
        self.dock_open = true;
    }

    fn push_toast(&mut self, text: impl Into<String>, error: bool) {
        self.toasts.push(Toast { text: text.into(), error, at: Instant::now() });
    }

    /* ── Rail ──────────────────────────────────────────────────────────── */

    fn rail(&mut self, ui: &mut egui::Ui) {
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            let (r, _) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::hover());
            ui.painter().rect_filled(r, CornerRadius::same(6), tint(ACCENT, 0.15));
            ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "D", egui::FontId::proportional(13.0), ACCENT);
            ui.label(RichText::new("DevDeck").strong().size(14.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("⚙").color(MUTED)).frame(false)).on_hover_text("Settings").clicked() {
                    self.settings_open = !self.settings_open;
                }
            });
        });
        ui.add_space(8.0);

        let live = crate::agents::agents().live_count();
        let failing = self.alert.with(|a| a.map(|a| a.is_some()).unwrap_or(false));
        let refs: Vec<(String, String)> = self.projects.with(|ps| ps.map(|ps| ps.iter().map(|p| (p.name.clone(), p.path.clone())).collect()).unwrap_or_default());
        self.hub.ensure(Duration::from_secs(if live > 0 { 5 } else { 15 }), move || hub_stats(refs));
        let hub = self.hub.get().unwrap_or_default();
        if hub.needs_you > 0 {
            let (resp, _) = row(ui, false, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Needs you").color(FG));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        badge(ui, &hub.needs_you.to_string(), VIOLET);
                    });
                });
            });
            if resp.on_hover_text("Plans to approve, interrupted runs to resume, runs that hit their budget").clicked() {
                self.view = HubView::Runs;
                self.runs.show_needs();
            }
        }
        for (v, label) in [(HubView::Workspace, "Projects"), (HubView::Runs, "Runs"), (HubView::Graph, "Graph"), (HubView::Memory, "Memory")] {
            let (resp, _) = row(ui, self.view == v, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(label).color(if self.view == v { FG } else { MUTED }));
                    if v == HubView::Runs && live > 0 {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            badge(ui, &format!("{live} live"), AMBER);
                        });
                    }
                    if v == HubView::Graph && hub.overlaps > 0 {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            badge(ui, &format!("{} overlap{}", hub.overlaps, if hub.overlaps == 1 { "" } else { "s" }), RED);
                        });
                    }
                    if v == HubView::Memory && failing {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            badge(ui, "not saving", RED);
                        });
                    }
                });
            });
            if resp.clicked() {
                self.view = v;
            }
        }

        if hub.spent_today > 0.0 {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.label(faint("Agent spend today"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(8.0);
                    ui.label(RichText::new(format!("${:.2}", hub.spent_today)).monospace().size(11.5).color(FG));
                });
            });
        }

        ui.add_space(8.0);
        horizontal_rule(ui);
        ui.add_space(6.0);

        if self.settings_open {
            card(ui, |ui| {
                section_label(ui, "Scan root");
                ui.label(faint("Every folder directly inside this one is listed as a project."));
                let w = ui.available_width();
                let r = text_input(ui, &mut self.root_input, "~/dev", w);
                if (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) || small_button(ui, "Save").clicked() {
                    match crate::config::set_scan_root(&self.root_input) {
                        Ok(p) => {
                            self.root_input = p.to_string_lossy().to_string();
                            self.root_error = None;
                            self.projects.force(scan::scan_projects);
                            self.summaries.clear();
                            self.load_summaries();
                        }
                        Err(e) => self.root_error = Some(e),
                    }
                }
                if let Some(e) = &self.root_error {
                    ui.label(RichText::new(e).color(RED).size(11.0));
                }
                ui.add_space(4.0);
                ui.label(faint(format!("Data: {}", crate::config::data_dir().display())));
            });
            ui.add_space(6.0);
        }

        ui.horizontal(|ui| {
            section_label(ui, "Projects");
            let running = manager().running_servers();
            if running > 0 {
                ui.label(RichText::new(format!("{running} running")).size(10.5).color(ACCENT));
            }
        });
        let w = ui.available_width();
        text_input(ui, &mut self.rail_filter, "Filter…", w);
        ui.add_space(4.0);

        let projects = self.projects.get().unwrap_or_default();
        let summaries = self.summaries.get().unwrap_or_default();
        let filter = self.rail_filter.trim().to_lowercase();
        let mut clicked: Option<String> = None;

        let add_h = 96.0;
        egui::ScrollArea::vertical()
            .id_salt("rail")
            .auto_shrink([false, false])
            .max_height((ui.available_height() - add_h).max(80.0))
            .show(ui, |ui| {
                if projects.is_empty() {
                    ui.label(faint(if self.projects.has() { "No projects found in the scan root." } else { "Scanning…" }));
                }
                for p in projects.iter().filter(|p| filter.is_empty() || p.name.to_lowercase().contains(&filter)) {
                    let st = manager().state(&p.name);
                    let sum = summaries.get(&p.name);
                    let sel = self.view == HubView::Workspace && self.selected.as_deref() == Some(&p.name);
                    let (resp, _) = row(ui, sel, |ui| {
                        ui.horizontal(|ui| {
                            dot(ui, proc_color(st.status), st.status == ProcStatus::Starting);
                            let agents_here = self.live_by_project.get(&p.name).copied().unwrap_or(0);
                            // One line: the name, then what is going on in it
                            // at the right edge, the branch quietest of all.
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if agents_here > 0 {
                                    ui.label(RichText::new(format!("{agents_here} agent{}", if agents_here == 1 { "" } else { "s" })).size(10.5).color(AMBER));
                                }
                                if let Some(s) = sum {
                                    if s.dirty > 0 {
                                        ui.label(RichText::new(s.dirty.to_string()).monospace().size(10.5).color(AMBER)).on_hover_text("Uncommitted changes");
                                    }
                                    if let Some(a) = s.ahead.filter(|a| *a > 0) {
                                        ui.label(RichText::new(format!("↑{a}")).monospace().size(10.5).color(BLUE));
                                    }
                                    if let Some(b) = s.behind.filter(|b| *b > 0) {
                                        ui.label(RichText::new(format!("↓{b}")).monospace().size(10.5).color(VIOLET));
                                    }
                                    if s.is_repo {
                                        let b = if s.detached { "detached".to_string() } else { s.branch.clone().unwrap_or_default() };
                                        // The default branch is the unremarkable case; say only what differs.
                                        if !matches!(b.as_str(), "main" | "master" | "") {
                                            ui.label(RichText::new(crate::util::truncate(&b, 16)).monospace().size(10.5).color(MUTED_2)).on_hover_text(b);
                                        }
                                    }
                                }
                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    ui.add(egui::Label::new(RichText::new(&p.name).color(if p.runnable || sel { FG } else { MUTED })).truncate());
                                });
                            });
                        });
                    });
                    if resp.clicked() {
                        clicked = Some(p.name.clone());
                    }
                }
            });
        if let Some(n) = clicked {
            self.select(&n);
        }

        ui.add_space(6.0);
        horizontal_rule(ui);
        ui.add_space(6.0);
        section_label(ui, "Add a folder");
        ui.horizontal(|ui| {
            let w = ui.available_width() - 56.0;
            let r = text_input(ui, &mut self.add_path, "~/path/to/project", w);
            let submit = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (button(ui, "Add", Variant::Default, !self.add_job.running() && !self.add_path.trim().is_empty()).clicked() || submit)
                && !self.add_path.trim().is_empty()
            {
                let input = self.add_path.clone();
                self.add_job.run(move || {
                    let resolved = crate::config::add_manual_path(&input)?;
                    let added = scan::scan_projects().into_iter().find(|p| p.path == resolved);
                    match added {
                        Some(p) => Ok(p.name),
                        None => Err("Path was saved but a project there collides with an existing name".into()),
                    }
                });
            }
        });
        match self.add_job.take() {
            Some(Outcome::Ok(name)) => {
                self.add_path.clear();
                self.add_error = None;
                self.projects.force(scan::scan_projects);
                self.summaries.invalidate();
                self.select(&name);
            }
            Some(Outcome::Err(e)) => self.add_error = Some(e),
            None => {}
        }
        if let Some(e) = &self.add_error {
            ui.label(RichText::new(e).color(RED).size(11.0));
        }
    }

    /* ── Header ────────────────────────────────────────────────────────── */

    fn header(&mut self, ui: &mut egui::Ui, p: &ProjectInfo) {
        let st = manager().state(&p.name);
        let now = crate::util::now_ms();
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            ui.label(RichText::new(&p.name).size(18.0).strong());
            if let Some(f) = &p.framework {
                badge(ui, f, VIOLET);
            }
            if let Some(pm) = p.package_manager {
                badge(ui, pm.bin(), MUTED);
            }
            if p.manual {
                badge(ui, "manual", BLUE);
            }
            ui.add_space(6.0);
            dot(ui, proc_color(st.status), st.status == ProcStatus::Starting);
            ui.label(RichText::new(st.status.label()).color(proc_color(st.status)));
            if st.status == ProcStatus::Running || st.status == ProcStatus::Starting {
                ui.label(faint(format_uptime(st.started_at, now)));
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            }
            if let Some(pid) = st.pid {
                ui.label(faint(format!("pid {pid}")));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(6.0);
                if p.manual && button(ui, "Remove", Variant::Ghost, true).on_hover_text("Remove from DevDeck (files stay)").clicked() {
                    self.remove_confirm = Confirm::ask(
                        format!("Remove {} from DevDeck?", p.name),
                        "Only the DevDeck entry is removed — the folder and its files stay untouched, and you can add it back any time.",
                        "Remove",
                        None,
                        true,
                    );
                }
                let logs_label = if self.dock_open { "Hide logs" } else { "Logs" };
                if button(ui, logs_label, Variant::Default, true).clicked() {
                    self.dock_open = !self.dock_open;
                }
                if button(ui, "Finder", Variant::Default, true).on_hover_text("Reveal in the file browser").clicked() {
                    let _ = crate::exec::spawn_detached(crate::exec::opener(), &[&p.path]);
                }
                if button(ui, "Editor", Variant::Default, true).on_hover_text("Open in VS Code (falls back to the OS opener)").clicked()
                    && crate::exec::spawn_detached("code", &[&p.path]).is_err()
                {
                    let _ = crate::exec::spawn_detached(crate::exec::opener(), &[&p.path]);
                }
                let running = matches!(st.status, ProcStatus::Running | ProcStatus::Starting) && st.pid.is_some();
                if running {
                    if button(ui, "Restart", Variant::Default, true).clicked() {
                        manager().stop(&p.name);
                        let p2 = p.clone();
                        bg::spawn(move || {
                            for _ in 0..60 {
                                if manager().state(&p2.name).pid.is_none() {
                                    break;
                                }
                                bg::wait(Duration::from_millis(100));
                            }
                            let port = p2.port_override;
                            let extra = port.map(|pt| scan::dev_port_args(p2.framework.as_deref(), pt)).unwrap_or_default();
                            if let Some(s) = &p2.dev_script {
                                manager().start(StartOpts { key: &p2.name, cwd: &p2.path, pm: p2.pm(), script: s, port, extra_args: extra });
                            }
                            bg::repaint();
                        });
                    }
                    if button(ui, "■ Stop", Variant::Danger, true).clicked() {
                        manager().stop(&p.name);
                    }
                } else if button(ui, "▶ Start", Variant::Primary, p.runnable).on_disabled_hover_text("No dev, start or serve script").clicked() {
                    self.start(p);
                }
            });
        });

        // Second line: script, port and URL.
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            if let Some(s) = &p.dev_script {
                ui.label(mono(format!("{} run {s}", p.pm())).size(11.0).color(MUTED_2));
                ui.label(faint("·"));
            }
            ui.label(faint(crate::util::tilde(&p.path)));
            ui.label(faint("·"));
            let port = st.detected_port.or(p.port_override).or(p.declared_port);
            if self.port_editing {
                let r = ui.add(egui::TextEdit::singleline(&mut self.port_input).desired_width(60.0).hint_text("auto"));
                r.request_focus();
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if small_button(ui, "Save").clicked() || enter {
                    let v = self.port_input.trim();
                    let parsed = if v.is_empty() { Ok(None) } else { v.parse::<u16>().map(Some).map_err(|_| "Port must be an integer between 1 and 65535".to_string()) };
                    match parsed.and_then(|port| crate::config::set_port_override(&p.name, port).map(|_| port)) {
                        Ok(_) => {
                            self.port_editing = false;
                            self.projects.force(scan::scan_projects);
                            self.push_toast("Port saved — takes effect on the next start", false);
                        }
                        Err(e) => self.push_toast(e, true),
                    }
                }
                if small_button(ui, "Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    self.port_editing = false;
                }
            } else {
                match port {
                    Some(pt) => {
                        let url = format!("http://localhost:{pt}");
                        if st.status == ProcStatus::Running {
                            if ui.link(RichText::new(&url).monospace().size(11.0)).clicked() {
                                crate::exec::open_url(&url);
                            }
                        } else {
                            ui.label(mono(format!(":{pt}")).size(11.0).color(MUTED));
                        }
                    }
                    None => {
                        ui.label(faint("port auto"));
                    }
                }
                if p.port_override.is_some() {
                    badge(ui, "pinned", AMBER);
                }
                if ui.add(egui::Button::new(RichText::new("edit port").size(10.5).color(MUTED_2)).frame(false)).clicked() {
                    self.port_input = p.port_override.map(|p| p.to_string()).unwrap_or_default();
                    self.port_editing = true;
                }
            }
        });
        ui.add_space(6.0);
    }

    fn tabs(&mut self, ui: &mut egui::Ui, p: &ProjectInfo) {
        let dirty = self.summaries.with(|s| s.and_then(|s| s.get(&p.name)).map(|s| s.dirty).unwrap_or(0));
        let prs = self.state.as_ref().and_then(|s| s.github.with(|g| g.map(|g| g.prs.len()))).unwrap_or(0);
        let agents_live = self.live_by_project.get(&p.name).copied().unwrap_or(0);
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            for (t, label) in TABS {
                let active = self.tab == t;
                let count = match t {
                    Tab::Changes => dirty,
                    Tab::Prs => prs,
                    Tab::Agents => agents_live,
                    _ => 0,
                };
                let resp = ui.add(
                    egui::Button::new(RichText::new(label).size(13.0).color(if active { FG } else { MUTED_2 }))
                        .frame(false)
                        .min_size(egui::vec2(0.0, 30.0)),
                );
                let r = resp.rect;
                if count > 0 {
                    let color = if t == Tab::Prs { BLUE } else { AMBER };
                    ui.label(RichText::new(count.to_string()).monospace().size(10.5).color(color));
                }
                if active {
                    ui.painter().hline(r.x_range().shrink(4.0), r.bottom(), Stroke::new(1.5_f32, ACCENT));
                }
                if resp.clicked() {
                    self.tab = t;
                }
                ui.add_space(10.0);
            }
        });
    }

    fn dock(&mut self, ctx: &egui::Context, p: Option<&ProjectInfo>) {
        let Some(p) = p else { return };
        if !self.dock_open {
            return;
        }
        self.dock_log.sync(Some(&p.name));
        egui::TopBottomPanel::bottom("dock")
            .resizable(true)
            .default_height(240.0)
            .min_height(120.0)
            .frame(egui::Frame::new().fill(SURFACE).stroke(Stroke::new(1.0_f32, BORDER_STRONG)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    let st = manager().state(&p.name);
                    dot(ui, proc_color(st.status), false);
                    ui.label(RichText::new(format!("{} · dev server", p.name)).size(12.0));
                    ui.label(faint(format!("{} lines", self.dock_log.len())));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_space(8.0);
                        if small_button(ui, "Close").clicked() {
                            self.dock_open = false;
                        }
                        if small_button(ui, "Copy").clicked() {
                            ui.ctx().copy_text(self.dock_log.copy_text());
                        }
                        if small_button(ui, "Clear").clicked() {
                            self.dock_log.clear_view();
                        }
                        ui.add(egui::TextEdit::singleline(&mut self.dock_log.filter).hint_text("filter").desired_width(140.0));
                    });
                });
                self.dock_log.show(ui, "dock-log");
            });
    }

    fn alert_banner(&mut self, ctx: &egui::Context, a: &PipelineAlert) {
        egui::TopBottomPanel::top("pipeline-alert")
            .frame(egui::Frame::new().fill(tint(RED, 0.10)).stroke(Stroke::new(1.0_f32, tint(RED, 0.35))).inner_margin(Margin::symmetric(14, 7)))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&a.headline).color(RED).strong().size(12.5));
                    ui.label(RichText::new(&a.fix).color(FG).size(12.5));
                    if self.view != HubView::Memory && small_button(ui, "Open Memory").clicked() {
                        self.view = HubView::Memory;
                    }
                });
            });
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        self.toasts.retain(|t| t.at.elapsed() < Duration::from_secs(if t.error { 7 } else { 4 }));
        if self.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -16.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for t in &self.toasts {
                    let c = if t.error { RED } else { ACCENT };
                    egui::Frame::new()
                        .fill(SURFACE_2)
                        .stroke(Stroke::new(1.0_f32, tint(c, 0.5)))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_max_width(380.0);
                            ui.label(RichText::new(&t.text).color(if t.error { RED } else { FG }).size(12.0));
                        });
                    ui.add_space(6.0);
                }
            });
    }

    fn apply_signals(&mut self, s: Signals) {
        if s.git_changed {
            if let Some(st) = &self.state {
                st.invalidate_git();
            }
            self.summaries.invalidate();
            self.load_summaries();
        }
        if let Some(t) = s.goto_tab {
            self.tab = t;
        }
        if s.open_dock {
            self.dock_open = true;
        }
        for (t, e) in s.toasts {
            self.push_toast(t, e);
        }
        if let Some((project, id)) = s.open_session {
            // A terminal session can live in a folder that is not a project.
            if self.projects.with(|ps| ps.map(|ps| ps.iter().any(|p| p.name == project)).unwrap_or(false)) {
                self.select(&project);
                self.tab = Tab::Agents;
                if let Some(st) = &mut self.state {
                    st.agents.open(&id);
                }
            } else {
                self.view = HubView::Runs;
                self.runs.open(&id);
            }
        }
        if let Some((project, id)) = s.open_worktree {
            if self.projects.with(|ps| ps.map(|ps| ps.iter().any(|p| p.name == project)).unwrap_or(false)) {
                self.select(&project);
                self.tab = Tab::Changes;
                if let Some(st) = &mut self.state {
                    st.changes.open_worktree(&id);
                }
            } else {
                self.push_toast(format!("{project} is not in the project list"), true);
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Polling: process state is in-memory and cheap; git is subprocess-
        // backed, so it polls far less often.
        if self.project_poll.due() {
            self.load_projects();
            self.live_by_project = crate::agents::agents().live_by_project();
        }
        if self.summary_poll.due() {
            self.load_summaries();
        }
        if self.terminal_poll.due() {
            transcripts::refresh_async();
        }
        if self.noon_poll.due() {
            crate::agents::noon::refresh_async();
        }
        self.alert.ensure(Duration::from_secs(20), agentlog::pipeline_alert);
        ctx.request_repaint_after(self.project_poll.period());

        self.drive_shots(ctx);
        self.shortcuts(ctx);

        if self.selected.is_none() {
            if let Some(first) = self.projects.with(|p| p.and_then(|p| p.first().map(|x| x.name.clone()))) {
                self.select(&first);
            }
        }

        // The rail can change the selection, so it runs before the selected
        // project is resolved for the rest of the frame.
        egui::SidePanel::left("rail")
            .resizable(false)
            .exact_width(260.0)
            .frame(egui::Frame::new().fill(SURFACE).stroke(Stroke::new(1.0_f32, BORDER_STRONG)).inner_margin(Margin::symmetric(10, 0)))
            .show(ctx, |ui| self.rail(ui));

        let project = self.project();
        match (&project, &self.state) {
            (Some(p), Some(st)) if st.name != p.name => self.state = Some(ProjectState::new(&p.name)),
            (Some(p), None) => self.state = Some(ProjectState::new(&p.name)),
            _ => {}
        }

        let mut signals = Signals::default();

        if let Some(a) = self.alert.get().flatten() {
            self.alert_banner(ctx, &a);
        }

        match self.view {
            HubView::Workspace => {
                if let Some(p) = &project {
                    egui::TopBottomPanel::top("header")
                        .frame(egui::Frame::new().fill(SURFACE).stroke(Stroke::new(1.0_f32, BORDER)))
                        .show(ctx, |ui| {
                            self.header(ui, p);
                            self.tabs(ui, p);
                        });
                }
                self.dock(ctx, project.as_ref());
                egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show(ctx, |ui| {
                    let (Some(p), Some(st)) = (&project, &mut self.state) else {
                        empty_state(
                            ui,
                            if self.projects.has() { "Select a project" } else { "Loading projects…" },
                            Some("Pick one from the left, or add a folder that isn't in the scan root."),
                        );
                        return;
                    };
                    match self.tab {
                        Tab::Overview => overview::show(ui, p, st, &mut signals),
                        Tab::Changes => changes::show(ui, p, st, &mut signals),
                        Tab::Branches => git_panes::branches(ui, p, st, &mut signals),
                        Tab::Prs => git_panes::pull_requests(ui, p, st, &mut signals),
                        Tab::Scripts => scripts::show(ui, p, st, &mut signals),
                        Tab::Design => design_pane::show(ui, p, st, &mut signals),
                        Tab::Agents => agents_pane::show(ui, p, st, &mut signals),
                    }
                });
            }
            HubView::Runs => {
                egui::CentralPanel::default()
                    .frame(egui::Frame::new().fill(BG))
                    .show(ctx, |ui| agents_pane::all_runs(ui, &mut self.runs, &mut signals));
            }
            HubView::Graph => {
                let projects = self.projects.get().unwrap_or_default();
                egui::CentralPanel::default()
                    .frame(egui::Frame::new().fill(BG))
                    .show(ctx, |ui| agents_pane::graph(ui, &mut self.graph, &projects, &mut signals));
            }
            HubView::Memory => {
                let projects = self.projects.get().unwrap_or_default();
                egui::CentralPanel::default()
                    .frame(egui::Frame::new().fill(BG))
                    .show(ctx, |ui| memory::show(ui, &mut self.memory, &projects, &mut signals));
            }
        }

        match self.remove_confirm.show(ctx) {
            ConfirmResult::Confirmed => {
                if let Some(p) = &project {
                    manager().stop(&p.name);
                    match crate::config::remove_manual_path(&p.path) {
                        Ok(true) => {
                            self.selected = None;
                            self.state = None;
                            self.projects.force(scan::scan_projects);
                        }
                        Ok(false) => self.push_toast("Project was not in the manual list", true),
                        Err(e) => self.push_toast(e, true),
                    }
                }
            }
            _ => {}
        }

        self.apply_signals(signals);
        self.toasts(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Don't orphan dev servers or agent runs when the window closes.
        manager().stop_all();
        crate::agents::agents().cancel_all();
    }
}

/// Small colour helper for git file states.
pub fn file_state_color(s: crate::git::FileState) -> Color32 {
    use crate::git::FileState::*;
    match s {
        Modified | Typechange => AMBER,
        Added | Copied => ACCENT,
        Deleted => RED,
        Renamed => BLUE,
        Untracked => MUTED,
        Conflicted => RED,
    }
}
