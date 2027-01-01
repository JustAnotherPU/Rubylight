//! What the watcher has to know of a program: whether its text may be read, whether it is a
//! browser, and how many watchers had it describe its pages.
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Terminals: what one shows is a text area like any other, and its output (keys, a printed
/// `.env`) must never become the text around the cursor. Linux has the same rule.
const TERMINALS: [&str; 8] = [
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "net.kovidgoyal.kitty",
    "com.github.wez.wezterm",
    "org.alacritty",
    "io.alacritty",
    "dev.warp",
];

/// Whether the text of the program with this bundle id may be read: never a terminal's, nor that
/// of a program that cannot be told from one. Previews have a longer id (`dev.warp.Warp-Preview`).
pub(super) fn readable(bundle: Option<&str>) -> bool {
    bundle.is_some_and(|bundle| {
        !TERMINALS.iter().any(|terminal| {
            bundle
                .get(..terminal.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(terminal))
                && matches!(
                    bundle.as_bytes().get(terminal.len()),
                    None | Some(b'.' | b'-')
                )
        })
    })
}

/// The application (`Chrome.app`) that `program` is in.
pub(super) fn application(program: &Path) -> Option<PathBuf> {
    program
        .ancestors()
        .find(|folder| folder.extension().is_some_and(|kind| kind == "app"))
        .map(Path::to_owned)
}

/// Whether the application is a Chromium browser or made with Electron: both keep these pictures
/// in a framework. So do games and launchers that only embed a browser, which are left alone.
pub(super) fn chromium(application: &Path) -> bool {
    std::fs::read_dir(application.join("Contents/Frameworks")).is_ok_and(|frameworks| {
        frameworks.flatten().any(|framework| {
            framework.file_name() != "Chromium Embedded Framework.framework"
                && framework
                    .path()
                    .join("Resources/chrome_100_percent.pak")
                    .exists()
        })
    })
}

/// Whether the bundle id is Firefox's, in any of its editions. It describes its pages for the same
/// request as Chromium.
pub(super) fn firefox(bundle: &str) -> bool {
    bundle.starts_with("org.mozilla.firefox") || bundle == "org.mozilla.nightly"
}

/// A program is asked again after this long. Chrome waits two seconds after each request.
const AGAIN: Duration = Duration::from_secs(5);

/// The programs asked to describe their pages. All watchers share one: a program has a single
/// switch, and off is off for everybody.
pub(super) struct Asked(Vec<Program>);

struct Program {
    pid: i32,
    watchers: usize,
    at: Option<Instant>,
    /// Switched on here, not by somebody else such as a screen reader.
    ours: bool,
}

impl Asked {
    pub(super) const fn new() -> Self {
        Self(Vec::new())
    }

    /// A watcher found no focus in the program `pid`; `joins` the first time. Asked again after
    /// [`AGAIN`], as a screen reader that stops takes the pages from everybody.
    pub(super) fn ask(
        &mut self,
        pid: i32,
        joins: bool,
        now: Instant,
        is_on: impl FnOnce() -> bool,
        switch_on: impl FnOnce(),
    ) {
        let index = self.0.iter().position(|program| program.pid == pid);
        let index = index.unwrap_or_else(|| {
            self.0.push(Program {
                pid,
                watchers: 0,
                at: None,
                ours: false,
            });
            self.0.len() - 1
        });
        let program = &mut self.0[index];
        program.watchers += usize::from(joins);
        if program
            .at
            .is_some_and(|at| now.saturating_duration_since(at) < AGAIN)
        {
            return;
        }
        program.at = Some(now);
        if program.ours || !is_on() {
            program.ours = true;
            switch_on();
        }
    }

    /// A watcher that joined ends. Only the last one takes back what was switched on here.
    pub(super) fn leave(&mut self, pid: i32, switch_off: impl FnOnce()) {
        let Some(index) = self.0.iter().position(|program| program.pid == pid) else {
            return;
        };
        self.0[index].watchers -= 1;
        if self.0[index].watchers == 0 && self.0.swap_remove(index).ours {
            switch_off();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_terminal_is_never_read_and_neither_is_an_unknown_program() {
        for terminal in TERMINALS {
            assert!(!readable(Some(terminal)), "{terminal}");
        }
        for terminal in ["dev.warp.Warp-Stable", "com.mitchellh.ghostty.debug"] {
            assert!(!readable(Some(terminal)), "{terminal}");
        }
        assert!(!readable(None));
        for other in ["com.apple.Notes", "com.apple.TerminalNotes", "dev", ""] {
            assert!(readable(Some(other)), "{other}");
        }
    }

    #[test]
    fn only_browsers_and_electron_programs_are_asked_for_pages() {
        let root = tempfile::tempdir().unwrap();
        for (name, framework, asked) in [
            ("Chrome", Some("Google Chrome Framework.framework"), true),
            ("Editor", Some("Electron Framework.framework"), true),
            (
                "Launcher",
                Some("Chromium Embedded Framework.framework"),
                false,
            ),
            ("Game", None, false),
        ] {
            let app = root.path().join(format!("{name}.app"));
            let frameworks = app.join("Contents/Frameworks");
            std::fs::create_dir_all(frameworks.join("Other.framework/Resources")).unwrap();
            if let Some(framework) = framework {
                let resources = frameworks.join(framework).join("Resources");
                std::fs::create_dir_all(&resources).unwrap();
                std::fs::write(resources.join("chrome_100_percent.pak"), "").unwrap();
            }
            let program = app.join("Contents/MacOS").join(name);
            assert_eq!(application(&program).as_deref(), Some(app.as_path()));
            assert_eq!(chromium(&app), asked, "{name}");
        }
        for edition in ["firefox", "firefoxdeveloperedition", "nightly"] {
            assert!(firefox(&format!("org.mozilla.{edition}")), "{edition}");
        }
        assert!(!firefox("org.mozilla.thunderbird") && !firefox("com.apple.Safari"));
        assert_eq!(application(Path::new("/usr/bin/true")), None);
    }

    #[test]
    fn only_the_last_watcher_takes_the_pages_back() {
        let (on, now) = (Cell::new(false), Instant::now());
        let mut asked = Asked::new();
        asked.ask(1, true, now, || on.get(), || on.set(true));
        asked.ask(1, true, now, || on.get(), || on.set(true));
        asked.leave(1, || on.set(false));
        assert!(on.get());
        asked.leave(1, || on.set(false));
        assert!(!on.get());
    }

    #[test]
    fn a_program_that_tells_of_no_focus_again_is_asked_again_after_a_pause() {
        let (times, now) = (Cell::new(0), Instant::now());
        let mut asked = Asked::new();
        let mut ask = |joins, now| {
            asked.ask(1, joins, now, || false, || times.set(times.get() + 1));
        };
        ask(true, now);
        ask(false, now + AGAIN / 2);
        assert_eq!(times.get(), 1);
        ask(false, now + AGAIN);
        assert_eq!(times.get(), 2);
    }

    #[test]
    fn what_a_screen_reader_switched_on_stays_on() {
        let mut asked = Asked::new();
        let now = Instant::now();
        asked.ask(1, true, now, || true, || panic!("it was on"));
        asked.leave(1, || panic!("it is not ours"));
    }
}
