#![cfg(target_os = "linux")]
#![deny(warnings, clippy::all)]
//! Real CLI, synthetic stores only. No provider/auth/config/UI discovery allowed.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        assert!(base.starts_with(PathBuf::from(
            std::env::var_os("DJINN_CAPSULE_TEST_DISK_ROOT").expect("disk-backed test root")
        )));
        let path = base.join(format!(
            "capsule-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
    fn write(&self, name: &str, v: &Value) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, serde_json::to_vec(v).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    }
    fn run(&self, verb: &str, request: Option<&Value>, consent: Option<&Value>) -> (i32, Value) {
        self.run_provider(verb, request, consent, None)
    }
    fn command(
        &self,
        verb: &str,
        request: Option<&Value>,
        consent: Option<&Value>,
        provider: Option<&Value>,
    ) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_djinn"));
        cmd.env_clear()
            .env("HOME", self.0.join("absent-home"))
            .env("XDG_CACHE_HOME", self.0.join("absent-cache"))
            .env("XDG_CONFIG_HOME", self.0.join("absent-config"))
            .env("XDG_DATA_HOME", self.0.join("absent-data"))
            .env("PATH", self.0.join("no-programs"))
            .env("DJINN_UI_BIN", self.0.join("must-not-start"))
            .current_dir(&self.0)
            .args(["worker", verb])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(r) = request {
            cmd.arg("--store")
                .arg(self.0.join("authority"))
                .arg("--request")
                .arg(self.write("request.json", r));
        }
        if let Some(c) = consent {
            cmd.arg("--consent").arg(self.write("consent.json", c));
        }
        if let Some(p) = provider {
            cmd.arg("--provider-file")
                .arg(self.write("provider.json", p));
        }
        cmd
    }
    fn run_provider(
        &self,
        verb: &str,
        request: Option<&Value>,
        consent: Option<&Value>,
        provider: Option<&Value>,
    ) -> (i32, Value) {
        let child = self
            .command(verb, request, consent, provider)
            .spawn()
            .unwrap();
        self.wait(child)
    }
    fn wait(&self, mut child: std::process::Child) -> (i32, Value) {
        self.wait_for(&mut child, Duration::from_secs(5))
    }
    fn wait_for(&self, child: &mut std::process::Child, budget: Duration) -> (i32, Value) {
        let deadline = Instant::now() + budget;
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("worker CLI exceeded controlled deadline");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        use std::io::Read;
        let status = child.wait().unwrap();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        child
            .stdout
            .take()
            .unwrap()
            .take(1048578)
            .read_to_end(&mut stdout)
            .unwrap();
        child
            .stderr
            .take()
            .unwrap()
            .take(65537)
            .read_to_end(&mut stderr)
            .unwrap();
        assert!(stderr.is_empty(), "{}", String::from_utf8_lossy(&stderr));
        assert!(stdout.len() <= 1048577);
        for p in [
            "absent-home",
            "absent-cache",
            "absent-config",
            "absent-data",
        ] {
            assert!(!self.0.join(p).exists(), "CLI initialized {p}");
        }
        (
            status.code().unwrap(),
            serde_json::from_slice(&stdout).unwrap(),
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("owned CLI fixture cleanup");
    }
}
fn caller() -> Value {
    json!({"authority_id":"test-authority","run_id":"test-run","assignment_id":"test-assignment","attempt_id":"test-attempt"})
}

fn expected_flags(f: &Fixture) -> Vec<String> {
    let m = fs::metadata(f.0.join("authority")).unwrap();
    [
        "--expected-authority-id".into(),
        "test-authority".into(),
        "--expected-workspace-id".into(),
        "test-workspace".into(),
        "--expected-epoch".into(),
        "test-epoch".into(),
        "--expected-store-device".into(),
        m.dev().to_string(),
        "--expected-store-inode".into(),
        m.ino().to_string(),
    ]
    .into()
}

#[test]
fn selected_read_flags_are_all_or_none_canonical_and_no_effect() {
    let f = Fixture::new();
    let (_, receipt) = f.run("reserve", Some(&reserve()), Some(&consent()));
    let flags = expected_flags(&f);
    let before = stamp(&f.0.join("authority"));
    for verb in ["lookup", "inspect", "result", "result-read"] {
        let q = match verb {
            "lookup" => {
                json!({"contract":"coven-djinn-pilot.v1","caller":caller(),"target_operation":"reserve","request_id":"test-reserve"})
            }
            "result-read" => {
                let q = selector(&receipt);
                json!({"contract":"djinn.worker-result-read.v1","caller":caller(),
                "reservation_ref":q["reservation_ref"],"seal_ref":{"id":"unknown","sha256":"0".repeat(64)},
                "artifact_ref":{"id":"unknown","sha256":"0".repeat(64)},"offset":0,"max_bytes":16})
            }
            _ => selector(&receipt),
        };
        let command = || {
            let mut cmd = f.command(verb, Some(&q), None, None);
            if verb == "result-read" {
                cmd.arg("--trust-local-controller");
            }
            cmd
        };
        let mut cmd = command();
        cmd.args(&flags);
        let (code, value) = f.wait(cmd.spawn().unwrap());
        assert_eq!(
            code,
            if matches!(verb, "lookup" | "inspect") {
                0
            } else {
                2
            }
        );
        assert_eq!(
            value["outcome"],
            if matches!(verb, "lookup" | "inspect") {
                "found"
            } else {
                "not_available"
            }
        );
        for index in 0..5 {
            let mut cmd = command();
            cmd.args(&flags[index * 2..index * 2 + 2]);
            let output = cmd.output().unwrap();
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            assert!(!output.stderr.is_empty());
        }
        for (index, invalid) in [
            (1, ""),
            (3, ""),
            (5, ""),
            (7, "01"),
            (7, "+1"),
            (9, "18446744073709551616"),
            (9, "-0"),
        ] {
            let mut changed = flags.clone();
            changed[index] = invalid.into();
            let mut cmd = command();
            // Equals-form keeps malformed signed values inside the argument,
            // rather than exercising clap's unknown-option handling.
            for pair in changed.chunks(2) {
                cmd.arg(format!("{}={}", pair[0], pair[1]));
            }
            let (code, value) = f.wait(cmd.spawn().unwrap());
            assert_ne!(code, 0);
            assert_eq!(value["outcome"], "invalid_request");
            if verb == "result-read" {
                assert_eq!(
                    value,
                    json!({"contract":"djinn.worker-result-read.v1","outcome":"invalid_request","reason":"schema_invalid"})
                );
            }
        }
        for index in [1, 3, 5, 7, 9] {
            let mut changed = flags.clone();
            changed[index] = if index < 7 {
                "foreign".into()
            } else {
                "0".into()
            };
            let mut cmd = command();
            cmd.args(changed);
            let (code, value) = f.wait(cmd.spawn().unwrap());
            assert_ne!(code, 0);
            assert!(value.get("bytes").is_none());
        }
        for index in [1, 3, 5] {
            for invalid in [
                "x".repeat(129),
                String::from_utf8(vec![0xc3, 0xa9]).unwrap(),
            ] {
                let mut changed = flags.clone();
                changed[index] = invalid;
                let mut cmd = command();
                cmd.args(changed);
                let (code, value) = f.wait(cmd.spawn().unwrap());
                assert_eq!(code, 1);
                assert_eq!(value["outcome"], "invalid_request");
            }
        }
    }
    assert_eq!(stamp(&f.0.join("authority")), before);
    let q = json!({"contract":"djinn.worker-result-read.v1","caller":caller(),"reservation_ref":selector(&receipt)["reservation_ref"],
        "seal_ref":{"id":"unknown","sha256":"0".repeat(64)},"artifact_ref":{"id":"unknown","sha256":"0".repeat(64)},"offset":0,"max_bytes":16});
    let mut cmd = f.command("result-read", Some(&q), None, None);
    cmd.args(&flags);
    assert_eq!(f.wait(cmd.spawn().unwrap()).1["reason"], "unauthorized");
    fs::rename(f.0.join("authority"), f.0.join("retained-authority")).unwrap();
    let mut cmd = f.command("result-read", Some(&q), None, None);
    cmd.args(&flags).arg("--trust-local-controller");
    assert_eq!(f.wait(cmd.spawn().unwrap()).1["outcome"], "unknown");
    assert!(!f.0.join("authority").exists());
}

#[test]
fn selected_reads_preserve_valid_hyphen_prefixed_binding_ids() {
    for (authority, workspace, epoch) in [
        ("-authority", "-workspace", "-epoch"),
        ("--expected-workspace-id", "--expected-epoch", "--store"),
    ] {
        let f = Fixture::new();
        let mut request = reserve();
        request["caller"]["authority_id"] = authority.into();
        let mut grant = consent();
        grant["caller"] = request["caller"].clone();
        grant["authority_id"] = authority.into();
        grant["workspace_id"] = workspace.into();
        grant["epoch"] = epoch.into();
        let (code, receipt) = f.run("reserve", Some(&request), Some(&grant));
        assert_eq!(code, 0, "{receipt}");
        assert_eq!(receipt["outcome"], "reserved");
        let mut flags = expected_flags(&f);
        flags[1] = authority.into();
        flags[3] = workspace.into();
        flags[5] = epoch.into();
        let mut selected = selector(&receipt);
        selected["caller"] = request["caller"].clone();
        let before = stamp(&f.0.join("authority"));
        for verb in ["lookup", "inspect", "result", "result-read"] {
            let q = match verb {
                "lookup" => {
                    json!({"contract":"coven-djinn-pilot.v1","caller":request["caller"],"target_operation":"reserve","request_id":request["request_id"]})
                }
                "result-read" => {
                    json!({"contract":"djinn.worker-result-read.v1","caller":request["caller"],"reservation_ref":selected["reservation_ref"],
                    "seal_ref":{"id":"unknown","sha256":"0".repeat(64)},"artifact_ref":{"id":"unknown","sha256":"0".repeat(64)},"offset":0,"max_bytes":16})
                }
                _ => selected.clone(),
            };
            let mut cmd = f.command(verb, Some(&q), None, None);
            for pair in flags.chunks(2) {
                cmd.arg(format!("{}={}", pair[0], pair[1]));
            }
            if verb == "result-read" {
                cmd.arg("--trust-local-controller");
            }
            let (code, value) = f.wait(cmd.spawn().unwrap());
            assert_eq!(
                code,
                if matches!(verb, "lookup" | "inspect") {
                    0
                } else {
                    2
                },
                "{value}"
            );
            assert_eq!(value["selector"], q);
            assert_eq!(
                value["outcome"],
                if matches!(verb, "lookup" | "inspect") {
                    "found"
                } else {
                    "not_available"
                }
            );
        }
        assert_eq!(stamp(&f.0.join("authority")), before);
    }
}

fn consent() -> Value {
    json!({"schema":"djinn.worker-local-consent.v1","authorization_id":"test-consent","authority_id":"test-authority","workspace_id":"test-workspace","epoch":"test-epoch","caller":caller(),"valid_from_unix_ms":0,"expires_unix_ms":9007199254740991u64,"revoked":false,"admission":null})
}
fn reserve() -> Value {
    json!({"contract":"coven-djinn-pilot.v1","operation":"reserve","caller":caller(),"request_id":"test-reserve","payload":{"purpose":"investigate","pool":"local-readonly","units":1}})
}
fn selector(receipt: &Value) -> Value {
    let bytes = format!(
        "coven-djinn-pilot.v1/receipt\n{}",
        serde_json::to_string(receipt).unwrap()
    );
    json!({"contract":"coven-djinn-pilot.v1","caller":caller(),"reservation_ref":{"id":receipt["facts"]["reservation_id"],"sha256":format!("{:x}",Sha256::digest(bytes.as_bytes()))}})
}
fn stamp(path: &std::path::Path) -> Vec<(PathBuf, Vec<u8>, i64, i64, i64, i64)> {
    let mut out = Vec::new();
    for e in fs::read_dir(path).unwrap() {
        let p = e.unwrap().path();
        let m = fs::metadata(&p).unwrap();
        out.push((
            p.clone(),
            fs::read(&p).unwrap(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        ));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}
#[test]
fn worker_capabilities_and_missing_authority_do_not_initialize_anything() {
    let f = Fixture::new();
    let (code, v) = f.run("capabilities", None, None);
    assert_eq!(code, 0);
    assert_eq!(v["execution"], "owned_foreground_process");
    assert_eq!(
        v["production_provider_drivers"],
        json!(["openai-compatible-chat.v1"])
    );
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 0);
    let q = json!({"contract":"coven-djinn-pilot.v1","caller":caller(),"target_operation":"reserve","request_id":"test-reserve"});
    let (code, v) = f.run("lookup", Some(&q), None);
    assert_eq!(code, 2);
    assert_eq!(v["outcome"], "unknown");
    assert!(!f.0.join("authority").exists());
}
#[test]
fn worker_cli_reserve_lookup_inspect_result_cancel_and_exact_replay() {
    let f = Fixture::new();
    let r = reserve();
    let (code, receipt) = f.run("reserve", Some(&r), Some(&consent()));
    assert_eq!(code, 0);
    assert_eq!(receipt["outcome"], "reserved");
    assert_eq!(
        f.run("reserve", Some(&r), Some(&consent())),
        (0, receipt.clone())
    );
    let q = selector(&receipt);
    let before = stamp(&f.0.join("authority"));
    let lookup = json!({"contract":"coven-djinn-pilot.v1","caller":caller(),"target_operation":"reserve","request_id":"test-reserve"});
    let (code, v) = f.run("lookup", Some(&lookup), None);
    assert_eq!(code, 0);
    assert_eq!(v["receipt"], receipt);
    assert_eq!(
        f.run("inspect", Some(&q), None).1["observation"]["state"],
        "reserved"
    );
    assert_eq!(f.run("result", Some(&q), None).0, 2);
    assert_eq!(before, stamp(&f.0.join("authority")));
    let c = json!({"contract":"coven-djinn-pilot.v1","operation":"cancel","caller":caller(),"request_id":"cancel","payload":{"reservation_ref":q["reservation_ref"],"execution_id":null}});
    let (code, ack) = f.run("cancel", Some(&c), Some(&consent()));
    assert_eq!(code, 0);
    assert_eq!(ack["facts"]["local_termination"], "observed_no_execution");
    assert_eq!(ack["facts"]["capacity_released"], true);
    assert_eq!(f.run("cancel", Some(&c), Some(&consent())), (0, ack));
    let mut changed = r;
    changed["payload"]["purpose"] = "compose".into();
    assert_eq!(f.run("reserve", Some(&changed), Some(&consent())).0, 1);
}
#[test]
fn worker_cli_strict_invalid_and_unauthorized_have_no_authority_effects() {
    let f = Fixture::new();
    let mut r = reserve();
    r["human_acceptance"] = "accepted".into();
    assert_eq!(f.run("reserve", Some(&r), Some(&consent())).0, 1);
    assert!(!f.0.join("authority").exists());
    let mut c = consent();
    c["revoked"] = true.into();
    assert_eq!(f.run("reserve", Some(&reserve()), Some(&c)).0, 1);
    assert!(!f.0.join("authority").exists());
}

#[test]
fn result_read_cli_opt_in_closed_errors_unavailable_and_legacy_capabilities() {
    let f = Fixture::new();
    // No flag: no request or store is opened, even though neither exists.
    let mut cmd = f.command("result-read", None, None, None);
    cmd.arg("--store")
        .arg(f.0.join("absent-authority"))
        .arg("--request")
        .arg(f.0.join("absent-request"));
    assert_eq!(
        f.wait(cmd.spawn().unwrap()),
        (
            1,
            json!({"contract":"djinn.worker-result-read.v1","outcome":"invalid_request","reason":"unauthorized"})
        )
    );
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 0);
    let (code, reserved) = f.run("reserve", Some(&reserve()), Some(&consent()));
    assert_eq!(code, 0);
    let mut q = selector(&reserved);
    q["contract"] = "djinn.worker-result-read.v1".into();
    q["seal_ref"] = json!({"id":"pending","sha256":"0".repeat(64)});
    q["artifact_ref"] = json!({"id":"pending","sha256":"0".repeat(64)});
    q["offset"] = 0.into();
    q["max_bytes"] = 16384.into();
    let before = stamp(&f.0.join("authority"));
    let mut cmd = f.command("result-read", Some(&q), None, None);
    cmd.arg("--trust-local-controller");
    let (code, v) = f.wait(cmd.spawn().unwrap());
    assert_eq!(code, 2);
    assert_eq!(
        v,
        json!({"contract":"djinn.worker-result-read.v1","selector":q,"outcome":"not_available","total_bytes":null,"bytes":null,"next_offset":null,"complete":null})
    );
    assert_eq!(stamp(&f.0.join("authority")), before);
    let mut cmd = f.command("result-read", Some(&q), None, None);
    cmd.arg("--trust-local-controller");
    let raw =
        serde_json::to_string(&q)
            .unwrap()
            .replacen("\"offset\":0", "\"offset\":0,\"offset\":0", 1);
    fs::write(f.0.join("request.json"), raw).unwrap();
    assert_eq!(
        f.wait(cmd.spawn().unwrap()),
        (
            1,
            json!({"contract":"djinn.worker-result-read.v1","outcome":"invalid_request","reason":"schema_invalid"})
        )
    );
    let mut cmd = f.command("result-read", Some(&q), None, None);
    cmd.arg("--trust-local-controller");
    fs::write(f.0.join("authority/authority.json"), b"corrupt").unwrap();
    assert_eq!(
        f.wait(cmd.spawn().unwrap()),
        (
            2,
            json!({"contract":"djinn.worker-result-read.v1","outcome":"unknown","reason":"authority_unavailable"})
        )
    );
    let (_, caps) = f.run("capabilities", None, None);
    assert_eq!(
        caps["commands"],
        json!([
            "capabilities",
            "reserve",
            "admit",
            "lookup",
            "inspect",
            "cancel",
            "result"
        ])
    );
    assert_eq!(caps["schema"], "djinn.worker-capabilities.v1");
    assert_eq!(caps["native_qualification"], "unestablished");
}

#[test]
fn worker_cli_admit_rejects_production_driver_without_source_or_provider_effects() {
    let f = Fixture::new();
    let (_, reserved) = f.run("reserve", Some(&reserve()), Some(&consent()));
    let fixture: Value = serde_json::from_slice(include_bytes!(
        "../src/worker_capsule/pilot-contract-v1-vectors.json"
    ))
    .unwrap();
    let mut r = fixture["chain"]["admit_request"].clone();
    r["caller"] = caller();
    r["payload"]["reservation_ref"] = selector(&reserved)["reservation_ref"].clone();
    // This source does not exist: unsupported driver admission must not even
    // resolve it, much less fall back to ordinary session/provider machinery.
    r["payload"]["policy"]["read_roots"] = json!([f.0.join("absent-source").to_str().unwrap()]);
    let p = &r["payload"];
    let policy_bytes = format!(
        "coven-djinn-pilot.v1/policy\n{}",
        serde_json::to_string(&p["policy"]).unwrap()
    );
    let mut c = consent();
    c["admission"] = json!({"assignment_revision":p["assignment_revision"],"context_sha256":p["context_sha256"],"inputs_sha256":p["inputs_sha256"],"policy_sha256":format!("{:x}",Sha256::digest(policy_bytes.as_bytes())),"provider":p["provider"]});
    r["payload"]["authorization_ref"] = json!({"id":c["authorization_id"],"sha256":format!("{:x}",Sha256::digest(serde_json::to_vec(&c).unwrap()))});
    let (code, receipt) = f.run("admit", Some(&r), Some(&c));
    assert_eq!(code, 1);
    assert_eq!(receipt["reason"], "provider_driver_unsupported");
    assert_eq!(f.run("admit", Some(&r), Some(&c)), (1, receipt));
    assert_eq!(
        f.run("inspect", Some(&selector(&reserved)), None).1["observation"]["state"],
        "reserved"
    );
    assert!(!f.0.join("absent-source").exists());
}

const FAKE_TOKEN: &str = "synthetic-test-bearer-only";
enum Reply {
    Json(Value),
    Raw(Vec<u8>),
    Stall,
}
struct Server {
    endpoint: String,
    requests: std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Server {
    fn new(replies: Vec<Reply>) -> Self {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = requests.clone();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut replies: std::collections::VecDeque<_> = replies.into();
            while !stopped.load(Ordering::SeqCst) {
                let (mut stream, _) = match listener.accept() {
                    Ok(s) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(e) => panic!("owned listener: {e}"),
                };
                stream
                    .set_read_timeout(Some(Duration::from_millis(100)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut header_len = None;
                let mut total = None;
                loop {
                    if stopped.load(Ordering::SeqCst) {
                        return;
                    }
                    let mut buf = [0u8; 8192];
                    let n = match stream.read(&mut buf) {
                        Ok(n) => n,
                        Err(e)
                            if [std::io::ErrorKind::WouldBlock, std::io::ErrorKind::TimedOut]
                                .contains(&e.kind()) =>
                        {
                            continue
                        }
                        Err(_) => break,
                    };
                    if n == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buf[..n]);
                    assert!(bytes.len() < (2 << 20) + 65536);
                    if header_len.is_none() {
                        if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                            let h = std::str::from_utf8(&bytes[..i]).unwrap();
                            assert!(h
                                .to_ascii_lowercase()
                                .contains(&format!("authorization: bearer {FAKE_TOKEN}")));
                            let len = h
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .map(|n| n.trim().parse::<usize>().unwrap())
                                })
                                .unwrap();
                            header_len = Some(i + 4);
                            total = Some(i + 4 + len);
                        }
                    }
                    if total.is_some_and(|n| bytes.len() >= n) {
                        break;
                    }
                }
                if let (Some(start), Some(end)) = (header_len, total) {
                    if bytes.len() >= end {
                        captured
                            .lock()
                            .unwrap()
                            .push(serde_json::from_slice(&bytes[start..end]).unwrap());
                    }
                }
                match replies.pop_front().unwrap_or(Reply::Raw(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec())) {
                    Reply::Json(v)=>{let body=serde_json::to_vec(&v).unwrap();let h=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len());let _=stream.write_all(h.as_bytes()).and_then(|_|stream.write_all(&body));},
                    Reply::Raw(bytes)=>{let _=stream.write_all(&bytes);},
                    Reply::Stall=>{while !stopped.load(Ordering::SeqCst){let mut b=[0u8;1];match stream.read(&mut b){Ok(0)=>break,Ok(_)=>{},Err(e) if [std::io::ErrorKind::WouldBlock,std::io::ErrorKind::TimedOut].contains(&e.kind())=>{},Err(_)=>break}}},
                }
            }
        });
        Self {
            endpoint,
            requests,
            stop,
            thread: Some(thread),
        }
    }
    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
    fn wait_request(&self) {
        let end = Instant::now() + Duration::from_secs(4);
        while self.count() == 0 {
            assert!(Instant::now() < end, "controlled provider never contacted");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.thread
            .take()
            .unwrap()
            .join()
            .expect("owned server teardown");
    }
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn hash(kind: &str, v: &Value) -> String {
    sha(format!(
        "coven-djinn-pilot.v1/{kind}\n{}",
        serde_json::to_string(v).unwrap()
    )
    .as_bytes())
}
fn completed(text: &str) -> Value {
    json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":text}}]})
}
fn tool(name: &str, args: &str) -> Value {
    json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"controlled-call-1","type":"function","function":{"name":name,"arguments":args}}]}}]})
}
fn prepare(f: &Fixture, endpoint: &str) -> (Value, Value, Value, Value) {
    let (code, reserved) = f.run("reserve", Some(&reserve()), Some(&consent()));
    assert_eq!(code, 0);
    fs::create_dir(f.0.join("source")).unwrap();
    fs::write(f.0.join("source/README.md"), b"# Fixture\n").unwrap();
    let fixture: Value = serde_json::from_slice(include_bytes!(
        "../src/worker_capsule/pilot-contract-v1-vectors.json"
    ))
    .unwrap();
    let mut r = fixture["chain"]["admit_request"].clone();
    r["caller"] = caller();
    r["payload"]["reservation_ref"] = selector(&reserved)["reservation_ref"].clone();
    r["payload"]["policy"]["read_roots"] = json!([f.0.join("source").to_str().unwrap()]);
    let p = json!({"schema":"djinn.worker-provider.v1","mode":"openai-compatible-chat.v1","provider_id":"controlled-openai","model_id":"synthetic-model","credential_id":"synthetic-credential","endpoint":endpoint,"bearer_token":FAKE_TOKEN,"allow_loopback_http":true});
    r["payload"]["provider"] = json!({"provider_id":p["provider_id"],"model_id":p["model_id"],"credential_ref":{"id":p["credential_id"],"sha256":sha(&serde_json::to_vec(&p).unwrap())}});
    let mut c = consent();
    refresh_consent(&mut r, &mut c);
    (r, c, p, selector(&reserved))
}
fn refresh_consent(r: &mut Value, c: &mut Value) {
    let p = &r["payload"];
    c["admission"] = json!({"assignment_revision":p["assignment_revision"],"context_sha256":p["context_sha256"],"inputs_sha256":p["inputs_sha256"],"policy_sha256":hash("policy",&p["policy"]),"provider":p["provider"]});
    r["payload"]["authorization_ref"] =
        json!({"id":c["authorization_id"],"sha256":sha(&serde_json::to_vec(c).unwrap())});
}
fn no_secret_artifacts(f: &Fixture) {
    for e in fs::read_dir(f.0.join("authority")).unwrap() {
        let bytes = fs::read(e.unwrap().path()).unwrap();
        assert!(
            !bytes
                .windows(FAKE_TOKEN.len())
                .any(|w| w == FAKE_TOKEN.as_bytes()),
            "credential leaked into authority/artifacts"
        );
    }
}

#[test]
fn production_cli_owned_loop_reads_selected_file_seals_and_replays_without_restart() {
    let server = Server::new(vec![
        Reply::Json(tool("read_file", r#"{"root_index":0,"path":"README.md"}"#)),
        Reply::Json(completed("Controlled cited finding: README.md.")),
    ]);
    let f = Fixture::new();
    let (r, c, p, q) = prepare(&f, &server.endpoint);
    let (code, receipt) = f.run_provider("admit", Some(&r), Some(&c), Some(&p));
    assert_eq!(code, 0, "{receipt}");
    assert_eq!(receipt["outcome"], "admitted");
    assert_eq!(receipt["request_sha256"], hash("admit", &r));
    let result = f.run("result", Some(&q), None);
    assert_eq!(result.0, 0);
    assert_eq!(result.1["seal"]["terminal_cause"], "completed");
    assert_eq!(result.1["seal"]["transcript"]["last_event"], 3);
    assert_eq!(result.1["seal"]["semantic_acceptance"], "unestablished");
    assert_eq!(
        f.run_provider("admit", Some(&r), Some(&c), Some(&p)),
        (0, receipt)
    );
    assert_eq!(server.count(), 2);
    // Historical receipt replay without a provider file never starts anything.
    assert_eq!(f.run("admit", Some(&r), Some(&c)).1["outcome"], "admitted");
    assert_eq!(server.count(), 2);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests[0]["parallel_tool_calls"], false);
    assert_eq!(requests[0]["tools"].as_array().unwrap().len(), 2);
    assert_eq!(requests[1]["messages"][3]["role"], "tool");
    assert!(requests[1]["messages"][3]["content"]
        .as_str()
        .unwrap()
        .contains("# Fixture"));
    drop(requests);
    let before = stamp(&f.0.join("authority"));
    f.run("inspect", Some(&q), None);
    f.run("result", Some(&q), None);
    let mut chunk_selector = q.clone();
    chunk_selector["contract"] = "djinn.worker-result-read.v1".into();
    chunk_selector["seal_ref"] = result.1["seal_ref"].clone();
    chunk_selector["artifact_ref"] = json!({"id":result.1["seal"]["result"]["id"],"sha256":result.1["seal"]["result"]["sha256"]});
    chunk_selector["offset"] = 0.into();
    chunk_selector["max_bytes"] = 16384.into();
    let mut cmd = f.command("result-read", Some(&chunk_selector), None, None);
    cmd.arg("--trust-local-controller");
    let (code, chunk) = f.wait(cmd.spawn().unwrap());
    assert_eq!(code, 0);
    assert_eq!(
        chunk["bytes"],
        json!(b"Controlled cited finding: README.md.".to_vec())
    );
    assert_eq!(chunk["complete"], true);
    assert_eq!(chunk.as_object().unwrap().len(), 7);
    let mut selected = f.command("result-read", Some(&chunk_selector), None, None);
    selected
        .arg("--trust-local-controller")
        .args(expected_flags(&f));
    assert_eq!(f.wait(selected.spawn().unwrap()), (0, chunk));
    let mut selected = f.command("result", Some(&q), None, None);
    selected.args(expected_flags(&f));
    assert_eq!(f.wait(selected.spawn().unwrap()), result);
    assert_eq!(f.run("result", Some(&q), None), result);
    assert_eq!(
        server.count(),
        2,
        "result-read must never call the producer"
    );
    assert_eq!(before, stamp(&f.0.join("authority")));
    no_secret_artifacts(&f);
}

#[test]
fn production_cli_rejects_raw_duplicate_arguments_multiple_tools_and_denied_effects() {
    let mut multi = tool("read_file", r#"{"root_index":0,"path":"README.md"}"#);
    let another = multi["choices"][0]["message"]["tool_calls"][0].clone();
    multi["choices"][0]["message"]["tool_calls"]
        .as_array_mut()
        .unwrap()
        .push(another);
    for response in [
        tool(
            "read_file",
            r#"{"root_index":0,"root_index":0,"path":"README.md"}"#,
        ),
        multi,
        tool("shell", r#"{"command":"touch forbidden"}"#),
        tool("read_file", r#"{"root_index":0,"path":"../outside"}"#),
        tool("read_file", r#"{"root_index":0,"path":"unselected.md"}"#),
        tool(
            "read_file",
            r#"{"root_index":0,"path":"README.md","human_acceptance":"accepted"}"#,
        ),
    ] {
        let server = Server::new(vec![Reply::Json(response)]);
        let f = Fixture::new();
        let (r, c, p, q) = prepare(&f, &server.endpoint);
        let (code, v) = f.run_provider("admit", Some(&r), Some(&c), Some(&p));
        assert_eq!(code, 0, "{v}");
        let (_, result) = f.run("result", Some(&q), None);
        assert_eq!(result["seal"]["terminal_cause"], "failed");
        assert_eq!(result["seal"]["transcript"]["last_event"], 2);
        assert_eq!(server.count(), 1);
        assert!(!f.0.join("forbidden").exists());
        no_secret_artifacts(&f);
    }
}

#[test]
fn production_cli_no_http_redirect_retry_unbounded_response_or_secret_echo() {
    for raw in [b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/not-authorized\r\nContent-Length: 0\r\n\r\n".to_vec(),format!("HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\n\r\n{}",FAKE_TOKEN.len(),FAKE_TOKEN).into_bytes(),b"HTTP/1.1 200 OK\r\nContent-Length: 8388609\r\n\r\n".to_vec(),b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n{}".to_vec()] {
        let server=Server::new(vec![Reply::Raw(raw)]);let f=Fixture::new();let(r,c,p,q)=prepare(&f,&server.endpoint);assert_eq!(f.run_provider("admit",Some(&r),Some(&c),Some(&p)).0,0);assert_eq!(f.run("result",Some(&q),None).1["seal"]["terminal_cause"],"failed");assert_eq!(server.count(),1);no_secret_artifacts(&f);
    }
    let server = Server::new(vec![Reply::Json(completed(FAKE_TOKEN))]);
    let f = Fixture::new();
    let (r, c, p, q) = prepare(&f, &server.endpoint);
    assert_eq!(f.run_provider("admit", Some(&r), Some(&c), Some(&p)).0, 0);
    assert_eq!(
        f.run("result", Some(&q), None).1["seal"]["terminal_cause"],
        "failed"
    );
    no_secret_artifacts(&f);
}

#[test]
fn production_cli_binding_consent_endpoint_and_private_file_rejections_have_zero_http() {
    for variant in [
        "provider",
        "credential_ref",
        "mode",
        "endpoint",
        "consent",
        "private",
    ] {
        let server = Server::new(vec![]);
        let f = Fixture::new();
        let (mut r, mut c, mut p, q) = prepare(&f, &server.endpoint);
        match variant {
            "provider" => p["model_id"] = "foreign".into(),
            "credential_ref" => {
                r["payload"]["provider"]["credential_ref"]["sha256"] = "0".repeat(64).into()
            }
            "mode" => p["mode"] = "unsupported".into(),
            "endpoint" => {
                p["endpoint"] = "http://not-loopback.invalid/v1/chat/completions".into();
                r["payload"]["provider"]["credential_ref"]["sha256"] =
                    sha(&serde_json::to_vec(&p).unwrap()).into();
                refresh_consent(&mut r, &mut c);
            }
            "consent" => {
                c["revoked"] = true.into();
            }
            "private" => {
                r["payload"]["policy"]["read_roots"] = json!([f.0.to_str().unwrap()]);
                r["payload"]["inputs"]["files"][0]["path"] = "provider.json".into();
                r["payload"]["inputs_sha256"] = hash("inputs", &r["payload"]["inputs"]).into();
                refresh_consent(&mut r, &mut c);
            }
            _ => unreachable!(),
        }
        let (code, v) = f.run_provider("admit", Some(&r), Some(&c), Some(&p));
        assert_eq!(code, 1, "{variant}: {v}");
        assert_eq!(server.count(), 0);
        assert_eq!(
            f.run("inspect", Some(&q), None).1["observation"]["state"],
            "reserved"
        );
    }
}

struct CliGuard(Option<std::process::Child>);
impl Drop for CliGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
#[test]
fn production_cli_cancel_stalled_http_reaps_owned_loop_before_proof_and_never_seals_partial_transcript(
) {
    let server = Server::new(vec![Reply::Stall]);
    let f = Fixture::new();
    let (r, c, p, q) = prepare(&f, &server.endpoint);
    let mut cli = CliGuard(Some(
        f.command("admit", Some(&r), Some(&c), Some(&p))
            .spawn()
            .unwrap(),
    ));
    server.wait_request();
    let parent = cli.0.as_ref().unwrap().id();
    let children = fs::read_to_string(format!("/proc/{parent}/task/{parent}/children")).unwrap();
    let ids: Vec<_> = children.split_whitespace().collect();
    assert_eq!(ids.len(), 1);
    let child = ids[0].parse::<u32>().unwrap();
    let lookup = json!({"contract":"coven-djinn-pilot.v1","caller":caller(),"target_operation":"admit","request_id":r["request_id"]});
    let (_, found) = f.run("lookup", Some(&lookup), None);
    assert_eq!(found["receipt"]["outcome"], "admitted");
    let cancel = json!({"contract":"coven-djinn-pilot.v1","operation":"cancel","caller":caller(),"request_id":"cancel-in-flight","payload":{"reservation_ref":q["reservation_ref"],"execution_id":found["receipt"]["facts"]["execution_id"]}});
    let start = Instant::now();
    let (code, ack) = f.run("cancel", Some(&cancel), Some(&consent()));
    assert_eq!(code, 0);
    assert_eq!(ack["facts"]["local_termination"], "not_observed");
    assert_eq!(ack["facts"]["capacity_released"], false);
    assert_eq!(f.wait(cli.0.take().unwrap()).0, 0);
    assert!(start.elapsed() < Duration::from_secs(4));
    assert!(
        !std::path::Path::new(&format!("/proc/{child}")).exists(),
        "owned capsule child not reaped"
    );
    let (_, o) = f.run("inspect", Some(&q), None);
    assert_eq!(o["observation"]["local_termination"], "observed");
    assert_eq!(o["observation"]["terminal_cause"], "cancelled");
    assert!(o["observation"]["result_ref"].is_null());
    assert_eq!(f.run("result", Some(&q), None).0, 2);
    assert_eq!(server.count(), 1);
    no_secret_artifacts(&f);
    assert_eq!(f.run("cancel", Some(&cancel), Some(&consent())), (0, ack));
}

#[test]
fn production_cli_concurrent_admit_replay_starts_one_owned_http_exchange() {
    let server = Server::new(vec![Reply::Json(completed("Controlled single exchange."))]);
    let f = Fixture::new();
    let (r, c, p, q) = prepare(&f, &server.endpoint);
    // Materialize identical private documents before starting either CLI.
    let mut one = f.command("admit", Some(&r), Some(&c), Some(&p));
    let mut two = f.command("admit", Some(&r), Some(&c), Some(&p));
    let mut a = CliGuard(Some(one.spawn().unwrap()));
    let mut b = CliGuard(Some(two.spawn().unwrap()));
    let ra = f.wait(a.0.take().unwrap());
    let rb = f.wait(b.0.take().unwrap());
    assert_eq!(ra, rb);
    assert_eq!(ra.0, 0);
    assert_eq!(server.count(), 1);
    assert_eq!(f.run("result", Some(&q), None).0, 0);
}

#[test]
fn production_cli_empty_tools_search_and_actual_streaming_body_limits() {
    for attempt_tool in [false, true] {
        let server = Server::new(vec![Reply::Json(if attempt_tool {
            tool("read_file", r#"{"root_index":0,"path":"README.md"}"#)
        } else {
            completed("Controlled tool-free finding.")
        })]);
        let f = Fixture::new();
        let (mut r, mut c, p, q) = prepare(&f, &server.endpoint);
        r["payload"]["policy"]["tools"] = json!([]);
        refresh_consent(&mut r, &mut c);
        assert_eq!(f.run_provider("admit", Some(&r), Some(&c), Some(&p)).0, 0);
        let result = f.run("result", Some(&q), None).1;
        assert_eq!(
            result["seal"]["terminal_cause"],
            if attempt_tool { "failed" } else { "completed" }
        );
        assert!(server.requests.lock().unwrap()[0].get("tools").is_none());
        assert_eq!(server.count(), 1);
    }
    let server = Server::new(vec![
        Reply::Json(tool("search_files", r#"{"literal":"Fixture"}"#)),
        Reply::Json(completed("Controlled search result.")),
    ]);
    let f = Fixture::new();
    let (r, c, p, q) = prepare(&f, &server.endpoint);
    assert_eq!(f.run_provider("admit", Some(&r), Some(&c), Some(&p)).0, 0);
    assert_eq!(
        f.run("result", Some(&q), None).1["seal"]["terminal_cause"],
        "completed"
    );
    assert!(server.requests.lock().unwrap()[1]["messages"][3]["content"]
        .as_str()
        .unwrap()
        .contains("matches"));
    let mut oversized =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n800001\r\n"
            .to_vec();
    oversized.extend(std::iter::repeat_n(b'x', (8 << 20) + 1));
    oversized.extend_from_slice(b"\r\n0\r\n\r\n");
    let server = Server::new(vec![Reply::Raw(oversized)]);
    let f = Fixture::new();
    let (r, c, p, q) = prepare(&f, &server.endpoint);
    assert_eq!(f.run_provider("admit", Some(&r), Some(&c), Some(&p)).0, 0);
    assert_eq!(
        f.run("result", Some(&q), None).1["seal"]["terminal_cause"],
        "failed"
    );
    assert_eq!(server.count(), 1);
    no_secret_artifacts(&f);
}

#[test]
fn production_cli_exact_sixty_second_deadline_reaps_stalled_loop_without_false_seal() {
    let server = Server::new(vec![Reply::Stall]);
    let f = Fixture::new();
    let (r, c, p, q) = prepare(&f, &server.endpoint);
    let start = Instant::now();
    let mut cli = CliGuard(Some(
        f.command("admit", Some(&r), Some(&c), Some(&p))
            .spawn()
            .unwrap(),
    ));
    server.wait_request();
    let parent = cli.0.as_ref().unwrap().id();
    let children = fs::read_to_string(format!("/proc/{parent}/task/{parent}/children")).unwrap();
    let child = children
        .split_whitespace()
        .next()
        .unwrap()
        .parse::<u32>()
        .unwrap();
    assert_eq!(
        f.wait_for(cli.0.as_mut().unwrap(), Duration::from_secs(64))
            .0,
        0
    );
    assert!(start.elapsed() >= Duration::from_secs(59));
    assert!(start.elapsed() < Duration::from_secs(64));
    assert!(!std::path::Path::new(&format!("/proc/{child}")).exists());
    let o = f.run("inspect", Some(&q), None).1["observation"].clone();
    assert_eq!(o["terminal_cause"], "deadline");
    assert_eq!(o["local_termination"], "observed");
    assert!(o["result_ref"].is_null());
    assert_eq!(f.run("result", Some(&q), None).0, 2);
    assert_eq!(server.count(), 1);
    no_secret_artifacts(&f);
}
