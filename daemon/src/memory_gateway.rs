//! Explicit management requests only. Models cannot call this gateway.
use companion_memory as memory;
use companion_protocol::*;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::Path};
pub struct Gateway {
    scope_reviews: HashMap<String, (u64, ContextRef, MemoryScope, String)>,
    grants: HashMap<u64, Vec<MemoryScope>>,
    store: Option<memory::Store>,
    reviews: HashMap<(u64, u64), ReviewBinding>,
}
struct ReviewBinding {
    context: ContextRef,
    withdraw_on_lock: bool,
}
/// Entries selected together for one current question, before route-specific encoding.
pub struct Recall {
    rows: Vec<(MemoryScope, memory::Entry, memory::EntryMetadata)>,
    now: u64,
}
enum MemoryQuery<'a> {
    Question(&'a str),
    Literal(&'a str),
}
impl Recall {
    pub fn into_prompt(self) -> Result<Vec<String>, String> {
        let mut bytes = 0;
        self.rows
            .into_iter()
            .map(|(_, entry, metadata)| {
                let text = prompt_entry(&entry, metadata.confidence, self.now)?;
                bytes += text.len();
                if bytes > DIALOGUE_MEMORY_BYTES {
                    return Err("memory_context_budget_narrow_scope".into());
                }
                Ok(text)
            })
            .collect()
    }

    pub fn into_items(self) -> Result<Vec<companion_cognition::world::MemoryItem>, String> {
        let mut bytes = 0;
        self.rows
            .into_iter()
            .map(|(scope, entry, metadata)| {
                let item = memory_item(scope, entry, metadata, self.now)?;
                bytes += item.text.len();
                if bytes > DIALOGUE_MEMORY_BYTES {
                    return Err("memory_context_budget_narrow_scope".into());
                }
                Ok(item)
            })
            .collect()
    }
}

fn prompt_entry(
    entry: &memory::Entry,
    confidence: Option<memory::Confidence>,
    now: u64,
) -> Result<String, String> {
    let Some(confidence) = confidence else {
        return serde_json::to_string(entry).map_err(|_| "memory_schema".into());
    };
    let mut value = serde_json::to_value(entry).map_err(|_| "memory_schema")?;
    value["user_confidence"] =
        serde_json::to_value(confidence_view(confidence, now)).map_err(|_| "memory_schema")?;
    serde_json::to_string(&value).map_err(|_| "memory_schema".into())
}

fn item_text(entry: &memory::Entry) -> String {
    format!("{}: {}", entry.key, entry.value)
}

fn memory_item(
    scope: MemoryScope,
    entry: memory::Entry,
    metadata: memory::EntryMetadata,
    now: u64,
) -> Result<companion_cognition::world::MemoryItem, String> {
    let provenance = metadata.provenance;
    Ok(companion_cognition::world::MemoryItem {
        entry_id: entry.id,
        revision: entry.revision,
        scope,
        kind: convert(&provenance.kind)?,
        origin: convert(&provenance.origin)?,
        sources: provenance.source_refs,
        confidence: metadata.confidence.map(|value| confidence_view(value, now)),
        text: item_text(&entry),
    })
}

fn convert<T: serde::Serialize, U: serde::de::DeserializeOwned>(v: &T) -> Result<U, String> {
    serde_json::to_vec(v)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| "memory_schema".into())
}
fn error(e: memory::Error) -> String {
    match e {
        memory::Error::Paused => "memory_paused",
        memory::Error::Conflict => "memory_conflict",
        memory::Error::StaleReview => "memory_stale_review",
        memory::Error::Invalid(_) => "memory_invalid_or_limit",
        _ => "memory_storage_failure",
    }
    .into()
}
fn confidence_view(value: memory::Confidence, now: u64) -> MemoryConfidence {
    MemoryConfidence {
        permille: value.permille,
        assessed_at: value.assessed_at,
        half_life_ms: value.half_life_ms,
        effective_permille: value.half_life_ms.map(|_| value.effective_permille(now)),
    }
}
fn management_kind(kind: memory::Kind) -> MemoryManagementKind {
    match kind {
        memory::Kind::Note => MemoryManagementKind::Note,
        memory::Kind::Preference => MemoryManagementKind::Preference,
        memory::Kind::ProjectKnowledge => MemoryManagementKind::ProjectKnowledge,
        memory::Kind::Experience => MemoryManagementKind::Experience,
        memory::Kind::Procedure => MemoryManagementKind::Procedure,
    }
}
fn management_origin(origin: memory::Origin) -> MemoryManagementOrigin {
    match origin {
        memory::Origin::User => MemoryManagementOrigin::User,
        memory::Origin::EvaSuggestion => MemoryManagementOrigin::EvaSuggestion,
    }
}
fn management_metadata(
    metadata: memory::EntryMetadata,
    confidence: bool,
    now: u64,
) -> MemoryManagementMetadata {
    let provenance = metadata.provenance;
    MemoryManagementMetadata {
        kind: management_kind(provenance.kind),
        origin: management_origin(provenance.origin),
        source_refs: provenance.source_refs,
        updated_at: metadata.updated_at,
        confidence: if confidence {
            metadata.confidence.map(|value| confidence_view(value, now))
        } else {
            None
        },
    }
}
fn index_entry(
    row: memory::index::IndexEntry,
    confidence_supported: bool,
    now: u64,
) -> MemoryIndexEntry {
    MemoryIndexEntry {
        id: row.id,
        revision: row.revision,
        key: row.key,
        created_at: row.created_at,
        expires_at: row.expires_at,
        expired: row.expires_at.is_some_and(|t| t <= now),
        updated_at: row.updated_at,
        kind: management_kind(row.kind),
        origin: management_origin(row.origin),
        confidence: row
            .confidence
            .filter(|_| confidence_supported)
            .map(|value| confidence_view(value, now)),
    }
}

fn explained_entry(
    candidate: memory::ExplainedEntry,
    now: u64,
) -> Result<MemoryPreviewCandidate, String> {
    let memory::ExplainedEntry {
        entry,
        metadata,
        term_hits,
        phrase_hits,
    } = candidate;
    // Measure the same encodings as Recall. No generated prompt or body leaves
    // the coordinator. Computing both does not require a configured provider.
    let reason = MemoryPreviewReason {
        term_hits,
        phrase_hits,
        v1_bytes: prompt_entry(&entry, metadata.confidence.clone(), now)?.len(),
        v2_bytes: item_text(&entry).len(),
    };
    let row = memory::index::IndexEntry {
        id: entry.id,
        key: entry.key,
        revision: entry.revision,
        created_at: entry.created_at,
        expires_at: entry.expires_at,
        updated_at: metadata.updated_at,
        kind: metadata.provenance.kind,
        origin: metadata.provenance.origin,
        confidence: metadata.confidence,
    };
    Ok(MemoryPreviewCandidate {
        entry: index_entry(row, true, now),
        reason,
    })
}

fn preview_selection(empty: bool, matched: bool) -> MemoryPreviewSelection {
    if empty {
        MemoryPreviewSelection::Empty
    } else if matched {
        MemoryPreviewSelection::Matched
    } else {
        MemoryPreviewSelection::Fallback
    }
}

fn allowed(scope: &MemoryScope, c: &ContextRef) -> bool {
    match scope {
        MemoryScope::Global => true,
        MemoryScope::Project(id) => c.project_id.as_ref() == Some(id),
        MemoryScope::Task(id) => c.task_id.as_ref() == Some(id),
    }
}
impl Gateway {
    pub fn open(path: &Path) -> Self {
        Self {
            scope_reviews: HashMap::new(),
            grants: HashMap::new(),
            store: memory::Store::open(path).ok(),
            reviews: HashMap::new(),
        }
    }
    /// Unavailable storage counts as paused: nothing may be retained for it.
    pub fn paused(&self) -> bool {
        self.store.as_ref().is_none_or(|s| s.paused())
    }
    /// Metadata edits require uninterrupted desktop access.
    /// Cancel the store entry too, so repeated locks cannot exhaust its slots.
    pub fn desktop_withheld(&mut self) {
        self.reviews.retain(|&(_, id), binding| {
            if binding.withdraw_on_lock {
                if let Some(store) = &mut self.store {
                    store.cancel(id);
                }
                return false;
            }
            true
        });
    }
    pub fn invalidate(&mut self, peer: u64) {
        self.scope_reviews.retain(|_, r| r.0 != peer);
        self.grants.remove(&peer);
        let ids: Vec<_> = self
            .reviews
            .keys()
            .filter(|(p, _)| *p == peer)
            .copied()
            .collect();
        for key in ids {
            self.reviews.remove(&key);
            if let Some(s) = &mut self.store {
                s.cancel(key.1)
            }
        }
    }
    pub fn handle(
        &mut self,
        peer: u64,
        current: Option<&ContextRef>,
        request: &Request,
        now: u64,
    ) -> Result<Reply, String> {
        self.handle_for_host(peer, current, request, now, false, false)
    }
    pub fn handle_for_host(
        &mut self,
        peer: u64,
        current: Option<&ContextRef>,
        request: &Request,
        now: u64,
        list_metadata: bool,
        confidence_supported: bool,
    ) -> Result<Reply, String> {
        let granted = self.grants.get(&peer).cloned().unwrap_or_default();
        let s = self.store.as_mut().ok_or("memory_unavailable")?;
        let validate = |c: &ContextRef| {
            if current == Some(c) {
                Ok(())
            } else {
                Err("memory_stale_context".to_owned())
            }
        };
        let metadata_scope = |context: &ContextRef, scope: &MemoryScope, unsupported: &str| {
            validate(context)?;
            if !list_metadata {
                return Err(unsupported.to_owned());
            }
            if !allowed(scope, context) && !granted.contains(scope) {
                return Err("memory_scope_denied".into());
            }
            convert::<_, memory::Scope>(scope)
        };
        match request {
            Request::MemoryScopes { after } => {
                let (scopes, next_after) = s.list_scopes(after.as_deref(), 16).map_err(error)?;
                Ok(Reply::MemoryScopes {
                    scopes: convert(&scopes)?,
                    next_after,
                })
            }
            Request::MemoryScopeReviewRequested { context, scope } => {
                validate(context)?;
                if self.scope_reviews.len() >= 32 {
                    return Err("scope_review_limit".into());
                }
                let review_id = crate::storage::random_id().map_err(|_| "random_unavailable")?;
                let digest = format!(
                    "{:x}",
                    Sha256::digest(
                        serde_json::to_vec(&(context, scope, "management_only"))
                            .map_err(|_| "scope_schema")?
                    )
                );
                self.scope_reviews.insert(
                    review_id.clone(),
                    (peer, context.clone(), scope.clone(), digest.clone()),
                );
                Ok(Reply::MemoryScopeReview {
                    context: context.clone(),
                    scope: scope.clone(),
                    review_id,
                    digest,
                })
            }
            Request::MemoryScopeApprove {
                context,
                review_id,
                digest,
            } => {
                validate(context)?;
                let (owner, original, scope, hash) = self
                    .scope_reviews
                    .get(review_id)
                    .ok_or("scope_review_missing")?;
                if *owner != peer || original != context || hash != digest {
                    return Err("scope_review_not_owned_or_stale".into());
                }
                let scope = scope.clone();
                let grants = self.grants.entry(peer).or_default();
                if !grants.contains(&scope) {
                    if grants.len() >= 16 {
                        return Err("management_scope_limit".into());
                    }
                    grants.push(scope);
                }
                self.scope_reviews.remove(review_id);
                Ok(Reply::MemoryResult {
                    review_id: None,
                    status: "management_scope_granted_not_model_access".into(),
                })
            }
            Request::MemoryPreview {
                context,
                scope,
                question,
            } => {
                // Management access only. No prompt construction or model grants.
                let scope_db = metadata_scope(context, scope, "memory_preview_not_negotiated")?;
                let preview = s
                    .preview_relevant(&scope_db, question, now, MEMORY_RECALL_LIMIT)
                    .map_err(error)?;
                Ok(Reply::MemoryPreview {
                    context: context.clone(),
                    scope: scope.clone(),
                    as_of_ms: now,
                    selection: preview_selection(preview.entries.is_empty(), preview.matched),
                    entries: preview
                        .entries
                        .into_iter()
                        .map(|row| index_entry(row, confidence_supported, now))
                        .collect(),
                })
            }
            Request::MemoryPreviewExplain {
                context,
                scope,
                question,
            } => {
                let scope_db =
                    metadata_scope(context, scope, "memory_preview_explain_not_negotiated")?;
                if !confidence_supported {
                    return Err("memory_preview_explain_not_negotiated".into());
                }
                let rows = s
                    .explain_relevant(&scope_db, question, now, MEMORY_RECALL_LIMIT)
                    .map_err(error)?;
                let matched = rows.first().is_some_and(|r| r.term_hits > 0);
                Ok(Reply::MemoryPreviewExplained {
                    context: context.clone(),
                    scope: scope.clone(),
                    as_of_ms: now,
                    selection: preview_selection(rows.is_empty(), matched),
                    entries: rows
                        .into_iter()
                        .map(|row| explained_entry(row, now))
                        .collect::<Result<_, _>>()?,
                })
            }
            Request::MemoryStats { context, scope } => {
                let scope_db = metadata_scope(context, scope, "memory_stats_not_negotiated")?;
                let stats = s.index_stats(&scope_db, now).map_err(error)?;
                let by_kind = stats
                    .by_kind
                    .into_iter()
                    .map(|row| MemoryKindStats {
                        kind: management_kind(row.kind),
                        active: row.active,
                        expired: row.expired,
                        expiring_soon: row.expiring_soon,
                    })
                    .collect();
                Ok(Reply::MemoryStats {
                    context: context.clone(),
                    scope: scope.clone(),
                    as_of_ms: now,
                    by_kind,
                    next_expiry_at: stats.next_expiry_at,
                    paused: stats.paused,
                })
            }
            Request::MemoryDuplicates {
                context,
                scope,
                id,
                expected_revision,
                before_id,
                limit,
            } => {
                let scope_db = metadata_scope(context, scope, "memory_duplicates_not_negotiated")?;
                let page = s
                    .duplicate_page(
                        &scope_db,
                        *id,
                        *expected_revision,
                        *before_id,
                        usize::from(*limit),
                    )
                    .map_err(error)?;
                Ok(Reply::MemoryDuplicates {
                    context: context.clone(),
                    scope: scope.clone(),
                    as_of_ms: now,
                    target: index_entry(page.target, confidence_supported, now),
                    entries: page
                        .entries
                        .into_iter()
                        .map(|row| index_entry(row, confidence_supported, now))
                        .collect(),
                    next_before_id: page.next_before_id,
                    paused: page.paused,
                })
            }
            Request::MemoryExpiring {
                context,
                scope,
                window,
                limit,
                kind,
            } => {
                let scope_db = metadata_scope(context, scope, "memory_expiring_not_negotiated")?;
                let until_ms = window.until_ms(now).ok_or("invalid_memory_expiring")?;
                let after = match window {
                    MemoryExpiryWindow::Days(_) => None,
                    MemoryExpiryWindow::After(c) => Some((c.expires_at, c.id)),
                };
                let page = s
                    .expiring_page(
                        &scope_db,
                        now,
                        until_ms,
                        after,
                        usize::from(*limit),
                        convert(kind)?,
                    )
                    .map_err(error)?;
                Ok(Reply::MemoryExpiring {
                    context: context.clone(),
                    scope: scope.clone(),
                    as_of_ms: now,
                    until_ms,
                    entries: page
                        .entries
                        .into_iter()
                        .map(|row| index_entry(row, confidence_supported, now))
                        .collect(),
                    next_after: page.next_after.map(|(expires_at, id)| MemoryExpiryCursor {
                        until_ms,
                        expires_at,
                        id,
                    }),
                    paused: page.paused,
                })
            }
            Request::MemoryIndex {
                context,
                scope,
                before_id,
                limit,
                kind,
                expired,
            }
            | Request::MemorySearch {
                context,
                scope,
                before_id,
                limit,
                kind,
                expired,
                ..
            } => {
                let scope_db = metadata_scope(context, scope, "memory_index_not_negotiated")?;
                let kind = convert(kind)?;
                let limit = usize::from(*limit);
                if let Request::MemorySearch {
                    query,
                    include_excerpt,
                    ..
                } = request
                {
                    let options = memory::index::SearchOptions {
                        filters: memory::index::IndexFilters {
                            kind,
                            expired: *expired,
                        },
                        include_excerpt: *include_excerpt,
                    };
                    let page = s
                        .search_index_page(&scope_db, now, *before_id, limit, query, options)
                        .map_err(error)?;
                    let entries = page
                        .entries
                        .into_iter()
                        .map(|row| MemorySearchEntry {
                            entry: index_entry(row.entry, confidence_supported, now),
                            key_match: row.key_match,
                            value_match: row.value_match,
                            excerpt: row.excerpt,
                        })
                        .collect();
                    return Ok(Reply::MemorySearch {
                        context: context.clone(),
                        scope: scope.clone(),
                        entries,
                        next_before_id: page.next_before_id,
                        paused: page.paused,
                    });
                }
                let page = s
                    .index_page(&scope_db, now, *before_id, limit, kind, *expired)
                    .map_err(error)?;
                let entries = page
                    .entries
                    .into_iter()
                    .map(|row| index_entry(row, confidence_supported, now))
                    .collect();
                Ok(Reply::MemoryIndex {
                    context: context.clone(),
                    scope: scope.clone(),
                    entries,
                    next_before_id: page.next_before_id,
                    paused: page.paused,
                })
            }
            Request::MemoryList {
                context,
                scope,
                query,
                before_id,
            } => {
                validate(context)?;
                if !allowed(scope, context) && !granted.contains(scope) {
                    return Err("memory_scope_denied".into());
                }
                let scope_db = convert(scope)?;
                let page = s
                    .list_page(&scope_db, query, now, 1, *before_id, true)
                    .map_err(error)?;
                if list_metadata {
                    let entries = page
                        .entries
                        .iter()
                        .map(|entry| {
                            Ok(MemoryManagementEntry {
                                entry: convert(entry)?,
                                metadata: s.entry_metadata(entry).map_err(error)?.map(|metadata| {
                                    management_metadata(metadata, confidence_supported, now)
                                }),
                            })
                        })
                        .collect::<Result<Vec<_>, String>>()?;
                    return Ok(Reply::MemoryListWithMetadata {
                        context: context.clone(),
                        scope: scope.clone(),
                        entries,
                        next_before_id: page.next_cursor,
                        paused: s.paused(),
                    });
                }
                let entries = page
                    .entries
                    .iter()
                    .map(convert)
                    .collect::<Result<Vec<MemoryEntry>, _>>()?;
                Ok(Reply::MemoryList {
                    context: context.clone(),
                    scope: scope.clone(),
                    entries,
                    next_before_id: page.next_cursor,
                    paused: s.paused(),
                })
            }
            Request::MemoryExpiryPropose {
                context,
                scope,
                id,
                expected_revision,
                ..
            }
            | Request::MemoryRenamePropose {
                context,
                scope,
                id,
                expected_revision,
                ..
            }
            | Request::MemoryKindPropose {
                context,
                scope,
                id,
                expected_revision,
                ..
            } => {
                let unsupported = match request {
                    Request::MemoryExpiryPropose { .. } => "memory_set_expiry_not_negotiated",
                    Request::MemoryRenamePropose { .. } => "memory_rename_not_negotiated",
                    Request::MemoryKindPropose { .. } => "memory_set_kind_not_negotiated",
                    _ => unreachable!(),
                };
                let scope_db = metadata_scope(context, scope, unsupported)?;
                if let Request::MemoryExpiryPropose { expiry, .. } = request {
                    if expiry.deadline().is_some_and(|at| at <= now) {
                        return Err("memory_expiry_passed".into());
                    }
                }
                let (id, expected_revision) = (*id, *expected_revision);
                let original = s
                    .get(id)
                    .map_err(error)?
                    .filter(|entry| entry.scope == scope_db && entry.revision == expected_revision)
                    .ok_or("memory_conflict")?;
                let metadata = s
                    .entry_metadata(&original)
                    .map_err(error)?
                    .ok_or("memory_conflict")?;
                let change = match request {
                    Request::MemoryExpiryPropose { expiry, .. } => {
                        let expires_at = expiry.deadline();
                        if original.expires_at == expires_at {
                            return Err("memory_unchanged".into());
                        }
                        memory::Change::SetExpiry {
                            id,
                            expected_revision,
                            expires_at,
                        }
                    }
                    Request::MemoryRenamePropose { new_key, .. } => {
                        if original.key == *new_key {
                            return Err("memory_unchanged".into());
                        }
                        memory::Change::Rename {
                            id,
                            expected_revision,
                            new_key: new_key.clone(),
                        }
                    }
                    Request::MemoryKindPropose { new_kind, .. } => {
                        // The old kind is in provenance, outside the stored Entry.
                        // Bind it to the review so it is rechecked during commit.
                        let expected_kind = metadata.provenance.kind;
                        let new_kind = convert(new_kind)?;
                        if expected_kind == new_kind {
                            return Err("memory_unchanged".into());
                        }
                        memory::Change::SetKind {
                            id,
                            expected_revision,
                            expected_kind,
                            new_kind,
                        }
                    }
                    _ => unreachable!(),
                };
                let review = s.propose(change).map_err(error)?;
                // Keep the complete target in the daemon. Only the metadata
                // belonging to the exact reviewed entry may leave this socket.
                if review.target.as_ref() != Some(&original) {
                    s.cancel(review.id);
                    return Err("memory_conflict".into());
                }
                let row = memory::index::IndexEntry {
                    id: original.id,
                    revision: original.revision,
                    key: original.key,
                    created_at: original.created_at,
                    expires_at: original.expires_at,
                    updated_at: metadata.updated_at,
                    kind: metadata.provenance.kind,
                    origin: metadata.provenance.origin,
                    confidence: metadata.confidence,
                };
                self.reviews.insert(
                    (peer, review.id),
                    ReviewBinding {
                        context: context.clone(),
                        withdraw_on_lock: true,
                    },
                );
                let entry = index_entry(row, confidence_supported, now);
                Ok(match request {
                    Request::MemoryKindPropose { new_kind, .. } => Reply::MemoryKindReview {
                        context: context.clone(),
                        scope: scope.clone(),
                        review_id: review.id,
                        digest: review.digest,
                        as_of_ms: now,
                        entry,
                        new_kind: *new_kind,
                    },
                    Request::MemoryRenamePropose { new_key, .. } => Reply::MemoryRenameReview {
                        context: context.clone(),
                        scope: scope.clone(),
                        review_id: review.id,
                        digest: review.digest,
                        as_of_ms: now,
                        entry,
                        new_key: new_key.clone(),
                    },
                    Request::MemoryExpiryPropose { expiry, .. } => Reply::MemoryExpiryReview {
                        context: context.clone(),
                        scope: scope.clone(),
                        review_id: review.id,
                        digest: review.digest,
                        as_of_ms: now,
                        entry,
                        expiry: *expiry,
                    },
                    _ => unreachable!(),
                })
            }
            Request::MemoryPropose { context, change }
            | Request::MemoryProposeTyped {
                context, change, ..
            } => {
                validate(context)?;
                if matches!(change, MemoryChange::SetConfidence { .. }) && !confidence_supported {
                    return Err("memory_confidence_not_negotiated".into());
                }
                let scope = match change {
                    MemoryChange::Put { scope, .. } | MemoryChange::Clear { scope } => {
                        scope.clone()
                    }
                    MemoryChange::Delete { id, .. } | MemoryChange::SetConfidence { id, .. } => {
                        convert(
                            &s.get(*id)
                                .map_err(error)?
                                .ok_or("memory_entry_missing")?
                                .scope,
                        )?
                    }
                };
                if !allowed(&scope, context) && !granted.contains(&scope) {
                    return Err("memory_scope_denied".into());
                }
                let review = match request {
                    Request::MemoryProposeTyped { kind, .. } => s.propose_with(
                        convert(change)?,
                        memory::Provenance {
                            origin: memory::Origin::User,
                            kind: convert(kind)?,
                            source_refs: vec![],
                        },
                    ),
                    _ => s.propose(convert(change)?),
                }
                .map_err(error)?;
                self.reviews.insert(
                    (peer, review.id),
                    ReviewBinding {
                        context: context.clone(),
                        withdraw_on_lock: false,
                    },
                );
                match request {
                    Request::MemoryProposeTyped { kind, .. } => Ok(Reply::MemoryTypedReview {
                        context: context.clone(),
                        kind: *kind,
                        review: convert(&review)?,
                    }),
                    _ => Ok(Reply::MemoryReview {
                        context: context.clone(),
                        review: convert(&review)?,
                    }),
                }
            }
            Request::MemoryApprove {
                context,
                review_id,
                digest,
            } => {
                validate(context)?;
                if self.reviews.get(&(peer, *review_id)).map(|r| &r.context) != Some(context) {
                    return Err("memory_review_not_owned".into());
                }
                let approved = s.approve(*review_id, digest).map_err(error)?;
                self.reviews.remove(&(peer, *review_id));
                s.commit(approved, now).map_err(error)?;
                self.reviews.clear();
                Ok(Reply::MemoryResult {
                    review_id: Some(*review_id),
                    status: "committed".into(),
                })
            }
            Request::MemoryCancel { review_id } => {
                if self.reviews.remove(&(peer, *review_id)).is_none() {
                    return Err("memory_review_not_owned".into());
                }
                s.cancel(*review_id);
                Ok(Reply::MemoryResult {
                    review_id: Some(*review_id),
                    status: "cancelled".into(),
                })
            }
            Request::MemoryPause { paused } => {
                s.set_paused(*paused).map_err(error)?;
                self.reviews.clear();
                Ok(Reply::MemoryResult {
                    review_id: None,
                    status: if *paused { "paused" } else { "resumed" }.into(),
                })
            }
            _ => Err("not_memory_management".into()),
        }
    }
    /// Rank only currently consented scopes using the current question.
    /// Each scope is selected once with its provenance and confidence snapshot.
    pub fn recall_for_question(
        &self,
        context: &ContextRef,
        scopes: &[MemoryScope],
        question: &str,
        now: u64,
    ) -> Result<Recall, String> {
        self.select_memory(context, scopes, MemoryQuery::Question(question), now)
    }

    /// Literal search across already-consented scopes (the `search_memory` tool).
    pub fn search_items(
        &self,
        context: &ContextRef,
        scopes: &[MemoryScope],
        query: &str,
        now: u64,
    ) -> Result<Vec<companion_cognition::world::MemoryItem>, String> {
        self.select_memory(context, scopes, MemoryQuery::Literal(query), now)?
            .into_items()
    }

    fn select_memory(
        &self,
        context: &ContextRef,
        scopes: &[MemoryScope],
        query: MemoryQuery<'_>,
        now: u64,
    ) -> Result<Recall, String> {
        let mut rows = Vec::new();
        if !scopes.is_empty() {
            let store = self.store.as_ref().ok_or("memory_unavailable")?;
            for (index, scope) in scopes.iter().enumerate() {
                if !allowed(scope, context) {
                    return Err("memory_scope_denied".into());
                }
                // A grant can list up to three scopes, including repeats.
                // Charge each once, in first-granted order, on both routes.
                if scopes[..index].contains(scope) {
                    continue;
                }
                let stored_scope = convert(scope)?;
                let selected = match query {
                    MemoryQuery::Question(question) => store.retrieve_relevant_assessed(
                        &stored_scope,
                        question,
                        now,
                        MEMORY_RECALL_LIMIT,
                    ),
                    MemoryQuery::Literal(query) => {
                        store.retrieve_assessed(&stored_scope, query, now, 4)
                    }
                }
                .map_err(error)?;
                rows.extend(
                    selected
                        .into_iter()
                        .map(|(entry, metadata)| (scope.clone(), entry, metadata)),
                );
            }
        }
        Ok(Recall { rows, now })
    }
    /// A memory review for a model candidate, bound to the origin connection and
    /// its exact context like `MemoryPropose`. A correction (`supersedes`) must
    /// name an existing entry in the same scope at the revision the model saw.
    #[allow(clippy::too_many_arguments)]
    pub fn propose_candidate(
        &mut self,
        peer: u64,
        context: &ContextRef,
        scope: &MemoryScope,
        key: &str,
        value: &str,
        source_event_id: &str,
        supersedes: Option<(i64, u64)>,
        provenance: memory::Provenance,
    ) -> Result<(u64, String, String), String> {
        if !allowed(scope, context) {
            return Err("memory_scope_denied".into());
        }
        let s = self.store.as_mut().ok_or("memory_unavailable")?;
        let (key, expected_revision) = match supersedes {
            None => (key.to_owned(), None),
            Some((id, revision)) => {
                let old = s.get(id).map_err(error)?.ok_or("memory_entry_missing")?;
                if convert::<_, MemoryScope>(&old.scope)? != *scope || old.revision != revision {
                    return Err("memory_conflict".into());
                }
                (old.key, Some(revision))
            }
        };
        let change = memory::Change::Put {
            scope: convert(scope)?,
            key: key.clone(),
            value: value.into(),
            source_event_id: source_event_id.into(),
            expected_revision,
            expires_at: None,
        };
        let review = s.propose_with(change, provenance).map_err(error)?;
        self.reviews.insert(
            (peer, review.id),
            ReviewBinding {
                context: context.clone(),
                withdraw_on_lock: false,
            },
        );
        Ok((review.id, review.digest, key))
    }
    /// Commit a candidate review the user approved through its proposal.
    pub fn approve_candidate(
        &mut self,
        peer: u64,
        context: &ContextRef,
        review_id: u64,
        digest: &str,
        now: u64,
    ) -> Result<(), String> {
        if self.reviews.get(&(peer, review_id)).map(|r| &r.context) != Some(context) {
            return Err("memory_review_not_owned".into());
        }
        let s = self.store.as_mut().ok_or("memory_unavailable")?;
        let approved = s.approve(review_id, digest).map_err(error)?;
        self.reviews.remove(&(peer, review_id));
        s.commit(approved, now).map_err(error)?;
        self.reviews.clear();
        Ok(())
    }
    pub fn cancel_candidate(&mut self, peer: u64, review_id: u64) {
        if self.reviews.remove(&(peer, review_id)).is_some() {
            if let Some(s) = &mut self.store {
                s.cancel(review_id);
            }
        }
    }
    pub fn voice_global(&self, now: u64) -> Result<Vec<MemoryEntry>, String> {
        let s = self.store.as_ref().ok_or("memory_unavailable")?;
        let entries = s
            .retrieve(&memory::Scope::Global, "", now, 4)
            .map_err(error)?;
        let entries = entries
            .iter()
            .map(convert)
            .collect::<Result<Vec<MemoryEntry>, _>>()?;
        if serde_json::to_vec(&entries)
            .map_err(|_| "memory_schema")?
            .len()
            > 4096
        {
            return Err("memory_context_budget".into());
        }
        Ok(entries)
    }
    pub fn scopes_allowed(context: &ContextRef, scopes: &[MemoryScope]) -> bool {
        scopes.iter().all(|s| allowed(s, context))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn c() -> ContextRef {
        ContextRef {
            host_id: "h".into(),
            pane_id: "p".into(),
            task_id: Some("task".into()),
            project_id: Some("project".into()),
            revision: 1,
        }
    }
    #[test]
    fn recalled_memory_enforces_only_the_requested_encoding_budget() {
        fn recalled(value: String) -> Recall {
            let scope = MemoryScope::Project("project".into());
            let entry = memory::Entry {
                id: 1,
                scope: memory::Scope::Project("project".into()),
                key: "build".into(),
                value,
                source_event_id: "reviewed-source".into(),
                consent_status: "confirmed".into(),
                revision: 1,
                created_at: 1,
                expires_at: None,
            };
            Recall {
                rows: vec![(
                    scope,
                    entry,
                    memory::EntryMetadata {
                        provenance: memory::Provenance::default(),
                        updated_at: Some(1),
                        confidence: None,
                    },
                )],
                now: 2,
            }
        }
        let body = "x".repeat(4000);
        let escaped = "猫\n\\\"".repeat(250);
        let (_, entry, metadata) = recalled(escaped.clone()).rows.pop().unwrap();
        let detail = explained_entry(
            memory::ExplainedEntry {
                entry,
                metadata,
                term_hits: 2,
                phrase_hits: 1,
            },
            2,
        )
        .unwrap();
        assert_eq!(
            detail.reason.v1_bytes,
            recalled(escaped.clone()).into_prompt().unwrap()[0].len()
        );
        assert_eq!(
            detail.reason.v2_bytes,
            recalled(escaped).into_items().unwrap()[0].text.len()
        );
        assert_eq!((detail.reason.term_hits, detail.reason.phrase_hits), (2, 1));
        let json = serde_json::to_string(&detail).unwrap();
        assert!(!json.contains("猫") && !json.contains("reviewed-source"));
        assert_eq!(
            recalled(body.clone()).into_items().unwrap()[0].text,
            format!("build: {body}")
        );
        assert_eq!(
            recalled(body).into_prompt().unwrap_err(),
            "memory_context_budget_narrow_scope"
        );
        assert_eq!(
            recalled("x".repeat(4096)).into_items().unwrap_err(),
            "memory_context_budget_narrow_scope"
        );
    }

    #[test]
    fn repeated_scopes_charge_the_budget_once_and_preserve_first_grant_order() {
        let mut g = Gateway {
            scope_reviews: HashMap::new(),
            grants: HashMap::new(),
            store: Some(memory::Store::in_memory().unwrap()),
            reviews: HashMap::new(),
        };
        let ctx = c();
        let task = MemoryScope::Task("task".into());
        let global = MemoryScope::Global;
        for (scope, value) in [(&global, "猫".into()), (&task, "猫".repeat(700))] {
            let (id, digest, _) = g
                .propose_candidate(
                    1,
                    &ctx,
                    scope,
                    "note",
                    &value,
                    "source",
                    None,
                    Default::default(),
                )
                .unwrap();
            g.approve_candidate(1, &ctx, id, &digest, 1).unwrap();
        }
        let scopes = [task.clone(), global.clone(), task.clone()];
        let recall = || g.recall_for_question(&ctx, &scopes, "猫？", 2).unwrap();
        assert_eq!(recall().into_prompt().unwrap().len(), 2);
        for items in [
            recall().into_items().unwrap(),
            g.search_items(&ctx, &scopes, "猫", 2).unwrap(),
        ] {
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].scope, task);
            assert_eq!(items[1].scope, global);
        }
        let denied = [task.clone(), task, MemoryScope::Project("other".into())];
        assert_eq!(
            g.search_items(&ctx, &denied, "猫", 2).unwrap_err(),
            "memory_scope_denied"
        );
    }

    #[test]
    fn review_is_connection_and_context_bound() {
        let mut g = Gateway {
            scope_reviews: HashMap::new(),
            grants: HashMap::new(),
            store: Some(memory::Store::in_memory().unwrap()),
            reviews: HashMap::new(),
        };
        let ctx = c();
        let request = Request::MemoryPropose {
            context: ctx.clone(),
            change: MemoryChange::Put {
                scope: MemoryScope::Task("task".into()),
                key: "key".into(),
                value: "value".into(),
                source_event_id: "event".into(),
                expected_revision: None,
                expires_at: None,
            },
        };
        let Reply::MemoryReview { review, .. } = g.handle(1, Some(&ctx), &request, 1).unwrap()
        else {
            panic!()
        };
        let approve = Request::MemoryApprove {
            context: ctx.clone(),
            review_id: review.id,
            digest: review.digest,
        };
        assert!(g.handle(2, Some(&ctx), &approve, 2).is_err());
        assert!(g.handle(1, Some(&ctx), &approve, 2).is_ok());
        assert!(g.handle(1, Some(&ctx), &approve, 2).is_err());
        assert!(g
            .recall_for_question(&ctx, &[MemoryScope::Project("other".into())], "", 2)
            .is_err());
    }

    #[test]
    fn management_metadata_preserves_legacy_listing_and_retrieval() {
        let mut g = Gateway {
            scope_reviews: HashMap::new(),
            grants: HashMap::new(),
            store: Some(memory::Store::in_memory().unwrap()),
            reviews: HashMap::new(),
        };
        let ctx = c();
        let scope = MemoryScope::Task("task".into());
        let list = Request::MemoryList {
            context: ctx.clone(),
            scope: scope.clone(),
            query: String::new(),
            before_id: None,
        };
        let (review, digest, _) = g
            .propose_candidate(
                1,
                &ctx,
                &scope,
                "key",
                "value",
                "origin",
                None,
                Default::default(),
            )
            .unwrap();
        g.approve_candidate(1, &ctx, review, &digest, 10).unwrap();
        let Reply::MemoryList { entries, .. } = g.handle(1, Some(&ctx), &list, 10).unwrap() else {
            panic!("legacy peer must get a legacy page");
        };
        let entry = &entries[0];
        let (review, digest, _) = g
            .propose_candidate(
                1,
                &ctx,
                &scope,
                "key",
                "corrected value",
                "correction",
                Some((entry.id, entry.revision)),
                memory::Provenance {
                    origin: memory::Origin::EvaSuggestion,
                    kind: memory::Kind::Preference,
                    source_refs: vec!["evt:task:failed".into()],
                },
            )
            .unwrap();
        g.approve_candidate(1, &ctx, review, &digest, 20).unwrap();

        let legacy = g.handle(1, Some(&ctx), &list, 20).unwrap();
        let legacy_wire = serde_json::to_value(&legacy).unwrap();
        assert_eq!(legacy_wire["type"], "memory_list");
        assert!(legacy_wire["entries"][0].get("metadata").is_none());
        let Reply::MemoryList {
            entries,
            next_before_id,
            paused,
            ..
        } = legacy
        else {
            panic!("legacy peer must get a legacy page");
        };
        assert_eq!(
            g.handle_for_host(1, Some(&ctx), &list, 20, true, false)
                .unwrap(),
            Reply::MemoryListWithMetadata {
                context: ctx.clone(),
                scope: scope.clone(),
                next_before_id,
                paused,
                entries: vec![MemoryManagementEntry {
                    entry: entries[0].clone(),
                    metadata: Some(MemoryManagementMetadata {
                        kind: MemoryManagementKind::Preference,
                        origin: MemoryManagementOrigin::EvaSuggestion,
                        source_refs: vec!["evt:task:failed".into()],
                        updated_at: Some(20),
                        confidence: None,
                    }),
                }],
            }
        );
        let mut stale = ctx.clone();
        stale.revision += 1;
        assert_eq!(
            g.handle_for_host(1, Some(&stale), &list, 20, true, false)
                .unwrap_err(),
            "memory_stale_context"
        );
        let legacy_prompt = g
            .recall_for_question(&ctx, std::slice::from_ref(&scope), "", 20)
            .unwrap()
            .into_prompt()
            .unwrap();
        assert_eq!(legacy_prompt.len(), 1);
        assert!(legacy_prompt[0].contains("corrected value"));
        assert!(!legacy_prompt[0].contains("updated_at"));
        assert!(g
            .recall_for_question(&ctx, &[scope], "", 20)
            .unwrap()
            .into_items()
            .unwrap()[0]
            .text
            .contains("corrected value"));
    }
}
#[cfg(test)]
mod archived_scope_tests {
    use super::*;
    fn ctx() -> ContextRef {
        ContextRef {
            host_id: "new-host".into(),
            pane_id: "companion-card".into(),
            task_id: None,
            project_id: None,
            revision: 1,
        }
    }
    #[test]
    fn archived_management_grant_never_becomes_model_scope() {
        let mut g = Gateway {
            store: Some(memory::Store::in_memory().unwrap()),
            reviews: HashMap::new(),
            scope_reviews: HashMap::new(),
            grants: HashMap::new(),
        };
        let c = ctx();
        let scope = MemoryScope::Task("old-task".into());
        let req = Request::MemoryList {
            context: c.clone(),
            scope: scope.clone(),
            query: String::new(),
            before_id: None,
        };
        assert!(g.handle(1, Some(&c), &req, 1800000000000).is_err());
        let Reply::MemoryScopeReview {
            review_id, digest, ..
        } = g
            .handle(
                1,
                Some(&c),
                &Request::MemoryScopeReviewRequested {
                    context: c.clone(),
                    scope: scope.clone(),
                },
                1800000000000,
            )
            .unwrap()
        else {
            panic!()
        };
        g.handle(
            1,
            Some(&c),
            &Request::MemoryScopeApprove {
                context: c.clone(),
                review_id,
                digest,
            },
            1800000000000,
        )
        .unwrap();
        assert!(g.handle(1, Some(&c), &req, 1800000000000).is_ok());
        assert!(g
            .recall_for_question(&c, &[scope], "", 1800000000000)
            .is_err());
        g.invalidate(1);
        assert!(g.handle(1, Some(&c), &req, 1800000000000).is_err());
    }
    #[test]
    fn pure_project_discovery_does_not_grant_content_or_model_access() {
        let mut g = Gateway {
            store: Some(memory::Store::in_memory().unwrap()),
            reviews: HashMap::new(),
            scope_reviews: HashMap::new(),
            grants: HashMap::new(),
        };
        let mut owner = ctx();
        owner.project_id = Some("archived-project".into());
        let scope = MemoryScope::Project("archived-project".into());
        let Reply::MemoryReview { review, .. } = g
            .handle(
                1,
                Some(&owner),
                &Request::MemoryPropose {
                    context: owner.clone(),
                    change: MemoryChange::Put {
                        scope: scope.clone(),
                        key: "preference".into(),
                        value: "quiet".into(),
                        source_event_id: "explicit-user".into(),
                        expected_revision: None,
                        expires_at: Some(1800000001000),
                    },
                },
                1800000000000,
            )
            .unwrap()
        else {
            panic!()
        };
        g.handle(
            1,
            Some(&owner),
            &Request::MemoryApprove {
                context: owner.clone(),
                review_id: review.id,
                digest: review.digest,
            },
            1800000000000,
        )
        .unwrap();
        g.invalidate(1); // Original owner/context has gone away.
        g.store.as_mut().unwrap().set_paused(true).unwrap();
        let c = ctx();
        let Reply::MemoryScopes { scopes, next_after } = g
            .handle(
                2,
                Some(&c),
                &Request::MemoryScopes { after: None },
                1800000002000,
            )
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(scopes, vec![scope.clone()]);
        assert!(next_after.is_none());
        assert!(g
            .handle(
                2,
                Some(&c),
                &Request::MemoryList {
                    context: c.clone(),
                    scope: scope.clone(),
                    query: String::new(),
                    before_id: None,
                },
                1800000002000
            )
            .is_err());
        assert!(g
            .recall_for_question(&c, &[scope], "", 1800000002000)
            .is_err());
    }
    #[test]
    fn persisted_expiry_uses_epoch_milliseconds() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(crate::storage::random_id().unwrap());
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("memory.sqlite");
        let mut g = Gateway::open(&path);
        let c = ctx();
        let now = 1800000000000;
        let Reply::MemoryReview { review, .. } = g
            .handle(
                1,
                Some(&c),
                &Request::MemoryPropose {
                    context: c.clone(),
                    change: MemoryChange::Put {
                        scope: MemoryScope::Global,
                        key: "preference".into(),
                        value: "quiet".into(),
                        source_event_id: "explicit-user".into(),
                        expected_revision: None,
                        expires_at: Some(now + 1000),
                    },
                },
                now,
            )
            .unwrap()
        else {
            panic!()
        };
        g.handle(
            1,
            Some(&c),
            &Request::MemoryApprove {
                context: c.clone(),
                review_id: review.id,
                digest: review.digest,
            },
            now,
        )
        .unwrap();
        drop(g);
        let g = Gateway::open(&path);
        assert_eq!(g.voice_global(now + 500).unwrap().len(), 1);
        assert_eq!(g.voice_global(now + 1001).unwrap().len(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
