//! A snapshot of local prerequisites. Never create a profile, acquire its
//! lock, connect to a peer, resolve credentials or initiate recovery.
use crate::{local_session, read_provider_config, socket_path, storage, SocketSource, Store};
use companion_core::Phase;
use companion_protocol::Presence;
use serde::Serialize;
use std::{
    ffi::OsString,
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
};

#[derive(Serialize)]
struct Report {
    schema: u8,
    socket_source: SocketSource,
    session: &'static str,
    profile: &'static str,
    journal: &'static str,
    phase: Option<Phase>,
    possible_body: Option<bool>,
    socket: &'static str,
    provider: &'static str,
    errors: Vec<&'static str>,
    notes: Vec<&'static str>,
}

fn inspect(dir: &Path) -> Report {
    let session = local_session().ok();
    let (socket, source) = socket_path(dir);
    let mut report = Report {
        schema: 1,
        socket_source: source,
        session: "local",
        profile: "private",
        journal: "unchecked",
        phase: None,
        possible_body: None,
        socket: "unchecked",
        provider: "unchecked",
        errors: Vec::new(),
        notes: Vec::new(),
    };
    if session.is_none() {
        report.session = "invalid";
        report
            .errors
            .push("Run in the selected local graphical session with XDG_SESSION_ID set.");
    }
    if let Err(e) = storage::check_private_dir(dir) {
        report.profile = if e.kind() == io::ErrorKind::NotFound {
            "missing"
        } else {
            "unsafe_or_inaccessible"
        };
        report
            .errors
            .push("Check the profile path, ownership and 0700 permissions. Avoid symlinks.");
        return report;
    }
    // A normal checkpoint may be moving into place while we inspect it.
    match fs::symlink_metadata(dir.join("residence.next")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Ok(m) if storage::safe_staging_file(&m) => {}
        _ => report.errors.push("Check residence.next. Staging requires a private, owned regular file with no other links."),
    }
    match Store::read_journal(dir) {
        Err(_) => {
            report.journal = "invalid_or_inaccessible";
            report.errors.push("Preserve residence.json. Check its ownership, 0600 permissions and recovery instructions.");
        }
        Ok(None) => {
            report.journal = "missing";
            report
                .notes
                .push("No checkpoint. This is expected only before the first successful start.");
        }
        Ok(Some(state)) => {
            report.journal = "valid";
            if session.is_some_and(|id| id != state.session_id) {
                report.session = "mismatch";
                report.errors.push(
                    "Use the bound session or trusted desktop migration. See docs/recovery.md.",
                );
            }
            if state.phase == Phase::RecoveryBlocked || state.revoke_intent {
                report.notes.push("Awaiting retirement evidence. Reconnect the original host. Never delete the checkpoint to force a grant.");
            }
            if state.locked || state.mode == Presence::Hidden {
                report
                    .notes
                    .push("Presence is suppressed by lock or hidden mode.");
            }
            if state.desktop_observed && !state.desktop_known {
                report
                    .notes
                    .push("Waiting for the trusted desktop observer.");
            }
            if state.compositor_only {
                report
                    .notes
                    .push("Compositor-only mode keeps native hosts anchor-only.");
            }
            report.phase = Some(state.phase);
            report.possible_body = Some(state.possible_body.is_some());
        }
    }
    report.provider = match read_provider_config(dir) {
        Err("provider_absent") => "offline",
        Ok(config) if config.validate().is_ok() => {
            if config.enabled {
                "configured"
            } else {
                "disabled"
            }
        }
        _ => {
            report.errors.push(
                "Check provider.json permissions and configuration. Credentials were not accessed.",
            );
            "invalid_or_inaccessible"
        }
    };
    if std::os::unix::net::SocketAddr::from_pathname(&socket).is_err() {
        report.socket = "invalid_path";
        report
            .errors
            .push("Choose a shorter Unix socket path in a private directory.");
        return report;
    }
    let parent = socket.parent().unwrap_or(Path::new(""));
    report.socket = match storage::check_private_dir(parent) {
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && report.socket_source == SocketSource::Runtime
                && parent.parent().is_some_and(Path::is_dir) =>
        {
            "missing"
        }
        Err(_) => {
            report
                .errors
                .push("Check the selected socket directory, ownership and 0700 permissions.");
            "invalid_parent"
        }
        Ok(()) if storage::check_socket_namespace(dir, &socket).is_err() => {
            report
                .errors
                .push("Choose a socket path distinct from its lock and the profile storage files.");
            "path_conflict"
        }
        Ok(()) => match fs::symlink_metadata(socket) {
            Ok(m)
                if m.file_type().is_socket()
                    && m.uid() == unsafe { libc::geteuid() }
                    && m.mode() & 0o077 == 0 =>
            {
                "private"
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => "missing",
            _ => {
                report
                    .errors
                    .push("Check the socket override. Expect an owned, private Unix socket.");
                "unsafe_or_inaccessible"
            }
        },
    };
    if report.socket == "missing" {
        report.notes.push(
            "No socket found. Check daemon startup and the socket selection in both processes.",
        );
    }
    report
}

pub fn run(mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let usage = || io::Error::other("usage: jcompaniond --doctor PRIVATE_PROFILE_DIRECTORY");
    let dir = arguments.next().ok_or_else(usage)?;
    if arguments.next().is_some() {
        return Err(usage());
    }
    let report = inspect(Path::new(&dir));
    println!("{}", serde_json::to_string_pretty(&report)?);
    if report.errors.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other("local checks failed"))
    }
}
