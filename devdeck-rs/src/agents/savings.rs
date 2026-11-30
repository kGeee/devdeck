//! Token savings and efficiency analysis over completed or live agent runs.
//!
//! Pure functions only: no file, network or clock access. Computes prompt-cache
//! hit rates and savings, model-routing savings (including delegated worker
//! runs), shared-memory exploration deltas, wasted permission/error steps, and
//! cost per landed change.

use std::collections::{HashMap, HashSet};

use super::types::{AgentSession, ToolCall, ToolEffect, ToolStatus};

/// API list price in dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

// Anthropic API list prices, cached 2026-11. Cache write is the 5-minute rate (1.25x input).
/// List price for a model id, matched by substring so dated or prefixed ids
/// still match. None for models with no known per-token price (Gemini, Codex,
/// "unknown").
pub fn price(model: &str) -> Option<Price> {
    let m = model.to_ascii_lowercase();
    if m.contains("fable-5-2") || m.contains("mythos-5-2") {
        Some(Price { input: 8.0, output: 40.0, cache_read: 0.20, cache_write: 10.0 })
    } else if m.contains("fable-5-1") || m.contains("mythos-5-1") {
        Some(Price { input: 10.0, output: 50.0, cache_read: 0.25, cache_write: 12.5 })
    } else if m.contains("fable") || m.contains("mythos") {
        Some(Price { input: 10.0, output: 50.0, cache_read: 1.0, cache_write: 12.5 })
    } else if m.contains("opus-5-5") {
        Some(Price { input: 4.0, output: 20.0, cache_read: 0.20, cache_write: 5.0 })
    } else if m.contains("opus") {
        Some(Price { input: 5.0, output: 25.0, cache_read: 0.50, cache_write: 6.25 })
    } else if m.contains("sonnet-5-5") {
        Some(Price { input: 2.0, output: 10.0, cache_read: 0.10, cache_write: 2.5 })
    } else if m.contains("sonnet-5") {
        Some(Price { input: 2.0, output: 10.0, cache_read: 0.20, cache_write: 2.5 })
    } else if m.contains("sonnet") {
        Some(Price { input: 3.0, output: 15.0, cache_read: 0.30, cache_write: 3.75 })
    } else if m.contains("haiku-5-5") {
        Some(Price { input: 0.10, output: 0.50, cache_read: 0.01, cache_write: 0.125 })
    } else if m.contains("haiku") {
        Some(Price { input: 1.0, output: 5.0, cache_read: 0.10, cache_write: 1.25 })
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Tokens {
    pub fresh_input: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub output: i64,
}

impl Tokens {
    /// Everything the model read: fresh + cache_read + cache_write.
    pub fn input_total(&self) -> i64 {
        self.fresh_input + self.cache_read + self.cache_write
    }

    /// cache_read / input_total, 0.0 when nothing was read.
    pub fn hit_rate(&self) -> f64 {
        let total = self.input_total();
        if total <= 0 {
            0.0
        } else {
            self.cache_read as f64 / total as f64
        }
    }

    /// Dollars at `p`'s rates.
    pub fn cost(&self, p: Price) -> f64 {
        (self.fresh_input as f64 * p.input
            + self.output as f64 * p.output
            + self.cache_read as f64 * p.cache_read
            + self.cache_write as f64 * p.cache_write)
            / 1_000_000.0
    }

    fn add(&mut self, other: Tokens) {
        self.fresh_input += other.fresh_input;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.output += other.output;
    }

    fn total(&self) -> i64 {
        self.input_total() + self.output
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelRow {
    pub model: String,
    pub tokens: Tokens,
    /// At list price; None when the model has no known price.
    pub cost: Option<f64>,
    /// What caching saved on this model, net of the write premium:
    /// cache_read * (input - cache_read price) - cache_write * (cache_write - input price), per million. Can be negative. 0.0 when unpriced.
    pub cache_saved: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Routing {
    /// Tokens (input_total + output) that ran on a cheaper model than their run's main model, or in a worker run.
    pub tokens: i64,
    /// What they cost where they ran (unpriced models count as 0.0).
    pub actual: f64,
    /// What the same tokens would have cost on the main model.
    pub on_main: f64,
    /// on_main - actual.
    pub saved: f64,
    /// Helper models used, most tokens first, e.g. ["claude-haiku-5-5", "gemini-4-neon-high"].
    pub models: Vec<String>,
    /// Some of the helper tokens ran on a model with no per-token price (counted at $0 actual).
    pub unpriced: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Memory {
    /// Runs that edited something and started with recalled context / without it.
    pub with_runs: usize,
    pub without_runs: usize,
    /// Median estimated tokens spent exploring before the first edit, per group. None when the group is empty.
    pub with_explore: Option<i64>,
    pub without_explore: Option<i64>,
}

pub const MIN_GROUP: usize = 3;

impl Memory {
    /// Both groups have at least MIN_GROUP runs, so the comparison means something.
    pub fn comparable(&self) -> bool {
        self.with_runs >= MIN_GROUP && self.without_runs >= MIN_GROUP
    }

    /// without - with (median tokens), when comparable.
    pub fn saved_per_run(&self) -> Option<i64> {
        if !self.comparable() {
            return None;
        }
        Some(self.without_explore? - self.with_explore?)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Waste {
    /// Commands refused because the run lacked a permission.
    pub refused: usize,
    /// Other failed steps (the agent had to try again).
    pub failed: usize,
    /// Runs with at least one refused command.
    pub runs_refused: usize,
    /// Estimated tokens and dollars for refused steps and for other failed steps.
    pub refused_tokens: i64,
    pub refused_cost: f64,
    pub failed_tokens: i64,
    pub failed_cost: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Changes {
    /// Runs that ended in a commit or a merged worktree.
    pub landed: usize,
    /// Their total cost.
    pub cost: f64,
}

impl Changes {
    /// cost / landed; None when nothing landed.
    pub fn per_change(&self) -> Option<f64> {
        (self.landed > 0).then(|| self.cost / self.landed as f64)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Savings {
    pub runs: usize,
    pub tokens: Tokens,
    /// Total spend: each run's reported cost when it has one, otherwise estimated at list price.
    pub cost: f64,
    /// True when any run's cost had to be estimated from list prices.
    pub estimated: bool,
    /// Per model, most cache_read first.
    pub models: Vec<ModelRow>,
    /// Sum of ModelRow::cache_saved.
    pub cache_saved: f64,
    pub routing: Routing,
    pub memory: Memory,
    pub waste: Waste,
    pub changes: Changes,
}

pub const WEEK_MS: i64 = 7 * 24 * 3600 * 1000;

/// Is this failed call one that was refused for lack of permission?
pub fn refused(c: &ToolCall) -> bool {
    if c.status != ToolStatus::Error {
        return false;
    }
    let r = c.result.as_deref().unwrap_or("").to_lowercase();
    r.contains("requires approval")
        || r.contains("permission")
        || r.contains("was blocked")
        || r.contains("not allowed")
        || r.contains("denied")
        || r.contains("haven't granted")
}

/// The run started with context recalled from shared memory.
pub fn recalled(s: &AgentSession) -> bool {
    if s.prompt.contains("## Context from past agent work (shared memory)") {
        return true;
    }
    for c in &s.tool_calls {
        if c.effect == ToolEffect::Write {
            return false;
        }
        if c.name.to_lowercase().contains("recall") {
            return true;
        }
    }
    false
}

/// The run ended in a commit or a merged worktree.
pub fn landed(s: &AgentSession, merged: &HashSet<String>) -> bool {
    if s.ext.worktree.as_ref().is_some_and(|w| merged.contains(&w.id)) {
        return true;
    }
    s.tool_calls.iter().any(|c| {
        c.effect == ToolEffect::Execute
            && c.status == ToolStatus::Ok
            && c.summary.contains("git commit")
            && !c.summary.contains("--dry-run")
    })
}

fn rows(s: &AgentSession) -> Vec<(String, Tokens)> {
    if s.usage.by_model.is_empty() {
        // A run that never named its model (Gemini workers) goes by its provider.
        let model = s.model.clone().unwrap_or_else(|| s.provider.label().to_string());
        let tokens = Tokens {
            fresh_input: s.usage.input_tokens,
            cache_read: s.usage.cache_read_tokens,
            cache_write: s.usage.cache_creation_tokens,
            output: s.usage.output_tokens,
        };
        return vec![(model, tokens)];
    }

    let mut out: Vec<(String, Tokens)> = s
        .usage
        .by_model
        .iter()
        .map(|m| {
            (
                m.model.clone(),
                Tokens {
                    fresh_input: m.input_tokens,
                    cache_read: m.cache_read_tokens,
                    cache_write: m.cache_creation_tokens,
                    output: m.output_tokens,
                },
            )
        })
        .collect();

    let sum_write: i64 = out.iter().map(|(_, t)| t.cache_write).sum();
    if sum_write < s.usage.cache_creation_tokens {
        let diff = s.usage.cache_creation_tokens - sum_write;
        let idx = s
            .model
            .as_deref()
            .and_then(|m| out.iter().position(|(rm, _)| rm == m))
            .unwrap_or(0);
        out[idx].1.cache_write += diff;
    }
    out
}

fn main_model(s: &AgentSession) -> Option<String> {
    if let Some(m) = &s.model {
        return Some(m.clone());
    }
    if s.usage.by_model.is_empty() {
        return None;
    }
    rows(s)
        .into_iter()
        .max_by_key(|(_, t)| t.total())
        .map(|(m, _)| m)
}

fn session_total_tokens(s: &AgentSession, run_rows: &[(String, Tokens)]) -> i64 {
    let u = &s.usage;
    let sess = u.input_tokens + u.cache_read_tokens + u.cache_creation_tokens + u.output_tokens;
    if sess > 0 {
        sess
    } else {
        run_rows.iter().map(|(_, t)| t.total()).sum()
    }
}

/// What a run cost: its reported cost if > 0, else a list-price estimate. The
/// bool is true when estimated.
pub fn run_cost(s: &AgentSession) -> (f64, bool) {
    if let Some(c) = s.usage.cost_usd {
        if c > 0.0 {
            return (c, false);
        }
    }
    let run_rows = rows(s);
    if !run_rows.iter().any(|(_, t)| t.total() > 0) {
        return (0.0, false);
    }
    let sum: f64 = run_rows
        .iter()
        .filter_map(|(m, t)| price(m).map(|p| t.cost(p)))
        .sum();
    (sum, true)
}

fn median(mut values: Vec<i64>) -> Option<i64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    Some(values[(values.len() - 1) / 2])
}

/// Analyse every run in `runs` that started at or after `since` (epoch ms).
/// `merged` holds ids of worktrees that were merged.
pub fn analyse(runs: &[AgentSession], since: i64, merged: &HashSet<String>) -> Savings {
    let by_id: HashMap<&str, &AgentSession> = runs.iter().map(|s| (s.id.as_str(), s)).collect();

    let mut out = Savings::default();
    let mut model_totals: HashMap<String, Tokens> = HashMap::new();
    let mut routing_models: HashMap<String, i64> = HashMap::new();
    let mut with_explore: Vec<i64> = Vec::new();
    let mut without_explore: Vec<i64> = Vec::new();

    for s in runs {
        if s.started_at < since {
            continue;
        }
        out.runs += 1;

        let run_rows = rows(s);
        let (cost, est) = run_cost(s);
        out.cost += cost;
        if est {
            out.estimated = true;
        }

        for (m, t) in &run_rows {
            out.tokens.add(*t);
            model_totals.entry(m.clone()).or_default().add(*t);
        }

        // Routing
        let is_worker = s.ext.parent_run.is_some();
        let routing_main = match s.ext.parent_run.as_deref() {
            Some(parent_id) => by_id.get(parent_id).and_then(|p| main_model(p)),
            None => main_model(s),
        };
        if let Some(main_name) = routing_main {
            if let Some(main_price) = price(&main_name) {
                for (row_model, t) in &run_rows {
                    if !is_worker && row_model == &main_name {
                        continue;
                    }
                    let (actual, row_unpriced) = match price(row_model) {
                        Some(p) => (t.cost(p), false),
                        None => (0.0, true),
                    };
                    let on_main = t.cost(main_price);
                    if on_main - actual <= 0.0 {
                        continue;
                    }
                    let row_tokens = t.total();
                    out.routing.tokens += row_tokens;
                    out.routing.actual += actual;
                    out.routing.on_main += on_main;
                    if row_unpriced {
                        out.routing.unpriced = true;
                    }
                    *routing_models.entry(row_model.clone()).or_insert(0) += row_tokens;
                }
            }
        }

        let total_tokens = session_total_tokens(s, &run_rows);

        // Waste
        let n_calls = s.tool_calls.len();
        if n_calls > 0 {
            let mut run_refused = 0usize;
            let mut run_failed = 0usize;
            for c in &s.tool_calls {
                if c.status != ToolStatus::Error {
                    continue;
                }
                if c.result.as_deref() == Some("Run interrupted") {
                    continue;
                }
                if refused(c) {
                    run_refused += 1;
                } else {
                    run_failed += 1;
                }
            }
            if run_refused > 0 {
                out.waste.runs_refused += 1;
            }
            if run_refused > 0 || run_failed > 0 {
                let cost_per_step = cost / n_calls as f64;
                let tokens_per_step = total_tokens / n_calls as i64;
                out.waste.refused += run_refused;
                out.waste.failed += run_failed;
                out.waste.refused_tokens += tokens_per_step * run_refused as i64;
                out.waste.refused_cost += cost_per_step * run_refused as f64;
                out.waste.failed_tokens += tokens_per_step * run_failed as i64;
                out.waste.failed_cost += cost_per_step * run_failed as f64;
            }
        }

        // Memory
        if !is_worker {
            if let Some(first_write) = s.tool_calls.iter().position(|c| c.effect == ToolEffect::Write) {
                let exploring_steps = s.tool_calls[..first_write]
                    .iter()
                    .filter(|c| matches!(c.effect, ToolEffect::Read | ToolEffect::Search))
                    .count();
                let est_explore = ((total_tokens as i128) * (exploring_steps as i128)
                    / (s.tool_calls.len() as i128)) as i64;
                if recalled(s) {
                    with_explore.push(est_explore);
                } else {
                    without_explore.push(est_explore);
                }
            }
        }

        // Changes
        if landed(s, merged) {
            out.changes.landed += 1;
            out.changes.cost += cost;
        }
    }

    let mut models: Vec<ModelRow> = model_totals
        .into_iter()
        .map(|(model, tokens)| {
            let p = price(&model);
            let cost = p.map(|pr| tokens.cost(pr));
            let cache_saved = match p {
                Some(pr) => {
                    (tokens.cache_read as f64 * (pr.input - pr.cache_read)
                        - tokens.cache_write as f64 * (pr.cache_write - pr.input))
                        / 1_000_000.0
                }
                None => 0.0,
            };
            ModelRow { model, tokens, cost, cache_saved }
        })
        .collect();
    models.sort_by(|a, b| {
        b.tokens
            .cache_read
            .cmp(&a.tokens.cache_read)
            .then_with(|| a.model.cmp(&b.model))
    });
    out.cache_saved = models.iter().map(|m| m.cache_saved).sum();
    out.models = models;

    out.routing.saved = out.routing.on_main - out.routing.actual;
    let mut helper_models: Vec<(String, i64)> = routing_models.into_iter().collect();
    helper_models.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out.routing.models = helper_models.into_iter().map(|(m, _)| m).collect();

    out.memory = Memory {
        with_runs: with_explore.len(),
        without_runs: without_explore.len(),
        with_explore: median(with_explore),
        without_explore: median(without_explore),
    };

    out
}

/// The same for a single run (no time filter).
pub fn analyse_run(s: &AgentSession, merged: &HashSet<String>) -> Savings {
    analyse(std::slice::from_ref(s), i64::MIN, merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::types::*;

    fn run(id: &str) -> AgentSession {
        AgentSession {
            id: id.into(),
            provider: Provider::Claude,
            project: "p".into(),
            cwd: "/proj".into(),
            prompt: "do work".into(),
            status: AgentStatus::Succeeded,
            mode: Some(Mode::Edit),
            resumed_from: None,
            source: Source::DevDeck,
            provider_session_id: None,
            model: None,
            started_at: 1_000,
            ended_at: Some(2_000),
            exit_code: Some(0),
            result: None,
            error: None,
            usage: Usage::default(),
            nodes: vec![],
            tool_calls: vec![],
            messages: vec![],
            ext: RunExt::default(),
        }
    }

    fn call(name: &str, effect: ToolEffect, status: ToolStatus, summary: &str, result: Option<&str>) -> ToolCall {
        ToolCall {
            id: "c".into(),
            node_id: "root".into(),
            name: name.into(),
            effect,
            summary: summary.into(),
            started_at: 1_000,
            ended_at: Some(1_100),
            status,
            result: result.map(String::from),
            path: None,
            host: None,
        }
    }

    fn approx(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-4, "expected {a} ≈ {b}");
    }

    #[test]
    fn price_matches_most_specific() {
        let fable52 = price("claude-fable-5-2").unwrap();
        assert_eq!(fable52.input, 8.0);
        assert_eq!(fable52.cache_read, 0.20);
        assert_eq!(price("CLAUDE-MYTHOS-5-2-20261101"), Some(fable52));

        let fable51 = price("claude-fable-5-1").unwrap();
        assert_eq!(fable51.input, 10.0);
        assert_eq!(fable51.cache_read, 0.25);

        let fable_old = price("claude-fable-4").unwrap();
        assert_eq!(fable_old.cache_read, 1.0);

        assert_eq!(price("claude-opus-5-5").unwrap().input, 4.0);
        assert_eq!(price("claude-opus-4-8").unwrap().input, 5.0);
        assert_eq!(price("claude-sonnet-5-5").unwrap().cache_read, 0.10);
        assert_eq!(price("claude-sonnet-5").unwrap().cache_read, 0.20);
        assert_eq!(price("claude-sonnet-4-5").unwrap().cache_read, 0.30);
        assert_eq!(price("claude-haiku-5-5").unwrap().input, 0.10);
        assert_eq!(price("claude-haiku-4-5").unwrap().input, 1.0);
        assert_eq!(price("gemini-4-neon-high"), None);
        assert_eq!(price("unknown"), None);
    }

    #[test]
    fn hit_rate_and_cache_saving() {
        let mut s = run("r1");
        s.model = Some("claude-fable-5-2".into());
        s.usage.input_tokens = 10_000;
        s.usage.cache_read_tokens = 1_000_000;
        s.usage.cache_creation_tokens = 100_000;

        let sv = analyse_run(&s, &HashSet::new());
        approx(sv.tokens.hit_rate(), 1_000_000.0 / 1_110_000.0);
        approx(sv.cache_saved, 7.60);
        assert_eq!(sv.models.len(), 1);
        approx(sv.models[0].cache_saved, 7.60);
        assert!(sv.estimated);
    }

    #[test]
    fn old_archive_fallback_attributes_cache_writes_to_main_model() {
        let mut s = run("r1");
        s.model = Some("claude-fable-5-2".into());
        s.usage.cache_creation_tokens = 100_000;
        s.usage.by_model = vec![
            ModelUsage {
                model: "claude-haiku-5-5".into(),
                input_tokens: 5_000,
                output_tokens: 1_000,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: None,
            },
            ModelUsage {
                model: "claude-fable-5-2".into(),
                input_tokens: 10_000,
                output_tokens: 2_000,
                cache_read_tokens: 500_000,
                cache_creation_tokens: 0,
                cost_usd: None,
            },
        ];

        let sv = analyse_run(&s, &HashSet::new());
        let fable = sv.models.iter().find(|m| m.model == "claude-fable-5-2").unwrap();
        let haiku = sv.models.iter().find(|m| m.model == "claude-haiku-5-5").unwrap();
        assert_eq!(fable.tokens.cache_write, 100_000);
        assert_eq!(haiku.tokens.cache_write, 0);
        assert_eq!(sv.tokens.cache_write, 100_000);
    }

    #[test]
    fn routing_cheaper_pricier_and_workers() {
        // Cheaper helper model: fable-5-2 main + haiku-5-5 helper with 1M fresh input.
        let mut r_cheap = run("parent");
        r_cheap.model = Some("claude-fable-5-2".into());
        r_cheap.usage.by_model = vec![
            ModelUsage {
                model: "claude-fable-5-2".into(),
                input_tokens: 50_000,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: None,
            },
            ModelUsage {
                model: "claude-haiku-5-5".into(),
                input_tokens: 1_000_000,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: None,
            },
        ];
        let sv = analyse_run(&r_cheap, &HashSet::new());
        assert_eq!(sv.routing.tokens, 1_000_000);
        approx(sv.routing.on_main, 8.0);
        approx(sv.routing.actual, 0.10);
        approx(sv.routing.saved, 7.90);
        assert_eq!(sv.routing.models, vec!["claude-haiku-5-5"]);
        assert!(!sv.routing.unpriced);

        // Pricier helper model (main sonnet, helper opus) is skipped.
        let mut r_pricier = run("advisor");
        r_pricier.model = Some("claude-sonnet-5-5".into());
        r_pricier.usage.by_model = vec![
            ModelUsage {
                model: "claude-sonnet-5-5".into(),
                input_tokens: 10_000,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: None,
            },
            ModelUsage {
                model: "claude-opus-5-5".into(),
                input_tokens: 500_000,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: None,
            },
        ];
        let sv_p = analyse_run(&r_pricier, &HashSet::new());
        assert_eq!(sv_p.routing.tokens, 0);
        assert_eq!(sv_p.routing.saved, 0.0);
        assert!(sv_p.routing.models.is_empty());

        // Gemini worker run pointing at fable parent (even if parent is before `since`).
        let mut parent = run("orch1");
        parent.model = Some("claude-fable-5-2".into());
        parent.started_at = 500;

        let mut worker = run("w1");
        worker.provider = Provider::Gemini;
        worker.model = Some("gemini-4-neon-high".into());
        worker.started_at = 2_000;
        worker.ext.parent_run = Some("orch1".into());
        worker.usage.input_tokens = 1_000_000;

        // Orphan worker whose parent is missing contributes nothing.
        let mut orphan = run("w2");
        orphan.provider = Provider::Gemini;
        orphan.model = Some("gemini-4-neon-high".into());
        orphan.started_at = 2_000;
        orphan.ext.parent_run = Some("missing".into());
        orphan.usage.input_tokens = 1_000_000;

        let sv_w = analyse(&[parent, worker, orphan], 1_000, &HashSet::new());
        assert_eq!(sv_w.runs, 2);
        assert_eq!(sv_w.routing.tokens, 1_000_000);
        approx(sv_w.routing.actual, 0.0);
        approx(sv_w.routing.on_main, 8.0);
        approx(sv_w.routing.saved, 8.0);
        assert!(sv_w.routing.unpriced);
        assert_eq!(sv_w.routing.models, vec!["gemini-4-neon-high"]);
    }

    #[test]
    fn waste_splits_refused_and_failed_and_ignores_interrupted() {
        let mut s = run("r1");
        s.usage.cost_usd = Some(1.0);
        s.usage.input_tokens = 4_000;
        s.tool_calls = vec![
            call("Read", ToolEffect::Read, ToolStatus::Ok, "a.rs", Some("ok")),
            call("Bash", ToolEffect::Execute, ToolStatus::Error, "rm -rf", Some("Command requires approval")),
            call("Bash", ToolEffect::Execute, ToolStatus::Error, "cargo test", Some("exit code 1")),
            call("Bash", ToolEffect::Execute, ToolStatus::Error, "sleep 9", Some("Run interrupted")),
        ];

        let sv = analyse_run(&s, &HashSet::new());
        assert_eq!(sv.waste.refused, 1);
        assert_eq!(sv.waste.failed, 1);
        assert_eq!(sv.waste.runs_refused, 1);
        assert_eq!(sv.waste.refused_tokens, 1_000);
        assert_eq!(sv.waste.failed_tokens, 1_000);
        approx(sv.waste.refused_cost, 0.25);
        approx(sv.waste.failed_cost, 0.25);
    }

    #[test]
    fn memory_comparability_medians_and_recall_detection() {
        fn make_edit_run(id: &str, total_tokens: i64, reads: usize, prompt_recall: bool, tool_recall: bool) -> AgentSession {
            let mut s = run(id);
            if prompt_recall {
                s.prompt = "## Context from past agent work (shared memory)\nfix bug".into();
            }
            s.usage.input_tokens = total_tokens;
            if tool_recall {
                s.tool_calls.push(call(
                    "mcp__agent-log-db__recall_relevant",
                    ToolEffect::Other,
                    ToolStatus::Ok,
                    "recall",
                    None,
                ));
            }
            for _ in 0..reads {
                s.tool_calls.push(call("Read", ToolEffect::Read, ToolStatus::Ok, "f", None));
            }
            s.tool_calls.push(call("Edit", ToolEffect::Write, ToolStatus::Ok, "f", None));
            s
        }

        // Below MIN_GROUP (2 vs 2): not comparable.
        let small = vec![
            make_edit_run("w1", 10_000, 1, true, false),
            make_edit_run("w2", 20_000, 1, false, true),
            make_edit_run("n1", 40_000, 3, false, false),
            make_edit_run("n2", 40_000, 3, false, false),
        ];
        let sv_small = analyse(&small, 0, &HashSet::new());
        assert!(!sv_small.memory.comparable());
        assert_eq!(sv_small.memory.saved_per_run(), None);

        // 3 with recall vs 3 without recall.
        // With recall:
        //   w1: 1 read / 2 calls * 10_000 = 5_000 (prompt marker)
        //   w2: 1 read / 3 calls * 30_000 = 10_000 (early recall tool)
        //   w3: 2 reads / 3 calls * 30_000 = 20_000 (prompt marker)
        //   median = 10_000
        // Without recall:
        //   n1: 3 reads / 4 calls * 40_000 = 30_000
        //   n2: 3 reads / 4 calls * 80_000 = 60_000
        //   n3: 3 reads / 4 calls * 120_000 = 90_000
        //   median = 60_000
        let runs = vec![
            make_edit_run("w1", 10_000, 1, true, false),
            make_edit_run("w2", 30_000, 1, false, true),
            make_edit_run("w3", 30_000, 2, true, false),
            make_edit_run("n1", 40_000, 3, false, false),
            make_edit_run("n2", 80_000, 3, false, false),
            make_edit_run("n3", 120_000, 3, false, false),
        ];
        assert!(recalled(&runs[0]));
        assert!(recalled(&runs[1]));
        assert!(!recalled(&runs[3]));

        let sv = analyse(&runs, 0, &HashSet::new());
        assert!(sv.memory.comparable());
        assert_eq!(sv.memory.with_runs, 3);
        assert_eq!(sv.memory.without_runs, 3);
        assert_eq!(sv.memory.with_explore, Some(10_000));
        assert_eq!(sv.memory.without_explore, Some(60_000));
        assert_eq!(sv.memory.saved_per_run(), Some(50_000));
    }

    #[test]
    fn landed_commit_merged_worktree_and_per_change() {
        let mut r_commit = run("c1");
        r_commit.usage.cost_usd = Some(1.50);
        r_commit.tool_calls = vec![call("Bash", ToolEffect::Execute, ToolStatus::Ok, "git commit -m x", None)];

        let mut r_merged = run("c2");
        r_merged.usage.cost_usd = Some(0.50);
        r_merged.ext.worktree = Some(WorktreeRef {
            id: "wt42".into(),
            project: "p".into(),
            project_path: "/proj".into(),
            path: "/wt/wt42".into(),
            branch: "devdeck/x-wt42".into(),
            base_branch: Some("main".into()),
            base_sha: "abc".into(),
            label: "x".into(),
            created_at: 0,
        });

        let mut r_failed = run("c3");
        r_failed.usage.cost_usd = Some(10.0);
        r_failed.tool_calls = vec![
            call("Bash", ToolEffect::Execute, ToolStatus::Error, "git commit -m fail", None),
            call("Bash", ToolEffect::Execute, ToolStatus::Ok, "git commit --dry-run -m dry", None),
        ];

        let merged: HashSet<String> = ["wt42".to_string()].into_iter().collect();
        assert!(landed(&r_commit, &merged));
        assert!(landed(&r_merged, &merged));
        assert!(!landed(&r_failed, &merged));

        let sv = analyse(&[r_commit, r_merged, r_failed], 0, &merged);
        assert_eq!(sv.changes.landed, 2);
        approx(sv.changes.cost, 2.0);
        approx(sv.changes.per_change().unwrap(), 1.0);
    }

    #[test]
    fn analyse_filters_by_since() {
        let mut old = run("old");
        old.started_at = 999;
        old.usage.cost_usd = Some(5.0);

        let mut fresh = run("fresh");
        fresh.started_at = 1_000;
        fresh.usage.cost_usd = Some(2.0);

        let sv = analyse(&[old, fresh], 1_000, &HashSet::new());
        assert_eq!(sv.runs, 1);
        approx(sv.cost, 2.0);
    }
}
