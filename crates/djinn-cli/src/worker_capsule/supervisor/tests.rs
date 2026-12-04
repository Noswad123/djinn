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
    mpsc, Arc, Mutex,
};

const TOKEN: &str = "synthetic-test-bearer-only";
const NORMAL: &str = "worker_capsule::supervisor::tests::controlled_native_child";
const NONZERO: &str = "worker_capsule::supervisor::tests::controlled_nonzero_child";
const STOPPED: &str = "worker_capsule::supervisor::tests::controlled_stopped_child";
const EOF_MARKER: &str = "worker_capsule::supervisor::tests::controlled_eof_marker_child";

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
    if mode == "eof-marker" {
        let decoded: Result<()> = (|| {
            let mut bytes = Vec::new();
            std::io::stdin()
                .take(INPUT_CAP as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| Error::Unknown("owned_input"))?;
            let packet = codec::parse_bounded(&bytes, INPUT_CAP)?;
            dto::object(
                &packet,
                &["schema", "admission_sha256", "provider_utf8", "input"],
            )?;
            dto::check(packet["schema"] == "djinn.worker-child.v1")?;
            dto::digest(&packet["admission_sha256"])?;
            let input: LoopInput = serde_json::from_value(packet["input"].clone())
                .map_err(|_| Error::Invalid("owned_input"))?;
            Provider::parse(
                dto::text(&packet["provider_utf8"])?.as_bytes(),
                &input.payload["provider"],
            )?;
            fs::write(
                input.store.join("runnable-eof-marker"),
                b"Valid input EOF released",
            )
            .map_err(|_| Error::Unknown("owned_output"))?;
            Ok(())
        })();
        std::process::exit(if decoded.is_ok() { 0 } else { 2 });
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
#[test]
fn controlled_eof_marker_child() {
    child_entry("eof-marker");
}

type FinalWrite = Box<dyn FnMut(&mut UnixStream, u8) -> std::io::Result<usize>>;
type ReleaseEof = Box<dyn FnMut(&mut UnixStream) -> std::io::Result<()>>;

struct TestSchedule<F> {
    entry: &'static str,
    hook: F,
    cap: usize,
    budget: Duration,
    signal: Signal,
    write_final: FinalWrite,
    release_eof: ReleaseEof,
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
    fn signal(&self) -> Signal {
        self.signal.clone()
    }
    fn write_final(&mut self, socket: &mut UnixStream, last: u8) -> std::io::Result<usize> {
        (self.write_final)(socket, last)
    }
    fn release_eof(&mut self, socket: &mut UnixStream) -> std::io::Result<()> {
        (self.release_eof)(socket)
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
        signal: Arc::new(signal_group),
        write_final: Box::new(|socket, last| socket.write(&[last])),
        release_eof: Box::new(|socket| socket.shutdown(Shutdown::Write)),
    }
}

struct Server {
    endpoint: String,
    count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    ready: Arc<Mutex<mpsc::Receiver<()>>>,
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
            ready: Arc::new(Mutex::new(ready)),
            release,
            thread: Some(thread),
        }
    }
    fn await_request(&self) {
        self.ready
            .lock()
            .unwrap()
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
        Self::with_expiry(server, padding, codec::SAFE_UINT)
    }
    fn with_expiry(server: &Server, padding: Option<bool>, expires: u64) -> Self {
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
        let mut doc = consent_document(&r);
        doc["expires_unix_ms"] = expires.into();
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
    fn assert_spent(&self) {
        let before = fs::read(self.f.store.join("authority.json")).unwrap();
        assert!(!self
            .execute(&mut schedule(|_| panic!("spent release retried")))
            .unwrap());
        assert_eq!(
            Authority::mutate(&self.f.store, &self.request, &self.consent, true).unwrap(),
            self.receipt
        );
        let mut fresh = self.request.clone();
        fresh["request_id"] = "fresh-admit-cannot-retry-release".into();
        assert_eq!(
            Authority::mutate(&self.f.store, &fresh, &self.consent, true).unwrap()["outcome"],
            "conflict"
        );
        assert_eq!(
            fs::read(self.f.store.join("authority.json")).unwrap(),
            before
        );
        let state = codec::parse_bounded(&before, 32 << 20).unwrap();
        assert_eq!(state["body"]["attempts"][0]["start_intent"], true);
        assert!(state["body"]["attempts"][0]["owner_sha256"].is_string());
        assert_eq!(self.receipt["facts"]["execution_authorized"], true);
    }
}

#[test]
fn supervisor_final_byte_then_shutdown_failure_is_unknown_and_never_retries() {
    for unconfirmed_join in [false, true] {
        let server = Server::new();
        let case = Case::new(&server, None);
        let mut child = None;
        let mut claims = 0;
        let mut releases = 0;
        let writes = Arc::new(AtomicUsize::new(0));
        let eofs = Arc::new(AtomicUsize::new(0));
        let signals = Arc::new(AtomicUsize::new(0));
        let write_count = writes.clone();
        let eof_count = eofs.clone();
        let signal_count = signals.clone();
        let ready = server.ready.clone();
        let completion = server.release.clone();
        let result = {
            let mut s = schedule(|phase| {
                match phase {
                    Phase::AfterClaim => claims += 1,
                    Phase::AfterSpawn { pid } => {
                        assert!(child.replace(pid).is_none(), "duplicate child spawn");
                    }
                    Phase::BeforeInputRelease => releases += 1,
                    _ => {}
                }
                Ok(())
            });
            s.write_final = Box::new(move |socket, last| {
                assert_eq!(last, b'}');
                assert_eq!(write_count.fetch_add(1, Ordering::SeqCst), 0);
                let n = socket.write(&[last])?;
                assert_eq!(n, 1, "required final byte really reached the socket");
                Ok(n)
            });
            s.release_eof = Box::new(move |_| {
                assert_eq!(eof_count.fetch_add(1, Ordering::SeqCst), 0);
                // No EOF here: the production error path must supply cleanup EOF
                // after the real final-byte write has made release ambiguous.
                Err(std::io::Error::from_raw_os_error(libc::EIO))
            });
            s.signal = Arc::new(move |pid| {
                let call = signal_count.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    ready
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(3))
                        .unwrap();
                    if unconfirmed_join {
                        // A real provider exchange is stalled, not an inert child.
                        // Fail the first stop so its bounded join stays unknown.
                        return Err(std::io::Error::from_raw_os_error(libc::EPERM));
                    }
                } else {
                    assert!(unconfirmed_join);
                    assert_eq!(call, 1);
                }
                completion.send(()).unwrap();
                let info = await_child(pid, false);
                assert_eq!(info.si_code, libc::CLD_EXITED);
                // SAFETY: WNOWAIT reported this owned child's normal exit.
                assert_eq!(unsafe { info.si_status() }, 0);
                // No kill: let Owned reap a genuinely completed actual runtime.
                Err(std::io::Error::from_raw_os_error(libc::EPERM))
            });
            case.execute(&mut s)
        };
        assert_eq!(
            result.unwrap_err(),
            if unconfirmed_join {
                Error::Unknown("local_stop_unconfirmed")
            } else {
                Error::Unknown("owned_channel")
            }
        );
        assert_eq!(claims, 1);
        assert_eq!(releases, 1);
        assert_eq!(writes.load(Ordering::SeqCst), 1);
        assert_eq!(eofs.load(Ordering::SeqCst), 1);
        assert_eq!(
            signals.load(Ordering::SeqCst),
            if unconfirmed_join { 2 } else { 1 }
        );
        assert_eq!(server.count(), 1, "ambiguous release really executed once");
        assert!(!Path::new(&format!("/proc/{}", child.unwrap())).exists());
        let o = case.observation();
        assert_eq!(
            o["local_termination"],
            if unconfirmed_join {
                "not_observed"
            } else {
                "observed"
            }
        );
        assert_eq!(
            o["terminal_cause"],
            if unconfirmed_join {
                Value::Null
            } else {
                json!("unknown")
            }
        );
        assert!(o["result_ref"].is_null());
        let result = case.f.query(&case.request, "result");
        assert_eq!(result["outcome"], "not_available");
        assert!(
            result["seal"].is_null(),
            "complete child frame must not manufacture a seal after release uncertainty"
        );
        let state = codec::parse_bounded(
            &fs::read(case.f.store.join("authority.json")).unwrap(),
            32 << 20,
        )
        .unwrap();
        assert_eq!(
            state["body"]["attempts"][0]["task"]["capacity_held"],
            unconfirmed_join
        );
        case.assert_spent();
        assert_eq!(server.count(), 1);
    }
}

#[test]
fn supervisor_final_byte_wouldblock_closes_prefix_before_failed_signal_without_retry() {
    for entry in [EOF_MARKER, NORMAL] {
        let server = Server::new();
        let case = Case::new(&server, None);
        let mut child = None;
        let mut claims = 0;
        let mut releases = 0;
        let writes = Arc::new(AtomicUsize::new(0));
        let signals = Arc::new(AtomicUsize::new(0));
        let write_count = writes.clone();
        let signal_count = signals.clone();
        let result = {
            let mut s = schedule(|phase| {
                match phase {
                    Phase::AfterClaim => claims += 1,
                    Phase::AfterSpawn { pid } => {
                        assert!(child.replace(pid).is_none(), "duplicate child spawn");
                    }
                    Phase::BeforeInputRelease => {
                        releases += 1;
                        let pid = child.unwrap();
                        // SAFETY: keep only our still-unreaped child stopped so
                        // the failed-signal path cannot lose to an earlier exit.
                        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGSTOP) }, 0);
                        await_child(pid, true);
                    }
                    _ => {}
                }
                Ok(())
            });
            s.entry = entry;
            s.write_final = Box::new(move |_, last| {
                assert_eq!(last, b'}');
                assert_eq!(write_count.fetch_add(1, Ordering::SeqCst), 0);
                Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))
            });
            s.release_eof = Box::new(|_| panic!("WouldBlock must not reach release EOF"));
            s.signal = Arc::new(move |pid| {
                signal_count.fetch_add(1, Ordering::SeqCst);
                // No test-side socket shutdown or SIGKILL. The resumed child
                // must see the supervisor's cleanup EOF BEFORE this hook returns.
                // SAFETY: only Owned's still-unreaped child is resumed.
                assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGCONT) }, 0);
                let info = await_child(pid, false);
                assert_eq!(info.si_code, libc::CLD_EXITED);
                // SAFETY: WNOWAIT reported this owned child's strict parse exit.
                assert_eq!(unsafe { info.si_status() }, 2);
                Err(std::io::Error::from_raw_os_error(libc::EPERM))
            });
            case.execute(&mut s)
        };
        assert_eq!(result.unwrap_err(), Error::Unknown("owned_input_closed"));
        assert_eq!(claims, 1);
        assert_eq!(releases, 1);
        assert_eq!(writes.load(Ordering::SeqCst), 1);
        assert_eq!(signals.load(Ordering::SeqCst), 1);
        assert!(!Path::new(&format!("/proc/{}", child.unwrap())).exists());
        assert!(!case.f.store.join("runnable-eof-marker").exists());
        assert_eq!(server.count(), 0);
        let o = case.observation();
        assert_eq!(o["local_termination"], "observed");
        assert_eq!(o["terminal_cause"], "unknown");
        assert!(o["result_ref"].is_null());
        assert_eq!(
            case.f.query(&case.request, "result")["outcome"],
            "not_available"
        );
        case.assert_spent();
        assert_eq!(server.count(), 0);
    }
}

#[test]
fn denied_prefix_cannot_run_even_when_owned_group_kill_returns_eperm() {
    for entry in [EOF_MARKER, NORMAL] {
        for denial in ["revoked", "cancelled", "deadline", "drop"] {
            let server = Server::new();
            let case = Case::new(&server, None);
            let mut child = None;
            let calls = Arc::new(AtomicUsize::new(0));
            let signals = calls.clone();
            let result = {
                let mut s = schedule(|phase| {
                    match phase {
                        Phase::AfterSpawn { pid } => child = Some(pid),
                        Phase::BeforeInputRelease => {
                            let pid = child.unwrap();
                            // Keep the owned child stopped until the injected
                            // failed kill, so the signal path cannot be skipped.
                            // SAFETY: this still-unreaped child belongs to this run.
                            assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGSTOP) }, 0);
                            await_child(pid, true);
                            match denial {
                                "revoked" => {
                                    let mut doc =
                                        codec::parse(&fs::read(&case.consent.0).unwrap()).unwrap();
                                    doc["revoked"] = true.into();
                                    fs::write(&case.consent.0, codec::canonical(&doc)).unwrap();
                                }
                                "cancelled" => {
                                    case.cancel();
                                }
                                "deadline" => std::thread::sleep(Duration::from_millis(1100)),
                                _ => return Err(Error::Unknown("test_abort_before_release")),
                            }
                        }
                        _ => {}
                    }
                    Ok(())
                });
                s.entry = entry;
                if denial == "deadline" {
                    s.budget = Duration::from_secs(1);
                }
                s.signal = Arc::new(move |pid| {
                    signals.fetch_add(1, Ordering::SeqCst);
                    // Resume only our owned stopped child. No SIGKILL is sent:
                    // it must exit on strict rejection of the incomplete input.
                    // SAFETY: Owned retains the unreaped Child during this hook.
                    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGCONT) }, 0);
                    Err(std::io::Error::from_raw_os_error(libc::EPERM))
                });
                case.execute(&mut s)
            };
            assert_eq!(calls.load(Ordering::SeqCst), 1, "{entry}/{denial}");
            assert!(!Path::new(&format!("/proc/{}", child.unwrap())).exists());
            assert!(!case.f.store.join("runnable-eof-marker").exists());
            assert_eq!(server.count(), 0);
            let o = case.observation();
            if denial == "drop" {
                assert_eq!(
                    result.unwrap_err(),
                    Error::Unknown("test_abort_before_release")
                );
                assert_eq!(o["local_termination"], "not_observed");
                assert!(o["terminal_cause"].is_null());
            } else {
                if denial == "revoked" {
                    assert_eq!(result.unwrap_err(), Error::Invalid("consent_denied"));
                } else {
                    assert!(result.unwrap());
                }
                assert_eq!(o["local_termination"], "observed");
                assert_eq!(
                    o["terminal_cause"],
                    if denial == "revoked" {
                        "unknown"
                    } else {
                        denial
                    }
                );
            }
            assert!(o["result_ref"].is_null());
        }
    }
}

#[test]
fn failed_denial_join_keeps_claim_unknown_and_held_even_if_drop_later_reaps() {
    let server = Server::new();
    let case = Case::new(&server, None);
    let mut child = None;
    let calls = Arc::new(AtomicUsize::new(0));
    let signals = calls.clone();
    let result = {
        let mut s = schedule(|phase| {
            match phase {
                Phase::AfterSpawn { pid } => child = Some(pid),
                Phase::BeforeInputRelease => {
                    let pid = child.unwrap();
                    // SAFETY: this still-unreaped child belongs to the supervisor.
                    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGSTOP) }, 0);
                    await_child(pid, true);
                    case.cancel();
                }
                _ => {}
            }
            Ok(())
        });
        s.signal = Arc::new(move |pid| {
            if signals.fetch_add(1, Ordering::SeqCst) == 0 {
                // Leave the child stopped: the first bounded join must fail.
                Err(std::io::Error::from_raw_os_error(libc::EPERM))
            } else {
                // Drop still owns this Child and must clean it up, not adopt it.
                signal_group(pid)
            }
        });
        case.execute(&mut s)
    };
    assert_eq!(
        result.unwrap_err(),
        Error::Unknown("local_stop_unconfirmed")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(!Path::new(&format!("/proc/{}", child.unwrap())).exists());
    assert_eq!(server.count(), 0);
    let o = case.observation();
    assert_eq!(o["local_termination"], "not_observed");
    assert!(o["terminal_cause"].is_null());
    assert!(o["result_ref"].is_null());
    let state = codec::parse_bounded(
        &fs::read(case.f.store.join("authority.json")).unwrap(),
        32 << 20,
    )
    .unwrap();
    assert_eq!(state["body"]["attempts"][0]["start_intent"], true);
    assert_eq!(state["body"]["attempts"][0]["task"]["capacity_held"], true);
    assert!(!case
        .execute(&mut schedule(|_| panic!("failed join retried")))
        .unwrap());
}

#[test]
fn valid_packet_completes_strict_probe_and_actual_driver_exactly_once() {
    for entry in [EOF_MARKER, NORMAL] {
        let server = Server::new();
        let case = Case::new(&server, None);
        let mut child = None;
        server.allow_completion();
        let result = {
            let mut s = schedule(|phase| {
                if let Phase::AfterSpawn { pid } = phase {
                    child = Some(pid);
                }
                Ok(())
            });
            s.entry = entry;
            case.execute(&mut s)
        };
        assert!(!Path::new(&format!("/proc/{}", child.unwrap())).exists());
        if entry == EOF_MARKER {
            // The probe deliberately emits no exit frame, only its post-decode marker.
            assert_eq!(result.unwrap_err(), Error::Unknown("owned_output_invalid"));
            assert!(case.f.store.join("runnable-eof-marker").exists());
            assert_eq!(server.count(), 0);
        } else {
            assert!(result.unwrap());
            assert_eq!(server.count(), 1);
            assert_eq!(case.observation()["terminal_cause"], "completed");
        }
        let terminal = case.observation();
        assert!(!case
            .execute(&mut schedule(|_| panic!("valid release repeated")))
            .unwrap());
        assert_eq!(case.observation(), terminal);
    }
}

#[test]
fn final_byte_release_is_one_shot_and_deadline_or_wouldblock_never_completes_json() {
    for failure in ["none", "deadline", "wouldblock"] {
        let (mut socket, mut peer) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        socket.write_all(b"{").unwrap();
        let mut written = 1;
        if failure == "wouldblock" {
            loop {
                match socket.write(b" ") {
                    Ok(n) => {
                        assert_ne!(n, 0);
                        written += n;
                        assert!(written < INPUT_CAP);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("fill bounded socket: {e}"),
                }
            }
        }
        let deadline = Instant::now()
            + if failure == "deadline" {
                Duration::ZERO
            } else {
                Duration::from_secs(1)
            };
        let result = release_input(&mut socket, b'}', deadline, &mut schedule(|_| Ok(())));
        socket.shutdown(Shutdown::Write).unwrap();
        let mut bytes = Vec::new();
        peer.read_to_end(&mut bytes).unwrap();
        if failure == "none" {
            result.unwrap();
            assert_eq!(bytes, b"{}");
            assert!(codec::parse(&bytes).is_ok());
        } else {
            assert_eq!(
                result.unwrap_err(),
                if failure == "deadline" {
                    Error::Invalid("deadline")
                } else {
                    Error::Unknown("owned_input_closed")
                }
            );
            assert_eq!(bytes.len(), written);
            assert!(codec::parse_bounded(&bytes, INPUT_CAP).is_err());
            assert!(!bytes.contains(&b'}'));
        }
    }
}

#[test]
fn current_file_consent_drift_withholds_eof_and_reaps_at_supervisor_barriers() {
    for boundary in 0..4 {
        for change in [
            "expired",
            "revoked",
            "replacement",
            "authority",
            "workspace",
            "epoch",
            "unavailable",
        ] {
            let server = Server::new();
            let case = Case::new(&server, None);
            let original = fs::read(&case.consent.0).unwrap();
            let mut child = None;
            let mut changed = false;
            let mut claimed = false;
            let result = {
                let mut s = schedule(|phase| {
                    if matches!(phase, Phase::AfterClaim) {
                        claimed = true;
                    }
                    if let Phase::AfterSpawn { pid } = phase {
                        child = Some(pid);
                    }
                    let at_boundary = matches!(
                        (boundary, phase),
                        (0, Phase::BeforeClaim)
                            | (1, Phase::AfterClaim)
                            | (2, Phase::AfterSpawn { .. })
                            | (3, Phase::BeforeInputRelease)
                    );
                    if at_boundary && !changed {
                        changed = true;
                        if change == "unavailable" {
                            fs::remove_file(&case.consent.0).unwrap();
                        } else {
                            let mut doc = codec::parse(&original).unwrap();
                            match change {
                                "expired" => doc["expires_unix_ms"] = 1.into(),
                                "revoked" => doc["revoked"] = true.into(),
                                "replacement" => doc["authorization_id"] = "replacement".into(),
                                "authority" => {
                                    doc["authority_id"] = "foreign".into();
                                    doc["caller"]["authority_id"] = "foreign".into();
                                }
                                "workspace" => doc["workspace_id"] = "foreign".into(),
                                "epoch" => doc["epoch"] = "foreign".into(),
                                _ => unreachable!(),
                            }
                            fs::write(&case.consent.0, codec::canonical(&doc)).unwrap();
                        }
                    }
                    Ok(())
                });
                s.entry = EOF_MARKER;
                case.execute(&mut s)
            };
            assert!(changed);
            assert!(result.is_err(), "{boundary}/{change}");
            assert_eq!(claimed, boundary != 0);
            assert_eq!(server.count(), 0);
            assert!(!case.f.store.join("runnable-eof-marker").exists());
            if let Some(pid) = child {
                assert!(!Path::new(&format!("/proc/{pid}")).exists());
            }
            if boundary == 0 {
                case.assert_unstarted();
            } else {
                let o = case.observation();
                assert_eq!(o["local_termination"], "observed");
                assert_eq!(o["terminal_cause"], "unknown");
                assert!(o["result_ref"].is_null());
                // Restoring consent does not restore a spent claim or admission.
                fs::write(&case.consent.0, &original).unwrap();
                fs::set_permissions(&case.consent.0, fs::Permissions::from_mode(0o600)).unwrap();
                let before = fs::read(case.f.store.join("authority.json")).unwrap();
                assert!(!case
                    .execute(&mut schedule(|_| panic!("spent claim retried")))
                    .unwrap());
                assert_eq!(
                    Authority::mutate(&case.f.store, &case.request, &case.consent, true).unwrap(),
                    case.receipt
                );
                let mut fresh = case.request.clone();
                fresh["request_id"] = "fresh-admit-must-not-restart".into();
                assert_ne!(
                    Authority::mutate(&case.f.store, &fresh, &case.consent, true).unwrap()
                        ["outcome"],
                    "admitted"
                );
                assert_eq!(
                    codec::parse_bounded(&before, 32 << 20).unwrap()["body"]["attempts"],
                    codec::parse_bounded(
                        &fs::read(case.f.store.join("authority.json")).unwrap(),
                        32 << 20
                    )
                    .unwrap()["body"]["attempts"]
                );
            }
        }
    }
}

#[test]
fn current_resolver_binding_mismatch_withholds_owned_native_eof() {
    use super::super::consent::Binding;
    use std::cell::Cell;

    struct Current<'a> {
        case: &'a Case,
        field: &'static str,
        changed: Cell<bool>,
        resolutions: Cell<usize>,
    }
    impl Consent for Current<'_> {
        fn caller(&self, caller: &Value, now: u64) -> Result<Binding> {
            self.case.consent.caller(caller, now)
        }
        fn admission(&self, request: &Value, now: u64) -> Result<()> {
            self.case.consent.admission(request, now)
        }
        fn resolve_admission(&self, request: &Value, now: u64) -> Result<Binding> {
            assert_eq!(*request, self.case.request);
            self.resolutions.set(self.resolutions.get() + 1);
            let mut binding = self.case.consent.resolve_admission(request, now)?;
            if self.changed.get() {
                match self.field {
                    "authority" => binding.authority_id = "foreign".into(),
                    "workspace" => binding.workspace_id = "foreign".into(),
                    _ => binding.epoch = "foreign".into(),
                }
            }
            Ok(binding)
        }
    }
    for field in ["authority", "workspace", "epoch"] {
        let server = Server::new();
        let case = Case::new(&server, None);
        let consent = Current {
            case: &case,
            field,
            changed: Cell::new(false),
            resolutions: Cell::new(0),
        };
        let mut child = None;
        let result = {
            let mut s = schedule(|phase| {
                match phase {
                    Phase::AfterClaim => consent.changed.set(true),
                    Phase::AfterSpawn { pid } => child = Some(pid),
                    _ => {}
                }
                Ok(())
            });
            s.entry = EOF_MARKER;
            execute_scheduled(
                &case.f.store,
                &case.request,
                &case.receipt,
                &case.provider,
                &consent,
                &mut s,
            )
        };
        assert_eq!(
            result.unwrap_err(),
            Error::Invalid("authority_binding_mismatch")
        );
        assert_eq!(consent.resolutions.get(), 2);
        assert!(!Path::new(&format!("/proc/{}", child.unwrap())).exists());
        assert!(!case.f.store.join("runnable-eof-marker").exists());
        assert_eq!(server.count(), 0);
        assert_eq!(case.observation()["local_termination"], "observed");
        assert_eq!(case.observation()["terminal_cause"], "unknown");
    }
}

#[test]
fn unchanged_document_expiring_after_claim_is_checked_at_current_release_time() {
    for boundary in 1..4 {
        let server = Server::new();
        let expires = super::super::authority::now() + 1000;
        let case = Case::with_expiry(&server, None, expires);
        let original = fs::read(&case.consent.0).unwrap();
        let mut child = None;
        let result = {
            let mut s = schedule(|phase| {
                if let Phase::AfterSpawn { pid } = phase {
                    child = Some(pid);
                }
                if matches!(
                    (boundary, phase),
                    (1, Phase::AfterClaim)
                        | (2, Phase::AfterSpawn { .. })
                        | (3, Phase::BeforeInputRelease)
                ) {
                    while super::super::authority::now() < expires {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                }
                Ok(())
            });
            s.entry = EOF_MARKER;
            case.execute(&mut s)
        };
        assert_eq!(result.unwrap_err(), Error::Invalid("consent_denied"));
        assert_eq!(fs::read(&case.consent.0).unwrap(), original);
        assert!(!Path::new(&format!("/proc/{}", child.unwrap())).exists());
        assert!(!case.f.store.join("runnable-eof-marker").exists());
        assert_eq!(server.count(), 0);
        assert_eq!(case.observation()["local_termination"], "observed");
        assert_eq!(case.observation()["terminal_cause"], "unknown");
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
        s.entry = EOF_MARKER;
        assert!(case.execute(&mut s).unwrap());
    }
    assert_eq!(server.count(), 0);
    assert!(!case.f.store.join("runnable-eof-marker").exists());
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
            let terminal = case.observation();
            assert!(!case
                .execute(&mut schedule(|_| panic!("release-first race retried")))
                .unwrap());
            case.assert_ack_unchanged(&c, &ack);
            assert_eq!(case.observation(), terminal);
            assert_eq!(server.count(), 1);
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
        assert_eq!(packet.first(), Some(&b'{'));
        assert_eq!(packet.last(), Some(&b'}'));
        assert!(codec::parse_bounded(&packet, INPUT_CAP).is_ok());
        assert!(codec::parse_bounded(&packet[..packet.len() - 1], INPUT_CAP).is_err());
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
