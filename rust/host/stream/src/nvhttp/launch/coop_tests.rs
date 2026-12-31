//! A co-op launch beside the others: what it holds while it waits for its player's game.
use super::*;
use crate::{
    nucleus::{CoopApp, fake},
    state::test_support::Fixture,
};
use butterpollo_session::{session::Role, state::Client};
use std::thread::JoinHandle;

/// A PC whose co-op games never open by themselves, and the entry of one for two players.
fn coop(f: &Fixture) -> (Arc<fake::Pc>, CoopApp) {
    f.host.set_reconnect_fixture(Default::default());
    let pc = Arc::new(fake::Pc::installed());
    f.host.nucleus.use_pc(pc.clone());
    let mut app = f.host.apps.read().unwrap()[0].clone();
    app.name = "Portal 2".into();
    app.cmd = format!("\"{}\"", fake::EXE);
    app.computed_id = None;
    let coop = CoopApp {
        entry: app.clone(),
        app,
        handler: pc.catalog.lock().unwrap().handlers[0].clone(),
    };
    (pc, coop)
}

fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Launches as [`super::start`] does: the device's earlier launch is told to stop, then the turn
/// is taken. The launch's id, and the thread it runs on.
fn start(f: &Fixture, client: &Client, coop: &CoopApp) -> (String, JoinHandle<Result<Launch>>) {
    let launch = f.launch(client.clone(), Role::Stream);
    let (h, coop, id) = (f.host.clone(), coop.clone(), launch.id.clone());
    let thread = std::thread::spawn(move || {
        h.stop_launch(|device| device == launch.client.uuid);
        let transition = h.launch_transition.lock().unwrap();
        let mut turn = Some(Turn {
            _started: h.launch_started(&launch.client.uuid),
            _transition: transition,
        });
        let args = Args::from([("mode".to_owned(), "1280x720x60".to_owned())]);
        launch_back_half(
            &h,
            &args,
            launch,
            None,
            Some(coop),
            false,
            remote::Owner::None,
            None,
            &mut turn,
        )
    });
    (id, thread)
}

/// #516: a co-op launch waits up to [`START_WAIT`](crate::nucleus::START_WAIT) for its player's
/// game. Everybody else's launches, Quit and End go on meanwhile, and so does the player's own
/// next launch.
#[test]
fn a_co_op_launch_gives_its_turn_back_while_it_waits_for_its_game() {
    let f = Fixture::new();
    let h = &f.host;
    let (pc, coop) = coop(&f);
    let tv = f.client(u32::MAX);
    let mut phone = tv.clone();
    phone.uuid = "phone".into();
    {
        let app = h.apps.read().unwrap()[0].clone();
        let mut running =
            crate::process::RunningApp::with_environment(&app, Default::default()).unwrap();
        running.owner = "desktop-player".into();
        *h.current_app.lock().unwrap() = Some(running);
    }
    let app_running = || {
        let app = h.current_app.lock().unwrap();
        app.as_ref().map(|app| app.generation.clone())
    };
    let before = app_running();

    let start = |client: &Client| start(&f, client, &coop);
    let waiting = |id: &str| {
        until("the launch neither waits nor gives its turn back", || {
            let queued = h.sessions.lock().unwrap().pending.contains_key(id);
            queued && h.launch_transition.try_lock().is_ok()
        });
    };
    // The launch that streams each slot, or None once its device only keeps the slot.
    let seats = || -> Vec<(String, Option<String>)> {
        let players = h.nucleus.player_launches();
        let held = |p: crate::nucleus::PlayerLaunch| (p.client, p.held.then_some(p.id));
        players.into_iter().map(held).collect()
    };
    let error = |thread: JoinHandle<Result<Launch>>| {
        let outcome = thread.join().unwrap();
        outcome.err().expect("the launch went on").to_string()
    };

    // Two players at once, and neither game is open yet.
    let (first, first_launch) = start(&tv);
    waiting(&first);
    let (second, second_launch) = start(&phone);
    waiting(&second);
    let both = vec![
        (tv.uuid.clone(), Some(first.clone())),
        (phone.uuid.clone(), Some(second.clone())),
    ];
    assert_eq!(seats(), both);

    // A normal launch beside them has the turn, and what stops it stops only it.
    {
        let _turn = h.launch_transition.try_lock().unwrap();
        let _named = h.launch_started("laptop");
        let mut laptop = tv.clone();
        laptop.uuid = "laptop".into();
        let launch = f.launch(laptop, Role::Stream);
        let canceled = h.sessions.lock().unwrap().queue(launch).unwrap();
        assert!(canceled.is_empty());
        h.launch_cancellation().unwrap().cancel().unwrap();
        assert!(h.launch_stopped());
        std::thread::sleep(Duration::from_millis(300));
        let canceled = h.sessions.lock().unwrap().stop_host_streams();
        assert_eq!(canceled.len(), 1);
    }
    assert!(!first_launch.is_finished() && !second_launch.is_finished());
    assert_eq!(seats(), both);
    assert_eq!(app_running(), before);

    // The phone quits: only its launch ends, and its slot waits for it.
    assert!(quit_nucleus_stream(h, &phone.uuid, false).unwrap());
    assert_eq!(error(second_launch), "The launch was canceled");
    assert_eq!(seats()[1], (phone.uuid.clone(), None));
    assert!(!first_launch.is_finished());

    // The TV starts again: the new launch takes its own slot over from the one still waiting.
    let (again, again_launch) = start(&tv);
    waiting(&again);
    assert_eq!(error(first_launch), "The launch was canceled");
    assert_eq!(seats()[0], (tv.uuid.clone(), Some(again.clone())));
    let pending = || -> Vec<String> {
        let sessions = h.sessions.lock().unwrap();
        sessions.pending.keys().cloned().collect()
    };
    assert_eq!(pending(), std::slice::from_ref(&again));

    // Its game opens, and the launch goes through while the other one still starts.
    let session = pc.last();
    session.session.lock().unwrap().show(&[Some(100), None]);
    let launch = again_launch.join().unwrap().unwrap();
    assert_eq!(
        (launch.id.as_str(), pending()),
        (&*again, vec![again.clone()])
    );
    assert!(launch.preparation.lock().unwrap().is_some());
    assert_eq!(app_running(), before);
}

/// Told to stop while it still has its turn, a co-op launch ends once that is over, when the
/// host's own mark names the next launch.
#[test]
fn a_co_op_launch_stopped_before_its_wait_does_not_wait() {
    let f = Fixture::new();
    let h = &f.host;
    let (pc, coop) = coop(&f);
    // Admitted once the handlers are read, which the test holds up.
    *pc.hold.lock().unwrap() = true;
    let (id, launch) = start(&f, &f.client(u32::MAX), &coop);
    until("the handlers are not read", || {
        pc.reads.load(std::sync::atomic::Ordering::Relaxed) > 0
    });
    h.launch_cancellation().unwrap().cancel().unwrap();
    *pc.hold.lock().unwrap() = false;
    pc.release.notify_all();
    let error = launch.join().unwrap().err().expect("it was stopped");
    assert_eq!(error.to_string(), crate::process::LAUNCH_STOPPED);
    assert!(!h.sessions.lock().unwrap().pending.contains_key(&id));
    let player = &h.nucleus.player_launches()[0];
    assert!(!player.held && player.id == id);
}
