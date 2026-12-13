//! The existing authenticated desktop role is the only native loss authority.
use super::{Effect, Host, Peer, Phase, Reply, State, Token};
use companion_protocol::x11_loss::{X11Enrollment, X11LossReceipt, X11SurfaceBinding};
use companion_protocol::{OwnerLocation, OwnerWaitReason};
use std::collections::HashMap;
use std::io;
use std::time::{Duration, Instant};

const ENROLLMENT_WAIT: Duration = Duration::from_millis(500);
const LOCATE_WAIT: Duration = Duration::from_secs(2);
const DESKTOP_V1_PREFIX: &str = "jwm-desktop-x11-loss-v1-";
const DESKTOP_V2_PREFIX: &str = "jwm-desktop-x11-loss-v2-";

#[derive(Clone, Copy)]
pub struct Owner {
    pub pid: u32,
    pub start_ticks: u64,
}

impl Owner {
    pub fn observe(pid: libc::pid_t) -> Option<Self> {
        let pid = u32::try_from(pid).ok().filter(|pid| *pid != 0)?;
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let start_ticks = stat
            .rsplit_once(") ")?
            .1
            .split_whitespace()
            .nth(19)?
            .parse()
            .ok()?;
        (start_ticks != 0).then_some(Self { pid, start_ticks })
    }

    fn matches_generation(self, generation: &str) -> bool {
        generation
            .strip_prefix(&format!("{}:{}:", self.pid, self.start_ticks))
            .is_some_and(|nonce| {
                nonce.len() == 32
                    && nonce
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
    }

    pub(super) fn still_live(self) -> bool {
        libc::pid_t::try_from(self.pid)
            .ok()
            .and_then(Self::observe)
            .is_some_and(|owner| owner.start_ticks == self.start_ticks)
    }
}

struct Pending {
    host_peer: u64,
    observer_peer: u64,
    generation: String,
    offer: X11Enrollment,
    deadline: Instant,
    answered: bool,
    prepared: bool,
    binding: Option<X11SurfaceBinding>,
}

#[derive(Default)]
pub(super) struct DiagnosticPeer {
    pub negotiated: bool,
    revision: u64,
    wait_revision: Option<u64>,
}

#[derive(PartialEq, Eq)]
struct OwnerWait {
    token: Token,
    reason: OwnerWaitReason,
    observer: Option<LocateObserver>,
}

#[derive(Clone, PartialEq, Eq)]
struct LocateObserver {
    backend: LocateBackend,
    peer: u64,
    binding_id: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LocateBackend {
    X11,
    Wayland,
}

struct LocateRequest {
    host_peer: u64,
    host_revision: u64,
    wait_revision: u64,
    observer: LocateObserver,
    request_id: String,
    deadline: Instant,
}

pub(super) fn owns_waiting_body(peer: &Peer, token: &Token) -> bool {
    peer.host.as_ref().is_some_and(|host| {
        host.id == token.host_id
            && host.incarnation == token.incarnation
            && host.surface_id == token.surface_id
    })
}

fn diagnostics_admitted(peer: &Peer, state: &State) -> bool {
    peer.owner_diagnostics.negotiated
        && peer.admission.admitted
        && peer.host.is_some()
        && !peer.withdrawing
        && !peer.delivery_failed
        && !state.locked
        && (!state.desktop_observed || state.desktop_known)
}

impl Pending {
    fn targets(&self, state: &State) -> bool {
        state.target.as_ref().is_some_and(|host| {
            host.id == self.offer.token.host_id
                && host.incarnation == self.offer.token.incarnation
                && host.surface_id == self.offer.token.surface_id
                && state.epoch == self.offer.token.epoch
                && state.boot_id == self.offer.token.boot_id
        })
    }
}

#[derive(Default)]
pub struct Authority {
    pub enabled: bool,
    observer: Option<(u64, String)>,
    pending: Option<Pending>,
    owner_wait: Option<OwnerWait>,
    wait_revision: u64,
    locate: Option<LocateRequest>,
    pub wayland: super::wayland_owner::Authority,
}

impl Authority {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    pub fn offer_desktop_handshake(&self, peer: &mut Peer) -> io::Result<()> {
        if self.desktop_offered(peer) {
            peer.queue(&Reply::X11LossRetain { binding_id: None })?;
        }
        Ok(())
    }

    fn desktop_version(&self, peer: &Peer) -> Option<u8> {
        if !self.enabled || !peer.desktop_authorized || peer.delivery_failed {
            return None;
        }
        let (owner, source) = peer.native_owner.zip(peer.desktop.as_deref())?;
        let pid = owner.pid.to_string();
        if source.strip_prefix(DESKTOP_V2_PREFIX) == Some(pid.as_str()) {
            Some(2)
        } else if source.strip_prefix(DESKTOP_V1_PREFIX) == Some(pid.as_str()) {
            Some(1)
        } else {
            None
        }
    }

    fn desktop_offered(&self, peer: &Peer) -> bool {
        self.desktop_version(peer).is_some()
    }

    fn waiting_owner(&self, state: &State, peers: &HashMap<u64, Peer>) -> Option<OwnerWait> {
        if state.locked
            || (state.desktop_observed && !state.desktop_known)
            || !matches!(
                state.phase,
                Phase::AwaitingRemovalProof | Phase::RecoveryBlocked
            )
        {
            return None;
        }
        let token = state.possible_body.as_ref()?;
        let connected = peers
            .values()
            .any(|peer| !peer.delivery_failed && owns_waiting_body(peer, token));
        let wayland = self
            .wayland
            .binding(token, peers)
            .map(|(peer, binding_id)| LocateObserver {
                backend: LocateBackend::Wayland,
                peer,
                binding_id: binding_id.to_owned(),
            });
        let observer = wayland.or_else(|| {
            self.observer.as_ref().and_then(|(id, generation)| {
                let binding = state.x11_loss_binding.as_ref().filter(|binding| {
                    binding.session_id == state.session_id
                        && &binding.token == token
                        && &binding.observer_generation == generation
                })?;
                let desktop = peers.get(id)?;
                (self.desktop_version(desktop) == Some(2)).then(|| LocateObserver {
                    backend: LocateBackend::X11,
                    peer: *id,
                    binding_id: binding.binding_id.clone(),
                })
            })
        });
        Some(OwnerWait {
            token: token.clone(),
            reason: if connected {
                OwnerWaitReason::AwaitingRelease
            } else {
                OwnerWaitReason::Disconnected
            },
            observer,
        })
    }

    pub fn refresh_owner_diagnostics(
        &mut self,
        state: &State,
        peers: &mut HashMap<u64, Peer>,
        now: Instant,
    ) -> io::Result<()> {
        self.wayland.refresh(state, peers)?;
        let wait = self.waiting_owner(state, peers);
        if wait.is_none() && self.owner_wait.is_none() && self.locate.is_none() {
            return Ok(());
        }
        if self.owner_wait != wait {
            self.wait_revision = self.wait_revision.saturating_add(1);
            self.owner_wait = wait;
        }
        for peer in peers
            .values_mut()
            .filter(|peer| peer.owner_diagnostics.negotiated)
        {
            let admitted = diagnostics_admitted(peer, state);
            let shown = self
                .owner_wait
                .as_ref()
                .filter(|wait| admitted && !owns_waiting_body(peer, &wait.token));
            let wait_revision = shown.map(|_| self.wait_revision);
            let view = &mut peer.owner_diagnostics;
            if view.wait_revision == wait_revision {
                continue;
            }
            view.wait_revision = wait_revision;
            view.revision = view.revision.saturating_add(1);
            let reply = Reply::OwnerDiagnostics {
                revision: view.revision,
                wait: shown.map(|wait| wait.reason),
                can_locate: shown.is_some_and(|wait| wait.observer.is_some()),
            };
            peer.queue(&reply)?;
        }
        if self.locate.as_ref().is_some_and(|pending| {
            pending.deadline <= now
                || pending.wait_revision != self.wait_revision
                || !peers.get(&pending.host_peer).is_some_and(|peer| {
                    diagnostics_admitted(peer, state)
                        && peer.owner_diagnostics.revision == pending.host_revision
                        && peer.owner_diagnostics.wait_revision == Some(pending.wait_revision)
                })
        }) {
            if let Some(pending) = self.locate.take() {
                Self::send_location(peers, pending.host_peer, pending.host_revision, None)?;
            }
        }
        Ok(())
    }

    pub fn locate_previous_owner(
        &mut self,
        host_peer: u64,
        revision: u64,
        state: &State,
        peers: &mut HashMap<u64, Peer>,
        now: Instant,
    ) -> io::Result<()> {
        let Some(host) = peers
            .get(&host_peer)
            .filter(|peer| diagnostics_admitted(peer, state))
        else {
            return Ok(());
        };
        if self.locate.as_ref().is_some_and(|pending| {
            pending.host_peer == host_peer && pending.host_revision == revision
        }) {
            return Ok(());
        }
        let observer = self
            .owner_wait
            .as_ref()
            .and_then(|wait| wait.observer.clone());
        let Some(observer) = observer.filter(|_| {
            self.locate.is_none()
                && host.owner_diagnostics.revision == revision
                && host.owner_diagnostics.wait_revision == Some(self.wait_revision)
        }) else {
            return Self::send_location(peers, host_peer, revision, None);
        };
        let Some(desktop) = peers
            .get_mut(&observer.peer)
            .filter(|peer| match observer.backend {
                LocateBackend::X11 => self.desktop_version(peer) == Some(2),
                LocateBackend::Wayland => super::wayland_owner::trusted_desktop(peer),
            })
        else {
            return Self::send_location(peers, host_peer, revision, None);
        };
        let Ok(request_id) = super::random_id() else {
            return Self::send_location(peers, host_peer, revision, None);
        };
        let request = match observer.backend {
            LocateBackend::X11 => Reply::X11LocatePreviousOwner {
                request_id: request_id.clone(),
                binding_id: observer.binding_id.clone(),
            },
            LocateBackend::Wayland => Reply::WaylandLocatePreviousOwner {
                request_id: request_id.clone(),
                binding_id: observer.binding_id.clone(),
            },
        };
        desktop.queue(&request)?;
        self.locate = Some(LocateRequest {
            host_peer,
            host_revision: revision,
            wait_revision: self.wait_revision,
            observer,
            request_id,
            deadline: now + LOCATE_WAIT,
        });
        Ok(())
    }

    // Keep the observed authority fields explicit at this backend reply boundary.
    #[allow(clippy::too_many_arguments)]
    pub fn previous_owner_located(
        &mut self,
        backend: LocateBackend,
        observer_peer: u64,
        request_id: &str,
        binding_id: &str,
        location: Option<OwnerLocation>,
        peers: &mut HashMap<u64, Peer>,
        now: Instant,
    ) -> io::Result<()> {
        let matches = self.locate.as_ref().is_some_and(|pending| {
            pending.observer.backend == backend
                && pending.observer.peer == observer_peer
                && pending.observer.binding_id == binding_id
                && pending.request_id == request_id
                && now < pending.deadline
                && self.wait_revision == pending.wait_revision
        });
        if matches {
            if let Some(pending) = self.locate.take() {
                Self::send_location(
                    peers,
                    pending.host_peer,
                    pending.host_revision,
                    location.filter(OwnerLocation::valid),
                )?;
            }
        }
        Ok(())
    }

    fn send_location(
        peers: &mut HashMap<u64, Peer>,
        host_peer: u64,
        revision: u64,
        location: Option<OwnerLocation>,
    ) -> io::Result<()> {
        if let Some(peer) = peers.get_mut(&host_peer) {
            peer.queue(&Reply::OwnerLocationResult { revision, location })?;
        }
        Ok(())
    }

    pub fn register_observer(
        &mut self,
        id: u64,
        generation: String,
        peer: &mut Peer,
        state: &State,
    ) -> io::Result<()> {
        if !self.desktop_offered(peer)
            || !peer
                .native_owner
                .is_some_and(|owner| owner.matches_generation(&generation))
        {
            return self.error(peer, "native_x11_loss_observer_unavailable");
        }
        if self
            .observer
            .as_ref()
            .is_some_and(|entry| entry.0 != id || entry.1 != generation)
        {
            return self.error(peer, "native_x11_loss_observer_changed");
        }
        let retained = state
            .x11_loss_binding
            .as_ref()
            .filter(|binding| binding.observer_generation == generation)
            .map(|binding| binding.binding_id.clone());
        self.observer = Some((id, generation));
        peer.queue(&Reply::X11LossRetain {
            binding_id: retained,
        })
    }

    pub fn defer_prepared(&mut self, peer: u64, epoch: u64, state: &State, now: Instant) -> bool {
        self.pending.as_mut().is_some_and(|pending| {
            if pending.host_peer != peer
                || pending.offer.token.epoch != epoch
                || !pending.targets(state)
                || pending.answered
                || now >= pending.deadline
            {
                return false;
            }
            pending.prepared = true;
            true
        })
    }

    pub fn deferred_ready(
        &mut self,
        state: &State,
        peers: &HashMap<u64, Peer>,
        now: Instant,
    ) -> Option<Host> {
        let pending = self.pending.as_mut()?;
        if !pending.prepared
            || (!pending.answered && now < pending.deadline)
            || state.phase != Phase::Preparing
            || !pending.targets(state)
        {
            return None;
        }
        pending.prepared = false;
        peers
            .get(&pending.host_peer)
            .filter(|peer| {
                peer.geometry
                    && peer.admission.admitted
                    && !peer.withdrawing
                    && !peer.delivery_failed
            })
            .and_then(|peer| peer.host.clone())
    }

    pub fn enrollment(
        &mut self,
        id: u64,
        challenge: &str,
        binding: Option<X11SurfaceBinding>,
        state: &State,
        peer: &mut Peer,
    ) -> io::Result<()> {
        let pending = self.pending.as_mut().filter(|pending| {
            pending.observer_peer == id
                && pending.offer.challenge == challenge
                && pending.targets(state)
                && Instant::now() < pending.deadline
        });
        if let Some(pending) = pending {
            if pending.answered && pending.binding == binding {
                return Ok(());
            }
            if !pending.answered
                && binding
                    .as_ref()
                    .is_none_or(|binding| pending.offer.matches(binding, &pending.generation))
            {
                if binding.is_none() {
                    eprintln!("native X11 loss recovery unavailable for this window (native owner or compositor fence unavailable)");
                }
                pending.binding = binding;
                pending.answered = true;
                return Ok(());
            }
        }
        if let Some(binding) = binding.filter(|binding| {
            self.observer.as_ref().is_some_and(|(peer, generation)| {
                *peer == id && *generation == binding.observer_generation
            }) && state
                .x11_loss_binding
                .as_ref()
                .is_none_or(|old| old.binding_id != binding.binding_id)
                && self
                    .pending
                    .as_ref()
                    .and_then(|pending| pending.binding.as_ref())
                    .is_none_or(|current| current.binding_id != binding.binding_id)
        }) {
            peer.queue(&Reply::X11LossDisarm {
                binding_id: binding.binding_id,
            })?;
        }
        self.error(peer, "native_x11_loss_enrollment_stale_or_mismatched")
    }

    pub fn authorized_confirmation(
        &self,
        id: u64,
        receipt: &X11LossReceipt,
        peers: &HashMap<u64, Peer>,
    ) -> bool {
        let binding = &receipt.binding;
        self.observer
            .as_ref()
            .is_some_and(|(observer, generation)| {
                *observer == id && *generation == binding.observer_generation
            })
            && !peers.values().any(|peer| {
                peer.host.as_ref().is_some_and(|host| {
                    host.id == binding.token.host_id
                        && host.incarnation == binding.token.incarnation
                        && host.surface_id == binding.token.surface_id
                })
            })
    }

    pub fn attach(&self, mut change: (State, Vec<Effect>)) -> io::Result<(State, Vec<Effect>)> {
        let Some(binding) = self
            .pending
            .as_ref()
            .and_then(|pending| pending.binding.as_ref())
        else {
            return Ok(change);
        };
        if let Some(grant) = change.1.iter().find(
            |effect| matches!(&effect.reply, Reply::Grant { token, .. } if token == &binding.token),
        ) {
            change.0 = State::bind_x11_grant((change.0, vec![grant.clone()]), binding.clone())
                .map_err(io::Error::other)?
                .0;
        }
        Ok(change)
    }

    pub fn committed(
        &mut self,
        previous: Option<&X11SurfaceBinding>,
        state: &State,
        effects: &[Effect],
        peers: &mut HashMap<u64, Peer>,
    ) -> io::Result<()> {
        if let Some(previous) = previous.filter(|old| state.x11_loss_binding.as_ref() != Some(*old))
        {
            self.disarm(previous, peers)?;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| !pending.targets(state))
        {
            if let Some(binding) = self
                .pending
                .take()
                .and_then(|pending| pending.binding)
                .filter(|binding| state.x11_loss_binding.as_ref() != Some(binding))
            {
                self.disarm(&binding, peers)?;
            }
        }
        let Some((observer_peer, generation)) = self.observer.as_ref() else {
            return Ok(());
        };
        if self.pending.is_some() || state.x11_loss_binding.is_some() {
            return Ok(());
        }
        let Some(host) = state.target.as_ref().filter(|host| {
            effects.iter().any(|effect| {
                effect.host == host.id
                    && matches!(effect.reply, Reply::Prepare { epoch } if epoch == state.epoch)
            })
        }) else {
            return Ok(());
        };
        let Some((&host_peer, owner, window_xid)) = peers.iter().find_map(|(id, peer)| {
            let owner = peer.native_owner?;
            let xid = peer.native_xid?;
            (peer.host.as_ref() == Some(host)
                && peer.admission.admitted
                && !peer.withdrawing
                && !peer.delivery_failed)
                .then_some((id, owner, xid))
        }) else {
            return Ok(());
        };
        let Some(observer) = peers
            .get_mut(observer_peer)
            .filter(|peer| !peer.delivery_failed)
        else {
            return Ok(());
        };
        let offer = X11Enrollment {
            challenge: super::random_id()?,
            session_id: state.session_id.clone(),
            token: Token {
                companion_id: state.companion_id.clone(),
                host_id: host.id.clone(),
                incarnation: host.incarnation,
                boot_id: state.boot_id.clone(),
                epoch: state.epoch,
                surface_id: host.surface_id.clone(),
            },
            window_xid,
            owner_pid: owner.pid,
            owner_start_ticks: owner.start_ticks,
        };
        observer.queue(&Reply::X11LossEnroll {
            offer: offer.clone(),
        })?;
        self.pending = Some(Pending {
            host_peer,
            observer_peer: *observer_peer,
            generation: generation.clone(),
            offer,
            deadline: Instant::now() + ENROLLMENT_WAIT,
            answered: false,
            prepared: false,
            binding: None,
        });
        Ok(())
    }

    pub fn disconnected(&mut self, id: u64) {
        self.wayland.disconnected(id);
        if self
            .observer
            .as_ref()
            .is_some_and(|(observer, _)| *observer == id)
        {
            self.observer = None;
            if let Some(pending) = &mut self.pending {
                pending.answered = true;
                pending.binding = None;
            }
        }
    }

    fn disarm(
        &self,
        binding: &X11SurfaceBinding,
        peers: &mut HashMap<u64, Peer>,
    ) -> io::Result<()> {
        if let Some(peer) = self
            .observer
            .as_ref()
            .filter(|(_, generation)| *generation == binding.observer_generation)
            .and_then(|(id, _)| peers.get_mut(id))
        {
            peer.queue(&Reply::X11LossDisarm {
                binding_id: binding.binding_id.clone(),
            })?;
        }
        Ok(())
    }

    fn error(&self, peer: &mut Peer, reason: &str) -> io::Result<()> {
        peer.queue(&Reply::OperationError {
            operation: "x11_loss".into(),
            reason: reason.into(),
        })
    }
}
