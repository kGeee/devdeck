//! Turning a run's tool calls into a readable story: each stretch of tool
//! calls between two messages becomes one step with a plain sentence
//! ("Edited theme.rs and ran cargo build"), a short meta line, and the files
//! it touched. Pure text work, kept apart from drawing so it can be tested.

use crate::agents::types::{ToolCall, ToolEffect, ToolStatus};

/// What one step did, in words.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub title: String,
    pub meta: String,
    /// Files it touched, edited ones first, relative to the run's folder.
    pub files: Vec<(String, bool)>,
    pub failed: usize,
    pub running: bool,
}

fn file_name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// A command as a person would say it: the first line, without a leading `cd …&&`.
fn short_command(summary: &str) -> String {
    let line = summary.lines().next().unwrap_or("").trim();
    let line = match line.find("&& ") {
        Some(i) if line.starts_with("cd ") => line[i + 3..].trim(),
        _ => line,
    };
    let mut out: String = line.chars().take(48).collect();
    if line.chars().count() > 48 {
        out.push('…');
    }
    out
}

fn join_phrases(parts: &[String]) -> String {
    match parts.len() {
        0 => String::new(),
        1 => parts[0].clone(),
        2 => format!("{} and {}", parts[0], parts[1]),
        _ => format!("{}, {} and {}", parts[0], parts[1], parts[2]),
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Describe a group of consecutive tool calls. `rel` shortens a path to how
/// it reads inside the run's folder.
pub fn describe(group: &[&ToolCall], rel: &dyn Fn(&str) -> String, now: i64) -> Step {
    let mut edited: Vec<String> = Vec::new();
    let mut read: Vec<String> = Vec::new();
    let mut commands: Vec<&str> = Vec::new();
    let (mut searches, mut lookups, mut handoffs, mut other, mut unnamed_reads) = (0, 0, 0, 0, 0);
    let mut handoff_names: Vec<String> = Vec::new();
    for c in group {
        let path = c.path.as_deref().map(rel);
        match c.effect {
            ToolEffect::Write => {
                if let Some(p) = path {
                    if !edited.contains(&p) {
                        edited.push(p);
                    }
                }
            }
            ToolEffect::Read => match path {
                Some(p) => {
                    if !read.contains(&p) && !edited.contains(&p) {
                        read.push(p);
                    }
                }
                None => unnamed_reads += 1,
            },
            ToolEffect::Execute => commands.push(&c.summary),
            ToolEffect::Search => searches += 1,
            ToolEffect::Network => lookups += 1,
            ToolEffect::Delegate => {
                handoffs += 1;
                let name = c.summary.split(':').next().unwrap_or("").trim();
                if !name.is_empty() && handoff_names.len() < 2 {
                    handoff_names.push(name.to_string());
                }
            }
            ToolEffect::Other => other += 1,
        }
    }

    // A file read and then edited counts once, as edited.
    read.retain(|p| !edited.contains(p));

    let mut phrases: Vec<String> = Vec::new();
    match edited.len() {
        0 => {}
        1 | 2 => phrases.push(format!("edited {}", edited.iter().map(|p| file_name(p)).collect::<Vec<_>>().join(" and "))),
        n => phrases.push(format!("edited {n} files")),
    }
    match commands.len() {
        0 => {}
        1 => phrases.push(format!("ran {}", short_command(commands[0]))),
        n => phrases.push(format!("ran {n} commands")),
    }
    if handoffs > 0 {
        phrases.push(match handoff_names.as_slice() {
            [one] if handoffs == 1 => format!("handed work to {one}"),
            _ => format!("handed {} to helpers", plural(handoffs, "task", "tasks")),
        });
    }
    match (read.len(), unnamed_reads) {
        (0, 0) => {}
        (1, 0) if phrases.is_empty() => phrases.push(format!("read {}", file_name(&read[0]))),
        (n, k) => phrases.push(format!("read {}", plural(n + k, "file", "files"))),
    }
    if searches > 0 {
        phrases.push(if searches == 1 { "searched the code".into() } else { format!("searched the code {searches} times") });
    }
    if lookups > 0 {
        phrases.push(format!("looked up {}", plural(lookups, "page", "pages")));
    }
    if phrases.is_empty() {
        phrases.push(format!("used {}", plural(other.max(group.len()), "tool", "tools")));
    }
    let title = capitalise(&join_phrases(&phrases[..phrases.len().min(3)]));

    let failed = group.iter().filter(|c| c.status == ToolStatus::Error).count();
    let running = group.iter().any(|c| c.status == ToolStatus::Running);
    let start = group.iter().map(|c| c.started_at).min().unwrap_or(now);
    let end = group.iter().map(|c| c.ended_at.unwrap_or(now)).max().unwrap_or(now);
    let mut meta = vec![plural(group.len(), "step", "steps")];
    let secs = ((end - start).max(0) / 1000) as u64;
    meta.push(if secs < 60 { format!("{secs}s") } else if secs < 3600 { format!("{}m {}s", secs / 60, secs % 60) } else { format!("{}h {}m", secs / 3600, (secs % 3600) / 60) });
    if failed > 0 {
        meta.push(format!("{failed} failed"));
    }

    let files = edited.into_iter().map(|p| (p, true)).chain(read.into_iter().map(|p| (p, false))).collect();
    Step { title, meta: meta.join(" · "), files, failed, running }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(effect: ToolEffect, summary: &str, path: Option<&str>) -> ToolCall {
        ToolCall {
            id: summary.into(),
            node_id: "root".into(),
            name: "X".into(),
            effect,
            summary: summary.into(),
            started_at: 0,
            ended_at: Some(9_000),
            status: ToolStatus::Ok,
            result: None,
            path: path.map(String::from),
            host: None,
        }
    }

    fn rel(p: &str) -> String {
        p.trim_start_matches("/repo/").to_string()
    }

    #[test]
    fn reads_only() {
        let a = call(ToolEffect::Read, "", Some("/repo/src/ui/shots.rs"));
        let b = call(ToolEffect::Read, "", Some("/repo/src/ui/mod.rs"));
        let s = describe(&[&a, &b], &rel, 0);
        assert_eq!(s.title, "Read 2 files");
        assert_eq!(s.meta, "2 steps · 9s");
        assert_eq!(s.files.len(), 2);
    }

    #[test]
    fn edit_and_command() {
        let a = call(ToolEffect::Write, "", Some("/repo/src/ui/theme.rs"));
        let b = call(ToolEffect::Execute, "cd /repo && cargo build --release", None);
        let c = call(ToolEffect::Read, "", Some("/repo/src/ui/theme.rs"));
        let s = describe(&[&c, &a, &b], &rel, 0);
        assert_eq!(s.title, "Edited theme.rs and ran cargo build --release");
        // The read file was also edited, so it is listed once, as edited.
        assert_eq!(s.files, vec![("src/ui/theme.rs".to_string(), true)]);
    }

    #[test]
    fn many_and_failures() {
        let mut v = Vec::new();
        for i in 0..4 {
            v.push(call(ToolEffect::Write, "", Some(&format!("/repo/f{i}.rs"))));
        }
        let mut bad = call(ToolEffect::Execute, "npm test", None);
        bad.status = ToolStatus::Error;
        v.push(bad);
        v.push(call(ToolEffect::Search, "grep", None));
        let refs: Vec<&ToolCall> = v.iter().collect();
        let s = describe(&refs, &rel, 0);
        assert_eq!(s.title, "Edited 4 files, ran npm test and searched the code");
        assert_eq!(s.failed, 1);
        assert!(s.meta.ends_with("1 failed"));
    }
}
