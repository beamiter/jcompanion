use super::State;

fn generation_tag(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn kernel_generation(daemon_id: &str) -> Option<(&str, &str)> {
    let mut fields = daemon_id.split(':');
    let (Some("kb1"), Some(machine), Some(kernel), Some(instance), None) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    ) else {
        return None;
    };
    [machine, kernel, instance]
        .into_iter()
        .all(generation_tag)
        .then_some((machine, kernel))
}

impl State {
    /// Recover a native grant whose originating kernel has ended. The caller
    /// derives `current_daemon_id` locally and authenticates the new desktop.
    pub fn retire_previous_kernel_body(self, current_daemon_id: &str) -> Result<Self, String> {
        self.validate()?;
        let Some(token) = &self.possible_body else {
            return Ok(self);
        };
        let (Some((old_machine, old_kernel)), Some((latest_machine, latest_kernel))) = (
            kernel_generation(&token.boot_id),
            kernel_generation(current_daemon_id),
        ) else {
            return Ok(self);
        };
        if old_machine != latest_machine || old_kernel == latest_kernel {
            return Ok(self);
        }
        self.retire_lost_body()
    }

    /// Recover a pre-fingerprint grant after the local operator has confirmed
    /// that its native surface is gone. Match the reviewed grant even if
    /// a newer coordinator has already rotated the journal's own boot ID.
    pub fn retire_legacy_body(self, session: &str, boot: &str, epoch: u64) -> Result<Self, String> {
        self.validate()?;
        if self.session_id != session
            || !generation_tag(boot)
            || !self
                .possible_body
                .as_ref()
                .is_some_and(|token| token.boot_id == boot && token.epoch == epoch)
        {
            return Err("legacy_body_confirmation_mismatch".into());
        }
        self.retire_lost_body()
    }

    fn retire_lost_body(mut self) -> Result<Self, String> {
        let token = self.possible_body.clone().ok_or("no_possible_body")?;
        // Discard speculative placement and wait for the desktop observer.
        self.target = None;
        self.pending_recall = None;
        self.desktop_observed = true;
        self.desktop_known = false;
        self.finish_retirement(&token).map(|(state, _)| state)
    }
}
