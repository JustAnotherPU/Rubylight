//! Displays through `wlr-output-management`: sway, Hyprland, niri, river, COSMIC and others.
use crate::{
    Output,
    heads::{APPLY, Change, Head, Mode, from_output, name_primary, nearest},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc},
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    backend::ObjectId,
    delegate_noop, event_created_child,
    protocol::wl_registry::{self, WlRegistry},
};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1,
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};

struct KnownHead {
    proxy: ZwlrOutputHeadV1,
    head: Head,
    modes: Vec<ZwlrOutputModeV1>,
    current: Option<ObjectId>,
}
struct KnownMode {
    proxy: ZwlrOutputModeV1,
    mode: Mode,
    preferred: bool,
}
/// How long a layout may keep changing, and a change that was taken may be on its way.
const SETTLE: Duration = Duration::from_millis(500);
/// A `Done` that is missing for this long does not come any more.
const OVERDUE: Duration = Duration::from_millis(300);
/// The outputs of a changed layout arrive together: after this long without another, all are here.
const QUIET: Duration = Duration::from_millis(30);
/// Outputs that have not changed by then stay as they are.
const SAME: Duration = Duration::from_millis(100);
/// How often Hyprland is asked for a frame while it has not answered.
const FRAME: Duration = Duration::from_millis(50);

/// What the compositor said last, complete as of `serial`.
#[derive(Default)]
struct State {
    manager: Option<ZwlrOutputManagerV1>,
    heads: Vec<KnownHead>,
    modes: Vec<KnownMode>,
    serial: u32,
    published: Vec<Head>,
    /// When the last event came that no `Done` has followed yet.
    pending: Option<Instant>,
    closed: bool,
}
impl State {
    fn read(&self) -> Vec<Head> {
        let mode = |id: &ObjectId| self.modes.iter().find(|mode| mode.proxy.id() == *id);
        let mut heads: Vec<Head> = self
            .heads
            .iter()
            .map(|known| {
                let own: Vec<_> = known.modes.iter().filter_map(|m| mode(&m.id())).collect();
                let current = known.current.as_ref().and_then(mode).map(|mode| mode.mode);
                Head {
                    modes: own.iter().map(|mode| mode.mode).collect(),
                    preferred: own.iter().find(|m| m.preferred).map(|m| m.mode),
                    // A custom mode is not among the head's own.
                    mode: current.filter(|_| known.head.enabled),
                    ..known.head.clone()
                }
            })
            .collect();
        name_primary(&mut heads);
        heads
    }
    fn publish(&mut self) {
        self.pending = None;
        self.published = self.read();
    }
    fn lists(&self, outputs: &[Output]) -> bool {
        let listed = |name: &str| self.published.iter().any(|head| head.name == name);
        outputs
            .iter()
            // Hyprland's stand-in while there is no display.
            .all(|output| output.name == "FALLBACK" || listed(&output.name))
    }
}
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}
impl Shared {
    /// Waits until `met`, the compositor leaves or `timeout` is over.
    fn wait(&self, timeout: Duration, met: impl Fn(&State) -> bool) -> MutexGuard<'_, State> {
        let end = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let now = Instant::now();
            if state.pending.is_some_and(|last| last + OVERDUE <= now) {
                state.publish();
            }
            if state.closed || now >= end || met(&state) {
                return state;
            }
            let next = state.pending.map_or(end, |last| end.min(last + OVERDUE));
            state = self
                .changed
                .wait_timeout(state, next.saturating_duration_since(now))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}
struct Watcher(Arc<Shared>);
impl Watcher {
    fn with<R>(&self, change: impl FnOnce(&mut State) -> R) -> R {
        change(&mut self.0.state.lock().unwrap_or_else(PoisonError::into_inner))
    }
    fn update(&self, change: impl FnOnce(&mut State)) {
        self.with(|state| {
            state.pending = Some(Instant::now());
            change(state);
        });
    }
    fn head(&self, proxy: &ZwlrOutputHeadV1, change: impl FnOnce(&mut KnownHead)) {
        self.update(|state| {
            if let Some(known) = state.heads.iter_mut().find(|k| k.proxy == *proxy) {
                change(known);
            }
        });
    }
}
impl Dispatch<WlRegistry, ()> for Watcher {
    fn event(
        this: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwlr_output_manager_v1"
        {
            let manager = registry.bind(name, version.min(4), queue, ());
            this.with(|state| state.manager = Some(manager));
        }
    }
}
impl Dispatch<ZwlrOutputManagerV1, ()> for Watcher {
    fn event(
        this: &mut Self,
        _: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => this.update(|state| {
                state.heads.push(KnownHead {
                    proxy: head,
                    head: Head {
                        scale: 1.,
                        ..Default::default()
                    },
                    modes: vec![],
                    current: None,
                });
            }),
            zwlr_output_manager_v1::Event::Done { serial } => {
                this.with(|state| {
                    state.serial = serial;
                    state.publish();
                });
                this.0.changed.notify_all();
            }
            zwlr_output_manager_v1::Event::Finished => this.with(|state| state.closed = true),
            _ => {}
        }
    }
    event_created_child!(Watcher, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}
impl Dispatch<ZwlrOutputHeadV1, ()> for Watcher {
    fn event(
        this: &mut Self,
        proxy: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_output_head_v1::Event;
        if matches!(event, Event::Finished) {
            this.update(|state| state.heads.retain(|known| known.proxy != *proxy));
            if proxy.version() >= 3 {
                proxy.release();
            }
            return;
        }
        this.head(proxy, |known| match event {
            Event::Name { name } => known.head.name = name,
            Event::Description { description } => known.head.description = description,
            Event::Make { make } => known.head.make = make,
            Event::Model { model } => known.head.model = model,
            Event::SerialNumber { serial_number } => known.head.serial = serial_number,
            Event::Mode { mode } => known.modes.push(mode),
            Event::Enabled { enabled } => known.head.enabled = enabled != 0,
            Event::CurrentMode { mode } => known.current = Some(mode.id()),
            Event::Position { x, y } => known.head.position = (x, y),
            Event::Transform { transform } => {
                known.head.transform = match transform {
                    WEnum::Value(value) => value as u32,
                    WEnum::Unknown(value) => value,
                }
            }
            Event::Scale { scale } => known.head.scale = scale,
            _ => {}
        });
    }
    event_created_child!(Watcher, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}
impl Dispatch<ZwlrOutputModeV1, ()> for Watcher {
    fn event(
        this: &mut Self,
        proxy: &ZwlrOutputModeV1,
        event: zwlr_output_mode_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_output_mode_v1::Event;
        this.update(|state| {
            if matches!(event, Event::Finished) {
                state.modes.retain(|known| known.proxy != *proxy);
                for head in &mut state.heads {
                    head.modes.retain(|mode| mode != proxy);
                }
                if proxy.version() >= 3 {
                    proxy.release();
                }
                return;
            }
            let at = state.modes.iter().position(|known| known.proxy == *proxy);
            let at = at.unwrap_or_else(|| {
                state.modes.push(KnownMode {
                    proxy: proxy.clone(),
                    mode: Mode::default(),
                    preferred: false,
                });
                state.modes.len() - 1
            });
            let known = &mut state.modes[at];
            match event {
                Event::Size { width, height } => {
                    (known.mode.width, known.mode.height) = (width as u32, height as u32);
                }
                Event::Refresh { refresh } => known.mode.refresh_mhz = refresh as u32,
                Event::Preferred => known.preferred = true,
                _ => {}
            }
        });
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    Taken,
    Refused,
    Outdated,
}
impl Dispatch<ZwlrOutputConfigurationV1, mpsc::Sender<Outcome>> for Watcher {
    fn event(
        _: &mut Self,
        proxy: &ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        done: &mpsc::Sender<Outcome>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let outcome = match event {
            zwlr_output_configuration_v1::Event::Succeeded => Outcome::Taken,
            zwlr_output_configuration_v1::Event::Cancelled => Outcome::Outdated,
            _ => Outcome::Refused,
        };
        proxy.destroy();
        let _ = done.send(outcome);
    }
}
delegate_noop!(Watcher: ignore ZwlrOutputConfigurationHeadV1);

struct Link {
    shared: Arc<Shared>,
    connection: Connection,
    queue: QueueHandle<Watcher>,
}
static LINK: crate::discovery::Discovery<Link> = crate::discovery::Discovery::new();

fn link() -> Result<Arc<Link>> {
    LINK.get(
        Instant::now() + Duration::from_millis(250),
        |link| {
            !link
                .shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .closed
        },
        open_link,
    )
}
fn open_link() -> Result<Arc<Link>> {
    discover(crate::connect()?)
}
fn discover(connection: Connection) -> Result<Arc<Link>> {
    let mut events = connection.new_event_queue();
    let queue = events.handle();
    connection.display().get_registry(&queue, ());
    let shared = Arc::new(Shared {
        state: Mutex::default(),
        changed: Condvar::new(),
    });
    let mut watcher = Watcher(shared.clone());
    // Globals, then the heads with their modes.
    events.roundtrip(&mut watcher)?;
    if watcher.with(|state| state.manager.is_none()) {
        bail!("the compositor has no wlr-output-management");
    }
    events.roundtrip(&mut watcher)?;
    let link = Arc::new(Link {
        shared: shared.clone(),
        connection,
        queue,
    });
    std::thread::Builder::new()
        .name("displays".into())
        .spawn(move || {
            while events.blocking_dispatch(&mut watcher).is_ok() {}
            watcher.with(|state| state.closed = true);
            shared.changed.notify_all();
        })?;
    Ok(link)
}
pub(crate) fn available() -> bool {
    link().is_ok()
}
/// Hyprland tells `wlr-output-management` of a changed display late, with the values from before, or
/// not at all, and ends none of it with a `Done`. Only its list of displays is right; their state
/// is what the outputs have.
#[derive(Clone, Copy)]
struct Hyprland<'a> {
    outputs: &'a crate::Shared,
    /// Has it draw a frame.
    draw: &'a dyn Fn() -> Result<()>,
    /// How long it may take to answer.
    patience: Duration,
}
fn hyprland() -> bool {
    crate::desktop_names().iter().any(|name| name == "hyprland")
}
pub(crate) fn heads() -> Result<Vec<Head>> {
    let link = link()?;
    if hyprland() {
        let outputs = crate::outputs()?;
        // A new display has its output first.
        let state = link.shared.wait(SETTLE, |state| state.lists(&outputs));
        return Ok(as_shown(&state.published, &outputs));
    }
    let state = link.shared.state.lock();
    Ok(state
        .unwrap_or_else(PoisonError::into_inner)
        .published
        .clone())
}
pub(crate) fn apply(plan: &crate::heads::Plan<'_>) -> Result<()> {
    let link = link()?;
    if !hyprland() {
        return apply_on(&link, None, plan);
    }
    let hyprland = Hyprland {
        outputs: &*crate::watch()?,
        draw: &crate::windows::hyprland_draw,
        patience: APPLY,
    };
    apply_on(&link, Some(hyprland), plan)
}
/// `heads` in the state that `outputs` have. A display without an output is off.
fn as_shown(heads: &[Head], outputs: &[Output]) -> Vec<Head> {
    let mut heads: Vec<Head> = heads
        .iter()
        .map(|head| {
            let Some(output) = outputs.iter().find(|output| output.name == head.name) else {
                return Head {
                    enabled: false,
                    mode: None,
                    primary: false,
                    ..head.clone()
                };
            };
            let now = from_output(output);
            // The listed mode, which can be a rounding apart.
            let listed = now.mode.and_then(|mode| listed(&head.modes, mode));
            Head {
                enabled: true,
                mode: listed.or(now.mode),
                position: now.position,
                scale: now.scale,
                transform: now.transform,
                primary: false,
                ..head.clone()
            }
        })
        .collect();
    name_primary(&mut heads);
    heads
}
fn listed(modes: &[Mode], wanted: Mode) -> Option<Mode> {
    nearest(modes, wanted).filter(|mode| mode.refresh_mhz.abs_diff(wanted.refresh_mhz) <= 5)
}
/// Whether `outputs` have all that `changes` ask for, a scale only if it `counts`.
fn in_force(changes: &[Change], outputs: &[Output], counts: bool) -> bool {
    changes.iter().all(|change| {
        let Some(output) = outputs.iter().find(|output| output.name == change.name) else {
            return change.enabled == Some(false);
        };
        let asked = Change {
            scale: change.scale.filter(|_| counts),
            // An output does not tell of these.
            primary: None,
            hdr: None,
            native_sdr: false,
            ..change.clone()
        };
        asked.met_by(&from_output(output))
    })
}
/// Waits until the outputs, which were `seen` before, have what was asked for. Hyprland rounds a
/// scale that does not fit the display; anything else that is missing is an error.
fn arrive(outputs: &crate::Shared, changes: &[Change], mut seen: Vec<Output>) -> Result<()> {
    let end = Instant::now() + SETTLE;
    let mut rest = Instant::now() + SAME;
    loop {
        let now = outputs.wait_until(rest, |now| *now != seen || in_force(changes, now, true));
        if let Some(now) = now {
            if in_force(changes, &now, true) {
                return Ok(());
            }
            seen = now;
            rest = end.min(Instant::now() + QUIET);
        } else if in_force(changes, &seen, false) {
            tracing::info!(?changes, "Hyprland gave a display another scale");
            return Ok(());
        } else {
            ensure!(
                rest < end,
                "Hyprland took a display change but did not carry it out"
            );
            rest = end;
        }
    }
}
/// Hyprland makes a change with the next frame it draws, and draws none while nothing moves.
fn answer(outcome: &mpsc::Receiver<Outcome>, hyprland: Option<Hyprland<'_>>) -> Result<Outcome> {
    let end = Instant::now() + hyprland.map_or(APPLY, |hyprland| hyprland.patience);
    loop {
        let drawn = hyprland.map_or(Ok(()), |hyprland| (hyprland.draw)());
        let left = end.saturating_duration_since(Instant::now());
        let wait = hyprland.map_or(left, |_| left.min(FRAME));
        match outcome.recv_timeout(wait) {
            Err(mpsc::RecvTimeoutError::Timeout) if wait < left => {}
            answer => {
                return answer.with_context(|| match drawn {
                    Ok(()) => "the compositor did not answer a display change".to_owned(),
                    Err(error) => format!(
                        "the compositor did not answer a display change, nor draw: {error:#}"
                    ),
                });
            }
        }
    }
}
/// Hyprland keeps a change it has not answered, and makes it with its next frame, whenever that is.
/// After a launch that failed over it, the PC's own display would go off. Each display that was on
/// `before` gets its state back. One that was to be switched on may still come.
fn take_back(link: &Link, changes: &[Change], before: &[Head]) -> Result<()> {
    let state = link.shared.state.lock();
    let state = state.unwrap_or_else(PoisonError::into_inner);
    let manager = state.manager.as_ref().context("the compositor left")?;
    let (done, _) = mpsc::channel();
    let configuration = manager.create_configuration(state.serial, &link.queue, done);
    for known in &state.heads {
        let name = &known.head.name;
        let head = before.iter().find(|head| head.name == *name);
        let Some(head) = head.filter(|head| head.enabled) else {
            continue;
        };
        if changes.iter().any(|change| change.name == *name) {
            let old = Change {
                mode: head.mode,
                position: Some(head.position),
                scale: Some(head.scale),
                transform: Some(head.transform),
                ..Change::of(name)
            };
            configure(link, &state, &configuration, known, true, Some(&old))?;
        }
    }
    configuration.apply();
    drop(state);
    Ok(link.connection.flush()?)
}
fn apply_on(
    link: &Link,
    hyprland: Option<Hyprland<'_>>,
    plan: &crate::heads::Plan<'_>,
) -> Result<()> {
    // A display that comes or goes meanwhile outdates the configuration.
    for _ in 0..4 {
        let (done, outcome) = mpsc::channel();
        let outputs = hyprland.map(|hyprland| hyprland.outputs.lock().outputs.clone());
        let (serial, before, changes) = {
            // Events before Done belong to the next serial. Never submit
            // their head objects under the previous serial. Hyprland has no
            // use for the serial, and sends no Done.
            let state = link.shared.wait(SETTLE, |state| match &outputs {
                Some(outputs) => state.lists(outputs),
                None => state.pending.is_none(),
            });
            if state.closed || (outputs.is_none() && state.pending.is_some()) {
                bail!("the displays kept changing while the layout was applied");
            }
            let before = match &outputs {
                Some(outputs) => as_shown(&state.published, outputs),
                None => state.published.clone(),
            };
            let changes = plan(&before)?;
            if changes.is_empty() {
                return Ok(());
            }
            let manager = state.manager.as_ref().context("the compositor left")?;
            let configuration = manager.create_configuration(state.serial, &link.queue, done);
            for known in &state.heads {
                let change = changes.iter().find(|c| c.name == known.head.name);
                let on = match change.and_then(|change| change.enabled) {
                    Some(on) => on,
                    None if outputs.is_none() => known.head.enabled,
                    // Hyprland leaves a display alone that is not mentioned. Whether it is on,
                    // `known` may have wrong.
                    None if change.is_none() => continue,
                    // A change is left only for a display that is on.
                    None => true,
                };
                configure(link, &state, &configuration, known, on, change)?;
            }
            configuration.apply();
            (state.serial, before, changes)
        };
        link.connection.flush()?;
        let outcome = answer(&outcome, hyprland).or_else(|error| {
            if hyprland.is_some() {
                take_back(link, &changes, &before)?;
            }
            Err(error)
        })?;
        match outcome {
            Outcome::Taken => {
                if let (Some(hyprland), Some(outputs)) = (hyprland, outputs) {
                    return arrive(hyprland.outputs, &changes, outputs);
                }
                // The change is reported as events of its own; what follows reads them.
                drop(link.shared.wait(SETTLE, |state| {
                    changes.iter().all(|change| {
                        state
                            .published
                            .iter()
                            .find(|head| head.name == change.name)
                            .is_none_or(|head| change.enabled.is_none_or(|on| on == head.enabled))
                    })
                }));
                return Ok(());
            }
            Outcome::Refused => bail!("the compositor refused the display layout"),
            Outcome::Outdated => {
                drop(link.shared.wait(SETTLE, |state| state.serial != serial));
            }
        }
    }
    bail!("the displays kept changing while the layout was applied")
}
fn configure(
    link: &Link,
    state: &State,
    configuration: &ZwlrOutputConfigurationV1,
    known: &KnownHead,
    on: bool,
    change: Option<&Change>,
) -> Result<()> {
    if !on {
        configuration.disable_head(&known.proxy);
        return Ok(());
    }
    let head = configuration.enable_head(&known.proxy, &link.queue, ());
    let Some(change) = change else {
        return Ok(());
    };
    if let Some(wanted) = change.mode {
        let own: Vec<_> = known
            .modes
            .iter()
            .filter_map(|mode| state.modes.iter().find(|known| known.proxy == *mode))
            .collect();
        let modes: Vec<Mode> = own.iter().map(|mode| mode.mode).collect();
        let near = listed(&modes, wanted);
        match near.and_then(|near| own.iter().find(|mode| mode.mode == near)) {
            Some(mode) => head.set_mode(&mode.proxy),
            None => head.set_custom_mode(
                wanted.width as i32,
                wanted.height as i32,
                wanted.refresh_mhz as i32,
            ),
        }
    }
    if let Some((x, y)) = change.position {
        head.set_position(x, y);
    }
    if let Some(scale) = change.scale {
        head.set_scale(scale);
    }
    if let Some(turn) = change
        .transform
        .and_then(|turn| wayland_client::protocol::wl_output::Transform::try_from(turn).ok())
    {
        head.set_transform(turn);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
