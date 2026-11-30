//! Resolve a reference inside the coordinator. Errors carry no file paths,
//! command output, or credential material.
use companion_openai::{CredentialReference, Error};
use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::fd::{AsRawFd, BorrowedFd, FromRawFd},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

const MAX_CREDENTIAL: u64 = 4096;

pub fn resolve(reference: &CredentialReference, cancel: &AtomicBool) -> Result<String, Error> {
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    let bytes = match reference {
        CredentialReference::Env => std::env::var_os("EVA_COMPANION_OPENAI_API_KEY")
            .or_else(|| std::env::var_os("OPENAI_API_KEY"))
            .ok_or(Error::CredentialMissing)?
            .into_encoded_bytes(),
        CredentialReference::File { path } => private_file(path)?,
        CredentialReference::SecretService => secret_service(cancel)?,
        CredentialReference::Fd { fd } => sealed_memory_fd(*fd)?,
    };
    if bytes.len() as u64 > MAX_CREDENTIAL {
        return Err(Error::CredentialUnsafe);
    }
    let key = std::str::from_utf8(&bytes)
        .map_err(|_| Error::CredentialUnsafe)?
        .trim();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::CredentialUnsafe);
    }
    Ok(key.to_owned())
}

/// A launcher may hand off a key in a sealed anonymous memfd. No disk path,
/// argv or environment value contains the key. Positional reads allow several
/// bounded requests to use the same fd without sharing a mutable seek offset.
fn sealed_memory_fd(fd: i32) -> Result<Vec<u8>, Error> {
    if fd < 3 {
        return Err(Error::CredentialUnsafe);
    }
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(Error::CredentialMissing);
    }
    // The launcher explicitly inherited it into this process, but curl and
    // every subsequently exec'd program must never inherit the descriptor.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(Error::CredentialUnsafe);
    }
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if copy < 0 {
        return Err(Error::CredentialUnavailable);
    }
    let file = unsafe { std::fs::File::from_raw_fd(copy) };
    let meta = file.metadata().map_err(|_| Error::CredentialUnavailable)?;
    let needed = libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE;
    let seals = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GET_SEALS) };
    let target = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
        .map_err(|_| Error::CredentialUnsafe)?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o7777 != 0o600
        || meta.nlink() != 0
        || !(1..=MAX_CREDENTIAL).contains(&meta.len())
        || seals < 0
        || seals & needed != needed
        || !target
            .as_os_str()
            .as_encoded_bytes()
            .starts_with(b"/memfd:")
    {
        return Err(Error::CredentialUnsafe);
    }
    let mut bytes = vec![0; meta.len() as usize];
    file.read_exact_at(&mut bytes, 0)
        .map_err(|_| Error::CredentialUnavailable)?;
    Ok(bytes)
}

fn private_file(path: &Path) -> Result<Vec<u8>, Error> {
    let file = OpenOptions::new()
        .read(true)
        // Nonblocking also prevents opening an accidentally configured FIFO
        // from suspending the worker before it can reject the file type.
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| match (e.kind(), e.raw_os_error()) {
            (io::ErrorKind::NotFound, _) => Error::CredentialMissing,
            (_, Some(libc::ELOOP)) => Error::CredentialUnsafe,
            _ => Error::CredentialUnavailable,
        })?;
    let meta = file.metadata().map_err(|_| Error::CredentialUnavailable)?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o7777 != 0o600
        || !(1..=MAX_CREDENTIAL).contains(&meta.len())
    {
        return Err(Error::CredentialUnsafe);
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_CREDENTIAL + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::CredentialUnavailable)?;
    Ok(bytes)
}

pub fn nonblocking(fd: BorrowedFd<'_>) -> io::Result<()> {
    let fd = fd.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn secret_service(cancel: &AtomicBool) -> Result<Vec<u8>, Error> {
    use std::os::fd::AsFd;

    // This is the same item used by the existing JWM Eva credential setting.
    let system_tool = Path::new("/usr/bin/secret-tool");
    let program = if system_tool.is_file() {
        system_tool
    } else {
        Path::new("secret-tool")
    };
    let mut child = Command::new(program)
        .args(["lookup", "service", "jwm-eva", "provider", "openai"])
        .env_remove("EVA_COMPANION_OPENAI_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Error::CredentialUnavailable)?;
    let result = (|| {
        let mut output = child.stdout.take().ok_or(Error::CredentialUnavailable)?;
        nonblocking(output.as_fd()).map_err(|_| Error::CredentialUnavailable)?;
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 1024];
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut eof = false;
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(Error::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(Error::CredentialUnavailable);
            }
            if !eof {
                match output.read(&mut chunk) {
                    Ok(0) => eof = true,
                    Ok(n) => {
                        if bytes.len() + n > MAX_CREDENTIAL as usize {
                            return Err(Error::CredentialUnsafe);
                        }
                        bytes.extend_from_slice(&chunk[..n]);
                        continue;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return Err(Error::CredentialUnavailable),
                }
            }
            if eof {
                if let Some(status) = child.try_wait().map_err(|_| Error::CredentialUnavailable)? {
                    return if status.success() {
                        Ok(bytes)
                    } else {
                        Err(Error::CredentialUnavailable)
                    };
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{symlink, PermissionsExt},
    };

    #[test]
    fn resolves_only_bounded_owned_private_regular_files() {
        let dir = std::env::temp_dir().join(crate::storage::random_id().unwrap());
        fs::DirBuilder::new().create(&dir).unwrap();
        let key = dir.join("fixture");
        let link = dir.join("link");
        fs::write(&key, b"fixture-only\n").unwrap();
        symlink(&key, &link).unwrap();
        let cancel = AtomicBool::new(false);
        let read = |path| resolve(&CredentialReference::File { path }, &cancel);
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(read(key.clone()), Err(Error::CredentialUnsafe));
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(read(key.clone()).unwrap(), "fixture-only");
        assert_eq!(read(link), Err(Error::CredentialUnsafe));
        fs::write(&key, b"a\nb").unwrap();
        assert_eq!(read(key.clone()), Err(Error::CredentialUnsafe));
        fs::write(&key, vec![b'x'; MAX_CREDENTIAL as usize + 1]).unwrap();
        assert_eq!(read(key), Err(Error::CredentialUnsafe));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sealed_anonymous_credentials_are_repeatable_and_never_inherited_by_curl() {
        use std::io::Write;
        let raw =
            unsafe { libc::memfd_create(c"eva-credential-test".as_ptr(), libc::MFD_ALLOW_SEALING) };
        assert!(raw >= 3);
        let mut file = unsafe { std::fs::File::from_raw_fd(raw) };
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .unwrap();
        file.write_all(b"fixture-only-not-a-key").unwrap();
        let reference = CredentialReference::Fd { fd: raw };
        let cancel = AtomicBool::new(false);
        assert_eq!(resolve(&reference, &cancel), Err(Error::CredentialUnsafe));
        let needed =
            libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE;
        assert_eq!(unsafe { libc::fcntl(raw, libc::F_ADD_SEALS, needed) }, 0);
        assert_eq!(
            resolve(&reference, &cancel).unwrap(),
            "fixture-only-not-a-key"
        );
        assert_eq!(
            resolve(&reference, &cancel).unwrap(),
            "fixture-only-not-a-key"
        );
        assert_ne!(
            unsafe { libc::fcntl(raw, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        assert_eq!(
            resolve(&CredentialReference::Fd { fd: 0 }, &cancel),
            Err(Error::CredentialUnsafe)
        );
        drop(file);
        // Do not race another parallel test reusing the just-closed fd number.
        assert_eq!(
            resolve(&CredentialReference::Fd { fd: i32::MAX }, &cancel),
            Err(Error::CredentialMissing)
        );
    }
}
