//! Small shared helpers: time, paths and string formatting.

use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Epoch milliseconds, the timestamp unit used everywhere (and on disk, so
/// sessions and graphs written by the Next.js DevDeck stay readable).
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Shorten a path under the home directory to "~/…" for display.
pub fn tilde(p: &str) -> String {
    let h = home().to_string_lossy().to_string();
    match p.strip_prefix(&h) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
        _ => p.to_string(),
    }
}

/// Expand a leading "~" and make the path absolute.
pub fn resolve_input(input: &str) -> PathBuf {
    let t = input.trim();
    let expanded = if t == "~" {
        home()
    } else if let Some(rest) = t.strip_prefix("~/") {
        home().join(rest)
    } else {
        PathBuf::from(t)
    };
    let abs = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir().unwrap_or_else(|_| home()).join(expanded)
    };
    normalize(&abs)
}

/// Lexical normalisation (like Node's path.normalize): resolves "." and ".."
/// without touching the filesystem.
pub fn normalize(p: &Path) -> PathBuf {
    let mut out: Vec<Component> = Vec::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.last(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !matches!(out.last(), Some(Component::RootDir)) {
                    out.push(c);
                }
            }
            other => out.push(other),
        }
    }
    let mut buf = PathBuf::new();
    for c in out {
        buf.push(c.as_os_str());
    }
    buf
}

/// Normalise a relative path string with forward slashes. Leading ".."
/// segments are kept so callers can detect an escape.
pub fn normalize_rel(p: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if matches!(out.last(), Some(s) if *s != "..") {
                    out.pop();
                } else {
                    out.push("..");
                }
            }
            s => out.push(s),
        }
    }
    out.join("/")
}

/// `path.relative(base, p)` for display: falls back to `p` when outside.
pub fn rel_display(base: &str, p: &str) -> String {
    let b = base.trim_end_matches('/');
    if p == b {
        return p.to_string();
    }
    match p.strip_prefix(&format!("{b}/")) {
        Some(r) if !r.is_empty() => r.to_string(),
        _ => p.to_string(),
    }
}

pub fn basename(p: &str) -> String {
    Path::new(p)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| p.to_string())
}

pub fn dirname_rel(p: &str) -> String {
    match p.rfind('/') {
        Some(i) => p[..i].to_string(),
        None => String::new(),
    }
}

pub fn format_uptime(started_at: Option<i64>, now: i64) -> String {
    let Some(start) = started_at else { return "—".into() };
    let s = ((now - start) / 1000).max(0);
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {sec}s")
    } else {
        format!("{sec}s")
    }
}

/// Coarse "3m ago" formatting for timestamps we only glance at.
pub fn relative_time(at: i64) -> String {
    let s = ((now_ms() - at) / 1000).max(0);
    if s < 60 {
        return "just now".into();
    }
    let m = s / 60;
    if m < 60 {
        return format!("{m}m ago");
    }
    let h = m / 60;
    if h < 24 {
        return format!("{h}h ago");
    }
    let d = h / 24;
    if d < 30 {
        return format!("{d}d ago");
    }
    chrono::DateTime::from_timestamp_millis(at)
        .map(|t| t.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

pub fn iso_date(at: i64) -> String {
    chrono::DateTime::from_timestamp_millis(at)
        .map(|t| t.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Collapse whitespace and cap length with an ellipsis.
pub fn truncate(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        let cut: String = flat.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    } else {
        flat
    }
}

pub fn first_line(text: &str, max: usize) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    truncate(line, max)
}

pub fn has_control_chars(v: &str) -> bool {
    v.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f)
}

pub fn fmt_count(n: i64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 10_000 {
        format!("{:.0}k", n as f64 / 1000.0)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rel_normalisation() {
        assert_eq!(normalize_rel("a/b/../c"), "a/c");
        assert_eq!(normalize_rel("./a"), "a");
        assert_eq!(normalize_rel("../a"), "../a");
        assert_eq!(normalize_rel("a/../../b"), "../b");
    }

    #[test]
    fn truncation() {
        assert_eq!(truncate("a  b\n c", 10), "a b c");
        assert_eq!(truncate("abcdef", 4), "abc…");
    }
}
