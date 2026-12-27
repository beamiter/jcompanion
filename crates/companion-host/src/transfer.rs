//! v1 has no request IDs. Exports and revocations reply immediately, while
//! imports can finish after later controls in the same coordinator tick.
use companion_protocol::{ContextRef, Reply, Request};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Import,
    Export,
    Revoke,
}

// Upper bounds on which replies can still arrive. "transfer_unavailable"
// can settle any action, "transfer_busy" only an import or export. Do not
// guess which action failed. A later specific receipt resolves the tie.
#[derive(Default)]
struct Counts {
    total: usize,
    imports: usize,
    exports: usize,
    revocations: usize,
    imports_or_exports: usize,
}

impl Counts {
    fn sent(&mut self, action: Action) {
        self.total += 1;
        match action {
            Action::Import => self.imports += 1,
            Action::Export => self.exports += 1,
            Action::Revoke => self.revocations += 1,
        }
        if action != Action::Revoke {
            self.imports_or_exports += 1;
        }
    }

    fn settle(&mut self, status: &str) -> bool {
        match status {
            "imported" | "transfer_already_here" | "transfer_destination_has_history"
                if self.imports > 0 =>
            {
                self.imports -= 1;
                self.imports_or_exports -= 1;
            }
            "exported" | "transfer_limit" | "transfer_no_conversation" if self.exports > 0 => {
                self.exports -= 1;
                self.imports_or_exports -= 1;
            }
            "revoked" if self.revocations > 0 => self.revocations -= 1,
            "transfer_busy" if self.imports_or_exports > 0 => self.imports_or_exports -= 1,
            "transfer_unavailable" if self.total > 0 => {}
            _ => return false,
        }
        self.total -= 1;
        self.imports_or_exports = self.imports_or_exports.min(self.total);
        self.imports = self.imports.min(self.imports_or_exports);
        self.exports = self.exports.min(self.imports_or_exports);
        self.revocations = self.revocations.min(self.total);
        true
    }
}

struct Batch {
    context: ContextRef,
    counts: Counts,
    retired: bool,
}

#[derive(Default)]
pub(super) struct Receipts(Vec<Batch>);

impl Receipts {
    pub fn submit(&mut self, context: &ContextRef, request: &Request) -> bool {
        match request {
            Request::ConversationTransferImport {
                context: target,
                code,
            } if target == context
                && companion_protocol::valid_conversation_transfer_code(code) =>
            {
                self.begin(context, Action::Import)
            }
            Request::ConversationTransferExport { context: target } if target == context => {
                self.begin(context, Action::Export)
            }
            Request::ConversationTransferRevoke { context: target } if target == context => {
                self.begin(context, Action::Revoke)
            }
            _ => true,
        }
    }

    pub fn begin(&mut self, context: &ContextRef, action: Action) -> bool {
        // After New/Clear or returning to the same pane, an old import
        // success cannot be distinguished from a fresh one. Require a
        // deliberate retry once it drains, without storing either code.
        if let Some(retired) = self
            .0
            .iter_mut()
            .find(|b| b.retired && &b.context == context && b.counts.imports != 0)
        {
            // Never delay revocation. Count its receipt in the draining batch
            // so its ambiguous failure cannot free an old import slot.
            if action == Action::Revoke {
                retired.counts.sent(action);
                return true;
            }
            return false;
        }
        if let Some(batch) = self
            .0
            .iter_mut()
            .find(|b| !b.retired && b.context == *context)
        {
            batch.counts.sent(action);
            return true;
        }
        if self.0.len() == super::WORKER_QUEUE_CAPACITY {
            return action == Action::Revoke;
        }
        let mut counts = Counts::default();
        counts.sent(action);
        self.0.push(Batch {
            context: context.clone(),
            counts,
            retired: false,
        });
        true
    }

    pub fn retire(&mut self, current: Option<&ContextRef>) {
        for batch in &mut self.0 {
            if Some(&batch.context) != current {
                batch.retired = true;
            }
        }
    }

    pub fn observe(&mut self, context: &ContextRef, status: &str) -> bool {
        // Drain retired results even if their pane is no longer visible.
        let Some(i) = self
            .0
            .iter_mut()
            .position(|b| &b.context == context && b.counts.settle(status))
        else {
            return false;
        };
        let visible = !self.0[i].retired;
        if self.0[i].counts.total == 0 {
            self.0.remove(i);
        }
        visible
    }

    #[cfg(test)]
    pub fn pending(&self) -> usize {
        self.0.iter().map(|b| b.counts.total).sum()
    }
}

// An unread move resets the native card. A later export is independently
// useful: deliver its fresh code to the waiting Copy action first, then wake
// a renderer which only takes one receipt per refresh for the card reset.
#[derive(Default)]
pub(super) struct Ready {
    movement: Option<Box<Reply>>,
    other: Option<Reply>,
    refresh: bool,
}

impl Ready {
    pub fn push(&mut self, reply: Reply) {
        let Reply::ConversationTransfer { status, .. } = &reply else {
            return;
        };
        match status.as_str() {
            "moved" | "imported" => {
                self.other = None;
                self.movement = Some(Box::new(reply));
            }
            "exported" => self.other = Some(reply),
            "revoked" if self.movement.is_some() => self.other = None,
            _ if self.movement.is_none() => self.other = Some(reply),
            _ => {}
        }
    }

    pub fn retry(&mut self, context: &ContextRef) {
        self.push(Reply::ConversationTransfer {
            context: context.clone(),
            status: "transfer_retry_after_reset".into(),
            code: None,
        });
        self.refresh = true;
    }

    pub fn take(&mut self) -> Option<Reply> {
        let result = self
            .other
            .take()
            .or_else(|| self.movement.take().map(|r| *r));
        self.refresh = self.movement.is_some();
        result
    }

    pub fn refresh(&mut self) -> bool {
        std::mem::take(&mut self.refresh)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    #[test]
    fn ambiguous_failures_only_leave_possible_receipts_outstanding() {
        for (control, success) in [(Export, "exported"), (Revoke, "revoked")] {
            for second in [success, "imported"] {
                let mut counts = Counts::default();
                counts.sent(control);
                counts.sent(Import);
                assert!(counts.settle("transfer_unavailable"));
                assert!(counts.settle(second));
                assert!(!counts.settle("imported"));
            }
        }
        let mut counts = Counts::default();
        counts.sent(Import);
        counts.sent(Revoke);
        assert!(counts.settle("transfer_busy"));
        assert!(!counts.settle("imported"));
        assert!(counts.settle("revoked"));
    }
}
