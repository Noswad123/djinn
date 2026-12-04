use super::*;
use authority::Authority;
use consent::{Binding, Consent, LocalConsent};
use runtime::{Action, Driver};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs as hostfs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const VECTORS: &[u8] = include_bytes!("pilot-contract-v1-vectors.json");

#[test]
fn selected_queries_bind_open_root_and_same_snapshot_without_effects() {
    let f = Fixture::new();
    let (request, _) = f.admit();
    let metadata = hostfs::metadata(&f.store).unwrap();
    let expected = authority::ReadSelection {
        binding: Binding {
            authority_id: request["caller"]["authority_id"].as_str().unwrap().into(),
            workspace_id: "synthetic-workspace".into(),
            epoch: "synthetic-epoch".into(),
        },
        root_identity: fs::Identity {
            dev: metadata.dev(),
            ino: metadata.ino(),
        },
    };
    let before = snapshot(&f.store);
    let a = Authority::read_only(&f.store).unwrap();
    for kind in ["lookup", "inspect", "result"] {
        let selector = if kind == "lookup" {
            json!({"contract":dto::CONTRACT,"caller":request["caller"],"target_operation":"admit","request_id":request["request_id"]})
        } else {
            json!({"contract":dto::CONTRACT,"caller":request["caller"],"reservation_ref":request["payload"]["reservation_ref"]})
        };
        assert_eq!(
            a.query_selected(&selector, kind, Some(&expected)).unwrap(),
            a.query(&selector, kind).unwrap()
        );
        for field in 0..5 {
            let mut foreign = expected.clone();
            match field {
                0 => foreign.binding.authority_id = "foreign".into(),
                1 => foreign.binding.workspace_id = "foreign".into(),
                2 => foreign.binding.epoch = "foreign".into(),
                3 => foreign.root_identity.dev ^= 1,
                _ => foreign.root_identity.ino ^= 1,
            }
            assert_eq!(
                a.query_selected(&selector, kind, Some(&foreign))
                    .unwrap_err(),
                Error::Unknown("selection_mismatch")
            );
        }
    }
    assert_eq!(snapshot(&f.store), before);
    // A copied valid snapshot has identical receipts, but its actual binding is
    // checked again on this read, not cached from the earlier successful read.
    let path = f.store.join("authority.json");
    let original = hostfs::read(&path).unwrap();
    let mut state = codec::parse_bounded(&original, 32 << 20).unwrap();
    state["body"]["binding"]["epoch"] = "foreign-copy-epoch".into();
    state["sha256"] = codec::sha(&codec::canonical(&state["body"])).into();
    hostfs::write(&path, codec::canonical(&state)).unwrap();
    let selector = json!({"contract":dto::CONTRACT,"caller":request["caller"],"reservation_ref":request["payload"]["reservation_ref"]});
    assert_eq!(
        a.query_selected(&selector, "inspect", Some(&expected))
            .unwrap_err(),
        Error::Unknown("selection_mismatch")
    );
    assert!(a.query(&selector, "inspect").is_ok());
    let missing = f.path.join("missing-selected-store");
    assert!(Authority::read_only(&missing).is_err());
    assert!(!missing.exists());
}
fn vectors() -> Value {
    codec::parse(VECTORS).unwrap()
}
fn positive(name: &str) -> Value {
    let v = vectors();
    let row = v["positive"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == name)
        .unwrap();
    codec::parse(row["input_utf8"].as_str().unwrap().as_bytes()).unwrap()
}
#[derive(Clone)]
pub(super) struct Granted(pub(super) Value);
impl Consent for Granted {
    fn caller(&self, caller: &Value, _: u64) -> Result<Binding> {
        if *caller != self.0 {
            return Err(Error::Invalid("test_caller_denied"));
        }
        Ok(Binding {
            authority_id: caller["authority_id"].as_str().unwrap().into(),
            workspace_id: "synthetic-workspace".into(),
            epoch: "synthetic-epoch".into(),
        })
    }
    fn admission(&self, r: &Value, now: u64) -> Result<()> {
        self.caller(&r["caller"], now).map(|_| ())
    }
}
pub(super) struct Fixture {
    pub(super) path: PathBuf,
    pub(super) store: PathBuf,
    root: PathBuf,
}
impl Fixture {
    pub(super) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        // Tests refuse accidental RAM-backed default temp directories. The test
        // runner sets TMPDIR to its unique disk-backed owned run.
        let disk_root = PathBuf::from(
            std::env::var_os("DJINN_CAPSULE_TEST_DISK_ROOT")
                .expect("set verified disk-backed test root"),
        );
        assert!(base.starts_with(disk_root), "set disk-backed TMPDIR");
        let path = base.join(format!(
            "capsule-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        hostfs::create_dir(&path).unwrap();
        hostfs::set_permissions(&path, hostfs::Permissions::from_mode(0o700)).unwrap();
        let root = path.join("source");
        hostfs::create_dir(&root).unwrap();
        hostfs::write(root.join("README.md"), b"# Fixture\n").unwrap();
        let store = path.join("authority");
        Self { path, store, root }
    }
    fn reserve_request(&self) -> Value {
        positive("reservation-request")
    }
    fn reserve(&self) -> Value {
        let r = self.reserve_request();
        Authority::mutate(&self.store, &r, &Granted(r["caller"].clone()), true).unwrap()
    }
    pub(super) fn admission(&self) -> Value {
        let reserved = self.reserve();
        let mut r = positive("final-admission");
        r["payload"]["reservation_ref"] = dto::receipt_ref(&reserved).unwrap();
        r["payload"]["policy"]["read_roots"] = json!([self.root.to_str().unwrap()]);
        r
    }
    pub(super) fn admit(&self) -> (Value, Value) {
        let r = self.admission();
        let receipt =
            Authority::mutate(&self.store, &r, &Granted(r["caller"].clone()), true).unwrap();
        assert_eq!(receipt["outcome"], "admitted", "{receipt}");
        (r, receipt)
    }
    pub(super) fn query(&self, r: &Value, kind: &str) -> Value {
        let selector = if kind == "lookup" {
            json!({"contract":dto::CONTRACT,"caller":r["caller"],"target_operation":r["operation"],"request_id":r["request_id"]})
        } else {
            json!({"contract":dto::CONTRACT,"caller":r["caller"],"reservation_ref":r["payload"]["reservation_ref"]})
        };
        Authority::read_only(&self.store)
            .unwrap()
            .query(&selector, kind)
            .unwrap()
    }
    fn registry(&self, r: &Value) -> tools::Registry {
        let sources = tools::freeze(
            &r["payload"],
            &self.store,
            Instant::now() + Duration::from_secs(3),
        )
        .unwrap();
        tools::Registry::new(
            r["payload"].clone(),
            sources,
            self.store.clone(),
            Instant::now() + Duration::from_secs(60),
        )
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        hostfs::remove_dir_all(&self.path).expect("owned fixture cleanup");
    }
}
pub(super) fn consent_document(r: &Value) -> Value {
    let p = &r["payload"];
    json!({"schema":"djinn.worker-local-consent.v1", "authorization_id":"synthetic-consent", "authority_id":r["caller"]["authority_id"], "workspace_id":"synthetic-workspace", "epoch":"synthetic-epoch", "caller":r["caller"], "valid_from_unix_ms":0,"expires_unix_ms":codec::SAFE_UINT,"revoked":false,"admission":{"assignment_revision":p["assignment_revision"],"context_sha256":p["context_sha256"],"inputs_sha256":p["inputs_sha256"],"policy_sha256":codec::hash("policy", &p["policy"]),"provider":p["provider"]}})
}
pub(super) fn local_consent(r: &mut Value, doc: &Value) -> LocalConsent {
    let bytes = codec::canonical(doc);
    r["payload"]["authorization_ref"] =
        json!({"id":doc["authorization_id"],"sha256":codec::sha(&bytes)});
    LocalConsent::parse(&bytes).unwrap()
}
pub(super) fn cancel_request(r: &Value, receipt: &Value) -> Value {
    json!({"contract":dto::CONTRACT,"operation":"cancel","caller":r["caller"],"request_id":"synthetic-cancel", "payload":{"reservation_ref":r["payload"]["reservation_ref"],"execution_id":receipt["facts"]["execution_id"]}})
}
struct Script {
    actions: VecDeque<Action>,
    starts: usize,
    joins: usize,
    stop_fails: bool,
}
impl Script {
    fn new(actions: Vec<Action>) -> Self {
        Self {
            actions: actions.into(),
            starts: 0,
            joins: 0,
            stop_fails: false,
        }
    }
}
impl Driver for Script {
    fn start(&mut self, _: &Value) -> Result<Option<String>> {
        self.starts += 1;
        Ok(Some("internal-controlled-engine-not-real-provider".into()))
    }
    fn poll(&mut self, _: Option<&Value>) -> Result<Action> {
        Ok(self.actions.pop_front().unwrap_or(Action::Pending))
    }
    fn stop_and_join(&mut self) -> Result<()> {
        self.joins += 1;
        if self.stop_fails {
            Err(Error::Unknown("test_join_failure"))
        } else {
            Ok(())
        }
    }
}
fn complete() -> Script {
    Script::new(vec![Action::Complete(
        json!({"utf8":"Synthetic finding.\n"}),
    )])
}

#[test]
fn common_bytes_hashes_rejections_and_chain_are_identical() {
    assert_eq!(
        codec::sha(VECTORS),
        "e009ffd209bdeebe6111f47e16f0e18903d8a582c448fd3c93b54ee9cac80e7e"
    );
    let v = vectors();
    assert_eq!(v["positive"].as_array().unwrap().len(), 7);
    for row in v["positive"].as_array().unwrap() {
        let parsed = codec::parse(row["input_utf8"].as_str().unwrap().as_bytes()).unwrap();
        assert_eq!(
            codec::canonical(&parsed),
            row["canonical_utf8"].as_str().unwrap().as_bytes()
        );
        assert_eq!(
            codec::hash(row["kind"].as_str().unwrap(), &parsed),
            row["sha256"]
        );
    }
    assert_eq!(v["raw_bytes"].as_array().unwrap().len(), 4);
    for row in v["raw_bytes"].as_array().unwrap() {
        let b = row["utf8"].as_str().unwrap().as_bytes();
        assert_eq!(b.len() as u64, row["bytes"].as_u64().unwrap());
        assert_eq!(codec::sha(b), row["sha256"]);
    }
    assert_eq!(v["reject"].as_array().unwrap().len(), 9);
    for row in v["reject"].as_array().unwrap() {
        assert!(
            codec::parse(row["input_utf8"].as_str().unwrap().as_bytes()).is_err(),
            "{}",
            row["id"]
        );
    }
    let c = &v["chain"];
    for k in ["reserve_request", "admit_request", "cancel_request"] {
        dto::request(&c[k]).unwrap();
    }
    for (r, rf) in [
        ("reserve_receipt", "reservation_ref"),
        ("admit_receipt", "admission_ref"),
        ("cancel_receipt", "cancellation_ref"),
    ] {
        dto::receipt(&c[r]).unwrap();
        assert_eq!(dto::receipt_ref(&c[r]).unwrap(), c[rf]);
    }
    dto::response(&c["lookup_running"], "lookup", false).unwrap();
    dto::response(&c["lookup_completed"], "lookup", true).unwrap();
    dto::seal(&c["result_seal"]).unwrap();
    assert_eq!(dto::seal_ref(&c["result_seal"]), c["seal_ref"]);
}

#[test]
fn strict_profile_depth_utf8_and_closed_requests() {
    for bytes in [
        b"{\"x\":-1}".as_slice(),
        b"{\"x\":1e1}",
        b"{\"x\":0.0}",
        b"\xff",
        b"{\"x\":01}",
    ] {
        assert!(codec::parse(bytes).is_err());
    }
    let deep = format!("{}0{}", "[".repeat(17), "]".repeat(17));
    assert!(codec::parse(deep.as_bytes()).is_err());
    assert!(codec::parse(&vec![b' '; codec::MAX_REQUEST + 1]).is_err());
    for op in ["reservation-request", "final-admission"] {
        let original = positive(op);
        dto::request(&original).unwrap();
        for key in original.as_object().unwrap().keys() {
            let mut r = original.clone();
            r.as_object_mut().unwrap().remove(key);
            assert!(dto::request(&r).is_err(), "missing {key}");
        }
        let mut r = original.clone();
        r["human_acceptance"] = "accepted".into();
        assert!(dto::request(&r).is_err());
        let mut r = original.clone();
        r["contract"] = "v2".into();
        assert!(dto::request(&r).is_err());
        let mut r = original;
        r["caller"]["attempt_id"] = "a".repeat(129).into();
        assert!(dto::request(&r).is_err());
    }
}

#[test]
fn exact_shared_context_file_count_file_size_and_total_byte_ceilings() {
    let mut r = positive("final-admission");
    r["payload"]["context_utf8"] = "x".repeat(65537).into();
    r["payload"]["context_sha256"] =
        codec::sha(r["payload"]["context_utf8"].as_str().unwrap().as_bytes()).into();
    assert!(dto::request(&r).is_err());
    for (count, bytes) in [(257usize, 1usize), (1, 1048577), (9, 1048576)] {
        let files:Vec<_>=(0..count).map(|i|json!({"root_index":0,"path":format!("file{i:03}.md"),"bytes":bytes,"sha256":"0".repeat(64)})).collect();
        assert!(dto::inputs(&json!({"files":files}), 1).is_err());
    }
}

#[test]
fn authority_io_corruption_is_unknown_never_invalid_request_or_absence() {
    for variant in ["symlink", "hardlink", "permissions", "oversize"] {
        let f = Fixture::new();
        let (r, _) = f.admit();
        let path = f.store.join("authority.json");
        match variant {
            "symlink" => {
                hostfs::rename(&path, f.path.join("synthetic-authority-decoy")).unwrap();
                symlink(f.path.join("synthetic-authority-decoy"), &path).unwrap();
            }
            "hardlink" => {
                hostfs::hard_link(&path, f.path.join("synthetic-authority-decoy")).unwrap()
            }
            "permissions" => {
                hostfs::set_permissions(&path, hostfs::Permissions::from_mode(0o644)).unwrap()
            }
            "oversize" => hostfs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_len((32 << 20) + 1)
                .unwrap(),
            _ => unreachable!(),
        }
        let q = json!({"contract":dto::CONTRACT,"caller":r["caller"],"reservation_ref":r["payload"]["reservation_ref"]});
        assert_eq!(
            Authority::read_only(&f.store)
                .unwrap()
                .query(&q, "inspect")
                .unwrap_err(),
            Error::Unknown("authority_unavailable")
        );
    }
}

#[test]
fn semantic_manifest_order_alias_and_root_catalog() {
    let v = vectors();
    let multi = positive("multi-root-manifest");
    dto::inputs(&multi, 11).unwrap();
    for (a, b) in [(0, 3), (2, 3), (0, 1)] {
        let mut m = multi.clone();
        m["files"].as_array_mut().unwrap().swap(a, b);
        assert!(dto::inputs(&m, 11).is_err());
    }
    let mut m = multi.clone();
    m["files"]
        .as_array_mut()
        .unwrap()
        .insert(1, multi["files"][0].clone());
    assert!(dto::inputs(&m, 11).is_err());
    for row in v["semantic_vectors"].as_array().unwrap() {
        if row["id"] == "manifest-alias-paths" {
            for p in row["changes"].as_array().unwrap() {
                let mut m = multi.clone();
                m["files"][0]["path"] = p.clone();
                assert!(dto::inputs(&m, 11).is_err(), "{p}");
            }
        }
        if row["id"] == "root-aliases" {
            for roots in row["changes"].as_array().unwrap() {
                let mut p = positive("readonly-policy");
                p["read_roots"] = if roots.is_string() {
                    json!((0..17)
                        .map(|i| format!("/synthetic/{i:02}"))
                        .collect::<Vec<_>>())
                } else {
                    roots.clone()
                };
                assert!(dto::policy(&p).is_err(), "{roots}");
            }
        }
    }
    let mut m = multi;
    m["files"][3]["root_index"] = 11.into();
    assert!(dto::inputs(&m, 11).is_err());
    let mut p = positive("readonly-policy");
    p["tools"] = json!(["shell"]);
    assert!(dto::policy(&p).is_err());
    let mut p = positive("readonly-policy");
    p["limits"]["tool_rounds"] = 9.into();
    assert!(dto::policy(&p).is_err());
}

#[test]
fn real_reserved_session_task_capacity_without_b_or_execution() {
    let f = Fixture::new();
    let r = f.reserve_request();
    let receipt = f.reserve();
    assert_eq!(receipt["facts"]["execution_authorized"], false);
    assert_ne!(receipt["request_sha256"], codec::hash("admit", &r));
    let bytes = hostfs::read(f.store.join("authority.json")).unwrap();
    let state = codec::parse_bounded(&bytes, 32 << 20).unwrap();
    let a = &state["body"]["attempts"][0];
    assert_eq!(a["session"]["id"], receipt["facts"]["native_session_id"]);
    assert_eq!(a["task"]["id"], receipt["facts"]["native_task_id"]);
    assert_eq!(a["task"]["capacity_held"], true);
    assert!(
        a["session"]["engine_binding"].is_null()
            && a["admission"].is_null()
            && a["observation"]["execution_id"].is_null()
    );
    assert_eq!(
        Authority::mutate(&f.store, &r, &Granted(r["caller"].clone()), true).unwrap(),
        receipt
    );
    let mut foreign = r.clone();
    foreign["caller"]["attempt_id"] = "other-attempt".into();
    let rejected = Authority::mutate(
        &f.store,
        &foreign,
        &Granted(foreign["caller"].clone()),
        true,
    )
    .unwrap();
    assert_eq!(rejected["reason"], "capacity_unavailable");
    assert_eq!(
        Authority::mutate(
            &f.store,
            &foreign,
            &Granted(foreign["caller"].clone()),
            true
        )
        .unwrap(),
        rejected
    );
}

#[test]
fn same_key_replay_changed_context_new_id_lost_ack_and_foreign_selectors() {
    let f = Fixture::new();
    let (r, receipt) = f.admit();
    let granted = Granted(r["caller"].clone());
    assert_eq!(f.query(&r, "lookup")["receipt"], receipt);
    assert_eq!(
        Authority::mutate(&f.store, &r, &granted, true).unwrap(),
        receipt
    );
    for field in ["context", "policy", "provider", "revision", "id"] {
        let mut changed = r.clone();
        match field {
            "context" => {
                changed["payload"]["context_utf8"] = "changed".into();
                changed["payload"]["context_sha256"] = codec::sha(b"changed").into();
            }
            "policy" => changed["payload"]["policy"]["tools"] = json!([]),
            "provider" => changed["payload"]["provider"]["model_id"] = "changed".into(),
            "revision" => changed["payload"]["assignment_revision"] = 2.into(),
            "id" => changed["request_id"] = "new-id".into(),
            _ => unreachable!(),
        }
        let conflict = Authority::mutate(&f.store, &changed, &granted, true).unwrap();
        assert_eq!(conflict["outcome"], "conflict");
        assert_eq!(
            conflict["prior_receipt_ref"],
            dto::receipt_ref(&receipt).unwrap()
        );
        assert_eq!(conflict["request_sha256"], codec::hash("admit", &changed));
    }
    assert_eq!(f.query(&r, "lookup")["receipt"], receipt);
    let mut wrong = r.clone();
    wrong["caller"]["attempt_id"] = "foreign".into();
    assert_eq!(f.query(&wrong, "lookup")["outcome"], "not_found");
    assert_eq!(f.query(&wrong, "inspect")["outcome"], "not_found");
    let mut wrong = r;
    wrong["payload"]["reservation_ref"]["sha256"] = "0".repeat(64).into();
    assert_eq!(f.query(&wrong, "result")["outcome"], "not_found");
}

#[test]
fn concurrent_reserve_admit_and_start_claim_have_one_winner() {
    let f = Fixture::new();
    let r = f.reserve_request();
    let receipts = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..6)
            .map(|_| {
                scope.spawn(|| {
                    Authority::mutate(&f.store, &r, &Granted(r["caller"].clone()), true).unwrap()
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(receipts.iter().all(|v| *v == receipts[0]));
    let r = f.admission();
    let receipts = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..6)
            .map(|_| {
                scope.spawn(|| {
                    Authority::mutate(&f.store, &r, &Granted(r["caller"].clone()), true).unwrap()
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(receipts.iter().all(|v| *v == receipts[0]));
    let reference = dto::receipt_ref(&receipts[0]).unwrap();
    let claims = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..6)
            .map(|_| {
                scope.spawn(|| {
                    Authority::read_only(&f.store)
                        .unwrap()
                        .claim(&r["caller"], &reference, &Granted(r["caller"].clone()))
                        .unwrap()
                        .is_some()
                })
            })
            .collect();
        threads
            .into_iter()
            .filter(|t| t.thread().id() != std::thread::current().id())
            .map(|t| t.join().unwrap() as usize)
            .sum::<usize>()
    });
    assert_eq!(claims, 1);
    assert_eq!(
        f.query(&r, "inspect")["observation"]["state"],
        "start_unknown"
    );
    let mut driver = complete();
    assert!(!runtime::execute(
        &f.store,
        &r["caller"],
        &reference,
        &mut driver,
        &Granted(r["caller"].clone())
    )
    .unwrap());
    assert_eq!(driver.starts, 0);
}

#[test]
fn consent_required_expired_revoked_and_every_binding_mismatch() {
    for variant in [
        "unknown_ref",
        "expired",
        "not_yet_valid",
        "revoked",
        "caller",
        "revision",
        "context",
        "inputs",
        "policy",
        "provider",
    ] {
        let f = Fixture::new();
        let mut r = f.admission();
        let mut doc = consent_document(&r);
        match variant {
            "expired" => doc["expires_unix_ms"] = 1.into(),
            "not_yet_valid" => doc["valid_from_unix_ms"] = codec::SAFE_UINT.into(),
            "revoked" => doc["revoked"] = true.into(),
            "caller" => doc["caller"]["attempt_id"] = "foreign".into(),
            "revision" => doc["admission"]["assignment_revision"] = 2.into(),
            "context" => doc["admission"]["context_sha256"] = "0".repeat(64).into(),
            "inputs" => doc["admission"]["inputs_sha256"] = "0".repeat(64).into(),
            "policy" => doc["admission"]["policy_sha256"] = "0".repeat(64).into(),
            "provider" => doc["admission"]["provider"]["model_id"] = "other-model".into(),
            _ => (),
        }
        let c = local_consent(&mut r, &doc);
        if variant == "unknown_ref" {
            r["payload"]["authorization_ref"]["sha256"] = "0".repeat(64).into();
        }
        let response = Authority::mutate(&f.store, &r, &c, true);
        assert!(
            response.is_err() || response.unwrap()["outcome"] == "rejected",
            "{variant}"
        );
        let o = f.query(&r, "inspect")["observation"].clone();
        assert_eq!(o["state"], "reserved");
        assert!(o["admission_ref"].is_null());
    }
    let f = Fixture::new();
    let mut r = f.admission();
    let c = local_consent(&mut r, &consent_document(&f.admission()));
    assert_eq!(
        Authority::mutate(&f.store, &r, &c, true).unwrap()["outcome"],
        "admitted"
    );
    let f = Fixture::new();
    let r = f.reserve_request();
    assert!(Authority::mutate(&f.store, &r, &Granted(json!({})), true).is_err());
    assert!(!f.store.exists());
}

#[test]
fn cli_provider_gate_is_durable_rejection_not_fixture_execution() {
    let f = Fixture::new();
    let mut r = f.admission();
    let doc = consent_document(&r);
    let c = local_consent(&mut r, &doc);
    let receipt = Authority::mutate(&f.store, &r, &c, false).unwrap();
    assert_eq!(receipt["reason"], "provider_driver_unsupported");
    assert_eq!(Authority::mutate(&f.store, &r, &c, true).unwrap(), receipt);
    assert!(f.query(&r, "inspect")["observation"]["execution_id"].is_null());
}

#[test]
fn immutable_registry_empty_tools_denied_effects_and_selected_reads() {
    let f = Fixture::new();
    let r = f.admission();
    let mut registry = f.registry(&r);
    assert_eq!(registry.names(), vec!["read_file", "search_files"]);
    assert_eq!(
        registry
            .invoke("read_file", &json!({"root_index":0,"path":"README.md"}))
            .unwrap()["utf8"],
        "# Fixture\n"
    );
    assert_eq!(
        registry
            .invoke("search_files", &json!({"literal":"Fixture"}))
            .unwrap()["matches"][0]["line"],
        1
    );
    hostfs::write(f.root.join("unselected.md"), "SYNTHETIC_DECOY").unwrap();
    for name in [
        "shell",
        "write_file",
        "apply_patch",
        "execute",
        "network",
        "escalate",
        "child",
    ] {
        assert_eq!(
            registry.invoke(name, &json!({})).unwrap_err(),
            Error::Invalid("tool_denied")
        );
    }
    for path in [
        "unselected.md",
        "../unselected.md",
        "/etc/passwd",
        "x//README.md",
        "x\\README.md",
    ] {
        assert!(registry
            .invoke("read_file", &json!({"root_index":0,"path":path}))
            .is_err());
    }
    let mut empty = r;
    empty["payload"]["policy"]["tools"] = json!([]);
    let mut empty = f.registry(&empty);
    assert!(empty.names().is_empty());
    assert!(empty
        .invoke("read_file", &json!({"root_index":0,"path":"README.md"}))
        .is_err());
    assert_eq!(
        hostfs::read(f.root.join("README.md")).unwrap(),
        b"# Fixture\n"
    );
}

#[test]
fn sources_refuse_links_special_files_secrets_missing_roots_and_drift() {
    for variant in [
        "symlink",
        "hardlink",
        "fifo",
        "ancestor_symlink",
        "root_symlink",
        "missing",
        "secret",
        "changed",
        "oversize",
    ] {
        let f = Fixture::new();
        let mut r = f.admission();
        match variant {
            "symlink" => {
                hostfs::remove_file(f.root.join("README.md")).unwrap();
                symlink(f.path.join("decoy"), f.root.join("README.md")).unwrap();
                hostfs::write(f.path.join("decoy"), "SYNTHETIC_DECOY").unwrap();
            }
            "hardlink" => {
                hostfs::hard_link(f.root.join("README.md"), f.path.join("decoy")).unwrap()
            }
            "fifo" => {
                hostfs::remove_file(f.root.join("README.md")).unwrap();
                let p = std::ffi::CString::new(f.root.join("README.md").to_str().unwrap()).unwrap();
                unsafe {
                    assert_eq!(libc::mkfifo(p.as_ptr(), 0o600), 0);
                }
            }
            "ancestor_symlink" => {
                symlink(&f.root, f.path.join("alias")).unwrap();
                r["payload"]["policy"]["read_roots"] =
                    json!([f.path.join("alias").to_str().unwrap()]);
            }
            "root_symlink" => {
                hostfs::rename(&f.root, f.path.join("renamed")).unwrap();
                symlink(f.path.join("renamed"), &f.root).unwrap();
            }
            "missing" => hostfs::remove_dir_all(&f.root).unwrap(),
            "secret" => {
                hostfs::write(f.root.join(".env"), "SYNTHETIC_SECRET").unwrap();
                r["payload"]["inputs"]["files"][0]["path"] = ".env".into();
            }
            "changed" => hostfs::write(f.root.join("README.md"), "wrong bytes").unwrap(),
            "oversize" => hostfs::write(f.root.join("README.md"), vec![b'x'; 1048577]).unwrap(),
            _ => unreachable!(),
        }
        assert!(
            tools::freeze(
                &r["payload"],
                &f.store,
                Instant::now() + Duration::from_secs(1)
            )
            .is_err(),
            "{variant}"
        );
    }
    for variant in ["root", "file", "content", "link"] {
        let f = Fixture::new();
        let r = f.admission();
        let mut registry = f.registry(&r);
        match variant {
            "root" => {
                hostfs::rename(&f.root, f.path.join("old")).unwrap();
                hostfs::create_dir(&f.root).unwrap();
                hostfs::write(f.root.join("README.md"), "# Fixture\n").unwrap();
            }
            "file" => {
                hostfs::rename(f.root.join("README.md"), f.root.join("old")).unwrap();
                hostfs::write(f.root.join("README.md"), "# Fixture\n").unwrap();
            }
            "content" => hostfs::write(f.root.join("README.md"), "new bytes\n").unwrap(),
            "link" => hostfs::hard_link(f.root.join("README.md"), f.path.join("alias")).unwrap(),
            _ => unreachable!(),
        }
        assert!(
            registry
                .invoke("read_file", &json!({"root_index":0,"path":"README.md"}))
                .is_err(),
            "{variant}"
        );
    }
}

#[test]
fn io_output_round_deadline_limits_and_no_config_widening() {
    let f = Fixture::new();
    let mut r = f.admission();
    let mut registry = f.registry(&r);
    // This decoy is never consulted. There is no config/resume/grant input on the
    // Registry API; modifying requested JSON after construction cannot widen it.
    hostfs::write(
        f.path.join("config.json"),
        r#"{"tools":["shell"],"read_roots":["/"]}"#,
    )
    .unwrap();
    r["payload"]["policy"]["tools"] = json!(["shell"]);
    assert!(registry.invoke("shell", &json!({})).is_err());
    for _ in 0..8 {
        registry
            .invoke("read_file", &json!({"root_index":0,"path":"README.md"}))
            .unwrap();
    }
    assert_eq!(
        registry
            .invoke("read_file", &json!({"root_index":0,"path":"README.md"}))
            .unwrap_err(),
        Error::Invalid("tool_round_limit")
    );
    let mut r = f.admission();
    let bytes = vec![b'x'; 65537];
    hostfs::write(f.root.join("README.md"), &bytes).unwrap();
    r["payload"]["inputs"]["files"][0]["bytes"] = bytes.len().into();
    r["payload"]["inputs"]["files"][0]["sha256"] = codec::sha(&bytes).into();
    let mut registry = f.registry(&r);
    assert_eq!(
        registry
            .invoke("read_file", &json!({"root_index":0,"path":"README.md"}))
            .unwrap_err(),
        Error::Invalid("tool_output_limit")
    );
    let sources = tools::freeze(
        &r["payload"],
        &f.store,
        Instant::now() + Duration::from_secs(1),
    )
    .unwrap();
    let mut registry = tools::Registry::new(
        r["payload"].clone(),
        sources,
        f.store.clone(),
        Instant::now(),
    )
    .unwrap();
    assert_eq!(
        registry
            .invoke("search_files", &json!({"literal":"x"}))
            .unwrap_err(),
        Error::Invalid("deadline")
    );
}

type FileSnapshot = (PathBuf, Vec<u8>, u64, i64, i64, i64, i64);
pub(super) fn snapshot(path: &std::path::Path) -> Vec<FileSnapshot> {
    let mut out = Vec::new();
    for entry in hostfs::read_dir(path).unwrap() {
        let p = entry.unwrap().path();
        let m = hostfs::metadata(&p).unwrap();
        out.push((
            p.clone(),
            hostfs::read(&p).unwrap(),
            m.ino(),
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
fn reads_are_nonmutating_missing_authority_unknown_and_no_repair() {
    let f = Fixture::new();
    assert!(Authority::read_only(&f.store).is_err());
    assert!(!f.store.exists());
    let (r, receipt) = f.admit();
    let before = snapshot(&f.store);
    for _ in 0..3 {
        for kind in ["lookup", "inspect", "result"] {
            f.query(&r, kind);
        }
    }
    assert_eq!(before, snapshot(&f.store));
    assert!(Authority::read_only(&f.store)
        .unwrap()
        .claim(
            &r["caller"],
            &dto::receipt_ref(&receipt).unwrap(),
            &Granted(r["caller"].clone())
        )
        .unwrap()
        .is_some());
    let before = snapshot(&f.store);
    assert_eq!(
        f.query(&r, "inspect")["observation"]["state"],
        "start_unknown"
    );
    assert_eq!(before, snapshot(&f.store));
    hostfs::write(f.store.join("authority.json"), b"corrupt").unwrap();
    let before = snapshot(&f.store);
    assert!(Authority::read_only(&f.store).unwrap().query(&json!({"contract":dto::CONTRACT,"caller":r["caller"],"reservation_ref":r["payload"]["reservation_ref"]}),"inspect").is_err());
    assert_eq!(before, snapshot(&f.store));
}

#[test]
fn durable_decision_and_start_crash_boundaries_never_duplicate_execution() {
    for point in ["before_rename", "after_rename", "after_sync"] {
        let f = Fixture::new();
        let r = f.reserve_request();
        fs::fail_next(point);
        assert_eq!(
            Authority::mutate(&f.store, &r, &Granted(r["caller"].clone()), true).unwrap_err(),
            Error::Unknown("durability_unconfirmed")
        );
        if point == "before_rename" {
            // A pre-existing directory with missing authority is unknown, never
            // permission to bootstrap over potentially lost native ownership.
            assert!(Authority::mutate(&f.store, &r, &Granted(r["caller"].clone()), true).is_err());
        } else {
            assert_eq!(f.reserve()["authority_revision"], 1);
        }
    }
    for point in ["before_rename", "after_rename", "after_sync"] {
        let f = Fixture::new();
        let r = f.admission();
        fs::fail_next(point);
        assert_eq!(
            Authority::mutate(&f.store, &r, &Granted(r["caller"].clone()), true).unwrap_err(),
            Error::Unknown("durability_unconfirmed")
        );
        let admitted =
            Authority::mutate(&f.store, &r, &Granted(r["caller"].clone()), true).unwrap();
        let reference = dto::receipt_ref(&admitted).unwrap();
        let authority = Authority::read_only(&f.store).unwrap();
        fs::fail_next(point);
        assert_eq!(
            authority
                .claim(&r["caller"], &reference, &Granted(r["caller"].clone()))
                .err()
                .unwrap(),
            Error::Unknown("durability_unconfirmed")
        );
        let can_claim = authority
            .claim(&r["caller"], &reference, &Granted(r["caller"].clone()))
            .unwrap()
            .is_some();
        assert_eq!(can_claim, point == "before_rename");
        assert!(authority
            .claim(&r["caller"], &reference, &Granted(r["caller"].clone()))
            .unwrap()
            .is_none());
    }
}

#[test]
fn missing_initialized_authority_is_never_bootstrapped_or_repaired() {
    let f = Fixture::new();
    let (r, _) = f.admit();
    hostfs::remove_file(f.store.join("authority.json")).unwrap();
    let before = snapshot(&f.store);
    let reserve = f.reserve_request();
    assert!(Authority::mutate(
        &f.store,
        &reserve,
        &Granted(reserve["caller"].clone()),
        true
    )
    .is_err());
    assert!(Authority::read_only(&f.store).unwrap().query(&json!({"contract":dto::CONTRACT,"caller":r["caller"],"reservation_ref":r["payload"]["reservation_ref"]}),"inspect").is_err());
    assert_eq!(before, snapshot(&f.store));
}

#[test]
fn cancellation_before_start_prevents_driver_effects_but_seals_actual_local_stop() {
    let f = Fixture::new();
    let (r, receipt) = f.admit();
    let c = cancel_request(&r, &receipt);
    let ack = Authority::mutate(&f.store, &c, &Granted(c["caller"].clone()), true).unwrap();
    assert_eq!(ack["facts"]["local_termination"], "not_observed");
    let mut d = complete();
    runtime::execute(
        &f.store,
        &r["caller"],
        &dto::receipt_ref(&receipt).unwrap(),
        &mut d,
        &Granted(r["caller"].clone()),
    )
    .unwrap();
    assert_eq!((d.starts, d.joins), (0, 1));
    assert_eq!(f.query(&r, "result")["seal"]["terminal_cause"], "cancelled");
}

#[test]
fn cancellation_joins_an_actual_owned_controlled_producer_thread_before_proof() {
    use std::sync::{atomic::AtomicBool, Arc};
    struct Threaded<'a> {
        f: &'a Fixture,
        r: &'a Value,
        receipt: &'a Value,
        stop: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }
    impl Driver for Threaded<'_> {
        fn start(&mut self, _: &Value) -> Result<Option<String>> {
            let stop = self.stop.clone();
            let stopped = self.stopped.clone();
            self.thread = Some(std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                stopped.store(true, Ordering::SeqCst);
            }));
            Ok(None)
        }
        fn poll(&mut self, _: Option<&Value>) -> Result<Action> {
            let c = cancel_request(self.r, self.receipt);
            let ack = Authority::mutate(&self.f.store, &c, &Granted(c["caller"].clone()), true)?;
            assert_eq!(ack["facts"]["local_termination"], "not_observed");
            assert!(!self.stopped.load(Ordering::SeqCst));
            assert_eq!(
                self.f.query(self.r, "inspect")["observation"]["local_termination"],
                "not_observed"
            );
            Ok(Action::Pending)
        }
        fn stop_and_join(&mut self) -> Result<()> {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(t) = self.thread.take() {
                t.join()
                    .map_err(|_| Error::Unknown("controlled_join_failed"))?;
            }
            assert!(self.stopped.load(Ordering::SeqCst));
            Ok(())
        }
    }
    // A guard also stops/reaps on catchable test unwinding, not only success.
    impl Drop for Threaded<'_> {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(t) = self.thread.take() {
                t.join().expect("controlled producer cleanup");
            }
        }
    }
    let f = Fixture::new();
    let (r, receipt) = f.admit();
    let mut d = Threaded {
        f: &f,
        r: &r,
        receipt: &receipt,
        stop: Arc::new(AtomicBool::new(false)),
        stopped: Arc::new(AtomicBool::new(false)),
        thread: None,
    };
    runtime::execute(
        &f.store,
        &r["caller"],
        &dto::receipt_ref(&receipt).unwrap(),
        &mut d,
        &Granted(r["caller"].clone()),
    )
    .unwrap();
    assert!(d.thread.is_none() && d.stopped.load(Ordering::SeqCst));
    assert_eq!(
        f.query(&r, "inspect")["observation"]["local_termination"],
        "observed"
    );
}

#[test]
fn controlled_execution_tools_and_seals_replay_after_completion() {
    let f = Fixture::new();
    let (r, receipt) = f.admit();
    let reference = dto::receipt_ref(&receipt).unwrap();
    let mut driver = Script::new(vec![
        Action::Tool {
            name: "read_file".into(),
            arguments: json!({"root_index":0,"path":"README.md"}),
        },
        Action::Complete(json!({"utf8":"Synthetic cited finding."})),
    ]);
    assert!(runtime::execute(
        &f.store,
        &r["caller"],
        &reference,
        &mut driver,
        &Granted(r["caller"].clone())
    )
    .unwrap());
    assert_eq!((driver.starts, driver.joins), (1, 1));
    let result = f.query(&r, "result");
    assert_eq!(result["outcome"], "available");
    assert_eq!(result["seal"]["semantic_acceptance"], "unestablished");
    assert_eq!(result["seal"]["request_sha256"], codec::hash("admit", &r));
    assert_eq!(
        result["seal"]["policy_sha256"],
        codec::hash("policy", &r["payload"]["policy"])
    );
    assert_eq!(result["seal"]["transcript"]["last_event"], 3);
    assert!(!runtime::execute(
        &f.store,
        &r["caller"],
        &reference,
        &mut driver,
        &Granted(r["caller"].clone())
    )
    .unwrap());
    assert_eq!(driver.starts, 1);
    assert_eq!(
        Authority::mutate(&f.store, &r, &Granted(r["caller"].clone()), true).unwrap(),
        receipt
    );
    assert_eq!(f.query(&r, "lookup")["receipt"], receipt);
    let before = snapshot(&f.store);
    f.query(&r, "inspect");
    f.query(&r, "result");
    assert_eq!(before, snapshot(&f.store));
}

#[test]
fn untrusted_worker_trusted_fields_and_denied_tool_fail_explicitly() {
    for action in [
        Action::Complete(json!({"utf8":"x","human_acceptance":"accepted"})),
        Action::Tool {
            name: "shell".into(),
            arguments: json!({"command":"touch decoy"}),
        },
        Action::Complete(json!({"utf8":"x".repeat(1048577)})),
    ] {
        let f = Fixture::new();
        let (r, receipt) = f.admit();
        let mut driver = Script::new(vec![action]);
        runtime::execute(
            &f.store,
            &r["caller"],
            &dto::receipt_ref(&receipt).unwrap(),
            &mut driver,
            &Granted(r["caller"].clone()),
        )
        .unwrap();
        assert_eq!(f.query(&r, "result")["seal"]["terminal_cause"], "failed");
        assert_eq!(driver.joins, 1);
    }
}

#[test]
fn reserved_cancel_proves_no_execution_and_releases_capacity_atomically() {
    let f = Fixture::new();
    let receipt = f.reserve();
    let r = json!({"contract":dto::CONTRACT,"operation":"cancel","caller":receipt["caller"],"request_id":"cancel-reserved","payload":{"reservation_ref":dto::receipt_ref(&receipt).unwrap(),"execution_id":null}});
    let ack = Authority::mutate(&f.store, &r, &Granted(r["caller"].clone()), true).unwrap();
    assert_eq!(ack["facts"]["local_termination"], "observed_no_execution");
    assert_eq!(ack["facts"]["capacity_released"], true);
    let o = f.query(&r, "inspect")["observation"].clone();
    assert!(o["admission_ref"].is_null() && o["execution_id"].is_null());
    assert_eq!(o["state"], "terminated");
    assert_eq!(o["terminal_cause"], "cancelled");
    let mut other = f.reserve_request();
    other["caller"]["attempt_id"] = "other".into();
    assert_eq!(
        Authority::mutate(&f.store, &other, &Granted(other["caller"].clone()), true).unwrap()
            ["outcome"],
        "reserved"
    );
}

#[test]
fn cancel_ack_then_join_and_completion_race_preserve_actual_cause() {
    struct Racing<'a> {
        f: &'a Fixture,
        r: &'a Value,
        receipt: &'a Value,
        ack: Option<Value>,
        completed: bool,
        joined: bool,
    }
    impl Driver for Racing<'_> {
        fn start(&mut self, _: &Value) -> Result<Option<String>> {
            Ok(None)
        }
        fn poll(&mut self, _: Option<&Value>) -> Result<Action> {
            let c = cancel_request(self.r, self.receipt);
            self.ack = Some(Authority::mutate(
                &self.f.store,
                &c,
                &Granted(c["caller"].clone()),
                true,
            )?);
            assert_eq!(
                self.ack.as_ref().unwrap()["facts"]["local_termination"],
                "not_observed"
            );
            assert_eq!(
                self.f.query(self.r, "inspect")["observation"]["local_termination"],
                "not_observed"
            );
            Ok(if self.completed {
                Action::Complete(json!({"utf8":"completed before cancel observed"}))
            } else {
                Action::Pending
            })
        }
        fn stop_and_join(&mut self) -> Result<()> {
            self.joined = true;
            Ok(())
        }
    }
    for completed in [false, true] {
        let f = Fixture::new();
        let (r, receipt) = f.admit();
        let mut d = Racing {
            f: &f,
            r: &r,
            receipt: &receipt,
            ack: None,
            completed,
            joined: false,
        };
        runtime::execute(
            &f.store,
            &r["caller"],
            &dto::receipt_ref(&receipt).unwrap(),
            &mut d,
            &Granted(r["caller"].clone()),
        )
        .unwrap();
        assert!(d.joined);
        let result = f.query(&r, "result");
        assert_eq!(
            result["seal"]["terminal_cause"],
            if completed { "completed" } else { "cancelled" }
        );
        let c = cancel_request(&r, &receipt);
        assert_eq!(
            Authority::mutate(&f.store, &c, &Granted(c["caller"].clone()), true).unwrap(),
            d.ack.unwrap()
        );
        assert_eq!(
            f.query(&r, "inspect")["observation"]["local_termination"],
            "observed"
        );
    }
}

#[test]
fn deadline_has_no_false_seal_and_unconfirmed_join_retains_ownership() {
    for join_fails in [false, true] {
        let f = Fixture::new();
        let (r, receipt) = f.admit();
        let mut d = Script::new(vec![]);
        d.stop_fails = join_fails;
        let out = runtime::execute_budget(
            &f.store,
            &r["caller"],
            &dto::receipt_ref(&receipt).unwrap(),
            &mut d,
            Duration::from_millis(5),
            &Granted(r["caller"].clone()),
        );
        assert_eq!(out.is_err(), join_fails);
        let o = f.query(&r, "inspect")["observation"].clone();
        if join_fails {
            assert_eq!(o["local_termination"], "not_observed");
            assert!(o["terminal_cause"].is_null());
            let mut other = f.reserve_request();
            other["caller"]["attempt_id"] = "other".into();
            assert_eq!(
                Authority::mutate(&f.store, &other, &Granted(other["caller"].clone()), true)
                    .unwrap()["reason"],
                "capacity_unavailable"
            );
        } else {
            assert_eq!(o["terminal_cause"], "deadline");
            assert_eq!(o["local_termination"], "observed");
        }
        assert!(o["result_ref"].is_null());
        assert_eq!(f.query(&r, "result")["outcome"], "not_available");
    }
}

#[test]
fn seal_publication_crashes_orphans_and_tampering_fail_closed() {
    for point in ["before_rename", "after_rename", "after_sync"] {
        let f = Fixture::new();
        let (r, receipt) = f.admit();
        let a = Authority::read_only(&f.store).unwrap();
        let claim = a
            .claim(
                &r["caller"],
                &dto::receipt_ref(&receipt).unwrap(),
                &Granted(r["caller"].clone()),
            )
            .unwrap()
            .unwrap();
        a.running(&claim.owner, None).unwrap();
        fs::fail_next(point);
        assert!(a
            .finish(&claim.owner, b"x", b"{\"event\":1}\n", 1, "completed")
            .is_err());
        let result = f.query(&r, "result");
        assert_eq!(
            result["outcome"],
            if point == "before_rename" {
                "not_available"
            } else {
                "available"
            }
        );
        let mut d = complete();
        assert!(!runtime::execute(
            &f.store,
            &r["caller"],
            &dto::receipt_ref(&receipt).unwrap(),
            &mut d,
            &Granted(r["caller"].clone())
        )
        .unwrap());
        assert_eq!(d.starts, 0);
    }
    let f = Fixture::new();
    let (r, receipt) = f.admit();
    runtime::execute(
        &f.store,
        &r["caller"],
        &dto::receipt_ref(&receipt).unwrap(),
        &mut complete(),
        &Granted(r["caller"].clone()),
    )
    .unwrap();
    let artifact = hostfs::read_dir(&f.store)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("artifact-")
        })
        .unwrap();
    hostfs::write(artifact, b"SYNTHETIC_TAMPERING").unwrap();
    let selector = json!({"contract":dto::CONTRACT,"caller":r["caller"],"reservation_ref":r["payload"]["reservation_ref"]});
    assert_eq!(
        Authority::read_only(&f.store)
            .unwrap()
            .query(&selector, "result")
            .unwrap_err(),
        Error::Unknown("authority_corrupt")
    );
}

#[test]
fn public_receipt_observation_response_and_seal_nullability_catalog() {
    let c = vectors()["chain"].clone();
    let rejection = json!({"contract":dto::CONTRACT,"operation":"admit","caller":c["admit_request"]["caller"],"request_id":"rejected","request_sha256":"0".repeat(64),"outcome":"rejected","reason":"denied","authority_revision":1,"facts":{"execution_authorized":false,"execution_id":null,"reservation_ref":null}});
    dto::receipt(&rejection).unwrap();
    for variant in 0..4 {
        let mut r = rejection.clone();
        match variant {
            0 => r["facts"]["execution_authorized"] = true.into(),
            1 => r["facts"]["execution_id"] = "bad".into(),
            2 => {
                r["facts"]
                    .as_object_mut()
                    .unwrap()
                    .remove("reservation_ref");
            }
            _ => r["reason"] = "".into(),
        };
        assert!(dto::receipt(&r).is_err());
    }
    let running = c["lookup_running"]["current"].clone();
    for variant in 0..6 {
        let mut o = running.clone();
        match variant {
            0 => o["state"] = "reserved".into(),
            1 => o["execution_id"] = Value::Null,
            2 => o["state"] = "result_available".into(),
            3 => o["result_ref"] = c["seal_ref"].clone(),
            4 => o["terminal_cause"] = "completed".into(),
            _ => o["local_termination"] = "observed_no_execution".into(),
        };
        assert!(dto::observation(&o, false).is_err(), "{variant}");
    }
    for variant in 0..5 {
        let (mut v, kind) = if variant < 2 {
            (c["lookup_running"].clone(), "lookup")
        } else if variant == 2 {
            (
                json!({"contract":dto::CONTRACT,"selector":{"contract":dto::CONTRACT,"caller":running["caller"],"reservation_ref":running["reservation_ref"]},"outcome":"not_found","observation":running}),
                "inspect",
            )
        } else {
            (
                json!({"contract":dto::CONTRACT,"selector":{"contract":dto::CONTRACT,"caller":running["caller"],"reservation_ref":running["reservation_ref"]},"outcome":"not_available","observation":running,"seal":c["result_seal"],"seal_ref":null}),
                "result",
            )
        };
        match variant {
            0 => v["outcome"] = "not_found".into(),
            1 => v["receipt_ref"] = Value::Null,
            4 => {
                v["outcome"] = "available".into();
                v["observation"] = Value::Null;
            }
            _ => (),
        };
        assert!(dto::response(&v, kind, true).is_err());
    }
    let mut seal = c["result_seal"].clone();
    seal["semantic_acceptance"] = "accepted".into();
    assert!(dto::seal(&seal).is_err());
    let mut seal = c["result_seal"].clone();
    seal["result"]["path"] = "/worker/chosen".into();
    assert!(dto::seal(&seal).is_err());
}

#[test]
fn authority_and_seal_foreign_binding_corruption_even_with_recomputed_checksum() {
    for field in [
        "caller",
        "request_sha256",
        "policy_sha256",
        "admission_ref",
        "result",
    ] {
        let f = Fixture::new();
        let (r, receipt) = f.admit();
        runtime::execute(
            &f.store,
            &r["caller"],
            &dto::receipt_ref(&receipt).unwrap(),
            &mut complete(),
            &Granted(r["caller"].clone()),
        )
        .unwrap();
        let path = f.store.join("authority.json");
        let mut v = codec::parse_bounded(&hostfs::read(&path).unwrap(), 32 << 20).unwrap();
        let seal = &mut v["body"]["attempts"][0]["seal"];
        match field {
            "caller" => seal["caller"]["attempt_id"] = "foreign".into(),
            "admission_ref" => seal["admission_ref"]["sha256"] = "0".repeat(64).into(),
            "result" => seal["result"]["id"] = "/foreign/path".into(),
            _ => seal[field] = "0".repeat(64).into(),
        };
        let reference = dto::seal_ref(&v["body"]["attempts"][0]["seal"]);
        v["body"]["attempts"][0]["observation"]["result_ref"] = reference;
        v["sha256"] = codec::sha(&codec::canonical(&v["body"])).into();
        hostfs::write(&path, codec::canonical(&v)).unwrap();
        let selector = json!({"contract":dto::CONTRACT,"caller":r["caller"],"reservation_ref":r["payload"]["reservation_ref"]});
        assert!(
            Authority::read_only(&f.store)
                .unwrap()
                .query(&selector, "result")
                .is_err(),
            "{field}"
        );
    }
}

#[test]
fn review_local_u64_identity_roundtrip_lookup_cancel_and_claim() {
    for n in [codec::SAFE_UINT + 1, u64::MAX] {
        let id = fs::Identity { dev: n, ino: n };
        let encoded = serde_json::to_value(&id).unwrap();
        assert_eq!(encoded["ino"], n.to_string());
        let parsed = codec::parse(&codec::canonical(&encoded)).unwrap();
        assert_eq!(serde_json::from_value::<fs::Identity>(parsed).unwrap(), id);
        let f = Fixture::new();
        let (r, receipt) = f.admit();
        let a = Authority::read_only(&f.store).unwrap();
        a.synthetic_identity_roundtrip(id).unwrap();
        assert_eq!(f.query(&r, "lookup")["receipt"], receipt);
        let c = cancel_request(&r, &receipt);
        assert_eq!(
            Authority::mutate(&f.store, &c, &Granted(c["caller"].clone()), true).unwrap()
                ["outcome"],
            "cancel_acknowledged"
        );
        assert!(a
            .claim(
                &r["caller"],
                &dto::receipt_ref(&receipt).unwrap(),
                &Granted(r["caller"].clone())
            )
            .unwrap()
            .is_some());
    }
}

#[test]
fn release_resolves_exact_retained_admission_and_binding_without_resetting_claim() {
    struct Current<'a> {
        request: &'a Value,
        binding: Binding,
        not_before: u64,
        calls: std::cell::Cell<usize>,
    }
    impl Consent for Current<'_> {
        fn caller(&self, _: &Value, _: u64) -> Result<Binding> {
            panic!("dispatch must use the exact admission resolver")
        }
        fn admission(&self, _: &Value, _: u64) -> Result<()> {
            panic!("dispatch must use the exact admission resolver")
        }
        fn resolve_admission(&self, request: &Value, now: u64) -> Result<Binding> {
            assert_eq!(request, self.request);
            assert!(now >= self.not_before);
            self.calls.set(self.calls.get() + 1);
            Ok(self.binding.clone())
        }
    }
    for field in ["authority", "workspace", "epoch"] {
        let f = Fixture::new();
        let (r, receipt) = f.admit();
        let granted = Granted(r["caller"].clone());
        let a = Authority::read_only(&f.store).unwrap();
        let reference = dto::receipt_ref(&receipt).unwrap();
        let claim = a
            .claim(&r["caller"], &reference, &granted)
            .unwrap()
            .unwrap();
        let mut binding = granted.caller(&r["caller"], authority::now()).unwrap();
        match field {
            "authority" => binding.authority_id = "foreign".into(),
            "workspace" => binding.workspace_id = "foreign".into(),
            _ => binding.epoch = "foreign".into(),
        }
        let consent = Current {
            request: &r,
            binding,
            not_before: authority::now(),
            calls: std::cell::Cell::new(0),
        };
        let before = snapshot(&f.store);
        assert_eq!(
            a.dispatch(&claim.owner, &consent, || panic!(
                "foreign binding released"
            ))
            .unwrap_err(),
            Error::Invalid("authority_binding_mismatch")
        );
        assert_eq!(consent.calls.get(), 1);
        assert_eq!(snapshot(&f.store), before);
        assert!(a
            .claim(&r["caller"], &reference, &granted)
            .unwrap()
            .is_none());
        let o = f.query(&r, "inspect")["observation"].clone();
        assert_eq!(o["state"], "start_unknown");
        assert_eq!(o["local_termination"], "not_observed");
        let body = codec::parse_bounded(
            &hostfs::read(f.store.join("authority.json")).unwrap(),
            32 << 20,
        )
        .unwrap();
        assert_eq!(body["body"]["attempts"][0]["task"]["capacity_held"], true);
    }
}

#[test]
fn review_historical_replay_cannot_supply_current_exact_claim_consent() {
    struct Denied(Granted);
    impl Consent for Denied {
        fn caller(&self, c: &Value, n: u64) -> Result<Binding> {
            self.0.caller(c, n)
        }
        fn admission(&self, _: &Value, _: u64) -> Result<()> {
            Err(Error::Invalid("current_exact_consent_denied"))
        }
    }
    let f = Fixture::new();
    let (r, receipt) = f.admit();
    let denied = Denied(Granted(r["caller"].clone()));
    assert_eq!(
        Authority::mutate(&f.store, &r, &denied, true).unwrap(),
        receipt
    );
    let mut d = complete();
    assert_eq!(
        runtime::execute(
            &f.store,
            &r["caller"],
            &dto::receipt_ref(&receipt).unwrap(),
            &mut d,
            &denied
        )
        .unwrap_err(),
        Error::Invalid("current_exact_consent_denied")
    );
    assert_eq!(d.starts, 0);
    assert_eq!(f.query(&r, "inspect")["observation"]["state"], "admitted");
}

#[test]
fn review_missing_store_admit_cancel_leave_absent_then_reserve_succeeds() {
    for op in ["admit", "cancel"] {
        let f = Fixture::new();
        let mut r = positive("final-admission");
        if op == "cancel" {
            r = cancel_request(&r, &vectors()["chain"]["admit_receipt"]);
        }
        assert!(Authority::mutate(&f.store, &r, &Granted(r["caller"].clone()), true).is_err());
        assert!(!f.store.exists());
        assert_eq!(f.reserve()["outcome"], "reserved");
    }
}

#[test]
fn review_consent_expiry_during_writer_wait_blocks_reserve_and_cancel() {
    use std::sync::{atomic::AtomicBool, mpsc};
    struct Notify {
        c: LocalConsent,
        tx: mpsc::Sender<()>,
        first: AtomicBool,
    }
    impl Consent for Notify {
        fn caller(&self, c: &Value, n: u64) -> Result<Binding> {
            let b = self.c.caller(c, n)?;
            if !self.first.swap(true, Ordering::SeqCst) {
                self.tx.send(()).unwrap();
            }
            Ok(b)
        }
        fn admission(&self, r: &Value, n: u64) -> Result<()> {
            self.c.admission(r, n)
        }
    }
    for op in ["reserve", "cancel"] {
        let f = Fixture::new();
        let r = f.admission();
        let mut doc = consent_document(&r);
        doc["expires_unix_ms"] = (authority::now() + 300).into();
        let c = LocalConsent::parse(&codec::canonical(&doc)).unwrap();
        let request = if op == "reserve" {
            f.reserve_request()
        } else {
            cancel_request(&r, &json!({"facts":{"execution_id":null}}))
        };
        let dir = fs::Dir::absolute(&f.store).unwrap();
        let lock = dir.lock().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                Authority::mutate(
                    &f.store,
                    &request,
                    &Notify {
                        c,
                        tx,
                        first: AtomicBool::new(false),
                    },
                    true,
                )
            });
            rx.recv_timeout(Duration::from_secs(1)).unwrap();
            while authority::now() <= doc["expires_unix_ms"].as_u64().unwrap() {
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(lock);
            assert_eq!(
                waiter.join().unwrap().unwrap_err(),
                Error::Invalid("consent_denied")
            );
        });
        assert_eq!(f.query(&r, "inspect")["observation"]["state"], "reserved");
    }
}

#[test]
fn review_seal_only_retry_uses_current_owner_not_provider_restart_or_orphan_adoption() {
    for point in ["before_rename", "after_rename", "after_sync"] {
        let f = Fixture::new();
        let (r, receipt) = f.admit();
        let a = Authority::read_only(&f.store).unwrap();
        let claim = a
            .claim(
                &r["caller"],
                &dto::receipt_ref(&receipt).unwrap(),
                &Granted(r["caller"].clone()),
            )
            .unwrap()
            .unwrap();
        a.running(&claim.owner, None).unwrap();
        fs::fail_next(point);
        assert!(a
            .finish(&claim.owner, b"x", b"{\"event\":1}\n", 1, "completed")
            .is_err());
        a.finish(&claim.owner, b"x", b"{\"event\":1}\n", 1, "completed")
            .unwrap();
        assert_eq!(f.query(&r, "result")["outcome"], "available");
        assert!(a
            .finish(&claim.owner, b"changed", b"{\"event\":1}\n", 1, "completed")
            .is_err());
        assert!(a
            .claim(
                &r["caller"],
                &dto::receipt_ref(&receipt).unwrap(),
                &Granted(r["caller"].clone())
            )
            .unwrap()
            .is_none());
    }
}

#[test]
fn review_foreign_artifact_id_rejected_even_with_identical_bytes() {
    let f = Fixture::new();
    let (r, receipt) = f.admit();
    runtime::execute(
        &f.store,
        &r["caller"],
        &dto::receipt_ref(&receipt).unwrap(),
        &mut complete(),
        &Granted(r["caller"].clone()),
    )
    .unwrap();
    let p = f.store.join("authority.json");
    let mut v = codec::parse_bounded(&hostfs::read(&p).unwrap(), 32 << 20).unwrap();
    let old = v["body"]["attempts"][0]["seal"]["result"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let foreign = "wresult_another_execution";
    let old_name = format!("artifact-{}", codec::sha(old.as_bytes()));
    let foreign_name = format!("artifact-{}", codec::sha(foreign.as_bytes()));
    // Matching payload/hash/count is not ownership; even the copied envelope is
    // otherwise intact. Recomputed outer checksums do not make this ID native.
    let bytes = hostfs::read(f.store.join(old_name)).unwrap();
    hostfs::write(f.store.join(&foreign_name), bytes).unwrap();
    hostfs::set_permissions(
        f.store.join(foreign_name),
        hostfs::Permissions::from_mode(0o600),
    )
    .unwrap();
    v["body"]["attempts"][0]["seal"]["result"]["id"] = foreign.into();
    v["body"]["attempts"][0]["observation"]["result_ref"] =
        dto::seal_ref(&v["body"]["attempts"][0]["seal"]);
    v["sha256"] = codec::sha(&codec::canonical(&v["body"])).into();
    hostfs::write(p, codec::canonical(&v)).unwrap();
    assert!(Authority::read_only(&f.store).unwrap().query(&json!({"contract":dto::CONTRACT,"caller":r["caller"],"reservation_ref":r["payload"]["reservation_ref"]}),"result").is_err());
}

#[test]
fn review_claim_reads_current_operator_file_after_lock_not_invocation_snapshot() {
    let f = Fixture::new();
    let mut r = f.admission();
    let mut doc = consent_document(&r);
    let c = local_consent(&mut r, &doc);
    let receipt = Authority::mutate(&f.store, &r, &c, true).unwrap();
    let path = f.path.join("operator-consent.json");
    hostfs::write(&path, codec::canonical(&doc)).unwrap();
    hostfs::set_permissions(&path, hostfs::Permissions::from_mode(0o600)).unwrap();
    let dir = fs::Dir::absolute(&f.store).unwrap();
    let lock = dir.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            tx.send(()).unwrap();
            Authority::read_only(&f.store).unwrap().claim(
                &r["caller"],
                &dto::receipt_ref(&receipt).unwrap(),
                &consent::FileConsent(path.clone()),
            )
        });
        rx.recv_timeout(Duration::from_secs(1)).unwrap();
        doc["revoked"] = true.into();
        hostfs::write(&path, codec::canonical(&doc)).unwrap();
        drop(lock);
        assert_eq!(
            waiter.join().unwrap().err().unwrap(),
            Error::Invalid("consent_denied")
        );
    });
    doc["revoked"] = false.into();
    doc["admission"] = Value::Null;
    hostfs::write(&path, codec::canonical(&doc)).unwrap();
    let c = consent::FileConsent(path);
    assert_eq!(Authority::mutate(&f.store, &r, &c, true).unwrap(), receipt);
    let mut d = complete();
    assert!(runtime::execute(
        &f.store,
        &r["caller"],
        &dto::receipt_ref(&receipt).unwrap(),
        &mut d,
        &c
    )
    .is_err());
    assert_eq!(d.starts, 0);
    assert_eq!(f.query(&r, "inspect")["observation"]["state"], "admitted");
}

#[test]
fn review_seal_retry_reconfirms_partial_artifact_durability_before_availability() {
    let f = Fixture::new();
    let (r, receipt) = f.admit();
    let a = Authority::read_only(&f.store).unwrap();
    let claim = a
        .claim(
            &r["caller"],
            &dto::receipt_ref(&receipt).unwrap(),
            &Granted(r["caller"].clone()),
        )
        .unwrap()
        .unwrap();
    a.running(&claim.owner, None).unwrap();
    fs::fail_next("artifact_before_sync");
    assert!(a
        .finish(&claim.owner, b"x", b"{\"event\":1}\n", 1, "completed")
        .is_err());
    assert_eq!(f.query(&r, "result")["outcome"], "not_available");
    fs::fail_next("reconfirm_before_sync");
    assert!(a
        .finish(&claim.owner, b"x", b"{\"event\":1}\n", 1, "completed")
        .is_err());
    assert_eq!(f.query(&r, "result")["outcome"], "not_available");
    a.finish(&claim.owner, b"x", b"{\"event\":1}\n", 1, "completed")
        .unwrap();
    assert_eq!(f.query(&r, "result")["outcome"], "available");
}
