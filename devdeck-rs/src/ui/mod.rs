//! The window: project rail on the left, the selected project's header and
//! tabbed panes in the middle, a log dock at the bottom — plus three
//! cross-project views (Runs, Graph, Memory) reachable from the rail.

mod access;
mod agent_setup;
mod agents_pane;
mod changes;
mod design_pane;
mod forcegraph;
mod git_panes;
mod home;
mod kit;
mod logview;
mod markdown;
mod memory;
mod overview;
mod savings;
mod scripts;
mod shots;
mod story;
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
    (Tab::Branches, "History"),
    (Tab::Prs, "Pull requests"),
    (Tab::Scripts, "Scripts"),
    (Tab::Design, "Code map"),
    (Tab::Agents, "Agents"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum HubView {
    Home,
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
    /// (repo slug or project name, prompt): open that project's Agents tab
    /// with the prompt filled in, ready to run.
    pub draft_run: Option<(String, String)>,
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
    home: home::HomeState,
    /// The rail's "Add a folder" field is showing.
    add_open: bool,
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

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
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
    // Rounding can leave -0.0 when credits net out; never show "$-0.00".
    HubStats { needs_you: s.needs_you, spent_today: if s.spent_today.abs() < 0.005 { 0.0 } else { s.spent_today }, overlaps }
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
            view: HubView::Home,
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
            home: Default::default(),
            add_open: false,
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
        for (v, label) in [(HubView::Home, "Home"), (HubView::Runs, "Runs"), (HubView::Graph, "Activity"), (HubView::Memory, "Memory")] {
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
            Screen::Home => self.view = HubView::Home,
            Screen::Tab(t) => {
                self.view = HubView::Workspace;
                self.tab = t;
            }
            Screen::AgentsRun => {
                self.view = HubView::Workspace;
                self.tab = Tab::Agents;
                let id = newest(self.selected.as_deref());
                if let Some(st) = self.state.as_mut() {
                    st.agents.shot_clear();
                }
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
            Screen::AgentsSetup | Screen::AgentsSetupDialog => {
                self.view = HubView::Workspace;
                self.tab = Tab::Agents;
                if let Some(st) = self.state.as_mut() {
                    st.agents.shot_setup(screen == Screen::AgentsSetupDialog);
                }
            }
            Screen::Palette => {
                self.view = HubView::Workspace;
                self.tab = Tab::Overview;
                self.palette = Some(Palette::default());
            }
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
        let live = crate::agents::agents().live_count();
        let failing = self.alert.with(|a| a.map(|a| a.is_some()).unwrap_or(false));
        let refs: Vec<(String, String)> = self.projects.with(|ps| ps.map(|ps| ps.iter().map(|p| (p.name.clone(), p.path.clone())).collect()).unwrap_or_default());
        self.hub.ensure(Duration::from_secs(if live > 0 { 5 } else { 15 }), move || hub_stats(refs));
        let hub = self.hub.get().unwrap_or_default();

        // Footer first, so the project list can take whatever height is left.
        egui::TopBottomPanel::bottom("rail-foot")
            .frame(egui::Frame::new().inner_margin(Margin::symmetric(4, 10)))
            .show_separator_line(true)
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Spent today").size(12.0).color(MUTED));
                    ui.label(RichText::new(format!("${:.2}", hub.spent_today)).size(12.0).strong().color(FG));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let gear = egui::Button::new(kit::icon(kit::ph::SLIDERS_HORIZONTAL, 16.0, if self.settings_open { FG } else { MUTED })).frame(false);
                        if ui.add(gear).on_hover_text("Settings").clicked() {
                            self.settings_open = !self.settings_open;
                        }
                    });
                });
            });

        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            let (r, _) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::hover());
            ui.painter().rect_filled(r, CornerRadius::same(8), PRIMARY);
            ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "D", egui::FontId::proportional(13.0), PRIMARY_INK);
            ui.add_space(4.0);
            ui.label(RichText::new("DevDeck").strong().size(14.5).color(FG));
        });
        ui.add_space(12.0);
        if kit::search_field(ui).clicked() {
            self.palette = Some(Palette::default());
        }
        ui.add_space(12.0);

        ui.spacing_mut().item_spacing.y = 2.0;
        // Approvals are live (a run is paused on them), so they're counted
        // every frame rather than on the hub's poll.
        let waiting = hub.needs_you + crate::agents::approvals::pending().len();
        let needs = (waiting > 0).then(|| (waiting.to_string(), PRIMARY, PRIMARY_INK));
        if kit::nav_item(ui, kit::ph::HOUSE, "Home", self.view == HubView::Home, needs).clicked() {
            self.view = HubView::Home;
        }
        let live_pill = (live > 0).then(|| (format!("{live} live"), tint(AMBER, 0.16), AMBER));
        if kit::nav_item(ui, kit::ph::PULSE, "Runs", self.view == HubView::Runs, live_pill).clicked() {
            self.view = HubView::Runs;
        }
        let overlaps = (hub.overlaps > 0).then(|| (format!("{} overlap{}", hub.overlaps, if hub.overlaps == 1 { "" } else { "s" }), tint(RED, 0.16), RED));
        if kit::nav_item(ui, kit::ph::SHARE_NETWORK, "Activity", self.view == HubView::Graph, overlaps).clicked() {
            self.view = HubView::Graph;
        }
        let down = failing.then(|| ("down".to_string(), tint(RED, 0.16), RED));
        if kit::nav_item(ui, kit::ph::DATABASE, "Memory", self.view == HubView::Memory, down).clicked() {
            self.view = HubView::Memory;
        }
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.add_space(14.0);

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
            ui.add_space(10.0);
            ui.label(RichText::new("PROJECTS").size(11.0).color(MUTED_2));
            let running = manager().running_servers();
            if running > 0 {
                ui.label(RichText::new(format!("{running} serving")).size(11.0).color(ACCENT));
            }
        });
        let projects = self.projects.get().unwrap_or_default();
        let summaries = self.summaries.get().unwrap_or_default();
        let filter = self.rail_filter.trim().to_lowercase();
        let mut clicked: Option<String> = None;

        let add_h = if self.add_open { 96.0 } else { 36.0 };
        egui::ScrollArea::vertical()
            .id_salt("rail")
            .auto_shrink([false, false])
            .max_height((ui.available_height() - add_h).max(80.0))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                if projects.is_empty() {
                    ui.label(faint(if self.projects.has() { "No projects found in the scan root." } else { "Scanning…" }));
                }
                for p in projects.iter().filter(|p| filter.is_empty() || p.name.to_lowercase().contains(&filter)) {
                    let st = manager().state(&p.name);
                    let sum = summaries.get(&p.name);
                    let sel = self.view == HubView::Workspace && self.selected.as_deref() == Some(&p.name);
                    let agents_here = self.live_by_project.get(&p.name).copied().unwrap_or(0);
                    // One quiet signal per project: agents working beats a
                    // running server; uncommitted files show as a number.
                    let status = if agents_here > 0 {
                        Some(AMBER)
                    } else if st.status == ProcStatus::Running {
                        Some(ACCENT)
                    } else if st.status == ProcStatus::Starting {
                        Some(BLUE)
                    } else {
                        None
                    };
                    let dirty = sum.map(|s| s.dirty).unwrap_or(0);
                    let hint = (dirty > 0).then(|| dirty.to_string());
                    let resp = kit::project_item(ui, &p.name, sel, !p.runnable, status, hint.as_deref());
                    let mut tip = String::new();
                    if let Some(s) = sum.filter(|s| s.is_repo) {
                        tip.push_str(&format!("On {}", if s.detached { "a detached HEAD".into() } else { s.branch.clone().unwrap_or_default() }));
                        if dirty > 0 {
                            tip.push_str(&format!(" · {dirty} uncommitted"));
                        }
                        if let Some(a) = s.ahead.filter(|a| *a > 0) {
                            tip.push_str(&format!(" · {a} to push"));
                        }
                        if let Some(b) = s.behind.filter(|b| *b > 0) {
                            tip.push_str(&format!(" · {b} to pull"));
                        }
                    }
                    if agents_here > 0 {
                        tip.push_str(&format!("{}{agents_here} agent{} working", if tip.is_empty() { "" } else { " · " }, if agents_here == 1 { "" } else { "s" }));
                    }
                    let resp = if tip.is_empty() { resp } else { resp.on_hover_text(tip) };
                    if resp.clicked() {
                        clicked = Some(p.name.clone());
                    }
                }
                let add = egui::Button::new(RichText::new(format!("{}   Add a folder", kit::ph::PLUS)).size(13.0).color(MUTED)).frame(false);
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    if ui.add(add).clicked() {
                        self.add_open = !self.add_open;
                    }
                });
            });
        if let Some(n) = clicked {
            self.select(&n);
        }

        if self.add_open {
            ui.add_space(6.0);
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
        }
        match self.add_job.take() {
            Some(Outcome::Ok(name)) => {
                self.add_path.clear();
                self.add_error = None;
                self.add_open = false;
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
        let branch = self.summaries.with(|s| s.and_then(|s| s.get(&p.name)).and_then(|s| if s.detached { Some("detached".to_string()) } else { s.branch.clone() }));
        let port = st.detected_port.or(p.port_override).or(p.declared_port);
        let running = matches!(st.status, ProcStatus::Running | ProcStatus::Starting) && st.pid.is_some();
        let mut menu_logs = false;
        let mut menu_finder = false;
        let mut menu_port = false;
        let mut menu_remove = false;

        ui.add_space(18.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            kit::avatar(ui, &p.name, 36.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(RichText::new(&p.name).size(18.0).strong().color(FG));
                    if let Some(b) = &branch {
                        kit::tag(ui, &format!("{}  {}", kit::ph::GIT_BRANCH, crate::util::truncate(b, 28))).on_hover_text(b);
                    }
                    if let Some(f) = &p.framework {
                        kit::tag(ui, f);
                    }
                    if p.manual {
                        kit::tag(ui, "added by hand");
                    }
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(mono(crate::util::tilde(&p.path)).size(11.5).color(MUTED_2));
                    if let Some(sc) = &p.dev_script {
                        ui.label(faint("·"));
                        ui.label(mono(format!("{} run {sc}", p.pm())).size(11.5).color(MUTED_2));
                    }
                    if self.port_editing {
                        ui.label(faint("·  port"));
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
                                    self.push_toast("Port saved. It takes effect on the next start.", false);
                                }
                                Err(e) => self.push_toast(e, true),
                            }
                        }
                        if small_button(ui, "Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            self.port_editing = false;
                        }
                    }
                });
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                // Overflow: the things you need now and then.
                let more = egui::Button::new(kit::icon(kit::ph::DOTS_THREE, 18.0, FG_2))
                    .fill(SURFACE_2)
                    .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                    .corner_radius(CornerRadius::same(kit::RADIUS_SM))
                    .min_size(egui::vec2(32.0, 30.0));
                let resp = ui.add(more).on_hover_text("More");
                let menu_id = ui.make_persistent_id(("project-more", &p.name));
                if resp.clicked() {
                    ui.memory_mut(|m| m.toggle_popup(menu_id));
                }
                egui::popup_below_widget(ui, menu_id, &resp, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                    ui.set_min_width(190.0);
                    if ui.button(format!("{}   Reveal in Finder", kit::ph::FOLDER_OPEN)).clicked() {
                        menu_finder = true;
                    }
                    let logs = if self.dock_open { "Hide server logs" } else { "Show server logs" };
                    if ui.button(format!("{}   {logs}", kit::ph::TERMINAL_WINDOW)).clicked() {
                        menu_logs = true;
                    }
                    if ui.button(format!("{}   Set the port…", kit::ph::PLUG)).clicked() {
                        menu_port = true;
                    }
                    if p.manual {
                        ui.separator();
                        if ui.button(RichText::new(format!("{}   Remove from DevDeck", kit::ph::TRASH)).color(RED)).clicked() {
                            menu_remove = true;
                        }
                    }
                });
                if kit::action(ui, Some(kit::ph::ARROW_SQUARE_OUT), "Open in editor", false, true).on_hover_text("Open in VS Code (falls back to the OS opener)").clicked()
                    && crate::exec::spawn_detached("code", &[&p.path]).is_err()
                {
                    let _ = crate::exec::spawn_detached(crate::exec::opener(), &[&p.path]);
                }
                if running {
                    if kit::action(ui, Some(kit::ph::STOP), "Stop", false, true).clicked() {
                        manager().stop(&p.name);
                    }
                    if kit::action(ui, Some(kit::ph::ARROW_CLOCKWISE), "Restart", false, true).clicked() {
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
                } else if kit::action(ui, Some(kit::ph::PLAY), "Start", true, p.runnable).on_disabled_hover_text("No dev, start or serve script").clicked() {
                    self.start(p);
                }
                // Server state, in words.
                ui.add_space(4.0);
                match (st.status, port) {
                    (ProcStatus::Running, Some(pt)) => {
                        let url = format!("http://localhost:{pt}");
                        if ui.link(RichText::new(format!("localhost:{pt}")).monospace().size(12.0).color(PRIMARY)).on_hover_text(&url).clicked() {
                            crate::exec::open_url(&url);
                        }
                        ui.label(RichText::new(format!("Running {}", format_uptime(st.started_at, now))).size(12.5).color(FG_2));
                        dot(ui, ACCENT, false);
                        ui.ctx().request_repaint_after(Duration::from_secs(1));
                    }
                    (status, pt) => {
                        if let Some(pt) = pt {
                            ui.label(mono(format!(":{pt}")).size(12.0).color(MUTED_2));
                        }
                        let text = match status {
                            ProcStatus::Starting => "Dev server starting",
                            ProcStatus::Running => "Dev server running",
                            _ if !p.runnable => "No dev server",
                            _ => "Dev server stopped",
                        };
                        ui.label(RichText::new(text).size(12.5).color(MUTED));
                        dot(ui, proc_color(status), status == ProcStatus::Starting);
                    }
                }
            });
        });
        ui.add_space(14.0);

        if menu_finder {
            let _ = crate::exec::spawn_detached(crate::exec::opener(), &[&p.path]);
        }
        if menu_logs {
            self.dock_open = !self.dock_open;
        }
        if menu_port {
            self.port_input = p.port_override.map(|p| p.to_string()).unwrap_or_default();
            self.port_editing = true;
        }
        if menu_remove {
            self.remove_confirm = Confirm::ask(
                format!("Remove {} from DevDeck?", p.name),
                "Only the DevDeck entry is removed. The folder and its files stay untouched, and you can add it back any time.",
                "Remove",
                None,
                true,
            );
        }
    }

    fn tabs(&mut self, ui: &mut egui::Ui, p: &ProjectInfo) {
        let dirty = self.summaries.with(|s| s.and_then(|s| s.get(&p.name)).map(|s| s.dirty).unwrap_or(0));
        let prs = self.state.as_ref().and_then(|s| s.github.with(|g| g.map(|g| g.prs.len()))).unwrap_or(0);
        let agents_live = self.live_by_project.get(&p.name).copied().unwrap_or(0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 24.0;
            for (t, label) in TABS {
                let active = self.tab == t;
                let count = match t {
                    Tab::Changes => dirty,
                    Tab::Prs => prs,
                    Tab::Agents => agents_live,
                    _ => 0,
                };
                let fg = if active { FG } else { MUTED };
                let font = egui::FontId::proportional(13.5);
                let text = ui.painter().layout_no_wrap(label.to_string(), font, fg);
                let pill = (count > 0).then(|| ui.painter().layout_no_wrap(count.to_string(), egui::FontId::monospace(10.5), FG_2));
                let pill_w = pill.as_ref().map(|g| g.size().x + 12.0 + 7.0).unwrap_or(0.0);
                let size = egui::vec2(text.size().x + pill_w, 34.0);
                let (r, resp) = ui.allocate_exact_size(size, egui::Sense::click());
                let hover = ui.ctx().animate_bool(resp.id.with("h"), resp.hovered());
                let fg = if active { FG } else { lerp_color(MUTED, FG_2, hover) };
                let ty = r.top() + 6.0;
                ui.painter().galley(egui::pos2(r.left(), ty), text, fg);
                if let Some(g) = pill {
                    let pr = egui::Rect::from_min_size(egui::pos2(r.right() - pill_w + 7.0, ty + 1.0), egui::vec2(g.size().x + 12.0, 17.0));
                    ui.painter().rect_filled(pr, CornerRadius::same(9), SURFACE_3);
                    ui.painter().galley(pr.center() - g.size() / 2.0, g, FG_2);
                }
                if active {
                    let bar = egui::Rect::from_min_max(egui::pos2(r.left(), r.bottom() - 2.0), r.right_bottom());
                    ui.painter().rect_filled(bar, CornerRadius::same(1), PRIMARY);
                }
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.tab = t;
                }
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
        if let Some((repo, prompt)) = s.draft_run {
            // Memory knows repos by GitHub slug ("owner/name"); projects are
            // folder names. Match the folder name first, then each project's
            // origin remote (one git call per project, only on this click).
            let list: Vec<(String, String)> =
                self.projects.with(|ps| ps.map(|ps| ps.iter().map(|p| (p.name.clone(), p.path.clone())).collect()).unwrap_or_default());
            let tail = repo.rsplit('/').next().unwrap_or(&repo).to_string();
            let found = list.iter().find(|(name, _)| *name == repo || *name == tail).map(|(n, _)| n.clone()).or_else(|| {
                list.iter()
                    .find(|(_, path)| {
                        crate::github::resolve_slugs(std::path::Path::new(path))
                            .push_repo
                            .map(|s| s.eq_ignore_ascii_case(&repo))
                            .unwrap_or(false)
                    })
                    .map(|(n, _)| n.clone())
            });
            match found {
                Some(name) => {
                    self.select(&name);
                    self.tab = Tab::Agents;
                    if let Some(st) = &mut self.state {
                        st.agents.draft(&prompt);
                    }
                }
                None => self.push_toast(format!("No project in DevDeck matches {repo}"), true),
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
                let view = self.view;
                self.select(&first);
                self.view = view;
            }
        }

        // The rail can change the selection, so it runs before the selected
        // project is resolved for the rest of the frame.
        egui::SidePanel::left("rail")
            .resizable(false)
            .exact_width(240.0)
            .frame(egui::Frame::new().fill(RAIL).stroke(Stroke::new(1.0_f32, BORDER)).inner_margin(Margin::symmetric(10, 0)))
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
            HubView::Home => {
                egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show(ctx, |ui| self.home(ui));
            }
            HubView::Workspace => {
                if let Some(p) = &project {
                    egui::TopBottomPanel::top("header")
                        .frame(egui::Frame::new().fill(BG).stroke(Stroke::new(1.0_f32, BORDER)).inner_margin(Margin { left: 28, right: 28, top: 0, bottom: 0 }))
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
