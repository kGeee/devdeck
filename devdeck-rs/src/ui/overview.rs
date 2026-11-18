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

            // Headline stats.
            ui.columns(3, |cols| {
                let dirty = git.status.as_ref().map(|s| s.files.len()).unwrap_or(0);
                stat(&mut cols[0], "Changes", &dirty.to_string(), if dirty > 0 { AMBER } else { MUTED }, sig, Tab::Changes);
                let prs = gh.as_ref().map(|g| if g.available { g.prs.len().to_string() } else { "—".into() }).unwrap_or_else(|| "…".into());
                stat(&mut cols[1], "Open PRs", &prs, BLUE, sig, Tab::Prs);
                stat(&mut cols[2], "Scripts", &p.scripts.len().to_string(), VIOLET, sig, Tab::Scripts);
            });
            ui.add_space(14.0);

            if !git.is_repo {
                card(ui, |ui| {
                    ui.label(RichText::new("Not a git repository").strong());
                    ui.label(muted("Git panes are unavailable for this project. Run `git init` in the folder to enable them."));
                });
                return;
            }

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
                });
            });
            ui.add_space(14.0);

            card(ui, |ui| {
                section_label(ui, "Recent commits");
                ui.add_space(6.0);
                if git.commits.is_empty() {
                    ui.label(faint("No commits yet."));
                }
                for c in &git.commits {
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

fn stat(ui: &mut egui::Ui, label: &str, value: &str, color: egui::Color32, sig: &mut Signals, tab: Tab) {
    let resp = card(ui, |ui| {
        ui.label(faint(label));
        ui.label(RichText::new(value).size(24.0).strong().color(color));
    });
    let _ = resp;
    let r = ui.min_rect();
    if ui.interact(r, ui.id().with(label), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        sig.goto_tab = Some(tab);
    }
}
