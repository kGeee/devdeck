//! Services a release bundle ships and runs for itself: the agent-log
//! explorer (Next.js, :3030) and clawd (task workers, :8787).
//!
//! They live in `DevDeck.app/Contents/Resources/{explorer,clawd}` and run on
//! the bundled Node, tracked by the process manager like dev servers, so
//! quitting DevDeck stops them. From a plain `cargo run` build there is
//! nothing bundled and the user keeps running their own checkouts.

use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use crate::procman::{manager, LogLine, ProcessState, SERVICE_KEY_PREFIX};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sidecar {
    Explorer,
    Clawd,
}

pub const ALL: [Sidecar; 2] = [Sidecar::Explorer, Sidecar::Clawd];

impl Sidecar {
    pub fn name(self) -> &'static str {
        match self {
            Self::Explorer => "explorer",
            Self::Clawd => "clawd",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Explorer => "Memory explorer",
            Self::Clawd => "clawd workers",
        }
    }

    fn key(self) -> String {
        format!("{SERVICE_KEY_PREFIX}{}", self.name())
    }

    fn url(self) -> String {
        match self {
            Self::Explorer => crate::agentlog::explorer_url(),
            Self::Clawd => crate::agentlog::clawd_url(),
        }
    }

    pub fn port(self) -> u16 {
        port_of(&self.url()).unwrap_or(match self {
            Self::Explorer => 3030,
            Self::Clawd => 8787,
        })
    }

    /// Bundled install directory, if this build ships one.
    pub fn dir(self) -> Option<PathBuf> {
        let d = crate::config::bundle_resources()?.join(self.name());
        d.is_dir().then_some(d)
    }

    fn argv(self) -> Vec<String> {
        match self {
            Self::Explorer => vec![
                "node_modules/next/dist/bin/next".into(),
                "start".into(),
                "-p".into(),
                self.port().to_string(),
                "-H".into(),
                "127.0.0.1".into(),
            ],
            Self::Clawd => vec!["server.js".into()],
        }
    }

    /// The pipeline's env, then `~/.devdeck/<name>.env` on top for anything
    /// specific to this service.
    fn env(self) -> Vec<(String, String)> {
        let mut vars = crate::agentlog::env_vars();
        let extra = crate::config::data_dir().join(format!("{}.env", self.name()));
        if let Ok(t) = std::fs::read_to_string(extra) {
            for line in t.lines() {
                let line = line.trim();
                if line.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    vars.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
        }
        let mut out: Vec<(String, String)> = vars.into_iter().collect();
        out.push(("NODE_ENV".into(), "production".into()));
        if self == Self::Explorer {
            out.push(("PORT".into(), self.port().to_string()));
        }
        out
    }
}

fn port_of(url: &str) -> Option<u16> {
    let after_scheme = url.split("://").nth(1).unwrap_or(url);
    let host_port = after_scheme.split('/').next()?;
    host_port.rsplit_once(':')?.1.parse().ok()
}

/// Something is already listening on the port (ours or a checkout the user
/// started by hand).
pub fn port_busy(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

pub fn bundled() -> bool {
    ALL.iter().any(|s| s.dir().is_some())
}

pub fn state(s: Sidecar) -> ProcessState {
    manager().state(&s.key())
}

pub fn managed(s: Sidecar) -> bool {
    state(s).pid.is_some()
}

pub fn logs(s: Sidecar) -> Vec<LogLine> {
    manager().logs_since(&s.key(), None)
}

pub fn start(s: Sidecar) -> Result<(), String> {
    let dir = s.dir().ok_or_else(|| format!("This build does not bundle {}", s.name()))?;
    if managed(s) {
        return Ok(());
    }
    if port_busy(s.port()) {
        return Err(format!("Port {} is already in use — {} is probably running outside DevDeck", s.port(), s.name()));
    }
    let node = crate::config::node_bin();
    manager().start_service(&s.key(), s.name(), &node, &s.argv(), &dir.to_string_lossy(), &s.env());
    Ok(())
}

pub fn stop(s: Sidecar) {
    manager().stop(&s.key());
}

/// Start every bundled service whose port is free. Skipped entirely with
/// DEVDECK_SIDECARS=0. Runs off the UI thread.
pub fn autostart() {
    if std::env::var("DEVDECK_SIDECARS").map(|v| v == "0").unwrap_or(false) {
        return;
    }
    for s in ALL {
        if s.dir().is_some() && !port_busy(s.port()) {
            let _ = start(s);
        }
    }
}

/// What to tell the user when a probe finds the service down.
pub fn down_hint(s: Sidecar) -> String {
    if s.dir().is_some() {
        return format!("Not running — start it under Services below (port {})", s.port());
    }
    match s {
        Sidecar::Explorer => "Not running — `npm run dev` in ~/dev/agent-log-db/web".into(),
        Sidecar::Clawd => "Not running — `npm start` in ~/dev/clawd".into(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ports_from_urls() {
        assert_eq!(super::port_of("http://localhost:3030"), Some(3030));
        assert_eq!(super::port_of("http://127.0.0.1:8787/api"), Some(8787));
        assert_eq!(super::port_of("https://example.com/x"), None);
    }
}
