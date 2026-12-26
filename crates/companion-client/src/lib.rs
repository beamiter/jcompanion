//! Unix IPC only: no network, model, audio, or autonomous fallback body.
pub mod plan_reports;
pub mod plan_selection;
pub mod plans;
use companion_protocol::*;
use std::{
    collections::VecDeque,
    io::{self, IoSlice, Read, Write},
    os::fd::{AsRawFd, BorrowedFd},
    os::unix::net::UnixStream,
    path::Path,
    time::Instant,
};

/// Render reviewed data as JSON while escaping Unicode terminal controls.
pub fn terminal_safe_json(value: &serde_json::Value) -> String {
    let text = serde_json::to_string_pretty(value).expect("serializable review value");
    // serde_json already escapes ASCII controls except for formatting
    // newlines. Copy runs of ordinary text only if an escape is needed.
    let mut output = String::new();
    let mut start = 0;
    for (at, character) in text.char_indices() {
        if matches!(character, ' '..='~' | '\n')
            || !character.escape_debug().take(3).eq("\\u{".chars())
        {
            continue;
        }
        use std::fmt::Write;
        if start == 0 {
            output.reserve(text.len());
        }
        output.push_str(&text[start..at]);
        let mut units = [0; 2];
        for unit in character.encode_utf16(&mut units) {
            write!(&mut output, "\\u{unit:04x}").expect("string write");
        }
        start = at + character.len_utf8();
    }
    if start == 0 {
        return text;
    }
    output.push_str(&text[start..]);
    output
}

// A blocking connect can wait indefinitely when the daemon's listen queue
// fills. Linux AF_UNIX returns EAGAIN here so callers can retry a fresh socket.
fn connect_nonblocking(path: &Path) -> io::Result<UnixStream> {
    use std::os::{fd::FromRawFd, unix::ffi::OsStrExt};
    let bytes = path.as_os_str().as_bytes();
    // sockaddr_un is an integer and a byte array. Leave a terminating NUL.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.contains(&0) || bytes.len() >= addr.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid_socket_path",
        ));
    }
    addr.sun_family = libc::AF_UNIX as _;
    for (dst, &src) in addr.sun_path.iter_mut().zip(bytes) {
        *dst = src as libc::c_char;
    }
    let len = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
    let flags = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
    let fd = unsafe { libc::socket(libc::AF_UNIX, flags, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // Take sole ownership immediately so every error path closes the fd.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    // The address and socket stay live and len includes the terminator.
    if unsafe { libc::connect(fd, (&raw const addr).cast(), len as libc::socklen_t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stream)
}

fn connect_checked(path: &Path) -> io::Result<UnixStream> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let parent = path.parent().ok_or_else(|| invalid("socket_parent"))?;
    let m = std::fs::symlink_metadata(parent)?;
    if !m.is_dir()
        || m.file_type().is_symlink()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
    {
        return Err(invalid("unsafe_socket_directory"));
    }
    let m = std::fs::symlink_metadata(path)?;
    if !m.file_type().is_socket() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0
    {
        return Err(invalid("unsafe_socket"));
    }
    let stream = connect_nonblocking(path)?;
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut _,
            &mut len,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if cred.uid != unsafe { libc::geteuid() } {
        return Err(invalid("wrong_server_uid"));
    }
    Ok(stream)
}
const QUEUE_LIMIT: usize = 128;
const READ_FRAME_LIMIT: usize = 200;
const WRITE_BATCH: usize = 16;
const HEADER: usize = size_of::<u32>();
fn invalid(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}

// Stop the serializer at the byte limit, even for a stream of small values
// or strings whose JSON escapes expand far beyond the original input.
struct FrameWriter<'a>(&'a mut Vec<u8>);
impl Write for FrameWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > HEADER + MAX_FRAME - self.0.len() {
            return Err(invalid("frame_limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Framed {
    stream: UnixStream,
    input: Vec<u8>,
    output: VecDeque<Vec<u8>>,
    offset: usize,
}
impl Framed {
    pub fn new(stream: UnixStream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            input: Vec::new(),
            output: VecDeque::new(),
            offset: 0,
        })
    }
    pub fn queue<T: serde::Serialize>(&mut self, value: &T) -> io::Result<()> {
        if self.output.len() >= QUEUE_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "control backpressure; retry without changing event ID",
            ));
        }
        // Serialize directly into the queued buffer, leaving room for the wire length.
        let mut frame = Vec::with_capacity(HEADER + 128);
        frame.resize(HEADER, 0);
        serde_json::to_writer(FrameWriter(&mut frame), value).map_err(|error| {
            // The only I/O error from FrameWriter is an oversized payload.
            invalid(if error.is_io() {
                "frame_limit"
            } else {
                "encode"
            })
        })?;
        let len = frame.len() - HEADER;
        frame[..HEADER].copy_from_slice(&(len as u32).to_be_bytes());
        self.output.push_back(frame);
        Ok(())
    }
    pub fn flush(&mut self) -> io::Result<()> {
        Self::flush_to(&mut self.stream, &mut self.output, &mut self.offset)
    }

    fn flush_to(
        writer: &mut impl Write,
        output: &mut VecDeque<Vec<u8>>,
        offset: &mut usize,
    ) -> io::Result<()> {
        while let Some(first) = output.front() {
            let tail = &first[*offset..];
            let result = if output.len() == 1 {
                writer.write(tail)
            } else {
                // Borrow the encoded frames in order, even across the deque's wrap.
                let mut parts = [IoSlice::new(&[]); WRITE_BATCH];
                let count = output.len().min(WRITE_BATCH);
                parts[0] = IoSlice::new(tail);
                for (part, frame) in parts[1..count].iter_mut().zip(output.iter().skip(1)) {
                    *part = IoSlice::new(frame);
                }
                writer.write_vectored(&parts[..count])
            };
            match result {
                Ok(0) => return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed")),
                Ok(n) => *offset += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
            // One short write may finish several frames and split the next
            // header or body. Only the first remaining frame owns the offset.
            while let Some(frame) = output.front() {
                if *offset < frame.len() {
                    break;
                }
                *offset -= frame.len();
                output.pop_front();
            }
        }
        Ok(())
    }

    pub fn read(&mut self) -> io::Result<Vec<Vec<u8>>> {
        let mut frames = Vec::new();
        let mut b = [0; 8192];
        for _ in 0..16 {
            match self.stream.read(&mut b) {
                Ok(0) => {
                    // Deliver complete frames before reporting the following EOF.
                    // A final exact retirement proof must not disappear merely
                    // because the peer closed its write side in the same read.
                    if !frames.is_empty() {
                        return Ok(frames);
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "daemon/host disconnected; hide body",
                    ));
                }
                Ok(n) => self.read_chunk(&b[..n], &mut frames)?,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(frames)
    }

    fn read_chunk(&mut self, bytes: &[u8], frames: &mut Vec<Vec<u8>>) -> io::Result<()> {
        // Parse complete bursts directly from the read buffer. Only join chunks
        // when a header or payload straddled the previous read.
        let buffered = !self.input.is_empty();
        let mut rest = if buffered {
            self.input.extend_from_slice(bytes);
            self.input.as_slice()
        } else {
            bytes
        };
        while let Some((header, payload)) = rest.split_first_chunk::<HEADER>() {
            let len = u32::from_be_bytes(*header) as usize;
            if !(1..=MAX_FRAME).contains(&len) {
                return Err(invalid("frame_limit"));
            }
            let Some((body, tail)) = payload.split_at_checked(len) else {
                break;
            };
            if frames.len() >= READ_FRAME_LIMIT {
                return Err(invalid("rate_limit"));
            }
            frames.push(body.to_vec());
            rest = tail;
        }
        // Move the unfinished tail at most once per read, never once per frame.
        let remaining = rest.len();
        if buffered {
            let consumed = self.input.len() - remaining;
            self.input.drain(..consumed);
        } else {
            self.input
                .extend_from_slice(&bytes[bytes.len() - remaining..]);
        }
        Ok(())
    }
    pub fn pending(&self) -> usize {
        self.output.len()
    }
}
pub struct Client {
    pending_control: VecDeque<Request>,
    pending_geometry: Option<Request>,
    pending_focus: Option<Request>,
    io: Framed,
    host: Host,
    session: String,
    boot: String,
    seq: u64,
    connected: bool,
}
impl Client {
    pub fn connect(
        path: impl AsRef<Path>,
        session: impl Into<String>,
        host: Host,
    ) -> io::Result<Self> {
        let mut c = Self {
            pending_control: VecDeque::new(),
            pending_geometry: None,
            pending_focus: None,
            io: Framed::new(connect_checked(path.as_ref())?)?,
            host: host.clone(),
            session: session.into(),
            boot: String::new(),
            seq: 0,
            connected: true,
        };
        c.send(Request::Hello { host })?;
        Ok(c)
    }
    pub fn connect_compositor(
        path: impl AsRef<Path>,
        session: impl Into<String>,
        host: Host,
    ) -> io::Result<Self> {
        let mut c = Self {
            pending_control: VecDeque::new(),
            pending_geometry: None,
            pending_focus: None,
            io: Framed::new(connect_checked(path.as_ref())?)?,
            host: host.clone(),
            session: session.into(),
            boot: String::new(),
            seq: 0,
            connected: true,
        };
        c.send(Request::CompositorHello { host })?;
        Ok(c)
    }
    /// Explicit feature negotiation; legacy callers continue to use `connect`.
    pub fn connect_with_features(
        path: impl AsRef<Path>,
        session: impl Into<String>,
        host: Host,
        features: Vec<HostFeature>,
    ) -> io::Result<Self> {
        let mut client = Self {
            pending_control: VecDeque::new(),
            pending_geometry: None,
            pending_focus: None,
            io: Framed::new(connect_checked(path.as_ref())?)?,
            host: host.clone(),
            session: session.into(),
            boot: String::new(),
            seq: 0,
            connected: true,
        };
        client.send(Request::HelloWithFeatures { host, features })?;
        Ok(client)
    }
    /// Connect a same-UID operator with plan review/retirement authority only.
    pub fn connect_operator(
        path: impl AsRef<Path>,
        session: impl Into<String>,
        source_id: String,
    ) -> io::Result<Self> {
        let mut client = Self {
            pending_control: VecDeque::new(),
            pending_geometry: None,
            pending_focus: None,
            io: Framed::new(connect_checked(path.as_ref())?)?,
            host: Host {
                id: source_id,
                incarnation: 1,
                surface_id: "operator".into(),
                retirement: RetirementCapability::None,
            },
            session: session.into(),
            boot: String::new(),
            seq: 0,
            connected: true,
        };
        client.send(Request::OperatorHello)?;
        Ok(client)
    }
    pub fn connect_desktop(
        path: impl AsRef<Path>,
        session: impl Into<String>,
        source_id: String,
    ) -> io::Result<Self> {
        let mut c = Self {
            pending_control: VecDeque::new(),
            pending_geometry: None,
            pending_focus: None,
            io: Framed::new(connect_checked(path.as_ref())?)?,
            host: Host {
                id: source_id,
                incarnation: 1,
                surface_id: "desktop-observer".into(),
                retirement: RetirementCapability::None,
            },
            session: session.into(),
            boot: String::new(),
            seq: 0,
            connected: true,
        };
        c.send(Request::DesktopHello)?;
        Ok(c)
    }
    pub fn connect_eva(
        path: impl AsRef<Path>,
        session: impl Into<String>,
        source_id: String,
    ) -> io::Result<Self> {
        let mut c = Self {
            pending_control: VecDeque::new(),
            pending_geometry: None,
            pending_focus: None,
            io: Framed::new(connect_checked(path.as_ref())?)?,
            host: Host {
                id: source_id,
                incarnation: 1,
                surface_id: "audio".into(),
                retirement: RetirementCapability::None,
            },
            session: session.into(),
            boot: String::new(),
            seq: 0,
            connected: true,
        };
        c.send(Request::EvaHello)?;
        Ok(c)
    }
    pub fn send(&mut self, body: Request) -> io::Result<()> {
        if self.boot.is_empty()
            && !matches!(
                body,
                Request::Hello { .. }
                    | Request::HelloWithFeatures { .. }
                    | Request::DesktopHello
                    | Request::EvaHello
                    | Request::OperatorHello
                    | Request::CompositorHello { .. }
                    | Request::Geometry { .. }
                    | Request::Focus { .. }
            )
        {
            if self.pending_control.len() >= QUEUE_LIMIT {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "handshake backpressure",
                ));
            }
            self.pending_control.push_back(body);
            return Ok(());
        }
        match body {
            Request::Geometry { .. } => {
                self.pending_geometry = Some(body);
                Ok(())
            }
            Request::Focus { .. } => {
                self.pending_focus = Some(body);
                Ok(())
            }
            _ => {
                // A new control cannot overtake one accepted before the handshake.
                self.queue_pending()?;
                self.queue_request(body)?;
                self.io.flush()
            }
        }
    }
    fn queue_pending(&mut self) -> io::Result<()> {
        if self.boot.is_empty() {
            return Ok(());
        }
        if let Some(r) = self.pending_geometry.clone() {
            self.queue_request(r)?;
            self.pending_geometry = None;
        }
        if let Some(r) = self.pending_focus.clone() {
            self.queue_request(r)?;
            self.pending_focus = None;
        }
        while let Some(r) = self.pending_control.front().cloned() {
            self.queue_request(r)?;
            self.pending_control.pop_front();
        }
        Ok(())
    }
    fn queue_request(&mut self, body: Request) -> io::Result<()> {
        if !self.connected {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "disconnected"));
        }
        if self.io.pending() == QUEUE_LIMIT {
            self.io.flush()?;
        }
        let seq = self
            .seq
            .checked_add(1)
            .ok_or_else(|| invalid("sequence_exhausted"))?;
        let e = Envelope {
            protocol_version: VERSION,
            event_id: format!("{}-{}-{}", self.host.id, self.host.incarnation, seq),
            source_id: self.host.id.clone(),
            source_seq: seq,
            boot_id: self.boot.clone(),
            session_id: self.session.clone(),
            body,
        };
        self.io.queue(&e)?;
        self.seq = seq;
        Ok(())
    }
    fn flush_ready(&mut self) -> io::Result<()> {
        match self.queue_pending() {
            Ok(()) => self.io.flush(),
            // A full queue has already attempted a flush. Its unsent requests
            // stay pending until POLLOUT. Keep draining replies in the meantime.
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(e) => Err(e),
        }
    }
    pub fn poll(&mut self) -> io::Result<Vec<Reply>> {
        let result = (|| {
            self.flush_ready()?;
            let awaiting_boot = self.boot.is_empty();
            let mut out = vec![];
            for b in self.io.read()? {
                let r: Reply = serde_json::from_slice(&b).map_err(|_| invalid("invalid_reply"))?;
                if let Reply::Accepted {
                    boot_id,
                    session_id,
                    ..
                }
                | Reply::HostAccepted {
                    boot_id,
                    session_id,
                    ..
                }
                | Reply::OperatorAccepted {
                    boot_id,
                    session_id,
                } = &r
                {
                    if *session_id != self.session {
                        return Err(invalid("wrong_session"));
                    }
                    self.boot = boot_id.clone();
                }
                out.push(r)
            }
            if awaiting_boot && !self.boot.is_empty() {
                self.flush_ready()?;
            }
            Ok(out)
        })();
        if result.is_err() {
            self.connected = false
        }
        result
    }
    pub fn boot_id(&self) -> &str {
        &self.boot
    }
    pub fn connected(&self) -> bool {
        self.connected
    }

    /// Poll until at least one complete reply arrives or the deadline expires.
    /// A timeout returns an empty batch and keeps partial frames and the
    /// connection intact. This is for blocking operator commands. Renderers
    /// should keep using the nonblocking `poll` and their own wake sources.
    pub fn poll_until(&mut self, deadline: Instant) -> io::Result<Vec<Reply>> {
        while Instant::now() < deadline {
            let batch = self.poll()?;
            if !batch.is_empty() {
                return Ok(batch);
            }
            self.wait_ready(None, Some(deadline))?;
        }
        Ok(Vec::new())
    }

    /// Wait for coordinator input, blocked output, or the host's control wake.
    /// A closed socket also wakes the caller so `poll` can drain a final receipt
    /// before reporting EOF. No IPC envelope is read by this wait.
    pub fn wait_for_activity(&self, control: BorrowedFd<'_>) -> io::Result<()> {
        self.wait_ready(Some(control), None)
    }

    fn wait_ready(
        &self,
        control: Option<BorrowedFd<'_>>,
        deadline: Option<Instant>,
    ) -> io::Result<()> {
        let mut fds = [
            libc::pollfd {
                fd: self.io.stream.as_raw_fd(),
                events: libc::POLLIN
                    | if self.io.pending() > 0 {
                        libc::POLLOUT
                    } else {
                        0
                    },
                revents: 0,
            },
            libc::pollfd {
                fd: control.map_or(-1, |fd| fd.as_raw_fd()),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        loop {
            // Recompute after interruptions. Round a positive remainder up
            // so the last fraction of a millisecond cannot busy-loop.
            let timeout = match deadline {
                None => -1,
                Some(end) => {
                    let remaining = end.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Ok(());
                    }
                    remaining
                        .as_nanos()
                        .div_ceil(1_000_000)
                        .min(libc::c_int::MAX as u128) as libc::c_int
                }
            };
            // Both descriptors stay borrowed. poll ignores the absent control
            // fd (-1). Framed I/O drains final receipts on HUP/ERR.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) } >= 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_output_preserves_json_and_escapes_adjacent_controls() {
        let ordinary = serde_json::json!({"中文": "space \n \t \" \\ \u{1b} 🐈"});
        assert_eq!(
            terminal_safe_json(&ordinary),
            serde_json::to_string_pretty(&ordinary).unwrap()
        );
        let value = serde_json::json!({"\u{7f}\u{9b}": "中\u{202e}\u{e0001}\\u{202e}👍"});
        let output = terminal_safe_json(&value);
        assert!(output.contains(r"\u007f\u009b"));
        assert!(output.contains(r"中\u202e\udb40\udc01\\u{202e}👍"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&output).unwrap(),
            value
        );
    }

    #[test]
    fn full_listener_returns_would_block_then_accepts_a_fresh_connection() {
        use std::fs::{self, DirBuilder, Permissions};
        use std::os::unix::{
            fs::{DirBuilderExt, PermissionsExt},
            net::UnixListener,
        };
        let dir = std::env::temp_dir().join(format!("eva-client-{}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let path = dir.join("伴侣.sock");
        let listener = UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        // With backlog zero Linux permits one connection to wait for accept.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let _first = connect_checked(&path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let probe = path.clone();
        let worker = std::thread::spawn(move || tx.send(connect_checked(&probe)));
        let result = rx.recv_timeout(std::time::Duration::from_secs(2));
        listener.accept().unwrap();
        worker.join().unwrap().unwrap();
        assert_eq!(
            result.unwrap().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let mut client = connect_checked(&path).unwrap();
        let (_peer, _) = listener.accept().unwrap();
        assert_eq!(
            client.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn backpressure_preserves_control() {
        let (a, _b) = UnixStream::pair().unwrap();
        let mut f = Framed::new(a).unwrap();
        for _ in 0..QUEUE_LIMIT {
            f.queue(&Reply::Ack).unwrap()
        }
        assert_eq!(
            f.queue(&Reply::Ack).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(f.pending(), QUEUE_LIMIT);
    }

    // Force a short write at an exact byte without depending on socket buffer sizes.
    struct LimitedWriter<'a> {
        buffer: &'a mut [u8],
        calls: Vec<usize>,
    }
    impl Write for LimitedWriter<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.buffer.is_empty() {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            self.calls.push(1);
            self.buffer.write(bytes)
        }
        fn write_vectored(&mut self, parts: &[IoSlice<'_>]) -> io::Result<usize> {
            assert!((2..=WRITE_BATCH).contains(&parts.len()));
            if self.buffer.is_empty() {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            self.calls.push(parts.len());
            self.buffer.write_vectored(parts)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn short_writes_resume_at_every_header_and_payload_byte() {
        let (a, _b) = UnixStream::pair().unwrap();
        let mut framed = Framed::new(a).unwrap();
        for value in ["a", "你好", "final"] {
            framed.queue(&value).unwrap();
        }
        let mut expected = Vec::new();
        let mut ends = vec![0];
        for frame in &framed.output {
            expected.extend_from_slice(frame);
            ends.push(expected.len());
        }
        for split in 0..=expected.len() {
            let mut output = framed.output.clone();
            let mut offset = 0;
            let mut bytes = vec![0; expected.len()];
            let (start, rest) = bytes.split_at_mut(split);
            let mut writer = LimitedWriter {
                buffer: start,
                calls: vec![],
            };
            Framed::flush_to(&mut writer, &mut output, &mut offset).unwrap();
            assert!(writer.buffer.is_empty());
            let sent = ends.partition_point(|&end| end <= split) - 1;
            assert_eq!(output.len(), framed.pending() - sent);
            assert_eq!(offset, split - ends[sent]);
            writer.buffer = rest;
            Framed::flush_to(&mut writer, &mut output, &mut offset).unwrap();
            assert!(output.is_empty());
            assert_eq!(offset, 0);
            assert_eq!(bytes, expected, "split at {split}");
        }
    }

    #[test]
    fn bounded_writes_preserve_wrapped_queue_order_and_single_frame_fast_path() {
        let (a, _b) = UnixStream::pair().unwrap();
        let mut framed = Framed::new(a).unwrap();
        framed.output.reserve(QUEUE_LIMIT);
        for i in 0..QUEUE_LIMIT {
            framed.queue(&i).unwrap();
        }
        framed.output.drain(..13);
        for i in QUEUE_LIMIT..QUEUE_LIMIT + 13 {
            framed.queue(&i).unwrap();
        }
        let expected = framed.output.iter().flatten().copied().collect::<Vec<_>>();
        let mut bytes = vec![0; expected.len()];
        let mut writer = LimitedWriter {
            buffer: &mut bytes,
            calls: vec![],
        };
        Framed::flush_to(&mut writer, &mut framed.output, &mut framed.offset).unwrap();
        assert_eq!(writer.calls, vec![WRITE_BATCH; QUEUE_LIMIT / WRITE_BATCH]);
        assert_eq!(framed.pending(), 0);
        assert_eq!(bytes, expected);
        framed.queue(&Reply::Ack).unwrap();
        let mut writer = LimitedWriter {
            buffer: &mut bytes,
            calls: vec![],
        };
        Framed::flush_to(&mut writer, &mut framed.output, &mut framed.offset).unwrap();
        assert_eq!(writer.calls, [1]);
    }

    #[test]
    fn failed_batch_keeps_unsent_frames_on_the_failed_connection() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut failed = Framed::new(a).unwrap();
        failed.queue(&1).unwrap();
        failed.queue(&2).unwrap();
        drop(b);
        assert_eq!(
            failed.flush().unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(failed.pending(), 2);

        let (a, b) = UnixStream::pair().unwrap();
        let mut fresh = Framed::new(a).unwrap();
        fresh.queue(&3).unwrap();
        fresh.queue(&4).unwrap();
        fresh.flush().unwrap();
        assert_eq!(Framed::new(b).unwrap().read().unwrap(), [b"3", b"4"]);
    }

    #[test]
    fn bursts_decode_in_order_at_every_header_and_body_split() {
        let (a, _b) = UnixStream::pair().unwrap();
        let mut framed = Framed::new(a).unwrap();
        let expected: &[&[u8]] = &[b"1", r#""你好""#.as_bytes(), br#"{"ok":true}"#, b"4"];
        let mut wire = Vec::new();
        for body in expected {
            wire.extend_from_slice(&(body.len() as u32).to_be_bytes());
            wire.extend_from_slice(body);
        }
        // Include a complete burst, byte-at-a-time reads, and a partial frame
        // followed by several complete frames and another partial tail.
        for width in (1..=wire.len()).rev() {
            let mut frames = Vec::new();
            for chunk in wire.chunks(width) {
                framed.read_chunk(chunk, &mut frames).unwrap();
            }
            assert_eq!(frames, expected, "chunk width {width}");
            assert!(framed.input.is_empty());
            if width == wire.len() {
                assert_eq!(framed.input.capacity(), 0);
            }
        }
    }

    #[test]
    fn frame_limits_apply_across_reads_and_reject_a_whole_oversized_burst() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let mut framed = Framed::new(a).unwrap();
        let single = [0, 0, 0, 1, b'0'];
        let burst = single.repeat(READ_FRAME_LIMIT);
        b.write_all(&burst).unwrap();
        assert_eq!(framed.read().unwrap().len(), READ_FRAME_LIMIT);
        let mut frames = Vec::new();
        framed.read_chunk(&burst, &mut frames).unwrap();
        framed.read_chunk(&single[..3], &mut frames).unwrap();
        let error = framed.read_chunk(&single[3..], &mut frames).unwrap_err();
        assert_eq!(error.to_string(), "rate_limit");
        for len in [0, MAX_FRAME as u32 + 1] {
            let (a, _b) = UnixStream::pair().unwrap();
            let mut framed = Framed::new(a).unwrap();
            let mut frames = Vec::new();
            let header = len.to_be_bytes();
            framed.read_chunk(&header[..2], &mut frames).unwrap();
            let error = framed.read_chunk(&header[2..], &mut frames).unwrap_err();
            assert_eq!(error.to_string(), "frame_limit");
        }
    }

    #[test]
    fn queued_wire_length_counts_encoded_bytes_and_excludes_header() {
        let (a, _b) = UnixStream::pair().unwrap();
        let mut framed = Framed::new(a).unwrap();
        let value = "猫".repeat((MAX_FRAME - 2) / 3) + &"x".repeat((MAX_FRAME - 2) % 3);
        framed.queue(&value).unwrap();
        let wire = framed.output.front().unwrap();
        assert_eq!(&wire[..HEADER], &(MAX_FRAME as u32).to_be_bytes());
        assert_eq!(&wire[HEADER..], serde_json::to_vec(&value).unwrap());
        assert_eq!(
            framed.queue(&(value + "x")).unwrap_err().to_string(),
            "frame_limit"
        );
        assert_eq!(framed.pending(), 1);
    }

    #[test]
    fn oversized_sequences_stop_encoding_when_the_frame_is_full() {
        struct LongSequence(std::cell::Cell<usize>);
        impl serde::Serialize for LongSequence {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_seq((0..MAX_FRAME).inspect(|_| self.0.set(self.0.get() + 1)))
            }
        }
        let (a, _b) = UnixStream::pair().unwrap();
        let mut framed = Framed::new(a).unwrap();
        let value = LongSequence(std::cell::Cell::new(0));
        assert_eq!(framed.queue(&value).unwrap_err().to_string(), "frame_limit");
        assert!(value.0.get() < MAX_FRAME / 2);
        assert_eq!(framed.pending(), 0);
    }
    #[test]
    fn framed_roundtrip() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut a = Framed::new(a).unwrap();
        let mut b = Framed::new(b).unwrap();
        a.queue(&Reply::Ack).unwrap();
        a.flush().unwrap();
        assert_eq!(b.read().unwrap().len(), 1);
    }
}
#[cfg(test)]
mod handshake_tests {
    use super::*;

    fn start_handshake() -> (Client, Framed) {
        let (a, b) = UnixStream::pair().unwrap();
        let mut c = Client {
            pending_control: VecDeque::new(),
            pending_geometry: None,
            pending_focus: None,
            io: Framed::new(a).unwrap(),
            host: Host {
                id: "h".into(),
                incarnation: 1,
                surface_id: "s".into(),
                retirement: RetirementCapability::NativePresented,
            },
            session: "session".into(),
            boot: String::new(),
            seq: 0,
            connected: true,
        };
        let mut server = Framed::new(b).unwrap();
        c.send(Request::Hello {
            host: c.host.clone(),
        })
        .unwrap();
        assert_eq!(server.read().unwrap().len(), 1);
        server
            .queue(&Reply::Accepted {
                boot_id: "boot".into(),
                companion_id: "eva".into(),
                session_id: "session".into(),
            })
            .unwrap();
        (c, server)
    }

    #[test]
    fn timed_poll_retains_partial_reply_and_drains_final_receipt_before_eof() {
        use std::time::Duration;
        let (mut client, mut server) = start_handshake();
        server.flush().unwrap();
        let later = || Instant::now() + Duration::from_secs(2);
        // An already expired deadline consumes nothing.
        assert!(client.poll_until(Instant::now()).unwrap().is_empty());
        assert!(matches!(
            client.poll_until(later()).unwrap().as_slice(),
            [Reply::Accepted { .. }]
        ));
        let bytes = serde_json::to_vec(&Reply::Ack).unwrap();
        server
            .stream
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .unwrap();
        server.stream.write_all(&bytes[..1]).unwrap();
        let end = Instant::now() + Duration::from_millis(10);
        assert!(client.poll_until(end).unwrap().is_empty());
        assert!(Instant::now() >= end && client.connected());
        server.stream.write_all(&bytes[1..]).unwrap();
        server.stream.shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(client.poll_until(later()).unwrap(), [Reply::Ack]);
        assert_eq!(
            client.poll_until(later()).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(!client.connected());
    }

    fn saturate_send_buffer(client: &mut Client) -> usize {
        let mut padding = 0;
        loop {
            match client.io.stream.write(&[0; 8192]) {
                Ok(0) => panic!("closed socket"),
                Ok(n) => padding += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return padding,
                Err(e) => panic!("{e}"),
            }
        }
    }

    #[test]
    fn timed_poll_flushes_queued_request_when_socket_becomes_writable() {
        use std::time::Duration;
        let (mut client, mut server) = start_handshake();
        server.flush().unwrap();
        client.poll().unwrap();
        let padding = saturate_send_buffer(&mut client);
        client.send(Request::Resync).unwrap();
        assert_eq!(client.io.pending(), 1);
        let reader = std::thread::spawn(move || {
            server.stream.set_nonblocking(false).unwrap();
            server
                .stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            server.stream.read_exact(&mut vec![0; padding]).unwrap();
            let mut header = [0; 4];
            server.stream.read_exact(&mut header).unwrap();
            let mut payload = vec![0; u32::from_be_bytes(header) as usize];
            server.stream.read_exact(&mut payload).unwrap();
            assert_eq!(decode(&payload).unwrap().body, Request::Resync);
            server.queue(&Reply::Ack).unwrap();
            server.flush().unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        assert_eq!(client.poll_until(deadline).unwrap(), [Reply::Ack]);
        assert_eq!(client.io.pending(), 0);
        reader.join().unwrap();
    }

    #[test]
    fn early_controls_wait_for_accepted_boot() {
        let (mut c, mut server) = start_handshake();
        c.send(Request::Input {
            active: true,
            selecting: false,
        })
        .unwrap();
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        c.send(Request::Geometry {
            revision: 1,
            viewport: rect,
            candidates: vec![rect],
            exclusions: vec![],
        })
        .unwrap();
        assert!(server.read().unwrap().is_empty());
        server.flush().unwrap();
        c.poll().unwrap();
        let frames = server.read().unwrap();
        assert_eq!(frames.len(), 2);
        assert!(frames.iter().all(|f| decode(f).unwrap().boot_id == "boot"));
    }

    #[test]
    fn blocked_output_keeps_receipts_and_retries_accepted_controls_in_order() {
        let (mut client, mut server) = start_handshake();
        let request = |n: usize| Request::ProfileName {
            name: format!("name-{n}"),
        };
        client.send(Request::Focus { focused: true }).unwrap();
        for n in 0..QUEUE_LIMIT {
            client.send(request(n)).unwrap();
        }
        // Fill only the outgoing socket buffer. The server can still reply.
        let padding = saturate_send_buffer(&mut client);
        server.flush().unwrap();
        assert!(matches!(
            client.poll().unwrap().as_slice(),
            [Reply::Accepted { .. }]
        ));
        assert_eq!(client.io.pending(), QUEUE_LIMIT);
        assert_eq!(client.pending_control.len(), 1);
        let blocked = client.send(request(QUEUE_LIMIT)).unwrap_err();
        assert_eq!(blocked.kind(), io::ErrorKind::WouldBlock);
        client.send(Request::Focus { focused: true }).unwrap();
        client.send(Request::Focus { focused: false }).unwrap();
        server.queue(&Reply::Ack).unwrap();
        server.flush().unwrap();
        assert_eq!(client.poll().unwrap(), [Reply::Ack]);
        assert!(client.connected());

        server.stream.read_exact(&mut vec![0; padding]).unwrap();
        let mut received = Vec::new();
        for _ in 0..=QUEUE_LIMIT + 2 {
            assert!(client.poll().unwrap().is_empty());
            received.extend(server.read().unwrap());
            if client.io.pending() == 0 {
                break;
            }
        }
        client.send(request(QUEUE_LIMIT)).unwrap();
        received.extend(server.read().unwrap());
        assert_eq!(received.len(), QUEUE_LIMIT + 3);
        let mut controls = 0;
        let mut focus = Vec::new();
        for (index, bytes) in received.iter().enumerate() {
            let frame = decode(bytes).unwrap();
            assert_eq!(frame.boot_id, "boot");
            assert_eq!(frame.source_seq, index as u64 + 2);
            match frame.body {
                Request::Focus { focused } => focus.push(focused),
                control => {
                    assert_eq!(control, request(controls));
                    controls += 1;
                }
            }
        }
        assert_eq!(controls, QUEUE_LIMIT + 1);
        assert_eq!(focus, [true, false]);
    }
}
#[cfg(test)]
mod eof_tests {
    use super::*;
    use std::os::fd::AsFd;
    #[test]
    fn complete_final_frame_survives_eof() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut a = Framed::new(a).unwrap();
        let mut b = Framed::new(b).unwrap();
        a.queue(&Reply::Ack).unwrap();
        a.flush().unwrap();
        a.stream.shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(b.read().unwrap().len(), 1);
        assert_eq!(b.read().unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn readiness_wakes_for_controls_and_the_receipt_before_eof() {
        let (client_socket, server_socket) = UnixStream::pair().unwrap();
        let (mut control, mut signal) = UnixStream::pair().unwrap();
        let mut client = Client {
            pending_control: VecDeque::new(),
            pending_geometry: None,
            pending_focus: None,
            io: Framed::new(client_socket).unwrap(),
            host: Host {
                id: "host".into(),
                incarnation: 1,
                surface_id: "native".into(),
                retirement: RetirementCapability::NativePresented,
            },
            session: "display".into(),
            boot: "boot".into(),
            seq: 0,
            connected: true,
        };
        signal.write_all(b"x").unwrap();
        client.wait_for_activity(control.as_fd()).unwrap();
        control.read_exact(&mut [0]).unwrap();
        assert!(client.poll().unwrap().is_empty());

        let mut server = Framed::new(server_socket).unwrap();
        server.queue(&Reply::Ack).unwrap();
        server.flush().unwrap();
        server.stream.shutdown(std::net::Shutdown::Write).unwrap();
        client.wait_for_activity(control.as_fd()).unwrap();
        assert_eq!(client.poll().unwrap(), vec![Reply::Ack]);
        client.wait_for_activity(control.as_fd()).unwrap();
        assert_eq!(
            client.poll().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}
