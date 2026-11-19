//! Enough Markdown to read what an agent wrote: headings, lists, code, bold,
//! italics, links. Agents answer in Markdown, and shown raw it is a wall of
//! asterisks and backticks.
//!
//! Deliberately small. Blocks are decided line by line; anything it does not
//! recognise is shown as the text it is, so nothing is ever hidden.

use eframe::egui::{self, text::LayoutJob, Color32, FontFamily, FontId, RichText, TextFormat};

use super::theme::*;

/// Text is easiest to read in lines of about this many pixels at most.
pub const MEASURE: f32 = 760.0;

#[derive(Clone, Copy)]
struct Look {
    size: f32,
    color: Color32,
}

#[derive(Debug, Clone, PartialEq)]
enum Span {
    Text(String),
    Strong(String),
    Emph(String),
    Code(String),
    Link(String),
}

/// Split one line into styled spans. A marker with no partner is plain text.
fn inline(src: &str) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    let mut plain = String::new();
    let chars: Vec<char> = src.chars().collect();
    let find = |from: usize, pat: &[char]| -> Option<usize> { (from..chars.len().saturating_sub(pat.len() - 1)).find(|&i| chars[i..i + pat.len()] == *pat) };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        let mut taken: Option<(Span, usize)> = None;
        if c == '`' {
            if let Some(end) = find(i + 1, &['`']) {
                taken = Some((Span::Code(chars[i + 1..end].iter().collect()), end + 1));
            }
        } else if c == '*' && next == Some('*') {
            if let Some(end) = find(i + 2, &['*', '*']).filter(|&e| e > i + 2) {
                taken = Some((Span::Strong(chars[i + 2..end].iter().collect()), end + 2));
            }
        } else if c == '*' && next.is_some_and(|n| !n.is_whitespace()) {
            // Emphasis opens against a word; "2 * 3" stays arithmetic.
            if let Some(end) = find(i + 1, &['*']).filter(|&e| e > i + 1 && !chars[e - 1].is_whitespace()) {
                taken = Some((Span::Emph(chars[i + 1..end].iter().collect()), end + 1));
            }
        } else if c == '[' {
            // [label](target): show the label.
            if let Some(close) = find(i + 1, &[']', '(']) {
                if let Some(end) = find(close + 2, &[')']) {
                    taken = Some((Span::Link(chars[i + 1..close].iter().collect()), end + 1));
                }
            }
        }
        match taken {
            Some((span, after)) => {
                if !plain.is_empty() {
                    out.push(Span::Text(std::mem::take(&mut plain)));
                }
                out.push(span);
                i = after;
            }
            None => {
                plain.push(c);
                i += 1;
            }
        }
    }
    if !plain.is_empty() {
        out.push(Span::Text(plain));
    }
    out
}

fn job(src: &str, look: Look, strong: bool) -> LayoutJob {
    let mut job = LayoutJob::default();
    let prop = FontId::new(look.size, FontFamily::Proportional);
    let base = TextFormat { font_id: prop.clone(), color: if strong { Color32::WHITE } else { look.color }, ..Default::default() };
    for span in inline(src) {
        match span {
            Span::Text(t) => job.append(&t, 0.0, base.clone()),
            Span::Strong(t) => job.append(&t, 0.0, TextFormat { color: Color32::WHITE, ..base.clone() }),
            Span::Emph(t) => job.append(&t, 0.0, TextFormat { italics: true, ..base.clone() }),
            Span::Link(t) => job.append(&t, 0.0, TextFormat { color: BLUE, ..base.clone() }),
            Span::Code(t) => job.append(
                &t,
                0.0,
                TextFormat { font_id: FontId::new(look.size - 1.0, FontFamily::Monospace), color: Color32::from_rgb(0xd7, 0xd7, 0xdc), background: SURFACE_3, ..Default::default() },
            ),
        }
    }
    job
}

fn text(ui: &mut egui::Ui, src: &str, look: Look, strong: bool) {
    ui.add(egui::Label::new(job(src, look, strong)).wrap().selectable(true));
}

#[derive(Debug, PartialEq)]
enum Block<'a> {
    Blank,
    Heading(usize, &'a str),
    /// (indent in columns, marker, text)
    Item(usize, String, &'a str),
    Rule,
    Code(Vec<&'a str>),
    Para(&'a str),
}

fn blocks(src: &str) -> Vec<Block<'_>> {
    let mut out = Vec::new();
    let mut lines = src.lines();
    while let Some(line) = lines.next() {
        let t = line.trim_start();
        let indent = line.len() - t.len();
        if t.starts_with("```") {
            let mut code = Vec::new();
            for l in lines.by_ref() {
                if l.trim_start().starts_with("```") {
                    break;
                }
                code.push(l);
            }
            out.push(Block::Code(code));
        } else if t.is_empty() {
            // Runs of blank lines are one gap.
            if out.last() != Some(&Block::Blank) && !out.is_empty() {
                out.push(Block::Blank);
            }
        } else if let Some(h) = t.strip_prefix('#').map(|r| r.trim_start_matches('#')).filter(|r| r.starts_with(' ')) {
            out.push(Block::Heading(t.len() - h.len(), h.trim()));
        } else if matches!(t, "---" | "***" | "___") {
            out.push(Block::Rule);
        } else if let Some(rest) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).or_else(|| t.strip_prefix("• ")) {
            out.push(Block::Item(indent, "•".into(), rest));
        } else {
            let digits = t.chars().take_while(char::is_ascii_digit).count();
            match t[digits..].strip_prefix(". ").or_else(|| t[digits..].strip_prefix(") ")) {
                Some(rest) if (1..=3).contains(&digits) => out.push(Block::Item(indent, format!("{}.", &t[..digits]), rest)),
                _ => out.push(Block::Para(line)),
            }
        }
    }
    while out.last() == Some(&Block::Blank) {
        out.pop();
    }
    out
}

/// Show `src` as Markdown, in lines no longer than `MEASURE`.
pub fn show(ui: &mut egui::Ui, src: &str, size: f32, color: Color32) {
    let look = Look { size, color };
    ui.scope(|ui| {
        ui.set_max_width(ui.available_width().min(MEASURE));
        ui.spacing_mut().item_spacing.y = 3.0;
        for b in blocks(src) {
            match b {
                Block::Blank => ui.add_space(5.0),
                Block::Rule => {
                    ui.add_space(3.0);
                    super::widgets::horizontal_rule(ui);
                    ui.add_space(3.0);
                }
                Block::Heading(level, t) => {
                    ui.add_space(2.0);
                    text(ui, t, Look { size: size + if level <= 2 { 2.0 } else { 0.5 }, color }, true);
                }
                Block::Para(t) => text(ui, t, look, false),
                Block::Item(indent, marker, t) => {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.add_space(4.0 + (indent as f32 / 2.0).min(4.0) * 12.0);
                        // Markers share a column so numbered items line up.
                        let (r, _) = ui.allocate_exact_size(egui::vec2(16.0, size + 4.0), egui::Sense::hover());
                        ui.painter().text(r.right_center(), egui::Align2::RIGHT_CENTER, &marker, FontId::new(size - 0.5, FontFamily::Proportional), MUTED_2);
                        text(ui, t, look, false);
                    });
                }
                Block::Code(lines) => {
                    egui::Frame::new().fill(BG).stroke(egui::Stroke::new(1.0_f32, BORDER)).corner_radius(5).inner_margin(egui::Margin::symmetric(9, 7)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::horizontal().id_salt(ui.next_auto_id()).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(lines.join("\n")).monospace().size(size - 1.0).color(MUTED)).extend().selectable(true));
                        });
                    });
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_marks_are_found_and_strays_left_alone() {
        use Span::*;
        assert_eq!(inline("a **b** `c` *d* [e](http://x)"), [
            Text("a ".into()), Strong("b".into()), Text(" ".into()), Code("c".into()), Text(" ".into()), Emph("d".into()), Text(" ".into()), Link("e".into())
        ]);
        // Nothing to pair with: shown as typed.
        assert_eq!(inline("2 * 3 and a ` tick and **open"), [Text("2 * 3 and a ` tick and **open".into())]);
        // Markers inside code are code.
        assert_eq!(inline("`**x**`"), [Code("**x**".into())]);
        assert_eq!(inline("naïve **é**"), [Text("naïve ".into()), Strong("é".into())]);
    }

    #[test]
    fn lines_become_blocks() {
        let b = blocks("# Title\n\n\ntext\n- one\n  * two\n12. twelve\n```rs\nlet x = 1;\n- not a list\n```\n2026. not a list\n---\n");
        assert_eq!(b, [
            Block::Heading(1, "Title"),
            Block::Blank,
            Block::Para("text"),
            Block::Item(0, "•".into(), "one"),
            Block::Item(2, "•".into(), "two"),
            Block::Item(0, "12.".into(), "twelve"),
            Block::Code(vec!["let x = 1;", "- not a list"]),
            Block::Para("2026. not a list"),
            Block::Rule,
        ]);
        // An unclosed fence takes the rest instead of losing it.
        assert_eq!(blocks("```\na\nb"), [Block::Code(vec!["a", "b"])]);
        assert_eq!(blocks("#hashtag"), [Block::Para("#hashtag")]);
    }
}
