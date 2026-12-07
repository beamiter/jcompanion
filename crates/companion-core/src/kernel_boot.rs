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
    pub fn retire_previous_kernel_body(mut self, current_daemon_id: &str) -> Result<Self, String> {
        self.validate()?;
        let Some(token) = self.possible_body.clone() else {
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

        // The old target and desktop observation belong to the ended kernel.
        self.target = None;
        self.pending_recall = None;
        self.desktop_observed = true;
        self.desktop_known = false;
        self.finish_retirement(&token).map(|(state, _)| state)
    }
}
