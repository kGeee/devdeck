//! Generic force-directed graph widget, shared by the agent activity graph
//! and the design graph. A few hundred nodes at most, so an O(n²) repulsion
//! pass costs well under a frame; the simulation cools on a fixed decay and
//! then stops requesting frames, so an idle graph burns no CPU.
//!
//! Pan by dragging the background, zoom with the scroll wheel or pinch, drag
//! a node to move it, click to select.

use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use std::collections::HashMap;

use super::theme::*;

#[derive(Clone)]
pub struct FNode {
    pub id: String,
    pub label: String,
    pub color: Color32,
    pub radius: f32,
    pub show_label: bool,
    pub pulse: bool,
    pub title: Option<String>,
}

#[derive(Clone)]
pub struct FEdge {
    pub source: String,
    pub target: String,
    pub color: Color32,
    pub width: f32,
    pub dashed: bool,
    pub opacity: f32,
}

#[derive(Clone, Copy)]
struct Pt {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
}

const W: f32 = 1200.0;
const H: f32 = 760.0;

pub struct ForceGraph {
    pts: HashMap<String, Pt>,
    alpha: f32,
    shape: String,
    pan: Vec2,
    zoom: f32,
    dragging: Option<String>,
    /// Frame the whole layout until the user pans or zooms themselves.
    auto_fit: bool,
    pub selected: Option<String>,
}

impl Default for ForceGraph {
    fn default() -> Self {
        Self { pts: HashMap::new(), alpha: 1.0, shape: String::new(), pan: Vec2::ZERO, zoom: 1.0, dragging: None, auto_fit: true, selected: None }
    }
}

impl ForceGraph {
    pub fn reset_view(&mut self) {
        self.pan = Vec2::ZERO;
        self.zoom = 1.0;
        self.auto_fit = true;
    }

    pub fn reheat(&mut self) {
        self.alpha = 1.0;
    }

    /// Seed new nodes on a golden-angle spiral, keep existing positions, and
    /// restart the simulation only when the set of nodes/edges changed.
    fn sync(&mut self, nodes: &[FNode], edges: &[FEdge]) {
        let shape = format!(
            "{}|{}",
            nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>().join(","),
            edges.iter().map(|e| format!("{}>{}", e.source, e.target)).collect::<Vec<_>>().join(",")
        );
        if shape == self.shape {
            return;
        }
        self.shape = shape;
        let golden = std::f32::consts::PI * (3.0 - 5f32.sqrt());
        for (i, n) in nodes.iter().enumerate() {
            self.pts.entry(n.id.clone()).or_insert_with(|| {
                let r = 60.0 + i as f32 * 6.0;
                Pt { x: W / 2.0 + (i as f32 * golden).cos() * r, y: H / 2.0 + (i as f32 * golden).sin() * r, vx: 0.0, vy: 0.0 }
            });
        }
        let ids: std::collections::HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        self.pts.retain(|k, _| ids.contains(k.as_str()));
        self.alpha = 1.0;
    }

    fn step(&mut self, nodes: &[FNode], edges: &[FEdge]) {
        self.alpha *= 0.985;
        let ideal = (900.0 / ((nodes.len() + 1) as f32).sqrt()).clamp(50.0, 120.0);
        let ids: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        let mut p: Vec<Pt> = ids.iter().map(|id| self.pts[*id]).collect();
        let index: HashMap<&str, usize> = ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();

        for i in 0..p.len() {
            for j in (i + 1)..p.len() {
                let (mut dx, mut dy) = (p[i].x - p[j].x, p[i].y - p[j].y);
                let mut d2 = dx * dx + dy * dy;
                if d2 < 1.0 {
                    // Coincident nodes would produce NaN; nudge them apart.
                    dx = ((i % 7) as f32 - 3.0).max(1.0);
                    dy = ((j % 5) as f32 - 2.0).max(1.0);
                    d2 = dx * dx + dy * dy;
                }
                let d = d2.sqrt();
                let f = ideal * ideal / d2;
                let (fx, fy) = (dx / d * f, dy / d * f);
                p[i].vx += fx;
                p[i].vy += fy;
                p[j].vx -= fx;
                p[j].vy -= fy;
            }
        }
        for e in edges {
            let (Some(&a), Some(&b)) = (index.get(e.source.as_str()), index.get(e.target.as_str())) else { continue };
            let (dx, dy) = (p[b].x - p[a].x, p[b].y - p[a].y);
            let d = (dx * dx + dy * dy).sqrt().max(1.0);
            let f = d * d / (ideal * 14.0);
            let (fx, fy) = (dx / d * f, dy / d * f);
            p[a].vx += fx;
            p[a].vy += fy;
            p[b].vx -= fx;
            p[b].vy -= fy;
        }
        for (i, id) in ids.iter().enumerate() {
            let q = &mut p[i];
            q.vx += (W / 2.0 - q.x) * 0.006;
            q.vy += (H / 2.0 - q.y) * 0.006;
            q.vx *= 0.82;
            q.vy *= 0.82;
            if self.dragging.as_deref() != Some(*id) {
                q.x = (q.x + q.vx * self.alpha).clamp(24.0, W - 24.0);
                q.y = (q.y + q.vy * self.alpha).clamp(24.0, H - 24.0);
            }
            self.pts.insert(id.to_string(), *q);
        }
    }

    /// Draw and interact. Returns the id of a node clicked this frame.
    pub fn show(&mut self, ui: &mut Ui, nodes: &[FNode], edges: &[FEdge]) -> Option<String> {
        self.sync(nodes, edges);
        if self.alpha > 0.02 && !nodes.is_empty() {
            // A few steps per frame so big graphs settle quickly.
            for _ in 0..2 {
                self.step(nodes, edges);
            }
            ui.ctx().request_repaint();
        }

        let (resp, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        let rect = resp.rect;
        painter.rect_filled(rect, 0.0, BG);
        // Subtle dot grid.
        let step = 28.0;
        let mut y = rect.top() + 14.0;
        while y < rect.bottom() {
            let mut x = rect.left() + 14.0;
            while x < rect.right() {
                painter.circle_filled(Pos2::new(x, y), 0.8, SURFACE_3);
                x += step;
            }
            y += step;
        }

        let fit = (rect.width() / W).min(rect.height() / H).max(0.1);
        if self.auto_fit && !self.pts.is_empty() {
            // Zoom and centre on the layout's bounding box.
            let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for p in self.pts.values() {
                x0 = x0.min(p.x);
                y0 = y0.min(p.y);
                x1 = x1.max(p.x);
                y1 = y1.max(p.y);
            }
            let (bw, bh) = ((x1 - x0).max(80.0) + 160.0, (y1 - y0).max(80.0) + 120.0);
            let z = ((rect.width() / bw).min(rect.height() / bh) / fit).clamp(0.3, 3.0);
            self.zoom = z;
            let s = fit * z;
            let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
            self.pan = Vec2::new(-(cx - W / 2.0) * s, -(cy - H / 2.0) * s);
        }
        let scale = fit * self.zoom;
        let origin = rect.center() + self.pan;
        let to_screen = |x: f32, y: f32| origin + Vec2::new((x - W / 2.0) * scale, (y - H / 2.0) * scale);
        let to_world = |p: Pos2| {
            let v = (p - origin) / scale;
            (v.x + W / 2.0, v.y + H / 2.0)
        };

        // Zoom around the cursor.
        if resp.hovered() {
            let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let factor = pinch * (scroll * 0.0015).exp();
            if (factor - 1.0).abs() > 1e-4 {
                self.auto_fit = false;
                if let Some(mouse) = resp.hover_pos() {
                    let before = to_world(mouse);
                    self.zoom = (self.zoom * factor).clamp(0.2, 6.0);
                    let s2 = fit * self.zoom;
                    let after = origin + Vec2::new((before.0 - W / 2.0) * s2, (before.1 - H / 2.0) * s2);
                    self.pan += mouse - after;
                }
            }
        }

        let screen: HashMap<&str, Pos2> =
            nodes.iter().filter_map(|n| self.pts.get(&n.id).map(|p| (n.id.as_str(), to_screen(p.x, p.y)))).collect();
        let hover_pos = resp.hover_pos();
        let hovered: Option<&FNode> = hover_pos.and_then(|hp| {
            nodes
                .iter()
                .rev()
                .find(|n| screen.get(n.id.as_str()).map(|p| p.distance(hp) <= (n.radius * scale.max(0.6)).max(5.0) + 3.0).unwrap_or(false))
        });

        // Dragging: a node under the pointer moves the node, else pans.
        if resp.drag_started() {
            self.dragging = hovered.map(|n| n.id.clone());
        }
        if resp.dragged() {
            match &self.dragging {
                Some(id) => {
                    if let (Some(p), Some(pos)) = (self.pts.get_mut(id), resp.interact_pointer_pos()) {
                        let (x, y) = to_world(pos);
                        p.x = x;
                        p.y = y;
                        p.vx = 0.0;
                        p.vy = 0.0;
                        self.alpha = self.alpha.max(0.3);
                    }
                }
                None => {
                    self.auto_fit = false;
                    self.pan += resp.drag_delta();
                }
            }
        }
        if resp.drag_stopped() {
            self.dragging = None;
        }

        let focus = hovered.map(|n| n.id.clone()).or_else(|| self.selected.clone());
        let neighbours: std::collections::HashSet<&str> = focus
            .as_deref()
            .map(|f| {
                edges
                    .iter()
                    .filter(|e| e.source == f || e.target == f)
                    .flat_map(|e| [e.source.as_str(), e.target.as_str()])
                    .collect()
            })
            .unwrap_or_default();

        for e in edges {
            let (Some(&a), Some(&b)) = (screen.get(e.source.as_str()), screen.get(e.target.as_str())) else { continue };
            let lit = focus.as_deref().map(|f| e.source == f || e.target == f);
            let alpha = match lit {
                Some(true) => 0.95,
                Some(false) => e.opacity * 0.25,
                None => e.opacity,
            };
            let stroke = Stroke::new(e.width * scale.clamp(0.6, 1.5), tint(e.color, alpha));
            if e.dashed {
                painter.extend(egui::Shape::dashed_line(&[a, b], stroke, 5.0, 4.0));
            } else {
                painter.line_segment([a, b], stroke);
            }
        }

        let t = ui.input(|i| i.time) as f32;
        let mut any_pulse = false;
        for n in nodes {
            let Some(&p) = screen.get(n.id.as_str()) else { continue };
            let r = (n.radius * scale.clamp(0.6, 2.0)).max(3.0);
            let dim = focus.is_some() && !neighbours.contains(n.id.as_str()) && focus.as_deref() != Some(&n.id);
            let col = if dim { tint(n.color, 0.3) } else { n.color };
            if n.pulse {
                any_pulse = true;
                let a = 0.2 + 0.25 * (t * 2.5).sin().abs();
                painter.circle_stroke(p, r + 4.0, Stroke::new(2.0_f32, tint(n.color, a)));
            }
            painter.circle_filled(p, r, tint(col, if dim { 0.35 } else { 0.9 }));
            painter.circle_stroke(p, r, Stroke::new(1.0_f32, if self.selected.as_deref() == Some(&n.id) { FG } else { tint(col, 0.9) }));
            let show = n.show_label || focus.as_deref() == Some(&n.id) || (neighbours.contains(n.id.as_str()) && nodes.len() < 80) || self.zoom > 1.8;
            if show && !dim {
                painter.text(
                    p + Vec2::new(r + 4.0, 0.0),
                    egui::Align2::LEFT_CENTER,
                    &n.label,
                    egui::FontId::proportional(11.0),
                    if focus.as_deref() == Some(&n.id) { FG } else { MUTED },
                );
            }
        }
        if any_pulse {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(60));
        }

        // Hover tooltip.
        if let (Some(n), Some(hp)) = (hovered, hover_pos) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            let text = n.title.clone().unwrap_or_else(|| n.label.clone());
            let galley = painter.layout(text, egui::FontId::proportional(11.5), FG, 320.0);
            let pos = hp + Vec2::new(12.0, 12.0);
            let bg = Rect::from_min_size(pos, galley.size() + Vec2::splat(12.0));
            painter.rect_filled(bg, 6.0, SURFACE_2);
            painter.rect_stroke(bg, 6.0, Stroke::new(1.0_f32, BORDER_STRONG), egui::StrokeKind::Inside);
            painter.galley(pos + Vec2::splat(6.0), galley, FG);
        }

        let mut clicked = None;
        if resp.clicked() {
            clicked = hovered.map(|n| n.id.clone());
            self.selected = clicked.clone();
        }
        if resp.double_clicked() && hovered.is_none() {
            self.reset_view();
        }
        clicked
    }
}
