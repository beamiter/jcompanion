//! Exit observation for the kernel process bound to an authenticated host socket.
use crate::terminal_losses::ProcessIdentity;
use std::{
    fs,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::Path,
};

pub(crate) struct ProcessProbe {
    pub identity: ProcessIdentity,
    pub application: Option<&'static str>,
    pidfd: OwnedFd,
}

pub(crate) struct ExitProof {
    pub signal: Option<u8>,
}

impl ProcessProbe {
    pub fn capture(socket: RawFd, pid: libc::pid_t, executable: &Path) -> Option<Self> {
        let owner = crate::x11_loss::Owner::observe(pid)?;
        let mut raw = -1;
        let mut length = std::mem::size_of_val(&raw) as libc::socklen_t;
        // The kernel returns a descriptor for the socket peer itself.
        let status = unsafe {
            libc::getsockopt(
                socket,
                libc::SOL_SOCKET,
                libc::SO_PEERPIDFD,
                (&mut raw as *mut libc::c_int).cast(),
                &mut length,
            )
        };
        if status != 0 || raw < 0 {
            return None;
        }
        let pidfd = unsafe { OwnedFd::from_raw_fd(raw) };
        if length as usize != std::mem::size_of_val(&raw) || pidfd_pid(&pidfd) != Some(owner.pid) {
            return None;
        }
        let probe = Self {
            identity: ProcessIdentity {
                pid: owner.pid,
                start_ticks: owner.start_ticks,
            },
            application: match executable.file_name().and_then(|name| name.to_str()) {
                Some("aether" | "tauri-terminal-lab") => Some("Aether"),
                Some("anvil") => Some("Anvil"),
                Some("ember") => Some("Ember"),
                Some("forge") => Some("Forge"),
                Some("frost") => Some("Frost"),
                _ => None,
            },
            pidfd,
        };
        probe.exit().is_none().then_some(probe)
    }

    pub fn exit(&self) -> Option<ExitProof> {
        let mut probe = libc::pollfd {
            fd: self.pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut probe, 1, 0) };
        (ready == 1 && probe.revents & (libc::POLLIN | libc::POLLHUP) != 0).then(|| ExitProof {
            signal: self.exit_signal(),
        })
    }

    fn exit_signal(&self) -> Option<u8> {
        let pid = self.identity.pid;
        // fdinfo identifies the original process while its /proc record is
        // available. Once reaped, Linux reports a negative Pid.
        if pidfd_pid(&self.pidfd) != Some(pid) {
            return None;
        }
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let signal = zombie_signal(&stat, self.identity.start_ticks)?;
        (pidfd_pid(&self.pidfd) == Some(pid)).then_some(signal)
    }
}

fn pidfd_pid(fd: &OwnedFd) -> Option<u32> {
    fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd()))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("Pid:"))?
        .trim()
        .parse()
        .ok()
}

fn zombie_signal(stat: &str, start_ticks: u64) -> Option<u8> {
    let mut fields = stat.rsplit_once(") ")?.1.split_whitespace();
    let state = fields.clone().next()?;
    let started = fields.clone().nth(19)?.parse::<u64>().ok()?;
    if state != "Z" || started != start_ticks {
        return None;
    }
    // Linux's field 52 contains a wait status for the exited task.
    let status = fields.nth(49)?.parse::<i32>().ok()?;
    if !libc::WIFSIGNALED(status) {
        return None;
    }
    u8::try_from(libc::WTERMSIG(status))
        .ok()
        .filter(|signal| (1..=64).contains(signal))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(state: &str, started: &str, exit: &str) -> String {
        let mut fields = ["0"; 50];
        fields[0] = state;
        fields[19] = started;
        fields[49] = exit;
        format!("20 (terminal (fixture)) {}", fields.join(" "))
    }

    #[test]
    fn wait_status_classifies_a_signal_only_for_the_captured_zombie() {
        assert_eq!(zombie_signal(&stat("Z", "35", "9"), 35), Some(9));
        assert_eq!(zombie_signal(&stat("Z", "35", "139"), 35), Some(11));
        assert_eq!(zombie_signal(&stat("Z", "35", "35584"), 35), None);
        assert_eq!(zombie_signal(&stat("S", "35", "9"), 35), None);
        assert_eq!(zombie_signal(&stat("Z", "36", "9"), 35), None);
    }
}
