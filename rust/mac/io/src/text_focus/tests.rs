//! The watcher against made-up answers, without the Accessibility API.
use super::*;
use butterpollo_input_policy::text_input::{Field, InputType};
use std::sync::{
    atomic::{AtomicUsize, Ordering::Relaxed},
    mpsc::{Receiver, channel},
};

const SOON: Duration = Duration::from_secs(5);
const NOT: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq)]
enum Now {
    Nowhere,
    Field(u32),
    Busy,
    Denied,
}

struct Fake(Arc<Mutex<Now>>);

impl Read for Fake {
    fn permitted(&self) -> bool {
        *self.0.lock().unwrap() != Now::Denied
    }
    fn focused(&mut self, _max_text: usize, _touch: bool) -> Found {
        match *self.0.lock().unwrap() {
            Now::Field(element) => Found::Focus(Some(Focused {
                field: Field {
                    input_type: InputType::Text,
                    sensitive: false,
                    no_autocorrect: false,
                    no_autocapitalize: false,
                    enter_action: true,
                },
                element,
                surrounding: None,
                bounds: None,
                rect: None,
            })),
            Now::Busy => Found::Unchanged,
            Now::Nowhere | Now::Denied => Found::Focus(None),
        }
    }
}

struct Setup {
    now: Arc<Mutex<Now>>,
    watch: FocusWatch,
    told: Receiver<Option<u32>>,
    failed: Receiver<String>,
    /// How many readers were made.
    made: Arc<AtomicUsize>,
}

fn start(first: Now, place: Place) -> Setup {
    let now = Arc::new(Mutex::new(first));
    let (tell, told) = channel();
    let (fail, failed) = channel();
    let source = now.clone();
    let made = Arc::new(AtomicUsize::new(0));
    let count = made.clone();
    let watch = FocusWatch::start_reading(
        move || {
            count.fetch_add(1, Relaxed);
            Fake(source.clone())
        },
        0,
        true,
        move |field| {
            if field.is_some() {
                place
            } else {
                Place::Unwanted
            }
        },
        move |field| tell.send(field.map(|field| field.element)).unwrap(),
        move |error| fail.send(error.to_string()).unwrap(),
    )
    .unwrap();
    Setup {
        now,
        watch,
        told,
        failed,
        made,
    }
}

#[test]
fn each_move_is_told_once() {
    let it = start(Now::Nowhere, Place::Known);
    assert_eq!(it.told.recv_timeout(SOON), Ok(None));
    *it.now.lock().unwrap() = Now::Field(1);
    assert_eq!(it.told.recv_timeout(SOON), Ok(Some(1)));
    assert!(it.told.recv_timeout(NOT).is_err());
    *it.now.lock().unwrap() = Now::Field(2);
    assert_eq!(it.told.recv_timeout(SOON), Ok(Some(2)));
    *it.now.lock().unwrap() = Now::Nowhere;
    assert_eq!(it.told.recv_timeout(SOON), Ok(None));
}

#[test]
fn a_busy_program_keeps_the_focus() {
    let it = start(Now::Field(1), Place::Known);
    assert_eq!(it.told.recv_timeout(SOON), Ok(Some(1)));
    *it.now.lock().unwrap() = Now::Busy;
    assert!(it.told.recv_timeout(NOT).is_err());
}

#[test]
fn a_field_without_a_place_is_told_all_the_same() {
    let it = start(Now::Field(1), Place::Unknown);
    assert_eq!(it.told.recv_timeout(SOON), Ok(Some(1)));
}

#[test]
fn paused_it_tells_nothing_and_resumed_it_tells_the_focus_again() {
    let it = start(Now::Field(1), Place::Known);
    assert_eq!(it.told.recv_timeout(SOON), Ok(Some(1)));
    it.watch.set(Watch::Off);
    *it.now.lock().unwrap() = Now::Field(2);
    assert!(it.told.recv_timeout(NOT).is_err());
    let on = Watch::On {
        max_text: 0,
        touch: true,
    };
    it.watch.set(on);
    assert_eq!(it.told.recv_timeout(SOON), Ok(Some(2)));
    it.watch.set(on);
    assert_eq!(it.told.recv_timeout(SOON), Ok(Some(2)));
}

#[test]
fn asking_again_keeps_the_reader_and_only_a_pause_drops_it() {
    let it = start(Now::Field(1), Place::Known);
    assert_eq!(it.told.recv_timeout(SOON), Ok(Some(1)));
    let on = Watch::On {
        max_text: 512,
        touch: true,
    };
    it.watch.set(on);
    assert_eq!(it.told.recv_timeout(SOON), Ok(Some(1)));
    assert_eq!(it.made.load(Relaxed), 1);
    it.watch.set(Watch::Off);
    std::thread::sleep(NOT);
    it.watch.set(on);
    assert_eq!(it.told.recv_timeout(SOON), Ok(Some(1)));
    assert_eq!(it.made.load(Relaxed), 2);
}

#[test]
fn without_the_permission_it_fails_and_starts_again_when_asked() {
    let it = start(Now::Denied, Place::Known);
    let error = it.failed.recv_timeout(SOON).unwrap();
    assert_eq!(error, crate::permission::ACCESSIBILITY);
    assert!(it.failed.recv_timeout(NOT).is_err());
    *it.now.lock().unwrap() = Now::Field(1);
    it.watch.set(Watch::On {
        max_text: 0,
        touch: true,
    });
    assert_eq!(it.told.recv_timeout(SOON), Ok(Some(1)));
}
