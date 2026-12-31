//! Tells the input Rubylight sends of its own accord (the launch's wake of the display, Ctrl on the lock screen) from a person at the PC. To Windows both are the last input.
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
        let before = earlier
            .filter(|own| own.made(last_input))
            .map_or(last_input, |own| own.before);
        Self {
            before,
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

/// Whether nobody used the PC since the last input at `saved`. A key in the same moment as
/// an input of our own goes unnoticed: that is rarer than a game that stays off the stream.
pub(crate) fn unchanged_since(saved: u32) -> bool {
    let own = *OWN.lock().unwrap_or_else(PoisonError::into_inner);
    last_input_tick().is_ok_and(|now| unchanged(saved, now, own))
}

fn unchanged(saved: u32, now: u32, own: Option<OwnInput>) -> bool {
    now == saved || own.is_some_and(|own| own.before == saved && own.made(now))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAVED: u32 = 11;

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
