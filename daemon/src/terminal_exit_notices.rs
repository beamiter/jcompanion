//! Local exit notices. Native body recovery uses its own retirement authority.
use crate::{
    terminal_losses::{Displayed, Losses, Source},
    terminal_process::ProcessProbe,
    Peer,
};
use companion_cognition::{
    budget,
    trigger::{Conditions, Limiter, Proactivity, Trigger, Wake},
    world::Observed,
};
use companion_protocol::{valid_notice, ContextRef, Host, Notice};
use std::collections::HashMap;

#[derive(Default)]
pub(crate) struct Monitor {
    losses: Losses,
    probes: HashMap<u64, ProcessProbe>,
}

pub(crate) struct View {
    pub now_ms: u64,
    pub proactivity: Proactivity,
    pub desktop_usable: bool,
    pub focus_mode: bool,
    pub voice_active: bool,
    pub inflight: bool,
}

pub(crate) struct Delivery {
    pub peer: u64,
    pub notice: Notice,
    pub cause: String,
}

impl Monitor {
    pub fn disconnected(
        &mut self,
        connection: u64,
        host: Host,
        context: ContextRef,
        probe: ProcessProbe,
        now_ms: u64,
    ) -> Option<Displayed> {
        let source = Source {
            connection,
            host,
            context,
            process: probe.identity,
            application: probe.application,
        };
        let retired = self.losses.record(source, now_ms).and_then(|entry| {
            self.probes.remove(&entry.source.connection);
            entry.displayed
        });
        if self
            .losses
            .entries_mut()
            .any(|entry| entry.source.connection == connection)
        {
            if let Some(exit) = probe.exit() {
                self.losses
                    .confirm_exit(connection, &probe.identity, exit.signal, now_ms);
            } else {
                self.probes.insert(connection, probe);
            }
        }
        retired
    }

    pub fn reconnected(&mut self, host: &str) -> Vec<Displayed> {
        self.losses
            .cancel_host(host)
            .into_iter()
            .filter_map(|entry| {
                self.probes.remove(&entry.source.connection);
                entry.displayed
            })
            .collect()
    }

    pub fn tick(
        &mut self,
        peers: &HashMap<u64, Peer>,
        view: View,
        limiter: &mut Limiter,
        notice_seq: &mut u64,
    ) -> (Vec<Displayed>, Vec<Delivery>) {
        let confirmations: Vec<_> = self
            .losses
            .entries_mut()
            .filter(|entry| entry.confirmation_pending(view.now_ms))
            .filter_map(|entry| {
                let connection = entry.source.connection;
                let probe = self.probes.get(&connection)?;
                Some((connection, probe.identity, probe.exit()?.signal))
            })
            .collect();
        for (connection, identity, signal) in confirmations {
            self.losses
                .confirm_exit(connection, &identity, signal, view.now_ms);
            self.probes.remove(&connection);
        }

        let mut revoked = Vec::new();
        let mut deliveries = Vec::new();
        let mut expired = Vec::new();
        let can_notify =
            view.desktop_usable && !view.focus_mode && view.proactivity != Proactivity::Quiet;
        for entry in self.losses.entries_mut() {
            if view.now_ms >= entry.expires_at_ms {
                expired.push(entry.source.connection);
                continue;
            }
            if let Some(shown) = &entry.displayed {
                let still_visible = can_notify
                    && peers.get(&shown.peer).is_some_and(|peer| {
                        recipient_context(peer, &entry.source)
                            .is_some_and(|context| context == &shown.context)
                    });
                if !still_visible {
                    revoked.extend(entry.displayed.take());
                }
                continue;
            }
            if !can_notify || !entry.ready(view.now_ms) {
                continue;
            }
            let Some((peer_id, peer, context)) = peers
                .iter()
                .filter_map(|(&id, peer)| Some((id, peer, recipient_context(peer, &entry.source)?)))
                .max_by_key(|(id, peer, _)| (peer.focused, peer.last_activity, *id))
            else {
                continue;
            };
            let cause = format!("terminal-host-{}", entry.source.connection);
            let conditions = Conditions {
                now_ms: view.now_ms,
                proactivity: view.proactivity,
                desktop_usable: view.desktop_usable,
                voice_active: view.voice_active,
                inflight: view.inflight,
                budget: budget::State::Normal,
                last_input_ms: (peer.input || peer.selecting).then_some(view.now_ms),
                focus_mode: view.focus_mode,
                relevant: true,
            };
            if !matches!(
                limiter.evaluate(
                    Trigger::TerminalHostExit,
                    &cause,
                    Observed::New,
                    &conditions
                ),
                Wake::Cognize { .. }
            ) {
                continue;
            }
            *notice_seq += 1;
            let application = entry
                .source
                .application
                .map_or_else(String::new, |name| format!("{name} "));
            let signal = entry.signal.map_or_else(String::new, |signal| {
                format!("系统状态记录到信号 {signal}。")
            });
            let notice = Notice {
                notice_id: format!("notice-{notice_seq}"),
                context: context.clone(),
                task_ref: format!("host:{}", entry.source.host.id),
                mode: "report_status".into(),
                text: format!("{application}终端宿主进程已退出。{signal}"),
                explanation: "进程退出由其连接绑定的内核进程描述符确认。未收到该宿主的关闭确认。"
                    .into(),
                evidence_refs: vec![format!("evt:host:exit:{}", entry.source.connection)],
                offer: None,
            };
            if valid_notice(&notice) {
                limiter.dispatched(&cause, view.now_ms);
                entry.mark_shown(Displayed {
                    peer: peer_id,
                    context: context.clone(),
                    notice_id: notice.notice_id.clone(),
                });
                deliveries.push(Delivery {
                    peer: peer_id,
                    notice,
                    cause,
                });
            }
        }
        for connection in expired {
            self.probes.remove(&connection);
            revoked.extend(
                self.losses
                    .clear(connection)
                    .and_then(|entry| entry.displayed),
            );
        }
        (revoked, deliveries)
    }
}

fn recipient_context<'a>(peer: &'a Peer, source: &Source) -> Option<&'a ContextRef> {
    let context = peer.context.as_ref()?;
    let host = peer.host.as_ref()?;
    let visible = match source.context.project_id.as_deref() {
        Some(project) => context.project_id.as_deref() == Some(project),
        None => context.project_id.is_none() && context.task_id.is_none(),
    };
    (peer.terminal_host_notices
        && peer.notices
        && peer.proactivity_controls
        && peer.admission.admitted
        && !peer.withdrawing
        && !peer.delivery_failed
        && context.host_id == host.id
        && visible)
        .then_some(context)
}
