//! The focused text field, so that a device's keyboard follows it (0x553B): a thread asks the
//! Accessibility API which element has the focus and reports each text field it moves to, or
//! that it left them. With `max_text` above 0 it also reads up to that much around the cursor,
//! never in a password field.
//!
//! macOS tells of a moved focus only per program, through an observer that has to be set up in
//! each one. The thread asks instead, every [`EVERY`] and only while a device wants to know.
//! Nothing here runs on the video or input paths. A program that is too busy to answer leaves
//! the focus where it was. Nothing asks macOS for a permission: without one the watch fails.
use anyhow::{Context, Result, ensure};
use butterpollo_input_policy::text_input::{Focused, Watch};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

mod element;

use element::{Found, Reader};

/// How often the focus is looked up.
const EVERY: Duration = Duration::from_millis(150);

/// What `prepare` of [`FocusWatch::start_with_prepare`] knows of the focused field's place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Nobody asked for it, or there is no field.
    Unwanted,
    /// The field is not on the streamed screen, or not yet.
    Unknown,
    Known,
}

/// The watchers to wake at a tap.
static LISTENING: Mutex<Vec<Weak<Control>>> = Mutex::new(Vec::new());

/// A device tapped the screen: the focus is looked up at once, on the watcher's own thread.
pub fn tapped(_at: [i32; 2]) {
    let mut listening = LISTENING.lock().unwrap_or_else(PoisonError::into_inner);
    listening.retain(|control| {
        control.upgrade().is_some_and(|control| {
            let mut state = control.state();
            if matches!(state.watch, Watch::On { touch: true, .. }) {
                state.now = true;
                control.changed.notify_one();
            }
            true
        })
    });
}

/// Watches the focus until dropped, one thread for the watcher's whole life. Neither setting
/// nor dropping it waits for a program's answer.
pub struct FocusWatch(Arc<Control>);

struct Control {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    watch: Watch,
    /// Counts the calls of [`FocusWatch::set`]: each starts over.
    turn: u64,
    stop: bool,
    /// Look now, not at the next [`EVERY`].
    now: bool,
}

impl Control {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Calls `tell` unless the watch was stopped, paused or changed since `turn`. Under the
    /// lock: nothing is reported once [`FocusWatch::set`] or the drop has returned.
    fn while_on(&self, turn: u64, tell: impl FnOnce()) {
        let state = self.state();
        if !state.stop && state.turn == turn && state.watch != Watch::Off {
            tell();
        }
    }
}

impl FocusWatch {
    /// Calls `report` on the watcher's thread with the focused text field, or `None` once the
    /// focus left text fields, first for the focus at start. `prepare` runs before it, outside
    /// the lock, and adds the field's place; a field whose place it calls [`Place::Unknown`] is
    /// reported a moment later, with its place if it has one by then. `failed` gets why the
    /// focus cannot be followed.
    ///
    /// Only for a `touch` device ([`Watch::On`]) is a browser asked to describe its pages, which
    /// costs it some work.
    pub fn start_with_prepare(
        max_text: usize,
        touch: bool,
        prepare: impl Fn(&mut Option<Focused>) -> Place + Send + 'static,
        report: impl Fn(Option<Focused>) + Send + 'static,
        failed: impl Fn(anyhow::Error) + Send + 'static,
    ) -> Result<Self> {
        Self::start_reading(Reader::new, max_text, touch, prepare, report, failed)
    }

    fn start_reading<R: Read>(
        reader: impl Fn() -> R + Send + 'static,
        max_text: usize,
        touch: bool,
        prepare: impl Fn(&mut Option<Focused>) -> Place + Send + 'static,
        report: impl Fn(Option<Focused>) + Send + 'static,
        failed: impl Fn(anyhow::Error) + Send + 'static,
    ) -> Result<Self> {
        let control = Arc::new(Control {
            state: Mutex::new(State {
                watch: Watch::On { max_text, touch },
                turn: 0,
                stop: false,
                now: false,
            }),
            changed: Condvar::new(),
        });
        let shared = control.clone();
        std::thread::Builder::new()
            .name("text-focus".into())
            .spawn(move || run(&shared, &reader, &prepare, &report, &failed))
            .context("the focus watcher thread did not start")?;
        LISTENING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::downgrade(&control));
        Ok(Self(control))
    }

    /// Pauses the watcher for [`Watch::Off`], or resumes it and reports the focus again.
    pub fn set(&self, watch: Watch) {
        let mut state = self.0.state();
        state.watch = watch;
        state.turn = state.turn.wrapping_add(1);
        self.0.changed.notify_one();
    }
}

impl Drop for FocusWatch {
    fn drop(&mut self) {
        self.0.state().stop = true;
        self.0.changed.notify_one();
    }
}

/// Where the focus is read from. Kept while a `touch` device goes on asking: dropping it ends the
/// description of a browser's pages, which takes seconds to come back.
trait Read {
    fn permitted(&self) -> bool;
    fn focused(&mut self, max_text: usize, touch: bool) -> Found;
}

fn run<R: Read>(
    control: &Control,
    reader: &dyn Fn() -> R,
    prepare: &dyn Fn(&mut Option<Focused>) -> Place,
    report: &dyn Fn(Option<Focused>),
    failed: &dyn Fn(anyhow::Error),
) {
    let mut kept: Option<R> = None;
    loop {
        let (turn, watch) = {
            let state = control.state();
            if state.stop {
                return;
            }
            (state.turn, state.watch)
        };
        if !matches!(watch, Watch::On { touch: true, .. }) {
            kept = None;
        }
        if let Watch::On { max_text, touch } = watch {
            let reader = kept.get_or_insert_with(reader);
            if let Err(error) = follow(control, turn, reader, max_text, touch, prepare, report) {
                control.while_on(turn, || failed(error));
            }
        }
        // Until another watch is asked for.
        let mut state = control.state();
        while !state.stop && state.turn == turn {
            state = control
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Follows the focus until the watch is another than `turn`'s.
fn follow(
    control: &Control,
    turn: u64,
    reader: &mut impl Read,
    max_text: usize,
    touch: bool,
    prepare: &dyn Fn(&mut Option<Focused>) -> Place,
    report: &dyn Fn(Option<Focused>),
) -> Result<()> {
    // What was reported last; the outer `None` before the first report.
    let mut told: Option<Option<Focused>> = None;
    // The field without a place that gets one more look.
    let mut placeless = None;
    loop {
        ensure!(reader.permitted(), "{}", crate::permission::ACCESSIBILITY);
        if let Found::Focus(mut field) = reader.focused(max_text, touch) {
            let element = field.as_ref().map(|field| field.element);
            if prepare(&mut field) == Place::Unknown && placeless != element {
                placeless = element;
            } else if told.as_ref() != Some(&field) {
                told = Some(field.clone());
                control.while_on(turn, || report(field));
            }
        }
        let next = Instant::now() + EVERY;
        let mut state = control.state();
        loop {
            if state.stop || state.turn != turn {
                return Ok(());
            }
            let left = next.saturating_duration_since(Instant::now());
            if std::mem::take(&mut state.now) || left.is_zero() {
                break;
            }
            state = control
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
mod tests;
