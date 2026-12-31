//! Devices brought before their stream: who may, how long they stay, and who takes them over.

use super::*;

const START: &str = "a1";
const TTL: Duration = Duration::from_secs(rubylight_native_api::usb::AHEAD_SECS);

fn ahead(
    forwarding: &UsbForwarding,
    start: &str,
    request_id: u32,
    rules: Rules,
    now: Instant,
) -> Vec<UsbMessage> {
    let message = Some((2, rules, request(request_id, BUSID)));
    forwarding.ahead(&client(true), start, message, now)
}

fn heard(forwarding: &UsbForwarding, start: &str, now: Instant) -> Vec<UsbMessage> {
    forwarding.ahead(&client(true), start, None, now)
}

#[test]
fn the_checks_are_the_control_streams() {
    let (vhci, _) = FakeVhci::new(true);
    let forwarding = forwarding(vhci);
    let now = Instant::now();
    let ask = |rules| refusal(&ahead(&forwarding, START, 7, rules, now));
    let off = Rules {
        enabled: false,
        ..rules(4)
    };
    let not_allowed = Rules {
        permitted: false,
        ..rules(4)
    };
    assert_eq!(ask(off), Some(UsbReason::Disabled));
    assert_eq!(ask(not_allowed), Some(UsbReason::Permission));
    assert_eq!(ask(rules(0)), Some(UsbReason::Limit));
    assert!(forwarding.list().is_empty());
}

#[test]
fn a_device_no_stream_comes_for_goes_back_after_its_time() {
    let (vhci, _) = FakeVhci::new(true);
    let forwarding = forwarding(vhci);
    let now = Instant::now();
    token(&ahead(&forwarding, START, 1, rules(4), now));
    assert!(forwarding.needs_sweeper() && !forwarding.needs_sweeper());
    assert!(forwarding.sweep_ahead(now + TTL - Duration::from_secs(1)));
    assert_eq!(forwarding.list().len(), 1);
    // Asking what is new does not keep it.
    heard(&forwarding, START, now + TTL - Duration::from_secs(1));
    assert!(!forwarding.sweep_ahead(now + TTL));
    assert!(forwarding.list().is_empty());
    assert!(heard(&forwarding, START, now + TTL).is_empty());
    assert!(!forwarding.needs_sweeper(), "nothing is left to look after");
}

#[test]
fn a_launch_keeps_it_however_long_that_prepares() {
    let (vhci, _) = FakeVhci::new(true);
    let forwarding = forwarding(vhci);
    let now = Instant::now();
    let uuid = client(true).uuid;
    assert!(forwarding.launching(&uuid).is_none(), "nothing was brought");
    token(&ahead(&forwarding, START, 1, rules(4), now));
    let launch = forwarding.launching(&uuid).unwrap();
    assert!(forwarding.sweep_ahead(now + TTL * 10));
    assert_eq!(forwarding.list().len(), 1);
    // Refused, or nobody came to its stream: the time starts anew.
    drop(launch);
    assert!(forwarding.sweep_ahead(now + TTL / 2));
    assert!(!forwarding.sweep_ahead(Instant::now() + TTL));
    assert!(forwarding.list().is_empty());
}

#[test]
fn the_stream_goes_on_with_it_and_ends_it() {
    let (vhci, _) = FakeVhci::new(true);
    let forwarding = forwarding(vhci);
    let now = Instant::now();
    let uuid = client(true).uuid;
    token(&ahead(&forwarding, START, 1, rules(4), now));
    // Another device's stream leaves it alone.
    forwarding.join("uuid-other", "session-2");
    forwarding.join(&uuid, SESSION);
    assert!(!forwarding.sweep_ahead(now + TTL * 10));
    assert_eq!(forwarding.list().len(), 1);

    // A request that was under way is the stream's as well, and its answer goes there.
    assert!(ahead(&forwarding, START, 2, rules(4), now).is_empty());
    assert!(heard(&forwarding, START, now).is_empty());
    token(&forwarding.take(SESSION, now));
    assert_eq!(forwarding.list().len(), 2);
    forwarding.on_message(
        SESSION,
        &client(true),
        2,
        rules(4),
        UsbMessage::Detach { request_id: 1 },
    );
    assert_eq!(forwarding.list().len(), 1);

    // The stream took this start; the next one's devices are not its own.
    token(&ahead(&forwarding, "b2", 1, rules(4), now));
    drop(forwarding.end_session(SESSION));
    assert_eq!(forwarding.list().len(), 1);
    forwarding.join(&uuid, "session-3");
    drop(forwarding.end_session("session-3"));
    assert!(forwarding.list().is_empty());
}

#[test]
fn a_new_start_gives_back_what_an_earlier_one_left() {
    let (vhci, _) = FakeVhci::new(true);
    let forwarding = forwarding(vhci);
    let now = Instant::now();
    token(&ahead(&forwarding, START, 1, rules(1), now));
    token(&ahead(&forwarding, "b2", 1, rules(1), now));
    assert_eq!(forwarding.list().len(), 1);
}

#[test]
fn a_locked_pc_takes_it_once_somebody_signs_in() {
    let (vhci, _) = FakeVhci::new(true);
    vhci.locked.store(true, Ordering::Relaxed);
    let forwarding = forwarding(vhci.clone());
    let now = Instant::now();
    let waiting = ahead(&forwarding, START, 1, rules(4), now);
    assert!(matches!(
        waiting[..],
        [UsbMessage::Status {
            state: UsbState::Waiting,
            reason: UsbReason::Locked,
            ..
        }]
    ));
    assert!(heard(&forwarding, START, now).is_empty());
    forwarding.join(&client(true).uuid, SESSION);
    vhci.locked.store(false, Ordering::Relaxed);
    let deadline = Instant::now() + Duration::from_secs(5);
    let messages = loop {
        let messages = forwarding.take(SESSION, Instant::now());
        if !messages.is_empty() || Instant::now() > deadline {
            break messages;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    token(&messages);
}
