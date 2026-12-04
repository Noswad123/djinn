//! Foreground control-plane owner of exactly one isolated capsule loop process.
//! No PID recovery: only the Child handle minted by this call can establish join.
use super::{
    authority::{Attempt, Authority, Owner},
    codec,
    consent::Consent,
    dto,
    provider::Provider,
    runtime::{self, Finished, LoopInput},
    Error, Result,
};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::{
    net::UnixStream,
    process::{CommandExt, ExitStatusExt},
};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

// Private IPC only: a 1-MiB provider JSON document may expand to 2 MiB as
// a JSON string. Add the <=1-MiB admitted payload and bounded native bindings.
// Exact encoded feasibility is ALSO checked before irreversible start intent.
const INPUT_CAP: usize = 4 << 20;
const OUTPUT_CAP: usize = (9 << 20) + 1024;
const JOIN_BUDGET: Duration = Duration::from_secs(2);

#[cfg(test)]
type Signal = std::sync::Arc<dyn Fn(u32) -> std::io::Result<()> + Send + Sync>;

struct Owned {
    child: Child,
    status: Option<ExitStatus>,
    input: UnixStream,
    #[cfg(test)]
    signal: Signal,
}
impl Owned {
    fn wait(&mut self) -> Result<Option<ExitStatus>> {
        if self.status.is_none() {
            self.status = self
                .child
                .try_wait()
                .map_err(|_| Error::Unknown("owned_wait_failed"))?;
        }
        Ok(self.status)
    }
    fn stop(&mut self) -> Result<ExitStatus> {
        // Normal exit may have won since the last wait=None. Never discard its
        // status, either here or if it wins the race with this signal itself.
        if let Some(status) = self.wait()? {
            return Ok(status);
        }
        #[cfg(test)]
        let _ = (self.signal)(self.child.id());
        #[cfg(not(test))]
        let _ = signal_group(self.child.id());
        join_until(Instant::now() + JOIN_BUDGET, || self.wait())
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        // Before release, early errors close the incomplete prefix before
        // stop/join. This shutdown-only clone never writes the required byte.
        let _ = self.input.shutdown(Shutdown::Write);
        if self.status.is_none() {
            let _ = self.stop();
        }
    }
}
fn signal_group(pid: u32) -> std::io::Result<()> {
    // SAFETY: only an owned Child's group; PID cannot be reused until reap.
    if unsafe { libc::kill(-(pid as i32), libc::SIGKILL) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}
fn join_until<T>(deadline: Instant, mut joined: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    loop {
        if let Some(status) = joined()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err(Error::Unknown("local_stop_unconfirmed"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

// Test-only implementations inject barriers and an owned native child entry.
// Production has no environment/JSON/CLI scheduling or executable override.
#[derive(Clone, Copy)]
enum Phase {
    BeforeClaim,
    AfterClaim,
    AfterSpawn {
        pid: u32,
    },
    BeforeInputRelease,
    AfterRead {
        pid: u32,
        eof: bool,
        released: bool,
        deadline: Instant,
    },
    AfterWaitPending {
        pid: u32,
        released: bool,
        deadline: Instant,
    },
}
trait Schedule {
    fn command(&mut self) -> Result<Command>;
    fn checkpoint(&mut self, phase: Phase) -> Result<()>;
    fn input_cap(&self) -> usize {
        INPUT_CAP
    }
    fn budget(&self) -> Duration {
        Duration::from_secs(60)
    }
    #[cfg(test)]
    fn signal(&self) -> Signal {
        std::sync::Arc::new(signal_group)
    }
    #[cfg(test)]
    fn write_final(&mut self, socket: &mut UnixStream, last: u8) -> std::io::Result<usize> {
        socket.write(&[last])
    }
    #[cfg(test)]
    fn release_eof(&mut self, socket: &mut UnixStream) -> std::io::Result<()> {
        socket.shutdown(Shutdown::Write)
    }
}
struct Production;
impl Schedule for Production {
    fn command(&mut self) -> Result<Command> {
        let mut command =
            Command::new(std::env::current_exe().map_err(|_| Error::Unknown("owned_executable"))?);
        command.args(["worker", "__capsule-child"]);
        Ok(command)
    }
    fn checkpoint(&mut self, phase: Phase) -> Result<()> {
        // Read event payloads without acting on them. No production scheduling
        // hook, configuration, extra system probe or externally supplied code.
        match phase {
            Phase::AfterSpawn { pid } => {
                let _ = pid;
            }
            Phase::AfterRead {
                pid,
                eof,
                released,
                deadline,
            } => {
                let _ = (pid, eof, released, deadline);
            }
            Phase::AfterWaitPending {
                pid,
                released,
                deadline,
            } => {
                let _ = (pid, released, deadline);
            }
            Phase::BeforeClaim | Phase::AfterClaim | Phase::BeforeInputRelease => {}
        }
        Ok(())
    }
}

pub fn execute(
    store: &Path,
    request: &Value,
    receipt: &Value,
    provider_path: &Path,
    consent: &dyn Consent,
) -> Result<bool> {
    execute_scheduled(
        store,
        request,
        receipt,
        provider_path,
        consent,
        &mut Production,
    )
}
fn encode_input(
    store: &Path,
    request: &Value,
    a: &Attempt,
    provider: &Provider,
    cap: usize,
) -> Result<Vec<u8>> {
    if a.admission.as_ref() != Some(request) {
        return Err(Error::Unknown("admission_binding_changed"));
    }
    let input = LoopInput {
        payload: request["payload"].clone(),
        sources: a.sources.clone().ok_or(Error::Unknown("sources_missing"))?,
        store: store.into(),
        execution_id: a.observation["execution_id"].clone(),
    };
    let packet = codec::canonical(
        &json!({"schema":"djinn.worker-child.v1","admission_sha256":codec::hash("admit",request),"provider_utf8":provider.source_utf8(),"input":input}),
    );
    if packet.len() > cap.min(INPUT_CAP) {
        return Err(Error::Invalid("owned_input_limit"));
    }
    if packet.first() != Some(&b'{') || packet.last() != Some(&b'}') {
        return Err(Error::Unknown("owned_input"));
    }
    Ok(packet)
}
fn execute_scheduled(
    store: &Path,
    request: &Value,
    receipt: &Value,
    provider_path: &Path,
    consent: &dyn Consent,
    schedule: &mut impl Schedule,
) -> Result<bool> {
    let authority = Authority::read_only(store)?;
    let reference = dto::receipt_ref(receipt)?;
    let Some(preview) = authority.unstarted(&request["caller"], &reference)? else {
        return Ok(false);
    };
    // All deterministic encoding/size checks precede claim. Preserve exact raw
    // provider bytes (including whitespace/escapes) and its frozen credential ref.
    let provider = Provider::read(provider_path, request)?;
    let packet = encode_input(store, request, &preview, &provider, schedule.input_cap())?;
    // The canonical object's required closing brace is never buffered before
    // authorization. Even failed stop/join followed by drop leaves invalid JSON.
    let prefix = &packet[..packet.len() - 1];
    schedule.checkpoint(Phase::BeforeClaim)?;
    let Some(claim) = authority.claim(&request["caller"], &reference, consent)? else {
        return Ok(false);
    };
    schedule.checkpoint(Phase::AfterClaim)?;
    if authority.cancelled(&request["caller"])? {
        // An owner may finalize admitted/unstarted cancellation, not dispatch.
        // No child, transport, tool or runnable input has been created here.
        authority.terminate_without_seal(&claim.owner, "cancelled")?;
        return Ok(true);
    }
    // Refuse external drift, never clear genuinely uncertain start intent. The
    // native admission/source bindings are immutable; verify that preflight and
    // claimed packet inputs are identical rather than re-encoding after claim.
    let current_provider = Provider::read(provider_path, request)?;
    if current_provider.source_utf8() != provider.source_utf8()
        || claim.attempt.admission != preview.admission
        || serde_json::to_value(&claim.attempt.sources)
            .map_err(|_| Error::Unknown("sources_missing"))?
            != serde_json::to_value(&preview.sources)
                .map_err(|_| Error::Unknown("sources_missing"))?
        || claim.attempt.observation["execution_id"] != preview.observation["execution_id"]
    {
        return Err(Error::Unknown("preflight_binding_changed"));
    }
    let execution = claim.attempt.observation["execution_id"].clone();
    let admission_sha = codec::hash("admit", request);
    let (mut socket, peer) = UnixStream::pair().map_err(|_| Error::Unknown("owned_channel"))?;
    socket
        .set_nonblocking(true)
        .map_err(|_| Error::Unknown("owned_channel"))?;
    let abort_input = socket
        .try_clone()
        .map_err(|_| Error::Unknown("owned_channel"))?;
    let stdin: OwnedFd = peer.into();
    let parent = std::process::id();
    let mut command = schedule.command()?;
    command
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    // SAFETY: only async-signal-safe Linux calls in pre_exec; no locks/allocation.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent as i32 {
                return Err(std::io::Error::from_raw_os_error(libc::ECHILD));
            }
            Ok(())
        });
    }
    let child = command
        .spawn()
        .map_err(|_| Error::Unknown("owned_start_unknown"))?;
    drop(command);
    let mut owned = Owned {
        child,
        status: None,
        input: abort_input,
        #[cfg(test)]
        signal: schedule.signal(),
    };
    let deadline = Instant::now() + schedule.budget().min(Duration::from_secs(60));
    schedule.checkpoint(Phase::AfterSpawn {
        pid: owned.child.id(),
    })?;
    authority.running(&claim.owner, None)?;
    let mut written = 0;
    let mut output = Vec::new();
    let mut released = false;
    loop {
        if written < prefix.len() {
            match socket.write(&prefix[written..]) {
                Ok(0) => return Err(Error::Unknown("owned_input_closed")),
                Ok(n) => written += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return Err(Error::Unknown("owned_input_closed")),
            }
        } else if !released && Instant::now() < deadline {
            schedule.checkpoint(Phase::BeforeInputRelease)?;
            // Both the required final byte and EOF are released under the same
            // current-consent/cancel lock. Never retry this one-shot release.
            let release = authority.dispatch(&claim.owner, consent, || {
                release_input(
                    &mut socket,
                    packet[packet.len() - 1],
                    deadline,
                    #[cfg(test)]
                    schedule,
                )
            });
            let withheld_cause = match release {
                Ok(true) => None,
                Ok(false) => Some("cancelled"),
                Err(Error::Invalid("deadline")) => Some("deadline"),
                Err(e) => {
                    // Denied/incomplete input can safely reach EOF even if kill
                    // fails. If the final byte was sent, release is uncertain,
                    // not proof of nonexecution. Only a join proves local stop.
                    let _ = socket.shutdown(Shutdown::Write);
                    owned.stop()?;
                    authority.terminate_without_seal(&claim.owner, "unknown")?;
                    return Err(e);
                }
            };
            if let Some(cause) = withheld_cause {
                let _ = socket.shutdown(Shutdown::Write);
                owned.stop()?;
                authority.terminate_without_seal(&claim.owner, cause)?;
                return Ok(true);
            }
            released = true;
        }
        let eof = drain_available(&mut socket, &mut output)?;
        schedule.checkpoint(Phase::AfterRead {
            pid: owned.child.id(),
            eof,
            released,
            deadline,
        })?;
        if let Some(status) = owned.wait()? {
            return finish_reaped(
                &authority,
                &claim.owner,
                status,
                &mut socket,
                &mut output,
                ExitBinding {
                    execution: &execution,
                    admission_sha: &admission_sha,
                },
                None,
            );
        }
        schedule.checkpoint(Phase::AfterWaitPending {
            pid: owned.child.id(),
            released,
            deadline,
        })?;
        let cause = if Instant::now() >= deadline {
            Some("deadline")
        } else if authority.cancelled(&request["caller"])? {
            Some("cancelled")
        } else {
            None
        };
        if let Some(cause) = cause {
            if !released {
                let _ = socket.shutdown(Shutdown::Write);
            }
            let status = owned.stop()?;
            if !released {
                authority.terminate_without_seal(&claim.owner, cause)?;
                return Ok(true);
            }
            return finish_reaped(
                &authority,
                &claim.owner,
                status,
                &mut socket,
                &mut output,
                ExitBinding {
                    execution: &execution,
                    admission_sha: &admission_sha,
                },
                Some(cause),
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn release_input(
    socket: &mut UnixStream,
    last: u8,
    deadline: Instant,
    #[cfg(test)] schedule: &mut impl Schedule,
) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(Error::Invalid("deadline"));
    }
    // One byte cannot be partially written. WouldBlock/error is not retried:
    // the caller closes input and joins, preserving any release uncertainty.
    #[cfg(not(test))]
    let written = socket.write(&[last]);
    #[cfg(test)]
    let written = schedule.write_final(socket, last);
    if written.ok() != Some(1) {
        return Err(Error::Unknown("owned_input_closed"));
    }
    #[cfg(not(test))]
    let eof = socket.shutdown(Shutdown::Write);
    #[cfg(test)]
    let eof = schedule.release_eof(socket);
    eof.map_err(|_| Error::Unknown("owned_channel"))
}

fn drain_available(socket: &mut UnixStream, output: &mut Vec<u8>) -> Result<bool> {
    let mut buf = [0u8; 8192];
    loop {
        match socket.read(&mut buf) {
            Ok(0) => return Ok(true),
            Ok(n) => {
                if output.len() + n > OUTPUT_CAP {
                    return Err(Error::Unknown("owned_output_limit"));
                }
                output.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(_) => return Err(Error::Unknown("owned_channel")),
        }
    }
}
struct ExitBinding<'a> {
    execution: &'a Value,
    admission_sha: &'a str,
}
fn finish_reaped(
    authority: &Authority,
    owner: &Owner,
    status: ExitStatus,
    socket: &mut UnixStream,
    output: &mut Vec<u8>,
    binding: ExitBinding<'_>,
    stop_cause: Option<&str>,
) -> Result<bool> {
    if !status.success() {
        // A complete frame cannot promote nonzero/signal exit to completion.
        // Only an actual owned kill after cancel/deadline establishes that cause.
        if let Some(cause) = stop_cause.filter(|_| status.signal() == Some(libc::SIGKILL)) {
            authority.terminate_without_seal(owner, cause)?;
            return Ok(true);
        }
        return Err(Error::Unknown("owned_child_failed"));
    }
    publish_reaped(authority, owner, socket, output, binding)?;
    Ok(true)
}
fn publish_reaped(
    authority: &Authority,
    owner: &Owner,
    socket: &mut UnixStream,
    output: &mut Vec<u8>,
    binding: ExitBinding<'_>,
) -> Result<()> {
    // EOF from an earlier read is stale after wait reaps. Drain AGAIN, bounded,
    // then validate the exact complete frame before selecting terminal facts.
    let drain_deadline = Instant::now() + JOIN_BUDGET;
    while !drain_available(socket, output)? {
        if Instant::now() >= drain_deadline {
            return Err(Error::Unknown("owned_output_incomplete"));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let finished = decode(output, binding.execution, binding.admission_sha)?;
    let mut result = finished.publish(authority, owner);
    for _ in 0..2 {
        if matches!(result, Err(Error::Unknown("durability_unconfirmed"))) {
            result = finished.publish(authority, owner);
        } else {
            break;
        }
    }
    result
}
fn decode(bytes: &[u8], execution: &Value, admission_sha: &str) -> Result<Finished> {
    decode_checked(bytes, execution, admission_sha)
        .map_err(|_| Error::Unknown("owned_output_invalid"))
}
fn decode_checked(bytes: &[u8], execution: &Value, admission_sha: &str) -> Result<Finished> {
    let split = bytes
        .iter()
        .position(|b| *b == b'\n')
        .filter(|i| *i <= 1024)
        .ok_or(Error::Unknown("owned_output_invalid"))?;
    let h = codec::parse(&bytes[..split]).map_err(|_| Error::Unknown("owned_output_invalid"))?;
    dto::object(
        &h,
        &[
            "schema",
            "execution_id",
            "admission_sha256",
            "cause",
            "result_bytes",
            "transcript_bytes",
            "events",
        ],
    )?;
    let r = dto::uint(&h["result_bytes"])? as usize;
    let t = dto::uint(&h["transcript_bytes"])? as usize;
    let events = dto::uint(&h["events"])?;
    if h["schema"] != "djinn.worker-exit.v1"
        || h["execution_id"] != *execution
        || h["admission_sha256"] != admission_sha
        || r > 1048576
        || t > 8388608
        || bytes.len() != split + 1 + r + t
        || events == 0
        || !["completed", "failed", "deadline"].contains(&dto::text(&h["cause"])?)
    {
        return Err(Error::Unknown("owned_output_invalid"));
    }
    Ok(Finished {
        result: bytes[split + 1..split + 1 + r].to_vec(),
        transcript: bytes[split + 1 + r..].to_vec(),
        events,
        cause: dto::text(&h["cause"])?.into(),
    })
}

pub fn child_main() -> i32 {
    // A duplex stdin socket is the ONLY protocol channel. Stdout is not evidence
    // (and is null in production); test harness diagnostics cannot become frames.
    let input = std::io::stdin();
    let Ok(fd) = input.as_fd().try_clone_to_owned() else {
        return 2;
    };
    let mut channel = File::from(fd);
    let mut peer = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: valid descriptor and writable exact-sized ucred/length storage.
    if unsafe {
        libc::getsockopt(
            channel.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            peer.as_mut_ptr().cast(),
            &mut len,
        )
    } != 0
        || len as usize != std::mem::size_of::<libc::ucred>()
    {
        return 2;
    }
    // SAFETY: successful exact-sized getsockopt initialized the buffer.
    let peer = unsafe { peer.assume_init() };
    // SAFETY: process/uid syscalls have no preconditions.
    if peer.uid != unsafe { libc::geteuid() } || peer.pid != unsafe { libc::getppid() } {
        return 2;
    }
    let run: Result<()> = (|| {
        let mut bytes = Vec::new();
        // NO provider/tool/runtime effects before full input EOF. The parent
        // releases complete input (the required final byte plus EOF) only under
        // the authority's current-consent/cancel/dispatch lock.
        (&mut channel)
            .take(INPUT_CAP as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Unknown("owned_input"))?;
        let v = codec::parse_bounded(&bytes, INPUT_CAP)?;
        dto::object(
            &v,
            &["schema", "admission_sha256", "provider_utf8", "input"],
        )?;
        dto::check(v["schema"] == "djinn.worker-child.v1")?;
        dto::digest(&v["admission_sha256"])?;
        let loop_input: LoopInput = serde_json::from_value(v["input"].clone())
            .map_err(|_| Error::Invalid("owned_input"))?;
        let execution = loop_input.execution_id.clone();
        let provider = Provider::parse(
            dto::text(&v["provider_utf8"])?.as_bytes(),
            &loop_input.payload["provider"],
        )?;
        let mut driver = provider.into_driver(Instant::now() + Duration::from_secs(60))?;
        let finished = runtime::run_loop(
            loop_input,
            &mut driver,
            Duration::from_secs(60),
            || Ok(false),
            |_| Ok(()),
        )?;
        let header = codec::canonical(
            &json!({"schema":"djinn.worker-exit.v1","execution_id":execution,"admission_sha256":v["admission_sha256"],"cause":finished.cause,"result_bytes":finished.result.len(),"transcript_bytes":finished.transcript.len(),"events":finished.events}),
        );
        channel
            .write_all(&header)
            .and_then(|_| channel.write_all(b"\n"))
            .and_then(|_| channel.write_all(&finished.result))
            .and_then(|_| channel.write_all(&finished.transcript))
            .and_then(|_| channel.flush())
            .map_err(|_| Error::Unknown("owned_output"))?;
        Ok(())
    })();
    if run.is_ok() {
        0
    } else {
        2
    }
}

#[cfg(test)]
mod tests;
