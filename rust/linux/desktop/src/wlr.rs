//! Displays through `wlr-output-management`: sway, Hyprland, niri, river, COSMIC and others.
use crate::heads::{APPLY, Change, Head, Mode, name_primary, nearest};
use anyhow::{Context, Result, bail};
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
    /// The number of its last event.
    told: u64,
}
struct KnownMode {
    proxy: ZwlrOutputModeV1,
    mode: Mode,
    preferred: bool,
}
/// Hyprland sends no `Done` after it changed a display's mode or position. The events of one change
/// arrive together: after this long without another they are all here.
const QUIET: Duration = Duration::from_millis(30);
/// The same where a `Done` is due, in case it never comes.
const OVERDUE: Duration = Duration::from_millis(300);
/// How long a layout may keep changing before a caller gives up on it.
const SETTLE: Duration = Duration::from_millis(500);
/// A layout that turned out to be the one before gets no `Done`.
const ANSWER: Duration = Duration::from_millis(100);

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
    /// How many events there were, and the last one that a `Done` closed.
    events: u64,
    answered: u64,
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
    fn head(&self, name: &str) -> Option<&KnownHead> {
        self.heads.iter().find(|known| known.head.name == name)
    }
    /// Whether the displays are on and off as `changes` have it.
    fn switched(&self, changes: &[Change]) -> bool {
        self.pending.is_none()
            && changes.iter().all(|change| {
                let on = self.head(&change.name).map(|known| known.head.enabled);
                change.enabled.is_none() || on.is_none() || on == change.enabled
            })
    }
    /// Whether the layout that `changes` led to is here. A compositor may take another value than
    /// the one asked for. Its answer is what came after the event `before`: on Hyprland all of the
    /// display in one go, elsewhere what a `Done` closed.
    fn shows(&self, changes: &[Change], before: u64, hyprland: bool) -> bool {
        self.switched(changes)
            && changes.iter().all(|change| {
                let mut heads = self.published.iter();
                let Some(head) = heads.find(|head| head.name == change.name) else {
                    return true;
                };
                let told = self.head(&change.name).map_or(0, |known| known.told);
                let asked = Change {
                    enabled: change.enabled,
                    mode: change.mode,
                    position: change.position,
                    scale: change.scale,
                    transform: change.transform,
                    ..Change::of(&change.name)
                };
                (if hyprland { told } else { self.answered }) > before || asked.met_by(head)
            })
    }
}
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    hyprland: bool,
}
impl Shared {
    /// Waits until `met`, the compositor leaves or `timeout` is over. Events that stay without a
    /// `Done` are published once it is quiet.
    fn wait(&self, timeout: Duration, met: impl Fn(&State) -> bool) -> MutexGuard<'_, State> {
        let end = Instant::now() + timeout;
        let quiet = if self.hyprland { QUIET } else { OVERDUE };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let now = Instant::now();
            if state.pending.is_some_and(|last| last + quiet <= now) {
                state.publish();
            }
            if state.closed || now >= end || met(&state) {
                return state;
            }
            let next = state.pending.map_or(end, |last| end.min(last + quiet));
            state = self
                .changed
                .wait_timeout(state, next.saturating_duration_since(now))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
    /// The state without a change under way, if there is one in time.
    fn settled(&self) -> MutexGuard<'_, State> {
        self.wait(SETTLE, |state| state.pending.is_none())
    }
}
struct Watcher(Arc<Shared>);
impl Watcher {
    fn with<R>(&self, change: impl FnOnce(&mut State) -> R) -> R {
        change(&mut self.0.state.lock().unwrap_or_else(PoisonError::into_inner))
    }
    fn update(&self, change: impl FnOnce(&mut State)) {
        let first = self.with(|state| {
            state.events += 1;
            change(state);
            state.pending.replace(Instant::now()).is_none()
        });
        // Whoever waits has to look again once it is quiet.
        if first {
            self.0.changed.notify_all();
        }
    }
    fn head(&self, proxy: &ZwlrOutputHeadV1, change: impl FnOnce(&mut KnownHead)) {
        self.update(|state| {
            if let Some(known) = state.heads.iter_mut().find(|k| k.proxy == *proxy) {
                known.told = state.events;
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
                    told: state.events,
                });
            }),
            zwlr_output_manager_v1::Event::Done { serial } => {
                this.with(|state| {
                    state.serial = serial;
                    if state.pending.is_some() {
                        state.answered = state.events;
                    }
                    state.publish();
                });
                this.0.changed.notify_all();
            }
            zwlr_output_manager_v1::Event::Finished => {
                this.with(|state| state.closed = true);
                this.0.changed.notify_all();
            }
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
    let hyprland = crate::desktop_names().iter().any(|name| name == "hyprland");
    discover(crate::connect()?, hyprland)
}
fn discover(connection: Connection, hyprland: bool) -> Result<Arc<Link>> {
    let mut events = connection.new_event_queue();
    let queue = events.handle();
    connection.display().get_registry(&queue, ());
    let shared = Arc::new(Shared {
        state: Mutex::default(),
        changed: Condvar::new(),
        hyprland,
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
pub(crate) fn heads() -> Result<Vec<Head>> {
    let link = link()?;
    let heads = link.shared.settled().published.clone();
    if link.shared.hyprland {
        return Ok(in_their_modes(
            &heads,
            &crate::outputs().unwrap_or_default(),
        ));
    }
    Ok(heads)
}
pub(crate) fn apply(plan: &crate::heads::Plan<'_>) -> Result<()> {
    let link = link()?;
    if link.shared.hyprland {
        let outputs = crate::outputs().unwrap_or_default();
        return apply_on(&link, &|heads| plan(&in_their_modes(heads, &outputs)));
    }
    apply_on(&link, plan)
}
/// Hyprland does not tell of a mode that a display does not list, as most of a virtual display are:
/// the display keeps the one before here. Its output has the real one.
fn in_their_modes(heads: &[Head], outputs: &[crate::Output]) -> Vec<Head> {
    let mut heads = heads.to_vec();
    for head in heads.iter_mut().filter(|head| head.enabled) {
        let output = outputs.iter().find(|output| output.name == head.name);
        let Some(output) = output.filter(|output| output.mode.0 > 0 && output.refresh_mhz > 0)
        else {
            continue;
        };
        let real = Change {
            mode: Some(Mode {
                width: output.mode.0,
                height: output.mode.1,
                refresh_mhz: output.refresh_mhz,
            }),
            ..Change::of(&head.name)
        };
        if !real.met_by(head) {
            head.mode = real.mode;
        }
    }
    heads
}
fn apply_on(link: &Link, plan: &crate::heads::Plan<'_>) -> Result<()> {
    // A display that comes or goes meanwhile outdates the configuration.
    for _ in 0..4 {
        let (done, outcome) = mpsc::channel();
        let (serial, before, changes) = {
            // Events before Done belong to the next serial. Never submit
            // their head objects under the previous serial. A compositor that
            // sends its Done late cancels the configuration.
            let state = link.shared.settled();
            if state.closed || state.pending.is_some() {
                bail!("the displays kept changing while the layout was applied");
            }
            let changes = plan(&state.published)?;
            if changes.is_empty() {
                return Ok(());
            }
            let manager = state.manager.as_ref().context("the compositor left")?;
            let configuration = manager.create_configuration(state.serial, &link.queue, done);
            for known in &state.heads {
                let change = changes.iter().find(|c| c.name == known.head.name);
                configure(link, &state, &configuration, known, change)?;
            }
            configuration.apply();
            (state.serial, state.events, changes)
        };
        link.connection.flush()?;
        match outcome
            .recv_timeout(APPLY)
            .context("the compositor did not answer a display change")?
        {
            Outcome::Taken => {
                // The change is reported as events of its own, on Hyprland only after this answer;
                // what follows reads them.
                let hyprland = link.shared.hyprland;
                drop(link.shared.wait(SETTLE, |state| state.switched(&changes)));
                let rest = if hyprland { SETTLE } else { ANSWER };
                drop(
                    link.shared
                        .wait(rest, |state| state.shows(&changes, before, hyprland)),
                );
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
    change: Option<&Change>,
) -> Result<()> {
    if !change
        .and_then(|change| change.enabled)
        .unwrap_or(known.head.enabled)
    {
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
        let listed: Vec<Mode> = own.iter().map(|mode| mode.mode).collect();
        let near = nearest(&listed, wanted)
            .filter(|mode| mode.refresh_mhz.abs_diff(wanted.refresh_mhz) <= 5);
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
