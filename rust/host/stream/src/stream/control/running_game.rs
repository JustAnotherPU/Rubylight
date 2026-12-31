//! Which Steam game a stream shows (0x555D), so that Steam on the player's device can use that
//! game's controller layout. Only for a launch that asked and plays at the PC
//! (`extensions::running_game_stream`): the game Steam says runs, and until Steam has named one,
//! the game the launch started.

use super::super::*;
use super::peer::ControlPeer;
use super::socket::ControlSocket;
use rubylight_protocol::running_game::{RUNNING_GAME_MESSAGE_TYPE, encode, is_store_number};
use std::sync::atomic::AtomicU64;

/// How often the PC's Steam is asked. A game takes seconds to start.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// Asks Steam off the control thread for as long as the peer holds it.
struct Watch(Arc<AtomicU64>);

/// Steam was not asked yet.
const UNASKED: u64 = u64::MAX;
/// Steam doesn't say, as on a Mac.
const SILENT: u64 = u64::MAX - 1;

impl Watch {
    fn start() -> std::io::Result<Self> {
        let app = Arc::new(AtomicU64::new(UNASKED));
        let told = app.clone();
        std::thread::Builder::new()
            .name("running-game".into())
            .spawn(move || {
                while Arc::strong_count(&told) > 1 {
                    let app = butterpollo_win_io::steam::account::running_app();
                    told.store(app.map_or(SILENT, u64::from), Ordering::Release);
                    std::thread::sleep(LOOK_EVERY);
                }
            })?;
        Ok(Self(app))
    }
}

/// One peer's running game: whether its stream asked, what Steam said last, and whether it ever
/// named a game.
#[derive(Default)]
pub(in crate::stream) struct PeerGame {
    checked: bool,
    watch: Option<Watch>,
    heard: Option<u64>,
    named: bool,
}

impl PeerGame {
    /// What the device is told when Steam says `steam` and the launch started the game `own`.
    /// With `others` playing in the background, Steam's game may be theirs.
    fn shown(&mut self, steam: u64, own: Option<u32>, others: bool) -> Option<u32> {
        match u32::try_from(steam) {
            Ok(app) if app != 0 && !others => {
                self.named = true;
                // Not one that was added to this PC's Steam by hand.
                is_store_number(app).then_some(app)
            }
            _ if self.named && !others => None,
            _ => own,
        }
    }
}

pub(super) fn send(
    h: &Shared,
    host: &mut Host<ControlSocket>,
    peer_id: PeerID,
    p: &mut ControlPeer,
    s: &Arc<Session>,
) {
    if !p.running_game.checked {
        p.running_game.checked = true;
        if p.config(h, s)
            .is_ok_and(|config| crate::extensions::running_game_stream(&config, &s.launch))
        {
            p.running_game.watch = Watch::start()
                .inspect_err(|error| tracing::warn!(%error, "the running game is not watched"))
                .ok();
        }
    }
    let Some(watch) = &p.running_game.watch else {
        return;
    };
    let steam = watch.0.load(Ordering::Acquire);
    if steam == UNASKED || p.running_game.heard == Some(steam) {
        return;
    }
    let own = h
        .apps
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|app| app.id() == s.launch.app_id)
        .and_then(butterpollo_session::native::steam_app_id);
    let app = p.running_game.shown(steam, own, others_play(h, s));
    // A failed send leaves it due on the next pass.
    if let Ok(message) = p.encrypt(s, RUNNING_GAME_MESSAGE_TYPE, &encode(app))
        && host
            .peer_mut(peer_id)
            .send(0, &Packet::new(message, PacketKind::Reliable))
            .is_ok()
    {
        p.running_game.heard = Some(steam);
    }
}

/// Whether another device plays a game of its own beside this stream.
fn others_play(h: &Shared, own: &Session) -> bool {
    let sessions = h.sessions.lock().unwrap_or_else(PoisonError::into_inner);
    sessions.active.values().any(|other| {
        other.launch.id != own.launch.id
            && (other.launch.runs_apart() || other.launch.background == Some(true))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORTAL: Option<u32> = Some(620);

    #[test]
    fn the_launchs_game_counts_until_steam_names_one() {
        let mut game = PeerGame::default();
        assert_eq!(game.shown(0, PORTAL, false), PORTAL);
        assert_eq!(game.shown(620, PORTAL, false), PORTAL);
        // Another game was started on the PC, then none runs: not the launch's either.
        assert_eq!(game.shown(730, PORTAL, false), Some(730));
        assert_eq!(game.shown(0, PORTAL, false), None);
    }

    #[test]
    fn a_pc_whose_steam_says_nothing_tells_the_launchs_game() {
        assert_eq!(PeerGame::default().shown(SILENT, PORTAL, false), PORTAL);
        assert_eq!(PeerGame::default().shown(SILENT, None, false), None);
    }

    #[test]
    fn a_game_added_by_hand_has_no_number_another_device_knows() {
        let mut game = PeerGame::default();
        assert_eq!(game.shown(2_476_007_538, None, false), None);
    }

    #[test]
    fn a_game_somebody_else_plays_in_the_background_is_never_told() {
        let mut game = PeerGame::default();
        assert_eq!(game.shown(730, PORTAL, true), PORTAL);
        assert_eq!(game.shown(730, None, true), None);
    }
}
