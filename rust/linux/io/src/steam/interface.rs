//! Which of its two interfaces Steam shows: Big Picture or the desktop client.
use crate::process::{environment_of, session_processes};
use anyhow::Result;
use butterpollo_session::{
    steam::Process,
    steam_big_picture::entry::{Log, Look, Windows},
};
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::PathBuf};
use x11rb::{
    connection::Connection,
    protocol::xproto::{AtomEnum, ConnectionExt, MapState},
    rust_connection::RustConnection,
};

/// The client's process with its creation time and program.
#[derive(Clone, PartialEq)]
struct Client {
    process: (u32, u64),
    program: PathBuf,
}

#[derive(Default)]
pub struct Interface {
    client: Option<Client>,
    log: Log,
    /// Not yet told to the one who asks.
    cut: bool,
    windows: Windows,
    /// Steam is an X11 program on every desktop. It may run on a display of its own.
    display: Option<RustConnection>,
}

/// `steam` is also the name of the script around the client, and of what it forks.
fn client(processes: &[Process]) -> Option<Client> {
    processes
        .iter()
        .filter(|process| process.name == "steam")
        .filter_map(|process| {
            let program = std::fs::read_link(format!("/proc/{}/exe", process.pid)).ok()?;
            let program = installed(program);
            program.ends_with("steam").then_some(Client {
                process: (process.pid, process.started),
                program,
            })
        })
        .min_by_key(|client| client.process.1)
}

/// Where a program was installed that an update has replaced while it runs.
fn installed(program: PathBuf) -> PathBuf {
    match program.as_os_str().as_bytes().strip_suffix(b" (deleted)") {
        Some(path) => PathBuf::from(OsStr::from_bytes(path)),
        None => program,
    }
}

/// Steam starts every game, its own or not, below a `reaper` that ends with the game's last
/// process. Unlike the ids in Steam's log it is also right for the Flatpak one.
fn plays(processes: &[Process]) -> bool {
    processes.iter().any(|process| {
        process.name == "reaper"
            && std::fs::read(format!("/proc/{}/cmdline", process.pid))
                .is_ok_and(|line| line.split(|b| *b == 0).any(|arg| arg == b"SteamLaunch"))
    })
}

/// Whether `window` is there for the player: shown, or minimised. A closed one is destroyed or
/// withdrawn.
fn shown(x: &RustConnection, window: Option<u64>) -> Result<bool> {
    let Some(window) = window.and_then(|id| u32::try_from(id).ok()) else {
        return Ok(false);
    };
    let state = x.intern_atom(false, b"WM_STATE")?.reply()?.atom;
    let attributes = x.get_window_attributes(window)?;
    let state = x.get_property(false, window, state, AtomEnum::ANY, 0, 1)?;
    x.flush()?;
    let attributes = match attributes.reply() {
        Ok(attributes) => attributes,
        Err(x11rb::errors::ReplyError::X11Error(_)) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let managed = state
        .reply()
        .ok()
        .and_then(|state| state.value32()?.next())
        .is_some_and(|state| state != 0);
    Ok(attributes.map_state == MapState::VIEWABLE || managed)
}

impl Interface {
    /// What Steam shows now, looked for among `ours` where the app's processes are known. None
    /// while the desktop does not say.
    pub fn look(&mut self, ours: Option<&crate::process::Group>) -> Option<Look> {
        let mut processes = session_processes().ok()?;
        if let Some(group) = ours {
            let members = group.members_in(&processes);
            processes.retain(|process| members.contains(&process.pid));
        }
        let now = client(&processes);
        if now != self.client {
            self.display = None;
            self.client = now;
        }
        let Some(Client { process, program }) = &self.client else {
            return Some(Look {
                game: plays(&processes),
                ..Look::default()
            });
        };
        // <Steam>/ubuntu12_32/steam. The Flatpak one names a path of its sandbox.
        let logs = program
            .ancestors()
            .nth(2)
            .map(|root| root.join("logs"))
            .filter(|logs| logs.is_dir())
            .or_else(|| {
                let written = |logs: &PathBuf| logs.join("webhelper.txt").metadata()?.modified();
                let logs = super::roots().into_iter().map(|root| root.join("logs"));
                logs.max_by_key(|logs| written(logs).ok())
            })?;
        // Another Steam's log shows as cut.
        let news = self.log.next("webhelper", |name| {
            std::fs::File::open(logs.join(name)).ok()
        })?;
        self.cut |= news.cut;
        self.windows.read(&news);
        if self.display.is_none() {
            self.display = [
                environment_of(process.0, "DISPLAY"),
                std::env::var("DISPLAY").ok(),
            ]
            .iter()
            .flatten()
            .find_map(|display| Some(x11rb::connect(Some(display)).ok()?.0));
        }
        let x = self.display.as_ref()?;
        let shown = |window| shown(x, window);
        let look = shown(self.windows.big_picture)
            .and_then(|big_picture| Ok((big_picture, shown(self.windows.desktop)?)));
        let Ok((big_picture, desktop)) = look else {
            self.display = None;
            return None;
        };
        Some(Look {
            client: Some(*process),
            big_picture,
            desktop,
            game: plays(&processes),
            cut: std::mem::take(&mut self.cut),
        })
    }
}

#[test]
fn a_steam_that_was_replaced_while_it_runs_is_still_steam() {
    let program = installed("/home/me/.local/share/Steam/ubuntu12_32/steam (deleted)".into());
    assert!(program.ends_with("steam"));
    assert_eq!(installed(program.clone()), program);
}
