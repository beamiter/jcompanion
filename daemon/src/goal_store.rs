//! Durable user-approved goals (`PROFILE/goals.json`). Every change is written
//! (temp file, fsync, rename, fsync directory) before it is reported. A corrupt
//! or unwritable book disables goals instead of silently resetting them.
use companion_cognition::goals::{GoalBook, GoalError, NewGoal};
use companion_protocol::strict_json;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const LIMIT: u64 = 1024 * 1024;

pub struct Store {
    path: Option<PathBuf>,
    book: Option<GoalBook>,
}

impl Store {
    pub fn open(dir: &Path) -> Self {
        let path = dir.join("goals.json");
        let book = (|| -> Result<GoalBook, ()> {
            match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)
            {
                Ok(f) => {
                    if !f.metadata().map_err(|_| ())?.is_file() {
                        return Err(());
                    }
                    let mut b = vec![];
                    f.take(LIMIT + 1).read_to_end(&mut b).map_err(|_| ())?;
                    if b.len() as u64 > LIMIT {
                        return Err(());
                    }
                    strict_json::parse(&b).map_err(|_| ())?;
                    let book: GoalBook = serde_json::from_slice(&b).map_err(|_| ())?;
                    if !book.valid() {
                        return Err(());
                    }
                    Ok(book)
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(GoalBook::new()),
                Err(_) => Err(()),
            }
        })()
        .ok();
        Self {
            path: Some(path),
            book,
        }
    }

    pub fn book(&self) -> Option<&GoalBook> {
        self.book.as_ref()
    }

    /// On an idle tick, inspect the borrowed book before cloning a candidate
    /// transaction. The clock and the durable expiration boundary stay shared.
    pub fn expire_due(&mut self, now_ms: u64) -> Result<bool, &'static str> {
        let book = self.book.as_ref().ok_or("goal_store_unavailable")?;
        if !book.active().any(|goal| goal.expires_at_ms <= now_ms) {
            return Ok(false);
        }
        self.update(|book| !book.expire(now_ms).is_empty())
    }

    /// Apply a change and persist it; on a write failure the change is not kept
    /// and goals become unavailable.
    pub fn update<T>(&mut self, f: impl FnOnce(&mut GoalBook) -> T) -> Result<T, &'static str> {
        let current = self.book.as_ref().ok_or("goal_store_unavailable")?;
        let mut next = current.clone();
        let out = f(&mut next);
        if next == *current {
            return Ok(out);
        }
        if let Some(path) = &self.path {
            let write = (|| -> std::io::Result<()> {
                let bytes = serde_json::to_vec(&next).map_err(std::io::Error::other)?;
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
                self.book = None;
                return Err("goal_store_unavailable");
            }
        }
        self.book = Some(next);
        Ok(out)
    }

    pub fn create(&mut self, n: NewGoal<'_>) -> Result<String, String> {
        self.update(|b| b.create(n).map(|g| g.goal_id.clone()))
            .map_err(str::to_owned)?
            .map_err(|e: GoalError| e.as_str().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use companion_cognition::goals::{default_notify_on, Origin, Status, DEFAULT_TTL_MS};
    use std::os::unix::fs::PermissionsExt;

    fn dir() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "eva-goals-{}",
            crate::storage::random_id().unwrap()
        ));
        fs::create_dir(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        p
    }
    fn goal(task: &str) -> NewGoal<'_> {
        NewGoal {
            task_id: task,
            project_id: Some("alpha"),
            baseline_revision: 3,
            notify_on: default_notify_on(),
            now_ms: 1000,
            ttl_ms: DEFAULT_TTL_MS,
            origin: Origin::Explicit,
        }
    }

    #[test]
    fn goals_survive_restart_and_corruption_fails_closed() {
        let d = dir();
        let mut s = Store::open(&d);
        let id = s.create(goal("build")).unwrap();
        assert_eq!(s.create(goal("build")).unwrap_err(), "goal_already_active");
        drop(s);
        let s = Store::open(&d);
        let g = s.book().unwrap().get(&id).unwrap();
        assert_eq!((g.task_id.as_str(), g.status), ("build", Status::Active));
        fs::write(d.join("goals.json"), b"{\"schema\":1,\"schema\":1}").unwrap();
        let mut broken = Store::open(&d);
        assert!(broken.book().is_none());
        assert_eq!(
            broken.create(goal("x")).unwrap_err(),
            "goal_store_unavailable"
        );
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn expiry_commits_once_at_the_deadline_and_survives_restart() {
        let d = dir();
        let mut store = Store::open(&d);
        let id = store.create(goal("test")).unwrap();
        let expires = store.book().unwrap().get(&id).unwrap().expires_at_ms;
        assert_eq!(store.expire_due(expires - 1), Ok(false));
        assert_eq!(store.expire_due(expires), Ok(true));
        let mut store = Store::open(&d);
        assert_eq!(
            store.book().unwrap().get(&id).unwrap().status,
            Status::Expired
        );
        assert_eq!(store.expire_due(expires + 1), Ok(false));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn unwritable_store_keeps_nothing_it_could_not_persist() {
        let d = dir();
        let mut s = Store::open(&d);
        fs::create_dir(d.join("goals.next")).unwrap();
        assert_eq!(
            s.create(goal("build")).unwrap_err(),
            "goal_store_unavailable"
        );
        assert!(s.book().is_none());
        fs::remove_dir_all(d).unwrap();
    }
}
