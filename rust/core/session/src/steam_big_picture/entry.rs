//! The library's Steam Big Picture entry ends when the player closes Big Picture.
//!
//! Steam itself keeps running, so its process says nothing. Its interface does: Steam writes
//! every window it opens to `logs/webhelper.txt`, under a name that is the same in every
//! language (`SP BPM_uid0` is Big Picture, `SP Desktop_uid0` the desktop client), with the
//! window's handle. It writes nothing when a window goes, so the host asks the desktop whether
//! that handle still is one. A window behind a game or minimised still exists. MoonDeck Buddy
//! tells the two interfaces apart by the same names (see NOTICE).
use super::command;
use crate::{state::App, steam::Process};
use std::time::{Duration, Instant};

/// How long Big Picture stays away before it counts as closed, once Steam's desktop window is
/// there instead.
const CLOSED: Duration = Duration::from_secs(3);
/// The same with neither window: Steam went to the tray, or quits, or restarts for an update.
const AWAY: Duration = Duration::from_secs(20);

/// Whether the entry only opens Big Picture, in a Steam that is none of the app's own processes.
/// Ending any other entry would close Steam with it.
pub fn only_opens(app: &App) -> bool {
    let mut detached = app
        .extra
        .get("detached")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .filter(|command| !command.trim().is_empty())
        .peekable();
    app.cmd.trim().is_empty() && detached.peek().is_some() && detached.all(command::opens)
}

/// The handles of the newest window of each interface, as Steam's log names them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Windows {
    pub big_picture: Option<u64>,
    pub desktop: Option<u64>,
}
impl Windows {
    /// Takes the next lines of `webhelper.txt`.
    pub fn read(&mut self, log: &str) {
        for line in log.lines() {
            // [2026-12-11 13:55:28] SP BPM_uid0: Created window: size: 1280,800 ... window: 0x2068A
            let Some((name, created)) = line.split_once(": Created window: ") else {
                continue;
            };
            let Some(handle) = created
                .rsplit_once(" window: ")
                .and_then(|(_, h)| u64::from_str_radix(h.trim().trim_start_matches("0x"), 16).ok())
                .filter(|handle| *handle != 0)
            else {
                continue;
            };
            // A handle comes back for another window, on X11 already at Steam's next start.
            for slot in [&mut self.big_picture, &mut self.desktop] {
                slot.take_if(|old| *old == handle);
            }
            if name.contains("] SP BPM_uid") {
                self.big_picture = Some(handle);
            } else if name.contains("] SP Desktop_uid") {
                self.desktop = Some(handle);
            }
        }
    }
}

/// Reads on in a log that Steam appends to, and renames to `….previous.txt` when it is full.
#[derive(Debug, Default)]
pub struct Log(u64);
impl Log {
    /// The whole lines written to `name` since the last call. `open` opens a log by its name.
    pub fn next(&mut self, name: &str, open: impl Fn(&str) -> Option<std::fs::File>) -> String {
        let mut text = Vec::new();
        let Some(file) = open(&format!("{name}.txt")) else {
            return String::new();
        };
        if file.metadata().is_ok_and(|meta| meta.len() < self.0) {
            if let Some(full) = open(&format!("{name}.previous.txt")) {
                self.append(full, &mut text);
            }
            self.0 = 0;
        }
        self.append(file, &mut text);
        String::from_utf8_lossy(&text).into_owned()
    }
    fn append(&mut self, mut file: std::fs::File, text: &mut Vec<u8>) {
        use std::io::{Read, Seek, SeekFrom};
        // Steam starts a new file at 8 MB.
        const LIMIT: u64 = 32 << 20;
        let had = text.len();
        if file.seek(SeekFrom::Start(self.0)).is_err()
            || file.take(LIMIT).read_to_end(text).is_err()
        {
            text.truncate(had);
            return;
        }
        // The rest of a line that is being written comes with the next call.
        let whole = text[had..].iter().rposition(|b| *b == b'\n');
        text.truncate(had + whole.map_or(0, |end| end + 1));
        self.0 += (text.len() - had) as u64;
    }
}

/// The processes Steam counts as a running game, from `logs/gameprocess_log.txt`: its own
/// answer, also for games that are not Steam's.
#[derive(Clone, Debug, Default)]
pub struct Games(std::collections::BTreeMap<u32, String>);
impl Games {
    pub fn read(&mut self, log: &str) {
        for line in log.lines() {
            let number = |after: &str| -> Option<u32> {
                let (_, rest) = line.split_once(after)?;
                let end = rest
                    .find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(rest.len());
                rest[..end].parse().ok()
            };
            // AppID 570 adding PID 21732 as a tracked process ""E:\...\game.exe" -novid"
            if let Some(pid) = number(" adding PID ") {
                self.0.insert(pid, line.to_ascii_lowercase());
            } else if (line.contains(" no longer ") || line.contains(" going away"))
                && let Some(pid) = number(" PID ")
            {
                self.0.remove(&pid);
            }
        }
    }
    /// Whether one of them still runs. After a crash Steam never takes its games off the list,
    /// so the id must still belong to the program the line names.
    pub fn running(&self, processes: &[Process]) -> bool {
        processes.iter().any(|process| {
            self.0
                .get(&process.pid)
                .is_some_and(|line| line.contains(&process.name.to_ascii_lowercase()))
        })
    }
}

/// Steam at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    /// The client's process and its creation time.
    pub client: Option<(u32, u64)>,
    pub big_picture: bool,
    pub desktop: bool,
    /// A game runs that Steam started.
    pub game: bool,
}

/// Whether the player is done with Big Picture.
#[derive(Clone, Copy, Debug, Default)]
pub struct Watch {
    /// The client that showed Big Picture last. Nothing ends before it was seen.
    seen: Option<(u32, u64)>,
    away: Option<Instant>,
}
impl Watch {
    /// Whether Big Picture was closed for good, as far as `look` tells at `now`.
    pub fn closed(&mut self, now: Instant, look: Look) -> bool {
        if look.big_picture {
            self.seen = look.client.or(self.seen);
        }
        let Some(seen) = self.seen else {
            return false;
        };
        // An updated client that has no window yet still starts: it may bring Big Picture back.
        let starting = !look.desktop && look.client.is_some_and(|client| client != seen);
        if look.big_picture || look.game || starting {
            self.away = None;
            return false;
        }
        let patience = if look.desktop && look.client.is_some() {
            CLOSED
        } else {
            AWAY
        };
        now.saturating_duration_since(*self.away.get_or_insert(now)) >= patience
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CLIENT: Option<(u32, u64)> = Some((10, 100));

    /// Feeds one look a second and says after how many the entry ended.
    fn ends(looks: &[(u64, Look)]) -> Option<u64> {
        let start = Instant::now();
        let mut watch = Watch::default();
        let mut second = 0;
        for &(seconds, look) in looks {
            for _ in 0..seconds {
                if watch.closed(start + Duration::from_secs(second), look) {
                    return Some(second);
                }
                second += 1;
            }
        }
        None
    }
    fn open() -> Look {
        Look {
            client: CLIENT,
            big_picture: true,
            ..Look::default()
        }
    }
    fn desktop() -> Look {
        Look {
            client: CLIENT,
            desktop: true,
            ..Look::default()
        }
    }

    #[test]
    fn closing_big_picture_ends_the_entry_and_only_after_it_was_open() {
        assert_eq!(ends(&[(5, open()), (60, desktop())]), Some(8));
        // Steam still opens, or the player signs in first.
        assert_eq!(ends(&[(600, desktop())]), None);
        assert_eq!(ends(&[(600, Look::default())]), None);
        // A glitch of the window list is no close.
        assert_eq!(ends(&[(5, open()), (2, desktop()), (600, open())]), None);
    }

    #[test]
    fn a_game_keeps_the_stream_until_it_ends_too() {
        let game = Look {
            game: true,
            ..desktop()
        };
        assert_eq!(ends(&[(5, open()), (3600, game)]), None);
        assert_eq!(
            ends(&[(5, open()), (3600, game), (60, desktop())]),
            Some(3608)
        );
    }

    #[test]
    fn a_steam_that_updates_itself_may_come_back_with_big_picture() {
        let gone = Look::default();
        let starting = Look {
            client: Some((20, 200)),
            ..Look::default()
        };
        let back = Look {
            big_picture: true,
            ..starting
        };
        let on_the_desktop = Look {
            desktop: true,
            ..starting
        };
        // Its windows go first, then the client, and the next one takes its time.
        assert_eq!(
            ends(&[(5, open()), (8, gone), (300, starting), (600, back)]),
            None
        );
        assert_eq!(
            ends(&[
                (5, open()),
                (8, gone),
                (300, starting),
                (60, on_the_desktop)
            ]),
            Some(316)
        );
        // Steam was quit from Big Picture's own menu, or stays in the tray without a window.
        assert_eq!(ends(&[(5, open()), (60, gone)]), Some(25));
        let tray = Look {
            client: CLIENT,
            ..Look::default()
        };
        assert_eq!(ends(&[(5, open()), (60, tray)]), Some(25));
    }

    #[test]
    fn the_newest_window_of_each_interface_is_read_from_steams_log() {
        let mut windows = Windows::default();
        windows.read(
            "[2026-12-11 13:50:00] SP Desktop_uid0: Created window: size: 1010,600 pos: 1,2 mode: System window: 00000000006E0AFE\r\n\
             [2026-12-11 13:55:28] SP Shared JS Context-'SharedJSCo': CreatingPopup name:SP BPM_uid0 browser:65536\r\n\
             [2026-12-11 13:55:28] SP BPM_uid0: Created window: size: 1280,800 pos: 3,4 mode: System window: 000000000002068A\r\n\
             [2026-12-11 13:55:28] SP BPM_uid0-'Big-Pictur': WasHidden 0: (0, 0) 1280x800\r\n\
             [2026-12-11 13:55:29] contextmenu_14_uid0: Created window: size: 2,1 pos: 5,6 mode: System window: 00000000000A0578\r\n",
        );
        assert_eq!(windows.big_picture, Some(0x2068a));
        assert_eq!(windows.desktop, Some(0x6e_0afe));
        // On Linux it is an X window. The sign-in window is neither interface.
        windows.read(
            "[2026-12-31 04:14:00] SP BPM_uid0: Created window: size: 1280,800 pos: 3,4 mode: OpenGL window: 0x1c00013\n\
             [2026-12-31 04:14:00] SP DesktopLoginWindow_uid0: Created window: size: 7,8 pos: 3,4 mode: OpenGL window: 0x1c00099\n",
        );
        assert_eq!(windows.big_picture, Some(0x1c0_0013));
        assert_eq!(windows.desktop, Some(0x6e_0afe));
        // After a restart the same id may belong to a menu.
        windows.read("[2026-12-31 05:00:00] contextmenu_1_uid0: Created window: size: 2,1 pos: 5,6 mode: OpenGL window: 0x1c00013\n");
        assert_eq!(windows.big_picture, None);
    }

    #[test]
    fn a_log_is_read_on_in_whole_lines_also_after_steam_renamed_it() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        let open = |name: &str| std::fs::File::open(folder.path().join(name)).ok();
        let mut log = Log::default();
        assert_eq!(log.next("webhelper", open), "");
        std::fs::write(path("webhelper.txt"), "one\ntw").unwrap();
        assert_eq!(log.next("webhelper", open), "one\n");
        assert_eq!(log.next("webhelper", open), "");
        std::fs::write(path("webhelper.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::rename(path("webhelper.txt"), path("webhelper.previous.txt")).unwrap();
        std::fs::write(path("webhelper.txt"), "4\n").unwrap();
        assert_eq!(log.next("webhelper", open), "two\nthree\n4\n");
        assert_eq!(log.next("webhelper", open), "");
    }

    #[test]
    fn steams_games_run_as_long_as_one_of_their_programs() {
        let process = |pid, name: &str| Process {
            pid,
            parent: 10,
            started: 1,
            name: name.into(),
        };
        let mut games = Games::default();
        games.read(
            "[2026-12-21 10:36:45] AppID 1142710 adding PID 15528 as a tracked process \"\"E:\\steam\\WARHAMMER\\twmm.exe\"\"\n\
             [2026-12-21 10:37:52] AppID 1142710 adding PID 18916 as a tracked process \"\"E:\\steam\\WARHAMMER\\Warhammer3.exe\" used_mods.txt ;\"\n\
             [2026-12-21 10:38:00] AppID 1142710 no longer tracking PID 15528, exit code 0\n",
        );
        assert!(games.running(&[process(18916, "Warhammer3.exe")]));
        assert!(!games.running(&[process(15528, "twmm.exe")]));
        // The id went to another program after Steam had crashed.
        assert!(!games.running(&[process(18916, "chrome.exe")]));
        games.read("[2026-12-21 16:37:49] Game 1142710 going away, PID 18916\n");
        assert!(!games.running(&[process(18916, "Warhammer3.exe")]));
    }

    #[test]
    fn only_an_entry_whose_steam_is_not_its_own_process_is_watched() {
        let app = |cmd: &str, detached: serde_json::Value| -> App {
            serde_json::from_value(json!({"name":"Steam", "cmd":cmd, "detached":detached})).unwrap()
        };
        assert!(only_opens(&app("", json!(["steam://open/bigpicture"]))));
        assert!(only_opens(&app(
            "",
            json!([r"C:\Steam\steam.exe -gamepadui", ""])
        )));
        // Ending these would close Steam, or a program next to it.
        assert!(!only_opens(&app(
            r"C:\Steam\steam.exe -bigpicture",
            json!([])
        )));
        assert!(!only_opens(&app(
            "",
            json!(["steam://open/bigpicture", "tool.exe"])
        )));
        assert!(!only_opens(&app(
            "",
            json!([r#"cmd /c start "" steam://open/bigpicture && start "" tool.exe"#])
        )));
        assert!(!only_opens(&app("", json!(["launcher.exe -bigpicture"]))));
        assert!(!only_opens(&app("", json!(["steam://rungameid/570"]))));
        assert!(!only_opens(&app("", json!([]))));
    }
}
