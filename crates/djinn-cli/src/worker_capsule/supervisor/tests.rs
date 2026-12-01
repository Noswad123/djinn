//! Deterministic production-supervisor boundary regressions, with the actual
//! native loop/HTTP transport in owned child test entries. No production hooks,
//! environment overrides, real credentials/providers or agent sessions.
use super::super::{
    consent::FileConsent,
    tests::{cancel_request, consent_document, Fixture},
};
use super::*;
use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc, Arc,
};

const TOKEN: &str = "synthetic-test-bearer-only";
const NORMAL: &str = "worker_capsule::supervisor::tests::controlled_native_child";
const NONZERO: &str = "worker_capsule::supervisor::tests::controlled_nonzero_child";
const STOPPED: &str = "worker_capsule::supervisor::tests::controlled_stopped_child";

fn child_entry(mode: &str) {
    // Ordinary test collection must not exit the harness. Only an explicitly
    // selected owned child with a real parent Unix socket enters this path.
    if !std::env::args().any(|a| a == "--exact") {
        return;
    }
    let mut ty = 0i32;
    let mut len = std::mem::size_of::<i32>() as libc::socklen_t;
    // SAFETY: writable socket type and length; fd 0 belongs to this test child.
    if unsafe {
        libc::getsockopt(
            0,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&mut ty as *mut i32).cast(),
            &mut len,
        )
    } != 0
    {
        return;
    }
    let code = child_main();
    if code == 0 && mode == "stopped" {
        // SAFETY: stop only this synthetic child after its complete frame flush.
        unsafe {
            libc::raise(libc::SIGSTOP);
        }
    }
    std::process::exit(if code != 0 {
        code
    } else if mode == "nonzero" {
        7
    } else {
        0
    });
}
#[test]
fn controlled_native_child() {
    child_entry("normal");
}
#[test]
fn controlled_nonzero_child() {
    child_entry("nonzero");
}
#[test]
fn controlled_stopped_child() {
    child_entry("stopped");
}

struct TestSchedule<F> {
    entry: &'static str,
    hook: F,
    cap: usize,
    budget: Duration,
}
impl<F: FnMut(Phase) -> Result<()>> Schedule for TestSchedule<F> {
    fn command(&mut self) -> Result<Command> {
        let mut c =
            Command::new(std::env::current_exe().map_err(|_| Error::Unknown("test_executable"))?);
        c.args(["--exact", self.entry, "--test-threads=1"]);
        Ok(c)
    }
    fn checkpoint(&mut self, p: Phase) -> Result<()> {
        (self.hook)(p)
    }
    fn input_cap(&self) -> usize {
        self.cap
    }
    fn budget(&self) -> Duration {
        self.budget
    }
}
fn schedule(
    hook: impl FnMut(Phase) -> Result<()>,
) -> TestSchedule<impl FnMut(Phase) -> Result<()>> {
    TestSchedule {
        entry: NORMAL,
        hook,
        cap: INPUT_CAP,
        budget: Duration::from_secs(60),
    }
}

struct Server {
    endpoint: String,
    count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    ready: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Server {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let (ready_tx, ready) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            while !cancelled.load(Ordering::SeqCst) {
                let (mut stream, _) = match listener.accept() {
                    Ok(s) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(e) => panic!("owned loopback listener: {e}"),
                };
                stream
                    .set_read_timeout(Some(Duration::from_millis(20)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut total = None;
                loop {
                    if cancelled.load(Ordering::SeqCst) {
                        return;
                    }
                    let mut buf = [0u8; 8192];
                    let n = match stream.read(&mut buf) {
                        Ok(0) => return,
                        Ok(n) => n,
                        Err(e)
                            if [std::io::ErrorKind::WouldBlock, std::io::ErrorKind::TimedOut]
                                .contains(&e.kind()) =>
                        {
                            continue
                        }
                        Err(_) => return,
                    };
                    bytes.extend_from_slice(&buf[..n]);
                    assert!(bytes.len() < (2 << 20) + 65536);
                    if total.is_none() {
                        if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                            let header = std::str::from_utf8(&bytes[..i]).unwrap();
                            assert!(header
                                .to_ascii_lowercase()
                                .contains(&format!("authorization: bearer {TOKEN}")));
                            let body = header
                                .lines()
                                .find_map(|s| {
                                    s.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .map(|n| n.trim().parse::<usize>().unwrap())
                                })
                                .unwrap();
                            total = Some(i + 4 + body);
                        }
                    }
                    if total.is_some_and(|n| bytes.len() >= n) {
                        break;
                    }
                }
                seen.fetch_add(1, Ordering::SeqCst);
                ready_tx.send(()).unwrap();
                loop {
                    if cancelled.load(Ordering::SeqCst) {
                        return;
                    }
                    match release_rx.recv_timeout(Duration::from_millis(20)) {
                        Ok(()) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(_) => return,
                    }
                }
                let body = codec::canonical(
                    &json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"Controlled normal-exit finding."}}]}),
                );
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream
                    .write_all(header.as_bytes())
                    .and_then(|_| stream.write_all(&body));
            }
        });
        Self {
            endpoint,
            count,
            stop,
            ready,
            release,
            thread: Some(thread),
        }
    }
    fn await_request(&self) {
        self.ready
            .recv_timeout(Duration::from_secs(3))
            .expect("owned HTTP request barrier");
    }
    fn allow_completion(&self) {
        self.release.send(()).unwrap();
    }
    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.release.send(());
        self.thread
            .take()
            .unwrap()
            .join()
            .expect("owned producer cleanup");
    }
}

struct Case {
    f: Fixture,
    request: Value,
    receipt: Value,
    provider: PathBuf,
    consent: FileConsent,
}
impl Case {
    fn new(server: &Server, padding: Option<bool>) -> Self {
        let f = Fixture::new();
        let mut r = f.admission();
        let p = json!({"schema":"djinn.worker-provider.v1","mode":"openai-compatible-chat.v1","provider_id":"synthetic-provider","model_id":"synthetic-model","credential_id":"synthetic-credential","endpoint":server.endpoint,"bearer_token":TOKEN,"allow_loopback_http":true});
        let mut raw = String::from_utf8(codec::canonical(&p)).unwrap();
        if let Some(escapes) = padding {
            if escapes {
                raw = raw
                    .replace("synthetic", "\\u0073ynthetic")
                    .replace('/', "\\/");
            }
            // Both forms are valid exact 1-MiB JSON, not canonicalized away.
            let n = codec::MAX_REQUEST - raw.len();
            raw.push_str(&if escapes {
                "\t".repeat(n)
            } else {
                "\n".repeat(n)
            });
            r["payload"]["context_utf8"] = "\u{0001}".repeat(65536).into();
            r["payload"]["context_sha256"] =
                codec::sha(r["payload"]["context_utf8"].as_str().unwrap().as_bytes()).into();
        }
        r["payload"]["provider"] = json!({"provider_id":p["provider_id"],"model_id":p["model_id"],"credential_ref":{"id":p["credential_id"],"sha256":codec::sha(raw.as_bytes())}});
        let provider = f.path.join("explicit-provider.json");
        fs::write(&provider, raw).unwrap();
        fs::set_permissions(&provider, fs::Permissions::from_mode(0o600)).unwrap();
        let doc = consent_document(&r);
        let bytes = codec::canonical(&doc);
        r["payload"]["authorization_ref"] =
            json!({"id":doc["authorization_id"],"sha256":codec::sha(&bytes)});
        let path = f.path.join("explicit-consent.json");
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let consent = FileConsent(path);
        assert!(codec::canonical(&r).len() <= codec::MAX_REQUEST);
        dto::request(&r).unwrap();
        let receipt = Authority::mutate(&f.store, &r, &consent, true).unwrap();
        assert_eq!(receipt["outcome"], "admitted");
        Self {
            f,
            request: r,
            receipt,
            provider,
            consent,
        }
    }
    fn cancel(&self) -> (Value, Value) {
        let request = cancel_request(&self.request, &self.receipt);
        let ack = Authority::mutate(&self.f.store, &request, &self.consent, true).unwrap();
        assert_eq!(ack["facts"]["local_termination"], "not_observed");
        assert_eq!(ack["facts"]["capacity_released"], false);
        (request, ack)
    }
    fn execute(&self, s: &mut impl Schedule) -> Result<bool> {
        execute_scheduled(
            &self.f.store,
            &self.request,
            &self.receipt,
            &self.provider,
            &self.consent,
            s,
        )
    }
    fn assert_ack_unchanged(&self, cancel: &Value, ack: &Value) {
        assert_eq!(
            Authority::mutate(&self.f.store, cancel, &self.consent, true).unwrap(),
            *ack
        );
        assert_eq!(self.f.query(cancel, "lookup")["receipt"], *ack);
    }
    fn observation(&self) -> Value {
        self.f.query(&self.request, "inspect")["observation"].clone()
    }
    fn assert_unstarted(&self) {
        assert_eq!(self.observation()["state"], "admitted");
        let v = codec::parse_bounded(
            &fs::read(self.f.store.join("authority.json")).unwrap(),
            32 << 20,
        )
        .unwrap();
        assert_eq!(v["body"]["attempts"][0]["start_intent"], false);
        assert!(v["body"]["attempts"][0]["owner_sha256"].is_null());
    }
}

/// Observe only this test's still-unreaped Child, without stealing its reap from
/// the actual supervisor. WNOWAIT is a deterministic kernel scheduling barrier,
/// never an authority/read-side PID recovery mechanism.
fn await_child(pid: u32, stopped: bool) -> libc::siginfo_t {
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: this is our own child; siginfo is writable. WNOWAIT never reaps.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid,
                info.as_mut_ptr(),
                libc::WNOWAIT
                    | libc::WNOHANG
                    | if stopped {
                        libc::WSTOPPED
                    } else {
                        libc::WEXITED
                    },
            )
        };
        assert_eq!(rc, 0);
        // SAFETY: waitid initialized this zeroed exact-size siginfo buffer.
        let info = unsafe { info.assume_init() };
        // SAFETY: si_pid is valid for the SIGCHLD-style waitid result.
        if unsafe { info.si_pid() } == pid as i32 {
            return info;
        }
        assert!(
            Instant::now() < end,
            "owned child scheduling barrier timed out"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn retained_preclaim_cancel_never_dispatches_at_real_supervisor_boundary() {
    let server = Server::new();
    let case = Case::new(&server, None);
    let mut cancellation = None;
    let mut spawns = 0;
    {
        let mut s = schedule(|phase| {
            match phase {
                Phase::BeforeClaim => {
                    cancellation = Some(case.cancel());
                }
                Phase::AfterSpawn { .. } => spawns += 1,
                _ => {}
            }
            Ok(())
        });
        assert!(case.execute(&mut s).unwrap());
    }
    assert_eq!(spawns, 0);
    assert_eq!(server.count(), 0);
    let (c, ack) = cancellation.unwrap();
    case.assert_ack_unchanged(&c, &ack);
    let o = case.observation();
    assert_eq!(o["local_termination"], "observed");
    assert_eq!(o["terminal_cause"], "cancelled");
    assert!(o["result_ref"].is_null());
}

#[test]
fn cancel_committed_before_input_eof_prevents_http_and_reaps_nonrunnable_child() {
    let server = Server::new();
    let case = Case::new(&server, None);
    let mut cancellation = None;
    let mut child = None;
    {
        let mut s = schedule(|phase| {
            match phase {
                Phase::AfterSpawn { pid } => child = Some(pid),
                Phase::BeforeInputRelease => {
                    cancellation = Some(case.cancel());
                }
                _ => {}
            }
            Ok(())
        });
        assert!(case.execute(&mut s).unwrap());
    }
    assert_eq!(server.count(), 0);
    assert!(!Path::new(&format!("/proc/{}", child.unwrap())).exists());
    let (c, ack) = cancellation.unwrap();
    case.assert_ack_unchanged(&c, &ack);
    assert_eq!(case.observation()["terminal_cause"], "cancelled");
    assert_eq!(case.observation()["local_termination"], "observed");
}

#[test]
fn real_supervisor_normal_exit_wins_both_read_wait_and_wait_stop_interleavings() {
    for after_read in [true, false] {
        for deadline_race in [false, true] {
            let server = Server::new();
            let case = Case::new(&server, None);
            let mut cancellation = None;
            let mut triggered = false;
            {
                let mut s = schedule(|phase| {
                    let point = match phase {
                        Phase::AfterRead {
                            pid,
                            eof: false,
                            released: true,
                            deadline,
                        } if after_read => Some((pid, deadline)),
                        Phase::AfterWaitPending {
                            pid,
                            released: true,
                            deadline,
                        } if !after_read => Some((pid, deadline)),
                        _ => None,
                    };
                    if let Some((pid, deadline)) = point.filter(|_| !triggered) {
                        triggered = true;
                        server.await_request();
                        cancellation = Some(case.cancel());
                        server.allow_completion();
                        let info = await_child(pid, false);
                        assert_eq!(info.si_code, libc::CLD_EXITED);
                        // SAFETY: waitid reported CLD_EXITED, so si_status is valid.
                        assert_eq!(unsafe { info.si_status() }, 0);
                        if deadline_race {
                            while Instant::now() < deadline {
                                std::thread::sleep(Duration::from_millis(1));
                            }
                        }
                    }
                    Ok(())
                });
                if deadline_race {
                    s.budget = Duration::from_secs(1);
                }
                assert!(case.execute(&mut s).unwrap());
            }
            assert!(triggered);
            assert_eq!(server.count(), 1);
            let (c, ack) = cancellation.unwrap();
            case.assert_ack_unchanged(&c, &ack);
            let result = case.f.query(&case.request, "result");
            assert_eq!(result["outcome"], "available");
            assert_eq!(result["seal"]["terminal_cause"], "completed");
            assert_eq!(
                result["seal"]["admission_ref"],
                dto::receipt_ref(&case.receipt).unwrap()
            );
            assert_eq!(
                result["seal"]["request_sha256"],
                codec::hash("admit", &case.request)
            );
            assert_eq!(case.observation()["local_termination"], "observed");
        }
    }
}

#[test]
fn complete_frames_never_promote_nonzero_or_killed_exit_to_completion() {
    for stopped in [false, true] {
        let server = Server::new();
        let case = Case::new(&server, None);
        let mut cancellation = None;
        let mut triggered = false;
        let result = {
            let mut s = schedule(|phase| {
                if let Phase::AfterWaitPending {
                    pid,
                    released: true,
                    ..
                } = phase
                {
                    if !triggered {
                        triggered = true;
                        server.await_request();
                        server.allow_completion();
                        let info = await_child(pid, stopped);
                        assert_eq!(
                            info.si_code,
                            if stopped {
                                libc::CLD_STOPPED
                            } else {
                                libc::CLD_EXITED
                            }
                        );
                        // SAFETY: si_status valid for the reported child event.
                        assert_eq!(
                            unsafe { info.si_status() },
                            if stopped { libc::SIGSTOP } else { 7 }
                        );
                        cancellation = Some(case.cancel());
                    }
                }
                Ok(())
            });
            s.entry = if stopped { STOPPED } else { NONZERO };
            case.execute(&mut s)
        };
        assert!(triggered);
        if stopped {
            assert!(result.unwrap());
            assert_eq!(case.observation()["terminal_cause"], "cancelled");
        } else {
            assert_eq!(result.unwrap_err(), Error::Unknown("owned_child_failed"));
            assert_eq!(case.observation()["local_termination"], "not_observed");
        }
        assert_eq!(
            case.f.query(&case.request, "result")["outcome"],
            "not_available"
        );
        let (c, ack) = cancellation.unwrap();
        case.assert_ack_unchanged(&c, &ack);
        assert_eq!(server.count(), 1);
    }
}

#[test]
fn exact_near_limit_provider_raw_bytes_and_64k_context_fit_before_claim() {
    for escapes in [false, true] {
        let server = Server::new();
        let case = Case::new(&server, Some(escapes));
        let a = Authority::read_only(&case.f.store)
            .unwrap()
            .unstarted(
                &case.request["caller"],
                &dto::receipt_ref(&case.receipt).unwrap(),
            )
            .unwrap()
            .unwrap();
        let provider = Provider::read(&case.provider, &case.request).unwrap();
        assert_eq!(provider.source_utf8().len(), codec::MAX_REQUEST);
        assert_eq!(
            case.request["payload"]["context_utf8"]
                .as_str()
                .unwrap()
                .len(),
            65536
        );
        let packet = encode_input(&case.f.store, &case.request, &a, &provider, INPUT_CAP).unwrap();
        assert!(packet.len() > 2 << 20 && packet.len() <= INPUT_CAP);
        assert_eq!(
            case.request["payload"]["provider"]["credential_ref"]["sha256"],
            codec::sha(provider.source_utf8().as_bytes())
        );
        server.allow_completion();
        assert!(case.execute(&mut schedule(|_| Ok(()))).unwrap());
        assert_eq!(server.count(), 1);
        assert_eq!(
            case.f.query(&case.request, "result")["seal"]["terminal_cause"],
            "completed"
        );
    }
}

#[test]
fn deterministic_encoding_failure_is_before_claim_and_explicit_same_key_retry_can_start() {
    let server = Server::new();
    let case = Case::new(&server, None);
    let mut reached_claim = false;
    {
        let mut s = schedule(|phase| {
            if matches!(phase, Phase::BeforeClaim) {
                reached_claim = true;
            }
            Ok(())
        });
        s.cap = 32;
        assert_eq!(
            case.execute(&mut s).unwrap_err(),
            Error::Invalid("owned_input_limit")
        );
    }
    assert!(!reached_claim);
    case.assert_unstarted();
    assert_eq!(server.count(), 0);
    server.allow_completion();
    assert!(case.execute(&mut schedule(|_| Ok(()))).unwrap());
    assert_eq!(server.count(), 1);
}

#[test]
fn unconfirmed_kernel_join_is_bounded_unknown_not_terminal_proof() {
    let start = Instant::now();
    assert_eq!(
        join_until(start + Duration::from_millis(10), || Ok(None::<()>)).unwrap_err(),
        Error::Unknown("local_stop_unconfirmed")
    );
    assert!(start.elapsed() < Duration::from_millis(100));
}
#[test]
fn owned_exit_frames_are_bounded_exact_and_attempt_bound() {
    let h = json!({"schema":"djinn.worker-exit.v1","execution_id":"controlled-execution","admission_sha256":"0".repeat(64),"cause":"completed","result_bytes":1,"transcript_bytes":12,"events":1});
    let mut bytes = codec::canonical(&h);
    bytes.push(b'\n');
    bytes.extend_from_slice(b"x{\"event\":1}\n");
    assert!(decode(&bytes, &json!("controlled-execution"), &"0".repeat(64)).is_ok());
    assert!(decode(&bytes, &json!("foreign-execution"), &"0".repeat(64)).is_err());
    assert!(decode(&bytes, &json!("controlled-execution"), &"1".repeat(64)).is_err());
    bytes.push(b'x');
    assert!(decode(&bytes, &json!("controlled-execution"), &"0".repeat(64)).is_err());
}
