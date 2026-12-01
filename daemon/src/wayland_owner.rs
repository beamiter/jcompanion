//! Read-only native Wayland location association. It is never a body grant or
//! retirement receipt, and none of its challenges are persisted.
use super::{Peer, Phase, Reply, State, Token};
use std::collections::HashMap;
use std::io;

const DESKTOP_PREFIX: &str = "jwm-desktop-wayland-owner-v1-";
const REGISTER_NS: u64 = 2_000_000_000;

struct Registration {
    challenge: String,
    expires_at_ns: u64,
    bound: bool,
}

#[derive(Default)]
pub(super) struct Authority {
    desktop: Option<u64>,
    active: Option<Token>,
    registration: Option<Registration>,
    attempted: bool,
}

fn usable(state: &State) -> bool {
    state.desktop_observed && state.desktop_known && !state.locked
}

pub(super) fn trusted_desktop(peer: &Peer) -> bool {
    if !peer.desktop_authorized || peer.delivery_failed {
        return false;
    }
    peer.native_owner
        .zip(peer.desktop.as_deref())
        .is_some_and(|(owner, source)| {
            source.strip_prefix(DESKTOP_PREFIX) == Some(owner.pid.to_string().as_str())
        })
}

impl Authority {
    pub fn observe_desktop(&mut self, id: u64, peer: &Peer) {
        if trusted_desktop(peer) && self.desktop != Some(id) {
            self.desktop = Some(id);
            self.registration = None;
            self.attempted = false;
        }
    }

    pub fn disconnected(&mut self, id: u64) {
        if self.desktop == Some(id) {
            self.desktop = None;
            self.registration = None;
            self.attempted = false;
        }
    }

    fn desktop_live(peers: &HashMap<u64, Peer>, id: u64) -> bool {
        // Identity is immutable after the authenticated desktop handshake.
        // Only delivery liveness needs checking on the ordinary daemon tick.
        peers.get(&id).is_some_and(|peer| !peer.delivery_failed)
    }

    pub fn refresh(&mut self, state: &State, peers: &mut HashMap<u64, Peer>) -> io::Result<()> {
        let Some(desktop_id) = self.desktop else {
            return Ok(());
        };
        if self.active.as_ref() != state.possible_body.as_ref() {
            self.active = None;
            self.registration = None;
            self.attempted = false;
        }
        let Some(token) = state.possible_body.as_ref() else {
            return Ok(());
        };
        if !usable(state) || !Self::desktop_live(peers, desktop_id) {
            self.registration = None;
            self.attempted = false;
            return Ok(());
        }
        if state.phase == Phase::Active && self.active.is_none() {
            self.active = Some(token.clone());
        }
        if self.active.is_none() || self.attempted {
            return Ok(());
        }
        self.attempted = true;
        let Some((host_id, owner)) = peers.iter().find_map(|(&id, peer)| {
            let owner = peer.native_owner?;
            (peer.wayland_owner_location
                && peer.admission.admitted
                && !peer.withdrawing
                && !peer.delivery_failed
                && super::x11_loss::owns_waiting_body(peer, token)
                && owner.still_live())
            .then_some((id, owner))
        }) else {
            return Ok(());
        };
        let Some(expires_at_ns) =
            companion_voice::boottime_ns().and_then(|now| now.checked_add(REGISTER_NS))
        else {
            return Ok(());
        };
        let Ok(challenge) = super::random_id() else {
            return Ok(());
        };
        if let Some(desktop) = peers.get_mut(&desktop_id) {
            desktop.queue(&Reply::WaylandOwnerExpect {
                challenge: challenge.clone(),
                uid: unsafe { libc::geteuid() },
                pid: owner.pid,
                start_ticks: owner.start_ticks,
                expires_at_ns,
            })?;
        }
        if let Some(host) = peers.get_mut(&host_id) {
            host.queue(&Reply::WaylandOwnerRegister {
                challenge: challenge.clone(),
                expires_at_ns,
            })?;
        }
        // Keep the attempted registration even after expiry. A dropped join
        // must not keep issuing new challenges during ordinary idle polling.
        self.registration = Some(Registration {
            challenge,
            expires_at_ns,
            bound: false,
        });
        Ok(())
    }

    pub fn bound(&mut self, id: u64, challenge: &str, state: &State) {
        if self.desktop != Some(id)
            || !usable(state)
            || self.active.as_ref() != state.possible_body.as_ref()
        {
            return;
        }
        if let Some(registration) = self.registration.as_mut().filter(|registration| {
            registration.challenge == challenge
                && companion_voice::boottime_ns()
                    .is_some_and(|now| now < registration.expires_at_ns)
        }) {
            registration.bound = true;
        }
    }

    pub fn binding(&self, token: &Token, peers: &HashMap<u64, Peer>) -> Option<(u64, &str)> {
        let desktop = self.desktop?;
        let registration = self.registration.as_ref()?;
        (registration.bound
            && self.active.as_ref() == Some(token)
            && Self::desktop_live(peers, desktop))
        .then_some((desktop, registration.challenge.as_str()))
    }
}
