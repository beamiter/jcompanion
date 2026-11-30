//! Persistent profile preference and an admitted host's bounded connection test.
use crate::{credentials, providers::Service, storage};
use companion_cognition::budget::{self, Settled};
use companion_openai::{self as adapter, CredentialReference, Error};
use companion_protocol::{
    provider::{
        CloudMode, ConnectionPhase, ConnectionTestView, CredentialSource, CredentialStatus,
        ModelRole, ModelView, ProviderView,
    },
    Reply,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
};

pub const TEST_LIMIT_MICRO_USD: u64 = 10_000;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Preference {
    schema: u32,
    cloud_mode: CloudMode,
}

struct Probe {
    owner: u64,
    role: ModelRole,
    reservation: Option<String>,
    done: mpsc::Receiver<ProbeResult>,
    cancel: Arc<AtomicBool>,
}

struct ProbeResult {
    credential: CredentialStatus,
    status: Result<(), Error>,
    /// The network phase never ran, so there is no estimated charge to keep.
    before_dispatch: bool,
    usage: Option<adapter::Usage>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Controls {
    path: PathBuf,
    credential: CredentialStatus,
}

pub struct PendingProbe(Probe);

impl Controls {
    pub fn open(profile: &Path, service: &mut Service) -> Self {
        let path = profile.join("provider-preferences.json");
        match read_mode(&path) {
            Ok(Some(mode)) => service.set_mode(mode),
            Ok(None) => {}
            Err(_) => {
                service.set_mode(CloudMode::Local);
                eprintln!("EVA provider preferences unavailable; cloud paused");
            }
        }
        Self {
            path,
            credential: CredentialStatus::Unchecked,
        }
    }

    pub fn view(&self, service: &Service) -> Reply {
        let config = service.config();
        let source = if service
            .role(ModelRole::Work)
            .map_or(true, |work| work.model.is_empty())
        {
            None
        } else {
            Some(match config.credential {
                // Both are supplied by the launching process, not a saved key.
                CredentialReference::Env | CredentialReference::Fd { .. } => {
                    CredentialSource::Environment
                }
                CredentialReference::SecretService => CredentialSource::SecretService,
                CredentialReference::File { .. } => CredentialSource::File,
            })
        };
        let models = ModelRole::ALL
            .iter()
            .filter_map(|&role| {
                let profile = service.role(role).ok()?;
                let price = profile.price()?;
                Some(ModelView {
                    role,
                    price_version: if budget::table_price(&profile.model) == Some(price) {
                        budget::PRICE_VERSION.into()
                    } else {
                        "custom-standard-text-v1".into()
                    },
                    model: profile.model,
                    input_micro_usd_per_mtok: price.input_micro_usd_per_mtok,
                    output_micro_usd_per_mtok: price.output_micro_usd_per_mtok,
                    max_output_tokens: profile.max_output_tokens,
                })
            })
            .collect();
        let (remaining_today_micro_usd, remaining_month_micro_usd, unknown_billing) =
            service.budget.remaining(&config.budget_limits());

        Reply::ProviderState {
            view: ProviderView {
                mode: service.mode(),
                maximum_mode: service.maximum_mode(),
                credential_source: source,
                credential_status: self.credential,
                models,
                remaining_today_micro_usd,
                remaining_month_micro_usd,
                unknown_billing,
                connection_test_limit_micro_usd: TEST_LIMIT_MICRO_USD,
            },
        }
    }

    pub fn set_mode(&self, service: &mut Service, mode: CloudMode) -> Result<(), &'static str> {
        if mode > service.maximum_mode() {
            return Err("mode_not_configured");
        }
        if service.mode() == mode {
            return Ok(());
        }
        if write_mode(&self.path, mode).is_err() {
            service.set_mode(CloudMode::Local);
            return Err("mode_not_saved");
        }
        service.set_mode(mode);
        Ok(())
    }

    pub fn start_probe(
        &self,
        service: &mut Service,
        owner: u64,
        role: ModelRole,
        live: bool,
    ) -> Result<PendingProbe, Error> {
        let mut config = service.role(role)?;
        if config.model.is_empty() {
            return Err(Error::Disabled);
        }
        config.max_output_tokens = config.max_output_tokens.min(64);
        config.timeout_ms = config.timeout_ms.min(15_000);
        let attempt = if live {
            let body = adapter::connection_test_request(&config)?;
            let id = format!(
                "probe-{}",
                storage::random_id().map_err(|_| Error::Transport)?
            );
            service.reserve_probe(&id, &config, &body)?;
            Some((id, body))
        } else {
            None
        };
        let reservation = attempt.as_ref().map(|(id, _)| id.clone());
        let (send, done) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let transport = service.transport();
        let spawn = std::thread::Builder::new()
            .name("eva-provider-check".into())
            .spawn(move || {
                let credential =
                    credentials::resolve(&config.credential, &worker_cancel).map(|_| ());
                let mut result = ProbeResult {
                    credential: credential_state(&credential),
                    status: credential,
                    before_dispatch: true,
                    usage: None,
                };
                if let Some((_, body)) = attempt {
                    if result.status.is_ok() && !worker_cancel.load(Ordering::Acquire) {
                        match transport.send(&config, &body, &worker_cancel) {
                            Ok((status, bytes)) => {
                                result.before_dispatch = false;
                                result.usage = (200..300)
                                    .contains(&status)
                                    .then(|| adapter::usage(&bytes).ok().flatten())
                                    .flatten();
                                result.status =
                                    adapter::connection_test_response(&config, status, &bytes);
                            }
                            Err(error) => {
                                result.before_dispatch = error.before_dispatch();
                                result.status = Err(error);
                            }
                        }
                    }
                }
                if worker_cancel.load(Ordering::Acquire) {
                    result.status = Err(Error::Cancelled);
                }
                let _ = send.send(result);
            });
        if spawn.is_err() {
            if let Some(id) = &reservation {
                service.budget.release(id);
            }
            return Err(Error::Transport);
        }
        Ok(PendingProbe(Probe {
            owner,
            role,
            reservation,
            done,
            cancel,
        }))
    }

    pub fn poll_probe(
        &mut self,
        service: &mut Service,
        slot: &mut Option<PendingProbe>,
    ) -> Option<(u64, Reply)> {
        let PendingProbe(probe) = slot.as_ref()?;
        let result = match probe.done.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => ProbeResult {
                credential: CredentialStatus::Unchecked,
                status: Err(Error::Transport),
                before_dispatch: false,
                usage: None,
            },
        };
        let PendingProbe(probe) = slot.take().expect("observed");
        self.credential = result.credential;
        let provider_usage = result
            .usage
            .as_ref()
            .and_then(adapter::Usage::standard_billing);
        let settled = probe.reservation.as_ref().and_then(|id| {
            if result.before_dispatch {
                service.budget.release(id);
                return None;
            }
            service.budget.settle(id, provider_usage)
        });
        let estimate = settled.map(|value| match value {
            Settled::Usage(amount) | Settled::Unknown(amount) => amount,
        });
        let status = match result.status {
            Ok(()) if probe.reservation.is_some() => "connected".into(),
            Ok(()) => "credential_available".into(),
            Err(error) => format!("provider_{error}"),
        };
        Some((
            probe.owner,
            connection_reply(
                probe.role,
                ConnectionPhase::Finished,
                status,
                estimate,
                matches!(settled, Some(Settled::Usage(_))),
            ),
        ))
    }
}

impl PendingProbe {
    pub fn has_reservation(&self) -> bool {
        self.0.reservation.is_some()
    }

    pub fn cancel(&self, disconnected_owner: Option<u64>) {
        if disconnected_owner.is_none_or(|owner| owner == self.0.owner) {
            self.0.cancel.store(true, Ordering::Release);
        }
    }
}

pub fn connection_reply(
    role: ModelRole,
    phase: ConnectionPhase,
    status: String,
    estimated_micro_usd: Option<u64>,
    usage_reported: bool,
) -> Reply {
    Reply::ProviderCheckResult {
        view: ConnectionTestView {
            role,
            phase,
            status,
            estimated_micro_usd,
            usage_reported,
        },
    }
}

fn credential_state(result: &Result<(), Error>) -> CredentialStatus {
    match result {
        Ok(()) => CredentialStatus::Available,
        Err(Error::CredentialMissing) => CredentialStatus::Missing,
        Err(Error::CredentialUnsafe) => CredentialStatus::Unsafe,
        Err(Error::Cancelled) => CredentialStatus::Unchecked,
        Err(_) => CredentialStatus::Unavailable,
    }
}

fn read_mode(path: &Path) -> io::Result<Option<CloudMode>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(io::Error::other("invalid_provider_preferences"));
    }
    let mut bytes = Vec::new();
    file.take(257).read_to_end(&mut bytes)?;
    if bytes.len() > 256 {
        return Err(io::Error::other("invalid_provider_preferences"));
    }
    companion_protocol::strict_json::parse(&bytes)
        .map_err(|_| io::Error::other("invalid_provider_preferences"))?;
    let saved: Preference = serde_json::from_slice(&bytes)?;
    if saved.schema != 1 {
        return Err(io::Error::other("invalid_provider_preferences"));
    }
    Ok(Some(saved.cloud_mode))
}

fn write_mode(path: &Path, mode: CloudMode) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("provider_profile"))?;
    let next = path.with_extension("next");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&next)?;
    file.write_all(&serde_json::to_vec(&Preference {
        schema: 1,
        cloud_mode: mode,
    })?)?;
    file.sync_all()?;
    fs::rename(next, path)?;
    File::open(parent)?.sync_all()
}
