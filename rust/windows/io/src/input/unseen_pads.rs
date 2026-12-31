//! Whether games can see a pad that the gamepad driver made: asked of Plug and Play a few seconds
//! after the plug, on a thread of its own, since Windows may still be busy with the device. Which
//! pad stands in and what the stream says are in `butterpollo_input_policy::unseen_pads`.

use super::{XUSB, device_interfaces, gamepad_backend::VHF_INTERFACE};
use butterpollo_input_policy::{
    input_policy::{VIGEM_DS4, VIGEM_X360, XINPUT_X360},
    unseen_pads::{Unseen, instead_text, unseen_text},
    xinput_players::is_xbox,
};
use butterpollo_session::session::Warnings;
use butterpollo_win_pnp::devnode_status;
use rubylight_vgamepad_proto::protocol::INSTANCE_ID_PREFIX;
use std::{
    collections::{BTreeMap, BTreeSet},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows::{Win32::Devices::DeviceAndDriverInstallation::*, core::PCWSTR};

/// How long Windows gets to finish a new pad's device before the stream says that games can't see
/// it, and how long after that it looks again. It takes well under a second, except for the first
/// pad of its kind on a PC.
const PATIENCE: Duration = Duration::from_secs(10);

/// Whether this Windows lacks the driver that makes Xbox One and Series pads visible to games,
/// `xinputhid`, as Windows Server does. Windows 10 and 11 list its package whether or not a pad
/// was ever connected.
pub fn xbox_driver_missing() -> bool {
    std::env::var_os("SystemRoot").is_some_and(|windows| {
        let inf = std::path::Path::new(&windows).join("INF");
        // A folder that can't be read says nothing about the driver.
        inf.join("hidvhf.inf").exists() && !inf.join("xinputhid.inf").exists()
    })
}

/// What is known of a stream's pads that games can't see.
pub(super) struct Sight {
    /// Whether this Windows lacks its driver for Xbox pads.
    pub(super) no_xbox_driver: bool,
    /// How a pad is looked at; tests answer instead.
    pub(super) look: fn(u16, bool) -> Option<Unseen>,
    watches: BTreeMap<u16, Watch>,
    /// Controllers with a pad games can't see.
    unseen: BTreeMap<u16, Unseen>,
    /// Controllers Automatic gave the XInput pad in place of an Xbox one.
    instead: BTreeSet<u16>,
}

/// A plugged pad whose device is looked at until games can see it.
struct Watch {
    slot: u16,
    profile: u16,
    due: Instant,
    looking: Option<JoinHandle<Option<Unseen>>>,
}

impl Sight {
    pub(super) fn new() -> Self {
        Self {
            no_xbox_driver: xbox_driver_missing(),
            look,
            watches: BTreeMap::new(),
            unseen: BTreeMap::new(),
            instead: BTreeSet::new(),
        }
    }
    /// Controller `id`'s pad was plugged. `instead`: Automatic took it because no game would see
    /// an Xbox one.
    pub(super) fn plugged(
        &mut self,
        id: u16,
        (slot, profile): (u16, u16),
        instead: bool,
        now: Instant,
        warnings: &Warnings,
    ) {
        self.forget(id);
        if instead {
            self.instead.insert(id);
        }
        if self.no_xbox_driver && is_xbox(profile) {
            // Nothing to wait for.
            self.unseen.insert(id, Unseen::NoXboxDriver);
        } else if !matches!(profile, XINPUT_X360 | VIGEM_X360 | VIGEM_DS4) {
            let watch = Watch {
                slot,
                profile,
                due: now + PATIENCE,
                looking: None,
            };
            self.watches.insert(id, watch);
        }
        self.tell(warnings);
    }
    /// Controller `id`'s pad was made again, as after a sleep.
    pub(super) fn replugged(&mut self, id: u16, pad: (u16, u16), warnings: &Warnings) {
        let instead = self.instead.contains(&id);
        self.plugged(id, pad, instead, Instant::now(), warnings);
    }
    /// Controller `id`'s pad is gone.
    pub(super) fn gone(&mut self, id: u16, warnings: &Warnings) {
        if self.forget(id) {
            self.tell(warnings);
        }
    }
    fn forget(&mut self, id: u16) -> bool {
        self.watches.remove(&id);
        // Both, whatever the first says.
        self.unseen.remove(&id).is_some() | self.instead.remove(&id)
    }
    /// Says which controllers games can't see, and which got another pad for that.
    pub(super) fn tell(&self, warnings: &Warnings) {
        for (code, text) in [
            ("input_xbox_unseen", unseen_text(&self.unseen, true)),
            ("input_pad_unseen", unseen_text(&self.unseen, false)),
            ("input_xbox_stand_in", instead_text(&self.instead)),
        ] {
            match text {
                Some(text) => warnings.set(code, text),
                None => warnings.clear(code),
            }
        }
    }
    /// Looks at the pads whose time has come. One that games can see isn't looked at again.
    pub(super) fn poll(&mut self, now: Instant, warnings: &Warnings) {
        let (look, unseen) = (self.look, &mut self.unseen);
        let mut changed = false;
        self.watches.retain(|&id, watch| {
            if let Some(looking) = watch.looking.take_if(|looking| looking.is_finished()) {
                let Some(why) = looking.join().ok().flatten() else {
                    changed |= unseen.remove(&id).is_some();
                    return false;
                };
                if unseen.insert(id, why) != Some(why) {
                    changed = true;
                    tracing::warn!(
                        controller = id,
                        slot = watch.slot,
                        ?why,
                        "games can't see this virtual controller"
                    );
                }
                watch.due = now + PATIENCE;
            } else if watch.looking.is_none() && now >= watch.due {
                let (slot, xbox) = (watch.slot, is_xbox(watch.profile));
                watch.due = now + PATIENCE;
                watch.looking = std::thread::Builder::new()
                    .name("pad-seen".into())
                    .spawn(move || look(slot, xbox))
                    .ok();
            }
            true
        });
        if changed {
            self.tell(warnings);
        }
    }
    #[cfg(test)]
    pub(super) fn looked(&self) -> bool {
        let mut looking = self.watches.values().filter_map(|w| w.looking.as_ref());
        looking.all(|looking| looking.is_finished())
    }
}

/// Why games can't see the pad in the driver's `slot`. None: they can, or Windows can't say.
pub(super) fn look(slot: u16, xbox: bool) -> Option<Unseen> {
    let driver = instances(&VHF_INTERFACE).into_iter().next()?;
    let name = format!("&{INSTANCE_ID_PREFIX}{slot}");
    let root = locate(&driver)?;
    let Some(pad) = children(root).into_iter().find(|&node| {
        id(node).is_some_and(|id| {
            id.to_ascii_uppercase()
                .ends_with(&name.to_ascii_uppercase())
        })
    }) else {
        return Some(Unseen::NotListed);
    };
    // The pad's own node carries HID, and each of its children is one device programs open.
    let devices = children(pad);
    if let Some(code) = problem(pad) {
        return Some(Unseen::Problem(code));
    }
    if devices.is_empty() {
        return Some(Unseen::NotListed);
    }
    let Some(&running) = devices.iter().find(|&&node| problem(node).is_none()) else {
        return problem(devices[0]).map(Unseen::Problem);
    };
    if !xbox {
        return None;
    }
    let instance: Vec<u16> = id(running)?.encode_utf16().chain([0]).collect();
    device_interfaces(&XUSB, Some(&instance))?
        .is_empty()
        .then_some(Unseen::NotXbox)
}

/// The instance IDs of the present devices that offer `interface`.
fn instances(interface: &windows::core::GUID) -> Vec<String> {
    butterpollo_win_pnp::device_access::instance_ids(interface).unwrap_or_default()
}

fn locate(instance: &str) -> Option<u32> {
    let instance: Vec<u16> = instance.encode_utf16().chain([0]).collect();
    let mut node = 0;
    // SAFETY: `instance` is terminated and `node` receives the answer.
    let found = unsafe {
        CM_Locate_DevNodeW(
            &mut node,
            PCWSTR(instance.as_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    };
    (found == CR_SUCCESS).then_some(node)
}

fn children(parent: u32) -> Vec<u32> {
    let mut found = Vec::new();
    let mut node = 0;
    // SAFETY: `node` receives the answer, and each node came from Windows.
    unsafe {
        let mut next = CM_Get_Child(&mut node, parent, 0);
        // The driver has 16 pads and three other devices.
        while next == CR_SUCCESS && found.len() < 64 {
            found.push(node);
            let last = node;
            next = CM_Get_Sibling(&mut node, last, 0);
        }
    }
    found
}

fn id(node: u32) -> Option<String> {
    let mut id = [0u16; 201];
    // SAFETY: the buffer is writable for its length, which holds the longest instance ID.
    let read = unsafe { CM_Get_Device_IDW(node, &mut id, 0) };
    let end = id.iter().position(|unit| *unit == 0)?;
    (read == CR_SUCCESS).then(|| String::from_utf16_lossy(&id[..end]))
}

/// The number Device Manager shows for a device that doesn't run.
fn problem(node: u32) -> Option<u32> {
    let (_, problem) = devnode_status(node).ok()?;
    (problem.0 != 0).then_some(problem.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_input_policy::input_policy::{VHF_DS4, VHF_XBOX_SERIES};

    /// Polls at `now` until the looks that start there have answered.
    fn answered(sight: &mut Sight, now: Instant, warnings: &Warnings) -> Vec<String> {
        sight.poll(now, warnings);
        while !sight.looked() {
            std::thread::yield_now();
        }
        sight.poll(now, warnings);
        let mut told: Vec<_> = warnings.snapshot().into_iter().map(|w| w.code).collect();
        told.sort();
        told
    }

    #[test]
    fn a_pad_windows_never_shows_is_told_after_its_time_and_until_it_appears() {
        fn unseen(slot: u16, xbox: bool) -> Option<Unseen> {
            assert_eq!(slot == 3, xbox, "each pad by its own slot");
            Some(if xbox {
                Unseen::NotXbox
            } else {
                Unseen::Problem(28)
            })
        }
        let (start, warnings) = (Instant::now(), Warnings::default());
        let mut sight = Sight::new();
        (sight.no_xbox_driver, sight.look) = (false, unseen);
        sight.plugged(0, (3, VHF_XBOX_SERIES), false, start, &warnings);
        sight.plugged(1, (5, VHF_DS4), false, start, &warnings);
        assert!(answered(&mut sight, start + PATIENCE / 2, &warnings).is_empty());
        let told = answered(&mut sight, start + PATIENCE, &warnings);
        assert_eq!(told, ["input_pad_unseen", "input_xbox_unseen"]);
        // Late, but there: nothing is said any more, and nobody looks again.
        sight.look = |_, _| None;
        assert!(answered(&mut sight, start + PATIENCE * 2, &warnings).is_empty());
        assert!(sight.watches.is_empty());
    }

    #[test]
    fn a_pad_that_left_is_not_told() {
        let (now, warnings) = (Instant::now(), Warnings::default());
        let mut sight = Sight::new();
        sight.no_xbox_driver = true;
        sight.plugged(0, (0, VHF_XBOX_SERIES), false, now, &warnings);
        sight.plugged(1, (1, XINPUT_X360), true, now, &warnings);
        assert_eq!(
            warnings.snapshot().len(),
            2,
            "at once: there is nothing to wait for"
        );
        // A stream that takes the pads over starts with no warnings.
        let next = Warnings::default();
        sight.tell(&next);
        assert_eq!(next.snapshot().len(), 2);
        sight.gone(0, &next);
        sight.gone(1, &next);
        assert!(next.snapshot().is_empty());
    }

    #[test]
    fn windows_10_and_11_have_the_driver() {
        let kind = crate::steam::registry_string(
            windows::Win32::System::Registry::HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "InstallationType",
        );
        if kind.as_deref() == Some("Client") {
            assert!(!xbox_driver_missing());
        }
    }
}
