//! Which controllers a client still has, when its packets overtake each other.
//!
//! Every controller packet names all controllers the client had when it left, and the host
//! unplugs whom it leaves out. Each controller has a channel of its own, and nothing orders one
//! channel after another: a stick's packet from before a second controller joined can arrive
//! after that one's arrival. It must not unplug it, as the client announces a controller only
//! once and it would come back as a plain pad.
//!
//! So a controller leaves at once by its own packet, and by another's only if that one's
//! packets named it before: they are in order, so the client removed it since.

use butterpollo_input_policy::input::Input;
use std::time::{Duration, Instant};

/// A controller that others leave out this long, and that says nothing itself, is gone as well:
/// for a client that never sends its last packet.
const LEFT_OUT: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct JoinedPads {
    /// The controllers the client has.
    present: u16,
    /// Those it ever had.
    earlier: u16,
    /// Whom each controller's packets named last.
    named: [u16; 16],
    /// Whom of these they may mean from before it left and joined again.
    outdated: [u16; 16],
    /// Since when others leave a controller out that they may not know yet.
    left_out: [Option<Instant>; 16],
}

impl JoinedPads {
    /// Notes one decoded event, admitted or not, and keeps the controllers in its mask that its
    /// sender could not know yet.
    pub(super) fn observe(&mut self, event: &mut Input, now: Instant) {
        match event {
            Input::Arrival { id, .. } if *id < 16 => self.join(usize::from(*id)),
            Input::Controller { id, active, .. } if *id < 16 => {
                let from = usize::from(*id);
                let mask = *active;
                if mask & (1 << from) != 0 {
                    self.join(from);
                }
                let known = self.named[from] & !self.outdated[from];
                for pad in (0..16).filter(|pad| *pad != from && self.present & (1 << pad) != 0) {
                    if mask & (1 << pad) != 0 {
                        self.left_out[pad] = None;
                    } else if known & (1 << pad) == 0
                        && now.duration_since(*self.left_out[pad].get_or_insert(now)) < LEFT_OUT
                    {
                        *active |= 1 << pad;
                    }
                }
                let gone = self.earlier & !self.present;
                // Still those of before, and any it names anew although they are gone.
                self.outdated[from] = mask & (self.outdated[from] | (!self.named[from] & gone));
                self.named[from] = mask;
                let left = self.present & !*active;
                self.present &= !left;
                for (outdated, named) in self.outdated.iter_mut().zip(&self.named) {
                    *outdated |= named & left;
                }
            }
            _ => {}
        }
    }

    fn join(&mut self, pad: usize) {
        self.present |= 1 << pad;
        self.earlier |= 1 << pad;
        self.left_out[pad] = None;
    }
}

#[cfg(test)]
mod tests;
