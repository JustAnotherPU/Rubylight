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
        move || discover(Connection::from_socket(client)?),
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
/// What the compositor says after it took a layout.
#[derive(Clone, Copy, PartialEq)]
enum Says {
    /// Everything, closed by `Done`, as the protocol has it.
    Done,
    /// The change alone, as Hyprland does.
    Change,
    /// One change after the other.
    NoEnd,
}
struct Compositor {
    socket: UnixStream,
    manager: u32,
    configuration: u32,
    serial: i32,
    x: i32,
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
        self.send(HEAD, 4, &words(&[1]));
        self.send(HEAD, 6, &words(&[self.x, 0]));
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
                    assert_eq!(arg(4), self.serial as u32);
                    self.configuration = arg(0);
                }
                (object, 2) if object == self.configuration => {
                    self.x += 100;
                    self.place();
                    self.send(object, 0, &[]);
                    match says {
                        Says::Done => self.done(),
                        Says::Change => {}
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
        }
        .run(says)
    });
    discover(Connection::from_socket(client).unwrap()).unwrap()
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
fn a_layout_follows_another_with_and_without_done() {
    for says in [Says::Done, Says::Change] {
        let link = desktop(says);
        for x in [100, 200, 300] {
            apply_on(&link, &to(x)).unwrap();
        }
        assert_eq!(link.shared.settled().published[0].position, (300, 0));
    }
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
