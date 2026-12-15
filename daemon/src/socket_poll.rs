//! Each peer remembers its own position in the last poll, independent of
//! HashMap iteration order. Rebuild the interests after processing each batch.
use std::{
    os::fd::{AsRawFd, RawFd},
    time::Duration,
};

pub struct Interest {
    // Borrowed from the peer's Framed transport for its entire lifetime.
    fd: RawFd,
    slot: Option<usize>,
}

impl Interest {
    pub fn new(stream: &impl AsRawFd) -> Self {
        Self {
            fd: stream.as_raw_fd(),
            slot: None,
        }
    }

    pub fn watch(&mut self, sockets: &mut Vec<libc::pollfd>, pending: bool) {
        self.slot = Some(sockets.len());
        sockets.push(libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN | if pending { libc::POLLOUT } else { 0 },
            revents: 0,
        });
    }

    pub fn readable(&self, sockets: &[libc::pollfd]) -> bool {
        // Newly accepted connections (including reused descriptors) have
        // never been polled. Also probe after an interrupted poll. HUP and
        // errors must go through Framed::read to drain any final full frame.
        self.slot
            .and_then(|slot| sockets.get(slot))
            .is_none_or(|entry| entry.fd != self.fd || entry.revents & !libc::POLLOUT != 0)
    }
}

/// A pending voice review is answered over a polled socket. Only the worker
/// channels require the 10 ms cadence. Round a positive remainder up to avoid
/// spinning for the last fraction of a millisecond before a voice timeout.
pub fn timeout_ms(
    next_in_ms: u64,
    worker_active: bool,
    voice_remaining: Option<Duration>,
) -> libc::c_int {
    let cap = if worker_active { 10 } else { 100 };
    Duration::from_millis(next_in_ms.min(cap))
        .min(voice_remaining.unwrap_or(Duration::MAX))
        .as_nanos()
        .div_ceil(1_000_000) as libc::c_int
}

#[cfg(test)]
mod tests {
    use super::*;
    use companion_client::Framed;
    use std::os::unix::net::UnixStream;

    #[test]
    fn voice_wait_only_shortens_poll_when_due_and_never_delays_other_work() {
        let later = Some(Duration::from_secs(5));
        assert_eq!(timeout_ms(100, false, later), 100);
        assert_eq!(timeout_ms(100, true, later), 10);
        assert_eq!(timeout_ms(2, true, later), 2);
        assert_eq!(timeout_ms(0, false, later), 0);
        assert_eq!(timeout_ms(100, false, Some(Duration::from_micros(1))), 1);
        assert_eq!(timeout_ms(100, true, Some(Duration::ZERO)), 0);
    }

    #[test]
    fn writable_and_quiet_peers_skip_reads_but_final_frame_then_eof_still_arrive() {
        let (quiet, _other) = UnixStream::pair().unwrap();
        let (receiver, sender) = UnixStream::pair().unwrap();
        let mut idle = Interest::new(&quiet);
        let mut active = Interest::new(&receiver);
        let mut receiver = Framed::new(receiver).unwrap();
        let mut sockets = vec![];
        assert!(active.readable(&sockets));
        idle.watch(&mut sockets, false);
        active.watch(&mut sockets, true);
        let poll = |fds: &mut Vec<libc::pollfd>| {
            assert_eq!(
                unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, 100) },
                1
            );
        };
        poll(&mut sockets);
        assert!(!idle.readable(&sockets));
        assert!(!active.readable(&sockets));

        let mut sender = Framed::new(sender).unwrap();
        sender.queue(&42).unwrap();
        sender.flush().unwrap();
        drop(sender);
        sockets.clear();
        active.watch(&mut sockets, false);
        idle.watch(&mut sockets, false);
        poll(&mut sockets);
        assert!(!idle.readable(&sockets));
        assert!(active.readable(&sockets));
        assert_eq!(receiver.read().unwrap(), [b"42"]);
        poll(&mut sockets);
        assert!(active.readable(&sockets));
        assert_eq!(
            receiver.read().unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        sockets.clear();
        assert!(idle.readable(&sockets));
    }
}
