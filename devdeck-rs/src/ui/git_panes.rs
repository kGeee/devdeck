//! Branches (switch, create, fetch/pull/push) and Pull Requests (list,
//! checks, open, merge) — both through the git and gh CLIs.

use eframe::egui::{self, RichText};
use std::path::Path;

use super::logview::LogView;
use super::theme::*;
use super::widgets::*;
use super::{ProjectState, Signals};
use crate::bg::Job;
use crate::git;
use crate::github::{self, CheckState, PullRequest};
use crate::procman::{manager, task_key, TaskKind, TaskOpts, TaskStatus};
use crate::scan::ProjectInfo;
use crate::util::relative_time;

#[derive(Default)]
pub struct GitPanesState {
    new_branch: String,
    branch_job: Job,
    sync_key: Option<String>,
    sync_log: LogView,
    sync_was_running: bool,
    branch_filter: String,
    show_remote: bool,

    pr_title: String,
    pr_body: String,
    pr_base: String,
    pr_draft: bool,
    pr_form_open: bool,
    pr_job: Job,
    merge: Option<MergeDialog>,
    merge_job: Job,
}

struct MergeDialog {
    number: u64,
    title: String,
    method: &'static str,
    delete_branch: bool,
    typed: String,
}

/* ── Branches ─────────────────────────────────────────────────────────── */

pub fn branches(ui: &mut egui::Ui, p: &ProjectInfo, st: &mut ProjectState, sig: &mut Signals) {
    st.ensure_git(p);
    st.ensure_branches(p);
    let git_ov = st.git.get();
    if let Some(g) = &git_ov {
        if !g.is_repo {
            empty_state(ui, "Not a git repository", None);
            return;
        }
    }
    let status = git_ov.and_then(|g| g.status).unwrap_or_default();
    let list = st.branches.get().unwrap_or_default();
    let gp = &mut st.git_panes;
    let dir = p.path.clone();

    if sig.outcome(gp.branch_job.take()) {
        sig.git_changed = true;
    }

    // A finished sync invalidates ahead/behind and branch lists.
    if let Some(k) = &gp.sync_key {
        let running = manager().task_view(k).map(|t| t.status == TaskStatus::Running).unwrap_or(false);
        if gp.sync_was_running && !running {
            sig.git_changed = true;
        }
        gp.sync_was_running = running;
    }

    egui::ScrollArea::vertical().id_salt("branches").auto_shrink([false, false]).show(ui, |ui| {
        egui::Frame::new().inner_margin(egui::Margin::same(18)).show(ui, |ui| {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    section_label(ui, "Sync");
                    ui.label(mono(match (&status.upstream, status.ahead, status.behind) {
                        (Some(u), Some(a), Some(b)) => format!("{u} · ↑{a} ↓{b}"),
                        _ => "no upstream - push will set one on origin".into(),
                    }).size(11.0).color(MUTED_2));
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    for (action, label, tip) in [
                        ("fetch", "Fetch", "git fetch --all --prune"),
                        ("pull", "Pull", "git pull --ff-only — never creates a merge commit"),
                        ("push", "Push", "git push (sets upstream when missing)"),
                    ] {
                        let key = task_key(&p.path, "git", action);
                        let busy = manager().task_view(&key).map(|t| t.status == TaskStatus::Running).unwrap_or(false);
                        if button(ui, label, Variant::Default, !busy).on_hover_text(tip).clicked() {
                            match git::sync_args(Path::new(&dir), action) {
                                Ok(args) => {
                                    match manager().run_task(TaskOpts {
                                        key: key.clone(),
                                        project: p.name.clone(),
                                        label: action.into(),
                                        kind: TaskKind::Git,
                                        cwd: dir.clone(),
                                        file: "git".into(),
                                        args,
                                    }) {
                                        Ok(()) => {
                                            gp.sync_key = Some(key);
                                            gp.sync_was_running = true;
                                        }
                                        Err(e) => sig.error(e),
                                    }
                                }
                                Err(e) => sig.error(e),
                            }
                        }
                    }
                    if let Some(k) = &gp.sync_key {
                        if let Some(t) = manager().task_view(k) {
                            let (c, l) = match t.status {
                                TaskStatus::Running => (AMBER, "running"),
                                TaskStatus::Succeeded => (ACCENT, "done"),
                                TaskStatus::Failed => (RED, "failed"),
                            };
                            badge(ui, &format!("{} · {l}", t.label), c);
                        }
                    }
                });
                if let Some(k) = gp.sync_key.clone() {
                    gp.sync_log.sync(Some(&k));
                    ui.add_space(6.0);
                    ui.allocate_ui(egui::vec2(ui.available_width(), 140.0), |ui| gp.sync_log.show(ui, "sync-log"));
                }
            });
            ui.add_space(14.0);

            card(ui, |ui| {
                section_label(ui, "New branch");
                ui.horizontal(|ui| {
                    let r = text_input(ui, &mut gp.new_branch, "feature/my-change", 280.0);
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let name = gp.new_branch.trim().to_string();
                    let valid = git::validate_branch(&name);
                    if (button(ui, "Create & switch", Variant::Primary, valid.is_ok() && !gp.branch_job.running()).clicked() || enter) && valid.is_ok() {
                        let d = dir.clone();
                        let n = name.clone();
                        gp.branch_job.run(move || git::create_branch(Path::new(&d), &n).map(|_| format!("Switched to new branch {n}")));
                        gp.new_branch.clear();
                    }
                    if let (Err(e), false) = (&valid, name.is_empty()) {
                        ui.label(RichText::new(e).size(11.0).color(RED));
                    }
                });
                ui.label(faint("Uncommitted changes come along to the new branch."));
            });
            ui.add_space(14.0);

            card(ui, |ui| {
                ui.horizontal(|ui| {
                    section_label(ui, "Branches");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.checkbox(&mut gp.show_remote, RichText::new("Remote").size(12.0).color(MUTED));
                        ui.add(egui::TextEdit::singleline(&mut gp.branch_filter).hint_text("filter").desired_width(160.0));
                    });
                });
                ui.add_space(6.0);
                if list.is_empty() && st.branches.loading() {
                    spinner_label(ui, "Loading branches…");
                }
                let f = gp.branch_filter.to_lowercase();
                let local_names: Vec<&str> = list.iter().filter(|b| !b.remote).map(|b| b.name.as_str()).collect();
                for b in list.iter().filter(|b| (gp.show_remote || !b.remote) && (f.is_empty() || b.name.to_lowercase().contains(&f))) {
                    ui.horizontal(|ui| {
                        if b.current {
                            dot(ui, ACCENT, false);
                        } else {
                            ui.add_space(12.0);
                        }
                        ui.label(mono(&b.name).color(if b.current { ACCENT } else if b.remote { MUTED } else { FG }));
                        ui.label(mono(&b.sha).size(11.0).color(MUTED_2));
                        if let Some(u) = &b.upstream {
                            ui.label(mono(format!("→ {u}")).size(11.0).color(MUTED_2));
                        }
                        ui.add(egui::Label::new(faint(&b.subject)).truncate());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !b.current {
                                // A remote branch is checked out by its short name; git
                                // creates the tracking branch.
                                let target = if b.remote { b.name.splitn(2, '/').nth(1).unwrap_or(&b.name).to_string() } else { b.name.clone() };
                                let exists_local = b.remote && local_names.contains(&target.as_str());
                                if !exists_local && small_button(ui, if b.remote { "Check out" } else { "Switch" }).clicked() {
                                    let d = dir.clone();
                                    gp.branch_job.run(move || git::switch_branch(Path::new(&d), &target).map(|_| format!("Switched to {target}")));
                                }
                            }
                            if let Some(date) = &b.date {
                                if let Ok(t) = chrono::DateTime::parse_from_str(date, "%Y-%m-%d %H:%M:%S %z") {
                                    ui.label(faint(relative_time(t.timestamp_millis())));
                                }
                            }
                        });
                    });
                }
            });
        });
    });
}

/* ── Pull requests ────────────────────────────────────────────────────── */

fn check_summary(pr: &PullRequest) -> (egui::Color32, String) {
    if pr.checks.is_empty() {
        return (MUTED_2, "no checks".into());
    }
    let fail = pr.checks.iter().filter(|c| c.state == CheckState::Failure).count();
    let pend = pr.checks.iter().filter(|c| c.state == CheckState::Pending).count();
    let ok = pr.checks.iter().filter(|c| c.state == CheckState::Success).count();
    if fail > 0 {
        (RED, format!("{fail} failing"))
    } else if pend > 0 {
        (AMBER, format!("{pend} pending"))
    } else {
        (ACCENT, format!("{ok}/{} passing", pr.checks.len()))
    }
}

pub fn pull_requests(ui: &mut egui::Ui, p: &ProjectInfo, st: &mut ProjectState, sig: &mut Signals) {
    st.ensure_github(p);
    st.ensure_git(p);
    let gh = st.github.get();
    let status = st.git.get().and_then(|g| g.status).unwrap_or_default();
    let gp = &mut st.git_panes;
    let dir = p.path.clone();

    match gp.pr_job.take() {
        Some(crate::bg::Outcome::Ok(url)) => {
            sig.toast(if url.is_empty() { "Pull request opened".to_string() } else { format!("Opened {url}") });
            gp.pr_title.clear();
            gp.pr_body.clear();
            gp.pr_form_open = false;
            st.github.force({
                let d = dir.clone();
                move || github::view(Path::new(&d))
            });
            sig.git_changed = true;
        }
        Some(crate::bg::Outcome::Err(e)) => sig.error(e),
        None => {}
    }
    if sig.outcome(gp.merge_job.take()) {
        let d = dir.clone();
        st.github.force(move || github::view(Path::new(&d)));
        sig.git_changed = true;
    }

    egui::ScrollArea::vertical().id_salt("prs").auto_shrink([false, false]).show(ui, |ui| {
        egui::Frame::new().inner_margin(egui::Margin::same(18)).show(ui, |ui| {
            let Some(gh) = gh else {
                spinner_label(ui, "Asking GitHub…");
                return;
            };
            if !gh.available {
                card(ui, |ui| {
                    ui.label(RichText::new("GitHub isn't available for this project").strong());
                    ui.label(muted(gh.reason.clone().unwrap_or_default()));
                    ui.label(faint("Needs an origin remote on github.com and an authenticated `gh` CLI."));
                });
                return;
            }

            ui.horizontal(|ui| {
                let base = gh.base_repo.clone().unwrap_or_default();
                if ui.link(mono(&base).strong()).clicked() {
                    crate::exec::open_url(&format!("https://github.com/{base}/pulls"));
                }
                if gh.is_fork {
                    badge(ui, &format!("fork · pushes to {}", gh.push_repo.clone().unwrap_or_default()), AMBER);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if button(ui, if gp.pr_form_open { "Cancel" } else { "New pull request" }, if gp.pr_form_open { Variant::Default } else { Variant::Primary }, true).clicked() {
                        gp.pr_form_open = !gp.pr_form_open;
                        if gp.pr_base.is_empty() {
                            gp.pr_base = gh.default_branch.clone().unwrap_or_else(|| "main".into());
                        }
                    }
                    if button(ui, "Refresh", Variant::Ghost, !st.github.loading()).clicked() {
                        let d = dir.clone();
                        st.github.force(move || github::view(Path::new(&d)));
                    }
                    if st.github.loading() {
                        ui.add(egui::Spinner::new().size(12.0));
                    }
                });
            });
            ui.add_space(10.0);

            if gp.pr_form_open {
                card(ui, |ui| {
                    let head = status.branch.clone().unwrap_or_else(|| "(no branch)".into());
                    ui.horizontal(|ui| {
                        section_label(ui, "Open a pull request");
                        ui.label(mono(format!("{head} → ")).color(MUTED));
                        ui.add(egui::TextEdit::singleline(&mut gp.pr_base).desired_width(140.0));
                    });
                    if status.upstream.is_none() && !status.unborn {
                        warn_note(ui, "This branch has no upstream yet — publish it from the History tab first.");
                    }
                    ui.add_space(4.0);
                    text_input(ui, &mut gp.pr_title, "Title", ui.available_width());
                    ui.add(egui::TextEdit::multiline(&mut gp.pr_body).hint_text("Description (markdown)").desired_rows(5).desired_width(f32::INFINITY));
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut gp.pr_draft, RichText::new("Draft").size(12.0).color(MUTED));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let can = !gp.pr_title.trim().is_empty() && !gp.pr_job.running();
                            if button(ui, "Create pull request", Variant::Primary, can).clicked() {
                                let (d, t, b, base, draft) = (dir.clone(), gp.pr_title.clone(), gp.pr_body.clone(), gp.pr_base.clone(), gp.pr_draft);
                                gp.pr_job.run(move || github::create_pr(Path::new(&d), &t, &b, Some(&base), draft).map(|u| u.unwrap_or_default()));
                            }
                            if gp.pr_job.running() {
                                ui.add(egui::Spinner::new().size(12.0));
                            }
                        });
                    });
                });
                ui.add_space(10.0);
            }

            if gh.prs.is_empty() {
                card(ui, |ui| {
                    ui.label(muted("No open pull requests."));
                });
            }
            for pr in &gh.prs {
                card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(mono(format!("#{}", pr.number)).color(MUTED));
                        if ui.link(RichText::new(&pr.title).strong()).clicked() {
                            crate::exec::open_url(&pr.url);
                        }
                        if pr.is_draft {
                            badge(ui, "draft", MUTED);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if button(ui, "Merge…", Variant::Default, !pr.is_draft && !gp.merge_job.running()).clicked() {
                                gp.merge = Some(MergeDialog { number: pr.number, title: pr.title.clone(), method: "squash", delete_branch: true, typed: String::new() });
                            }
                        });
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label(mono(format!("{} → {}", pr.head, pr.base)).size(11.0).color(MUTED_2));
                        ui.label(faint(format!("by {}", pr.author)));
                        if let Ok(t) = chrono::DateTime::parse_from_rfc3339(&pr.updated_at) {
                            ui.label(faint(format!("updated {}", relative_time(t.timestamp_millis()))));
                        }
                        ui.label(RichText::new(format!("+{}", pr.additions)).monospace().size(11.0).color(ACCENT));
                        ui.label(RichText::new(format!("−{}", pr.deletions)).monospace().size(11.0).color(RED));
                        ui.label(faint(format!("{} files", pr.changed_files)));
                        let (c, t) = check_summary(pr);
                        badge(ui, &t, c);
                        if let Some(rd) = &pr.review_decision {
                            let c = match rd.as_str() {
                                "APPROVED" => ACCENT,
                                "CHANGES_REQUESTED" => RED,
                                _ => AMBER,
                            };
                            badge(ui, &rd.to_lowercase().replace('_', " "), c);
                        }
                    });
                    if pr.checks.iter().any(|c| c.state != CheckState::Success) {
                        ui.collapsing(RichText::new("Checks").size(11.5).color(MUTED), |ui| {
                            for c in &pr.checks {
                                ui.horizontal(|ui| {
                                    let col = match c.state {
                                        CheckState::Success => ACCENT,
                                        CheckState::Failure => RED,
                                        CheckState::Pending => AMBER,
                                        CheckState::Neutral => MUTED_2,
                                    };
                                    dot(ui, col, c.state == CheckState::Pending);
                                    match &c.url {
                                        Some(u) => {
                                            if ui.link(RichText::new(&c.name).size(12.0)).clicked() {
                                                crate::exec::open_url(u);
                                            }
                                        }
                                        None => {
                                            ui.label(RichText::new(&c.name).size(12.0));
                                        }
                                    }
                                });
                            }
                        });
                    }
                });
                ui.add_space(8.0);
            }
        });
    });

    // Merge dialog: the most consequential action in the app — it publishes
    // to a shared remote. The PR number must be typed.
    let mut close = false;
    if let Some(m) = &mut gp.merge {
        let base = st.github.with(|g| g.and_then(|g| g.base_repo.clone())).unwrap_or_default();
        let modal = egui::Modal::new(egui::Id::new("merge-dialog")).show(ui.ctx(), |ui| {
            ui.set_width(440.0);
            ui.label(RichText::new(format!("Merge #{} into {base}?", m.number)).size(15.0).strong());
            ui.label(muted(&m.title));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                for method in ["squash", "merge", "rebase"] {
                    if chip(ui, method, m.method == method, ACCENT, true).clicked() {
                        m.method = method;
                    }
                }
            });
            ui.checkbox(&mut m.delete_branch, RichText::new("Delete the branch after merging").size(12.0).color(MUTED));
            ui.add_space(6.0);
            ui.label(faint(format!("Type {} to confirm", m.number)));
            text_input(ui, &mut m.typed, &m.number.to_string(), ui.available_width()).request_focus();
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ok = m.typed.trim() == m.number.to_string();
                    if button(ui, "Merge", Variant::Danger, ok).clicked() {
                        let (d, n, method, del, typed) = (dir.clone(), m.number, m.method, m.delete_branch, m.typed.clone());
                        gp.merge_job.run(move || github::merge_pr(Path::new(&d), n, method, del, &typed).map(|b| format!("Merged #{n} into {b}")));
                        close = true;
                    }
                    if button(ui, "Cancel", Variant::Default, true).clicked() {
                        close = true;
                    }
                });
            });
        });
        if modal.should_close() {
            close = true;
        }
    }
    if close {
        gp.merge = None;
    }
}
