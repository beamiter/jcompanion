//! Durable money ledger for text requests (`PROFILE/usage-ledger.json`).
//! A reservation is persisted before the request leaves, so a crash cannot
//! forget a request that may have been billed: on reopen every outstanding
//! reservation is charged in full. A failed write disables new requests.
use companion_cognition::budget::{self, BudgetError, Lane, Limits, Price, Settled, TokenUsage};
use companion_protocol::strict_json;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const LIMIT: u64 = 1024 * 1024;

pub struct Book {
    path: Option<PathBuf>,
    ledger: budget::Ledger,
    failed: bool,
}

pub fn today() -> u64 {
    crate::unix_millis() / 86_400_000
}

/// Parse a persisted ledger without locking the profile or settling in-flight work.
/// Only the owning coordinator may run recovery and persist its result.
pub(super) fn read_snapshot(path: &Path) -> Result<Option<budget::Ledger>, ()> {
    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => {
            use std::os::unix::fs::MetadataExt;
            let meta = f.metadata().map_err(|_| ())?;
            if !meta.is_file()
                || meta.uid() != unsafe { libc::geteuid() }
                || meta.mode() & 0o077 != 0
            {
                return Err(());
            }
            let mut b = vec![];
            f.take(LIMIT + 1).read_to_end(&mut b).map_err(|_| ())?;
            if b.len() as u64 > LIMIT {
                return Err(());
            }
            strict_json::parse(&b).map_err(|_| ())?;
            let l: budget::Ledger = serde_json::from_slice(&b).map_err(|_| ())?;
            if l.schema != 1 || l.reserved.len() > budget::MAX_RESERVATIONS {
                return Err(());
            }
            Ok(Some(l))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

impl Book {
    /// In-memory only (tests, or no profile). Nothing is persisted.
    pub fn memory() -> Self {
        Self {
            path: None,
            ledger: budget::Ledger::new(today()),
            failed: false,
        }
    }

    pub fn open(dir: &Path) -> Self {
        let path = dir.join("usage-ledger.json");
        let loaded =
            read_snapshot(&path).map(|saved| saved.unwrap_or_else(|| budget::Ledger::new(today())));
        let mut book = match loaded {
            Ok(ledger) => Self {
                path: Some(path),
                ledger,
                failed: false,
            },
            // A corrupt or unreadable ledger never resets to zero spend.
            Err(()) => Self {
                path: Some(path),
                ledger: budget::Ledger::new(today()),
                failed: true,
            },
        };
        if !book.failed && !book.ledger.reserved.is_empty() {
            book.ledger.roll(today());
            book.ledger.recover();
            book.persist();
        }
        book
    }

    pub fn failed(&self) -> bool {
        self.failed
    }

    pub fn state(&self, limits: &Limits) -> budget::State {
        if self.failed {
            return budget::State::Exhausted;
        }
        self.ledger.state(today(), limits)
    }

    pub fn remaining(&self, limits: &Limits) -> (u64, Option<u64>, u32) {
        if self.failed {
            return (0, limits.monthly_micro_usd.map(|_| 0), 0);
        }
        let mut ledger = self.ledger.clone();
        ledger.roll(today());
        (
            limits.daily_micro_usd.saturating_sub(ledger.committed()),
            limits
                .monthly_micro_usd
                .map(|limit| limit.saturating_sub(ledger.monthly_committed())),
            ledger.unknown_billing,
        )
    }

    fn persist(&mut self) {
        let Some(path) = &self.path else { return };
        let write = (|| -> std::io::Result<()> {
            let bytes = serde_json::to_vec(&self.ledger).map_err(std::io::Error::other)?;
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

    #[allow(clippy::too_many_arguments)]
    pub fn reserve(
        &mut self,
        id: &str,
        lane: Lane,
        model: &str,
        price: Price,
        input_upper_tokens: u64,
        max_output_tokens: u64,
        limits: &Limits,
    ) -> Result<u64, BudgetError> {
        if self.failed {
            return Err(BudgetError::Exhausted);
        }
        let amount = self.ledger.reserve(
            id,
            lane,
            model,
            price,
            input_upper_tokens,
            max_output_tokens,
            today(),
            limits,
        )?;
        self.persist();
        if self.failed {
            self.ledger.release(id);
            return Err(BudgetError::Exhausted);
        }
        Ok(amount)
    }

    pub fn settle(&mut self, id: &str, usage: Option<TokenUsage>) -> Option<Settled> {
        self.ledger.roll(today());
        let s = self.ledger.settle_usage(id, usage);
        if s.is_some() {
            self.persist();
        }
        s
    }

    pub fn release(&mut self, id: &str) {
        if self.ledger.release(id) {
            self.persist();
        }
    }

    #[cfg(test)]
    pub fn ledger(&self) -> &budget::Ledger {
        &self.ledger
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dir() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "eva-usage-{}",
            crate::storage::random_id().unwrap()
        ));
        fs::create_dir(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        p
    }
    fn price() -> Price {
        budget::table_price("gpt-6.1-sol").unwrap()
    }

    #[test]
    fn crash_with_inflight_reservation_is_charged_on_reopen() {
        let d = dir();
        let limits = Limits::default();
        let mut b = Book::open(&d);
        let amount = b
            .reserve("t1", Lane::User, "gpt-6.1-sol", price(), 1000, 100, &limits)
            .unwrap();
        drop(b);
        let path = d.join("usage-ledger.json");
        let saved = fs::read(&path).unwrap();
        let snapshot = read_snapshot(&path).unwrap().unwrap();
        assert_eq!(snapshot.reserved["t1"].micro_usd, amount);
        assert_eq!(snapshot.spent_micro_usd, 0);
        assert_eq!(fs::read(path).unwrap(), saved);
        let b = Book::open(&d);
        assert!(b.ledger().reserved.is_empty());
        assert_eq!(b.ledger().spent_micro_usd, amount);
        assert_eq!(b.ledger().unknown_billing, 1);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn corrupt_ledger_fails_closed_instead_of_resetting() {
        let d = dir();
        let path = d.join("usage-ledger.json");
        let mut ledger = budget::Ledger::new(today());
        ledger.spent_micro_usd = 37;
        let valid = serde_json::to_string(&ledger).unwrap();
        let duplicate = format!("{{\"schema\":1,{}", valid.strip_prefix('{').unwrap());
        fs::write(&path, &valid).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(Book::open(&d).ledger().spent_micro_usd, 37);
        fs::write(&path, &duplicate).unwrap();
        let mut b = Book::open(&d);
        assert!(b.failed());
        assert_eq!(
            b.reserve("t", Lane::User, "m", price(), 1, 1, &Limits::default()),
            Err(BudgetError::Exhausted)
        );
        assert_eq!(fs::read_to_string(path).unwrap(), duplicate);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn unwritable_ledger_refuses_the_reservation() {
        let d = dir();
        let mut b = Book::open(&d);
        fs::create_dir(d.join("usage-ledger.next")).unwrap();
        assert_eq!(
            b.reserve("t", Lane::User, "m", price(), 1, 1, &Limits::default()),
            Err(BudgetError::Exhausted)
        );
        assert!(b.ledger().reserved.is_empty());
        fs::remove_dir_all(d).unwrap();
    }
}
