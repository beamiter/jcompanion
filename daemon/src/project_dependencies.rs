//! Bounded, read-only dependency observations from the local Workspace owner.
use companion_protocol::{strict_json, ContextRef};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    path::Path,
    sync::mpsc::{self, Receiver, SyncSender},
    time::{Duration, Instant},
};

const MAX_REPLY_BYTES: usize = 16 * 1024;
const QUERY_TIMEOUT: Duration = Duration::from_secs(2);
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const MAX_REPOSITORIES: usize = 16;
const MAX_OBSERVATION_AGE_MS: u64 = 65_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ticket {
    pub peer: u64,
    pub context: ContextRef,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Healthy,
    Conflict,
    Unavailable,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Repository {
    pub repository: String,
    pub state: State,
    pub revision: String,
    pub issue_count: u8,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Report {
    pub project_id: String,
    pub mission_revision: u64,
    pub revision: String,
    pub repositories: Vec<Repository>,
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn valid_project_id(value: &str) -> bool {
    value.strip_prefix("mission:").is_some_and(|id| {
        id.len() == 36
            && id.bytes().enumerate().all(|(index, byte)| match index {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
            })
    })
}

fn repository_name(value: &str) -> bool {
    let parts: Vec<_> = value.split('/').collect();
    value.len() <= 256
        && value == value.to_ascii_lowercase()
        && parts.len() == 2
        && parts.iter().all(|part| {
            !part.is_empty()
                && !matches!(*part, "." | "..")
                && part.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_.".contains(&byte)
                })
        })
}

impl Report {
    fn valid_for(&self, project: &str) -> bool {
        if self.project_id != project
            || !valid_project_id(project)
            || self.mission_revision == 0
            || !digest(&self.revision)
            || self.repositories.len() > MAX_REPOSITORIES
        {
            return false;
        }
        let mut seen = BTreeSet::new();
        self.repositories.iter().all(|repository| {
            repository_name(&repository.repository)
                && seen.insert(&repository.repository)
                && digest(&repository.revision)
                && match repository.state {
                    State::Conflict => (1..=16).contains(&repository.issue_count),
                    State::Healthy | State::Unavailable => repository.issue_count == 0,
                }
        })
    }
}

#[derive(Deserialize)]
enum Response {
    Reply(Result<WorkspaceReply, String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
enum WorkspaceReply {
    ProjectDependencies { report: Report },
}

fn decode(bytes: &[u8], project: &str) -> Option<Report> {
    if bytes.len() > MAX_REPLY_BYTES {
        return None;
    }
    let parsed = strict_json::parse(bytes).ok()?;
    let Response::Reply(Ok(WorkspaceReply::ProjectDependencies { report })) =
        serde_json::from_value(parsed).ok()?
    else {
        return None;
    };
    report.valid_for(project).then_some(report)
}

fn inspect(socket: &Path, ticket: &Ticket) -> Option<Report> {
    let project = ticket.context.project_id.as_deref()?;
    if !valid_project_id(project) {
        return None;
    }
    let mut stream = crate::handoff_recovery::connect(socket)?;
    let request = json!({
        "Command": {
            "version": 2,
            "command": {"InspectProjectDependencies": {"project_id": project}},
        },
    });
    let mut request = serde_json::to_vec(&request).ok()?;
    request.push(b'\n');
    stream.write_all(&request).ok()?;
    let deadline = Instant::now() + QUERY_TIMEOUT;
    let mut bytes = Vec::new();
    let mut chunk = [0; 1024];
    loop {
        stream
            .set_read_timeout(Some(deadline.checked_duration_since(Instant::now())?))
            .ok()?;
        let length = stream.read(&mut chunk).ok()?;
        if length == 0 || bytes.len() + length > MAX_REPLY_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk[..length]);
        if let Some(newline) = bytes.iter().position(|byte| *byte == b'\n') {
            if newline + 1 != bytes.len() {
                return None;
            }
            return decode(&bytes, project);
        }
    }
}

#[derive(Debug)]
struct Request {
    ticket: Ticket,
    generation: u64,
}

#[derive(Debug)]
struct ProbeResult {
    request: Request,
    report: Option<Report>,
}

/// One Workspace read can be in flight. Scope changes retire its response.
pub(crate) struct Worker {
    requests: SyncSender<Request>,
    results: Receiver<ProbeResult>,
    current: Option<Ticket>,
    generation: u64,
    pending: bool,
    next_probe: Instant,
}

impl Worker {
    pub fn new() -> Option<Self> {
        let socket = crate::handoff_recovery::workspace_socket()?;
        let (requests, receiver) = mpsc::sync_channel::<Request>(1);
        let (settled, results) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("eva-project-dependencies".into())
            .spawn(move || {
                while let Ok(request) = receiver.recv() {
                    let report = inspect(&socket, &request.ticket);
                    if settled.send(ProbeResult { request, report }).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            requests,
            results,
            current: None,
            generation: 0,
            pending: false,
            next_probe: Instant::now(),
        })
    }

    pub fn invalidate(&mut self) {
        self.current = None;
        self.generation = self.generation.wrapping_add(1);
        self.next_probe = Instant::now();
    }

    pub fn refresh(&mut self, ticket: Ticket) {
        if !ticket
            .context
            .project_id
            .as_deref()
            .is_some_and(valid_project_id)
        {
            self.invalidate();
            return;
        }
        if self.current.as_ref() != Some(&ticket) {
            self.invalidate();
            self.current = Some(ticket.clone());
        }
        let now = Instant::now();
        if self.pending || now < self.next_probe {
            return;
        }
        let request = Request {
            ticket,
            generation: self.generation,
        };
        if self.requests.try_send(request).is_ok() {
            self.pending = true;
            self.next_probe = now + REFRESH_INTERVAL;
        }
    }

    pub fn poll(&mut self) -> Option<(Ticket, Option<Report>)> {
        let result = self.results.try_recv().ok()?;
        self.pending = false;
        (result.request.generation == self.generation
            && self.current.as_ref() == Some(&result.request.ticket))
        .then_some((result.request.ticket, result.report))
    }
}

#[derive(Default)]
pub(crate) struct NoticeState {
    pub ticket: Option<Ticket>,
    report: Option<Report>,
    observed_at_ms: u64,
    pub displayed: Option<String>,
}

impl NoticeState {
    pub fn select(&mut self, ticket: Option<Ticket>) -> Option<(u64, String)> {
        let revoked = self.withdraw();
        *self = Self {
            ticket,
            ..Self::default()
        };
        revoked
    }

    pub fn record(
        &mut self,
        ticket: &Ticket,
        report: Option<Report>,
        now: u64,
    ) -> Option<(u64, String)> {
        if self.ticket.as_ref() != Some(ticket) {
            return None;
        }
        let report = report.filter(|next| {
            self.report
                .as_ref()
                .is_none_or(|previous| previous.mission_revision <= next.mission_revision)
        });
        let revoked = if self.report != report {
            self.withdraw()
        } else {
            None
        };
        self.report = report;
        self.observed_at_ms = now;
        revoked
    }

    pub fn expire(&mut self, now: u64) -> Option<(u64, String)> {
        if now.saturating_sub(self.observed_at_ms) >= MAX_OBSERVATION_AGE_MS {
            self.report = None;
            return self.withdraw();
        }
        None
    }

    pub fn pending(&self) -> Option<&Report> {
        self.report.as_ref().filter(|report| {
            self.displayed.is_none()
                && report
                    .repositories
                    .iter()
                    .any(|repo| repo.state == State::Conflict)
        })
    }

    fn withdraw(&mut self) -> Option<(u64, String)> {
        Some((self.ticket.as_ref()?.peer, self.displayed.take()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{fs::PermissionsExt, net::UnixListener};

    const PROJECT: &str = "mission:11111111-1111-4111-8111-111111111111";

    fn report() -> serde_json::Value {
        json!({
            "project_id": PROJECT, "mission_revision": 2, "revision": "a".repeat(64),
            "repositories": [
                {"repository":"beamiter/anvil", "state":"conflict",
                 "revision":"b".repeat(64), "issue_count":1},
                {"repository":"beamiter/forge", "state":"healthy",
                 "revision":"c".repeat(64), "issue_count":0},
            ],
        })
    }

    fn wire(report: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&json!({"Reply":{"Ok":{"ProjectDependencies":{"report":report}}}}))
            .unwrap()
    }

    #[test]
    fn duplicate_observations_keep_the_notice_and_lost_scope_withdraws_it() {
        let subject = ticket();
        let mut view = NoticeState::default();
        assert!(view.select(Some(subject.clone())).is_none());
        let conflicted = decode(&wire(report()), PROJECT).unwrap();
        assert!(view.record(&subject, Some(conflicted.clone()), 1).is_none());
        assert!(view.pending().is_some());
        view.displayed = Some("notice".into());
        assert!(view
            .record(&subject, Some(conflicted.clone()), 100)
            .is_none());
        assert!(view.pending().is_none());
        assert!(view.expire(100 + MAX_OBSERVATION_AGE_MS - 1).is_none());
        assert_eq!(
            view.expire(100 + MAX_OBSERVATION_AGE_MS),
            Some((subject.peer, "notice".into()))
        );
        assert!(view.pending().is_none());
        view.select(None);
        assert!(view.record(&subject, Some(conflicted), 100_000).is_none());
        assert!(view.pending().is_none());
    }

    fn ticket() -> Ticket {
        Ticket {
            peer: 5,
            context: ContextRef {
                host_id: "host".into(),
                pane_id: "pane".into(),
                project_id: Some(PROJECT.into()),
                task_id: None,
                revision: 1,
            },
        }
    }

    #[test]
    fn dependency_reports_require_exact_scope_bounded_states_and_metadata() {
        assert_eq!(
            decode(&wire(report()), PROJECT).unwrap().repositories.len(),
            2
        );
        let invalid = [
            (
                "project_id",
                json!("mission:22222222-2222-4222-8222-222222222222"),
            ),
            ("mission_revision", json!(0)),
            ("revision", json!("raw-path")),
            (
                "repositories",
                json!([{"repository":"../repo","state":"healthy",
                                     "revision":"a".repeat(64),"issue_count":0}]),
            ),
            (
                "repositories",
                json!([{"repository":"beamiter/anvil","state":"healthy",
                                     "revision":"a".repeat(64),"issue_count":1}]),
            ),
            (
                "repositories",
                json!([{"repository":"beamiter/anvil","state":"conflict",
                                     "revision":"a".repeat(64),"issue_count":0}]),
            ),
            (
                "repositories",
                json!([{"repository":"beamiter/anvil","state":"unknown",
                                     "revision":"a".repeat(64),"issue_count":0}]),
            ),
        ];
        for (field, value) in invalid {
            let mut wrong = report();
            wrong[field] = value;
            assert!(decode(&wire(wrong), PROJECT).is_none(), "{field}");
        }
        let mut duplicate = report();
        duplicate["repositories"][1]["repository"] = json!("beamiter/anvil");
        assert!(decode(&wire(duplicate), PROJECT).is_none());
        let mut raw_path = report();
        raw_path["root"] = json!("/unapproved");
        assert!(decode(&wire(raw_path), PROJECT).is_none());
        assert!(decode(&vec![b' '; MAX_REPLY_BYTES + 1], PROJECT).is_none());
        assert!(decode(br#"{"Reply":{"Err":"unsupported"}}"#, PROJECT).is_none());
    }

    #[test]
    fn a_same_user_private_socket_receives_only_the_canonical_project_query() {
        use std::io::{BufRead, BufReader};
        let dir = std::env::temp_dir().join(format!(
            "eva-project-deps-{}-{}",
            std::process::id(),
            crate::storage::random_id().unwrap()
        ));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = dir.join("host.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
        let server = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            stream
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut request = String::new();
            BufReader::new(&stream).read_line(&mut request).unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&request).unwrap(),
                json!({"Command":{"version":2,"command":{"InspectProjectDependencies":{"project_id":PROJECT}}}})
            );
            let mut bytes = wire(report());
            bytes.push(b'\n');
            stream.write_all(&bytes).unwrap();
        });
        assert!(inspect(&socket, &ticket()).is_some());
        server.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalidating_a_scope_discards_a_completed_older_observation() {
        let (requests, _) = mpsc::sync_channel(1);
        let (sender, results) = mpsc::sync_channel(1);
        let original = ticket();
        let mut worker = Worker {
            requests,
            results,
            current: Some(original.clone()),
            generation: 1,
            pending: true,
            next_probe: Instant::now(),
        };
        worker.invalidate();
        worker.current = Some(original.clone());
        sender
            .send(ProbeResult {
                request: Request {
                    ticket: original,
                    generation: 1,
                },
                report: decode(&wire(report()), PROJECT),
            })
            .unwrap();
        assert!(worker.poll().is_none());
        assert!(!worker.pending);
    }
}
