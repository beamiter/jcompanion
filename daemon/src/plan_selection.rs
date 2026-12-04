//! Connection-owned selection receipts over the existing pending proposals and
//! plan runtime. Receipt identities never authorize work after replacement,
//! context changes, decline or consumption.
use crate::{operation_log::Log, plan_runtime, PendingProposal, ProposalAction};
use companion_protocol::{ContextRef, PreparedPlanNode, Reply, Request};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

#[derive(Clone)]
struct Choice {
    selection: plan_runtime::Selection,
    selection_id: Option<String>,
    evidence_digest: Option<String>,
    prepared: Option<PreparedPlanNode>,
}
struct Seen {
    fingerprint: Vec<u8>,
    selection_id: Option<String>,
    status: &'static str,
}
#[derive(Default)]
pub struct Registry {
    current: HashMap<u64, Choice>,
    guarded: HashMap<(u64, String), String>,
    requests: HashMap<(u64, String), Seen>,
}
fn pending_matches(
    peer: u64,
    selection: &plan_runtime::Selection,
    proposals: &HashMap<String, PendingProposal>,
) -> bool {
    proposals
        .get(&selection.proposal_id)
        .is_some_and(|proposal| {
            proposal.peer == peer
                && proposal.context == selection.context
                && proposal.digest == selection.digest
                && matches!(
                    proposal.action,
                    ProposalAction::Handoff { repair: None, .. }
                )
        })
}
fn reviewed_ready(
    selection: &plan_runtime::Selection,
    digest: &str,
    plans: &plan_runtime::Store,
    log: &Log,
) -> Result<(), &'static str> {
    let (graph, nodes) = plans.view(&selection.plan_id, &selection.context, log)?;
    if plan_runtime::evidence_digest(
        &selection.plan_id,
        &selection.context,
        &graph,
        &nodes,
        plans.control_revision(&selection.plan_id, &selection.context)?,
    ) != digest
    {
        return Err("plan_evidence_stale");
    }
    plans.select(selection, log)
}
impl Registry {
    pub fn context_changed(&mut self, peer: u64, context: Option<&ContextRef>) {
        if self
            .current
            .get(&peer)
            .is_some_and(|choice| Some(&choice.selection.context) != context)
        {
            self.current.remove(&peer);
        }
    }
    pub fn drop_peer(&mut self, peer: u64) {
        self.current.remove(&peer);
        self.guarded.retain(|(owner, _), _| *owner != peer);
        self.requests.retain(|(owner, _), _| *owner != peer);
    }
    pub fn prune(&mut self, proposals: &HashMap<String, PendingProposal>) {
        self.guarded.retain(|(peer, id), _| {
            proposals
                .get(id)
                .is_some_and(|proposal| proposal.peer == *peer)
        });
        self.current.retain(|peer, choice| {
            choice.prepared.is_some() || pending_matches(*peer, &choice.selection, proposals)
        });
    }
    pub fn retire_plan(&mut self, plan_id: &str) -> Vec<String> {
        let mut removed = HashSet::new();
        self.current.retain(|_, choice| {
            if choice.selection.plan_id == plan_id {
                removed.insert(choice.selection.proposal_id.clone());
                false
            } else {
                true
            }
        });
        self.guarded.retain(|(_, source), plan| {
            if plan == plan_id {
                removed.insert(source.clone());
                false
            } else {
                true
            }
        });
        removed.into_iter().collect()
    }
    /// Revoke old control receipts while retaining source guards so old
    /// generic approval cannot silently fall back to an unbound handoff.
    pub fn transferred(&mut self, plan_id: &str) {
        self.current.retain(|peer, choice| {
            if choice.selection.plan_id == plan_id {
                self.guarded.insert(
                    (*peer, choice.selection.proposal_id.clone()),
                    plan_id.into(),
                );
                false
            } else {
                true
            }
        });
    }
    pub fn consume(&mut self, peer: u64, proposal_id: &str) {
        if self
            .current
            .get(&peer)
            .is_some_and(|choice| choice.selection.proposal_id == proposal_id)
        {
            self.current.remove(&peer);
        }
        self.guarded.remove(&(peer, proposal_id.into()));
    }
    pub fn select_legacy(
        &mut self,
        peer: u64,
        selection: plan_runtime::Selection,
    ) -> Result<(), &'static str> {
        if self
            .guarded
            .contains_key(&(peer, selection.proposal_id.clone()))
            || self
                .current
                .get(&peer)
                .is_some_and(|choice| choice.selection_id.is_some())
        {
            return Err("plan_selection_requires_reviewed_route");
        }
        self.current.insert(
            peer,
            Choice {
                selection,
                selection_id: None,
                evidence_digest: None,
                prepared: None,
            },
        );
        Ok(())
    }
    pub fn generic_selection(
        &self,
        peer: u64,
        proposal_id: &str,
        context: &ContextRef,
        digest: &str,
        plans: &plan_runtime::Store,
        log: &Log,
    ) -> Result<Option<plan_runtime::Selection>, &'static str> {
        if self.guarded.contains_key(&(peer, proposal_id.into())) {
            return Err("plan_selection_requires_receipt");
        }
        let Some(choice) = self.current.get(&peer) else {
            return Ok(None);
        };
        if choice.selection.proposal_id != proposal_id {
            return if choice.selection_id.is_some() {
                Ok(None)
            } else {
                Err("plan_approval_mismatch")
            };
        }
        if choice.selection_id.is_some() {
            return Err("plan_selection_requires_receipt");
        }
        if choice.selection.context != *context || choice.selection.digest != digest {
            return Err("plan_approval_mismatch");
        }
        plans.select(&choice.selection, log)?;
        Ok(Some(choice.selection.clone()))
    }
    pub fn approved_selection(
        &self,
        peer: u64,
        context: &ContextRef,
        selection_id: &str,
        proposals: &HashMap<String, PendingProposal>,
        plans: &plan_runtime::Store,
        log: &Log,
    ) -> Result<(plan_runtime::Selection, Option<PendingProposal>), &'static str> {
        let choice = self
            .current
            .get(&peer)
            .filter(|choice| choice.selection_id.as_deref() == Some(selection_id))
            .ok_or("plan_selection_stale")?;
        if choice.selection.context != *context {
            return Err("stale_context");
        }
        if choice.prepared.is_none() && !pending_matches(peer, &choice.selection, proposals) {
            return Err("proposal_stale");
        }
        reviewed_ready(
            &choice.selection,
            choice
                .evidence_digest
                .as_deref()
                .ok_or("plan_selection_stale")?,
            plans,
            log,
        )?;
        // A prepared plan node is private to its receipt. Materialize the
        // handoff action only in this authorized dispatch, never in the
        // ordinary proposal registry.
        let prepared = choice.prepared.as_ref().map(|preview| PendingProposal {
            peer,
            context: context.clone(),
            digest: choice.selection.digest.clone(),
            action: ProposalAction::Handoff {
                title: preview.title.clone(),
                goal: String::new(),
                decision_id: preview.proposal_id.clone(),
                repair: None,
            },
        });
        Ok((choice.selection.clone(), prepared))
    }

    pub fn prepare_node(
        &mut self,
        peer: u64,
        request: &Request,
        authorized: Result<(), &'static str>,
        plans: &plan_runtime::Store,
        log: &Log,
    ) -> Reply {
        let Request::PlanPrepareNode {
            request_id,
            context,
            plan_id,
            node_id,
            evidence_digest,
        } = request
        else {
            unreachable!("typed node preparation");
        };
        let fingerprint =
            Sha256::digest(serde_json::to_vec(request).expect("serializable preparation")).to_vec();
        let key = (peer, request_id.clone());
        let result = if let Some(seen) = self.requests.get(&key) {
            if seen.fingerprint != fingerprint {
                Err("plan_selection_request_conflict")
            } else if seen.status != "plan_node_prepared" {
                Err(seen.status)
            } else {
                authorized.and_then(|()| {
                    let choice = self
                        .current
                        .get(&peer)
                        .filter(|choice| choice.selection_id == seen.selection_id)
                        .ok_or("plan_selection_stale")?;
                    reviewed_ready(&choice.selection, evidence_digest, plans, log)?;
                    choice.prepared.clone().ok_or("plan_selection_stale")
                })
            }
        } else {
            let result = authorized.and_then(|()| {
                let (title, goal) =
                    plans.prepare_node(plan_id, node_id, context, evidence_digest, log)?;
                let selection_id = format!(
                    "selection-{}",
                    crate::storage::random_id().map_err(|_| "selection_id_unavailable")?
                );
                let proposal_id = format!(
                    "plan-node-{}",
                    crate::storage::random_id().map_err(|_| "selection_id_unavailable")?
                );
                let prepared = PreparedPlanNode {
                    selection_id,
                    proposal_id,
                    title,
                    goal,
                };
                let digest = format!(
                    "{:x}",
                    Sha256::digest(
                        format!(
                            "{}\0{evidence_digest}\0{}",
                            prepared.proposal_id, prepared.goal
                        )
                        .as_bytes()
                    )
                );
                self.current.insert(
                    peer,
                    Choice {
                        selection: plan_runtime::Selection {
                            plan_id: plan_id.clone(),
                            node_id: node_id.clone(),
                            context: context.clone(),
                            proposal_id: prepared.proposal_id.clone(),
                            digest,
                        },
                        selection_id: Some(prepared.selection_id.clone()),
                        evidence_digest: Some(evidence_digest.clone()),
                        prepared: Some(prepared.clone()),
                    },
                );
                Ok(prepared)
            });
            self.requests.insert(
                key,
                Seen {
                    fingerprint,
                    selection_id: result.as_ref().ok().map(|draft| draft.selection_id.clone()),
                    status: result
                        .as_ref()
                        .map(|_| "plan_node_prepared")
                        .unwrap_or_else(|error| *error),
                },
            );
            result
        };
        Reply::PlanNodePreparationResult {
            request_id: request_id.clone(),
            context: context.clone(),
            plan_id: plan_id.clone(),
            node_id: node_id.clone(),
            evidence_digest: evidence_digest.clone(),
            status: result
                .as_ref()
                .map(|_| "plan_node_prepared")
                .unwrap_or_else(|error| *error)
                .into(),
            prepared: result.ok(),
        }
    }
    pub fn select_reviewed(
        &mut self,
        peer: u64,
        request: &Request,
        authorized: Result<(), &'static str>,
        proposals: &HashMap<String, PendingProposal>,
        plans: &plan_runtime::Store,
        log: &Log,
    ) -> Reply {
        let Request::PlanSelectReviewed {
            request_id,
            context,
            plan_id,
            node_id,
            proposal_id,
            proposal_digest,
            evidence_digest,
        } = request
        else {
            unreachable!("typed selection request");
        };
        let selection = plan_runtime::Selection {
            plan_id: plan_id.clone(),
            node_id: node_id.clone(),
            context: context.clone(),
            proposal_id: proposal_id.clone(),
            digest: proposal_digest.clone(),
        };
        // An owned source which entered the reviewed plan route cannot fall back
        // to an unrelated generic approval after a failed or replaced selection.
        if proposals.get(proposal_id).is_some_and(|proposal| {
            proposal.peer == peer
                && matches!(
                    proposal.action,
                    ProposalAction::Handoff { repair: None, .. }
                )
        }) {
            self.guarded
                .entry((peer, proposal_id.clone()))
                .or_insert_with(|| plan_id.clone());
        }
        let fingerprint =
            Sha256::digest(serde_json::to_vec(request).expect("serializable selection")).to_vec();
        let key = (peer, request_id.clone());
        let result = if let Some(seen) = self.requests.get(&key) {
            if seen.fingerprint != fingerprint {
                Err("plan_selection_request_conflict")
            } else if seen.status != "plan_node_selected" {
                Err(seen.status)
            } else if let Err(error) = authorized {
                Err(error)
            } else if !pending_matches(peer, &selection, proposals) {
                Err("proposal_stale")
            } else if self
                .current
                .get(&peer)
                .is_none_or(|choice| choice.selection_id != seen.selection_id)
            {
                Err("plan_selection_stale")
            } else {
                reviewed_ready(&selection, evidence_digest, plans, log)
                    .map(|()| seen.selection_id.clone().expect("positive receipt"))
            }
        } else {
            let result = authorized.and_then(|()| {
                if !pending_matches(peer, &selection, proposals) {
                    return Err("proposal_stale");
                }
                reviewed_ready(&selection, evidence_digest, plans, log)?;
                let id = format!(
                    "selection-{}",
                    crate::storage::random_id().map_err(|_| "selection_id_unavailable")?
                );
                self.guarded
                    .insert((peer, proposal_id.clone()), plan_id.clone());
                self.current.insert(
                    peer,
                    Choice {
                        selection: selection.clone(),
                        selection_id: Some(id.clone()),
                        evidence_digest: Some(evidence_digest.clone()),
                        prepared: None,
                    },
                );
                Ok(id)
            });
            self.requests.insert(
                key,
                Seen {
                    fingerprint,
                    selection_id: result.as_ref().ok().cloned(),
                    status: result
                        .as_ref()
                        .map(|_| "plan_node_selected")
                        .unwrap_or_else(|error| *error),
                },
            );
            result
        };
        Reply::PlanSelectionResult {
            request_id: request_id.clone(),
            context: context.clone(),
            plan_id: plan_id.clone(),
            node_id: node_id.clone(),
            proposal_id: proposal_id.clone(),
            proposal_digest: proposal_digest.clone(),
            evidence_digest: evidence_digest.clone(),
            selection_id: result.as_ref().ok().cloned(),
            status: result
                .map(|_| "plan_node_selected")
                .unwrap_or_else(|error| error)
                .into(),
        }
    }
}
