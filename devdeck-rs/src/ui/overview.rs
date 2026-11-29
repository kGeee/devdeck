//! Overview: branch state at a glance, headline counts and recent history.

use eframe::egui::{self, RichText};

use super::theme::*;
use super::widgets::*;
use super::{ProjectState, Signals, Tab};
use crate::scan::ProjectInfo;
use crate::util::relative_time;

pub fn show(ui: &mut egui::Ui, p: &ProjectInfo, st: &mut ProjectState, sig: &mut Signals) {
    st.ensure_git(p);
    st.ensure_github(p);
    let git = st.git.get();
    let gh = st.github.get();

    egui::ScrollArea::vertical().id_salt("overview").auto_shrink([false, false]).show(ui, |ui| {
        egui::Frame::new().inner_margin(egui::Margin::same(18)).show(ui, |ui| {
            let Some(git) = git else {
                spinner_label(ui, "Reading git state…");
                return;
            };

            if !git.is_repo {
                card(ui, |ui| {
                    ui.label(RichText::new("Not a git repository").strong());
                    ui.label(muted("Git panes are unavailable for this project. Run `git init` in the folder to enable them."));
                });
                return;
            }

            needs_attention(ui, &git, sig);
            ui.add_space(14.0);

            card(ui, |ui| {
                section_label(ui, "Repository");
                ui.add_space(6.0);
                egui::Grid::new("repo-grid").num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
                    let s = git.status.clone().unwrap_or_default();
                    field(ui, "Branch", |ui| {
                        let b = if s.detached {
                            format!("detached at {}", s.head.as_deref().map(|h| &h[..h.len().min(8)]).unwrap_or("?"))
                        } else {
                            s.branch.clone().unwrap_or_else(|| "—".into())
                        };
                        ui.horizontal(|ui| {
                            ui.label(mono(b));
                            if s.unborn {
                                badge(ui, "no commits yet", AMBER);
                            }
                        });
                    });
                    field(ui, "Upstream", |ui| {
                        ui.label(mono(s.upstream.clone().unwrap_or_else(|| "none".into())).color(if s.upstream.is_some() { FG } else { MUTED_2 }));
                    });
                    field(ui, "Ahead / behind", |ui| match (s.ahead, s.behind) {
                        (Some(a), Some(b)) => {
                            ui.horizontal(|ui| {
                                ui.label(mono(format!("↑{a}  ↓{b}")).color(if a > 0 || b > 0 { BLUE } else { MUTED }));
                                if git.fetched_at.is_none() {
                                    badge(ui, "never fetched — may be stale", AMBER);
                                }
                            });
                        }
                        _ => {
                            ui.label(faint("no upstream"));
                        }
                    });
                    field(ui, "Last fetch", |ui| {
                        ui.label(match git.fetched_at {
                            Some(t) => muted(relative_time(t)),
                            None => faint("never"),
                        });
                    });
                    if git.is_worktree {
                        field(ui, "Worktree", |ui| {
                            badge(ui, "linked worktree", VIOLET);
                        });
                    }
                    if git.stashes > 0 {
                        field(ui, "Stashes", |ui| {
                            ui.label(mono(git.stashes.to_string()));
                        });
                    }
                    if let Some(g) = gh.as_ref().filter(|g| g.available) {
                        field(ui, "GitHub", |ui| {
                            ui.horizontal(|ui| {
                                let base = g.base_repo.clone().unwrap_or_default();
                                if ui.link(mono(&base)).clicked() {
                                    crate::exec::open_url(&format!("https://github.com/{base}"));
                                }
                                if g.is_private {
                                    badge(ui, "private", MUTED);
                                }
                                if g.is_fork {
                                    badge(ui, &format!("fork of {base}"), AMBER);
                                }
                            });
                        });
                    }
                    let prs = gh.as_ref().map(|g| if g.available { g.prs.len().to_string() } else { "—".into() }).unwrap_or_else(|| "…".into());
                    field(ui, "Open PRs", |ui| {
                        if ui.link(mono(prs)).clicked() {
                            sig.goto_tab = Some(Tab::Prs);
                        }
                    });
                });
            });
            ui.add_space(14.0);

            card(ui, |ui| {
                section_label(ui, "Recent commits");
                ui.add_space(6.0);
                if git.commits.is_empty() {
                    ui.label(faint("No commits yet."));
                }
                let mut day = String::new();
                for c in &git.commits {
                    let d = day_label(&c.date);
                    if d != day {
                        ui.add_space(if day.is_empty() { 0.0 } else { 6.0 });
                        ui.label(RichText::new(&d).size(11.5).strong().color(MUTED));
                        day = d;
                    }
                    ui.horizontal(|ui| {
                        ui.label(mono(&c.short).color(BLUE).size(11.5));
                        ui.add(egui::Label::new(RichText::new(&c.subject)).truncate());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(faint(&c.relative));
                            ui.label(faint(&c.author));
                        });
                    });
                }
            });

            if !p.scripts.is_empty() {
                ui.add_space(14.0);
                card(ui, |ui| {
                    section_label(ui, "package.json scripts");
                    ui.add_space(6.0);
                    for (name, cmd) in &p.scripts {
                        ui.horizontal(|ui| {
                            ui.label(mono(name).color(if Some(name) == p.dev_script.as_ref() { ACCENT } else { FG }));
                            ui.add(egui::Label::new(mono(cmd).color(MUTED_2).size(11.0)).truncate());
                        });
                    }
                });
            }
        });
    });
}

/// What needs doing in this repo, each with the button that does it (or
/// opens the tab that does). Says so plainly when nothing does.
fn needs_attention(ui: &mut egui::Ui, git: &crate::git::GitOverview, sig: &mut Signals) {
    use crate::git::FileState;
    let s = git.status.clone().unwrap_or_default();
    let mut items: Vec<(egui::Color32, String, String, &str, Tab)> = Vec::new();

    if !s.files.is_empty() {
        let new = s.files.iter().filter(|f| f.untracked || f.state == FileState::Added).count();
        let conflicted = s.files.iter().filter(|f| f.state == FileState::Conflicted).count();
        let changed = s.files.len() - new;
        let mut parts = Vec::new();
        if changed > 0 {
            parts.push(format!("{changed} changed"));
        }
        if new > 0 {
            parts.push(format!("{new} new"));
        }
        if conflicted > 0 {
            parts.push(format!("{conflicted} in conflict"));
        }
        let n = s.files.len();
        items.push((
            if conflicted > 0 { RED } else { AMBER },
            format!("{n} uncommitted change{}", if n == 1 { "" } else { "s" }),
            format!("{}.", parts.join(", ")),
            "Review changes",
            Tab::Changes,
        ));
    }
    if !s.detached && !s.unborn && s.upstream.is_none() {
        if let Some(b) = &s.branch {
            items.push((
                AMBER,
                "Branch isn't on a remote".into(),
                format!("{b} has no upstream, so its commits exist only on this machine."),
                "Open History",
                Tab::Branches,
            ));
        }
    }
    if let Some(n) = s.behind.filter(|n| *n > 0) {
        items.push((BLUE, format!("{n} commit{} behind", if n == 1 { "" } else { "s" }), "Pull to catch up with the upstream branch.".into(), "Open History", Tab::Branches));
    }
    let stale = match git.fetched_at {
        Some(t) => crate::util::now_ms() - t > 12 * 3600 * 1000,
        None => s.upstream.is_some(),
    };
    if stale {
        let when = git.fetched_at.map(relative_time).unwrap_or_else(|| "never".into());
        items.push((MUTED, format!("Last fetched {when}"), "Ahead/behind counts may be out of date.".into(), "Open History", Tab::Branches));
    }

    section_label(ui, "Needs attention");
    ui.add_space(4.0);
    if items.is_empty() {
        ok_note(ui, "Nothing needs attention: the working tree is clean and the branch is in sync.");
        return;
    }
    let cols = items.len().min(3);
    for chunk in items.chunks(cols) {
        ui.columns(cols, |c| {
            for (i, (color, title, body, action, tab)) in chunk.iter().enumerate() {
                card(&mut c[i], |ui| {
                    ui.horizontal(|ui| {
                        dot(ui, *color, false);
                        ui.label(RichText::new(title).strong());
                    });
                    ui.add(egui::Label::new(muted(body).size(12.0)).wrap());
                    ui.add_space(2.0);
                    if button(ui, action, Variant::Default, true).clicked() {
                        sig.goto_tab = Some(*tab);
                    }
                });
            }
        });
        ui.add_space(8.0);
    }
}

/// "Today", "Yesterday" or "Aug 23" for an ISO commit date.
fn day_label(iso: &str) -> String {
    let Some(day) = iso.get(..10).and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()) else {
        return String::new();
    };
    let today = chrono::Local::now().date_naive();
    match (today - day).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ if day.format("%Y").to_string() == today.format("%Y").to_string() => day.format("%b %-d").to_string(),
        _ => day.format("%b %-d, %Y").to_string(),
    }
}
