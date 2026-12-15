use companion_core::State;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        io::AsRawFd,
        net::UnixDatagram,
    },
    path::{Path, PathBuf},
};
pub struct Store {
    dir: PathBuf,
    lock: File,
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
    // A trailing slash or "/." makes lstat traverse the final symlink.
    // Strip these lexically without following links or resolving "..".
    let m = fs::symlink_metadata(dir.components().as_path())?;
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o777 != 0o700 {
        return Err(bad(
            "expected an owned, non-symlink directory with mode 0700",
        ));
    }
    Ok(())
}

pub fn private_regular_file(m: &fs::Metadata) -> bool {
    m.is_file()
        && m.uid() == unsafe { libc::geteuid() }
        && m.mode() & 0o777 == 0o600
        && m.nlink() == 1
}

const INVALID_LOCK: &str = "lock must be an owned regular file with mode 0600 and no aliases";

/// A missing lock is created by the coordinator. Inspection alone must neither
/// create the file nor contend with an existing coordinator.
pub fn check_lock_path(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if private_regular_file(&m) => Ok(()),
        Ok(_) => Err(bad(INVALID_LOCK)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn verify_private_entry(path: &Path, held: &File) -> io::Result<()> {
    let opened = held.metadata()?;
    let named = fs::symlink_metadata(path)?;
    if !private_regular_file(&named) || (opened.dev(), opened.ino()) != (named.dev(), named.ino()) {
        return Err(bad("private file changed while held"));
    }
    Ok(())
}

fn exclusive_lock(path: &Path) -> io::Result<File> {
    // Avoid opening special files. Recheck the actual descriptor before
    // flock, since the name may change after the initial metadata check.
    check_lock_path(path)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if !private_regular_file(&lock.metadata()?) {
        return Err(bad(INVALID_LOCK));
    }
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    verify_private_entry(path, &lock)?;
    Ok(lock)
}

const MAX_JOURNAL: usize = 65536;

impl Store {
    pub fn open(dir: &Path) -> io::Result<Self> {
        if !dir.try_exists()? {
            fs::DirBuilder::new().mode(0o700).create(dir)?;
        }
        check_private_dir(dir)?;
        let lock = exclusive_lock(&dir.join("profile.lock"))?;
        Ok(Self {
            dir: dir.to_owned(),
            lock,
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
        // An unlinked lock may still be held while a new coordinator owns
        // its replacement. Check before staging and again after the disk wait.
        let lock_path = self.dir.join("profile.lock");
        verify_private_entry(&lock_path, &self.lock)?;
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
        if !private_regular_file(&f.metadata()?) {
            return Err(bad("unsafe residence staging file"));
        }
        f.set_len(0)?;
        f.write_all(&b)?;
        f.sync_all()?;
        verify_private_entry(&lock_path, &self.lock)?;
        verify_private_entry(&p, &f)?;
        fs::rename(p, self.dir.join("residence.json"))?;
        File::open(&self.dir)?.sync_all()
    }
}
pub fn socket_lock_path(socket: &Path) -> PathBuf {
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
                    | "plans-handoff.json"
                    | "plans-handoff.next"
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

/// Keep the namespace locked from stale-socket inspection through service.
pub fn prepare_socket(path: &Path) -> io::Result<File> {
    let f = exclusive_lock(&socket_lock_path(path))?;
    remove_stale_socket(path)?;
    Ok(f)
}

pub fn private_socket(m: &fs::Metadata) -> bool {
    m.file_type().is_socket()
        && m.uid() == unsafe { libc::geteuid() }
        && m.mode() & 0o777 == 0o600
        && m.nlink() == 1
}

fn remove_stale_socket(path: &Path) -> io::Result<()> {
    // Pin the inode through the identity recheck. O_PATH never opens a FIFO
    // for reading or follows the final symlink with O_NOFOLLOW.
    let entry = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(entry) => entry,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let before = entry.metadata()?;
    if !private_socket(&before) {
        return Err(bad(
            "expected an owned socket with mode 0600 and no aliases",
        ));
    }
    // Linux checks socket type before stream listen state or backlog. A
    // datagram probe returns EPROTOTYPE even for a bound but not-yet-listening
    // stream and never occupies a queue slot. Only a refused probe is stale.
    let probe = UnixDatagram::unbound()?;
    probe.set_nonblocking(true)?;
    // Probe the pinned inode, not a transient replacement at the same path.
    match probe.connect(format!("/proc/self/fd/{}", entry.as_raw_fd())) {
        Err(e) if e.raw_os_error() == Some(libc::ECONNREFUSED) => {}
        Err(e) if e.raw_os_error() != Some(libc::EPROTOTYPE) => return Err(e),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "socket already bound",
            ))
        }
    }
    let current = fs::symlink_metadata(path)?;
    if !private_socket(&current) || (before.dev(), before.ino()) != (current.dev(), current.ino()) {
        return Err(bad("socket changed during stale check"));
    }
    fs::remove_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{
        fs::{symlink, PermissionsExt},
        net::{UnixListener, UnixStream},
    };

    #[test]
    fn full_and_shutdown_listeners_stay_bound_then_stale_socket_recovers() {
        let p = dir();
        let path = p.join("eva.sock");
        let listener = UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let inode = fs::symlink_metadata(&path).unwrap().ino();
        // Linux permits one connection with backlog zero. A second blocking
        // stream connect would stall until the application accepts the first.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let client = UnixStream::connect(&path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let probe = path.clone();
        let worker = std::thread::spawn(move || tx.send(prepare_socket(&probe)));
        let result = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        worker.join().unwrap().unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AddrInUse);
        listener.accept().unwrap();
        drop(client);
        // A shutdown stream refuses ordinary connects but still owns the path.
        assert_eq!(
            unsafe { libc::shutdown(listener.as_raw_fd(), libc::SHUT_RD) },
            0
        );
        assert_eq!(
            prepare_socket(&path).unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        assert_eq!(fs::symlink_metadata(&path).unwrap().ino(), inode);
        drop(listener);
        let _lock = prepare_socket(&path).unwrap();
        let _replacement = UnixListener::bind(&path).unwrap();
        assert!(prepare_socket(&path).is_err());
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn cleanup_preserves_non_sockets_live_datagrams_and_ambiguous_entries() {
        let p = dir();
        let path = p.join("eva.sock");
        fs::write(&path, b"preserve me").unwrap();
        assert!(prepare_socket(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"preserve me");
        fs::remove_file(&path).unwrap();
        let endpoint = UnixDatagram::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(prepare_socket(&path).is_err());
        drop(endpoint);
        let alias = p.join("alias.sock");
        symlink(&path, &alias).unwrap();
        assert!(prepare_socket(&alias).is_err());
        assert!(alias.is_symlink());
        fs::remove_file(&alias).unwrap();
        fs::hard_link(&path, &alias).unwrap();
        assert!(prepare_socket(&path).is_err());
        fs::remove_file(&alias).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(prepare_socket(&path).is_err());
        assert!(path.exists());
        fs::remove_dir_all(p).unwrap();
    }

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
        for mode in [0o644, 0o200] {
            fs::set_permissions(&next, fs::Permissions::from_mode(mode)).unwrap();
            assert!(store.commit(&state).is_err());
            assert_eq!(fs::metadata(&next).unwrap().len(), 4096);
        }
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
    fn plan_handoff_names_are_reserved_only_in_the_profile() {
        let profile = dir();
        let other = dir();
        for name in ["plans-handoff.json", "plans-handoff.next"] {
            assert!(check_socket_namespace(&profile, &profile.join(name)).is_err());
            check_socket_namespace(&profile, &other.join(name)).unwrap();
        }
        check_socket_namespace(&profile, &profile.join("plans-handoff.sock")).unwrap();
        fs::remove_dir_all(profile).unwrap();
        fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn private_lock_keeps_existing_contents_and_is_exclusive_until_drop() {
        let p = dir();
        let path = p.join("profile.lock");
        check_lock_path(&path).unwrap();
        assert!(!path.exists());
        fs::write(&path, b"retained").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let lock = exclusive_lock(&path).unwrap();
        check_lock_path(&path).unwrap();
        assert_eq!(
            exclusive_lock(&path).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(lock);
        let _next = exclusive_lock(&path).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"retained");
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn replacing_profile_lock_fences_old_writer_before_staging() {
        let p = dir();
        let original = Store::open(&p).unwrap();
        let mut state = State::new("eva".into(), "boot".into(), "session".into());
        original.commit(&state).unwrap();
        fs::rename(p.join("profile.lock"), p.join("old.lock")).unwrap();
        let new_owner = Store::open(&p).unwrap();
        state.revision += 1;
        new_owner.commit(&state).unwrap();
        fs::write(p.join("residence.next"), b"preserve").unwrap();
        fs::set_permissions(p.join("residence.next"), fs::Permissions::from_mode(0o600)).unwrap();
        state.revision += 1;
        assert!(original.commit(&state).is_err());
        assert_eq!(fs::read(p.join("residence.next")).unwrap(), b"preserve");
        assert_eq!(
            new_owner.load().unwrap().unwrap().revision,
            state.revision - 1
        );
        fs::remove_dir_all(p).unwrap();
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
