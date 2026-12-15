use companion_core::State;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
};
pub struct Store {
    dir: PathBuf,
    _lock: File,
}
fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
pub fn random_id() -> io::Result<String> {
    let mut b = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|v| format!("{v:02x}")).collect())
}
pub fn daemon_boot_id(companion_id: &str) -> io::Result<String> {
    let instance = random_id()?;
    let Some((machine_id, boot_id)) = kernel_identity() else {
        return Ok(instance);
    };
    let tag = |domain: &str, value: &str| {
        let digest = Sha256::digest(format!("jcompanion-kb1:{domain}:{companion_id}:{value}"));
        format!("{digest:x}")[..32].to_owned()
    };
    let machine = tag("machine", &machine_id);
    let kernel = tag("kernel", &boot_id);
    // The existing boot ID field preserves this proof in the exact grant.
    // Both tags are scoped to this profile and the instance still rotates.
    Ok(format!("kb1:{machine}:{kernel}:{instance}"))
}

fn kernel_identity() -> Option<(String, String)> {
    let machine_id = fs::read_to_string("/etc/machine-id").ok()?;
    let boot_id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let machine_id = machine_id.trim();
    let boot_id = boot_id.trim();
    if !valid_machine_id(machine_id)
        || boot_id.len() != 36
        || !boot_id.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()
            }
        })
        || !boot_id.bytes().any(|byte| byte != b'0' && byte != b'-')
    {
        return None;
    }
    Some((machine_id.to_owned(), boot_id.to_owned()))
}

fn valid_machine_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && value.bytes().any(|byte| byte != b'0')
}
pub fn check_private_dir(dir: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(dir)?;
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
        return Err(bad("expected an owned, non-symlink, private directory"));
    }
    Ok(())
}

pub fn safe_staging_file(m: &fs::Metadata) -> bool {
    m.is_file() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0 && m.nlink() == 1
}

const MAX_JOURNAL: usize = 65536;

impl Store {
    pub fn open(dir: &Path) -> io::Result<Self> {
        if !dir.try_exists()? {
            fs::DirBuilder::new().mode(0o700).create(dir)?;
        }
        check_private_dir(dir)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(dir.join("profile.lock"))?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            dir: dir.to_owned(),
            _lock: lock,
        })
    }
    pub fn load(&self) -> io::Result<Option<State>> {
        Self::read_journal(&self.dir)
    }
    /// Read one atomic checkpoint without taking a lock or recovering the state.
    /// The caller must have verified the directory. Only a locked Store can commit.
    pub fn read_journal(dir: &Path) -> io::Result<Option<State>> {
        let p = dir.join("residence.json");
        match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(p)
        {
            Ok(f) => {
                let metadata = f.metadata()?;
                if !metadata.is_file()
                    || metadata.uid() != unsafe { libc::geteuid() }
                    || metadata.mode() & 0o077 != 0
                {
                    return Err(bad(
                        "residence journal must be an owned private regular file",
                    ));
                }
                let mut b = vec![];
                f.take((MAX_JOURNAL + 1) as u64).read_to_end(&mut b)?;
                if b.len() > MAX_JOURNAL {
                    return Err(bad("state_limit"));
                }
                let s: State = serde_json::from_slice(&b)
                    .map_err(|_| bad("corrupt residence journal; recovery required, NOT reset"))?;
                s.validate().map_err(|e| bad(&e))?;
                Ok(Some(s))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub fn commit(&self, state: &State) -> io::Result<()> {
        state.validate().map_err(|e| bad(&e))?;
        let b = serde_json::to_vec(state).map_err(|_| bad("encode state"))?;
        if b.len() > MAX_JOURNAL {
            return Err(bad("state_limit"));
        }
        let p = self.dir.join("residence.next");
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&p)?;
        // A crash may leave a private staging file. Check the opened inode
        // before truncation, especially if it aliases the last good journal.
        if !safe_staging_file(&f.metadata()?) {
            return Err(bad("unsafe residence staging file"));
        }
        f.set_len(0)?;
        f.write_all(&b)?;
        f.sync_all()?;
        fs::rename(p, self.dir.join("residence.json"))?;
        File::open(&self.dir)?.sync_all()
    }
}
fn socket_lock_path(socket: &Path) -> PathBuf {
    socket.with_extension("lock")
}

/// Both directories have already passed the private-directory check. Compare
/// their identities so alternate spellings cannot bypass the profile check.
/// Binding an absent journal name would appear to succeed until the first
/// checkpoint rename silently replaced the socket.
pub fn check_socket_namespace(profile: &Path, socket: &Path) -> io::Result<()> {
    let lock = socket_lock_path(socket);
    if socket == lock {
        return Err(bad("socket path conflicts with its lock"));
    }
    let parent = fs::metadata(
        socket
            .parent()
            .ok_or_else(|| bad("socket parent required"))?,
    )?;
    let dir = fs::metadata(profile)?;
    if (parent.dev(), parent.ino()) != (dir.dev(), dir.ino()) {
        return Ok(());
    }
    // Only the exact names used by profile storage are reserved. Custom
    // socket names and extensions remain available in a private directory.
    if lock.file_name().is_some_and(|name| name == "profile.lock")
        || matches!(
            socket.file_name().and_then(|name| name.to_str()),
            Some(
                "residence.json"
                    | "residence.next"
                    | "goals.json"
                    | "goals.next"
                    | "operations.json"
                    | "operations.next"
                    | "plans.json"
                    | "plans.next"
                    | "plan-reports"
                    | "task-authority.json"
                    | "task-authority.next"
                    | "usage-ledger.json"
                    | "usage-ledger.next"
                    | "provider.json"
                    | "provider-preferences.json"
                    | "provider-preferences.next"
                    | "dialogue-index.json"
                    | "dialogue-events.json"
                    | "evaluation-counters.json"
                    | "memory.sqlite"
                    | "memory.sqlite-shm"
                    | "memory.sqlite-wal"
                    | "memory.sqlite-journal"
            )
        )
    {
        return Err(bad(
            "socket path or its lock conflicts with profile storage",
        ));
    }
    Ok(())
}

/// Separate socket namespace lock prevents two profiles racing stale-socket cleanup.
pub fn lock_socket(path: &Path) -> io::Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(socket_lock_path(path))?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn staging_must_be_private_regular_and_independent_of_last_checkpoint() {
        let p = dir();
        let store = Store::open(&p).unwrap();
        let mut state = State::new("eva".into(), "boot".into(), "session".into());
        store.commit(&state).unwrap();
        let next = p.join("residence.next");
        fs::hard_link(p.join("residence.json"), &next).unwrap();
        state.revision += 1;
        assert!(store.commit(&state).is_err());
        assert_eq!(store.load().unwrap().unwrap().revision, state.revision - 1);
        fs::remove_file(&next).unwrap();
        let fifo = std::ffi::CString::new(next.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(store.commit(&state).is_err());
        fs::remove_file(&next).unwrap();
        fs::write(&next, [0; 4096]).unwrap();
        fs::set_permissions(&next, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(store.commit(&state).is_err());
        assert_eq!(fs::metadata(&next).unwrap().len(), 4096);
        fs::set_permissions(&next, fs::Permissions::from_mode(0o600)).unwrap();
        store.commit(&state).unwrap();
        assert_eq!(store.load().unwrap().unwrap().revision, state.revision);
        fs::remove_dir_all(p).unwrap();
    }
    fn dir() -> PathBuf {
        let p = std::env::temp_dir().join(format!("eva-store-{}", random_id().unwrap()));
        fs::create_dir(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        p
    }
    #[test]
    fn durable_identity_and_exclusive_profile() {
        let p = dir();
        {
            let store = Store::open(&p).unwrap();
            assert!(Store::open(&p).is_err());
            let s = State::new("eva".into(), "boot".into(), "session".into());
            store.commit(&s).unwrap();
            assert_eq!(store.load().unwrap().unwrap().companion_id, "eva");
        }
        assert!(Store::open(&p).is_ok());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn corrupt_journal_never_resets() {
        let p = dir();
        let store = Store::open(&p).unwrap();
        fs::write(p.join("residence.json"), b"{}").unwrap();
        fs::set_permissions(p.join("residence.json"), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(store.load().is_err());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn recovery_refuses_public_and_nonregular_residence_without_resetting() {
        let p = dir();
        let store = Store::open(&p).unwrap();
        let state = State::new("eva".into(), "boot".into(), "session".into());
        store.commit(&state).unwrap();
        let path = p.join("residence.json");
        let bytes = fs::read(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(store.load().is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::remove_file(&path).unwrap();
        let fifo = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(store.load().is_err());
        use std::os::unix::fs::FileTypeExt;
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_fifo());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn storage_failure_and_invariant_rejection() {
        let p = dir();
        let store = Store::open(&p).unwrap();
        let mut s = State::new("eva".into(), "boot".into(), "session".into());
        s.revoke_intent = true;
        assert!(store.commit(&s).is_err());
        s.revoke_intent = false;
        fs::create_dir(p.join("residence.next")).unwrap();
        assert!(store.commit(&s).is_err());
        assert!(!p.join("residence.json").exists());
        fs::remove_dir_all(p).unwrap();
    }
}
