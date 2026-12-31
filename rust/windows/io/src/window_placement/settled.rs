//! Where a game's windows come to rest once the stream's display is gone. Windows moves them to a monitor of the PC, and some games then pick another one or another size themselves within a few seconds. A window found elsewhere later was moved by somebody at the PC.
use super::{Rect, rect_of};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError, Weak},
    time::Duration,
};
use windows::Win32::{Foundation::*, UI::WindowsAndMessaging::*};

const LOOK_EVERY: Duration = Duration::from_secs(1);
/// The display can take a few seconds to go, and a game to follow.
const LOOKS: u32 = 20;
/// So many looks in a row must find the same.
const CALM: u32 = 3;

type Key = (isize, u32);
type Places = BTreeMap<Key, Place>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Place {
    pub(super) rect: Rect,
    pub(super) minimized: bool,
}

/// Where a window is now, None once it is closed or hidden.
pub(super) fn place((handle, pid): Key) -> Option<Place> {
    let window = HWND(handle as _);
    let mut rect = RECT::default();
    // SAFETY: these queries take plain values and live out-pointers, fail for a closed
    // window and never wait on the game.
    unsafe {
        let mut owner = 0;
        GetWindowThreadProcessId(window, Some(&mut owner));
        if owner != pid || !IsWindowVisible(window).as_bool() {
            return None;
        }
        GetWindowRect(window, &mut rect).ok()?;
        Some(Place {
            rect: rect_of(rect),
            minimized: IsIconic(window).as_bool(),
        })
    }
}

/// Whether nobody moved a window since it came to rest.
pub(super) fn stays_put(resting: Option<&Place>, now: Option<Place>) -> bool {
    resting.is_some() && resting == now.as_ref()
}

/// Looks until the windows rest. `before`: where they stood on the stream's display.
struct Rest {
    before: Places,
    last: Places,
    calm: u32,
}

impl Rest {
    fn new(before: Places) -> Self {
        Self {
            last: before.clone(),
            before,
            calm: 0,
        }
    }

    /// Whether they rest with this look at them.
    fn look(&mut self, now: Places) -> bool {
        // As before: the stream's display is still there.
        self.calm = if now == self.last && now != self.before {
            self.calm + 1
        } else {
            0
        };
        self.last = now;
        self.calm >= CALM
    }
}

#[derive(Default)]
pub(super) struct Settled(Arc<Mutex<Places>>);

impl Settled {
    pub(super) fn places(&self) -> Places {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn watch(&self, windows: &BTreeMap<Key, (Rect, Rect)>) {
        let before = windows
            .iter()
            .map(|(&key, &(rect, _))| {
                let minimized = false;
                (key, Place { rect, minimized })
            })
            .collect();
        let settled = Arc::downgrade(&self.0);
        let watcher = std::thread::Builder::new()
            .name("windows-at-rest".into())
            .spawn(move || rest(&settled, before));
        if let Err(error) = watcher {
            tracing::debug!(%error, "where the game's windows come to rest stays unknown");
        }
    }
}

/// Ends early once nobody asks any more: the stream is back, or the game has ended.
fn rest(settled: &Weak<Mutex<Places>>, before: Places) {
    let keys: Vec<Key> = before.keys().copied().collect();
    let mut rest = Rest::new(before);
    for _ in 0..LOOKS {
        std::thread::sleep(LOOK_EVERY);
        if settled.strong_count() == 0 {
            return;
        }
        let now: Places = crate::input::on_input_desktop(|| {
            keys.iter()
                .filter_map(|&key| Some((key, place(key)?)))
                .collect()
        });
        if rest.look(now) {
            if let Some(settled) = settled.upgrade() {
                *settled.lock().unwrap_or_else(PoisonError::into_inner) = rest.last;
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: i32, width: i32) -> Places {
        let rect = Rect {
            x,
            y: 0,
            width,
            height: 1080,
        };
        let minimized = false;
        BTreeMap::from([((1, 7), Place { rect, minimized })])
    }

    #[test]
    fn a_window_rests_after_windows_and_the_game_have_moved_it() {
        let mut rest = Rest::new(at(0, 2400));
        // The stream's display takes its time.
        for _ in 0..5 {
            assert!(!rest.look(at(0, 2400)));
        }
        // Windows moves it to one monitor, the game goes on to the other.
        assert!(!rest.look(at(0, 1920)));
        assert!(!rest.look(at(0, 1920)));
        assert!(!rest.look(at(1920, 1920)));
        let looks = (1..9).find(|_| rest.look(at(1920, 1920)));
        assert_eq!(looks, Some(CALM));
        assert_eq!(rest.last, at(1920, 1920));
    }

    #[test]
    fn a_window_returns_unless_somebody_moved_it() {
        let resting = at(1920, 1920);
        let resting = resting.values().next();
        let now = |x, width| at(x, width).values().next().copied();
        assert!(stays_put(resting, now(1920, 1920)));
        assert!(!stays_put(resting, now(0, 1920)), "to another monitor");
        assert!(!stays_put(resting, now(1920, 800)), "made smaller");
        let minimized = now(1920, 1920).map(|place| Place {
            minimized: true,
            ..place
        });
        assert!(!stays_put(resting, minimized));
        // Too early a return: where it came to rest is not known.
        assert!(!stays_put(None, now(1920, 1920)));
        assert!(!stays_put(None, None));
    }

    #[test]
    fn a_window_closed_meanwhile_is_not_waited_for() {
        assert_eq!(place((0, 7)), None);
        let mut rest = Rest::new(at(0, 2400));
        let looks = (1..9).find(|_| rest.look(Places::new()));
        assert_eq!(looks, Some(CALM + 1));
    }
}
