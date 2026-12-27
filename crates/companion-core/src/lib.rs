//! Pure transitions. Caller MUST durably commit the returned state before dispatching effects.
use companion_protocol::*;
use serde::{Deserialize, Serialize};
pub mod behavior;
pub mod geometry;
mod kernel_boot;
pub mod milestones;
mod x11_loss;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Unplaced,
    Preparing,
    AwaitingRemovalProof,
    Granted,
    Active,
    RecoveryBlocked,
    Suppressed,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    #[serde(default)]
    pub retired_tokens: Vec<Token>,
    #[serde(default)]
    pub pending_recall: Option<Host>,
    #[serde(default)]
    pub desktop_observed: bool,
    #[serde(default)]
    pub desktop_known: bool,
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default)]
    pub quiet: bool,
    #[serde(default)]
    pub night: bool,
    #[serde(default)]
    pub voice_lease: Option<VoiceLease>,
    #[serde(default)]
    pub require_compositor: bool,
    #[serde(default)]
    pub compositor_only: bool,
    #[serde(default)]
    pub locked: bool,
    #[serde(default = "default_skin")]
    pub skin: String,
    #[serde(default = "default_motion")]
    pub motion: String,
    pub schema: u16,
    pub companion_id: String,
    pub profile_revision: u64,
    pub boot_id: String,
    pub session_id: String,
    pub epoch: u64,
    pub revision: u64,
    pub mode: Presence,
    pub phase: Phase,
    /// Every grant is recorded before transmission; this token remains possibly visible until proof.
    pub possible_body: Option<Token>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x11_loss_binding: Option<companion_protocol::x11_loss::X11SurfaceBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_x11_loss_receipt: Option<companion_protocol::x11_loss::X11LossReceipt>,
    pub target: Option<Host>,
    pub revoke_intent: bool,
}
#[derive(Clone, Debug)]
pub struct Effect {
    pub host: String,
    pub reply: Reply,
}
fn default_name() -> String {
    "Eva".into()
}
fn default_skin() -> String {
    "cat".into()
}
fn default_motion() -> String {
    "calm".into()
}
fn matches_surface(host: &Host, token: &Token) -> bool {
    token.host_id == host.id
        && token.incarnation == host.incarnation
        && token.surface_id == host.surface_id
}
impl State {
    pub fn validate(&self) -> Result<(), String> {
        self.validate_x11_loss()?;
        if self
            .retired_tokens
            .windows(2)
            .any(|pair| pair[0].epoch >= pair[1].epoch)
            || self.possible_body.as_ref().is_some_and(|body| {
                self.retired_tokens
                    .last()
                    .is_some_and(|retired| body.epoch <= retired.epoch)
            })
        {
            return Err("invalid_retirement_epoch_order".into());
        }
        if self.retired_tokens.len() > 64
            || self.retired_tokens.iter().any(|t| {
                t.companion_id != self.companion_id
                    || t.epoch == 0
                    || t.epoch > self.epoch
                    || t.incarnation == 0
                    || ![&t.host_id, &t.boot_id, &t.surface_id]
                        .iter()
                        .all(|s| identifier(s))
            })
        {
            return Err("invalid_retirement_ledger".into());
        }
        if self.desktop_known && !self.desktop_observed {
            return Err("invalid_desktop_state".into());
        }
        if self.name.trim().is_empty()
            || self.name.len() > 64
            || self.name.chars().any(char::is_control)
        {
            return Err("invalid_profile_name".into());
        }
        if self
            .voice_lease
            .as_ref()
            .is_some_and(|v| !identifier(&v.source_id) || !identifier(&v.session_id))
        {
            return Err("invalid_voice_lease".into());
        }
        if self.schema != 1
            || ![&self.companion_id, &self.boot_id, &self.session_id]
                .iter()
                .all(|s| identifier(s))
            || self.profile_revision == 0
            || [self.epoch, self.revision, self.profile_revision]
                .iter()
                .any(|v| *v > u64::MAX - 1024)
        {
            return Err("invalid_identity_or_counter_exhausted".into());
        }
        if ![
            "cat", "fox", "robot", "ghost", "cursor", "beetle", "night", "stardust",
        ]
        .contains(&self.skin.as_str())
            || !["full", "calm", "static"].contains(&self.motion.as_str())
        {
            return Err("invalid_appearance".into());
        }
        if let Some(t) = &self.possible_body {
            if t.companion_id != self.companion_id
                || t.epoch == 0
                || t.epoch > self.epoch
                || t.incarnation == 0
                || ![&t.host_id, &t.boot_id, &t.surface_id]
                    .iter()
                    .all(|s| identifier(s))
            {
                return Err("invalid_possible_body".into());
            }
        }
        if let Some(h) = &self.pending_recall {
            if !identifier(&h.id) || !identifier(&h.surface_id) || h.incarnation == 0 {
                return Err("invalid_pending_recall".into());
            }
        }
        if let Some(h) = &self.target {
            if !identifier(&h.id)
                || !identifier(&h.surface_id)
                || h.incarnation == 0
                || (h.retirement == RetirementCapability::None && !self.compositor_only)
            {
                return Err("invalid_target".into());
            }
        }
        let valid = match self.phase {
            Phase::Unplaced | Phase::Suppressed => {
                self.possible_body.is_none() && self.target.is_none() && !self.revoke_intent
            }
            Phase::Preparing => self.target.is_some() && !self.revoke_intent,
            Phase::AwaitingRemovalProof | Phase::RecoveryBlocked => {
                self.possible_body.is_some() && self.revoke_intent
            }
            Phase::Granted | Phase::Active => {
                self.possible_body
                    .as_ref()
                    .is_some_and(|t| t.boot_id == self.boot_id)
                    && self.target.is_none()
                    && !self.revoke_intent
            }
        };
        if !valid {
            return Err("inconsistent_residence_journal".into());
        }
        Ok(())
    }

    pub fn new(id: String, boot: String, session: String) -> Self {
        Self {
            retired_tokens: vec![],
            pending_recall: None,
            desktop_observed: false,
            desktop_known: false,
            name: default_name(),
            quiet: false,
            night: false,
            voice_lease: None,
            locked: false,
            require_compositor: false,
            compositor_only: false,
            skin: default_skin(),
            motion: default_motion(),
            schema: 1,
            companion_id: id,
            profile_revision: 1,
            boot_id: boot,
            session_id: session,
            epoch: 0,
            revision: 0,
            mode: Presence::FollowMe,
            phase: Phase::Unplaced,
            possible_body: None,
            x11_loss_binding: None,
            last_x11_loss_receipt: None,
            target: None,
            revoke_intent: false,
        }
    }
    pub fn recover(mut self, boot: String) -> Self {
        self.boot_id = boot;
        if self.desktop_observed {
            self.desktop_known = false;
        }
        self.target = None;
        self.pending_recall = None;
        self.revision += 1;
        self.phase = if self.possible_body.is_some() {
            self.revoke_intent = true;
            Phase::RecoveryBlocked
        } else if self.locked
            || (self.desktop_observed && !self.desktop_known)
            || self.mode == Presence::Hidden
        {
            Phase::Suppressed
        } else {
            Phase::Unplaced
        };
        self
    }
    pub fn rebind_retired_session(mut self, session: String, boot: String) -> Result<Self, String> {
        self.validate()?;
        if !identifier(&session) || !identifier(&boot) || session == self.session_id {
            return Err("invalid_graphical_session_transition".into());
        }
        if !matches!(self.phase, Phase::Unplaced | Phase::Suppressed)
            || self.possible_body.is_some()
            || self.revoke_intent
            || self.target.is_some()
            || self.pending_recall.is_some()
        {
            return Err("old_graphical_surface_not_retired".into());
        }
        // Even a fully retired profile must wait for the new authenticated
        // desktop observer to supply its lock state before restoring presence.
        self.session_id = session;
        self.desktop_observed = true;
        self.voice_lease = None;
        Ok(self.recover(boot))
    }
    pub fn request(&self, host: Host) -> Result<(Self, Vec<Effect>), String> {
        self.request_host(&host)
    }
    fn request_host(&self, host: &Host) -> Result<(Self, Vec<Effect>), String> {
        Ok(self
            .request_if_changed(host)?
            .unwrap_or_else(|| (self.clone(), vec![])))
    }
    /// Evaluate repeated focus observations without cloning the residence
    /// journal when the same host already owns the body.
    pub fn request_if_changed(&self, host: &Host) -> Result<Option<(Self, Vec<Effect>)>, String> {
        if self.locked
            || (self.desktop_observed && !self.desktop_known)
            || self.mode == Presence::Hidden
        {
            return Err("hidden".into());
        }
        if !self.revoke_intent
            && self.target.is_none()
            && self
                .possible_body
                .as_ref()
                .is_some_and(|t| matches_surface(host, t) && t.boot_id == self.boot_id)
        {
            return Ok(None);
        }
        if self.require_compositor && host.retirement != RetirementCapability::CompositorPresented {
            return Err("compositor_retirement_required".into());
        }
        if host.retirement == RetirementCapability::None
            && !(self.compositor_only && self.possible_body.is_none())
        {
            return Err("retirement_capability_required".into());
        }
        if self.target.is_some() || self.revoke_intent {
            return Err("handoff_or_recovery_pending".into());
        }
        if self
            .possible_body
            .as_ref()
            .is_some_and(|t| t.host_id == host.id && t.incarnation == host.incarnation)
        {
            return Err("wrong_host_surface".into());
        }
        let mut n = self.clone();
        n.epoch = n.epoch.checked_add(1).ok_or("epoch_exhausted")?;
        n.revision += 1;
        n.phase = Phase::Preparing;
        n.target = Some(host.clone());
        let effect = Effect {
            host: host.id.clone(),
            reply: Reply::Prepare { epoch: n.epoch },
        };
        Ok(Some((n, vec![effect])))
    }
    pub fn prepared(&self, host: &Host, epoch: u64) -> Result<(Self, Vec<Effect>), String> {
        if self.phase != Phase::Preparing
            || self.target.as_ref() != Some(host)
            || epoch != self.epoch
        {
            return Err("stale_prepare".into());
        }
        let mut n = self.clone();
        n.revision += 1;
        if let Some(old) = &n.possible_body {
            let e = Effect {
                host: old.host_id.clone(),
                reply: Reply::Revoke { token: old.clone() },
            };
            n.revoke_intent = true;
            n.phase = Phase::AwaitingRemovalProof;
            Ok((n, vec![e]))
        } else {
            n.grant()
        }
    }
    fn grant(mut self) -> Result<(Self, Vec<Effect>), String> {
        if self.possible_body.is_some() {
            return Err("old_body_unproven".into());
        }
        if self.locked
            || (self.desktop_observed && !self.desktop_known)
            || self.mode == Presence::Hidden
        {
            self.target = None;
            self.phase = Phase::Suppressed;
            return Ok((self, vec![]));
        }
        let Some(h) = self.target.take() else {
            self.phase = Phase::Unplaced;
            return Ok((self, vec![]));
        };
        let t = Token {
            companion_id: self.companion_id.clone(),
            host_id: h.id.clone(),
            incarnation: h.incarnation,
            boot_id: self.boot_id.clone(),
            epoch: self.epoch,
            surface_id: h.surface_id,
        };
        self.possible_body = Some(t.clone());
        self.phase = Phase::Granted;
        self.revision += 1;
        let revision = self.revision;
        Ok((
            self,
            vec![Effect {
                host: h.id,
                reply: Reply::Grant { token: t, revision },
            }],
        ))
    }
    pub fn retired(
        &self,
        host: &Host,
        token: &Token,
        serial: u64,
    ) -> Result<(Self, Vec<Effect>), String> {
        if matches_surface(host, token) && self.retired_tokens.contains(token) {
            return Ok((self.clone(), vec![]));
        }
        if self.require_compositor && host.retirement != RetirementCapability::CompositorPresented {
            return Err("compositor_retirement_required".into());
        }
        if !self.revoke_intent
            || self.possible_body.as_ref() != Some(token)
            || !matches_surface(host, token)
            || host.retirement == RetirementCapability::None
            || serial == 0
        {
            return Err("invalid_retirement_proof".into());
        }
        self.clone().finish_retirement(token)
    }
    fn finish_retirement(mut self, token: &Token) -> Result<(Self, Vec<Effect>), String> {
        self.possible_body = None;
        self.x11_loss_binding = None;
        if self.retired_tokens.len() == 64 {
            let evicted = self.retired_tokens.remove(0);
            if self
                .last_x11_loss_receipt
                .as_ref()
                .is_some_and(|receipt| receipt.binding.token == evicted)
            {
                self.last_x11_loss_receipt = None;
            }
        }
        self.retired_tokens.push(token.clone());
        self.revoke_intent = false;
        self.revision += 1;
        self.grant()
    }
    /// The latest durable retirement covers all *issued* earlier epochs: a
    /// newer body cannot be granted until the previous possible body retires.
    /// This does not claim that an arbitrary supplied tuple was ever granted,
    /// and never clears/relabels the current possible body. Modern reconnect
    /// can use this monotonic record to re-ack an old host's clearance after
    /// the bounded exact-token cache has compacted; legacy retirement stays
    /// on its existing exact-token path.
    pub fn retirement_record_covers(&self, host: &Host, token: &Token) -> bool {
        valid_token(token)
            && token.companion_id == self.companion_id
            && matches_surface(host, token)
            && self
                .retired_tokens
                .last()
                .is_some_and(|last| token.epoch <= last.epoch)
            && self
                .possible_body
                .as_ref()
                .is_none_or(|current| token.epoch < current.epoch)
    }
    pub fn presented(&self, host: &Host, token: &Token) -> Result<(Self, Vec<Effect>), String> {
        if !matches!(self.phase, Phase::Granted | Phase::Active)
            || self.revoke_intent
            || self.possible_body.as_ref() != Some(token)
            || token.boot_id != self.boot_id
            || !matches_surface(host, token)
        {
            return Err("stale_presented".into());
        }
        let mut n = self.clone();
        n.phase = Phase::Active;
        n.revision += 1;
        Ok((n, vec![]))
    }
    /// Cancelling a destination cannot cancel a revoke already in flight.
    fn cancel_target(&mut self) {
        if self.target.take().is_some() && self.phase == Phase::Preparing {
            self.phase = if self.possible_body.is_some() {
                Phase::Granted
            } else {
                Phase::Unplaced
            };
        }
    }
    pub fn recall(&self, host: Host) -> (Self, Vec<Effect>) {
        let mut n = self.clone();
        n.revision += 1;
        if n.mode == Presence::Hidden {
            n.mode = Presence::FollowMe;
        }
        n.pending_recall = Some(host);
        n.cancel_target();
        (n, vec![])
    }
    pub fn cancel_recall(&self, id: &str) -> Self {
        let mut n = self.clone();
        if n.pending_recall.as_ref().is_some_and(|h| h.id == id) {
            n.pending_recall = None;
            n.revision += 1;
        }
        n
    }
    pub fn drive_recall(&self, host: &Host) -> Result<(Self, Vec<Effect>), String> {
        if self.pending_recall.as_ref() != Some(host) {
            return Err("recall_target_changed".into());
        }
        // The daemon retries while locked or awaiting removal proof. Check
        // the borrowed state first, then consume the recall only on success.
        let (mut n, e) = self.request_host(host)?;
        n.pending_recall = None;
        n.revision += 1;
        Ok((n, e))
    }
    pub fn withdraw(&self, host: &Host) -> Result<(Self, Vec<Effect>), String> {
        let mut n = self.clone();
        n.revision += 1;
        if n.pending_recall.as_ref() == Some(host) {
            n.pending_recall = None;
        }
        if n.target.as_ref() == Some(host) {
            n.cancel_target();
        }
        if let Some(t) = self
            .possible_body
            .as_ref()
            .filter(|t| t.host_id == host.id && t.incarnation == host.incarnation)
        {
            if t.surface_id != host.surface_id {
                return Err("wrong_host_surface".into());
            }
            n.target = None;
            n.revoke_intent = true;
            n.phase = Phase::AwaitingRemovalProof;
            Ok((
                n,
                vec![Effect {
                    host: host.id.clone(),
                    reply: Reply::Revoke { token: t.clone() },
                }],
            ))
        } else {
            Ok((n, vec![]))
        }
    }
    pub fn desktop_status(&self, locked: bool, known: bool) -> (Self, Vec<Effect>) {
        let mut n = self.clone();
        n.desktop_observed = true;
        n.desktop_known = known;
        n.revision += 1;
        if n.compositor_only {
            if known {
                n.locked = locked;
            }
            if !known || locked {
                n.cancel_target();
            }
            (n, vec![])
        } else if known {
            n.lock(locked)
        } else {
            let lock = n.locked;
            let (mut n, e) = n.lock(true);
            n.locked = lock;
            (n, e)
        }
    }
    pub fn lock(&self, locked: bool) -> (Self, Vec<Effect>) {
        let mut n = self.clone();
        n.locked = locked;
        n.revision += 1;
        if locked {
            let mode = n.mode;
            let (mut n, e) = n.presence(Presence::Hidden);
            n.mode = mode;
            (n, e)
        } else {
            (n, vec![])
        }
    }
    pub fn presence(&self, mode: Presence) -> (Self, Vec<Effect>) {
        let mut n = self.clone();
        n.mode = mode;
        n.revision += 1;
        if mode != Presence::Hidden {
            return (n, vec![]);
        }
        n.cancel_target();
        n.pending_recall = None;
        if n.compositor_only
            && !n.revoke_intent
            && n.possible_body
                .as_ref()
                .is_some_and(|t| t.boot_id == n.boot_id)
        {
            return (n, vec![]);
        }
        if let Some(t) = n.possible_body.clone() {
            n.revoke_intent = true;
            n.phase = Phase::AwaitingRemovalProof;
            (
                n,
                vec![Effect {
                    host: t.host_id.clone(),
                    reply: Reply::Revoke { token: t },
                }],
            )
        } else {
            n.phase = Phase::Suppressed;
            (n, vec![])
        }
    }
    pub fn disconnected(&self, id: &str) -> Self {
        let mut n = self.cancel_recall(id);
        if n.target.as_ref().is_some_and(|h| h.id == id) {
            n.cancel_target();
        }
        if n.possible_body.as_ref().is_some_and(|t| t.host_id == id) {
            // Before Prepared the destination has not confirmed readiness.
            // Only a confirmed target may inherit the next grant after proof.
            if n.phase == Phase::Preparing {
                n.target = None;
            }
            n.phase = Phase::RecoveryBlocked;
            n.revoke_intent = true;
        }
        n.revision += 1;
        n
    }
    pub fn reconciliation(&self, h: &Host) -> Option<Reply> {
        self.possible_body
            .as_ref()
            .filter(|t| self.revoke_intent && matches_surface(h, t))
            .map(|t| Reply::Revoke { token: t.clone() })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn host(id: &str) -> Host {
        Host {
            id: id.into(),
            incarnation: 1,
            surface_id: "surface".into(),
            retirement: RetirementCapability::NativePresented,
        }
    }
    fn initial() -> State {
        State::new("eva".into(), "boot1".into(), "session".into())
    }
    fn active() -> State {
        let (s, _) = initial().request(host("a")).unwrap();
        let (s, _) = s.prepared(&host("a"), 1).unwrap();
        s
    }
    #[test]
    fn repeated_focus_requires_no_transition_and_cannot_bypass_a_pending_transfer() {
        let state = active();
        assert!(state.request_if_changed(&host("a")).unwrap().is_none());
        let (preparing, effects) = state.request_if_changed(&host("b")).unwrap().unwrap();
        assert!(matches!(effects[0].reply, Reply::Prepare { epoch: 2 }));
        assert!(preparing.request_if_changed(&host("a")).is_err());
        let blocked = state.recover("boot2".into());
        assert!(blocked.request_if_changed(&host("a")).is_err());
    }
    #[test]
    fn transfer_requires_exact_proof() {
        let s = active();
        let old = s.possible_body.clone().unwrap();
        let (s, e) = s.request(host("b")).unwrap();
        assert!(matches!(e[0].reply, Reply::Prepare { .. }));
        let (s, e) = s.prepared(&host("b"), 2).unwrap();
        assert!(matches!(e[0].reply, Reply::Revoke { .. }));
        assert_eq!(s.possible_body, Some(old.clone()));
        let mut wrong = old.clone();
        wrong.boot_id = "wrong".into();
        assert!(s.retired(&host("a"), &wrong, 1).is_err());
        let (s, e) = s.retired(&host("a"), &old, 1).unwrap();
        assert_eq!(s.possible_body.unwrap().host_id, "b");
        assert!(matches!(e[0].reply, Reply::Grant { .. }));
    }
    #[test]
    fn stopped_disconnected_or_restarted_owner_never_expires() {
        let s = active();
        let old = s.possible_body.clone().unwrap();
        let s = s.disconnected("a").recover("boot2".into());
        assert!(s.request(host("b")).is_err());
        assert_eq!(s.possible_body, Some(old.clone()));
        let (s, e) = s.retired(&host("a"), &old, 7).unwrap();
        assert!(e.is_empty());
        assert!(s.possible_body.is_none());
        assert!(s.request(host("b")).is_ok());
    }
    fn kernel_daemon(machine: u8, kernel: u8, generation: u8) -> String {
        format!("kb1:{machine:032x}:{kernel:032x}:{generation:032x}")
    }

    fn kernel_bound_grant() -> State {
        let state = initial().recover(kernel_daemon(1, 1, 1));
        let (preparing, _) = state.request(host("a")).unwrap();
        preparing.prepared(&host("a"), preparing.epoch).unwrap().0
    }

    #[test]
    fn previous_kernel_grant_retires_and_waits_for_desktop_in_reused_session() {
        let state = kernel_bound_grant();
        let old = state.possible_body.clone().unwrap();
        let (preparing, _) = state.request(host("stale-target")).unwrap();
        let saved: State =
            serde_json::from_slice(&serde_json::to_vec(&preparing).unwrap()).unwrap();
        let boot = kernel_daemon(1, 2, 2);
        let retired = saved.retire_previous_kernel_body(&boot).unwrap();
        let recovered = retired.clone().recover(boot.clone());
        assert_eq!(recovered.session_id, state.session_id);
        assert_eq!(recovered.companion_id, state.companion_id);
        assert_eq!(recovered.epoch, preparing.epoch);
        assert_eq!(recovered.phase, Phase::Suppressed);
        assert_eq!(recovered.retired_tokens, vec![old.clone()]);
        assert!(recovered.possible_body.is_none());
        assert!(recovered.target.is_none());
        assert!(!recovered.revoke_intent);
        recovered.validate().unwrap();
        assert!(recovered.request(host("successor")).is_err());
        assert!(recovered
            .desktop_status(false, false)
            .0
            .request(host("successor"))
            .is_err());
        let (ready, _) = recovered.desktop_status(false, true);
        let (preparing, _) = ready.request(host("successor")).unwrap();
        let (next, _) = preparing
            .prepared(&host("successor"), preparing.epoch)
            .unwrap();
        assert!(next.possible_body.unwrap().epoch > old.epoch);

        let rebound = retired
            .rebind_retired_session("fresh-session".into(), boot)
            .unwrap();
        assert_eq!(rebound.retired_tokens, vec![old]);
        assert!(rebound.request(host("successor")).is_err());
    }

    #[test]
    fn unmarked_same_kernel_and_other_machine_grants_remain_blocked() {
        for (state, current) in [
            (active(), kernel_daemon(1, 2, 2)),
            (kernel_bound_grant(), kernel_daemon(1, 1, 2)),
            (kernel_bound_grant(), kernel_daemon(2, 2, 2)),
            (kernel_bound_grant(), "kb1:1:2:2".into()),
        ] {
            let phase = state.retire_previous_kernel_body(&current).unwrap();
            let restarted = phase.recover(current);
            assert_eq!(restarted.phase, Phase::RecoveryBlocked);
            assert!(restarted.possible_body.is_some());
            assert!(restarted.retired_tokens.is_empty());
            assert!(restarted.request(host("successor")).is_err());
        }
    }

    #[test]
    fn legacy_recovery_requires_the_current_grant_and_keeps_desktop_fenced() {
        let legacy_boot = "01".repeat(16);
        let state = initial().recover(legacy_boot.clone());
        let (preparing, _) = state.request(host("a")).unwrap();
        let (granted, _) = preparing.prepared(&host("a"), preparing.epoch).unwrap();
        let token = granted.possible_body.clone().unwrap();
        let (recalling, _) = granted.recall(host("stale-recall"));
        let (handoff, _) = recalling.request(host("stale-target")).unwrap();
        let (handoff, _) = handoff
            .prepared(&host("stale-target"), handoff.epoch)
            .unwrap();
        let boot = kernel_daemon(1, 2, 2);
        let saved = handoff.clone().recover(boot.clone());
        let session = &saved.session_id;
        for (session, supplied_boot, epoch) in [
            ("different-session", legacy_boot.as_str(), token.epoch),
            (session.as_str(), legacy_boot.as_str(), saved.epoch),
            (session.as_str(), boot.as_str(), token.epoch),
        ] {
            assert!(saved
                .clone()
                .retire_legacy_body(session, supplied_boot, epoch)
                .is_err());
        }
        let marked = kernel_bound_grant();
        let marked_token = marked.possible_body.as_ref().unwrap();
        assert!(marked
            .clone()
            .retire_legacy_body(
                &marked.session_id,
                &marked_token.boot_id,
                marked_token.epoch
            )
            .is_err());

        for state in [&handoff, &saved] {
            let retired = state
                .clone()
                .retire_legacy_body(session, &legacy_boot, token.epoch)
                .unwrap();
            retired.validate().unwrap();
            assert_eq!(retired.companion_id, state.companion_id);
            assert_eq!(retired.session_id, *session);
            assert_eq!(retired.epoch, state.epoch);
            assert_eq!(retired.phase, Phase::Suppressed);
            assert_eq!(retired.retired_tokens, vec![token.clone()]);
            assert!(retired.possible_body.is_none());
            assert!(retired.target.is_none() && retired.pending_recall.is_none());
            assert!(!retired.revoke_intent);
            assert!(retired.request(host("successor")).is_err());
            let rebound = retired
                .clone()
                .rebind_retired_session("next-session".into(), boot.clone())
                .unwrap();
            assert!(rebound.request(host("successor")).is_err());
            let ready = retired.desktop_status(false, true).0;
            let successor = host("successor");
            let (preparing, _) = ready.request(successor.clone()).unwrap();
            let (replacement, _) = preparing.prepared(&successor, preparing.epoch).unwrap();
            assert!(replacement.possible_body.as_ref().unwrap().epoch > token.epoch);
            assert!(replacement
                .retire_legacy_body(session, &legacy_boot, token.epoch)
                .is_err());
        }
    }

    #[test]
    fn rebind_fences_the_new_desktop_and_preserves_durable_identity() {
        let old = active();
        let token = old.possible_body.clone().unwrap();
        let (withdrawing, _) = old.withdraw(&host("a")).unwrap();
        let (mut retired, _) = withdrawing.retired(&host("a"), &token, 7).unwrap();
        retired.voice_lease = Some(VoiceLease {
            source_id: "old-voice".into(),
            session_id: "old-voice-session".into(),
        });
        // This epoch was prepared and abandoned without granting a body.
        let (preparing, _) = retired.request(host("b")).unwrap();
        let settled = preparing.disconnected("b");
        let fresh = settled
            .rebind_retired_session("new-graphical".into(), "new-boot".into())
            .unwrap();
        assert_eq!(fresh.companion_id, old.companion_id);
        assert_eq!(fresh.session_id, "new-graphical");
        assert_eq!(fresh.boot_id, "new-boot");
        assert_eq!(fresh.epoch, token.epoch + 1);
        assert_eq!(fresh.retired_tokens, vec![token]);
        assert!(fresh.desktop_observed && !fresh.desktop_known && fresh.voice_lease.is_none());
        assert!(fresh.request(host("b")).is_err());
        assert!(fresh
            .desktop_status(false, true)
            .0
            .request(host("b"))
            .is_ok());
    }
    #[test]
    fn rebind_refuses_unretired_or_preparing_state() {
        for state in [
            active(),
            active().disconnected("a"),
            initial().request(host("a")).unwrap().0,
            initial().recall(host("a")).0,
        ] {
            assert!(state
                .rebind_retired_session("new-graphical".into(), "new-boot".into())
                .is_err());
        }
    }
    #[test]
    fn hidden_revokes_not_forgets() {
        let (s, e) = active().presence(Presence::Hidden);
        assert!(s.possible_body.is_some());
        assert_eq!(e.len(), 1);
        assert!(s.request(host("b")).is_err());
    }
    #[test]
    fn old_callbacks_rejected() {
        let s = active();
        let t = s.possible_body.clone().unwrap();
        let (s, _) = s.presence(Presence::Hidden);
        assert!(s.presented(&host("a"), &t).is_err());
    }
    #[test]
    fn delayed_presented_cannot_overwrite_a_new_target_preparation() {
        let s = active();
        let old = s.possible_body.clone().unwrap();
        let (preparing, _) = s.request(host("b")).unwrap();
        preparing.validate().unwrap();
        // A's first/duplicate presentation may arrive after B was asked to
        // prepare. It must not change Preparing to Active while retaining B.
        assert_eq!(
            preparing.presented(&host("a"), &old).unwrap_err(),
            "stale_presented"
        );
        let (s, effects) = preparing.prepared(&host("b"), 2).unwrap();
        s.validate().unwrap();
        assert_eq!(s.possible_body.as_ref(), Some(&old));
        assert!(matches!(effects[0].reply, Reply::Revoke { .. }));
        let (s, effects) = s.retired(&host("a"), &old, 1).unwrap();
        s.validate().unwrap();
        let new = s.possible_body.clone().unwrap();
        assert_eq!(new.host_id, "b");
        assert!(matches!(effects[0].reply, Reply::Grant { .. }));
        let (s, _) = s.presented(&host("b"), &new).unwrap();
        assert_eq!(s.phase, Phase::Active);
        s.validate().unwrap();
    }
    #[test]
    fn target_disconnect_does_not_grant() {
        let s = active();
        let old = s.possible_body.clone().unwrap();
        let (s, _) = s.request(host("b")).unwrap();
        let (s, _) = s.prepared(&host("b"), 2).unwrap();
        let s = s.disconnected("b");
        let (s, e) = s.retired(&host("a"), &old, 1).unwrap();
        assert!(e.is_empty());
        assert!(s.possible_body.is_none());
    }

    #[test]
    fn owner_loss_before_prepared_requires_a_fresh_handshake_after_retirement() {
        let (preparing, _) = active().request(host("b")).unwrap();
        let old = preparing.possible_body.clone().unwrap();
        let blocked = preparing.disconnected("a");
        blocked.validate().unwrap();
        assert_eq!(blocked.phase, Phase::RecoveryBlocked);
        assert_eq!(blocked.possible_body.as_ref(), Some(&old));
        assert!(blocked.prepared(&host("b"), preparing.epoch).is_err());
        assert!(blocked.request(host("b")).is_err());

        let (cleared, effects) = blocked.retired(&host("a"), &old, 1).unwrap();
        assert!(effects.is_empty());
        assert_eq!(cleared.phase, Phase::Unplaced);
        let (retry, _) = cleared.request(host("b")).unwrap();
        assert!(retry.epoch > preparing.epoch);
        assert!(retry.prepared(&host("b"), preparing.epoch).is_err());
        let (granted, effects) = retry.prepared(&host("b"), retry.epoch).unwrap();
        assert!(matches!(effects[0].reply, Reply::Grant { .. }));
        granted.validate().unwrap();
    }

    #[test]
    fn owner_loss_after_prepared_preserves_the_confirmed_target() {
        let (preparing, _) = active().request(host("b")).unwrap();
        let old = preparing.possible_body.clone().unwrap();
        let (awaiting, _) = preparing.prepared(&host("b"), preparing.epoch).unwrap();
        let blocked = awaiting.disconnected("a").disconnected("other");
        assert_eq!(blocked.target, Some(host("b")));
        let (granted, effects) = blocked.retired(&host("a"), &old, 1).unwrap();
        assert!(matches!(effects[0].reply, Reply::Grant { .. }));
        assert_eq!(granted.possible_body.as_ref().unwrap().host_id, "b");
        granted.validate().unwrap();
    }

    #[test]
    fn unrelated_disconnect_preserves_activity_and_suppression() {
        let granted = active();
        let token = granted.possible_body.as_ref().unwrap();
        let (presented, _) = granted.presented(&host("a"), token).unwrap();
        let (hidden, _) = initial().presence(Presence::Hidden);
        for original in [presented, hidden] {
            let after = original.disconnected("other");
            assert_eq!(after.phase, original.phase);
            assert_eq!(after.possible_body, original.possible_body);
            after.validate().unwrap();
        }
    }

    #[test]
    fn replacement_surface_cannot_claim_or_withdraw_the_original_grant() {
        let state = active();
        let token = state.possible_body.as_ref().unwrap();
        let replacement = Host {
            surface_id: "replacement".into(),
            ..host("a")
        };
        assert!(state.presented(&replacement, token).is_err());
        assert!(state.request_if_changed(&replacement).is_err());
        assert!(state.withdraw(&replacement).is_err());
        let (awaiting, _) = state.withdraw(&host("a")).unwrap();
        assert!(awaiting.retired(&replacement, token, 1).is_err());
        assert!(awaiting.reconciliation(&replacement).is_none());
    }

    #[test]
    fn scene_suppression_discards_speculative_target_but_keeps_current_body() {
        let mut state = initial();
        state.compositor_only = true;
        let (first, _) = state.request(host("scene")).unwrap();
        let (owner, _) = first.prepared(&host("scene"), first.epoch).unwrap();
        let (preparing, _) = owner.request(host("next")).unwrap();
        for (suppressed, effects) in [
            preparing.presence(Presence::Hidden),
            preparing.desktop_status(true, true),
            preparing.desktop_status(false, false),
        ] {
            suppressed.validate().unwrap();
            assert!(effects.is_empty());
            assert_eq!(suppressed.possible_body, owner.possible_body);
            assert!(suppressed.target.is_none());
            assert!(suppressed.prepared(&host("next"), preparing.epoch).is_err());
        }
    }
}
#[cfg(test)]
mod fault_traces {
    use super::*;
    fn h(n: u64) -> Host {
        Host {
            id: format!("h{n}"),
            incarnation: 1,
            surface_id: "s".into(),
            retirement: RetirementCapability::NativePresented,
        }
    }
    #[test]
    fn virtual_clock_adversarial_transitions_preserve_journal() {
        for seed in 1..64 {
            let mut rng = seed;
            let mut s = State::new("eva".into(), "boot".into(), "session".into());
            for i in 0..1024 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let result = match rng % 9 {
                    0 => s.request(h(rng % 4)),
                    1 => s
                        .target
                        .clone()
                        .map(|h| s.prepared(&h, s.epoch))
                        .unwrap_or_else(|| Err("none".into())),
                    2 => s
                        .possible_body
                        .clone()
                        .map(|t| {
                            s.retired(
                                &Host {
                                    id: t.host_id.clone(),
                                    incarnation: t.incarnation,
                                    surface_id: t.surface_id.clone(),
                                    retirement: RetirementCapability::NativePresented,
                                },
                                &t,
                                i + 1,
                            )
                        })
                        .unwrap_or_else(|| Err("none".into())),
                    3 => Ok(s.presence(Presence::Hidden)),
                    4 => Ok(s.presence(Presence::FollowMe)),
                    5 => Ok((s.disconnected(&format!("h{}", rng % 4)), vec![])),
                    6 => Ok((s.clone().recover(format!("boot{i}")), vec![])),
                    7 => s
                        .possible_body
                        .clone()
                        .map(|t| {
                            s.presented(
                                &Host {
                                    id: t.host_id.clone(),
                                    incarnation: t.incarnation,
                                    surface_id: t.surface_id.clone(),
                                    retirement: RetirementCapability::NativePresented,
                                },
                                &t,
                            )
                        })
                        .unwrap_or_else(|| Err("none".into())),
                    _ => Ok(s.lock(rng & 8 != 0)),
                };
                if let Ok((n, e)) = result {
                    n.validate().unwrap();
                    for effect in e {
                        if matches!(effect.reply, Reply::Grant { .. }) {
                            assert!(!n.revoke_intent);
                            assert!(n.possible_body.is_some());
                            assert!(n.target.is_none());
                        }
                    }
                    s = n;
                }
            }
        }
    }
    #[test]
    fn compositor_policy_cannot_accept_native_proof() {
        let mut s = State::new("eva".into(), "boot".into(), "session".into());
        s.require_compositor = true;
        assert!(s.request(h(1)).is_err());
    }
    #[test]
    fn counter_and_inconsistent_journal_fail_closed() {
        let mut s = State::new("eva".into(), "boot".into(), "session".into());
        s.revision = u64::MAX;
        assert!(s.validate().is_err());
        s.revision = 0;
        s.revoke_intent = true;
        assert!(s.validate().is_err());
    }
}
#[cfg(test)]
mod scene_tests {
    use super::*;
    #[test]
    fn unproven_scene_bootstrap_never_proves_removal() {
        let mut s = State::new("eva".into(), "boot".into(), "session".into());
        s.compositor_only = true;
        let h = Host {
            id: "jwm".into(),
            incarnation: 1,
            surface_id: "scene".into(),
            retirement: RetirementCapability::None,
        };
        let (s, _) = s.request(h.clone()).unwrap();
        s.validate().unwrap();
        let (s, _) = s.prepared(&h, 1).unwrap();
        let token = s.possible_body.clone().unwrap();
        let (s, _) = s.presence(Presence::Hidden);
        assert!(s.retired(&h, &token, 1).is_err());
        assert!(s.clone().recover("next".into()).possible_body.is_some());
    }
}
#[cfg(test)]
mod recall_and_retirement_tests {
    use super::*;
    fn host(id: &str) -> Host {
        Host {
            id: id.into(),
            incarnation: 1,
            surface_id: "s".into(),
            retirement: RetirementCapability::NativePresented,
        }
    }
    fn active() -> State {
        let (s, _) = State::new("eva".into(), "boot".into(), "session".into())
            .request(host("a"))
            .unwrap();
        s.prepared(&host("a"), 1).unwrap().0
    }
    #[test]
    fn hidden_recall_waits_exact_proof_then_prepares() {
        let s = active();
        let token = s.possible_body.clone().unwrap();
        let (s, _) = s.presence(Presence::Hidden);
        let (s, e) = s.recall(host("b"));
        assert_eq!(s.mode, Presence::FollowMe);
        assert!(e.is_empty());
        assert_eq!(
            s.drive_recall(&host("b")).unwrap_err(),
            "handoff_or_recovery_pending"
        );
        let (s, _) = s.retired(&host("a"), &token, 1).unwrap();
        let (next, effects) = s.drive_recall(&host("b")).unwrap();
        assert_eq!(next.revision, s.revision + 2);
        assert_eq!(next.epoch, s.epoch + 1);
        assert_eq!(next.phase, Phase::Preparing);
        assert_eq!(next.target, Some(host("b")));
        assert!(next.pending_recall.is_none() && next.possible_body.is_none());
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].host, "b");
        assert!(matches!(effects[0].reply, Reply::Prepare { epoch } if epoch == next.epoch));
        next.validate().unwrap();
    }
    #[test]
    fn same_owner_recall_only_consumes_the_exact_pending_request() {
        let owner = host("a");
        let s = active();
        let token = s.possible_body.clone().unwrap();
        let (s, _) = s.presented(&owner, &token).unwrap();
        let (s, _) = s.recall(owner.clone());
        let stale = Host {
            incarnation: owner.incarnation + 1,
            ..owner.clone()
        };
        assert_eq!(s.drive_recall(&stale).unwrap_err(), "recall_target_changed");
        let (next, effects) = s.drive_recall(&owner).unwrap();
        assert!(effects.is_empty());
        assert_eq!(next.phase, Phase::Active);
        assert_eq!(next.possible_body, Some(token));
        assert_eq!(next.epoch, s.epoch);
        assert_eq!(next.revision, s.revision + 1);
        assert!(next.pending_recall.is_none());
        assert_eq!(
            next.drive_recall(&owner).unwrap_err(),
            "recall_target_changed"
        );
        next.validate().unwrap();
    }
    #[test]
    fn locked_recall_never_unhides_lock_or_overrides_proof() {
        let (s, _) = active().lock(true);
        let (s, _) = s.recall(host("b"));
        assert!(s.locked);
        assert_eq!(s.drive_recall(&host("b")).unwrap_err(), "hidden");
        let (s, _) = s.lock(false);
        assert!(s.drive_recall(&host("b")).is_err());
        assert!(s.disconnected("b").pending_recall.is_none());
    }

    #[test]
    fn withdrawal_cancels_only_the_withdrawing_hosts_queued_recall() {
        let (queued, _) = active().recall(host("b"));
        let (unrelated, _) = queued.withdraw(&host("c")).unwrap();
        assert_eq!(unrelated.pending_recall, Some(host("b")));
        let (cancelled, effects) = unrelated.withdraw(&host("b")).unwrap();
        assert!(effects.is_empty());
        assert!(cancelled.pending_recall.is_none());
        assert_eq!(cancelled.possible_body, queued.possible_body);
        cancelled.validate().unwrap();
    }
    #[test]
    fn lost_retirement_ack_is_idempotent_across_restart() {
        let s = active();
        let t = s.possible_body.clone().unwrap();
        let (s, _) = s.withdraw(&host("a")).unwrap();
        let (s, _) = s.retired(&host("a"), &t, 8).unwrap();
        let s = s.recover("new-boot".into());
        let (n, e) = s.retired(&host("a"), &t, 8).unwrap();
        assert!(e.is_empty());
        assert!(n.possible_body.is_none());
        assert_eq!(n.retired_tokens, vec![t]);
    }
    #[test]
    fn scene_hide_recall_and_lock_keep_one_same_token() {
        let mut h = host("jwm");
        h.retirement = RetirementCapability::None;
        let mut s = State::new("eva".into(), "boot".into(), "session".into());
        s.compositor_only = true;
        let (s, _) = s.request(h.clone()).unwrap();
        let (s, _) = s.prepared(&h, 1).unwrap();
        let token = s.possible_body.clone();
        let (s, e) = s.presence(Presence::Hidden);
        assert!(e.is_empty());
        assert_eq!(s.possible_body, token);
        let (s, _) = s.recall(h.clone());
        let (s, e) = s.drive_recall(&h).unwrap();
        assert!(e.is_empty());
        assert_eq!(s.possible_body, token);
        let (s, e) = s.desktop_status(true, true);
        assert!(e.is_empty());
        assert_eq!(s.possible_body, token);
        assert!(s.request(host("other")).is_err());
        s.validate().unwrap();
    }
}
