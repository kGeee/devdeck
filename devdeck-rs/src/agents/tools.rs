//! Tool-call vocabulary shared by every adapter: effect classification,
//! display summaries and live activity lines.

use serde_json::Value;
use std::path::Path;

use super::types::ToolEffect;
use crate::util::{first_line, normalize, rel_display, truncate};

/// Longest single-line preview kept for a tool result.
pub const PREVIEW: usize = 400;

pub fn preview(text: &str) -> String {
    truncate(text, PREVIEW)
}

pub fn effect_of(name: &str) -> ToolEffect {
    match name.to_lowercase().as_str() {
        "task" | "agent" => ToolEffect::Delegate,
        "read" | "notebookread" | "read_file" => ToolEffect::Read,
        "write" | "edit" | "multiedit" | "notebookedit" | "file_change" | "write_file" | "replace" => ToolEffect::Write,
        "bash" | "command_execution" | "run_shell_command" | "run_command" => ToolEffect::Execute,
        "grep" | "glob" | "search_file_content" | "list_directory" => ToolEffect::Search,
        "webfetch" | "websearch" | "web_search" | "web_fetch" => ToolEffect::Network,
        _ => ToolEffect::Other,
    }
}

fn s<'a>(o: &'a Value, k: &str) -> Option<&'a str> {
    o.get(k).and_then(|v| v.as_str()).filter(|v| !v.is_empty())
}

fn abs(raw: &str, cwd: &str) -> String {
    let p = Path::new(raw);
    if p.is_absolute() {
        raw.to_string()
    } else {
        normalize(&Path::new(cwd).join(p)).to_string_lossy().to_string()
    }
}

/// The file path out of a tool input, whatever the provider calls it.
pub fn path_of(input: &Value, cwd: &str) -> Option<String> {
    if !input.is_object() {
        return None;
    }
    let raw = s(input, "file_path")
        .or_else(|| s(input, "path"))
        .or_else(|| s(input, "notebook_path"))
        .or_else(|| s(input, "absolute_path"))
        .or_else(|| s(input, "filePath"))?;
    Some(abs(raw, cwd))
}

pub fn host_of(input: &Value) -> Option<String> {
    let url = s(input, "url")?;
    let rest = url.split("://").nth(1)?;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit('@').next()?;
    let host = host.split(':').next()?;
    (!host.is_empty()).then(|| host.to_string())
}

/// One-line description of a tool call. Paths are shown project-relative.
pub fn summarise(name: &str, input: &Value, cwd: &str) -> String {
    let n = name.to_lowercase();
    let file = path_of(input, cwd);
    let rel = |p: &str| rel_display(cwd, p);
    match n.as_str() {
        "bash" | "run_shell_command" => {
            let cmd = s(input, "command").or_else(|| s(input, "cmd")).unwrap_or("");
            if cmd.is_empty() { "shell command".into() } else { first_line(cmd, 120) }
        }
        "task" | "agent" => s(input, "description")
            .map(String::from)
            .unwrap_or_else(|| first_line(s(input, "prompt").unwrap_or("subagent"), 120)),
        "grep" | "search_file_content" => {
            let pat = s(input, "pattern").unwrap_or("");
            match s(input, "path") {
                Some(w) => format!("/{pat}/ in {}", rel(&abs(w, cwd))),
                None => format!("/{pat}/"),
            }
        }
        "glob" => s(input, "pattern").unwrap_or("glob").into(),
        "websearch" | "web_search" => s(input, "query").unwrap_or("web search").into(),
        "webfetch" | "web_fetch" => s(input, "url").unwrap_or("fetch").into(),
        "todowrite" => {
            let t = input.get("todos").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
            format!("{t} todo{}", if t == 1 { "" } else { "s" })
        }
        _ => {
            if let Some(f) = file {
                return rel(&f);
            }
            input
                .as_object()
                .and_then(|o| o.values().find_map(|v| v.as_str()))
                .map(|v| truncate(v, 90))
                .unwrap_or_else(|| name.to_string())
        }
    }
}

/// Present-tense status line shown against a node while a call is in flight.
pub fn activity_for(name: &str, summary: &str) -> String {
    match name.to_lowercase().as_str() {
        "read" | "read_file" => format!("Reading {summary}"),
        "write" | "write_file" => format!("Writing {summary}"),
        "edit" | "multiedit" | "replace" => format!("Editing {summary}"),
        "bash" | "run_shell_command" | "command_execution" => format!("Running {summary}"),
        "grep" | "glob" | "search_file_content" => format!("Searching {summary}"),
        "task" | "agent" => format!("Delegating: {summary}"),
        "websearch" | "web_search" => format!("Searching the web: {summary}"),
        "webfetch" | "web_fetch" => format!("Fetching {summary}"),
        "todowrite" => format!("Planning ({summary})"),
        _ => format!("{name}: {summary}"),
    }
}
