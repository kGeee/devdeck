//! Design: the project's import graph, rolled up to folders by default, with
//! intent search ("where is the gallery page") over paths, symbols and doc
//! comments.

use eframe::egui::{self, Color32, RichText};
use std::path::Path;
use std::sync::Arc;

use super::forcegraph::{FEdge, FNode, ForceGraph};
use super::theme::*;
use super::widgets::*;
use super::{ProjectState, Signals};
use crate::bg::{Job, Loader, Outcome};
use crate::design::{self, DesignGraph, FileKind, SearchHit};
use crate::scan::ProjectInfo;
use crate::util::{fmt_count, relative_time};

const MAX_FILE_NODES: usize = 400;

#[derive(Default)]
pub struct DesignState {
    graph: Loader<Option<Arc<DesignGraph>>>,
    build: Job,
    depth: usize,
    files_view: bool,
    query: String,
    last_query: String,
    hits: Vec<SearchHit>,
    tokens: Vec<String>,
    fg: ForceGraph,
    focus: Option<String>,
}

pub fn kind_color(k: FileKind) -> Color32 {
    match k {
        FileKind::Route => VIOLET,
        FileKind::Api => BLUE,
        FileKind::Component => ACCENT,
        FileKind::Lib => AMBER,
        FileKind::Hook => BLUE,
        FileKind::Test => RED,
        FileKind::Config => MUTED,
        FileKind::Script => AMBER,
        FileKind::Style => VIOLET,
        FileKind::Type => Color32::from_rgb(0x56, 0xd4, 0xdd),
        FileKind::Asset | FileKind::Other => MUTED_2,
    }
}

pub fn show(ui: &mut egui::Ui, p: &ProjectInfo, st: &mut ProjectState, sig: &mut Signals) {
    let ds = &mut st.design;
    if ds.depth == 0 {
        ds.depth = 2;
    }
    let name = p.name.clone();
    ds.graph.ensure(std::time::Duration::from_secs(3600), move || design::load(&name).map(Arc::new));

    match ds.build.take() {
        Some(Outcome::Ok(m)) => {
            sig.toast(m);
            let name = p.name.clone();
            ds.graph.force(move || design::load(&name).map(Arc::new));
            ds.last_query.clear();
        }
        Some(Outcome::Err(e)) => sig.error(e),
        None => {}
    }

    let graph = ds.graph.with(|g| g.cloned().flatten());

    // Toolbar
    egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::symmetric(14, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut ds.query)
                    .hint_text(RichText::new("Search by intent — \"where is the commit flow\"").color(MUTED_2))
                    .desired_width(340.0)
                    .margin(egui::Margin::symmetric(8, 5)),
            );
            if r.changed() {
                ds.focus = None;
            }
            ui.separator();
            if chip(ui, "Folders", !ds.files_view, ACCENT, true).clicked() {
                ds.files_view = false;
                ds.fg = ForceGraph::default();
            }
            if chip(ui, "Files", ds.files_view, ACCENT, true).clicked() {
                ds.files_view = true;
                ds.fg = ForceGraph::default();
            }
            if !ds.files_view {
                ui.label(faint("depth"));
                for d in 1..=4 {
                    if chip(ui, &d.to_string(), ds.depth == d, ACCENT, true).clicked() {
                        ds.depth = d;
                        ds.fg = ForceGraph::default();
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if graph.is_some() { "Rebuild" } else { "Build graph" };
                if button(ui, label, if graph.is_some() { Variant::Default } else { Variant::Primary }, !ds.build.running()).clicked() {
                    let (n, path) = (p.name.clone(), p.path.clone());
                    ds.build.run(move || {
                        let g = design::build(&n, &path);
                        design::save(&g)?;
                        Ok(format!("Indexed {} files in {}ms", g.stats.file_count, g.duration_ms))
                    });
                }
                if ds.build.running() {
                    ui.add(egui::Spinner::new().size(12.0));
                    ui.label(faint("scanning…"));
                }
            });
        });
    });
    horizontal_rule(ui);

    let Some(g) = graph else {
        if ds.graph.has() || !ds.graph.loading() {
            empty_state(
                ui,
                "No design graph yet",
                Some("Build it once to map this project's modules and imports. It's cached until you rebuild."),
            );
            ui.vertical_centered(|ui| {
                if button(ui, "Index every project without a graph", Variant::Default, !ds.build.running()).clicked() {
                    ds.build.run(|| {
                        // Sequential on purpose: these are disk-bound walks.
                        let have: std::collections::HashSet<String> = design::list().into_iter().map(|m| m.project).collect();
                        let (mut built, mut skipped) = (0, 0);
                        for p in crate::scan::scan_projects() {
                            if have.contains(&p.name) {
                                skipped += 1;
                                continue;
                            }
                            let g = design::build(&p.name, &p.path);
                            design::save(&g)?;
                            built += 1;
                        }
                        Ok(format!("Indexed {built} projects ({skipped} already had a graph)"))
                    });
                }
            });
        } else {
            spinner_label(ui, "Loading cached graph…");
        }
        return;
    };

    if ds.query != ds.last_query {
        ds.last_query = ds.query.clone();
        let (t, h) = if ds.query.trim().is_empty() { (vec![], vec![]) } else { design::search(&g, &ds.query, 20) };
        ds.tokens = t;
        ds.hits = h;
    }

    // Footer stats
    egui::TopBottomPanel::bottom("design-stats").frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::symmetric(14, 6))).show_inside(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let s = &g.stats;
            for t in [
                format!("{} files", fmt_count(s.file_count as i64)),
                format!("{} loc", fmt_count(s.loc as i64)),
                format!("{} imports", fmt_count(s.edge_count as i64)),
                format!("{} orphans", s.orphans),
                format!("{} cycles", s.cycles),
                format!("built {} in {}ms", relative_time(g.built_at), g.duration_ms),
            ] {
                ui.label(mono(t).size(11.0).color(MUTED_2));
                ui.label(faint("·"));
            }
            if s.truncated {
                badge(ui, "truncated at 6000 files", AMBER);
            }
        });
    });

    egui::SidePanel::left("design-side")
        .resizable(true)
        .default_width(320.0)
        .width_range(240.0..=560.0)
        .frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::same(12)))
        .show_inside(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("design-side-scroll").auto_shrink([false, false]).show(ui, |ui| {
                if !ds.query.trim().is_empty() {
                    ui.label(faint(format!("{} hits for {}", ds.hits.len(), ds.tokens.join(" + "))));
                    ui.add_space(4.0);
                    for h in &ds.hits {
                        let sel = ds.focus.as_deref() == Some(&h.path);
                        let (resp, _) = row(ui, sel, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(mono(&h.path).size(11.5).color(kind_color(h.kind)));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(faint(format!("{:.1}", h.score)));
                                });
                            });
                            if let Some(d) = &h.doc {
                                ui.add(egui::Label::new(RichText::new(d).size(11.0).color(MUTED)).wrap());
                            }
                            ui.label(faint(format!("{} · {} loc · fan-in {} · {}", h.kind.label(), h.loc, h.fan_in, h.matched.join(", "))));
                            if sel {
                                if !h.symbols.is_empty() {
                                    ui.label(faint(format!("exports: {}", h.symbols.join(", "))));
                                }
                                if !h.imports.is_empty() {
                                    ui.label(faint(format!("imports: {}", h.imports.join(", "))));
                                }
                                if !h.imported_by.is_empty() {
                                    ui.label(faint(format!("imported by: {}", h.imported_by.join(", "))));
                                }
                            }
                        });
                        if resp.clicked() {
                            ds.focus = Some(h.path.clone());
                            ds.fg.selected = Some(node_id_for(&h.path, ds.files_view, ds.depth));
                        }
                        if resp.double_clicked() {
                            let abs = Path::new(&p.path).join(&h.path);
                            if crate::exec::spawn_detached("code", &[&abs.to_string_lossy()]).is_err() {
                                let _ = crate::exec::spawn_detached(crate::exec::opener(), &[&abs.to_string_lossy()]);
                            }
                        }
                    }
                    if !ds.hits.is_empty() {
                        ui.label(faint("Double-click a hit to open it in your editor."));
                    }
                } else {
                    section_label(ui, "Legend");
                    ui.horizontal_wrapped(|ui| {
                        for k in FileKind::ALL {
                            dot(ui, kind_color(k), false);
                            ui.label(faint(k.label()));
                        }
                    });
                    ui.add_space(10.0);
                    section_label(ui, "Top packages");
                    for pk in g.packages.iter().take(30) {
                        ui.horizontal(|ui| {
                            ui.label(mono(&pk.name).size(11.5));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(faint(pk.used.to_string()));
                            });
                        });
                    }
                    ui.add_space(10.0);
                    section_label(ui, "Most imported");
                    let mut top: Vec<_> = g.files.iter().filter(|f| f.fan_in > 0).collect();
                    top.sort_by(|a, b| b.fan_in.cmp(&a.fan_in));
                    for f in top.iter().take(15) {
                        ui.horizontal(|ui| {
                            ui.label(mono(&f.path).size(11.0).color(kind_color(f.kind)));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(faint(f.fan_in.to_string()));
                            });
                        });
                    }
                }
            });
        });

    egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show_inside(ui, |ui| {
        let (nodes, edges) = build_view(&g, ds);
        if let Some(id) = ds.fg.show(ui, &nodes, &edges) {
            ds.focus = id.strip_prefix("f:").map(String::from);
        }
    });
}

fn node_id_for(path: &str, files_view: bool, depth: usize) -> String {
    if files_view {
        return format!("f:{path}");
    }
    let d = crate::util::dirname_rel(path);
    let key = if d.is_empty() { "(root)".to_string() } else { d.split('/').take(depth).collect::<Vec<_>>().join("/") };
    format!("d:{key}")
}

fn build_view(g: &DesignGraph, ds: &DesignState) -> (Vec<FNode>, Vec<FEdge>) {
    let hit_ids: std::collections::HashSet<String> = ds.hits.iter().map(|h| node_id_for(&h.path, ds.files_view, ds.depth)).collect();
    if ds.files_view {
        // Cap by connectedness so the picture stays legible.
        let mut files: Vec<_> = g.files.iter().collect();
        files.sort_by(|a, b| (b.fan_in + b.imports.len()).cmp(&(a.fan_in + a.imports.len())));
        files.truncate(MAX_FILE_NODES);
        let keep: std::collections::HashSet<&str> = files.iter().map(|f| f.path.as_str()).collect();
        let nodes = files
            .iter()
            .map(|f| {
                let id = format!("f:{}", f.path);
                FNode {
                    label: crate::util::basename(&f.path),
                    color: kind_color(f.kind),
                    radius: 3.0 + ((f.fan_in as f32) + 1.0).sqrt() * 2.0,
                    show_label: f.fan_in >= 6 || hit_ids.contains(&id),
                    pulse: hit_ids.contains(&id),
                    title: Some(format!("{}\n{} · {} loc · fan-in {}{}", f.path, f.kind.label(), f.loc, f.fan_in, f.doc.as_ref().map(|d| format!("\n{d}")).unwrap_or_default())),
                    id,
                }
            })
            .collect();
        let edges = g
            .edges
            .iter()
            .filter(|e| keep.contains(e.from.as_str()) && keep.contains(e.to.as_str()))
            .map(|e| FEdge { source: format!("f:{}", e.from), target: format!("f:{}", e.to), color: BORDER_STRONG, width: 1.0, dashed: false, opacity: 0.8 })
            .collect();
        return (nodes, edges);
    }
    let (folders, fedges) = design::roll_up(g, ds.depth);
    let max_loc = folders.iter().map(|f| f.loc).max().unwrap_or(1).max(1) as f32;
    let nodes = folders
        .iter()
        .map(|f| {
            let id = format!("d:{}", f.path);
            FNode {
                label: f.path.clone(),
                color: kind_color(f.kind),
                radius: 5.0 + (f.loc as f32 / max_loc).sqrt() * 18.0,
                show_label: true,
                pulse: hit_ids.contains(&id),
                title: Some(format!("{}\n{} files · {} loc · mostly {}", f.path, f.files, f.loc, f.kind.label())),
                id,
            }
        })
        .collect();
    let edges = fedges
        .iter()
        .map(|e| FEdge {
            source: format!("d:{}", e.from),
            target: format!("d:{}", e.to),
            color: MUTED_2,
            width: 1.0 + (e.count as f32).ln_1p(),
            dashed: false,
            opacity: 0.55,
        })
        .collect();
    (nodes, edges)
}
