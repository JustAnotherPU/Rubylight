//! Tells the input Rubylight sends of its own accord (the launch's wake of the display, Ctrl on the lock screen, the key that brings a window to the front) from a person at the PC. To Windows both are the last input.
use super::last_input_tick;
use std::sync::{Mutex, PoisonError};
use windows::Win32::System::SystemInformation::GetTickCount;

/// How far Windows' time of an input may be off the time it was sent.
const SLACK_MS: u32 = 100;

/// The inputs of our own since somebody last used the PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OwnInput {
    /// The last input before the first of them.
    before: u32,
    /// The span in which Windows may date the last of them.
    from: u32,
    span: u32,
}

static OWN: Mutex<Option<OwnInput>> = Mutex::new(None);

impl OwnInput {
    fn next(earlier: Option<Self>, last_input: u32, sent: u32, done: u32) -> Self {
        Self {
            before: by_a_person(last_input, earlier),
            from: sent.wrapping_sub(SLACK_MS),
            span: done.wrapping_sub(sent).saturating_add(2 * SLACK_MS),
        }
    }

    fn made(&self, input: u32) -> bool {
        input.wrapping_sub(self.from) <= self.span
    }
}

/// Sends input that says nothing about a person at the PC. `sent`: whether Windows took it.
pub(crate) fn own_input<T>(send: impl FnOnce() -> T, sent: impl FnOnce(&T) -> bool) -> T {
    let last_input = last_input_tick();
    // SAFETY: only reads the clock.
    let clock = || unsafe { GetTickCount() };
    let start = clock();
    let result = send();
    let done = clock();
    if let (Ok(last_input), true) = (last_input, sent(&result)) {
        let mut own = OWN.lock().unwrap_or_else(PoisonError::into_inner);
        *own = Some(OwnInput::next(*own, last_input, start, done));
        butterpollo_input_policy::local_use::sent();
    }
    result
}

/// When a person last used the PC. An input of our own counts as the last one before it, so
/// that what is noted now still holds after the next of them.
pub(crate) fn last_person_tick() -> anyhow::Result<u32> {
    let own = *OWN.lock().unwrap_or_else(PoisonError::into_inner);
    last_input_tick().map(|last_input| by_a_person(last_input, own))
}

/// Whether nobody used the PC since [`last_person_tick`] was `saved`. A key in the same moment
/// as an input of our own goes unnoticed: that is rarer than a game that stays off the stream.
pub(crate) fn unchanged_since(saved: u32) -> bool {
    last_person_tick().is_ok_and(|now| now == saved)
}

fn by_a_person(last_input: u32, own: Option<OwnInput>) -> u32 {
    own.filter(|own| own.made(last_input))
        .map_or(last_input, |own| own.before)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAVED: u32 = 11;

    fn unchanged(saved: u32, now: u32, own: Option<OwnInput>) -> bool {
        by_a_person(now, own) == saved
    }

    #[test]
    fn a_wake_of_our_own_is_nobody_at_the_pc_and_a_key_is() {
        assert!(unchanged(SAVED, SAVED, None));
        assert!(!unchanged(SAVED, SAVED + 1, None));

        let wake = Some(OwnInput::next(None, SAVED, 90_000, 90_010));
        for now in [90_000 - SLACK_MS, 90_000, 90_010 + SLACK_MS] {
            assert!(unchanged(SAVED, now, wake), "{now}");
        }
        assert!(!unchanged(SAVED, 90_011 + SLACK_MS, wake), "a key after it");
        assert!(!unchanged(SAVED - 1, 90_000, wake), "a key before it");
    }

    #[test]
    fn the_wake_and_ctrl_on_the_lock_screen_are_still_nobody() {
        let wake = Some(OwnInput::next(None, SAVED, 90_000, 90_000));
        let ctrl = Some(OwnInput::next(wake, 90_016, 95_000, 95_047));
        assert!(unchanged(SAVED, 95_047, ctrl));

        let after_a_key = Some(OwnInput::next(wake, 93_000, 95_000, 95_047));
        assert!(!unchanged(SAVED, 95_047, after_a_key));
    }

    #[test]
    fn a_reconnects_wake_is_nobody_when_the_first_launch_had_woken_the_display_too() {
        // The launch wakes the display, the game is played with a controller, which Windows
        // does not count as input, and the stream ends: what is noted then is that wake.
        let launch = Some(OwnInput::next(None, SAVED, 90_000, 90_010));
        let noted = by_a_person(90_005, launch);
        assert!(unchanged(noted, 90_005, launch));
        // The reconnect wakes it once more.
        let reconnect = Some(OwnInput::next(launch, 90_005, 400_000, 400_010));
        assert!(unchanged(noted, 400_005, reconnect));

        // Somebody at the PC in between is still seen, with the wake after it and without.
        assert!(!unchanged(noted, 200_000, launch));
        let reconnect = Some(OwnInput::next(launch, 200_000, 400_000, 400_010));
        assert!(!unchanged(noted, 400_005, reconnect));
    }

    #[test]
    fn the_key_that_brings_a_window_to_the_front_is_nobody_either() {
        // Seen in a real run: the launch wakes the display, the stream's display goes, the host
        // brings the game's window to the front, and the reconnect wakes the display again.
        let launch = Some(OwnInput::next(None, SAVED, 90_000, 90_010));
        let noted = by_a_person(90_005, launch);
        let front = Some(OwnInput::next(launch, 90_005, 114_000, 114_001));
        let reconnect = Some(OwnInput::next(front, 114_000, 177_000, 177_010));
        assert!(unchanged(noted, 177_005, reconnect));
        // A test must not type, so this only reads that the key is noted as one of ours.
        let source = include_str!("../lossless.rs");
        let send = source.split("\nfn send(").nth(1).unwrap();
        assert!(send[..send.find("\n}").unwrap()].contains("own_input("));
    }

    #[test]
    fn windows_clock_may_start_again_at_zero() {
        let wake = Some(OwnInput::next(None, SAVED, u32::MAX - 5, 3));
        assert!(unchanged(SAVED, u32::MAX, wake));
        assert!(unchanged(SAVED, 20, wake));
        assert!(!unchanged(SAVED, 200, wake));
    }

    #[test]
    fn only_input_that_windows_took_is_remembered() {
        assert_eq!(own_input(|| 7, |_| false), 7);
        assert_eq!(*OWN.lock().unwrap(), None);
        assert_eq!(own_input(|| 8, |_| true), 8);
        assert!(OWN.lock().unwrap().take().is_some());
    }
}
