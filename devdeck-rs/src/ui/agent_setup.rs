//! Agent setup in the composer: a compact summary of the main model, advisor
//! and subagents, and the dialog that edits them.

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke};

use super::theme::*;
use super::widgets::*;
use crate::agents::providers;
use crate::agents::setup::{self, Advisor, AgentSetup, GeminiWorkers, Preset, Source, Trigger, ADVISOR_NAME, CLAUDE_MODELS};
use crate::agents::types::{AgentSession, ModelUsage, Provider};

/// Short family name for a model id ("claude-sonnet-4-…" → "sonnet").
pub fn short_model(m: &str) -> String {
    let l = m.to_lowercase();
    for (alias, _) in CLAUDE_MODELS {
        if l.contains(alias) {
            return alias.to_string();
        }
    }
    crate::util::truncate(m, 22)
}

/// Colour per model family, shared by chips and the spend bar.
pub fn model_color(m: &str) -> Color32 {
    match short_model(m).as_str() {
        "haiku" => BLUE,
        "sonnet" => ACCENT,
        "opus" => VIOLET,
        "fable" => AMBER,
        _ => MUTED,
    }
}

fn model_chip(ui: &mut egui::Ui, m: &str) {
    let c = model_color(m);
    egui::Frame::new().fill(tint(c, 0.12)).corner_radius(CornerRadius::same(9)).inner_margin(egui::Margin::symmetric(6, 1)).show(ui, |ui| {
        ui.add(egui::Label::new(RichText::new(short_model(m)).monospace().size(10.5).color(c)).extend());
    });
}

fn caption(ui: &mut egui::Ui, text: &str) {
    ui.add_sized([70.0, 18.0], egui::Label::new(RichText::new(text).size(12.0).color(MUTED)));
}

const SIGN_IN_MSG: &str = "gemini-sign-in-msg";

/// Gemini's Google sign-in state, with a button to sign in when it is not.
/// Reads two small files, no process, so it is cheap enough per frame.
pub fn gemini_sign_in(ui: &mut egui::Ui) {
    let (ready, reason) = providers::gemini_readiness();
    ui.horizontal_wrapped(|ui| {
        match (ready, providers::gemini_account()) {
            (true, Some(acct)) => {
                badge(ui, "signed in", ACCENT);
                ui.label(faint(format!("Google account {acct} · uses your Google AI plan")));
            }
            (true, None) => {
                badge(ui, "agy ready", ACCENT);
                ui.label(faint("Runs through the Antigravity CLI on your Google sign-in."));
            }
            (false, _) => {
                badge(ui, "not signed in", AMBER);
                ui.label(faint(reason.unwrap_or_default()));
            }
        }
        if !ready {
            if button(ui, "Sign in with Google", Variant::Default, true)
                .on_hover_text("Opens the Antigravity CLI (agy) in Terminal, where the Google browser sign-in runs.")
                .clicked()
            {
                let msg = match providers::gemini_sign_in() {
                    Ok(()) => "Finish the Google sign-in from the Terminal window, then quit agy there.".to_string(),
                    Err(e) => e,
                };
                ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new(SIGN_IN_MSG), msg));
            }
        }
    });
    if let Some(msg) = ui.ctx().data(|d| d.get_temp::<String>(egui::Id::new(SIGN_IN_MSG))) {
        if !ready {
            ui.label(faint(msg));
        }
    }
}

/// What the composer edits. Returns true when "Configure…" was clicked.
pub fn composer_block(ui: &mut egui::Ui, provider: Provider, s: &mut AgentSetup, model_text: &mut String, budget: &mut String) -> bool {
    let mut open = false;
    egui::Frame::new().fill(BG).stroke(Stroke::new(1.0_f32, BORDER_STRONG)).corner_radius(8).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if !setup::supports_agents(provider) {
            ui.horizontal(|ui| {
                caption(ui, "Model");
                text_input(ui, model_text, "CLI default", 140.0).on_hover_text("Passed to the CLI as its model flag.");
                caption(ui, "Budget $");
                text_input(ui, budget, "none", 56.0).on_hover_text("Only Claude Code enforces a budget.");
            });
            ui.label(faint(format!("{} has no subagents or advisor; only the model applies.", provider.short())));
            if provider == Provider::Gemini {
                gemini_sign_in(ui);
            }
            return;
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("AGENT SETUP").size(10.5).color(MUTED_2).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                egui::ComboBox::from_id_salt("preset")
                    .selected_text(s.preset.label())
                    .width(120.0)
                    .show_ui(ui, |ui| {
                        for p in Preset::ALL {
                            if ui.selectable_label(s.preset == p, p.label()).clicked() && p != Preset::Custom {
                                let declared: Vec<_> = s.subagents.iter().filter(|a| a.source == Source::Project).map(|a| (a.name.clone(), a.description.clone(), a.model.clone())).collect();
                                *s = AgentSetup::preset(p, &declared);
                            }
                        }
                    });
            });
        });
        ui.horizontal(|ui| {
            caption(ui, "Main");
            for (alias, hint) in CLAUDE_MODELS {
                if chip(ui, alias, s.model.as_deref() == Some(alias), model_color(alias), true).on_hover_text(hint).clicked() {
                    s.model = Some(alias.to_string());
                    s.preset = Preset::Custom;
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            caption(ui, "Advisor");
            match &s.advisor {
                Some(a) => {
                    model_chip(ui, &a.model);
                    ui.label(faint(format!("{} · up to {} consults", trigger_summary(a), a.max_consults)));
                }
                None => {
                    ui.label(faint("off"));
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            caption(ui, "Subagents");
            let on: Vec<_> = s.enabled().collect();
            if on.is_empty() {
                ui.label(faint("none"));
            }
            for a in on.iter().take(5) {
                let text = match &a.model {
                    Some(m) => format!("{} · {}", a.name, short_model(m)),
                    None => a.name.clone(),
                };
                egui::Frame::new().fill(SURFACE_3).corner_radius(CornerRadius::same(9)).inner_margin(egui::Margin::symmetric(6, 1)).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(text).monospace().size(10.5).color(FG)).extend());
                });
            }
            if on.len() > 5 {
                ui.label(faint(format!("+{}", on.len() - 5)));
            }
        });
        if let Some(g) = &s.gemini {
            ui.horizontal_wrapped(|ui| {
                caption(ui, "Workers");
                egui::Frame::new().fill(tint(BLUE, 0.12)).corner_radius(CornerRadius::same(9)).inner_margin(egui::Margin::symmetric(6, 1)).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(format!("gemini · {}", g.model.as_deref().unwrap_or("default"))).monospace().size(10.5).color(BLUE)).extend());
                });
                if !providers::gemini_readiness().0 {
                    ui.label(RichText::new("Gemini is not signed in").size(11.5).color(AMBER));
                }
            });
        }
        ui.horizontal(|ui| {
            caption(ui, "Budget $");
            text_input(ui, budget, "none", 64.0).on_hover_text("Stops the run at this spend. Shared by the main model, the advisor and every subagent.");
            ui.label(faint("shared by every model in the run"));
        });
        if ui.link(RichText::new("Configure models and subagents…").size(12.0)).clicked() {
            open = true;
        }
    });
    open
}

fn trigger_summary(a: &Advisor) -> String {
    match a.triggers.len() {
        0 => "only when stuck".into(),
        n if n == Trigger::ALL.len() => "at every checkpoint".into(),
        n => format!("{n} checkpoint{}", if n == 1 { "" } else { "s" }),
    }
}

fn meter(ui: &mut egui::Ui, filled: u8) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(4.0 * 15.0, 5.0), egui::Sense::hover());
    for i in 0..4u8 {
        let r = egui::Rect::from_min_size(rect.min + egui::vec2(i as f32 * 15.0, 0.0), egui::vec2(12.0, 4.0));
        ui.painter().rect_filled(r, CornerRadius::same(2), if i < filled { MUTED } else { BORDER_STRONG });
    }
}

/// A clickable card. Returns the click response.
fn card(ui: &mut egui::Ui, selected: bool, color: Color32, width: f32, add: impl FnOnce(&mut egui::Ui)) -> egui::Response {
    let inner = egui::Frame::new()
        .fill(if selected { tint(color, 0.08) } else { BG })
        .stroke(Stroke::new(1.0_f32, if selected { color } else { BORDER_STRONG }))
        .corner_radius(9)
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(width);
            ui.vertical(|ui| add(ui));
        });
    ui.interact(inner.response.rect, inner.response.id.with("card"), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub enum DialogResult {
    None,
    /// Use the draft for the next run.
    Apply,
    /// Use it and save it as the project's default.
    Save,
    Cancel,
}

/// The full editor, as a modal over the app.
pub fn dialog(ctx: &egui::Context, project: &str, draft: &mut AgentSetup) -> DialogResult {
    let mut result = DialogResult::None;
    let modal = egui::Modal::new(egui::Id::new("agent-setup")).show(ctx, |ui| {
        ui.set_width(860.0);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new("Agent setup").size(17.0).strong());
                ui.label(faint("Which models run the task, who they can ask for advice, and which helpers they can hand work to."));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                badge(ui, &format!("{project} · Claude Code"), MUTED);
            });
        });
        ui.add_space(8.0);
        ui.spacing_mut().scroll.dormant_handle_opacity = 0.3;
        egui::ScrollArea::vertical()
            .max_height(ctx.screen_rect().height() * 0.78)
            // The app hides idle scroll bars; here the subagents table sits
            // below the fold, so keep the bar visible as the cue to scroll.
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
            .show(ui, |ui| {
            // Presets
            ui.label(faint("PRESET"));
            ui.horizontal(|ui| {
                let declared: Vec<_> = draft.subagents.iter().filter(|a| a.source == Source::Project).map(|a| (a.name.clone(), a.description.clone(), a.model.clone())).collect();
                for p in Preset::ALL {
                    let sample = if p == Preset::Custom { draft.clone() } else { AgentSetup::preset(p, &declared) };
                    let r = card(ui, draft.preset == p, ACCENT, 146.0, |ui| {
                        ui.label(RichText::new(p.label()).strong().size(13.0));
                        ui.label(RichText::new(sample.summary()).monospace().size(10.5).color(MUTED));
                    });
                    if r.clicked() && p != Preset::Custom {
                        *draft = sample;
                    }
                }
            });
            ui.add_space(14.0);

            // Main model
            ui.horizontal(|ui| {
                ui.label(faint("MAIN MODEL"));
                ui.label(faint("· does the work and decides when to delegate"));
            });
            ui.horizontal(|ui| {
                for (alias, hint) in CLAUDE_MODELS {
                    let on = draft.model.as_deref() == Some(alias);
                    let (cost, depth) = setup::model_scale(alias);
                    let r = card(ui, on, VIOLET, 188.0, |ui| {
                        ui.label(RichText::new(alias).strong().size(14.0));
                        ui.add(egui::Label::new(RichText::new(hint).size(11.5).color(MUTED)).wrap());
                        ui.horizontal(|ui| {
                            ui.label(faint("cost "));
                            meter(ui, cost);
                        });
                        ui.horizontal(|ui| {
                            ui.label(faint("depth"));
                            meter(ui, depth);
                        });
                    });
                    if r.clicked() {
                        draft.model = Some(alias.to_string());
                        draft.preset = Preset::Custom;
                    }
                }
            });
            ui.label(faint("Cost and depth are relative, not prices. Each alias resolves to the current model of that family."));
            ui.add_space(14.0);

            // Advisor
            egui::Frame::new().fill(tint(AMBER, 0.05)).stroke(Stroke::new(1.0_f32, tint(AMBER, 0.4))).corner_radius(10).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let mut on = draft.advisor.is_some();
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut on, RichText::new("Advisor model").strong().size(14.0)).changed() {
                        draft.advisor = on.then(|| Advisor { model: "opus".into(), triggers: vec![Trigger::BeforeFirstEdit, Trigger::AfterTwoFailures], max_consults: 4 });
                        draft.preset = Preset::Custom;
                    }
                    if let Some(a) = draft.advisor.as_mut() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            for alias in ["fable", "opus", "sonnet"] {
                                if chip(ui, alias, a.model == alias, model_color(alias), true).clicked() {
                                    a.model = alias.into();
                                }
                            }
                            ui.label(faint("model"));
                        });
                    }
                });
                ui.label(muted("A stronger model the main one asks for a second opinion. It reads files and answers; it cannot edit or run commands.").size(12.0));
                if let Some(a) = draft.advisor.as_mut() {
                    ui.add_space(4.0);
                    egui::Grid::new("triggers").num_columns(2).spacing([24.0, 4.0]).show(ui, |ui| {
                        for (i, t) in Trigger::ALL.iter().enumerate() {
                            let mut has = a.triggers.contains(t);
                            if ui.checkbox(&mut has, RichText::new(t.label()).size(12.5)).changed() {
                                if has {
                                    a.triggers.push(*t);
                                } else {
                                    a.triggers.retain(|x| x != t);
                                }
                            }
                            if i % 2 == 1 {
                                ui.end_row();
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("At most").size(12.5));
                        ui.add(egui::DragValue::new(&mut a.max_consults).range(1..=20));
                        ui.label(RichText::new("consults per run").size(12.5));
                        ui.label(faint("· asked of the main model, not enforced. Each consult shows in the feed."));
                    });
                }
            });
            ui.add_space(14.0);

            // Gemini workers
            egui::Frame::new().fill(tint(BLUE, 0.05)).stroke(Stroke::new(1.0_f32, tint(BLUE, 0.4))).corner_radius(10).inner_margin(egui::Margin::same(12)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let mut on = draft.gemini.is_some();
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut on, RichText::new("Gemini workers").strong().size(14.0)).changed() {
                        draft.gemini = on.then(GeminiWorkers::default);
                        draft.preset = Preset::Custom;
                    }
                    if let Some(g) = draft.gemini.as_mut() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let mut m = g.model.clone().unwrap_or_default();
                            if text_input(ui, &mut m, "e.g. gemini-4-neon-high", 200.0).on_hover_text("Any model id `agy models` lists.").changed() {
                                g.model = Some(m.trim().to_string()).filter(|m| !m.is_empty());
                            }
                            ui.label(faint("model"));
                        });
                    }
                });
                ui.label(muted("The main model plans and checks; it hands tasks to Gemini agents (Antigravity CLI) with a delegate_gemini tool. Each worker shows as its own run under this one, never gets more access than this run, and stops when it stops.").size(12.0));
                if draft.gemini.is_some() {
                    ui.add_space(4.0);
                    gemini_sign_in(ui);
                }
            });
            ui.add_space(14.0);

            // Subagents
            ui.horizontal(|ui| {
                ui.label(faint("SUBAGENTS"));
                ui.label(faint("· helpers the main model can hand a self-contained piece of work to"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let current = draft.subagent_model.clone().unwrap_or_else(|| "same as main".into());
                    egui::ComboBox::from_id_salt("subagent-default").selected_text(current).width(110.0).show_ui(ui, |ui| {
                        if ui.selectable_label(draft.subagent_model.is_none(), "same as main").clicked() {
                            draft.subagent_model = None;
                        }
                        for (alias, _) in CLAUDE_MODELS {
                            if ui.selectable_label(draft.subagent_model.as_deref() == Some(alias), alias).clicked() {
                                draft.subagent_model = Some(alias.into());
                            }
                        }
                    });
                    ui.label(faint("default model"));
                });
            });
            egui::Frame::new().fill(BG).stroke(Stroke::new(1.0_f32, BORDER_STRONG)).corner_radius(10).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::Grid::new("subagents").num_columns(5).spacing([16.0, 8.0]).striped(false).show(ui, |ui| {
                    for h in ["ON", "SUBAGENT", "FROM", "MODEL", "CAN"] {
                        ui.label(faint(h));
                    }
                    ui.end_row();
                    let mut changed = false;
                    for (i, a) in draft.subagents.iter_mut().enumerate() {
                        changed |= ui.checkbox(&mut a.enabled, "").changed();
                        ui.vertical(|ui| {
                            // A fixed column: without it the grid gives the
                            // description a sliver and it wraps a word a line.
                            ui.set_width(360.0);
                            ui.label(RichText::new(&a.name).strong().color(if a.enabled { FG } else { MUTED }));
                            if !a.description.is_empty() {
                                ui.add(egui::Label::new(faint(&a.description)).truncate()).on_hover_text(&a.description);
                            }
                        });
                        let src_color = match a.source {
                            Source::Builtin => MUTED,
                            Source::Project => BLUE,
                            Source::DevDeck => ACCENT,
                        };
                        badge(ui, a.source.label(), src_color);
                        match a.source {
                            Source::DevDeck => {
                                let cur = a.model.clone().unwrap_or_else(|| "default".into());
                                egui::ComboBox::from_id_salt(("sub-model", i)).selected_text(cur).width(90.0).show_ui(ui, |ui| {
                                    if ui.selectable_label(a.model.is_none(), "default").clicked() {
                                        a.model = None;
                                        changed = true;
                                    }
                                    for (alias, _) in CLAUDE_MODELS {
                                        if ui.selectable_label(a.model.as_deref() == Some(alias), alias).clicked() {
                                            a.model = Some(alias.into());
                                            changed = true;
                                        }
                                    }
                                });
                            }
                            _ => {
                                let m = a.model.clone().unwrap_or_else(|| "own setting".into());
                                ui.label(RichText::new(m).monospace().size(11.5).color(MUTED)).on_hover_text("Set in the subagent's own definition. DevDeck can turn it on or off but not change its model.");
                            }
                        }
                        ui.label(RichText::new(if a.can.is_empty() { "as defined" } else { a.can.as_str() }).monospace().size(11.5).color(MUTED));
                        ui.end_row();
                    }
                    if changed {
                        draft.preset = Preset::Custom;
                    }
                });
            });
            ui.label(faint(format!(
                "Project subagents are read from .claude/agents. The {ADVISOR_NAME} and DevDeck's subagents are passed to Claude Code with --agents; turning a built-in off denies it with --disallowedTools."
            )));
        });
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(faint("The main model, the advisor and every subagent draw on the run's budget."));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if button(ui, "Use for this run", Variant::Primary, true).clicked() {
                    result = DialogResult::Apply;
                }
                if button(ui, &format!("Save as {project} default"), Variant::Default, true).clicked() {
                    result = DialogResult::Save;
                }
                if button(ui, "Cancel", Variant::Ghost, true).clicked() {
                    result = DialogResult::Cancel;
                }
            });
        });
    });
    if modal.should_close() && matches!(result, DialogResult::None) {
        result = DialogResult::Cancel;
    }
    result
}

/// Spend split by model, for the session's side panel.
pub fn spend_by_model(ui: &mut egui::Ui, s: &AgentSession) {
    let rows: &Vec<ModelUsage> = &s.usage.by_model;
    if rows.len() < 2 && s.ext.agent_setup.is_none() {
        return;
    }
    if rows.is_empty() {
        return;
    }
    ui.add_space(10.0);
    let costed = rows.iter().all(|r| r.cost_usd.is_some());
    section_label(ui, if costed { "Spend by model" } else { "Tokens by model" });
    let weight = |r: &ModelUsage| if costed { r.cost_usd.unwrap_or(0.0) } else { (r.input_tokens + r.output_tokens + r.cache_read_tokens / 10) as f64 };
    let total: f64 = rows.iter().map(weight).sum::<f64>().max(1e-9);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 6.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(3), BORDER_STRONG);
    let mut x = rect.left();
    for r in rows {
        let w = (weight(r) / total) as f32 * rect.width();
        if w > 0.5 {
            ui.painter().rect_filled(egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(w, rect.height())), CornerRadius::ZERO, model_color(&r.model));
        }
        x += w;
    }
    for r in rows {
        ui.horizontal(|ui| {
            let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
            ui.painter().rect_filled(dot, CornerRadius::same(2), model_color(&r.model));
            ui.label(RichText::new(short_model(&r.model)).monospace().size(11.0).color(FG)).on_hover_text(&r.model);
            let detail = match r.cost_usd {
                Some(c) => format!("${c:.2}"),
                None => format!("{} tokens", crate::util::fmt_count(r.input_tokens + r.output_tokens)),
            };
            ui.label(faint(detail));
        });
    }
}

/// The node's model as a chip, when known.
pub fn node_model(ui: &mut egui::Ui, m: Option<&String>) {
    if let Some(m) = m {
        model_chip(ui, m);
    }
}

pub fn is_advisor(name: &str) -> bool {
    name == ADVISOR_NAME
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn run(f: impl FnMut(&egui::Context)) -> String {
        let ctx = egui::Context::default();
        let mut f = f;
        let input = || egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 2400.0))), ..Default::default() };
        let mut out = String::new();
        // The modal's scroll area grows into place over a few frames.
        for _ in 0..60 {
            out = painted(&ctx.run(input(), &mut f));
        }
        out
    }

    #[test]
    fn dialog_and_composer_render() {
        let mut draft = AgentSetup::preset(Preset::Balanced, &[("sql-writer".into(), "Writes SQL".into(), Some("sonnet".into()))]);
        let t = run(|ctx| {
            dialog(ctx, "budgetr", &mut draft);
        });
        for want in ["Agent setup", "Balanced", "Fable + Gemini", "Advisor model", "Gemini workers", "reviewer", "sql-writer", ".claude/agents", "Use for this run"] {
            assert!(t.contains(want), "dialog is missing {want:?}:\n{t}");
        }
        let mut s = AgentSetup::default();
        let (mut model, mut budget) = (String::new(), String::new());
        let t = run(|ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                composer_block(ui, Provider::Claude, &mut s, &mut model, &mut budget);
            });
        });
        assert!(t.contains("AGENT SETUP") && t.contains("Advisor") && t.contains("Configure models and subagents"), "{t}");
        let t = run(|ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                composer_block(ui, Provider::Codex, &mut s, &mut model, &mut budget);
            });
        });
        assert!(t.contains("no subagents or advisor") && !t.contains("Configure"), "{t}");
    }

    #[test]
    fn short_models() {
        assert_eq!(short_model("claude-sonnet-4-5-20250929"), "sonnet");
        assert_eq!(short_model("gpt-5-codex"), "gpt-5-codex");
    }
}
