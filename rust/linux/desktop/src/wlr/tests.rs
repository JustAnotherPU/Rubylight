//! The display link against a compositor of a few lines that speaks the wire protocol.
use super::*;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
};

#[test]
fn silent_registry_does_not_block_the_next_reader() {
    static SLOT: crate::discovery::Discovery<Link> = crate::discovery::Discovery::new();
    let (client, mut compositor) = UnixStream::pair().unwrap();
    compositor
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let until = || Instant::now() + Duration::from_millis(30);
    let result = SLOT.get(
        until(),
        |_| true,
        move || discover(Connection::from_socket(client)?, false),
    );
    assert!(result.is_err());
    // The real Wayland registry request is on the wire. Leave it unanswered.
    compositor.read_exact(&mut [0; 8]).unwrap();
    let start = Instant::now();
    assert!(
        SLOT.get(until(), |_| true, || panic!("duplicate registry"))
            .is_err()
    );
    assert!(start.elapsed() < Duration::from_secs(1));
    drop(compositor);
}

const HEAD: u32 = 0xff00_0000;
fn words(all: &[i32]) -> Vec<u8> {
    all.iter().flat_map(|word| word.to_ne_bytes()).collect()
}
fn text(text: &str) -> Vec<u8> {
    let mut all = words(&[text.len() as i32 + 1]);
    all.extend_from_slice(text.as_bytes());
    all.resize(all.len() + 4 - text.len() % 4, 0);
    all
}
/// How the compositor tells of a layout it took.
#[derive(Clone, Copy, PartialEq)]
enum Says {
    /// The answer, then everything, closed by `Done`, as the protocol has it.
    Done,
    /// A `Done` of nothing and the answer, then the change alone, as Hyprland 0.55 does.
    Hyprland,
    /// One change after the other, without an end.
    NoEnd,
}
struct Compositor {
    socket: UnixStream,
    manager: u32,
    configuration: u32,
    serial: i32,
    x: i32,
    on: bool,
}
impl Compositor {
    fn send(&mut self, object: u32, event: u32, body: &[u8]) {
        let mut all = object.to_ne_bytes().to_vec();
        all.extend_from_slice(&(((body.len() as u32 + 8) << 16) | event).to_ne_bytes());
        all.extend_from_slice(body);
        let _ = self.socket.write_all(&all);
    }
    fn done(&mut self) {
        self.serial += 1;
        self.send(self.manager, 1, &words(&[self.serial]));
    }
    fn place(&mut self) {
        self.send(HEAD, 4, &words(&[self.on.into()]));
        if self.on {
            self.send(HEAD, 6, &words(&[self.x, 0]));
        }
    }
    fn run(mut self, says: Says) {
        let mut head = [0; 8];
        while self.socket.read_exact(&mut head).is_ok() {
            let word = |at: usize| u32::from_ne_bytes(head[at..at + 4].try_into().unwrap());
            let (object, request, size) = (word(0), word(4) & 0xffff, word(4) >> 16);
            let mut body = vec![0; size as usize - 8];
            self.socket.read_exact(&mut body).unwrap();
            let arg = |at: usize| u32::from_ne_bytes(body[at..at + 4].try_into().unwrap());
            match (object, request) {
                // The registry, with one global.
                (1, 1) => {
                    let global = [words(&[1]), text("zwlr_output_manager_v1"), words(&[4])];
                    self.send(arg(0), 0, &global.concat());
                }
                (1, 0) => {
                    self.send(arg(0), 0, &words(&[0]));
                    self.send(1, 1, &arg(0).to_ne_bytes());
                }
                (2, 0) => {
                    self.manager = arg(body.len() - 4);
                    self.send(self.manager, 0, &HEAD.to_ne_bytes());
                    self.send(HEAD, 0, &text("HEADLESS-2"));
                    self.place();
                    self.done();
                }
                (object, 0) if object == self.manager => {
                    if says != Says::Hyprland {
                        assert_eq!(arg(4), self.serial as u32);
                    }
                    self.configuration = arg(0);
                    self.on = true;
                }
                // disable_head
                (object, 1) if object == self.configuration => self.on = false,
                (object, 2) if object == self.configuration => {
                    self.x += 100;
                    if says == Says::Hyprland {
                        self.done();
                    }
                    self.send(object, 0, &[]);
                    std::thread::sleep(Duration::from_millis(10));
                    self.place();
                    match says {
                        Says::Done => self.done(),
                        Says::Hyprland => {}
                        Says::NoEnd => {
                            for _ in 0..400 {
                                std::thread::sleep(Duration::from_millis(5));
                                self.place();
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}
fn desktop(says: Says) -> Arc<Link> {
    let (client, socket) = UnixStream::pair().unwrap();
    std::thread::spawn(move || {
        Compositor {
            socket,
            manager: 0,
            configuration: 0,
            serial: 0,
            x: 0,
            on: true,
        }
        .run(says)
    });
    let connection = Connection::from_socket(client).unwrap();
    discover(connection, says == Says::Hyprland).unwrap()
}
fn to(x: i32) -> impl Fn(&[Head]) -> Result<Vec<Change>> {
    move |heads| {
        assert_eq!(heads[0].position.0, x - 100, "planned on an old layout");
        Ok(vec![Change {
            position: Some((x, 0)),
            ..Change::of("HEADLESS-2")
        }])
    }
}

#[test]
fn a_layout_is_known_when_its_change_returns() {
    for says in [Says::Done, Says::Hyprland] {
        let link = desktop(says);
        for x in [100, 200, 300] {
            apply_on(&link, &to(x)).unwrap();
            assert_eq!(link.shared.settled().published[0].position, (x, 0));
        }
    }
}
#[test]
fn a_display_that_went_off_ends_the_wait() {
    for says in [Says::Done, Says::Hyprland] {
        let link = desktop(says);
        for on in [false, true] {
            let start = Instant::now();
            let change = Change {
                enabled: Some(on),
                ..Change::of("HEADLESS-2")
            };
            apply_on(&link, &|_| Ok(vec![change.clone()])).unwrap();
            assert!(start.elapsed() < SETTLE, "{:?}", start.elapsed());
            assert_eq!(link.shared.settled().published[0].enabled, on);
        }
    }
}
/// A scale the display can't have and a mode that is never reported are answered with what is.
#[test]
fn another_value_than_the_one_asked_for_ends_the_wait() {
    let scale = Change {
        scale: Some(1.3),
        ..Change::of("HEADLESS-2")
    };
    let mode = Change {
        mode: Some(Mode {
            width: 1280,
            height: 800,
            refresh_mhz: 90_000,
        }),
        primary: Some(true),
        ..Change::of("HEADLESS-2")
    };
    for says in [Says::Done, Says::Hyprland] {
        for change in [&scale, &mode] {
            let link = desktop(says);
            let start = Instant::now();
            apply_on(&link, &|_| Ok(vec![change.clone()])).unwrap();
            assert!(start.elapsed() < SETTLE, "{:?}", start.elapsed());
            assert_eq!(link.shared.settled().published[0].position, (100, 0));
        }
    }
}
/// A launch sets the stream's mode a second time after the layout. Hyprland answers the same mode
/// with nothing, so it has to be seen that it is in force.
#[test]
fn a_mode_hyprland_does_not_tell_of_is_read_from_the_output() {
    let mode = |width, height, refresh_mhz| Mode {
        width,
        height,
        refresh_mhz,
    };
    let head = |name: &str, enabled| Head {
        name: name.into(),
        enabled,
        mode: enabled.then(|| mode(1920, 1080, 60_000)),
        ..Default::default()
    };
    let output = |name: &str, (width, height), refresh_mhz| crate::Output {
        name: name.into(),
        description: String::new(),
        make: String::new(),
        model: String::new(),
        rect: Default::default(),
        mode: (width, height),
        refresh_mhz,
        transform: 0,
        scale: 1,
        primary: false,
        global: 1,
    };
    let heads = [
        head("HEADLESS-2", true),
        head("DP-1", true),
        head("DP-2", true),
        head("DP-3", false),
    ];
    let outputs = [
        output("HEADLESS-2", (1280, 800), 90_000),
        // The listed mode, a rounding apart.
        output("DP-1", (1920, 1080), 60_002),
        output("DP-2", (2560, 1440), 0),
        output("DP-3", (1280, 800), 90_000),
    ];
    let real = in_their_modes(&heads, &outputs);
    assert_eq!(real[0].mode, Some(mode(1280, 800, 90_000)));
    assert_eq!(real[1..], heads[1..]);
    let again = Change {
        mode: real[0].mode,
        ..Change::of("HEADLESS-2")
    };
    assert!(again.met_by(&real[0]) && !again.met_by(&heads[0]));
}
#[test]
fn a_layout_that_never_rests_is_given_up() {
    let link = desktop(Says::NoEnd);
    apply_on(&link, &to(100)).unwrap();
    let start = Instant::now();
    let error = apply_on(&link, &to(200)).unwrap_err();
    assert!(error.to_string().contains("kept changing"), "{error:#}");
    assert!(start.elapsed() < Duration::from_secs(2));
}
