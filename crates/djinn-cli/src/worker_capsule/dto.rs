//! Closed public DTO validation, including required-nullable fields. Values are
//! retained exactly as received so neither hashing nor admission rewrites policy.
use super::{codec, Error, Result};
use serde_json::Value;
pub const CONTRACT: &str = "coven-djinn-pilot.v1";
fn bad<T>() -> Result<T> {
    Err(Error::Invalid("invalid_dto"))
}
pub fn check(ok: bool) -> Result<()> {
    if ok {
        Ok(())
    } else {
        bad()
    }
}
pub fn object(v: &Value, keys: &[&str]) -> Result<()> {
    let m = v.as_object().ok_or(Error::Invalid("object_required"))?;
    check(m.len() == keys.len() && keys.iter().all(|k| m.contains_key(*k)))
}
pub fn text(v: &Value) -> Result<&str> {
    v.as_str().ok_or(Error::Invalid("string_required"))
}
pub fn uint(v: &Value) -> Result<u64> {
    v.as_u64()
        .filter(|n| *n <= codec::SAFE_UINT)
        .ok_or(Error::Invalid("uint_required"))
}
pub fn id(v: &Value) -> Result<()> {
    let s = text(v)?;
    check(
        !s.is_empty() && s.len() <= 128 && s.is_ascii() && !s.bytes().any(|b| b.is_ascii_control()),
    )
}
pub fn digest(v: &Value) -> Result<()> {
    let s = text(v)?;
    check(
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
    )
}
pub fn caller(v: &Value) -> Result<()> {
    object(
        v,
        &["authority_id", "run_id", "assignment_id", "attempt_id"],
    )?;
    for k in ["authority_id", "run_id", "assignment_id", "attempt_id"] {
        id(&v[k])?;
    }
    Ok(())
}
pub fn exact_ref(v: &Value) -> Result<()> {
    object(v, &["id", "sha256"])?;
    id(&v["id"])?;
    digest(&v["sha256"])
}
fn nullable_ref(v: &Value) -> Result<()> {
    if v.is_null() {
        Ok(())
    } else {
        exact_ref(v)
    }
}
fn nullable_id(v: &Value) -> Result<()> {
    if v.is_null() {
        Ok(())
    } else {
        id(v)
    }
}
fn one(v: &Value, options: &[&str]) -> Result<()> {
    check(options.contains(&text(v)?))
}
fn version(v: &Value) -> Result<()> {
    check(v["contract"] == CONTRACT)
}
fn operation(v: &Value) -> Result<()> {
    one(v, &["reserve", "admit", "cancel"])
}
pub fn array(v: &Value) -> Result<&Vec<Value>> {
    v.as_array().ok_or(Error::Invalid("array_required"))
}
pub fn path(s: &str, absolute: bool) -> Result<()> {
    let s = if absolute {
        s.strip_prefix('/')
            .ok_or(Error::Invalid("absolute_root_required"))?
    } else {
        s
    };
    check(
        !s.is_empty()
            && !s.contains('\\')
            && !s.chars().any(|c| c.is_control())
            && s.split('/').all(|s| !s.is_empty() && s != "." && s != ".."),
    )
}
pub fn provider(v: &Value) -> Result<()> {
    object(v, &["provider_id", "model_id", "credential_ref"])?;
    id(&v["provider_id"])?;
    id(&v["model_id"])?;
    nullable_ref(&v["credential_ref"])
}
pub fn policy(v: &Value) -> Result<()> {
    object(
        v,
        &[
            "profile",
            "tools",
            "read_roots",
            "write_roots",
            "shell",
            "child_execution",
            "worker_network",
            "permission_escalation",
            "inherited_grants",
            "retain_secret_guardrails",
            "limits",
        ],
    )?;
    check(v["profile"] == "readonly-linux.v1" && v["retain_secret_guardrails"] == true)?;
    for k in [
        "shell",
        "child_execution",
        "worker_network",
        "permission_escalation",
        "inherited_grants",
    ] {
        check(v[k] == "deny")?;
    }
    check(array(&v["write_roots"])?.is_empty())?;
    let tools = array(&v["tools"])?;
    check(tools.len() <= 2)?;
    for t in tools {
        one(t, &["read_file", "search_files"])?;
    }
    check(tools.windows(2).all(|p| p[0].as_str() < p[1].as_str()))?;
    let roots = array(&v["read_roots"])?;
    check(!roots.is_empty() && roots.len() <= 16)?;
    for r in roots {
        path(text(r)?, true)?;
    }
    check(roots.windows(2).all(|p| p[0].as_str() < p[1].as_str()))?;
    let limits = &v["limits"];
    let fixed = [
        ("attempt_ms", 60000),
        ("context_bytes", 65536),
        ("files", 256),
        ("source_file_bytes", 1048576),
        ("source_total_bytes", 8388608),
        ("tool_output_bytes", 65536),
        ("tool_rounds", 8),
    ];
    object(limits, &fixed.map(|(k, _)| k))?;
    for (k, n) in fixed {
        check(uint(&limits[k])? == n)?;
    }
    Ok(())
}
pub fn inputs(v: &Value, roots: usize) -> Result<()> {
    object(v, &["files"])?;
    let files = array(&v["files"])?;
    check(files.len() <= 256)?;
    let (mut prior, mut total) = (None, 0u64);
    for f in files {
        object(f, &["root_index", "path", "bytes", "sha256"])?;
        let i = uint(&f["root_index"])?;
        let p = text(&f["path"])?;
        path(p, false)?;
        check(i < roots as u64)?;
        let current = (i, p);
        if let Some(last) = prior {
            check(last < current)?;
        }
        prior = Some(current);
        let n = uint(&f["bytes"])?;
        check(n <= 1048576)?;
        total += n;
        digest(&f["sha256"])?;
    }
    check(total <= 8388608)
}
pub fn request(v: &Value) -> Result<()> {
    object(
        v,
        &["contract", "operation", "caller", "request_id", "payload"],
    )?;
    version(v)?;
    operation(&v["operation"])?;
    caller(&v["caller"])?;
    id(&v["request_id"])?;
    let p = &v["payload"];
    match text(&v["operation"])? {
        "reserve" => {
            object(p, &["purpose", "pool", "units"])?;
            one(
                &p["purpose"],
                &["investigate", "contribute", "compose", "verify"],
            )?;
            id(&p["pool"])?;
            check(p["units"] == 1)
        }
        "admit" => {
            object(
                p,
                &[
                    "reservation_ref",
                    "assignment_revision",
                    "authorization_ref",
                    "context_utf8",
                    "context_sha256",
                    "inputs",
                    "inputs_sha256",
                    "provider",
                    "policy",
                ],
            )?;
            exact_ref(&p["reservation_ref"])?;
            exact_ref(&p["authorization_ref"])?;
            uint(&p["assignment_revision"])?;
            check(text(&p["context_utf8"])?.len() <= 65536)?;
            digest(&p["context_sha256"])?;
            digest(&p["inputs_sha256"])?;
            provider(&p["provider"])?;
            policy(&p["policy"])?;
            inputs(&p["inputs"], array(&p["policy"]["read_roots"])?.len())?;
            check(
                p["context_sha256"] == codec::sha(text(&p["context_utf8"])?.as_bytes())
                    && p["inputs_sha256"] == codec::hash("inputs", &p["inputs"]),
            )
        }
        "cancel" => {
            object(p, &["reservation_ref", "execution_id"])?;
            exact_ref(&p["reservation_ref"])?;
            nullable_id(&p["execution_id"])
        }
        _ => bad(),
    }
}
pub fn selector(v: &Value, lookup: bool) -> Result<()> {
    if lookup {
        object(v, &["contract", "caller", "target_operation", "request_id"])?;
        operation(&v["target_operation"])?;
        id(&v["request_id"])?;
    } else {
        object(v, &["contract", "caller", "reservation_ref"])?;
        exact_ref(&v["reservation_ref"])?;
    }
    version(v)?;
    caller(&v["caller"])
}
pub fn receipt(v: &Value) -> Result<()> {
    object(
        v,
        &[
            "contract",
            "operation",
            "caller",
            "request_id",
            "request_sha256",
            "outcome",
            "reason",
            "authority_revision",
            "facts",
        ],
    )?;
    version(v)?;
    operation(&v["operation"])?;
    caller(&v["caller"])?;
    id(&v["request_id"])?;
    digest(&v["request_sha256"])?;
    uint(&v["authority_revision"])?;
    let f = &v["facts"];
    if v["outcome"] == "rejected" {
        check(!text(&v["reason"])?.is_empty())?;
        object(
            f,
            &["execution_authorized", "execution_id", "reservation_ref"],
        )?;
        check(f["execution_authorized"] == false && f["execution_id"].is_null())?;
        return nullable_ref(&f["reservation_ref"]);
    }
    check(v["reason"].is_null())?;
    match text(&v["operation"])? {
        "reserve" => {
            check(v["outcome"] == "reserved")?;
            object(
                f,
                &[
                    "reservation_id",
                    "native_session_id",
                    "native_task_id",
                    "pool",
                    "units",
                    "execution_authorized",
                ],
            )?;
            for k in [
                "reservation_id",
                "native_session_id",
                "native_task_id",
                "pool",
            ] {
                id(&f[k])?;
            }
            check(f["units"] == 1 && f["execution_authorized"] == false)
        }
        "admit" => {
            check(v["outcome"] == "admitted")?;
            object(
                f,
                &[
                    "reservation_ref",
                    "native_session_id",
                    "native_task_id",
                    "execution_id",
                    "policy_sha256",
                    "context_sha256",
                    "inputs_sha256",
                    "execution_authorized",
                ],
            )?;
            exact_ref(&f["reservation_ref"])?;
            for k in ["native_session_id", "native_task_id", "execution_id"] {
                id(&f[k])?;
            }
            for k in ["policy_sha256", "context_sha256", "inputs_sha256"] {
                digest(&f[k])?;
            }
            check(f["execution_authorized"] == true)
        }
        "cancel" => {
            check(v["outcome"] == "cancel_acknowledged")?;
            object(
                f,
                &[
                    "reservation_ref",
                    "execution_id",
                    "cancellation_id",
                    "local_termination",
                    "capacity_released",
                ],
            )?;
            exact_ref(&f["reservation_ref"])?;
            nullable_id(&f["execution_id"])?;
            id(&f["cancellation_id"])?;
            check(f["capacity_released"].is_boolean())?;
            if f["execution_id"].is_null() {
                check(f["local_termination"] == "observed_no_execution")
            } else {
                check(f["local_termination"] == "not_observed" && f["capacity_released"] == false)
            }
        }
        _ => bad(),
    }
}
pub fn receipt_ref(v: &Value) -> Result<Value> {
    receipt(v)?;
    let id = match text(&v["outcome"])? {
        "reserved" => &v["facts"]["reservation_id"],
        "cancel_acknowledged" => &v["facts"]["cancellation_id"],
        _ => &v["request_id"],
    };
    Ok(serde_json::json!({"id": id, "sha256": codec::hash("receipt", v)}))
}
pub fn conflict(v: &Value, known_same_key: bool) -> Result<()> {
    object(
        v,
        &[
            "contract",
            "operation",
            "caller",
            "request_id",
            "request_sha256",
            "outcome",
            "reason",
            "prior_receipt_ref",
        ],
    )?;
    version(v)?;
    operation(&v["operation"])?;
    caller(&v["caller"])?;
    id(&v["request_id"])?;
    digest(&v["request_sha256"])?;
    check(v["outcome"] == "conflict" && !text(&v["reason"])?.is_empty())?;
    nullable_ref(&v["prior_receipt_ref"])?;
    check(!known_same_key || !v["prior_receipt_ref"].is_null())
}
pub fn observation(v: &Value, verified_seal: bool) -> Result<()> {
    object(
        v,
        &[
            "contract",
            "caller",
            "reservation_ref",
            "admission_ref",
            "native_session_id",
            "native_task_id",
            "execution_id",
            "authority_revision",
            "observed_at_unix_ms",
            "basis",
            "live_status",
            "state",
            "cancellation_ref",
            "local_termination",
            "terminal_cause",
            "result_ref",
        ],
    )?;
    version(v)?;
    caller(&v["caller"])?;
    exact_ref(&v["reservation_ref"])?;
    for k in ["admission_ref", "cancellation_ref", "result_ref"] {
        nullable_ref(&v[k])?;
    }
    for k in ["native_session_id", "native_task_id"] {
        id(&v[k])?;
    }
    nullable_id(&v["execution_id"])?;
    uint(&v["authority_revision"])?;
    uint(&v["observed_at_unix_ms"])?;
    check(v["basis"] == "persisted_authority" && v["live_status"] == "unestablished")?;
    one(
        &v["state"],
        &[
            "reserved",
            "admitted",
            "start_unknown",
            "running",
            "result_available",
            "failed",
            "cancel_requested",
            "terminated",
        ],
    )?;
    one(
        &v["local_termination"],
        &["not_observed", "observed", "observed_no_execution"],
    )?;
    check(v["admission_ref"].is_null() == v["execution_id"].is_null())?;
    if v["state"] == "reserved" {
        check(v["admission_ref"].is_null())?;
    }
    if ["admitted", "start_unknown", "running", "result_available"].contains(&text(&v["state"])?) {
        check(!v["execution_id"].is_null())?;
    }
    if v["local_termination"] == "observed_no_execution" {
        check(v["execution_id"].is_null())?;
    }
    let terminal = ["result_available", "failed", "terminated"].contains(&text(&v["state"])?);
    check(terminal == (v["local_termination"] != "not_observed"))?;
    if v["local_termination"] == "not_observed" {
        check(v["terminal_cause"].is_null())?;
    } else {
        one(
            &v["terminal_cause"],
            &["completed", "failed", "cancelled", "deadline", "unknown"],
        )?;
    }
    if !v["result_ref"].is_null() {
        check(verified_seal && v["local_termination"] == "observed")?;
    }
    if v["state"] == "result_available" {
        check(!v["result_ref"].is_null())?;
    }
    Ok(())
}
pub fn seal(v: &Value) -> Result<()> {
    object(
        v,
        &[
            "contract",
            "caller",
            "reservation_ref",
            "admission_ref",
            "request_sha256",
            "policy_sha256",
            "context_sha256",
            "inputs_sha256",
            "native_session_id",
            "native_task_id",
            "execution_id",
            "result",
            "transcript",
            "local_termination",
            "terminal_cause",
            "semantic_acceptance",
        ],
    )?;
    version(v)?;
    caller(&v["caller"])?;
    exact_ref(&v["reservation_ref"])?;
    exact_ref(&v["admission_ref"])?;
    for k in [
        "request_sha256",
        "policy_sha256",
        "context_sha256",
        "inputs_sha256",
    ] {
        digest(&v[k])?;
    }
    for k in ["native_session_id", "native_task_id", "execution_id"] {
        id(&v[k])?;
    }
    artifact(&v["result"], false)?;
    artifact(&v["transcript"], true)?;
    check(v["local_termination"] == "observed" && v["semantic_acceptance"] == "unestablished")?;
    one(&v["terminal_cause"], &["completed", "failed", "cancelled"])
}
fn artifact(v: &Value, transcript: bool) -> Result<()> {
    if transcript {
        object(v, &["id", "bytes", "sha256", "first_event", "last_event"])?;
        let first = uint(&v["first_event"])?;
        check(first >= 1 && first <= uint(&v["last_event"])?)?;
    } else {
        object(v, &["id", "bytes", "sha256"])?;
    }
    id(&v["id"])?;
    digest(&v["sha256"])?;
    check(uint(&v["bytes"])? <= if transcript { 8388608 } else { 1048576 })
}
pub fn response(v: &Value, kind: &str, verified_seal: bool) -> Result<()> {
    version(v)?;
    match kind {
        "lookup" => {
            object(
                v,
                &[
                    "contract",
                    "selector",
                    "outcome",
                    "receipt_ref",
                    "receipt",
                    "current",
                ],
            )?;
            selector(&v["selector"], true)?;
            match text(&v["outcome"])? {
                "not_found" => check(
                    v["receipt_ref"].is_null() && v["receipt"].is_null() && v["current"].is_null(),
                ),
                "found" => {
                    receipt(&v["receipt"])?;
                    check(v["receipt_ref"] == receipt_ref(&v["receipt"])?)?;
                    check(
                        v["receipt"]["caller"] == v["selector"]["caller"]
                            && v["receipt"]["operation"] == v["selector"]["target_operation"]
                            && v["receipt"]["request_id"] == v["selector"]["request_id"],
                    )?;
                    if !v["current"].is_null() {
                        observation(&v["current"], verified_seal)?;
                        check(v["current"]["caller"] == v["selector"]["caller"])?;
                    } else {
                        // Successful receipts and authoritative resolved rejection
                        // refs require separately returned current facts.
                        check(
                            v["receipt"]["outcome"] == "rejected"
                                && v["receipt"]["facts"]["reservation_ref"].is_null(),
                        )?;
                    }
                    Ok(())
                }
                _ => bad(),
            }
        }
        "inspect" => {
            object(v, &["contract", "selector", "outcome", "observation"])?;
            selector(&v["selector"], false)?;
            if v["outcome"] == "not_found" {
                check(v["observation"].is_null())
            } else {
                check(v["outcome"] == "found")?;
                observation(&v["observation"], verified_seal)?;
                observation_selector(&v["observation"], &v["selector"])
            }
        }
        "result" => {
            object(
                v,
                &[
                    "contract",
                    "selector",
                    "outcome",
                    "observation",
                    "seal_ref",
                    "seal",
                ],
            )?;
            selector(&v["selector"], false)?;
            match text(&v["outcome"])? {
                "not_found" => check(
                    v["observation"].is_null() && v["seal_ref"].is_null() && v["seal"].is_null(),
                ),
                "not_available" => {
                    observation(&v["observation"], verified_seal)?;
                    observation_selector(&v["observation"], &v["selector"])?;
                    check(
                        v["seal_ref"].is_null()
                            && v["seal"].is_null()
                            && v["observation"]["result_ref"].is_null(),
                    )
                }
                "available" => {
                    observation(&v["observation"], verified_seal)?;
                    observation_selector(&v["observation"], &v["selector"])?;
                    seal(&v["seal"])?;
                    for k in [
                        "caller",
                        "reservation_ref",
                        "admission_ref",
                        "native_session_id",
                        "native_task_id",
                        "execution_id",
                        "terminal_cause",
                    ] {
                        check(v["seal"][k] == v["observation"][k])?;
                    }
                    check(
                        verified_seal
                            && v["seal_ref"] == seal_ref(&v["seal"])
                            && v["seal_ref"] == v["observation"]["result_ref"],
                    )
                }
                _ => bad(),
            }
        }
        _ => bad(),
    }
}
fn observation_selector(o: &Value, s: &Value) -> Result<()> {
    check(o["caller"] == s["caller"] && o["reservation_ref"] == s["reservation_ref"])
}
pub fn seal_ref(v: &Value) -> Value {
    serde_json::json!({"id":v["result"]["id"], "sha256":codec::hash("seal", v)})
}
