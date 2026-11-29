//! A walk through the app's screens that saves each one as a PNG, for looking
//! at the design without a person at the window. Off unless `DEVDECK_SHOTS`
//! names a folder. The frames come from the app's own framebuffer, so no
//! screen-recording permission is involved.
//!
//!   DEVDECK_SHOTS=/tmp/shots [DEVDECK_SHOT_PROJECT=name] devdeck

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;

use super::Tab;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Screen {
    Home,
    Tab(Tab),
    /// The Agents tab with its newest run open.
    AgentsRun,
    Runs,
    /// The Runs hub with its newest run open.
    RunsRun,
    Graph,
    Memory,
    /// The Agents tab with the composer's setup block unfolded.
    AgentsSetup,
    /// The full Agent setup dialog.
    AgentsSetupDialog,
    /// The ⌘K switcher over the Overview tab.
    Palette,
}

impl Screen {
    fn file(self) -> String {
        match self {
            Screen::Home => "home".into(),
            Screen::Tab(t) => format!("tab-{t:?}").to_lowercase(),
            Screen::AgentsRun => "agents-run".into(),
            Screen::Runs => "runs".into(),
            Screen::RunsRun => "runs-run".into(),
            Screen::Graph => "graph".into(),
            Screen::Memory => "memory".into(),
            Screen::AgentsSetup => "agents-setup".into(),
            Screen::AgentsSetupDialog => "agents-setup-dialog".into(),
            Screen::Palette => "palette".into(),
        }
    }
}

const WALK: [Screen; 16] = [
    Screen::Home,
    Screen::Tab(Tab::Overview),
    Screen::Tab(Tab::Changes),
    Screen::Tab(Tab::Branches),
    Screen::Tab(Tab::Prs),
    Screen::Tab(Tab::Scripts),
    Screen::Tab(Tab::Design),
    Screen::Tab(Tab::Agents),
    Screen::AgentsSetup,
    Screen::AgentsSetupDialog,
    Screen::AgentsRun,
    Screen::Runs,
    Screen::RunsRun,
    Screen::Graph,
    Screen::Memory,
    Screen::Palette,
];

/// Long enough for a screen's background loads (git, gh, history) to land.
const SETTLE: Duration = Duration::from_millis(2600);

pub struct Shots {
    dir: PathBuf,
    pub project: Option<String>,
    at: usize,
    since: Instant,
    asked: bool,
    /// The screen was just entered and the app has not been told yet.
    fresh: bool,
}

impl Shots {
    pub fn from_env() -> Option<Self> {
        let dir = PathBuf::from(std::env::var("DEVDECK_SHOTS").ok().filter(|d| !d.is_empty())?);
        std::fs::create_dir_all(&dir).ok()?;
        // DEVDECK_SHOT_APPROVAL=project shows a sample request in the walk.
        if let Ok(project) = std::env::var("DEVDECK_SHOT_APPROVAL") {
            crate::agents::approvals::preview(crate::agents::approvals::Pending {
                id: 0,
                run: "preview".into(),
                project,
                tool: "Bash".into(),
                command: Some("npx vitest run src/batches".into()),
                detail: Some("Run the batch tests".into()),
                suggestion: "Bash(npx vitest:*)".into(),
                asked_at: crate::util::now_ms(),
            });
        }
        Some(Self { dir, project: std::env::var("DEVDECK_SHOT_PROJECT").ok(), at: 0, since: Instant::now(), asked: false, fresh: true })
    }

    /// The screen to show now, once, when it is first reached.
    pub fn enter(&mut self) -> Option<Screen> {
        if !self.fresh {
            return None;
        }
        self.fresh = false;
        WALK.get(self.at).copied()
    }

    /// Ask for the frame once the screen has settled, save it when it comes
    /// back, and move on. Closes the window after the last one.
    pub fn drive(&mut self, ctx: &egui::Context) {
        let Some(screen) = WALK.get(self.at).copied() else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        };
        ctx.request_repaint_after(Duration::from_millis(100));
        let image = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(img) = image {
            let path = self.dir.join(format!("{:02}-{}.png", self.at, screen.file()));
            let [w, h] = img.size;
            if let Err(e) = image::save_buffer(&path, img.as_raw(), w as u32, h as u32, image::ColorType::Rgba8) {
                eprintln!("devdeck: could not save {}: {e}", path.display());
            }
            self.at += 1;
            self.since = Instant::now();
            self.asked = false;
            self.fresh = true;
            return;
        }
        if !self.asked && self.since.elapsed() >= SETTLE {
            self.asked = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
    }
}
