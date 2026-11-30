//! Changes: stage, unstage, discard and commit, with a diff for the selected
//! file. Discard is unrecoverable, so it needs the project name typed.
//!
//! When agent runs have their own worktrees, a scope bar switches between
//! the project's checkout and each worktree. A worktree shows everything it
//! changed since it forked (commits, uncommitted edits, new files) and can
//! be merged, opened as a draft PR, or discarded.

use eframe::egui::{self, RichText};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use super::theme::*;
use super::widgets::*;
use super::{file_state_color, ProjectState, Signals};
use crate::agents::agents;
use crate::agents::types::{AgentStatus, ToolEffect, WorktreeRef};
use crate::bg::{Job, Loader, Outcome};
use crate::git::{self, DiffSummary, FileChange};
use crate::orch::worktree;
use crate::scan::ProjectInfo;

#[derive(Default)]
pub struct ChangesState {
    selected: Option<(String, bool, bool)>,
    diff: Loader<String>,
    message: String,
    amend: bool,
    job: Job,
    confirm: Confirm,
    pending_discard: Vec<String>,

    /// DevDeck worktrees of this project.
    worktrees: Loader<Vec<WorktreeRef>>,
    /// The worktree being shown; None is the project's own checkout.
    worktree: Option<String>,
    wt_summary: Loader<Option<DiffSummary>>,
    /// (path, untracked) of the file whose diff is shown.
    wt_selected: Option<(String, bool)>,
    wt_diff: Loader<String>,
    wt_job: Job,
    /// Set while a merge or discard runs: on success the worktree is gone.
    wt_closing: bool,
    wt_confirm: Confirm,
    wt_pending: Option<WtAction>,
    /// Size of every worktree's change, for the scope cards.
    wt_stats: Loader<HashMap<String, WtStat>>,
    /// Pre-merge checks and the runs that worked in the shown worktree.
    wt_checks: Loader<WtChecks>,
    /// (session id, prompt) of live runs working in the project's own
    /// checkout: they may still be writing the files listed here.
    live_here: Loader<Vec<(String, String)>>,
}

#[derive(Clone, Default)]
struct WtStat {
    added: u32,
    removed: u32,
    files: usize,
}

#[derive(Clone, Default)]
struct WtChecks {
    merge: Option<git::MergeCheck>,
    /// (file, other worktree's label) for files another worktree also changed.
    overlaps: Vec<(String, String)>,
    /// Paths (relative to the worktree) that a tool call named. A changed
    /// file outside this set was changed by a shell command.
    tool_paths: HashSet<String>,
    /// (session id, prompt, status) of runs that worked here, newest first.
    runs: Vec<(String, String, AgentStatus)>,
}

fn wt_checks(w: WorktreeRef) -> WtChecks {
    let mut c = WtChecks { merge: Some(git::merge_check(Path::new(&w.project_path), &w.branch)), ..Default::default() };
    let mine: HashSet<String> = worktree::summary(&w).map(|d| d.files.into_iter().map(|f| f.path).collect()).unwrap_or_default();
    for other in worktree::list(&w.project).into_iter().filter(|o| o.id != w.id) {
        if let Some(d) = worktree::summary(&other) {
            for f in d.files.into_iter().filter(|f| mine.contains(&f.path)) {
                c.overlaps.push((f.path, other.label.clone()));
            }
        }
    }
    let prefix = format!("{}/", w.path.trim_end_matches('/'));
    for s in agents().history(Some(&w.project)).into_iter().filter(|s| s.worktree_path.as_deref() == Some(w.path.as_str())) {
        if let Some(full) = agents().load(&s.id) {
            for t in full.tool_calls.iter().filter(|t| t.effect == ToolEffect::Write) {
                if let Some(rel) = t.path.as_deref().and_then(|p| p.strip_prefix(&prefix)) {
                    c.tool_paths.insert(rel.to_string());
                }
            }
        }
        c.runs.push((s.id.clone(), s.prompt.clone(), s.status));
    }
    c
}

fn wt_stats(project: String) -> HashMap<String, WtStat> {
    worktree::list(&project)
        .into_iter()
        .filter_map(|w| worktree::summary(&w).map(|d| (w.id.clone(), WtStat { added: d.added, removed: d.removed, files: d.files.len() })))
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WtAction {
    Merge,
    Discard,
}

impl ChangesState {
    /// Show a worktree (from a run's "Review changes").
    pub fn open_worktree(&mut self, id: &str) {
        self.select_scope(Some(id.to_string()));
        self.worktrees.invalidate();
    }

    fn select_scope(&mut self, id: Option<String>) {
        if self.worktree != id {
            self.worktree = id;
            self.wt_summary.clear();
            self.wt_selected = None;
            self.wt_diff.clear();
            self.wt_checks.clear();
        }
    }
}

pub fn show(ui: &mut egui::Ui, p: &ProjectInfo, st: &mut ProjectState, sig: &mut Signals) {
    st.ensure_git(p);
    if scope_bar(ui, p, st, sig) {
        return;
    }
    let Some(git) = st.git.get() else {
        egui::Frame::new().inner_margin(egui::Margin::same(18)).show(ui, |ui| spinner_label(ui, "Reading git status…"));
        return;
    };
    if !git.is_repo {
        empty_state(ui, "Not a git repository", Some("Nothing to stage here."));
        return;
    }
    let status = git.status.clone().unwrap_or_default();
    let cs = &mut st.changes;
    let dir = p.path.clone();

    if sig.outcome(cs.job.take()) {
        cs.diff.clear();
        sig.git_changed = true;
    }

    // A selected file that moved sides (staged ↔ unstaged) is followed there;
    // one that vanished (committed, discarded) clears the selection.
    if let Some((path, side, _)) = cs.selected.clone() {
        let here = status.files.iter().find(|f| f.path == path && if side { f.staged } else { f.unstaged });
        if here.is_none() {
            cs.selected = status
                .files
                .iter()
                .find(|f| f.path == path)
                .map(|f| (f.path.clone(), f.staged && !f.unstaged, f.untracked));
            cs.diff.clear();
        }
    }

    let staged: Vec<&FileChange> = status.files.iter().filter(|f| f.staged).collect();
    let unstaged: Vec<&FileChange> = status.files.iter().filter(|f| f.unstaged).collect();

    // Open the first file's diff rather than an empty pane.
    if cs.selected.is_none() {
        if let Some(f) = unstaged.first().copied().or_else(|| staged.first().copied()) {
            cs.selected = Some((f.path.clone(), !f.unstaged, f.untracked));
            cs.diff.clear();
        }
    }

    let project = p.name.clone();
    cs.live_here.ensure(std::time::Duration::from_secs(10), move || {
        crate::agents::agents()
            .history(Some(&project))
            .into_iter()
            .filter(|r| r.status.live() && r.worktree_path.is_none())
            .map(|r| (r.id, r.prompt))
            .collect()
    });
    let live_here = cs.live_here.get().unwrap_or_default();

    egui::SidePanel::left("changes-list")
        .resizable(true)
        .default_width(380.0)
        .width_range(260.0..=640.0)
        .frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::same(12)))
        .show_inside(ui, |ui| {
            // Commit box pinned to the bottom.
            egui::TopBottomPanel::bottom("commit-box")
                .frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::symmetric(0, 10)))
                .show_inside(ui, |ui| {
                    section_label(ui, "Commit");
                    let r = ui.add(
                        egui::TextEdit::multiline(&mut cs.message)
                            .hint_text(RichText::new("Message (⌘/Ctrl + Enter to commit)").color(MUTED_2))
                            .desired_rows(3)
                            .desired_width(f32::INFINITY),
                    );
                    let submit = r.has_focus() && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut cs.amend, RichText::new("Amend last commit").size(12.0).color(MUTED));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let can = !cs.message.trim().is_empty() && (cs.amend || !staged.is_empty()) && !cs.job.running();
                            let label = if cs.amend { "Amend" } else { "Commit" };
                            if (button(ui, label, Variant::Primary, can).clicked() || (submit && can)) && can {
                                let (d, m, a) = (dir.clone(), cs.message.clone(), cs.amend);
                                cs.job.run(move || git::commit(Path::new(&d), &m, a).map(|out| out.lines().next().unwrap_or("Committed").to_string()));
                                cs.message.clear();
                                cs.amend = false;
                            }
                            if cs.job.running() {
                                ui.add(egui::Spinner::new().size(12.0));
                            }
                        });
                    });
                    if staged.is_empty() && !cs.amend && !status.files.is_empty() {
                        ui.label(faint("Stage files to commit them."));
                    }
                });

            egui::ScrollArea::vertical().id_salt("changes-files").auto_shrink([false, false]).show(ui, |ui| {
                if status.files.is_empty() {
                    ui.add_space(20.0);
                    ui.label(muted("Working tree clean."));
                    return;
                }
                if let Some((id, prompt)) = live_here.first() {
                    egui::Frame::new()
                        .fill(tint(AMBER, 0.08))
                        .stroke(egui::Stroke::new(1.0_f32, tint(AMBER, 0.3)))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let n = live_here.len();
                            let who = if n == 1 { "An agent run is".to_string() } else { format!("{n} agent runs are") };
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("{who} live in this checkout and may still be editing these files. Commit after it finishes."))
                                        .color(AMBER)
                                        .size(12.0),
                                )
                                .wrap(),
                            );
                            ui.horizontal(|ui| {
                                ui.add(egui::Label::new(faint(crate::util::truncate(prompt, 60))).truncate());
                                if small_button(ui, "Open run").clicked() {
                                    sig.open_session = Some((p.name.clone(), id.clone()));
                                }
                            });
                        });
                    ui.add_space(6.0);
                }
                if status.files.iter().any(|f| f.state == git::FileState::Conflicted) {
                    warn_note(ui, "Merge conflicts — resolve them before committing.");
                    ui.add_space(6.0);
                }

                // Staged
                ui.horizontal(|ui| {
                    section_label(ui, &format!("Staged · {}", staged.len()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !staged.is_empty() && small_button(ui, "Unstage all").clicked() {
                            let paths: Vec<String> = staged.iter().map(|f| f.path.clone()).collect();
                            let d = dir.clone();
                            cs.job.run(move || {
                                let r = git::unstage(Path::new(&d), &paths);
                                r.ok.then(String::new).ok_or_else(|| r.err_text("Git command failed"))
                            });
                        }
                    });
                });
                for f in &staged {
                    file_row(ui, cs, f, true, &dir, &p.name);
                }
                ui.add_space(10.0);

                // Unstaged
                ui.horizontal(|ui| {
                    section_label(ui, &format!("Changes · {}", unstaged.len()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !unstaged.is_empty() {
                            if small_button(ui, "Discard all…").clicked() {
                                cs.pending_discard = unstaged.iter().map(|f| f.path.clone()).collect();
                                cs.confirm = Confirm::ask(
                                    format!("Discard {} change{}?", unstaged.len(), if unstaged.len() == 1 { "" } else { "s" }),
                                    "This cannot be undone — there is no reflog for uncommitted work. Untracked files are deleted.",
                                    "Discard",
                                    Some(p.name.clone()),
                                    true,
                                );
                            }
                            if small_button(ui, "Stage all").clicked() {
                                let paths: Vec<String> = unstaged.iter().map(|f| f.path.clone()).collect();
                                let d = dir.clone();
                                cs.job.run(move || {
                                    let r = git::stage(Path::new(&d), &paths);
                                    r.ok.then(String::new).ok_or_else(|| r.err_text("Git command failed"))
                                });
                            }
                        }
                    });
                });
                for f in &unstaged {
                    file_row(ui, cs, f, false, &dir, &p.name);
                }
            });
        });

    // Diff
    egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show_inside(ui, |ui| {
        let Some((path, staged, untracked)) = cs.selected.clone() else {
            empty_state(ui, "Select a file to see its diff", None);
            return;
        };
        let d = dir.clone();
        let (pp, s, u) = (path.clone(), staged, untracked);
        cs.diff.ensure(std::time::Duration::from_secs(5), move || git::diff(Path::new(&d), &pp, s, u));
        egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(mono(&path).strong());
                badge(ui, if staged { "staged" } else if untracked { "untracked" } else { "unstaged" }, if staged { ACCENT } else { AMBER });
            });
        });
        horizontal_rule(ui);
        match cs.diff.get() {
            None => {
                egui::Frame::new().inner_margin(egui::Margin::same(14)).show(ui, |ui| spinner_label(ui, "Loading diff…"));
            }
            Some(d) if d.trim().is_empty() => {
                egui::Frame::new().inner_margin(egui::Margin::same(14)).show(ui, |ui| ui.label(faint("No textual diff (binary, mode change, or a directory).")));
            }
            Some(d) => diff_view(ui, &d),
        }
    });

    if cs.confirm.show(ui.ctx()) == ConfirmResult::Confirmed {
        let paths = std::mem::take(&mut cs.pending_discard);
        let d = dir.clone();
        let n = paths.len();
        cs.selected = None;
        cs.job.run(move || {
            let r = git::discard(Path::new(&d), &paths);
            r.ok.then(|| format!("Discarded {n} change{}", if n == 1 { "" } else { "s" })).ok_or_else(|| r.err_text("Discard failed"))
        });
    }
}

fn file_row(ui: &mut egui::Ui, cs: &mut ChangesState, f: &FileChange, staged_side: bool, dir: &str, project: &str) {
    let key = (f.path.clone(), staged_side, f.untracked);
    let selected = cs.selected.as_ref() == Some(&key);
    ui.horizontal(|ui| {
        ui.label(RichText::new(f.state.letter()).monospace().strong().color(file_state_color(f.state)));
        let name = crate::util::basename(f.path.trim_end_matches('/'));
        let dirpart = crate::util::dirname_rel(f.path.trim_end_matches('/'));
        let text = if dirpart.is_empty() { name.clone() } else { format!("{name}  {dirpart}") };
        let label = egui::SelectableLabel::new(selected, RichText::new(text).size(12.5));
        let r = ui.add(label).on_hover_text(match &f.orig_path {
            Some(o) => format!("{o} -> {}", f.path),
            None => f.path.clone(),
        });
        if r.clicked() {
            cs.selected = Some(key.clone());
            cs.diff.clear();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let paths = vec![f.path.clone()];
            let d = dir.to_string();
            if staged_side {
                if small_button(ui, "−").on_hover_text("Unstage").clicked() {
                    cs.job.run(move || {
                        let r = git::unstage(Path::new(&d), &paths);
                        r.ok.then(String::new).ok_or_else(|| r.err_text("Git command failed"))
                    });
                }
            } else {
                if small_button(ui, "+").on_hover_text("Stage").clicked() {
                    let (d2, p2) = (d.clone(), paths.clone());
                    cs.job.run(move || {
                        let r = git::stage(Path::new(&d2), &p2);
                        r.ok.then(String::new).ok_or_else(|| r.err_text("Git command failed"))
                    });
                }
                if small_button(ui, "↺").on_hover_text("Discard…").clicked() {
                    cs.pending_discard = paths;
                    cs.confirm = Confirm::ask(
                        format!("Discard changes to {}?", f.path),
                        if f.untracked { "The untracked file will be deleted. This cannot be undone." } else { "This cannot be undone." },
                        "Discard",
                        Some(project.to_string()),
                        true,
                    );
                }
            }
        });
    });
}

/// Unified diff with add/delete/hunk colouring.
pub fn diff_view(ui: &mut egui::Ui, diff: &str) {
    let lines: Vec<&str> = diff.lines().collect();
    let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 3.0;
    egui::ScrollArea::both().id_salt("diff").auto_shrink([false, false]).show_rows(ui, row_h, lines.len(), |ui, range| {
        for l in &lines[range] {
            let (fg, bg) = if l.starts_with("+++") || l.starts_with("---") || l.starts_with("diff ") || l.starts_with("index ") {
                (MUTED_2, None)
            } else if l.starts_with('+') {
                (ACCENT, Some(tint(ACCENT, 0.12)))
            } else if l.starts_with('-') {
                (RED, Some(tint(RED, 0.12)))
            } else if l.starts_with("@@") {
                (BLUE, Some(tint(BLUE, 0.08)))
            } else {
                (MUTED, None)
            };
            let slot = ui.painter().add(egui::Shape::Noop);
            let resp = ui.add(egui::Label::new(RichText::new(format!(" {l}")).monospace().size(11.5).color(fg)).extend());
            if let Some(bg) = bg {
                let r = egui::Rect::from_min_max(
                    egui::pos2(ui.max_rect().left(), resp.rect.top()),
                    egui::pos2(ui.max_rect().right().max(resp.rect.right()), resp.rect.bottom()),
                );
                ui.painter().set(slot, egui::Shape::rect_filled(r, 0.0, bg));
            }
        }
    });
}

/* ── Worktrees ─────────────────────────────────────────────────────────── */

/// The checkout / worktree switcher. Returns true when a worktree is shown,
/// in which case the checkout view is skipped.
fn scope_bar(ui: &mut egui::Ui, p: &ProjectInfo, st: &mut ProjectState, sig: &mut Signals) -> bool {
    let current_branch = st.git.with(|g| g.and_then(|g| g.status.as_ref()).and_then(|s| s.branch.clone()));
    let checkout_dirty = st.git.with(|g| g.and_then(|g| g.status.as_ref()).map(|s| s.files.iter().filter(|f| !f.untracked).count()).unwrap_or(0));
    let checkout_changes = st.git.with(|g| g.and_then(|g| g.status.as_ref()).map(|s| s.files.len()).unwrap_or(0));
    let cs = &mut st.changes;
    // A finished merge, PR or discard, handled whichever scope is showing.
    if let Some(o) = cs.wt_job.take() {
        let ok = matches!(o, Outcome::Ok(_));
        sig.outcome(Some(o));
        cs.wt_summary.invalidate();
        cs.wt_diff.clear();
        cs.worktrees.invalidate();
        if ok {
            sig.git_changed = true;
            if cs.wt_closing {
                cs.select_scope(None);
            }
        }
        cs.wt_closing = false;
    }
    let project = p.name.clone();
    cs.worktrees.ensure(Duration::from_secs(5), move || worktree::list(&project));
    let wts = cs.worktrees.get().unwrap_or_default();
    if let Some(id) = cs.worktree.clone() {
        // Merged or discarded elsewhere: fall back to the checkout.
        if cs.worktrees.has() && !cs.worktrees.loading() && !wts.iter().any(|w| w.id == id) {
            cs.select_scope(None);
        }
    }
    if wts.is_empty() && cs.worktree.is_none() {
        return false;
    }

    let project = p.name.clone();
    cs.wt_stats.ensure(Duration::from_secs(10), move || wt_stats(project));
    let stats = cs.wt_stats.get().unwrap_or_default();
    let live_in: HashSet<String> = agents().list(Some(&p.name)).into_iter().filter(|s| s.status.live()).filter_map(|s| s.worktree_path).collect();

    egui::TopBottomPanel::top("changes-scope").frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::symmetric(12, 8))).show_inside(ui, |ui| {
        egui::ScrollArea::horizontal().id_salt("scope-cards").show(ui, |ui| {
            ui.horizontal(|ui| {
                let sub = format!(
                    "{} · {}",
                    current_branch.clone().unwrap_or_else(|| "detached".into()),
                    if checkout_changes == 0 { "clean".to_string() } else { format!("{checkout_changes} changed") }
                );
                if scope_card(ui, cs.worktree.is_none(), None, "Your checkout", &sub, MUTED).clicked() {
                    cs.select_scope(None);
                }
                for w in &wts {
                    let on = cs.worktree.as_deref() == Some(w.id.as_str());
                    let live = live_in.contains(&w.path);
                    let st = stats.get(&w.id);
                    let (sub, color) = match (live, st) {
                        (true, Some(x)) => (format!("agent working · +{} −{}", x.added, x.removed), AMBER),
                        (true, None) => ("agent working".to_string(), AMBER),
                        (false, Some(x)) if x.files == 0 => ("no changes".to_string(), MUTED_2),
                        (false, Some(x)) => (format!("+{} −{} · {} file{}", x.added, x.removed, x.files, if x.files == 1 { "" } else { "s" }), ACCENT),
                        (false, None) => ("…".to_string(), MUTED_2),
                    };
                    let r = scope_card(ui, on, Some(color), &crate::util::truncate(&w.label, 34), &sub, color);
                    if r.on_hover_text(format!("{}\n{}", w.branch, w.path)).clicked() {
                        cs.select_scope(Some(w.id.clone()));
                    }
                }
            });
        });
    });

    let Some(id) = cs.worktree.clone() else { return false };
    match wts.iter().find(|w| w.id == id) {
        Some(w) => worktree_view(ui, p, cs, w, current_branch, checkout_dirty, sig),
        None => {
            egui::Frame::new().inner_margin(egui::Margin::same(18)).show(ui, |ui| spinner_label(ui, "Loading worktree…"));
        }
    }
    true
}

/// A two-line selectable card in the scope bar.
fn scope_card(ui: &mut egui::Ui, selected: bool, dot_color: Option<egui::Color32>, title: &str, sub: &str, sub_color: egui::Color32) -> egui::Response {
    let inner = egui::Frame::new()
        .fill(if selected { tint(BLUE, 0.08) } else { BG })
        .stroke(egui::Stroke::new(1.0_f32, if selected { BLUE } else { BORDER_STRONG }))
        .corner_radius(9)
        .inner_margin(egui::Margin::symmetric(12, 7))
        .show(ui, |ui| {
            ui.set_min_width(160.0);
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    if let Some(c) = dot_color {
                        dot(ui, c, false);
                    }
                    ui.label(RichText::new(title).strong().size(12.5));
                });
                ui.label(RichText::new(sub).monospace().size(10.5).color(sub_color));
            });
        });
    ui.interact(inner.response.rect, inner.response.id.with("scope"), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// One line of the pre-merge checklist.
fn check_line(ui: &mut egui::Ui, state: Option<bool>, text: &str) {
    ui.horizontal(|ui| {
        let (sym, c) = match state {
            Some(true) => ("✔", ACCENT),
            Some(false) => ("!", AMBER),
            None => ("○", MUTED_2),
        };
        ui.label(RichText::new(sym).strong().color(c));
        ui.add(egui::Label::new(RichText::new(text).size(12.5).color(if state.is_none() { MUTED } else { FG })).wrap());
    });
}

/// +/− as five blocks, like GitHub's diffstat.
fn diffstat(ui: &mut egui::Ui, added: Option<u32>, removed: Option<u32>) {
    let (a, r) = (added.unwrap_or(0) as f32, removed.unwrap_or(0) as f32);
    let total = a + r;
    let green = if total > 0.0 { ((a / total) * 5.0).round() as usize } else { 0 };
    let red = if total > 0.0 { 5 - green.min(5) } else { 0 };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(5.0 * 9.0, 8.0), egui::Sense::hover());
    for i in 0..5 {
        let c = if i < green { ACCENT } else if i < green + red { RED } else { BORDER_STRONG };
        let r = egui::Rect::from_min_size(rect.min + egui::vec2(i as f32 * 9.0, 0.0), egui::vec2(8.0, 8.0));
        ui.painter().rect_filled(r, egui::CornerRadius::same(1), c);
    }
}

#[allow(clippy::too_many_arguments)]
fn worktree_view(ui: &mut egui::Ui, p: &ProjectInfo, cs: &mut ChangesState, w: &WorktreeRef, target: Option<String>, checkout_dirty: usize, sig: &mut Signals) {
    let live = agents().list(Some(&p.name)).iter().any(|s| s.status.live() && s.worktree_path.as_deref() == Some(w.path.as_str()));
    let (path, base) = (w.path.clone(), w.base_sha.clone());
    cs.wt_summary.ensure(Duration::from_secs(if live { 3 } else { 10 }), move || git::diff_summary(Path::new(&path), &base));
    let wc = w.clone();
    cs.wt_checks.ensure(Duration::from_secs(if live { 6 } else { 20 }), move || wt_checks(wc));
    let checks = cs.wt_checks.get();
    let busy = cs.wt_job.running();
    let target_label = target.clone().unwrap_or_else(|| "the checked-out branch".into());

    egui::SidePanel::left("wt-files")
        .resizable(true)
        .default_width(380.0)
        .width_range(280.0..=640.0)
        .frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::same(12)))
        .show_inside(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(&w.label).strong().size(13.0)).wrap());
            ui.label(mono(&w.branch).size(11.0).color(BLUE));
            let base = w.base_branch.clone().unwrap_or_else(|| "a detached HEAD".into());
            ui.label(faint(format!("forked from {base} at {} · {}", w.base_sha.chars().take(8).collect::<String>(), crate::util::relative_time(w.created_at))));
            ui.add_space(6.0);

            match cs.wt_summary.get() {
                None => spinner_label(ui, "Reading changes…"),
                Some(None) => error_note(ui, "Could not read this worktree's changes."),
                Some(Some(d)) => {
                    let mut parts = vec![format!("{} file{}", d.files.len(), if d.files.len() == 1 { "" } else { "s" }), format!("+{} −{}", d.added, d.removed)];
                    if d.commits > 0 {
                        parts.push(format!("{} commit{}", d.commits, if d.commits == 1 { "" } else { "s" }));
                    }
                    if d.uncommitted {
                        parts.push("uncommitted work".into());
                    }
                    ui.label(faint(parts.join(" · ")));
                }
            }
            ui.add_space(6.0);

            section_label(ui, "Before you merge");
            match checks.as_ref().and_then(|c| c.merge.clone()) {
                Some(git::MergeCheck::Clean) => check_line(ui, Some(true), &format!("Committed work merges cleanly into {target_label}")),
                Some(git::MergeCheck::Conflicts(files)) => check_line(ui, Some(false), &format!("Would conflict with {target_label} in {}", files.iter().take(3).cloned().collect::<Vec<_>>().join(", "))),
                Some(git::MergeCheck::Unknown) => check_line(ui, None, "Conflict check needs git 2.38 or newer"),
                None => check_line(ui, None, "Checking for conflicts…"),
            }
            match checks.as_ref().map(|c| &c.overlaps) {
                Some(o) if o.is_empty() => check_line(ui, Some(true), "No other worktree touches these files"),
                Some(o) => {
                    let (file, other) = &o[0];
                    let more = if o.len() > 1 { format!(" and {} more", o.len() - 1) } else { String::new() };
                    check_line(ui, Some(false), &format!("{file} is also changed in \"{}\"{more}", crate::util::truncate(other, 40)));
                }
                None => check_line(ui, None, "Comparing with other worktrees…"),
            }
            if checkout_dirty == 0 {
                check_line(ui, Some(true), "Your checkout has no uncommitted changes");
            } else {
                check_line(ui, Some(false), &format!("Your checkout has {checkout_dirty} uncommitted change{}. Commit or stash first.", if checkout_dirty == 1 { "" } else { "s" }));
            }
            ui.add_space(6.0);

            if live {
                warn_note(ui, "An agent run is still working in this worktree. Merge and discard are available once it finishes.");
                ui.add_space(4.0);
            }
            let has_changes = cs.wt_summary.get().flatten().map(|d| !d.files.is_empty() || d.commits > 0).unwrap_or(false);
            ui.horizontal_wrapped(|ui| {
                if button(ui, &format!("Merge into {target_label}"), Variant::Primary, !live && !busy && has_changes && target.is_some() && checkout_dirty == 0)
                    .on_hover_text("Commits anything uncommitted, merges with one merge commit, then removes the worktree. Stops without changing anything if it would conflict.")
                    .clicked()
                {
                    cs.wt_pending = Some(WtAction::Merge);
                    cs.wt_confirm = Confirm::ask(
                        format!("Merge {} into {target_label}?", w.branch),
                        "Uncommitted work in the worktree is committed first. Your checkout gets one merge commit, and the worktree and its branch are then removed. Your checkout must have no uncommitted changes.",
                        "Merge",
                        Some(p.name.clone()),
                        false,
                    );
                }
                if button(ui, "Open draft PR", Variant::Default, !live && !busy && has_changes)
                    .on_hover_text("Commits anything uncommitted, pushes the branch to origin and opens a draft pull request. The worktree is kept.")
                    .clicked()
                {
                    let wt = w.clone();
                    let title = w.label.clone();
                    let body = format!(
                        "Opened from DevDeck. The work was done by an agent run in its own worktree on `{}`, forked from {} at {}.",
                        w.branch,
                        w.base_branch.clone().unwrap_or_else(|| "a detached HEAD".into()),
                        w.base_sha.chars().take(10).collect::<String>()
                    );
                    cs.wt_job.run(move || worktree::open_pr(&wt, &title, &body));
                }
                if button(ui, "Discard…", Variant::Danger, !live && !busy).clicked() {
                    cs.wt_pending = Some(WtAction::Discard);
                    cs.wt_confirm = Confirm::ask(
                        "Discard this worktree?",
                        format!("Deletes the worktree folder and the branch {}. Anything not merged is lost. This cannot be undone.", w.branch),
                        "Discard",
                        Some(p.name.clone()),
                        true,
                    );
                }
                if small_button(ui, "Open folder").clicked() {
                    let _ = crate::exec::spawn_detached(crate::exec::opener(), &[w.path.as_str()]);
                }
                if busy {
                    ui.add(egui::Spinner::new().size(12.0));
                }
            });
            ui.add_space(8.0);
            horizontal_rule(ui);
            ui.add_space(4.0);

            let files = cs.wt_summary.get().flatten().map(|d| d.files).unwrap_or_default();
            let tool_paths = checks.as_ref().filter(|c| !c.runs.is_empty()).map(|c| c.tool_paths.clone());
            let by_shell = tool_paths.as_ref().map(|t| files.iter().filter(|f| !t.contains(&f.path)).count()).unwrap_or(0);
            ui.horizontal(|ui| {
                section_label(ui, "Changed since fork");
                if by_shell > 0 {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(faint(format!("{by_shell} by shell, not tool calls"))).on_hover_text("Changed by a command (a formatter, sed, a code generator) rather than by an edit tool, so only git saw it.");
                    });
                }
            });
            egui::ScrollArea::vertical().id_salt("wt-file-list").auto_shrink([false, false]).show(ui, |ui| {
                if files.is_empty() && cs.wt_summary.has() {
                    ui.label(muted("No changes yet."));
                }
                for f in &files {
                    let key = (f.path.clone(), f.untracked);
                    let selected = cs.wt_selected.as_ref() == Some(&key);
                    ui.horizontal(|ui| {
                        let (letter, color) = if f.untracked { ("U", ACCENT) } else { ("M", AMBER) };
                        ui.label(RichText::new(letter).monospace().strong().color(color));
                        let name = crate::util::basename(&f.path);
                        let dir = crate::util::dirname_rel(&f.path);
                        let text = if dir.is_empty() { name } else { format!("{name}  {dir}") };
                        if ui.add(egui::SelectableLabel::new(selected, RichText::new(text).size(12.5))).on_hover_text(&f.path).clicked() {
                            cs.wt_selected = Some(key.clone());
                            cs.wt_diff.clear();
                        }
                        if tool_paths.as_ref().map(|t| !t.contains(&f.path)).unwrap_or(false) {
                            badge(ui, "shell", VIOLET);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !f.untracked {
                                diffstat(ui, f.added, f.removed);
                            }
                            match (f.added, f.removed) {
                                (Some(a), Some(r)) => {
                                    ui.label(faint(format!("+{a} −{r}")));
                                }
                                _ if f.untracked => {
                                    ui.label(faint("new"));
                                }
                                _ => {
                                    ui.label(faint("binary"));
                                }
                            }
                        });
                    });
                }
            });
        });

    if let Some(c) = checks.as_ref().filter(|c| !c.runs.is_empty()) {
        egui::TopBottomPanel::bottom("wt-made-by").frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::symmetric(14, 8))).show_inside(ui, |ui| {
            for (id, prompt, status) in c.runs.iter().take(3) {
                ui.horizontal(|ui| {
                    dot(ui, agent_color(*status), status.live());
                    ui.label(faint("Made by"));
                    ui.add(egui::Label::new(RichText::new(crate::util::truncate(prompt, 90)).size(12.5)).truncate());
                    ui.label(faint(status.label()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if small_button(ui, "Open run").clicked() {
                            sig.open_session = Some((p.name.clone(), id.clone()));
                        }
                    });
                });
            }
        });
    }

    egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show_inside(ui, |ui| {
        let Some((file, untracked)) = cs.wt_selected.clone() else {
            empty_state(ui, "Select a file to see its diff", Some("Diffs are against the commit the worktree forked from, so they include the agent's commits and its uncommitted edits."));
            return;
        };
        let (path, base, f2) = (w.path.clone(), w.base_sha.clone(), file.clone());
        cs.wt_diff.ensure(Duration::from_secs(5), move || git::diff_against(Path::new(&path), &base, &f2, untracked));
        egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(mono(&file).strong());
                badge(ui, if untracked { "new file" } else { "changed since fork" }, if untracked { ACCENT } else { AMBER });
            });
        });
        horizontal_rule(ui);
        match cs.wt_diff.get() {
            None => {
                egui::Frame::new().inner_margin(egui::Margin::same(14)).show(ui, |ui| spinner_label(ui, "Loading diff…"));
            }
            Some(d) if d.trim().is_empty() => {
                egui::Frame::new().inner_margin(egui::Margin::same(14)).show(ui, |ui| ui.label(faint("No textual diff (binary, mode change, or a directory).")));
            }
            Some(d) => diff_view(ui, &d),
        }
    });

    if cs.wt_confirm.show(ui.ctx()) == ConfirmResult::Confirmed {
        let wt = w.clone();
        match cs.wt_pending.take() {
            Some(WtAction::Merge) => {
                cs.wt_closing = true;
                cs.wt_job.run(move || worktree::merge(&wt));
            }
            Some(WtAction::Discard) => {
                cs.wt_closing = true;
                cs.wt_job.run(move || worktree::remove(&wt, true).map(|_| format!("Discarded {}", wt.branch)));
            }
            None => {}
        }
    }
}
