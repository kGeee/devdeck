//! Savings UI: token-cache breakdown, model routing, shared-memory impact,
//! wasted steps and cost per landed change, rendered both on Home (full-width
//! 7-day view) and in the narrow run side panel.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;

use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke};

use super::agent_setup::short_model;
use super::kit;
use super::theme::*;
use crate::agents::savings::{Savings, Tokens};
use crate::bg::Loader;
use crate::util::fmt_count;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Bad,
    Quiet,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub title: &'static str,
    pub value: String,
    pub detail: String,
    pub tone: Tone,
}

fn tone_color(t: Tone) -> Color32 {
    match t {
        Tone::Good => ACCENT,
        Tone::Bad => RED,
        Tone::Quiet => FG_2,
    }
}

fn fmt_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Format a dollar amount for compact display: "$0", "<$0.01", two decimals
/// below $100, whole dollars with thousands separators from $100 up, and a
/// leading "-" for negatives.
pub fn usd(v: f64) -> String {
    if !v.is_finite() || v == 0.0 {
        return "$0".into();
    }
    let sign = if v < 0.0 { "-" } else { "" };
    let a = v.abs();
    if a < 0.005 {
        format!("{sign}<$0.01")
    } else if a < 99.995 {
        format!("{sign}${a:.2}")
    } else {
        format!("{sign}${}", fmt_thousands(a.round() as u64))
    }
}

/// Format a fraction as a whole percentage. Values strictly below 1.0 cap at
/// "99%" so near-complete rates are not overstated as "100%".
pub fn pct(frac: f64) -> String {
    if !frac.is_finite() || frac <= 0.0 {
        return "0%".into();
    }
    if frac >= 1.0 {
        return "100%".into();
    }
    let p = (frac * 100.0).round() as u32;
    format!("{}%", p.min(99))
}

/// Five plain-language summary rows covering cache, routing, memory, waste and
/// cost per landed change.
pub fn lines(s: &Savings) -> Vec<Line> {
    // 1. Cache
    let cache = if s.tokens.cache_read == 0 {
        Line {
            title: "Cache",
            value: "Nothing cached".into(),
            detail: "No input was read from cache.".into(),
            tone: Tone::Quiet,
        }
    } else if !s.models.iter().any(|m| m.cost.is_some() && m.tokens.cache_read > 0) {
        let rate = pct(s.tokens.hit_rate());
        Line {
            title: "Cache",
            value: format!("{rate} cached"),
            detail: format!(
                "{rate} of input was read from cache. This model has no per-token price, so there is no dollar figure."
            ),
            tone: Tone::Quiet,
        }
    } else {
        let mut detail = format!(
            "{} of input was read from cache, which costs a fraction of fresh input.",
            pct(s.tokens.hit_rate())
        );
        let parts: Vec<String> = s
            .models
            .iter()
            .filter(|m| m.cost.is_some() && m.tokens.cache_read > 0)
            .take(3)
            .map(|m| format!("{} {}", short_model(&m.model), usd(m.cache_saved)))
            .collect();
        if !parts.is_empty() {
            detail.push(' ');
            detail.push_str(&parts.join(" · "));
        }
        Line {
            title: "Cache",
            value: format!("{} saved", usd(s.cache_saved)),
            detail,
            tone: if s.cache_saved < 0.0 { Tone::Bad } else { Tone::Good },
        }
    };

    // 2. Routing
    let routing = if s.routing.tokens == 0 {
        Line {
            title: "Routing",
            value: "None yet".into(),
            detail: "No work was handed to a cheaper model.".into(),
            tone: Tone::Quiet,
        }
    } else {
        let mut names: Vec<String> = Vec::new();
        for m in &s.routing.models {
            let short = short_model(m);
            if !names.contains(&short) {
                names.push(short);
                if names.len() == 3 {
                    break;
                }
            }
        }
        let models_str = match names.as_slice() {
            [] => "a cheaper model".to_string(),
            [a] => a.clone(),
            [a, b] => format!("{a} and {b}"),
            many => many.join(", "),
        };
        let mut detail = format!(
            "{} tokens ran on {models_str} instead of the main model: {} against {}.",
            fmt_count(s.routing.tokens),
            usd(s.routing.actual),
            usd(s.routing.on_main)
        );
        if s.routing.unpriced {
            detail.push_str(" Gemini workers use your Google sign-in and count as $0.");
        }
        Line {
            title: "Routing",
            value: format!("{} saved", usd(s.routing.saved)),
            detail,
            tone: Tone::Good,
        }
    };

    // 3. Memory
    let memory = if let Some(n) = s.memory.saved_per_run().filter(|_| s.memory.comparable()) {
        let (value, tone) = if n > 0 {
            (format!("{} fewer tokens per run", fmt_count(n)), Tone::Good)
        } else {
            ("No saving yet".into(), Tone::Quiet)
        };
        let with = s.memory.with_explore.unwrap_or(0);
        let without = s.memory.without_explore.unwrap_or(0);
        let detail = format!(
            "Runs that started with recalled context spent about {} tokens exploring before their first edit; runs without it, {}. {} runs against {}.",
            fmt_count(with),
            fmt_count(without),
            s.memory.with_runs,
            s.memory.without_runs
        );
        Line { title: "Memory", value, detail, tone }
    } else {
        Line {
            title: "Memory",
            value: "Not enough runs yet".into(),
            detail: format!(
                "{} started with recalled context and {} without. It takes 3 of each to compare.",
                plural(s.memory.with_runs, "run", "runs"),
                s.memory.without_runs
            ),
            tone: Tone::Quiet,
        }
    };

    // 4. Waste
    let waste = if s.waste.refused + s.waste.failed == 0 {
        Line {
            title: "Waste",
            value: "None".into(),
            detail: "No refused commands or failed steps.".into(),
            tone: Tone::Good,
        }
    } else {
        let mut parts: Vec<String> = Vec::new();
        if s.waste.refused > 0 {
            parts.push(format!(
                "{} in {} cost about {} ({} tokens).",
                plural(s.waste.refused, "refused command", "refused commands"),
                plural(s.waste.runs_refused, "run", "runs"),
                usd(s.waste.refused_cost),
                fmt_count(s.waste.refused_tokens),
            ));
        }
        if s.waste.failed > 0 {
            let label = if s.waste.refused > 0 {
                plural(s.waste.failed, "other failed step", "other failed steps")
            } else {
                plural(s.waste.failed, "failed step", "failed steps")
            };
            parts.push(format!("{label} cost about {}.", usd(s.waste.failed_cost)));
        }
        parts.push("Estimated from each run's average cost per step.".into());
        Line {
            title: "Waste",
            value: format!("{} wasted", usd(s.waste.refused_cost + s.waste.failed_cost)),
            detail: parts.join(" "),
            tone: Tone::Bad,
        }
    };

    // 5. Cost per change
    let changes = if let Some(c) = s.changes.per_change() {
        Line {
            title: "Cost per change",
            value: format!("{} per change", usd(c)),
            detail: format!(
                "{} of {} ended in a commit or a merged worktree.",
                s.changes.landed,
                plural(s.runs, "run", "runs")
            ),
            tone: Tone::Quiet,
        }
    } else {
        Line {
            title: "Cost per change",
            value: "No changes landed".into(),
            detail: "No run ended in a commit or a merged worktree.".into(),
            tone: Tone::Quiet,
        }
    };

    vec![cache, routing, memory, waste, changes]
}

/// Cached merged worktree ids, refreshed in the background every 30s so the
/// run side panel never touches disk on the UI thread.
pub fn merged() -> HashSet<String> {
    static MERGED: OnceLock<Loader<HashSet<String>>> = OnceLock::new();
    let loader = MERGED.get_or_init(Loader::new);
    loader.ensure(Duration::from_secs(30), crate::orch::worktree::merged_ids);
    loader.get().unwrap_or_default()
}

/// Stacked input-token bar (cache read, cache write, fresh input) and its
/// three-row legend.
pub fn token_bar(ui: &mut egui::Ui, t: &Tokens) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 8.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(4), BORDER_STRONG);

    let total = t.input_total();
    let segs = [
        (t.cache_read, ACCENT, "Read from cache"),
        (t.cache_write, BLUE, "Written to cache"),
        (t.fresh_input, AMBER, "Fresh input"),
    ];

    if total > 0 && rect.width() > 0.0 {
        let active: Vec<(i64, Color32)> = segs.iter().filter(|(n, _, _)| *n > 0).map(|(n, c, _)| (*n, *c)).collect();
        let mut widths: Vec<f32> = active
            .iter()
            .map(|(n, _)| ((*n as f64 / total as f64) as f32 * rect.width()).max(2.0))
            .collect();
        let sum: f32 = widths.iter().sum();
        if sum > rect.width() && sum > 0.0 {
            let excess = sum - rect.width();
            let spare: f32 = widths.iter().map(|w| (*w - 2.0).max(0.0)).sum();
            if spare >= excess && spare > 0.0 {
                for w in &mut widths {
                    let s = (*w - 2.0).max(0.0);
                    *w -= excess * (s / spare);
                }
            } else {
                let scale = rect.width() / sum;
                for w in &mut widths {
                    *w *= scale;
                }
            }
        }

        let mut x = rect.left();
        let last = active.len().saturating_sub(1);
        for (i, ((_, color), seg_w)) in active.iter().zip(widths.iter()).enumerate() {
            let right = if i == last { rect.right().min(x + *seg_w) } else { (x + *seg_w).min(rect.right()) };
            if right > x {
                let r = CornerRadius {
                    nw: if i == 0 { 4 } else { 0 },
                    sw: if i == 0 { 4 } else { 0 },
                    ne: if i == last { 4 } else { 0 },
                    se: if i == last { 4 } else { 0 },
                };
                ui.painter().rect_filled(
                    egui::Rect::from_min_max(egui::pos2(x, rect.top()), egui::pos2(right, rect.bottom())),
                    r,
                    *color,
                );
            }
            x = right;
        }
    }

    ui.add_space(4.0);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        for (count, color, label) in segs {
            let share = if total > 0 { count as f64 / total as f64 } else { 0.0 };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;
                let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), Sense::hover());
                ui.painter().rect_filled(dot, CornerRadius::same(2), color);
                ui.label(RichText::new(label).size(12.5).color(FG_2));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(RichText::new(pct(share)).monospace().size(12.0).color(MUTED_2));
                    ui.label(RichText::new(fmt_count(count)).monospace().size(12.0).color(FG));
                });
            });
        }
    });
}

/// Full-width 7-day savings section for Home.
pub fn home_section(ui: &mut egui::Ui, s: Option<&Savings>) {
    let Some(s) = s else {
        kit::section(ui, "Savings", "Working it out…");
        kit::panel(ui, 16, |ui| {
            ui.label(RichText::new("Working it out…").size(13.0).color(MUTED));
        });
        return;
    };

    let note = format!("Last 7 days · {} · at API list prices", plural(s.runs, "run", "runs"));
    kit::section(ui, "Savings", &note);

    if s.runs == 0 {
        kit::panel(ui, 16, |ui| {
            ui.label(RichText::new("No runs in the last 7 days.").size(13.0).color(MUTED));
        });
        return;
    }

    let w = ui.available_width();
    let gap = 14.0;
    let left_w = ((w - gap) * 0.40).floor();
    let right_w = w - gap - left_w;

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.allocate_ui_with_layout(egui::vec2(left_w, 0.0), egui::Layout::top_down(egui::Align::LEFT), |ui| {
            ui.set_width(left_w);
            kit::panel(ui, 16, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                ui.label(RichText::new("Where your tokens went this week").size(13.0).color(FG_2));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(RichText::new(pct(s.tokens.hit_rate())).size(26.0).strong().color(FG));
                    ui.label(RichText::new("read from cache").size(13.0).color(MUTED));
                });
                token_bar(ui, &s.tokens);
                ui.add_space(2.0);
                let r = ui.available_rect_before_wrap();
                ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0_f32, BORDER));
                ui.add_space(2.0);
                let mut foot = format!("Output {} tokens · spent {}", fmt_count(s.tokens.output), usd(s.cost));
                if s.estimated {
                    foot.push_str(" (estimated)");
                }
                ui.label(RichText::new(foot).size(12.0).color(MUTED));
            });
        });
        ui.add_space(gap);
        ui.allocate_ui_with_layout(egui::vec2(right_w, 0.0), egui::Layout::top_down(egui::Align::LEFT), |ui| {
            ui.set_width(right_w);
            kit::panel(ui, 0, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, line) in lines(s).into_iter().enumerate() {
                    if i > 0 {
                        let r = ui.available_rect_before_wrap();
                        ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0_f32, BORDER));
                    }
                    egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 11)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(line.title).size(13.5).color(FG));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new(&line.value).size(13.5).strong().color(tone_color(line.tone)));
                            });
                        });
                        ui.add(egui::Label::new(RichText::new(&line.detail).size(12.5).color(MUTED)).wrap());
                    });
                }
            });
        });
    });
}

/// Compact savings breakdown for the narrow run side panel. Caller draws the
/// section heading.
pub fn run_section(ui: &mut egui::Ui, s: &Savings) {
    token_bar(ui, &s.tokens);
    for line in lines(s) {
        if matches!(line.title, "Memory" | "Cost per change")
            || line.tone == Tone::Quiet
            || (line.title == "Waste" && line.value == "None")
        {
            continue;
        }
        ui.add_space(2.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.horizontal(|ui| {
                ui.label(RichText::new(line.title).size(12.0).color(FG_2));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(&line.value).size(12.0).color(tone_color(line.tone)));
                });
            });
            ui.add(egui::Label::new(RichText::new(&line.detail).size(11.5).color(MUTED_2)).wrap());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::savings::{Changes, Memory, ModelRow, Routing, Waste};

    fn sample_savings() -> Savings {
        Savings {
            runs: 35,
            tokens: Tokens {
                fresh_input: 200_000,
                cache_read: 9_600_000,
                cache_write: 200_000,
                output: 150_000,
            },
            cost: 42.5,
            estimated: false,
            models: vec![
                ModelRow {
                    model: "claude-fable-5-2".into(),
                    tokens: Tokens {
                        fresh_input: 100_000,
                        cache_read: 8_000_000,
                        cache_write: 150_000,
                        output: 100_000,
                    },
                    cost: Some(30.0),
                    cache_saved: 320.0,
                },
                ModelRow {
                    model: "claude-sonnet-5-5".into(),
                    tokens: Tokens {
                        fresh_input: 100_000,
                        cache_read: 1_600_000,
                        cache_write: 50_000,
                        output: 50_000,
                    },
                    cost: Some(12.5),
                    cache_saved: 66.2,
                },
            ],
            cache_saved: 386.2,
            routing: Routing {
                tokens: 500_000,
                actual: 0.25,
                on_main: 4.0,
                saved: 3.75,
                models: vec!["claude-haiku-5-5".into(), "gemini-4-neon-high".into()],
                unpriced: true,
            },
            memory: Memory {
                with_runs: 5,
                without_runs: 6,
                with_explore: Some(12_000),
                without_explore: Some(40_000),
            },
            waste: Waste {
                refused: 98,
                failed: 4,
                runs_refused: 20,
                refused_tokens: 180_000,
                refused_cost: 6.40,
                failed_tokens: 20_000,
                failed_cost: 0.60,
            },
            changes: Changes {
                landed: 4,
                cost: 30.0,
            },
        }
    }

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

    #[test]
    fn usd_formatting() {
        assert_eq!(usd(0.0), "$0");
        assert_eq!(usd(-0.0), "$0");
        assert_eq!(usd(0.001), "<$0.01");
        assert_eq!(usd(0.0049), "<$0.01");
        assert_eq!(usd(0.005), "$0.01");
        assert_eq!(usd(0.42), "$0.42");
        assert_eq!(usd(12.4), "$12.40");
        assert_eq!(usd(99.99), "$99.99");
        assert_eq!(usd(100.0), "$100");
        assert_eq!(usd(386.2), "$386");
        assert_eq!(usd(1240.0), "$1,240");
        assert_eq!(usd(-3.1), "-$3.10");
        assert_eq!(usd(-1240.0), "-$1,240");
    }

    #[test]
    fn pct_formatting() {
        assert_eq!(pct(0.0), "0%");
        assert_eq!(pct(0.9603), "96%");
        assert_eq!(pct(0.9951), "99%");
        assert_eq!(pct(0.9999), "99%");
        assert_eq!(pct(1.0), "100%");
    }

    #[test]
    fn lines_default_is_safe_and_quiet() {
        let ls = lines(&Savings::default());
        assert_eq!(ls.len(), 5);
        assert_eq!(ls[0].title, "Cache");
        assert_eq!(ls[0].value, "Nothing cached");
        assert_eq!(ls[0].tone, Tone::Quiet);
        assert_eq!(ls[1].title, "Routing");
        assert_eq!(ls[1].value, "None yet");
        assert_eq!(ls[1].tone, Tone::Quiet);
        assert_eq!(ls[2].title, "Memory");
        assert_eq!(ls[2].value, "Not enough runs yet");
        assert_eq!(ls[2].tone, Tone::Quiet);
        assert!(ls[2].detail.contains("0 runs started with recalled context and 0 without"));
        assert_eq!(ls[3].title, "Waste");
        assert_eq!(ls[3].value, "None");
        assert_eq!(ls[3].tone, Tone::Good);
        assert_eq!(ls[4].title, "Cost per change");
        assert_eq!(ls[4].value, "No changes landed");
        assert_eq!(ls[4].tone, Tone::Quiet);
    }

    #[test]
    fn lines_populated_values() {
        let s = sample_savings();
        let ls = lines(&s);
        assert_eq!(ls.len(), 5);

        assert_eq!(ls[0].title, "Cache");
        assert_eq!(ls[0].value, "$386 saved");
        assert_eq!(ls[0].tone, Tone::Good);
        assert!(ls[0].detail.contains("96% of input"), "{}", ls[0].detail);
        assert!(ls[0].detail.contains("fable $320 · sonnet $66.20"), "{}", ls[0].detail);

        assert_eq!(ls[1].title, "Routing");
        assert_eq!(ls[1].value, "$3.75 saved");
        assert_eq!(ls[1].tone, Tone::Good);
        assert!(ls[1].detail.contains("haiku and gemini-4-neon-high"), "{}", ls[1].detail);
        assert!(ls[1].detail.contains("count as $0"), "{}", ls[1].detail);

        assert_eq!(ls[2].title, "Memory");
        assert_eq!(ls[2].value, "28k fewer tokens per run");
        assert_eq!(ls[2].tone, Tone::Good);
        assert!(ls[2].detail.contains("5 runs against 6."), "{}", ls[2].detail);

        assert_eq!(ls[3].title, "Waste");
        assert_eq!(ls[3].value, "$7.00 wasted");
        assert_eq!(ls[3].tone, Tone::Bad);
        assert!(ls[3].detail.contains("98 refused commands in 20 runs"), "{}", ls[3].detail);
        assert!(ls[3].detail.contains("4 other failed steps"), "{}", ls[3].detail);

        assert_eq!(ls[4].title, "Cost per change");
        assert_eq!(ls[4].value, "$7.50 per change");
        assert_eq!(ls[4].tone, Tone::Quiet);
        assert!(ls[4].detail.contains("4 of 35 runs"), "{}", ls[4].detail);
    }

    #[test]
    fn lines_unpriced_cache_reads_does_not_claim_zero_saved() {
        let tokens = Tokens {
            fresh_input: 100_000,
            cache_read: 900_000,
            cache_write: 0,
            output: 20_000,
        };
        let s = Savings {
            runs: 1,
            tokens,
            models: vec![ModelRow {
                model: "gemini-4-neon-high".into(),
                tokens,
                cost: None,
                cache_saved: 0.0,
            }],
            ..Default::default()
        };
        let ls = lines(&s);
        assert_eq!(ls[0].title, "Cache");
        assert_eq!(ls[0].value, "90% cached");
        assert_eq!(ls[0].tone, Tone::Quiet);
        assert_eq!(
            ls[0].detail,
            "90% of input was read from cache. This model has no per-token price, so there is no dollar figure."
        );
    }

    #[test]
    fn headless_paint_home_and_run() {
        let s = sample_savings();

        let home_out = egui::Context::default().run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                home_section(ui, Some(&s));
            });
        });
        let home_text = painted(&home_out);
        for want in ["Savings", "Read from cache", "Cost per change", "at API list prices"] {
            assert!(home_text.contains(want), "home_section missing {want:?}:\n{home_text}");
        }

        let run_out = egui::Context::default().run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                run_section(ui, &s);
            });
        });
        let run_text = painted(&run_out);
        assert!(run_text.contains("Read from cache"), "run_section missing 'Read from cache':\n{run_text}");
        assert!(!run_text.contains("Cost per change"), "run_section should skip Cost per change:\n{run_text}");

        let clean_out = egui::Context::default().run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                run_section(ui, &Savings::default());
            });
        });
        let clean_text = painted(&clean_out);
        assert!(clean_text.contains("Read from cache"), "clean run_section missing token bar:\n{clean_text}");
        assert!(!clean_text.contains("Waste"), "clean run_section should skip Waste:\n{clean_text}");
    }
}
