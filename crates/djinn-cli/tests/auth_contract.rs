//! Real native/Bun credential interoperability. No provider requests leave loopback.
#![cfg(unix)]

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MARKER: &str = "_djinn_openai_refresh_inflight_sha256";
const IMPORTED: &str = "_djinn_auth_legacy_imported";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "djinn-auth-contract-{}-{}-{}",
            std::process::id(),
            millis(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let fixture = Self(root);
        for directory in [
            "home",
            "config",
            "data/djinn",
            "cache",
            "state",
            "tmp",
            "cwd",
        ] {
            fs::create_dir_all(fixture.0.join(directory)).unwrap();
        }
        fixture
    }

    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("HOME", self.0.join("home"))
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .env("XDG_DATA_HOME", self.0.join("data"))
            .env("XDG_CACHE_HOME", self.0.join("cache"))
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env("TMPDIR", self.0.join("tmp"))
            .env("PATH", self.0.join("home"))
            .env("DJINN_GH_BIN", self.0.join("home"))
            .env("DJINN_UI_BIN", self.0.join("must-not-run-ui"))
            // Fail closed even if dispatch unexpectedly chooses another provider route.
            .env("OPENAI_BASE_URL", "http://127.0.0.1:1")
            .env("DJINN_CODEX_API_ENDPOINT", "http://127.0.0.1:1")
            .env("DJINN_OPENAI_OAUTH_TOKEN_URL", "http://127.0.0.1:1")
            .current_dir(self.0.join("cwd"));
        command
    }

    fn bun(&self, bun: &Path, mode: &str, patch: &Value) -> Command {
        let mut command = self.command(bun);
        command
            .args(["--no-env-file", "--no-install"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/auth-contract.ts"))
            .arg(mode)
            .arg(patch.to_string());
        command
    }

    fn native(&self, model: &str, endpoint: &str, token: &str) -> Process {
        let mut command = self.command(Path::new(env!("CARGO_BIN_EXE_djinn")));
        command
            .args([
                "execute",
                "--request",
                "-",
                "--json",
                "--timeout-seconds",
                "8",
            ])
            .env("OPENAI_BASE_URL", endpoint)
            .env("DJINN_CODEX_API_ENDPOINT", format!("{endpoint}/codex"))
            .env("DJINN_OPENAI_OAUTH_TOKEN_URL", format!("{token}/token"));
        let mut process = Process::spawn(self, "native", &mut command);
        let request = json!({"protocolVersion":"agent-execution.v1", "requestId":"contract",
            "instructions":"Return an integer", "input":null, "responseSchema":{"type":"integer"},
            "model":model});
        process
            .0
            .stdin
            .take()
            .unwrap()
            .write_all(request.to_string().as_bytes())
            .unwrap();
        process
    }

    fn auth(&self) -> Value {
        serde_json::from_slice(&fs::read(self.0.join("data/djinn/auth.json")).unwrap()).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!(
                "auth contract cleanup failed for {}: {error}",
                self.0.display()
            );
        }
    }
}

// Files avoid pipe backpressure; every spawned child is killed and reaped on panic too.
struct Process(Child, PathBuf, PathBuf);

impl Process {
    fn spawn(fixture: &Fixture, name: &str, command: &mut Command) -> Self {
        let stdout = fixture.0.join(format!("{name}.stdout"));
        let stderr = fixture.0.join(format!("{name}.stderr"));
        let child = command
            .stdin(Stdio::piped())
            .stdout(File::create(&stdout).unwrap())
            .stderr(File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        Self(child, stdout, stderr)
    }

    fn finish(&mut self) -> Value {
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                start.elapsed() < Duration::from_secs(12),
                "subprocess deadline exceeded"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let stdout = fs::read(&self.1).unwrap();
        let stderr = fs::read(&self.2).unwrap();
        assert!(
            status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        assert!(stderr.is_empty(), "{}", String::from_utf8_lossy(&stderr));
        serde_json::from_slice(&stdout).unwrap()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn bun() -> Option<PathBuf> {
    let candidate = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|directory| directory.join("bun"))
            .find(|file| file.is_file())
    });
    if candidate.is_none() {
        eprintln!("SKIP auth_contract: Bun is absent from PATH (UI workspace dependencies are also required)");
    }
    candidate.map(|path| fs::canonicalize(path).unwrap())
}

fn millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn seed(oauth: bool) -> Value {
    json!({"openai":if oauth { json!({"type":"oauth", "access":"fixture-A0", "refresh":"fixture-R0",
        "expires":1, "accountId":"fixture-account", "enterpriseUrl":"https://fixture.invalid", "future":{"keep":true}})
    } else { json!({"type":"api", "key":"fixture-api", "metadata":{"scope":"fixture"}, "future":[1,2]}) },
    "other":{"type":"api", "key":"fixture-other", "metadata":{"owner":"contract"}, "future":true},
    "unknown":{"nested":[null,7,"keep"]}, "_djinn_auth_legacy_imported":["openai","other"]})
}

fn patch(fixture: &Fixture, bun: &Path, data: Value) -> Value {
    let result = Process::spawn(fixture, "patch", &mut fixture.bun(bun, "patch", &data)).finish();
    assert_eq!(
        result["path"],
        fixture.0.join("data/djinn/auth.json").to_str().unwrap()
    );
    result["data"].clone()
}

fn listener() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    (listener, endpoint)
}

fn accept(listener: &TcpListener) -> (TcpStream, String, String) {
    let start = Instant::now();
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    start.elapsed() < Duration::from_secs(6),
                    "no loopback request"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("accept: {error}"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        assert!(header.len() < 32768 && Instant::now() < deadline);
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        header.push(byte[0]);
    }
    let header = String::from_utf8(header).unwrap();
    let length = header
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|value| value.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    assert!(length < 128 * 1024);
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    (stream, header, String::from_utf8(body).unwrap())
}

fn respond(mut stream: TcpStream, body: &str, content_type: &str) {
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
}

fn model(listener: &TcpListener, oauth: bool) {
    let (stream, header, body) = accept(listener);
    let header = header.to_ascii_lowercase();
    let request: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        request["model"],
        if oauth {
            "configured-codex"
        } else {
            "contract-api"
        }
    );
    if oauth {
        assert!(header.starts_with("post /codex "));
        assert!(header.contains("authorization: bearer fixture-a1\r\n"));
        assert!(header.contains("chatgpt-account-id: fixture-account\r\n"));
        let event = json!({"type":"response.completed", "response":{"status":"completed", "model":"actual-codex",
            "output":[{"type":"message", "role":"assistant", "status":"completed", "content":[{"type":"output_text", "text":"3"}]}]}});
        respond(
            stream,
            &format!("event: response.completed\ndata: {event}\n\n"),
            "text/event-stream",
        );
    } else {
        assert!(header.starts_with("post /chat/completions "));
        assert!(header.contains("authorization: bearer fixture-api\r\n"));
        respond(stream, &json!({"model":"actual-api", "choices":[{"finish_reason":"stop", "message":{"role":"assistant", "content":"3"}}]}).to_string(), "application/json");
    }
}

fn completed(value: Value, model: &str) {
    assert_eq!(
        value,
        json!({"protocolVersion":"agent-execution.v1", "requestId":"contract",
        "status":"completed", "output":3, "model":model})
    );
}

fn no_request(listener: &TcpListener) {
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "unexpected additional loopback request"
    );
}

#[test]
fn bun_api_schema_is_consumed_by_native_and_raw_fields_survive_updates() {
    let Some(bun) = bun() else { return };
    let fixture = Fixture::new();
    let mut initial = seed(false);
    initial[MARKER] = json!(format!(
        "{:x}",
        Sha256::digest(b"fixture-unrelated-refresh")
    ));
    assert_eq!(patch(&fixture, &bun, initial.clone()), initial);
    let (requests, endpoint) = listener();
    let (tokens, token_endpoint) = listener();
    let mut native = fixture.native("openai/contract-api", &endpoint, &token_endpoint);
    model(&requests, false);
    completed(native.finish(), "actual-api");
    assert_eq!(fixture.auth(), initial);
    let updated = patch(&fixture, &bun, json!({"bun-added":{"future":true}}));
    initial["bun-added"] = json!({"future":true});
    assert_eq!(updated, initial);
    assert!(!fixture.0.join("data/opencode/auth.json").exists());
    no_request(&requests);
    no_request(&tokens);
}

fn refresh_contract(bun_first: bool) {
    let Some(bun) = bun() else { return };
    let fixture = Fixture::new();
    let initial = seed(true);
    patch(&fixture, &bun, initial.clone());
    let (tokens, token_endpoint) = listener();
    let (requests, endpoint) = listener();
    let ready = fixture.0.join("bun-ready");
    let mut bun_command = fixture.bun(&bun, "refresh", &initial["openai"]);
    bun_command
        .arg(format!("{token_endpoint}/token"))
        .arg(&ready);
    let mut first = if bun_first {
        Process::spawn(&fixture, "refresh", &mut bun_command)
    } else {
        fixture.native("openai/configured-codex", &endpoint, &token_endpoint)
    };
    // The issuer withholds R1 while the winner holds the actual cross-language flock.
    let (exchange, header, body) = accept(&tokens);
    assert!(header.starts_with("POST /token "));
    assert!(body.contains("grant_type=refresh_token"));
    assert!(body.contains("refresh_token=fixture-R0"));
    let marker = format!("{:x}", Sha256::digest(b"fixture-R0"));
    assert_eq!(fixture.auth()[MARKER], marker);
    let mut second = if bun_first {
        fixture.native("openai/configured-codex", &endpoint, &token_endpoint)
    } else {
        Process::spawn(&fixture, "refresh", &mut bun_command)
    };
    let start = Instant::now();
    while !ready.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "Bun never reached refreshOAuth"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(150));
    assert!(first.0.try_wait().unwrap().is_none());
    assert!(second.0.try_wait().unwrap().is_none());
    no_request(&tokens);
    no_request(&requests);
    let before = millis();
    respond(
        exchange,
        &json!({"access_token":"fixture-A1", "refresh_token":"fixture-R1", "expires_in":3600})
            .to_string(),
        "application/json",
    );
    model(&requests, true);
    let first_result = first.finish();
    let second_result = second.finish();
    let (bun_result, native_result) = if bun_first {
        (first_result, second_result)
    } else {
        (second_result, first_result)
    };
    completed(native_result, "actual-codex");
    let stored = fixture.auth();
    assert_eq!(bun_result["data"], stored);
    assert_eq!(bun_result["credential"], stored["openai"]);
    assert_eq!(stored["openai"]["access"], "fixture-A1");
    assert_eq!(stored["openai"]["refresh"], "fixture-R1");
    let expires = stored["openai"]["expires"].as_u64().unwrap();
    assert!(
        (before + 3_600_000..=millis() + 3_600_000).contains(&expires),
        "expires must be epoch milliseconds"
    );
    for key in ["accountId", "enterpriseUrl", "future", "type"] {
        assert_eq!(stored["openai"][key], initial["openai"][key]);
    }
    for key in ["other", "unknown", IMPORTED] {
        assert_eq!(stored[key], initial[key]);
    }
    assert!(stored.get(MARKER).is_none());
    // A subsequent real UI write must preserve the rotated pair and all native metadata.
    let mut expected = stored;
    expected["bun-added"] = json!({"future":true});
    assert_eq!(
        patch(&fixture, &bun, json!({"bun-added":{"future":true}})),
        expected
    );
    no_request(&tokens); // Exactly one R0 exchange, even when Bun reports the pair as rejected.
    no_request(&requests);
    assert!(!fixture.0.join("data/opencode/auth.json").exists());
    let mut entries: Vec<_> = fs::read_dir(fixture.0.join("data/djinn"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    entries.sort();
    assert_eq!(entries, vec!["auth.json", "auth.json.lock"]);
}

#[test]
fn native_refresh_winner_is_reused_by_bun_rejection_recovery() {
    refresh_contract(false);
}

#[test]
fn bun_refresh_winner_is_reused_by_native_execute() {
    refresh_contract(true);
}
