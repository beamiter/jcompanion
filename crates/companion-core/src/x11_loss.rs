use super::{Effect, Phase, State};
use companion_protocol::{
    x11_loss::{X11LossReceipt, X11SurfaceBinding},
    Reply,
};

impl State {
    pub(super) fn validate_x11_loss(&self) -> Result<(), String> {
        if self.x11_loss_binding.as_ref().is_some_and(|binding| {
            !binding.valid()
                || binding.session_id != self.session_id
                || self.possible_body.as_ref() != Some(&binding.token)
        }) {
            return Err("invalid_x11_loss_binding".into());
        }
        if self.last_x11_loss_receipt.as_ref().is_some_and(|receipt| {
            !receipt.valid() || !self.retired_tokens.contains(&receipt.binding.token)
        }) {
            return Err("invalid_x11_loss_history".into());
        }
        Ok(())
    }

    /// Associate the original native lifetime with a newly issued grant. The
    /// caller must verify enrollment with the desktop authority and persist
    /// this returned state in the same commit as the grant before sending it.
    pub fn bind_x11_grant(
        (mut state, effects): (Self, Vec<Effect>),
        binding: X11SurfaceBinding,
    ) -> Result<(Self, Vec<Effect>), String> {
        state.validate()?;
        let [Effect {
            host,
            reply: Reply::Grant { token, revision },
        }] = effects.as_slice()
        else {
            return Err("x11_loss_binding_requires_exact_grant".into());
        };
        if !binding.valid()
            || state.compositor_only
            || state.phase != Phase::Granted
            || state.x11_loss_binding.is_some()
            || binding.session_id != state.session_id
            || *revision != state.revision
            || host != &token.host_id
            || &binding.token != token
            || state.possible_body.as_ref() != Some(token)
        {
            return Err("x11_loss_binding_requires_exact_grant".into());
        }
        state.x11_loss_binding = Some(binding);
        Ok((state, effects))
    }

    /// Reduce evidence from a trusted native observer for a revoked body. The
    /// caller authenticates the live observer and its actual server
    /// destruction, cache purge and completed compositor frame. Correlation
    /// data in the receipt cannot establish any of those facts on its own.
    pub fn retire_x11_loss(&self, receipt: &X11LossReceipt) -> Result<(Self, Vec<Effect>), String> {
        self.validate()?;
        if !receipt.valid() || receipt.binding.session_id != self.session_id {
            return Err("invalid_x11_loss_receipt".into());
        }
        if self.last_x11_loss_receipt.as_ref() == Some(receipt) {
            return Ok((self.clone(), vec![]));
        }
        if !self.revoke_intent
            || !matches!(
                self.phase,
                Phase::RecoveryBlocked | Phase::AwaitingRemovalProof
            )
            || self.x11_loss_binding.as_ref() != Some(&receipt.binding)
        {
            return Err("x11_loss_receipt_does_not_match_blocked_body".into());
        }
        let mut next = self.clone();
        next.last_x11_loss_receipt = Some(receipt.clone());
        next.finish_retirement(&receipt.binding.token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use companion_protocol::{x11_loss::X11LossVersion, Host, RetirementCapability};

    fn initial() -> State {
        State::new("eva".into(), "boot".into(), "seat-session".into())
    }

    fn host(id: &str) -> Host {
        Host {
            id: id.into(),
            incarnation: 1,
            surface_id: "main".into(),
            retirement: RetirementCapability::NativePresented,
        }
    }

    fn issue(state: &State, host: &Host) -> (State, Vec<Effect>) {
        let preparing = state.request(host.clone()).unwrap().0;
        preparing.prepared(host, preparing.epoch).unwrap()
    }

    fn receipt(state: &State, window_generation: u64) -> X11LossReceipt {
        X11LossReceipt {
            binding: X11SurfaceBinding {
                version: X11LossVersion::V1,
                token: state.possible_body.clone().unwrap(),
                session_id: state.session_id.clone(),
                binding_id: format!("binding-{window_generation}"),
                observer_generation: "wm-native-instance".into(),
                server_generation: "x11-server".into(),
                root_xid: 1,
                window_xid: 14,
                window_generation,
                owner_pid: 230,
                owner_start_ticks: 299,
                route_generation: 1,
                enrollment_serial: 5,
            },
            destroy_serial: 6,
            purge_serial: 7,
            frame_serial: 8,
            submitted_sbc: 43,
            completed_sbc: 44,
        }
    }

    fn bind(change: (State, Vec<Effect>), generation: u64) -> (State, X11LossReceipt) {
        let receipt = receipt(&change.0, generation);
        let (bound, _) = State::bind_x11_grant(change, receipt.binding.clone()).unwrap();
        (bound, receipt)
    }

    fn reload(state: &State) -> State {
        let restored: State = serde_json::from_slice(&serde_json::to_vec(state).unwrap()).unwrap();
        restored.validate().unwrap();
        restored
    }

    #[test]
    fn binding_must_match_the_issued_grant_and_legacy_journals_still_round_trip() {
        let (granted, effects) = issue(&initial(), &host("original"));
        let legacy = serde_json::to_value(&granted).unwrap();
        assert!(legacy.get("x11_loss_binding").is_none());
        assert!(legacy.get("last_x11_loss_receipt").is_none());
        let restored: State = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(serde_json::to_value(restored).unwrap(), legacy);

        let original = receipt(&granted, 2).binding;
        assert!(State::bind_x11_grant((granted.clone(), vec![]), original.clone()).is_err());
        let mut wrong_native_host = original.clone();
        wrong_native_host.token.incarnation += 1;
        assert!(
            State::bind_x11_grant((granted.clone(), effects.clone()), wrong_native_host).is_err()
        );
        let mut unknown_window = original.clone();
        unknown_window.window_generation = 0;
        assert!(State::bind_x11_grant((granted.clone(), effects.clone()), unknown_window).is_err());
        let mut wrong_session = original.clone();
        wrong_session.session_id = "another-seat".into();
        assert!(State::bind_x11_grant((granted.clone(), effects.clone()), wrong_session).is_err());

        let (bound, grant) = State::bind_x11_grant((granted, effects), original.clone()).unwrap();
        assert_eq!(reload(&bound).x11_loss_binding, Some(original.clone()));
        assert!(State::bind_x11_grant((bound, grant), original).is_err());
    }

    #[test]
    fn exact_loss_advances_only_once_and_never_retires_the_recycled_xid() {
        let a = host("original");
        let b = host("successor");
        let (state, old) = bind(issue(&initial(), &a), 2);
        let active = state.presented(&a, &old.binding.token).unwrap().0;
        assert!(active.retire_x11_loss(&old).is_err());
        let awaiting = issue(&active, &b).0;
        assert_eq!(awaiting.phase, Phase::AwaitingRemovalProof);
        let blocked = reload(&awaiting.disconnected(&a.id));
        assert_eq!(blocked.phase, Phase::RecoveryBlocked);
        let replacement = blocked.retire_x11_loss(&old).unwrap();
        assert!(
            matches!(replacement.1.as_slice(), [Effect { host, reply: Reply::Grant { .. } }] if host == &b.id)
        );
        let (newer, recycled) = bind(replacement, 3);
        assert_eq!(recycled.binding.window_xid, old.binding.window_xid);
        assert_ne!(
            recycled.binding.window_generation,
            old.binding.window_generation
        );
        assert_eq!(
            newer.retired_tokens.as_slice(),
            std::slice::from_ref(&old.binding.token)
        );
        assert!(recycled.binding.token.epoch > old.binding.token.epoch);

        let blocked_again = reload(&newer.disconnected(&b.id));
        let (unchanged, effects) = blocked_again.retire_x11_loss(&old).unwrap();
        assert!(effects.is_empty());
        assert_eq!(unchanged.revision, blocked_again.revision);
        assert_eq!(unchanged.x11_loss_binding, Some(recycled.binding));
        let mut forged_replay = old;
        forged_replay.completed_sbc += 1;
        assert!(blocked_again.retire_x11_loss(&forged_replay).is_err());
    }

    #[test]
    fn wrong_lifetimes_and_unconfirmed_frames_leave_the_durable_body_blocked() {
        let owner = host("original");
        let (state, original) = bind(issue(&initial(), &owner), 2);
        let blocked = reload(
            &state
                .disconnected(&owner.id)
                .recover("another-daemon".into()),
        );
        assert_eq!(blocked.x11_loss_binding.as_ref(), Some(&original.binding));
        assert_ne!(blocked.boot_id, original.binding.token.boot_id);
        let alterations: &[fn(&mut X11LossReceipt)] = &[
            |r| r.binding.token.boot_id = "another-daemon".into(),
            |r| r.binding.token.epoch += 1,
            |r| r.binding.binding_id = "different-binding".into(),
            |r| r.binding.observer_generation = "new-registrar".into(),
            |r| r.binding.server_generation = "new-x11-server".into(),
            |r| r.binding.route_generation += 1,
            |r| r.binding.window_xid += 1,
            |r| r.binding.window_generation += 1,
            |r| r.binding.owner_start_ticks += 1,
            |r| r.destroy_serial = r.binding.enrollment_serial,
            |r| r.purge_serial = r.destroy_serial,
            |r| r.frame_serial = r.purge_serial,
            |r| r.completed_sbc = r.submitted_sbc - 1,
            |r| r.submitted_sbc = 0,
        ];
        for alter in alterations {
            let mut receipt = original.clone();
            alter(&mut receipt);
            assert!(blocked.retire_x11_loss(&receipt).is_err(), "{receipt:?}");
        }
        assert_eq!(blocked.retired_tokens, []);
        let (cleared, effects) = blocked.retire_x11_loss(&original).unwrap();
        assert!(effects.is_empty());
        assert_eq!(cleared.phase, Phase::Unplaced);
        assert!(cleared.possible_body.is_none());
        assert!(cleared.x11_loss_binding.is_none());
        assert_eq!(reload(&cleared).last_x11_loss_receipt, Some(original));
    }

    #[test]
    fn ordinary_retirement_stays_available_and_loss_receipts_cannot_migrate_sessions() {
        let original = host("original");
        let (state, loss) = bind(issue(&initial(), &original), 2);
        let blocked = state.disconnected(&original.id);
        let (normally_retired, _) = blocked.retired(&original, &loss.binding.token, 1).unwrap();
        assert!(normally_retired.x11_loss_binding.is_none());
        assert!(normally_retired.last_x11_loss_receipt.is_none());
        assert!(normally_retired.retire_x11_loss(&loss).is_err());

        let locked = blocked.desktop_status(true, true).0;
        let (retired, effects) = locked.retire_x11_loss(&loss).unwrap();
        assert!(effects.is_empty());
        assert_eq!(retired.phase, Phase::Suppressed);
        let next = retired
            .rebind_retired_session("fresh-session".into(), "fresh-boot".into())
            .unwrap();
        next.validate().unwrap();
        assert!(next.retire_x11_loss(&loss).is_err());
    }

    #[test]
    fn loss_receipt_is_compacted_with_its_retired_token() {
        let owner = host("original");
        let (state, loss) = bind(issue(&initial(), &owner), 2);
        let mut state = state
            .disconnected(&owner.id)
            .retire_x11_loss(&loss)
            .unwrap()
            .0;
        for _ in 0..64 {
            let granted = issue(&state, &owner).0;
            let token = granted.possible_body.clone().unwrap();
            state = granted
                .disconnected(&owner.id)
                .retired(&owner, &token, 1)
                .unwrap()
                .0;
        }
        state.validate().unwrap();
        assert_eq!(state.retired_tokens.len(), 64);
        assert!(state.last_x11_loss_receipt.is_none());
        assert!(state.retire_x11_loss(&loss).is_err());
    }

    #[test]
    fn versioned_binding_is_strict_and_inconsistent_journals_are_rejected() {
        let owner = host("original");
        let (state, original) = bind(issue(&initial(), &owner), 2);
        let mut unknown = serde_json::to_value(&original).unwrap();
        unknown["binding"]["version"] = "v2".into();
        assert!(serde_json::from_value::<X11LossReceipt>(unknown).is_err());
        let mut unexpected_field = serde_json::to_value(&original).unwrap();
        unexpected_field["binding"]["synthetic"] = false.into();
        assert!(serde_json::from_value::<X11LossReceipt>(unexpected_field).is_err());

        let mut orphan_binding = state.clone();
        orphan_binding.possible_body = None;
        assert!(orphan_binding.validate().is_err());
        let mut unrecorded_history = state;
        unrecorded_history.last_x11_loss_receipt = Some(original);
        assert!(unrecorded_history.validate().is_err());
    }
}
