//! The two faces of command access in the app: approval cards for a run
//! that is waiting on you, and the per-project Access panel of rules.

use eframe::egui::{self, RichText};

use super::kit::{self, ph};
use super::theme::*;
use crate::agents::access::{self, Origin};
use crate::agents::approvals::{self, Decision, Pending};

/// A request from a running agent, with Allow once / Always / Deny.
/// `show_project` names the project, for views that span projects.
pub fn approval_card(ui: &mut egui::Ui, p: &Pending, show_project: bool) {
    kit::edge_panel(ui, AMBER, |ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.horizontal(|ui| {
            kit::state_chip(ui, Some(ph::SHIELD_WARNING), "Needs your OK", AMBER);
            let who = if show_project { format!("{} · {}", p.project, ago(p.asked_at)) } else { ago(p.asked_at) };
            ui.label(RichText::new(who).size(12.0).color(MUTED_2));
        });
        let what = match (p.tool.as_str(), &p.command) {
            ("Bash", Some(_)) => "wants to run a command".to_string(),
            (t, _) => format!("wants to use {t}"),
        };
        ui.label(RichText::new(what).size(13.5).color(FG));
        let shown = p.command.clone().or_else(|| p.detail.clone()).unwrap_or_else(|| p.tool.clone());
        egui::Frame::new().fill(BG).stroke(egui::Stroke::new(1.0_f32, BORDER)).corner_radius(egui::CornerRadius::same(8)).inner_margin(egui::Margin::symmetric(10, 7)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(shown).monospace().size(12.0).color(FG)).wrap().selectable(true));
        });
        if p.command.is_some() {
            if let Some(d) = &p.detail {
                ui.label(RichText::new(d).size(12.5).color(MUTED));
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            if kit::action(ui, Some(ph::CHECK), "Allow once", true, true).clicked() {
                approvals::answer(p.id, Decision::Once);
            }
            let always = format!("Always allow {}", rule_words(&p.suggestion));
            if kit::action(ui, None, &always, false, true).on_hover_text(format!("Saves the rule {} for {}", p.suggestion, p.project)).clicked() {
                approvals::answer(p.id, Decision::Always(p.suggestion.clone()));
            }
            if kit::quiet(ui, "Deny").clicked() {
                approvals::answer(p.id, Decision::Deny);
            }
        });
    });
}

/// `Bash(npx vitest:*)` → "npx vitest …"; a bare tool name stays as it is.
pub fn rule_words(rule: &str) -> String {
    match rule.find('(').filter(|_| rule.ends_with(')')) {
        Some(i) => {
            let inner = &rule[i + 1..rule.len() - 1];
            match inner.strip_suffix(":*") {
                Some(prefix) => format!("{prefix} …"),
                None => inner.to_string(),
            }
        }
        None => rule.to_string(),
    }
}

fn ago(at: i64) -> String {
    let s = ((crate::util::now_ms() - at) / 1000).max(0);
    if s < 60 {
        "just now".into()
    } else {
        format!("{}m ago", s / 60)
    }
}

/* ── Access panel ─────────────────────────────────────────────────────── */

#[derive(Default)]
pub struct AccessPanel {
    pub open: bool,
    adding: String,
    error: Option<String>,
}

/// A one-line summary for the composer: how much is allowed, and whether it asks.
pub fn summary(project: &str, path: &str) -> String {
    let a = access::load(project, path);
    let n = a.allow.len();
    let ask = if a.ask_live { "asks you for anything else" } else { "refuses anything else" };
    format!("{n} command rule{} · {ask}", if n == 1 { "" } else { "s" })
}

/// The Access panel as a modal over the app.
pub fn dialog(ctx: &egui::Context, project: &str, path: &str, st: &mut AccessPanel) {
    if !st.open {
        return;
    }
    let rules = access::load(project, path);
    let mut saved = access::saved(project);
    let mut change: Option<Result<(), String>> = None;
    let modal = egui::Modal::new(egui::Id::new(("access", project))).show(ctx, |ui| {
        ui.set_width(620.0);
        ui.spacing_mut().item_spacing.y = 10.0;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new(format!("What agents may run in {project}")).size(17.0).strong().color(FG));
                ui.label(RichText::new("Applies to “Make changes” runs. “Just look” runs only get the read-only commands.").size(12.5).color(MUTED));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if kit::action(ui, None, "Done", true, true).clicked() {
                    st.open = false;
                }
            });
        });

        let mut ask = rules.ask_live;
        if ui.checkbox(&mut ask, RichText::new("Ask me in DevDeck for anything not on this list").size(13.5).color(FG)).changed() {
            saved.ask_live = ask;
            change = Some(access::save(project, &saved));
        }
        ui.label(RichText::new(if ask {
            "A run pauses and a card appears on Home, in Runs and in the run itself. You also get a notification."
        } else {
            "Anything not on the list is refused, as before."
        }).size(12.0).color(MUTED_2));

        ui.add_space(2.0);
        ui.label(RichText::new("ALLOWED WITHOUT ASKING").size(11.0).color(MUTED_2));
        egui::ScrollArea::vertical().max_height(ctx.screen_rect().height() * 0.45).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for r in &rules.allow {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(rule_words(&r.pattern)).monospace().size(12.0).color(FG)).on_hover_text(&r.pattern);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(kit::icon(ph::X, 13.0, MUTED)).frame(false)).on_hover_text("Stop allowing this").clicked() {
                            change = Some(access::remove(project, &r.pattern, r.origin == Origin::Default));
                        }
                        let (label, c) = match r.origin {
                            Origin::Default => ("from the project", MUTED_2),
                            Origin::You => ("added by you", PRIMARY),
                        };
                        ui.label(RichText::new(label).size(11.5).color(c));
                    });
                });
            }
        });
        if !rules.deny.is_empty() {
            ui.label(RichText::new("ALWAYS REFUSED").size(11.0).color(MUTED_2));
            for d in &rules.deny {
                ui.label(RichText::new(rule_words(d)).monospace().size(12.0).color(RED));
            }
        }
        ui.horizontal(|ui| {
            let w = ui.available_width() - 90.0;
            let r = super::widgets::text_input(ui, &mut st.adding, "Add a command, e.g. docker compose", w);
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (kit::action(ui, Some(ph::PLUS), "Allow", false, !st.adding.trim().is_empty()).clicked() || enter) && !st.adding.trim().is_empty() {
                let t = st.adding.trim();
                let rule = if t.contains('(') { t.to_string() } else { format!("Bash({t}:*)") };
                change = Some(access::allow_always(project, &rule));
                st.adding.clear();
            }
        });
        if let Some(e) = &st.error {
            ui.label(RichText::new(e).size(12.0).color(RED));
        }
    });
    if let Some(r) = change {
        st.error = r.err();
    }
    if modal.should_close() {
        st.open = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_read_as_commands() {
        assert_eq!(rule_words("Bash(npx vitest:*)"), "npx vitest …");
        assert_eq!(rule_words("Bash(npm test)"), "npm test");
        assert_eq!(rule_words("WebFetch"), "WebFetch");
    }

    #[test]
    fn the_access_panel_lists_the_project_defaults() {
        let dir = std::env::temp_dir().join(format!("devdeck-access-ui-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("Cargo.toml"), "[package]").unwrap();
        let ctx = egui::Context::default();
        let mut st = AccessPanel { open: true, ..Default::default() };
        let mut text = String::new();
        for _ in 0..2 {
            let out = ctx.run(Default::default(), |ctx| dialog(ctx, "access-ui-test-project", dir.to_str().unwrap(), &mut st));
            text.clear();
            fn walk(shape: &egui::Shape, t: &mut String) {
                match shape {
                    egui::Shape::Text(x) => {
                        t.push_str(x.galley.text());
                        t.push('\n');
                    }
                    egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, t)),
                    _ => {}
                }
            }
            out.shapes.iter().for_each(|c| walk(&c.shape, &mut text));
        }
        for want in ["What agents may run in access-ui-test-project", "cargo test …", "from the project", "Ask me in DevDeck"] {
            assert!(text.contains(want), "missing {want:?}:\n{text}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
