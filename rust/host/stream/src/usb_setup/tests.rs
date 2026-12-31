//! Set up from "needs one step" to "ready", and what stops it.
use super::*;
use crate::{
    state::test_support::Fixture,
    usb_forward::test_support::{FakeVhci, installed},
};
use butterpollo_session::session::Role;
use std::sync::{Arc, atomic::Ordering, mpsc};

fn turn_on(h: &Shared) -> anyhow::Result<()> {
    set(h, "enabled");
    Ok(())
}
fn set(h: &Shared, value: &str) {
    h.config
        .write()
        .unwrap()
        .values
        .insert("usb_forwarding".into(), value.into());
}
fn is_on(h: &Shared) -> bool {
    h.config.read().unwrap().usb_forwarding()
}

/// A PC without the driver, and what ends its installation.
fn without_driver(f: &Fixture) -> (Arc<FakeVhci>, mpsc::Sender<anyhow::Result<bool>>) {
    let (pc, _) = FakeVhci::new(false);
    let (ends, installs) = mpsc::channel();
    *pc.installs.lock().unwrap() = Some(installs);
    f.host.usb.set_vhci(pc.clone());
    (pc, ends)
}
fn settled(h: &Shared) -> UsbHostState {
    let deadline = Instant::now() + Duration::from_secs(5);
    while state(h) == UsbHostState::SettingUp {
        assert!(Instant::now() < deadline, "the installation goes on");
        std::thread::sleep(Duration::from_millis(5));
    }
    state(h)
}

#[test]
fn a_pc_with_the_driver_is_ready_at_once_and_no_update_turns_it_on() {
    let f = Fixture::new();
    f.host.usb.set_vhci(installed());
    assert_eq!(state(&f.host), UsbHostState::NeedsSetup);
    assert!(!is_on(&f.host));
    start(&f.host, true, turn_on).unwrap();
    assert_eq!(state(&f.host), UsbHostState::Ready);
    // Again, and while its own stream runs: nothing left to do.
    let _stream = f.session(f.client(u32::MAX), Role::Stream);
    start(&f.host, true, |_| panic!("already on")).unwrap();
}

#[test]
fn a_missing_driver_is_installed_once_and_then_turned_on() {
    for restart in [false, true] {
        let f = Fixture::new();
        let (_pc, ends) = without_driver(&f);
        assert_eq!(state(&f.host), UsbHostState::NeedsSetup);
        start(&f.host, true, turn_on).unwrap();
        assert_eq!(state(&f.host), UsbHostState::SettingUp);
        // A second press joins the first.
        start(&f.host, false, |_| panic!("one installation at a time")).unwrap();
        assert!(!is_on(&f.host), "not before the driver is there");
        ends.send(Ok(restart)).unwrap();
        let expected = if restart {
            UsbHostState::NeedsRestart
        } else {
            UsbHostState::Ready
        };
        assert_eq!(settled(&f.host), expected);
        assert!(is_on(&f.host));
        assert_eq!(f.host.usb_setup.error(), None);
    }
}

#[test]
fn a_failed_installation_says_why_and_can_be_tried_again() {
    let f = Fixture::new();
    let (pc, ends) = without_driver(&f);
    start(&f.host, false, turn_on).unwrap();
    ends.send(Err(anyhow::anyhow!("the package is damaged")))
        .unwrap();
    assert_eq!(settled(&f.host), UsbHostState::NeedsSetup);
    assert!(!is_on(&f.host));
    assert_eq!(
        f.host.usb_setup.error().as_deref(),
        Some("the package is damaged")
    );
    let (ends, installs) = mpsc::channel();
    *pc.installs.lock().unwrap() = Some(installs);
    start(&f.host, false, turn_on).unwrap();
    assert_eq!(f.host.usb_setup.error(), None);
    ends.send(Ok(false)).unwrap();
    assert_eq!(settled(&f.host), UsbHostState::Ready);
}

#[test]
fn what_the_owner_turned_off_only_the_console_turns_on() {
    let f = Fixture::new();
    f.host.usb.set_vhci(installed());
    set(&f.host, "disabled");
    assert_eq!(state(&f.host), UsbHostState::Off);
    let refused = start(&f.host, true, |_| panic!("the owner turned it off"));
    assert!(matches!(refused, Err(Refusal::Off)), "{refused:?}");
    start(&f.host, false, turn_on).unwrap();
    assert_eq!(state(&f.host), UsbHostState::Ready);
}

#[test]
fn a_pc_whose_administrator_installs_drivers_says_so() {
    let f = Fixture::new();
    let (pc, _) = FakeVhci::new(false);
    pc.installable.store(false, Ordering::Relaxed);
    f.host.usb.set_vhci(pc);
    assert_eq!(state(&f.host), UsbHostState::NeedsAdministrator);
    for from_device in [true, false] {
        let refused = start(&f.host, from_device, |_| panic!("nothing to turn on"));
        assert!(
            matches!(refused, Err(Refusal::Administrator)),
            "{refused:?}"
        );
    }
}

#[test]
fn nothing_is_set_up_from_a_device_or_installed_while_a_stream_runs() {
    let f = Fixture::new();
    f.host.usb.set_vhci(installed());
    let _stream = f.session(f.client(u32::MAX), Role::Stream);
    let refused = start(&f.host, true, |_| panic!("a stream runs"));
    assert!(matches!(refused, Err(Refusal::Busy(_))), "{refused:?}");
    let (_pc, _ends) = without_driver(&f);
    let refused = start(&f.host, false, |_| panic!("a stream runs"));
    assert!(matches!(refused, Err(Refusal::Busy(_))), "{refused:?}");
    // The console may turn on what is installed: that restarts nothing.
    f.host.usb.set_vhci(installed());
    start(&f.host, false, turn_on).unwrap();
    assert_eq!(state(&f.host), UsbHostState::Ready);
}

#[test]
fn a_device_starts_it_three_times_in_ten_minutes_and_the_console_any_time() {
    let f = Fixture::new();
    f.host.usb.set_vhci(installed());
    let unset = || {
        f.host
            .config
            .write()
            .unwrap()
            .values
            .remove("usb_forwarding")
    };
    for _ in 0..3 {
        start(&f.host, true, turn_on).unwrap();
        unset();
    }
    let refused = start(&f.host, true, |_| panic!("too often"));
    assert!(matches!(refused, Err(Refusal::TooOften)), "{refused:?}");
    start(&f.host, false, turn_on).unwrap();
}

#[test]
fn a_device_that_may_not_use_usb_learns_nothing_of_the_pc() {
    let f = Fixture::new();
    f.host.usb.set_vhci(installed());
    let own = f.client(u32::MAX);
    let mut refused = own.clone();
    refused.extra.insert("allow_usb".into(), false.into());
    let mut guest = own.clone();
    guest.extra.insert("allow_usb".into(), true.into());
    assert_eq!(state_for(&f.host, &own, false), UsbHostState::NeedsSetup);
    assert_eq!(
        state_for(&f.host, &refused, false),
        UsbHostState::NotAllowed
    );
    assert_eq!(state_for(&f.host, &guest, true), UsbHostState::NotAllowed);
    set(&f.host, "enabled");
    assert_eq!(state_for(&f.host, &own, false), UsbHostState::Ready);
    assert_eq!(state_for(&f.host, &guest, true), UsbHostState::Ready);
}
