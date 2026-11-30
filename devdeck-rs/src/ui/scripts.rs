//! Scripts: run package.json scripts and project-declared actions as
//! one-shot tasks, with a live console for whichever run is selected.

use eframe::egui::{self, RichText};
use std::collections::HashMap;
use std::time::Duration;

use super::logview::LogView;
use super::theme::*;
use super::widgets::*;
use super::{ProjectState, Signals};
use crate::actions::{self, InputType, ProjectAction};
use crate::bg::Loader;
use crate::procman::{manager, task_key, TaskKind, TaskOpts, TaskStatus};
use crate::scan::ProjectInfo;
use crate::util::{format_uptime, now_ms, relative_time};

#[derive(Default)]
pub struct ScriptsState {
    selected_task: Option<String>,
    console: LogView,
    actions: Loader<Vec<ProjectAction>>,
    values: HashMap<String, HashMap<String, String>>,
    open_action: Option<String>,
    confirm: Confirm,
    pending: Option<(String, HashMap<String, String>)>,
    action_error: Option<(String, String)>,
}

fn run_action(p: &ProjectInfo, a: &ProjectAction, values: &HashMap<String, String>) -> Result<String, String> {
    let r = actions::resolve_action(a, &p.path, values)?;
    let key = task_key(&p.path, "action", &a.id);
    manager().run_task(TaskOpts {
        key: key.clone(),
        project: p.name.clone(),
        label: a.label.clone(),
        kind: TaskKind::Action,
        cwd: r.cwd,
        file: r.file,
        args: r.args,
    })?;
    Ok(key)
}

pub fn show(ui: &mut egui::Ui, p: &ProjectInfo, st: &mut ProjectState, sig: &mut Signals) {
    {
        let path = p.path.clone();
        st.scripts.actions.ensure(Duration::from_secs(10), move || actions::load_actions(&path));
    }
    let needs_branches = st.scripts.actions.with(|a| a.map(|a| a.iter().any(|x| x.inputs.iter().any(|i| i.kind == InputType::Branch))).unwrap_or(false));
    if needs_branches {
        st.ensure_branches(p);
    }
    let branch_names: Vec<String> = st.branches.with(|b| b.map(|b| b.iter().filter(|x| !x.remote).map(|x| x.name.clone()).collect()).unwrap_or_default());
    let ss = &mut st.scripts;
    let tasks = manager().tasks(Some(&p.name));
    if ss.selected_task.is_none() {
        ss.selected_task = tasks.first().map(|t| t.key.clone());
    }

    egui::SidePanel::left("scripts-list")
        .resizable(true)
        .default_width(420.0)
        .width_range(300.0..=700.0)
        .frame(egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::same(12)))
        .show_inside(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("scripts-scroll").auto_shrink([false, false]).show(ui, |ui| {
                section_label(ui, "package.json scripts");
                ui.add_space(4.0);
                if p.scripts.is_empty() {
                    ui.label(faint("No package.json scripts."));
                }
                for (name, cmd) in &p.scripts {
                    let key = task_key(&p.path, "script", name);
                    let running = manager().task_view(&key).map(|t| t.status == TaskStatus::Running).unwrap_or(false);
                    let is_dev = p.dev_script.as_ref() == Some(name);
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            // Leave the button its place: a long command is
                            // cut short instead of pushing it off the edge.
                            ui.set_max_width((ui.available_width() - if is_dev { 170.0 } else { 72.0 }).max(120.0));
                            ui.horizontal(|ui| {
                                ui.label(mono(name).strong());
                                if is_dev {
                                    badge(ui, "dev server", ACCENT);
                                }
                            });
                            ui.add(egui::Label::new(mono(cmd).size(11.0).color(MUTED_2)).truncate());
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if is_dev {
                                ui.label(faint("start it from the header"));
                            } else if running {
                                if button(ui, "Stop", Variant::Danger, true).clicked() {
                                    manager().stop(&key);
                                }
                            } else if button(ui, "Run", Variant::Default, true).clicked() {
                                match manager().run_task(TaskOpts {
                                    key: key.clone(),
                                    project: p.name.clone(),
                                    label: name.clone(),
                                    kind: TaskKind::Script,
                                    cwd: p.path.clone(),
                                    file: p.pm().into(),
                                    args: vec!["run".into(), name.clone()],
                                }) {
                                    Ok(()) => ss.selected_task = Some(key.clone()),
                                    Err(e) => sig.error(e),
                                }
                            }
                        });
                    });
                    ui.add_space(4.0);
                }

                ui.add_space(12.0);
                horizontal_rule(ui);
                ui.add_space(8.0);
                actions_section(ui, p, ss, sig, &branch_names);

                ui.add_space(12.0);
                horizontal_rule(ui);
                ui.add_space(8.0);
                section_label(ui, "Runs");
                if tasks.is_empty() {
                    ui.label(faint("Nothing has run yet in this session."));
                }
                for t in &tasks {
                    let sel = ss.selected_task.as_deref() == Some(&t.key);
                    let (resp, _) = row(ui, sel, |ui| {
                        ui.horizontal(|ui| {
                            let (c, pulse) = match t.status {
                                TaskStatus::Running => (AMBER, true),
                                TaskStatus::Succeeded => (ACCENT, false),
                                TaskStatus::Failed => (RED, false),
                            };
                            dot(ui, c, pulse);
                            ui.label(mono(&t.label));
                            badge(ui, &format!("{:?}", t.kind).to_lowercase(), MUTED);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let txt = match t.status {
                                    TaskStatus::Running => format_uptime(t.started_at, now_ms()),
                                    _ => t.ended_at.map(relative_time).unwrap_or_default(),
                                };
                                ui.label(faint(txt));
                                if let (TaskStatus::Failed, Some(code)) = (t.status, t.exit_code) {
                                    ui.label(RichText::new(format!("exit {code}")).size(10.5).color(RED));
                                }
                            });
                        });
                    });
                    if resp.clicked() {
                        ss.selected_task = Some(t.key.clone());
                    }
                }
            });
        });

    egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show_inside(ui, |ui| {
        let Some(key) = ss.selected_task.clone() else {
            empty_state(ui, "Run a script or action to see its output", None);
            return;
        };
        ss.console.sync(Some(&key));
        if let Some(t) = manager().task_view(&key) {
            egui::Frame::new().fill(SURFACE).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(mono(&t.label).strong());
                    let (c, l) = match t.status {
                        TaskStatus::Running => (AMBER, "running"),
                        TaskStatus::Succeeded => (ACCENT, "succeeded"),
                        TaskStatus::Failed => (RED, "failed"),
                    };
                    badge(ui, l, c);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if t.status == TaskStatus::Running && button(ui, "Stop", Variant::Danger, true).clicked() {
                            manager().stop(&key);
                        }
                        if small_button(ui, "Copy").clicked() {
                            ui.ctx().copy_text(ss.console.copy_text());
                        }
                    });
                });
            });
        }
        ss.console.show(ui, "task-console");
    });

    match ss.confirm.show(ui.ctx()) {
        ConfirmResult::Confirmed => {
            if let Some((id, values)) = ss.pending.take() {
                if let Some(a) = ss.actions.with(|a| a.and_then(|a| a.iter().find(|x| x.id == id).cloned())) {
                    match run_action(p, &a, &values) {
                        Ok(k) => ss.selected_task = Some(k),
                        Err(e) => ss.action_error = Some((id, e)),
                    }
                }
            }
        }
        ConfirmResult::Cancelled => ss.pending = None,
        ConfirmResult::None => {}
    }
}

fn actions_section(ui: &mut egui::Ui, p: &ProjectInfo, ss: &mut ScriptsState, _sig: &mut Signals, branches: &[String]) {
    section_label(ui, "Actions");
    let list = ss.actions.get().unwrap_or_default();
    if list.is_empty() {
        ui.label(faint("No declared actions. Add an \"actions\" array to devdeck.json (or a \"devdeck\" key in package.json) to expose parameterised commands here."));
        return;
    }
    for a in &list {
        let key = task_key(&p.path, "action", &a.id);
        let running = manager().task_view(&key).map(|t| t.status == TaskStatus::Running).unwrap_or(false);
        let open = ss.open_action.as_deref() == Some(&a.id);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&a.label).strong().color(if a.danger { RED } else { FG }));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if running {
                        if button(ui, "Stop", Variant::Danger, true).clicked() {
                            manager().stop(&key);
                        }
                    } else if a.inputs.is_empty() && !open {
                        if button(ui, "Run", if a.danger { Variant::Danger } else { Variant::Default }, true).clicked() {
                            submit(p, a, HashMap::new(), ss);
                        }
                    } else if button(ui, if open { "Close" } else { "Configure…" }, Variant::Default, true).clicked() {
                        ss.open_action = if open { None } else { Some(a.id.clone()) };
                    }
                });
            });
            if let Some(d) = &a.description {
                ui.label(muted(d).size(12.0));
            }
            ui.label(mono(format!("{} {}", a.command, a.args.join(" "))).size(10.5).color(MUTED_2));

            if open {
                ui.add_space(6.0);
                let vals = ss.values.entry(a.id.clone()).or_default();
                egui::Grid::new(("action-form", &a.id)).num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    for input in &a.inputs {
                        ui.label(faint(format!("{}{}", input.label, if input.required && input.kind != InputType::Boolean { " *" } else { "" })));
                        let v = vals.entry(input.name.clone()).or_insert_with(|| input.default_value.clone().unwrap_or_default());
                        match input.kind {
                            InputType::String => {
                                ui.add(egui::TextEdit::singleline(v).hint_text(RichText::new(input.placeholder.clone().unwrap_or_default()).color(MUTED_2)).desired_width(220.0));
                            }
                            InputType::Boolean => {
                                let mut b = v == "true";
                                if ui.checkbox(&mut b, input.flag.clone().unwrap_or_default()).changed() {
                                    *v = b.to_string();
                                }
                            }
                            InputType::Select | InputType::Branch => {
                                let opts: Vec<String> = if input.kind == InputType::Select { input.options.clone() } else { branches.to_vec() };
                                egui::ComboBox::from_id_salt(("sel", &a.id, &input.name))
                                    .selected_text(if v.is_empty() { "choose…".to_string() } else { v.clone() })
                                    .width(220.0)
                                    .show_ui(ui, |ui| {
                                        for o in &opts {
                                            ui.selectable_value(v, o.clone(), o);
                                        }
                                    });
                            }
                        }
                        ui.end_row();
                    }
                });
                ui.add_space(4.0);
                if let Some((id, e)) = &ss.action_error {
                    if id == &a.id {
                        error_note(ui, e);
                    }
                }
                let vals = vals.clone();
                if button(ui, "Run", if a.danger { Variant::Danger } else { Variant::Primary }, !running).clicked() {
                    submit(p, a, vals, ss);
                }
            }
        });
        ui.add_space(6.0);
    }
}

fn submit(p: &ProjectInfo, a: &ProjectAction, values: HashMap<String, String>, ss: &mut ScriptsState) {
    // Validate before any confirmation so the dialog never confirms a run
    // that would be refused anyway.
    if let Err(e) = actions::resolve_action(a, &p.path, &values) {
        ss.action_error = Some((a.id.clone(), e));
        ss.open_action = Some(a.id.clone());
        return;
    }
    ss.action_error = None;
    if a.confirm.is_some() || a.danger {
        ss.pending = Some((a.id.clone(), values));
        ss.confirm = Confirm::ask(
            format!("Run {}?", a.label),
            a.confirm.clone().unwrap_or_else(|| "This action is marked as dangerous.".into()),
            "Run",
            a.danger.then(|| a.id.clone()),
            a.danger,
        );
        return;
    }
    match run_action(p, a, &values) {
        Ok(k) => ss.selected_task = Some(k),
        Err(e) => ss.action_error = Some((a.id.clone(), e)),
    }
}
