//! Durable operation ledger (`PROFILE/operations.json`): which tool Eva asked
//! for, with which argument digest, and what actually happened. An operation
//! is written as dispatched *before* its executor runs and settled after it
//! returns. On reopen anything still dispatched becomes unknown (to be queried,
//! never re-sent). Only metadata is kept: no arguments, outputs or content.
use companion_cognition::operation::{Operation, Receipt, State};
use companion_protocol::strict_json;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const LIMIT: u64 = 1024 * 1024;
pub const MAX_OPERATIONS: usize = 128;

/// Who may report on an external operation and what it became. Metadata only.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub host_id: String,
    pub project_id: Option<String>,
    /// The executor's own id for what it created (e.g. the agent task id).
    pub created: Option<String>,
    /// Monotonic counter of reported states, used as the world-fact revision.
    pub reports: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Record {
    op: Operation,
    binding: Option<Binding>,
}

#[derive(Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
struct File1 {
    schema: u32,
    operations: VecDeque<Operation>,
}

#[derive(Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
struct File2 {
    schema: u32,
    records: VecDeque<Record>,
}

pub struct Log {
    path: Option<PathBuf>,
    ops: VecDeque<Operation>,
    bindings: std::collections::HashMap<String, Binding>,
    failed: bool,
}

impl Log {
    #[cfg(test)]
    pub fn memory() -> Self {
        Self {
            path: None,
            ops: VecDeque::new(),
            bindings: Default::default(),
            failed: false,
        }
    }

    pub fn open(dir: &Path) -> Self {
        let path = dir.join("operations.json");
        let loaded = (|| -> Result<VecDeque<Record>, ()> {
            match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)
            {
                Ok(f) => {
                    let mut b = vec![];
                    f.take(LIMIT + 1).read_to_end(&mut b).map_err(|_| ())?;
                    if b.len() as u64 > LIMIT {
                        return Err(());
                    }
                    let v = strict_json::parse(&b).map_err(|_| ())?;
                    let records = match v["schema"].as_u64() {
                        Some(1) => {
                            let file: File1 = serde_json::from_slice(&b).map_err(|_| ())?;
                            file.operations
                                .into_iter()
                                .map(|op| Record { op, binding: None })
                                .collect()
                        }
                        Some(2) => {
                            let file: File2 = serde_json::from_slice(&b).map_err(|_| ())?;
                            file.records
                        }
                        _ => return Err(()),
                    };
                    if records.len() > MAX_OPERATIONS {
                        return Err(());
                    }
                    Ok(records)
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(VecDeque::new()),
                Err(_) => Err(()),
            }
        })();
        let mut log = match loaded {
            Ok(records) => {
                let mut bindings = std::collections::HashMap::new();
                let ops = records
                    .into_iter()
                    .map(|r| {
                        if let Some(b) = r.binding {
                            bindings.insert(r.op.operation_id.clone(), b);
                        }
                        r.op
                    })
                    .collect();
                Self {
                    path: Some(path),
                    ops,
                    bindings,
                    failed: false,
                }
            }
            Err(()) => Self {
                path: Some(path),
                ops: VecDeque::new(),
                bindings: Default::default(),
                failed: true,
            },
        };
        if !log.failed {
            let before: Vec<State> = log.ops.iter().map(|o| o.state).collect();
            log.ops.iter_mut().for_each(Operation::recover);
            if log.ops.iter().map(|o| o.state).ne(before) {
                log.persist();
            }
        }
        log
    }

    pub fn failed(&self) -> bool {
        self.failed
    }

    fn persist(&mut self) {
        let Some(path) = &self.path else { return };
        let write = (|| -> std::io::Result<()> {
            let bytes = serde_json::to_vec(&File2 {
                schema: 2,
                records: self
                    .ops
                    .iter()
                    .map(|op| Record {
                        op: op.clone(),
                        binding: self.bindings.get(&op.operation_id).cloned(),
                    })
                    .collect(),
            })
            .map_err(std::io::Error::other)?;
            let temp = path.with_extension("next");
            let mut f = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&temp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            fs::rename(temp, path)?;
            File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()
        })();
        if write.is_err() {
            self.failed = true;
        }
    }

    /// Record proposed → authorized → dispatched and persist it before the
    /// executor runs. Refuses when the ledger cannot be written.
    pub fn dispatch(&mut self, tool: &str, arguments: &str) -> Result<String, &'static str> {
        if self.failed {
            return Err("operation_log_unavailable");
        }
        let id = format!(
            "op-{}",
            crate::storage::random_id().map_err(|_| "operation_id_unavailable")?
        );
        let digest = format!("sha256:{:x}", Sha256::digest(arguments.as_bytes()));
        let mut op = Operation::propose(&id, tool, &digest);
        op.advance(State::Authorized, None)
            .and_then(|_| op.advance(State::Dispatched, None))
            .map_err(|_| "operation_state")?;
        if self.ops.len() >= MAX_OPERATIONS {
            // Drop the oldest settled record; never an unsettled one.
            match self.ops.iter().position(|o| o.state.terminal()) {
                Some(i) => {
                    if let Some(old) = self.ops.remove(i) {
                        self.bindings.remove(&old.operation_id);
                    }
                }
                None => return Err("operation_log_full"),
            }
        }
        self.ops.push_back(op);
        self.persist();
        if self.failed {
            self.ops.pop_back();
            return Err("operation_log_unavailable");
        }
        Ok(id)
    }

    /// Settle with the local executor's receipt.
    pub fn settle(&mut self, id: &str, ok: bool, reference: &str) {
        if let Some(op) = self.ops.iter_mut().find(|o| o.operation_id == id) {
            let receipt = Receipt {
                executor: format!("local:{}", op.tool),
                reference: reference.into(),
                verified: true,
            };
            let to = if ok { State::Succeeded } else { State::Failed };
            if op.advance(to, Some(receipt)).is_ok() {
                self.persist();
            }
        }
    }

    pub fn get(&self, id: &str) -> Option<&Operation> {
        self.ops.iter().find(|o| o.operation_id == id)
    }

    #[cfg(test)]
    pub fn binding(&self, id: &str) -> Option<&Binding> {
        self.bindings.get(id)
    }

    /// Dispatch an operation an external executor (a host) will report on.
    pub fn dispatch_bound(
        &mut self,
        tool: &str,
        arguments: &str,
        binding: Binding,
    ) -> Result<String, &'static str> {
        let id = self.dispatch(tool, arguments)?;
        self.bindings.insert(id.clone(), binding);
        self.persist();
        if self.failed {
            return Err("operation_log_unavailable");
        }
        Ok(id)
    }

    /// Apply an executor report: a legal transition (or the same state) for the
    /// bound host only. Returns the binding after the report.
    pub fn report(
        &mut self,
        id: &str,
        host_id: &str,
        to: State,
        receipt: Option<Receipt>,
        created: Option<&str>,
    ) -> Result<Binding, &'static str> {
        let binding = self.bindings.get(id).ok_or("handoff_unknown_operation")?;
        if binding.host_id != host_id {
            return Err("handoff_unknown_operation");
        }
        if let (Some(have), Some(new)) = (binding.created.as_deref(), created) {
            if have != new {
                return Err("handoff_task_mismatch");
            }
        }
        let op = self
            .ops
            .iter_mut()
            .find(|o| o.operation_id == id)
            .ok_or("handoff_unknown_operation")?;
        if op.state != to {
            op.advance(to, receipt)
                .map_err(|_| "handoff_illegal_transition")?;
        }
        let binding = self.bindings.get_mut(id).expect("checked");
        if binding.created.is_none() {
            binding.created = created.map(str::to_owned);
        }
        binding.reports = binding.reports.saturating_add(1);
        let out = binding.clone();
        self.persist();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dir() -> PathBuf {
        let p =
            std::env::temp_dir().join(format!("eva-ops-{}", crate::storage::random_id().unwrap()));
        fs::create_dir(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        p
    }

    /// A09: a crash after dispatch leaves an unknown operation, never a re-send.
    #[test]
    fn dispatched_before_running_and_unknown_after_a_crash() {
        let d = dir();
        let mut log = Log::open(&d);
        let done = log
            .dispatch("get_task_status", r#"{"task_ref":"task:b"}"#)
            .unwrap();
        log.settle(&done, true, "call_1");
        let lost = log.dispatch("search_memory", "{}").unwrap();
        drop(log); // crash before settle
        let log = Log::open(&d);
        assert_eq!(log.get(&done).unwrap().state, State::Succeeded);
        assert!(log.get(&done).unwrap().verified_success());
        assert_eq!(log.get(&lost).unwrap().state, State::Unknown);
        let text = fs::read_to_string(d.join("operations.json")).unwrap();
        assert!(!text.contains("task:b"), "only an argument digest is kept");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn unwritable_or_corrupt_ledger_refuses_to_dispatch() {
        let d = dir();
        let mut log = Log::open(&d);
        fs::create_dir(d.join("operations.next")).unwrap();
        assert_eq!(
            log.dispatch("list_goals", "{}"),
            Err("operation_log_unavailable")
        );
        fs::remove_dir(d.join("operations.next")).unwrap();
        fs::write(d.join("operations.json"), b"{\"schema\":1,\"schema\":1}").unwrap();
        let mut log = Log::open(&d);
        assert!(log.failed());
        assert!(log.dispatch("list_goals", "{}").is_err());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn bound_reports_only_from_their_host_and_survive_restart_as_unknown() {
        let d = dir();
        let mut log = Log::open(&d);
        let id = log
            .dispatch_bound(
                "agent.handoff",
                "goal text",
                Binding {
                    host_id: "anvil-1".into(),
                    project_id: Some("alpha".into()),
                    ..Binding::default()
                },
            )
            .unwrap();
        assert_eq!(
            log.report(&id, "ember-1", State::Running, None, Some("t-1")),
            Err("handoff_unknown_operation")
        );
        let b = log
            .report(&id, "anvil-1", State::Running, None, Some("t-1"))
            .unwrap();
        assert_eq!((b.created.as_deref(), b.reports), (Some("t-1"), 1));
        assert_eq!(
            log.report(&id, "anvil-1", State::Running, None, Some("t-2")),
            Err("handoff_task_mismatch")
        );
        drop(log);
        // Restart: the running operation is unknown until the host reports again.
        let mut log = Log::open(&d);
        assert_eq!(log.get(&id).unwrap().state, State::Unknown);
        assert_eq!(log.binding(&id).unwrap().created.as_deref(), Some("t-1"));
        let receipt = Receipt {
            executor: "anvil-1".into(),
            reference: "t-1".into(),
            verified: true,
        };
        log.report(&id, "anvil-1", State::Succeeded, Some(receipt), Some("t-1"))
            .unwrap();
        assert!(log.get(&id).unwrap().verified_success());
        assert_eq!(
            log.report(&id, "anvil-1", State::Running, None, None),
            Err("handoff_illegal_transition"),
            "a finished operation stays finished"
        );
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn schema_one_ledgers_still_load() {
        let d = dir();
        fs::write(
            d.join("operations.json"),
            br#"{"schema":1,"operations":[]}"#,
        )
        .unwrap();
        assert!(!Log::open(&d).failed());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn bounded_and_keeps_unsettled_operations() {
        let mut log = Log::memory();
        let first = log.dispatch("list_goals", "{}").unwrap();
        for _ in 1..MAX_OPERATIONS {
            let id = log.dispatch("list_goals", "{}").unwrap();
            log.settle(&id, true, "c");
        }
        let id = log.dispatch("list_goals", "{}").unwrap();
        assert!(
            log.get(&first).is_some(),
            "unsettled operations are never dropped"
        );
        assert!(log.get(&id).is_some());
        assert_eq!(log.ops.len(), MAX_OPERATIONS);
    }
}
