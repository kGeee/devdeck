//! Incremental log viewer over a process-manager buffer. Holds its own copy
//! and pulls only new lines each frame, so a server emitting hundreds of
//! lines a second costs one small copy per frame, and only visible rows are
//! laid out.

use eframe::egui::{self, RichText, Ui};

use super::theme::*;
use crate::procman::{manager, LogLine, LogStream};

const MAX_LINES: usize = 2000;

#[derive(Default)]
pub struct LogView {
    key: Option<String>,
    lines: Vec<LogLine>,
    last: Option<u64>,
    pub filter: String,
}

impl LogView {
    pub fn sync(&mut self, key: Option<&str>) {
        if self.key.as_deref() != key {
            self.key = key.map(String::from);
            self.lines.clear();
            self.last = None;
        }
        let Some(k) = &self.key else { return };
        // A restart clears the buffer server-side; detect it by the first id
        // moving past what we hold, or the buffer emptying.
        let first = manager().first_log_id(k);
        let reset = match (first, self.last) {
            (Some(f), Some(last)) => f > last,
            (None, Some(_)) => true,
            _ => false,
        };
        if reset {
            self.lines.clear();
            self.last = None;
        }
        let fresh = manager().logs_since(k, self.last);
        if let Some(l) = fresh.last() {
            self.last = Some(l.id);
        }
        self.lines.extend(fresh);
        if self.lines.len() > MAX_LINES {
            let drop = self.lines.len() - MAX_LINES;
            self.lines.drain(0..drop);
        }
    }

    pub fn clear_view(&mut self) {
        self.lines.clear();
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn copy_text(&self) -> String {
        self.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
    }

    pub fn show(&self, ui: &mut Ui, id: &str) {
        let f = self.filter.trim().to_lowercase();
        let rows: Vec<&LogLine> = if f.is_empty() {
            self.lines.iter().collect()
        } else {
            self.lines.iter().filter(|l| l.text.to_lowercase().contains(&f)).collect()
        };
        let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 2.0;
        egui::Frame::new().fill(BG).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            if rows.is_empty() {
                ui.label(RichText::new("No output yet.").monospace().color(MUTED_2));
                return;
            }
            egui::ScrollArea::both()
                .id_salt(id)
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show_rows(ui, row_h, rows.len(), |ui, range| {
                    for l in &rows[range] {
                        let color = match l.stream {
                            LogStream::Stdout => FG,
                            LogStream::Stderr => AMBER,
                            LogStream::System => BLUE,
                        };
                        ui.add(egui::Label::new(RichText::new(&l.text).monospace().size(11.5).color(color)).extend());
                    }
                });
        });
    }
}
