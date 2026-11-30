//! "Needs you": finished runs that are waiting on a decision, and the
//! numbers for the Runs hub and the rail.

use std::collections::HashSet;

use super::types::*;

/// How far back a waiting run still counts.
const WINDOW_MS: i64 = 7 * 24 * 3600 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NeedKind {
    /// A plan-only run finished; nothing has continued it.
    PlanReady,
    /// DevDeck stopped mid-run; nothing has resumed it.
    Interrupted,
    /// The run stopped at its spending cap.
    BudgetReached,
    /// A Noon task is stopped at a permission prompt.
    NoonApproval,
    /// A Noon task asked a question.
    NoonQuestion,
}

impl NeedKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::PlanReady => "plan ready",
            Self::Interrupted => "interrupted",
            Self::BudgetReached => "budget reached",
            Self::NoonApproval => "needs approval",
            Self::NoonQuestion => "asked a question",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Need {
    pub kind: NeedKind,
    pub run: SessionSummary,
}

/// Whether a failed run failed because it hit its budget.
pub fn hit_budget(s: &SessionSummary) -> bool {
    if s.status != AgentStatus::Failed {
        return false;
    }
    let Some(b) = s.budget_usd else { return false };
    let by_cost = s.cost_usd.map(|c| c >= b * 0.95).unwrap_or(false);
    let by_text = s.error.as_deref().map(|e| e.to_lowercase().contains("budget")).unwrap_or(false);
    by_cost || by_text
}

/// Runs waiting on you, newest first. A run counts as handled once any
/// later run continues it.
pub fn needs_you(runs: &[SessionSummary], now: i64) -> Vec<Need> {
    let continued: HashSet<&str> = runs.iter().filter_map(|s| s.resumed_from.as_deref()).collect();
    let mut out: Vec<Need> = runs
        .iter()
        .filter(|s| s.source == Source::DevDeck && !s.status.live() && now - s.started_at < WINDOW_MS && !continued.contains(s.id.as_str()))
        .filter_map(|s| {
            let kind = if s.status == AgentStatus::Interrupted && s.resumable {
                NeedKind::Interrupted
            } else if s.mode == Some(Mode::Plan) && s.status == AgentStatus::Succeeded && s.resumable {
                NeedKind::PlanReady
            } else if hit_budget(s) {
                NeedKind::BudgetReached
            } else {
                return None;
            };
            Some(Need { kind, run: s.clone() })
        })
        .collect();
    // Noon tasks blocked on the person. These are live, and only Noon can
    // answer them, so they are listed however old the task is.
    out.extend(runs.iter().filter_map(|s| {
        let n = s.noon.as_ref().filter(|n| n.blocked())?;
        let kind = if n.needs.as_deref() == Some("approval") { NeedKind::NoonApproval } else { NeedKind::NoonQuestion };
        Some(Need { kind, run: s.clone() })
    }));
    out.sort_by(|a, b| b.run.started_at.cmp(&a.run.started_at));
    out
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub live: usize,
    pub live_in_worktrees: usize,
    pub needs_you: usize,
    pub spent_today: f64,
    pub runs_week: usize,
    pub failed_week: usize,
}

/// Local midnight today, in epoch ms.
pub fn today_start() -> i64 {
    use chrono::{Local, TimeZone};
    let now = Local::now();
    let midnight = now.date_naive().and_hms_opt(0, 0, 0).unwrap_or_default();
    Local.from_local_datetime(&midnight).earliest().map(|d| d.timestamp_millis()).unwrap_or(0)
}

pub fn stats(runs: &[SessionSummary], now: i64, today: i64) -> Stats {
    let week = now - 7 * 24 * 3600 * 1000;
    Stats {
        live: runs.iter().filter(|s| s.status.live()).count(),
        live_in_worktrees: runs.iter().filter(|s| s.status.live() && s.worktree_path.is_some()).count(),
        needs_you: needs_you(runs, now).len(),
        spent_today: runs.iter().filter(|s| s.started_at >= today).filter_map(|s| s.cost_usd).sum(),
        runs_week: runs.iter().filter(|s| s.started_at >= week).count(),
        failed_week: runs.iter().filter(|s| s.started_at >= week && s.status == AgentStatus::Failed).count(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(id: &str, status: AgentStatus, mode: Option<Mode>) -> SessionSummary {
        SessionSummary {
            id: id.into(),
            provider: Provider::Claude,
            project: "p".into(),
            prompt: id.into(),
            status,
            started_at: 1_000,
            ended_at: Some(2_000),
            subagents: 0,
            tool_calls: 0,
            cost_usd: None,
            activity: None,
            source: Source::DevDeck,
            worktree_path: None,
            worktree_branch: None,
            mode,
            resumed_from: None,
            budget_usd: None,
            resumable: true,
            error: None,
            setup: None,
            noon: None,
            parent_run: None,
        }
    }

    #[test]
    fn a_blocked_noon_task_waits_on_you() {
        let noon = |id: &str, needs: Option<&str>, live: bool| {
            let mut s = run(id, if live { AgentStatus::Running } else { AgentStatus::Succeeded }, None);
            s.source = Source::Terminal;
            s.noon = Some(NoonRef {
                session: id.into(),
                name: None,
                title: id.into(),
                state: "waiting for input".into(),
                needs: needs.map(Into::into),
                branch: "b".into(),
                live,
                files_changed: None,
            });
            s
        };
        let all = vec![
            noon("approve", Some("approval"), true),
            noon("ask", Some("input"), true),
            // Its turn is over: waiting, but not blocked.
            noon("idle", Some("reply"), true),
            noon("busy", None, true),
            // An ended task needs nothing, whatever it last asked.
            noon("gone", Some("approval"), false),
        ];
        let n = needs_you(&all, 10_000);
        let kinds: Vec<(&str, NeedKind)> = n.iter().map(|x| (x.run.id.as_str(), x.kind)).collect();
        assert_eq!(kinds.len(), 2, "{kinds:?}");
        assert!(kinds.contains(&("approve", NeedKind::NoonApproval)) && kinds.contains(&("ask", NeedKind::NoonQuestion)), "{kinds:?}");
    }

    #[test]
    fn finds_what_waits() {
        let plan = run("plan", AgentStatus::Succeeded, Some(Mode::Plan));
        let edit = run("edit", AgentStatus::Succeeded, Some(Mode::Edit));
        let lost = run("lost", AgentStatus::Interrupted, Some(Mode::Edit));
        let mut broke = run("broke", AgentStatus::Failed, Some(Mode::Edit));
        broke.budget_usd = Some(3.0);
        broke.cost_usd = Some(3.0);
        let mut done_plan = run("done-plan", AgentStatus::Succeeded, Some(Mode::Plan));
        done_plan.started_at = 500;
        let mut follow = run("follow", AgentStatus::Running, Some(Mode::Edit));
        follow.resumed_from = Some("done-plan".into());
        let all = vec![plan, edit, lost, broke, done_plan, follow];
        let n = needs_you(&all, 10_000);
        let kinds: Vec<(&str, NeedKind)> = n.iter().map(|x| (x.run.id.as_str(), x.kind)).collect();
        assert_eq!(kinds.len(), 3, "{kinds:?}");
        assert!(kinds.contains(&("plan", NeedKind::PlanReady)));
        assert!(kinds.contains(&("lost", NeedKind::Interrupted)));
        assert!(kinds.contains(&("broke", NeedKind::BudgetReached)));
        // Too old to count.
        assert!(needs_you(&all, 1_000 + WINDOW_MS + 1).is_empty());
        let s = stats(&all, 10_000, 0);
        assert_eq!((s.live, s.needs_you, s.failed_week), (1, 3, 1));
    }
}
