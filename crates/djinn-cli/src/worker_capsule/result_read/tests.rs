use super::*;
use crate::worker_capsule::tests::{snapshot, Fixture, Granted};
use std::fs;
use std::os::unix::fs::symlink;

fn seed(request: &Value) -> Value {
    json!({"contract":CONTRACT,"caller":request["caller"],
        "reservation_ref":request["payload"]["reservation_ref"],
        "seal_ref":{"id":"unknown-seal","sha256":"0".repeat(64)},
        "artifact_ref":{"id":"unknown-result","sha256":"0".repeat(64)},
        "offset":0,"max_bytes":16384})
}

fn sealed(bytes: &[u8]) -> (Fixture, Value, Value) {
    let f = Fixture::new();
    let (request, receipt) = f.admit();
    let a = Authority::read_only(&f.store).unwrap();
    let claim = a
        .claim(
            &request["caller"],
            &dto::receipt_ref(&receipt).unwrap(),
            &Granted(request["caller"].clone()),
        )
        .unwrap()
        .unwrap();
    a.running(&claim.owner, None).unwrap();
    a.finish(
        &claim.owner,
        bytes,
        b"{\"event\":1,\"private\":\"TRANSCRIPT_NOT_FOR_EXPORT\"}\n",
        1,
        "completed",
    )
    .unwrap();
    let result = f.query(&request, "result");
    let mut selector = seed(&request);
    selector["seal_ref"] = result["seal_ref"].clone();
    selector["artifact_ref"] = json!({"id":result["seal"]["result"]["id"],
        "sha256":result["seal"]["result"]["sha256"]});
    (f, selector, request)
}

fn get(f: &Fixture, selector: &Value) -> Result<Value> {
    read(
        &f.store,
        &codec::canonical(selector),
        Instant::now() + Duration::from_secs(3),
    )
}

fn octets(v: &Value) -> Vec<u8> {
    v["bytes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| u8::try_from(n.as_u64().unwrap()).unwrap())
        .collect()
}

fn artifact_path(f: &Fixture, reference: &Value) -> std::path::PathBuf {
    f.store.join(format!(
        "artifact-{}",
        codec::sha(reference["id"].as_str().unwrap().as_bytes())
    ))
}

#[test]
fn selected_result_read_binding_precedes_native_artifacts_and_preserves_no_effects() {
    use std::os::unix::fs::MetadataExt;
    let (f, q, request) = sealed(b"selected native-owned result");
    let m = fs::metadata(&f.store).unwrap();
    let expected = ReadSelection {
        binding: super::super::consent::Binding {
            authority_id: request["caller"]["authority_id"].as_str().unwrap().into(),
            workspace_id: "synthetic-workspace".into(),
            epoch: "synthetic-epoch".into(),
        },
        root_identity: super::super::fs::Identity {
            dev: m.dev(),
            ino: m.ino(),
        },
    };
    let get_selected = |e: &ReadSelection| {
        read_selected(
            &f.store,
            &codec::canonical(&q),
            Instant::now() + Duration::from_secs(3),
            Some(e),
        )
    };
    let before = snapshot(&f.store);
    assert_eq!(
        octets(&get_selected(&expected).unwrap()),
        b"selected native-owned result"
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
            get_selected(&foreign).unwrap_err(),
            Error::Invalid("selector_mismatch")
        );
    }
    assert_eq!(snapshot(&f.store), before);
    let metadata = f.query(&request, "result");
    fs::write(
        artifact_path(&f, &metadata["seal"]["transcript"]),
        b"corrupt transcript",
    )
    .unwrap();
    let mut foreign = expected.clone();
    foreign.binding.epoch = "foreign".into();
    // Root and binding failure must precede native artifact reads/verification.
    assert_eq!(
        get_selected(&foreign).unwrap_err(),
        Error::Invalid("selector_mismatch")
    );
    foreign = expected.clone();
    foreign.root_identity.ino ^= 1;
    assert_eq!(
        get_selected(&foreign).unwrap_err(),
        Error::Invalid("selector_mismatch")
    );
    assert_eq!(
        get_selected(&expected).unwrap_err(),
        Error::Unknown("artifact_corrupt")
    );
}

#[test]
fn result_read_exact_chunks_reassemble_full_raw_digest_and_eof() {
    let bytes: Vec<u8> = (0..70001).map(|i| (i % 256) as u8).collect();
    let (f, mut q, request) = sealed(&bytes);
    let before = snapshot(&f.store);
    let mut assembled = Vec::new();
    loop {
        let response = get(&f, &q).unwrap();
        dto::object(
            &response,
            &[
                "contract",
                "selector",
                "outcome",
                "total_bytes",
                "bytes",
                "next_offset",
                "complete",
            ],
        )
        .unwrap();
        assert_eq!(response["selector"], q);
        assert_eq!(response["outcome"], "available");
        assert_eq!(response["total_bytes"], bytes.len());
        assert!(codec::canonical(&response).len() < MAX_RESPONSE);
        let chunk = octets(&response);
        assert!(!chunk.is_empty() && chunk.len() <= MAX_CHUNK as usize);
        assembled.extend(chunk);
        assert_eq!(response["next_offset"], assembled.len());
        q["offset"] = response["next_offset"].clone();
        if response["complete"] == true {
            break;
        }
    }
    assert_eq!(assembled, bytes);
    assert_eq!(codec::sha(&assembled), q["artifact_ref"]["sha256"]);
    let eof = get(&f, &q).unwrap();
    assert_eq!(octets(&eof), Vec::<u8>::new());
    assert_eq!(eof["complete"], true);
    q["offset"] = 32769.into();
    q["max_bytes"] = 3.into();
    assert_eq!(octets(&get(&f, &q).unwrap()), bytes[32769..32772]);
    // Pilot metadata remains a distinct closed shape, unchanged by body reads.
    let old = f.query(&request, "result");
    dto::object(
        &old,
        &[
            "contract",
            "selector",
            "outcome",
            "observation",
            "seal_ref",
            "seal",
        ],
    )
    .unwrap();
    assert_eq!(old["contract"], dto::CONTRACT);
    assert_eq!(old["seal_ref"], q["seal_ref"]);
    assert_eq!(snapshot(&f.store), before);
}

#[test]
fn result_read_empty_non_utf8_maximum_result_and_known_offset_bounds() {
    for bytes in [
        Vec::new(),
        vec![0, 255, 128, 10],
        vec![255; MAX_RESULT as usize],
    ] {
        let (f, mut q, _) = sealed(&bytes);
        let response = get(&f, &q).unwrap();
        assert_eq!(
            octets(&response),
            bytes[..bytes.len().min(MAX_CHUNK as usize)]
        );
        assert_eq!(response["complete"], bytes.len() <= MAX_CHUNK as usize);
        q["offset"] = bytes.len().into();
        let eof = get(&f, &q).unwrap();
        assert_eq!(eof["bytes"], json!([]));
        assert_eq!(eof["next_offset"], bytes.len());
        assert_eq!(eof["complete"], true);
        if bytes.len() < MAX_RESULT as usize {
            q["offset"] = (bytes.len() + 1).into();
            assert_eq!(
                get(&f, &q).unwrap_err(),
                Error::Invalid("selector_mismatch")
            );
        }
    }
}

#[test]
fn result_read_strict_closed_schema_scalar_and_document_limits() {
    let f = Fixture::new();
    let (r, _) = f.admit();
    let q = seed(&r);
    let raw = String::from_utf8(codec::canonical(&q)).unwrap();
    let mut invalid = vec![
        raw.replacen("\"offset\":0", "\"offset\":0,\"offset\":0", 1),
        raw.replacen("\"offset\":0", "\"offset\":-0", 1),
        raw.replacen("\"offset\":0", "\"offset\":1.0", 1),
        raw.replacen("\"offset\":0", "\"offset\":1e0", 1),
        raw.replacen("\"offset\":0", "\"offset\":9007199254740992", 1),
        format!("{raw} true"),
    ];
    for (key, value) in [
        ("offset", json!(-1)),
        ("offset", json!(1048577)),
        ("offset", json!(null)),
        ("max_bytes", json!(0)),
        ("max_bytes", json!(16385)),
        ("max_bytes", json!(true)),
        ("extra", json!(true)),
        ("trust_local_controller", json!(true)),
        ("contract", json!(dto::CONTRACT)),
    ] {
        let mut bad = q.clone();
        bad[key] = value;
        invalid.push(String::from_utf8(codec::canonical(&bad)).unwrap());
    }
    for key in [
        "caller",
        "reservation_ref",
        "seal_ref",
        "artifact_ref",
        "offset",
        "max_bytes",
    ] {
        let mut bad = q.clone();
        bad.as_object_mut().unwrap().remove(key);
        invalid.push(String::from_utf8(codec::canonical(&bad)).unwrap());
    }
    let mut nested = q.clone();
    nested["artifact_ref"]["path"] = "authority.json".into();
    invalid.push(String::from_utf8(codec::canonical(&nested)).unwrap());
    for bad in invalid {
        assert_eq!(
            selector(bad.as_bytes()).unwrap_err(),
            Error::Invalid("schema_invalid"),
            "{bad}"
        );
    }
    assert_eq!(
        selector(&[b' '; codec::MAX_REQUEST + 1]).unwrap_err(),
        Error::Invalid("read_limit")
    );
    assert_eq!(
        selector(&[0xff]).unwrap_err(),
        Error::Invalid("schema_invalid")
    );
    assert!(selector(&codec::canonical(&q)).is_ok());
}

#[test]
fn result_read_missing_authority_unknown_absent_target_and_unsealed_selection_closed() {
    let f = Fixture::new();
    let r = f.admission();
    let q = seed(&r);
    assert_eq!(get(&f, &q).unwrap()["outcome"], "not_available");
    let mut absent = q.clone();
    absent["caller"]["attempt_id"] = "proven-absent-attempt".into();
    absent["reservation_ref"]["id"] = "absent-reservation".into();
    absent["reservation_ref"]["sha256"] = "1".repeat(64).into();
    let before = snapshot(&f.store);
    for (selected, outcome) in [(&q, "not_available"), (&absent, "not_found")] {
        let v = get(&f, selected).unwrap();
        assert_eq!(v["outcome"], outcome);
        for key in ["total_bytes", "bytes", "next_offset", "complete"] {
            assert!(v[key].is_null());
        }
    }
    assert_eq!(snapshot(&f.store), before);
    fs::remove_file(f.store.join("authority.json")).unwrap();
    assert_eq!(
        get(&f, &q).unwrap_err(),
        Error::Unknown("authority_unavailable")
    );
    assert!(!f.store.join("authority.json").exists());
    fs::write(f.store.join("authority.json"), b"corrupt").unwrap();
    assert_eq!(
        get(&f, &q).unwrap_err(),
        Error::Unknown("authority_unavailable")
    );
    let missing = Fixture::new();
    assert_eq!(
        get(&missing, &q).unwrap_err(),
        Error::Unknown("authority_unavailable")
    );
    assert!(!missing.store.exists());
}

fn sealed_a_unsealed_b() -> (Fixture, Value, Value) {
    let (f, a, request) = sealed(b"sealed A result");
    let mut caller = request["caller"].clone();
    caller["attempt_id"] = "unsealed-b".into();
    let reserve = json!({"contract":dto::CONTRACT,"operation":"reserve","caller":caller,
        "request_id":"reserve-unsealed-b","payload":{"purpose":"contribute","pool":"local-readonly","units":1}});
    let receipt = Authority::mutate(&f.store, &reserve, &Granted(caller.clone()), true).unwrap();
    assert_eq!(receipt["outcome"], "reserved");
    let mut b = seed(&request);
    b["caller"] = caller;
    b["reservation_ref"] = dto::receipt_ref(&receipt).unwrap();
    (f, a, b)
}

fn invoke(f: &Fixture, selector: &Value) -> (Value, i32) {
    let request = f.path.join("result-read.json");
    fs::write(&request, codec::canonical(selector)).unwrap();
    run(&f.store, &request, true)
}

fn assert_unsealed_unknown(f: &Fixture, b: &Value) {
    assert_eq!(
        invoke(f, b),
        (
            json!({"contract":CONTRACT,"selector":b,"outcome":"not_available",
                "total_bytes":null,"bytes":null,"next_offset":null,"complete":null}),
            2
        )
    );
}

fn assert_unsealed_foreign_rejected(foreign_seal: bool, foreign_artifact: bool) {
    let (f, a, b) = sealed_a_unsealed_b();
    let before = snapshot(&f.store);
    assert_unsealed_unknown(&f, &b);
    let mut bad = b.clone();
    if foreign_seal {
        bad["seal_ref"] = a["seal_ref"].clone();
    }
    if foreign_artifact {
        bad["artifact_ref"] = a["artifact_ref"].clone();
    }
    let actual = invoke(&f, &bad);
    assert_eq!(snapshot(&f.store), before);
    // Exactly this closed error: no data fields or partial result bytes.
    assert_eq!(
        actual,
        (
            json!({"contract":CONTRACT,"outcome":"invalid_request","reason":"selector_mismatch"}),
            1
        )
    );
    // A rejected foreign selector cannot poison subsequent placeholder reads.
    assert_unsealed_unknown(&f, &b);
    assert_eq!(octets(&get(&f, &a).unwrap()), b"sealed A result");
    assert_eq!(snapshot(&f.store), before);
}

#[test]
fn result_read_unsealed_known_foreign_seal_rejected() {
    assert_unsealed_foreign_rejected(true, false);
}

#[test]
fn result_read_unsealed_known_foreign_artifact_rejected() {
    assert_unsealed_foreign_rejected(false, true);
}

#[test]
fn result_read_unsealed_known_foreign_both_rejected() {
    assert_unsealed_foreign_rejected(true, true);
}

#[test]
fn result_read_unsealed_unknown_placeholders_remain_not_available() {
    let (f, a, b) = sealed_a_unsealed_b();
    let before = snapshot(&f.store);
    assert_unsealed_unknown(&f, &b);
    assert_eq!(octets(&get(&f, &a).unwrap()), b"sealed A result");
    assert_unsealed_unknown(&f, &b);
    assert_eq!(snapshot(&f.store), before);
}

#[test]
fn result_read_foreign_selectors_never_redirect_to_paths_transcripts_or_control_data() {
    let (f, q, r) = sealed(b"selected result");
    let old = f.query(&r, "result");
    let before = snapshot(&f.store);
    for (key, value) in [
        (
            "caller",
            json!({"authority_id":"foreign","run_id":"run","assignment_id":"assignment","attempt_id":"attempt"}),
        ),
        (
            "reservation_ref",
            json!({"id":"foreign","sha256":"0".repeat(64)}),
        ),
        ("seal_ref", json!({"id":"foreign","sha256":"0".repeat(64)})),
        (
            "artifact_ref",
            json!({"id":old["seal"]["transcript"]["id"],"sha256":old["seal"]["transcript"]["sha256"]}),
        ),
        (
            "artifact_ref",
            json!({"id":"foreign-result-id","sha256":q["artifact_ref"]["sha256"]}),
        ),
        (
            "artifact_ref",
            json!({"id":"../authority.json","sha256":q["artifact_ref"]["sha256"]}),
        ),
        (
            "artifact_ref",
            json!({"id":"/private/consent.json","sha256":q["artifact_ref"]["sha256"]}),
        ),
        (
            "artifact_ref",
            json!({"id":"provider.json","sha256":q["artifact_ref"]["sha256"]}),
        ),
    ] {
        let mut bad = q.clone();
        bad[key] = value;
        assert_eq!(
            get(&f, &bad).unwrap_err(),
            Error::Invalid("selector_mismatch")
        );
    }
    let mut foreign = q.clone();
    foreign["caller"]["attempt_id"] = "another-attempt".into();
    assert_eq!(
        get(&f, &foreign).unwrap_err(),
        Error::Invalid("selector_mismatch")
    );
    assert_eq!(snapshot(&f.store), before);
}

#[test]
fn result_read_tampered_missing_foreign_same_content_and_symlink_artifacts_refused() {
    for mode in [
        "missing",
        "body",
        "owner",
        "foreign",
        "symlink",
        "transcript",
    ] {
        let (f, q, r) = sealed(b"same bytes");
        let path = artifact_path(&f, &q["artifact_ref"]);
        match mode {
            "missing" => fs::remove_file(&path).unwrap(),
            "body" => fs::write(&path, b"tampered").unwrap(),
            "owner" => {
                let bytes = fs::read(&path).unwrap();
                let split = bytes.iter().position(|b| *b == b'\n').unwrap();
                let mut header = codec::parse(&bytes[..split]).unwrap();
                header["owner_sha256"] = "0".repeat(64).into();
                let mut changed = codec::canonical(&header);
                changed.push(b'\n');
                changed.extend_from_slice(&bytes[split + 1..]);
                fs::write(&path, changed).unwrap();
            }
            "foreign" => {
                let (other, other_q, _) = sealed(b"same bytes");
                // Synthetic stores have identical Callers and deterministic IDs.
                // Even same-ID/same-content envelopes need the selected Owner.
                assert_eq!(q["artifact_ref"], other_q["artifact_ref"]);
                fs::copy(artifact_path(&other, &other_q["artifact_ref"]), &path).unwrap();
            }
            "symlink" => {
                let outside = f.path.join("private-control");
                fs::write(&outside, b"PRIVATE_CONTROL_NOT_FOR_EXPORT").unwrap();
                fs::remove_file(&path).unwrap();
                symlink(outside, &path).unwrap();
            }
            "transcript" => {
                let old = f.query(&r, "result");
                fs::write(
                    artifact_path(&f, &old["seal"]["transcript"]),
                    b"bad transcript",
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
        assert_eq!(
            get(&f, &q).unwrap_err(),
            Error::Unknown("artifact_corrupt"),
            "{mode}"
        );
        // Existing pilot reads retain their old error classification.
        let pilot = json!({"contract":dto::CONTRACT,"caller":r["caller"],"reservation_ref":r["payload"]["reservation_ref"]});
        assert_eq!(
            Authority::read_only(&f.store)
                .unwrap()
                .query(&pilot, "result")
                .unwrap_err(),
            Error::Unknown("authority_corrupt")
        );
    }
}

#[test]
fn result_read_seal_admission_and_native_binding_tampering_refused_even_with_checksum() {
    for key in [
        "caller",
        "request_sha256",
        "policy_sha256",
        "context_sha256",
        "inputs_sha256",
        "native_session_id",
        "native_task_id",
        "execution_id",
        "admission_ref",
        "reservation_ref",
    ] {
        let (f, q, _) = sealed(b"x");
        let path = f.store.join("authority.json");
        let mut authority = codec::parse_bounded(&fs::read(&path).unwrap(), 32 << 20).unwrap();
        authority["body"]["attempts"][0]["seal"][key] = match key {
            "caller" => {
                let mut caller = q["caller"].clone();
                caller["attempt_id"] = "foreign".into();
                caller
            }
            "admission_ref" | "reservation_ref" => json!({"id":"foreign","sha256":"0".repeat(64)}),
            k if k.ends_with("sha256") => "0".repeat(64).into(),
            _ => "foreign".into(),
        };
        authority["sha256"] = codec::sha(&codec::canonical(&authority["body"])).into();
        fs::write(path, codec::canonical(&authority)).unwrap();
        assert_eq!(
            get(&f, &q).unwrap_err(),
            Error::Unknown("artifact_corrupt"),
            "{key}"
        );
    }
}

#[test]
fn result_read_opt_in_precedes_request_authority_and_artifact_opens() {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let (f, _, _) = sealed(b"private");
    let request = f.path.join("request.json");
    fs::write(&request, b"not even valid JSON").unwrap();
    // Observe actual opens, not merely unchanged file contents. No polling or PID recovery.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    assert!(fd >= 0);
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    for path in [&f.store, &request] {
        let name = CString::new(path.to_str().unwrap()).unwrap();
        assert!(
            unsafe {
                libc::inotify_add_watch(
                    fd.as_raw_fd(),
                    name.as_ptr(),
                    libc::IN_OPEN | libc::IN_ACCESS,
                )
            } >= 0
        );
    }
    assert_eq!(
        run(&f.store, &request, false),
        (
            json!({"contract":CONTRACT,"outcome":"invalid_request","reason":"unauthorized"}),
            1
        )
    );
    let mut events = [0u8; 4096];
    assert_eq!(
        unsafe { libc::read(fd.as_raw_fd(), events.as_mut_ptr().cast(), events.len()) },
        -1
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EAGAIN)
    );
}

#[test]
fn result_read_no_lock_creation_full_response_bound_and_cooperative_deadline() {
    let (f, q, _) = sealed(&vec![255; 16384]);
    fs::remove_file(f.store.join("authority.lock")).unwrap();
    let before = snapshot(&f.store);
    let response = get(&f, &q).unwrap();
    assert_eq!(octets(&response), vec![255; 16384]);
    assert_eq!(snapshot(&f.store), before);
    assert!(!f.store.join("authority.lock").exists());
    let mut oversize = response;
    oversize["selector"] = "s".repeat(MAX_RESPONSE).into();
    assert_eq!(bounded(oversize).unwrap_err(), Error::Unknown("read_limit"));
    assert_eq!(
        read(&f.store, &codec::canonical(&q), Instant::now()).unwrap_err(),
        Error::Unknown("read_deadline")
    );
}
