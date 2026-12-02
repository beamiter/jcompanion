//! Standard local operator CLI over the same shared plan review controller.
use companion_client::{plans::PlanController, Client};
use companion_protocol::{ContextRef, Reply};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

fn usage() -> io::Error {
    io::Error::other("usage: jcompaniond --plan-review PLAN_ID --context FILE [--socket PATH]\n       jcompaniond --plan-retire PLAN_ID --context FILE --confirm-digest OBSERVED_DIGEST [--socket PATH]")
}
fn service_error(reply: &Reply) -> Option<io::Error> {
    match reply {
        Reply::Rejected { reason } | Reply::OperationError { reason, .. } => {
            Some(io::Error::other(reason.clone()))
        }
        _ => None,
    }
}
pub fn run(retire: bool, mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let plan = arguments
        .next()
        .and_then(|value| value.into_string().ok())
        .ok_or_else(usage)?;
    let mut context_file = None;
    let mut socket = None;
    let mut confirmation = None;
    while let Some(flag) = arguments.next() {
        let value = arguments.next().ok_or_else(usage)?;
        match flag.to_str() {
            Some("--context") if context_file.is_none() => {
                context_file = Some(PathBuf::from(value))
            }
            Some("--socket") if socket.is_none() => socket = Some(PathBuf::from(value)),
            Some("--confirm-digest") if retire && confirmation.is_none() => {
                confirmation = Some(value.into_string().map_err(|_| usage())?)
            }
            _ => return Err(usage()),
        }
    }
    if retire && confirmation.is_none() {
        return Err(usage());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(context_file.ok_or_else(usage)?)?
        .take(8193)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 8192 {
        return Err(usage());
    }
    companion_protocol::strict_json::parse(&bytes).map_err(|_| usage())?;
    let context: ContextRef = serde_json::from_slice(&bytes).map_err(|_| usage())?;
    let mut controller = PlanController::default();
    let request = controller
        .begin_review(plan.clone(), context)
        .map_err(io::Error::other)?;
    let session =
        std::env::var("XDG_SESSION_ID").map_err(|_| io::Error::other("XDG_SESSION_ID required"))?;
    let socket = socket
        .or_else(|| std::env::var_os("EVA_COMPANION_SOCKET").map(PathBuf::from))
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(|path| PathBuf::from(path).join("jcompanion/eva.sock"))
        })
        .ok_or_else(|| io::Error::other("select the local daemon socket with --socket"))?;
    let source = format!(
        "plan-operator-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos()
    );
    let mut client = Client::connect_operator(socket, session, source)?;
    client.send(request)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while controller.reviewed().is_none() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "plan review timed out",
            ));
        }
        for reply in client.poll()? {
            if let Some(error) = service_error(&reply) {
                return Err(error);
            }
            if let Some(next) = controller.observe(&reply).map_err(io::Error::other)? {
                client.send(next)?;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut stdout = io::stdout().lock();
    writeln!(
        stdout,
        "{}",
        controller.reviewed().expect("review completed").render()
    )?;
    stdout.flush()?;
    if !retire {
        return Ok(());
    }
    let confirmation = confirmation.expect("explicit argument required");
    let request = controller
        .confirm_retirement(&confirmation)
        .map_err(io::Error::other)?;
    client.send(request)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "retirement outcome unknown; inspect the same plan before any retry",
            ));
        }
        for reply in client.poll()? {
            if let Some(error) = service_error(&reply) {
                return Err(error);
            }
            if let Reply::PlanResult {
                plan_id: Some(id),
                status,
            } = reply
            {
                if id != plan {
                    return Err(io::Error::other("retirement reply identifies another plan"));
                }
                if status != "plan_retired" {
                    return Err(io::Error::other(status));
                }
                eprintln!("plan_retired {id}");
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
