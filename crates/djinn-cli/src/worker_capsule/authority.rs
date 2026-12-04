//! One private single-host authority. An atomic snapshot contains decisions,
//! receipts, native session/task records and capacity ownership together. Readers
//! only read the last snapshot; they never create a store, take a writer lock,
//! recover a PID, repair an index, or start an execution.
use super::{
    codec,
    consent::{Binding, Consent},
    dto,
    fs::Dir,
    tools::{self, Sources},
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const STORE_LIMIT: usize = 32 << 20;
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(codec::SAFE_UINT as u128) as u64
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    request: Value,
    receipt: Value,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeSession {
    pub id: String,
    pub caller: Value,
    pub engine_binding: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeTask {
    pub id: String,
    pub caller: Value,
    pub purpose: String,
    pub pool: String,
    pub units: u64,
    pub capacity_held: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub session: NativeSession,
    pub task: NativeTask,
    pub observation: Value,
    pub admission: Option<Value>,
    pub sources: Option<Sources>,
    pub seal: Option<Value>,
    pub start_intent: bool,
    pub owner_sha256: Option<String>,
}
/// A capability held only by the process that durably claimed this execution.
/// Only its hash persists. Never reconstructed from a PID, receipt or read query.
pub struct Owner {
    caller: Value,
    execution_id: Value,
    secret: String,
}
pub struct Claim {
    pub attempt: Attempt,
    pub owner: Owner,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    binding: Binding,
    revision: u64,
    decisions: Vec<Decision>,
    attempts: Vec<Attempt>,
}

pub struct Authority {
    path: PathBuf,
    dir: Dir,
}
/// Optional expected selection DATA, not a grant. Checked against the opened
/// directory and the same snapshot used by each selected read.
#[derive(Clone, Debug)]
pub(super) struct ReadSelection {
    pub binding: Binding,
    pub root_identity: super::fs::Identity,
}
impl Authority {
    #[cfg(test)]
    pub(super) fn synthetic_identity_roundtrip(&self, identity: super::fs::Identity) -> Result<()> {
        let _lock = self.dir.lock()?;
        let mut s = self.load()?;
        for a in &mut s.attempts {
            if let Some(sources) = &mut a.sources {
                sources.roots.fill(identity.clone());
                sources.files.fill(identity.clone());
            }
        }
        self.save(&s)
    }
    pub fn read_only(path: &Path) -> Result<Self> {
        let dir = Dir::absolute(path)?;
        dir.private()?;
        Ok(Self {
            path: path.into(),
            dir,
        })
    }
    fn load(&self) -> Result<State> {
        self.load_verified().map_err(|error| match error {
            // Preserve the pilot read/mutation error boundary. Only the distinct
            // result-read API distinguishes artifact integrity from authority data.
            Error::Unknown("artifact_corrupt") => Error::Unknown("authority_corrupt"),
            other => other,
        })
    }
    fn load_verified(&self) -> Result<State> {
        self.load_verified_selected(None)
    }
    fn load_verified_selected(&self, expected: Option<&ReadSelection>) -> Result<State> {
        if let Some(expected) = expected {
            if self.dir.identity()? != expected.root_identity {
                return Err(Error::Unknown("selection_mismatch"));
            }
        }
        let bytes = self
            .dir
            .read("authority.json", STORE_LIMIT)
            .map_err(|_| Error::Unknown("authority_unavailable"))?;
        let v = codec::parse_bounded(&bytes, STORE_LIMIT)
            .map_err(|_| Error::Unknown("authority_corrupt"))?;
        dto::object(&v, &["schema", "body", "sha256"])
            .map_err(|_| Error::Unknown("authority_corrupt"))?;
        if v["schema"] != "djinn.worker-authority.v1"
            || v["sha256"] != codec::sha(&codec::canonical(&v["body"]))
        {
            return Err(Error::Unknown("authority_corrupt"));
        }
        let state: State = serde_json::from_value(v["body"].clone())
            .map_err(|_| Error::Unknown("authority_corrupt"))?;
        if expected.is_some_and(|e| e.binding != state.binding) {
            return Err(Error::Unknown("selection_mismatch"));
        }
        // Binding precedes artifact verification, and there is no unchecked
        // second load between this check and response derivation.
        self.validate(&state).map_err(|error| match error {
            Error::Unknown("artifact_corrupt") => error,
            _ => Error::Unknown("authority_corrupt"),
        })?;
        Ok(state)
    }
    fn validate(&self, s: &State) -> Result<()> {
        dto::check(
            s.revision <= codec::SAFE_UINT && s.attempts.len() <= 64 && s.decisions.len() <= 192,
        )?;
        for (i, d) in s.decisions.iter().enumerate() {
            dto::request(&d.request)?;
            dto::receipt(&d.receipt)?;
            let r = &d.receipt;
            dto::check(
                r["request_sha256"] == codec::hash(dto::text(&d.request["operation"])?, &d.request)
                    && r["caller"] == d.request["caller"]
                    && r["request_id"] == d.request["request_id"]
                    && r["operation"] == d.request["operation"]
                    && dto::uint(&r["authority_revision"])? <= s.revision,
            )?;
            dto::check(s.decisions[..i].iter().all(|p| {
                p.request["caller"] != d.request["caller"]
                    || p.request["operation"] != d.request["operation"]
            }))?;
        }
        let mut capacity = 0;
        for (i, a) in s.attempts.iter().enumerate() {
            let o = &a.observation;
            dto::observation(o, a.seal.is_some())?;
            dto::check(
                o["caller"]["authority_id"] == s.binding.authority_id
                    && a.session.caller == o["caller"]
                    && a.task.caller == o["caller"]
                    && a.session.id == o["native_session_id"]
                    && a.task.id == o["native_task_id"]
                    && a.task.units == 1
                    && a.task.pool == "local-readonly",
            )?;
            dto::check(
                s.attempts[..i]
                    .iter()
                    .all(|p| p.observation["caller"] != o["caller"]),
            )?;
            let reserve = s
                .decisions
                .iter()
                .find(|d| d.receipt["caller"] == o["caller"] && d.receipt["outcome"] == "reserved")
                .ok_or(Error::Invalid("unbound_reservation"))?;
            dto::check(
                dto::receipt_ref(&reserve.receipt)? == o["reservation_ref"]
                    && reserve.receipt["facts"]["native_session_id"] == a.session.id
                    && reserve.receipt["facts"]["native_task_id"] == a.task.id
                    && reserve.request["payload"]["purpose"] == a.task.purpose
                    && dto::uint(&o["authority_revision"])? <= s.revision,
            )?;
            if let Some(admit) = &a.admission {
                dto::request(admit)?;
                let decision = s
                    .decisions
                    .iter()
                    .find(|d| d.request == *admit && d.receipt["outcome"] == "admitted")
                    .ok_or(Error::Invalid("unbound_admission"))?;
                dto::check(
                    dto::receipt_ref(&decision.receipt)? == o["admission_ref"]
                        && decision.receipt["facts"]["execution_id"] == o["execution_id"]
                        && decision.receipt["facts"]["native_session_id"] == a.session.id
                        && decision.receipt["facts"]["native_task_id"] == a.task.id
                        && decision.receipt["facts"]["reservation_ref"] == o["reservation_ref"]
                        && admit["payload"]["reservation_ref"] == o["reservation_ref"]
                        && decision.receipt["facts"]["context_sha256"]
                            == admit["payload"]["context_sha256"]
                        && decision.receipt["facts"]["inputs_sha256"]
                            == admit["payload"]["inputs_sha256"]
                        && decision.receipt["facts"]["policy_sha256"]
                            == codec::hash("policy", &admit["payload"]["policy"]),
                )?;
                let sources = a
                    .sources
                    .as_ref()
                    .ok_or(Error::Invalid("unbound_sources"))?;
                dto::check(
                    sources.roots.len()
                        == dto::array(&admit["payload"]["policy"]["read_roots"])?.len()
                        && sources.files.len()
                            == dto::array(&admit["payload"]["inputs"]["files"])?.len(),
                )?;
            } else {
                dto::check(a.sources.is_none() && o["admission_ref"].is_null() && !a.start_intent)?;
            }
            if o["state"] == "admitted" || o["state"] == "reserved" {
                dto::check(!a.start_intent)?;
            }
            if a.start_intent {
                dto::digest(
                    &serde_json::to_value(&a.owner_sha256)
                        .map_err(|_| Error::Invalid("owner_binding"))?,
                )?;
            } else {
                dto::check(a.owner_sha256.is_none())?;
            }
            if ["start_unknown", "running", "result_available"].contains(&dto::text(&o["state"])?) {
                dto::check(a.start_intent)?;
            }
            if a.task.capacity_held {
                capacity += 1;
            } else {
                dto::check(o["local_termination"] != "not_observed")?;
            }
            if let Some(seal) = &a.seal {
                self.verify_seal(a, seal)
                    .map_err(|_| Error::Unknown("artifact_corrupt"))?;
                dto::check(o["result_ref"] == dto::seal_ref(seal))?;
            } else {
                dto::check(o["result_ref"].is_null())?;
            }
        }
        dto::check(capacity <= 1)
    }
    fn save(&self, s: &State) -> Result<()> {
        self.validate(s)
            .map_err(|_| Error::Unknown("authority_invariant"))?;
        let body = serde_json::to_value(s).map_err(|_| Error::Unknown("authority_encode"))?;
        let bytes = codec::canonical(
            &json!({"schema":"djinn.worker-authority.v1", "sha256":codec::sha(&codec::canonical(&body)), "body":body}),
        );
        if bytes.len() > STORE_LIMIT {
            return Err(Error::Unknown("authority_limit"));
        }
        // Validate the exact serialized representation BEFORE publishing. In
        // particular native u64 identities must survive the strict local reload.
        let reload = codec::parse_bounded(&bytes, STORE_LIMIT)
            .map_err(|_| Error::Unknown("authority_encode"))?;
        let roundtrip: State = serde_json::from_value(reload["body"].clone())
            .map_err(|_| Error::Unknown("authority_encode"))?;
        self.validate(&roundtrip)
            .map_err(|_| Error::Unknown("authority_encode"))?;
        self.dir.publish(&bytes)
    }
    /// No admission effects occur before this returns a durable frozen receipt.
    /// provider_supported is a trusted control-plane driver capability, never a
    /// request/role/config field. Production CLI currently supplies false.
    pub fn mutate(
        path: &Path,
        request: &Value,
        consent: &dyn Consent,
        provider_supported: bool,
    ) -> Result<Value> {
        dto::request(request)?;
        let binding = consent.caller(&request["caller"], now())?;
        dto::check(request["caller"]["authority_id"] == binding.authority_id)?;
        let (dir, created) = if request["operation"] == "reserve" {
            Dir::create_private(path)?
        } else {
            let dir = Dir::absolute(path)?;
            dir.private()?;
            (dir, false)
        };
        let this = Self {
            path: path.into(),
            dir,
        };
        // Another concurrent first reserve can see the just-created directory
        // before its creator publishes. Wait without holding the writer lock;
        // never interpret missing authority in an existing directory as empty.
        if !created {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !this.dir.present("authority.json")? {
                if Instant::now() >= deadline {
                    return Err(Error::Unknown("authority_missing"));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let _lock = this.dir.lock()?;
        // Pre-lock consent is only an early denial. Waiting can cross expiry or
        // revocation; the commit uses a fresh resolution under the writer lock.
        if consent.caller(&request["caller"], now())? != binding {
            return Err(Error::Invalid("authority_binding_mismatch"));
        }
        // Absence is allowed only at explicit reserve/bootstrap, never read-side
        // recovery. Distinguish an absent file from unreadable/corrupt authority.
        let mut s = match this.load() {
            Ok(s) => s,
            Err(e) => {
                let name = std::ffi::CString::new("authority.json").expect("constant");
                let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
                use std::os::fd::AsRawFd;
                // SAFETY: valid directory fd and output stat storage.
                let rc = unsafe {
                    libc::fstatat(
                        this.dir.0.as_raw_fd(),
                        name.as_ptr(),
                        st.as_mut_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                };
                if created
                    && rc < 0
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT)
                    && request["operation"] == "reserve"
                {
                    State {
                        binding: binding.clone(),
                        revision: 0,
                        decisions: Vec::new(),
                        attempts: Vec::new(),
                    }
                } else {
                    return Err(e);
                }
            }
        };
        if s.binding != binding {
            return Err(Error::Invalid("authority_binding_mismatch"));
        }
        let op = dto::text(&request["operation"])?;
        let hash = codec::hash(op, request);
        if let Some(prior) = s.decisions.iter().find(|d| {
            d.request["caller"] == request["caller"]
                && d.request["operation"] == request["operation"]
        }) {
            if prior.request == *request {
                // An explicit identical-key mutator may reconfirm durability; a
                // pure lookup never performs this fsync or claims execution.
                this.dir.sync()?;
                return Ok(prior.receipt.clone());
            }
            let conflict = json!({"contract":dto::CONTRACT, "operation":op, "caller":request["caller"], "request_id":request["request_id"], "request_sha256":hash, "outcome":"conflict", "reason":"attempt_binding_conflict", "prior_receipt_ref":dto::receipt_ref(&prior.receipt)?});
            dto::conflict(&conflict, true)?;
            return Ok(conflict);
        }
        if s.decisions.len() >= 192 {
            return Err(Error::Unknown("authority_limit"));
        }
        s.revision += 1;
        let index = s
            .attempts
            .iter()
            .position(|a| a.observation["caller"] == request["caller"]);
        let resolved = index.filter(|i| {
            s.attempts[*i].observation["reservation_ref"] == request["payload"]["reservation_ref"]
        });
        let outcome = this.decide(&mut s, request, consent, provider_supported, resolved);
        let (outcome, reason, facts) = match outcome {
            Ok((outcome, facts)) => (outcome, Value::Null, facts),
            Err(Error::Invalid(code)) => (
                "rejected",
                Value::String(code.into()),
                json!({"execution_authorized":false, "execution_id":null, "reservation_ref":resolved.map(|i| s.attempts[i].observation["reservation_ref"].clone())}),
            ),
            Err(e) => return Err(e),
        };
        let receipt = json!({"contract":dto::CONTRACT, "operation":op, "caller":request["caller"], "request_id":request["request_id"], "request_sha256":hash, "outcome":outcome, "reason":reason, "authority_revision":s.revision, "facts":facts});
        dto::receipt(&receipt)?;
        if outcome == "reserved" {
            let a = s.attempts.last_mut().expect("reservation created");
            a.observation["reservation_ref"] = dto::receipt_ref(&receipt)?;
        } else if outcome == "admitted" {
            s.attempts[resolved.expect("resolved admission")].observation["admission_ref"] =
                dto::receipt_ref(&receipt)?;
        } else if outcome == "cancel_acknowledged" {
            s.attempts[resolved.expect("resolved cancellation")].observation["cancellation_ref"] =
                dto::receipt_ref(&receipt)?;
        }
        s.decisions.push(Decision {
            request: request.clone(),
            receipt: receipt.clone(),
        });
        if consent.caller(&request["caller"], now())? != binding {
            return Err(Error::Invalid("authority_binding_mismatch"));
        }
        if outcome == "admitted" && consent.resolve_admission(request, now())? != binding {
            return Err(Error::Invalid("authority_binding_mismatch"));
        }
        this.save(&s)?;
        Ok(receipt)
    }
    fn decide(
        &self,
        s: &mut State,
        r: &Value,
        consent: &dyn Consent,
        supported: bool,
        resolved: Option<usize>,
    ) -> Result<(&'static str, Value)> {
        let p = &r["payload"];
        let identity = codec::hash("reserve", &r["caller"]);
        let suffix = &identity[..32];
        match dto::text(&r["operation"])? {
            "reserve" => {
                if p["pool"] != "local-readonly" {
                    return Err(Error::Invalid("unsupported_pool"));
                }
                if s.attempts.iter().any(|a| a.task.capacity_held) {
                    return Err(Error::Invalid("capacity_unavailable"));
                }
                if s.attempts.len() >= 64 {
                    return Err(Error::Unknown("authority_limit"));
                }
                let session = NativeSession {
                    id: format!("wss_{suffix}"),
                    caller: r["caller"].clone(),
                    engine_binding: None,
                };
                let task = NativeTask {
                    id: format!("wtk_{suffix}"),
                    caller: r["caller"].clone(),
                    purpose: dto::text(&p["purpose"])?.into(),
                    pool: "local-readonly".into(),
                    units: 1,
                    capacity_held: true,
                };
                let facts = json!({"reservation_id":format!("wrs_{suffix}"), "native_session_id":session.id, "native_task_id":task.id, "pool":p["pool"], "units":1, "execution_authorized":false});
                let observation = json!({"contract":dto::CONTRACT, "caller":r["caller"], "reservation_ref":null, "admission_ref":null, "native_session_id":session.id, "native_task_id":task.id, "execution_id":null, "authority_revision":s.revision, "observed_at_unix_ms":now(), "basis":"persisted_authority", "live_status":"unestablished", "state":"reserved", "cancellation_ref":null, "local_termination":"not_observed", "terminal_cause":null, "result_ref":null});
                s.attempts.push(Attempt {
                    session,
                    task,
                    observation,
                    admission: None,
                    sources: None,
                    seal: None,
                    start_intent: false,
                    owner_sha256: None,
                });
                Ok(("reserved", facts))
            }
            "admit" => {
                let i = resolved.ok_or(Error::Invalid("reservation_not_found"))?;
                let a = &mut s.attempts[i];
                if a.observation["state"] != "reserved" {
                    return Err(Error::Invalid("attempt_not_reserved"));
                }
                if consent.resolve_admission(r, now())? != s.binding {
                    return Err(Error::Invalid("authority_binding_mismatch"));
                }
                if !supported {
                    return Err(Error::Invalid("provider_driver_unsupported"));
                }
                let sources = tools::freeze(p, &self.path, Instant::now() + Duration::from_secs(3))
                    .map_err(|e| match e {
                        Error::Unknown(_) => Error::Invalid("sources_unavailable"),
                        e => e,
                    })?;
                let execution_id = format!("wex_{suffix}");
                let facts = json!({"reservation_ref":a.observation["reservation_ref"], "native_session_id":a.session.id, "native_task_id":a.task.id, "execution_id":execution_id, "policy_sha256":codec::hash("policy", &p["policy"]), "context_sha256":p["context_sha256"], "inputs_sha256":p["inputs_sha256"], "execution_authorized":true});
                a.admission = Some(r.clone());
                a.sources = Some(sources);
                a.observation["execution_id"] = execution_id.into();
                a.observation["state"] = "admitted".into();
                stamp(a, s.revision);
                Ok(("admitted", facts))
            }
            "cancel" => {
                let a = &mut s.attempts[resolved.ok_or(Error::Invalid("reservation_not_found"))?];
                if p["execution_id"] != a.observation["execution_id"] {
                    return Err(Error::Invalid("execution_binding_mismatch"));
                }
                let no_execution = a.admission.is_none();
                let facts = json!({"reservation_ref":a.observation["reservation_ref"], "execution_id":a.observation["execution_id"], "cancellation_id":format!("wcn_{suffix}"), "local_termination":if no_execution { "observed_no_execution" } else { "not_observed" }, "capacity_released":no_execution});
                if no_execution {
                    a.observation["state"] = "terminated".into();
                    a.observation["local_termination"] = "observed_no_execution".into();
                    a.observation["terminal_cause"] = "cancelled".into();
                    a.task.capacity_held = false;
                } else if a.observation["local_termination"] == "not_observed" {
                    a.observation["state"] = "cancel_requested".into();
                }
                stamp(a, s.revision);
                Ok(("cancel_acknowledged", facts))
            }
            _ => Err(Error::Invalid("unsupported_operation")),
        }
    }
    pub fn query(&self, selector: &Value, kind: &str) -> Result<Value> {
        self.query_selected(selector, kind, None)
    }
    pub(super) fn query_selected(
        &self,
        selector: &Value,
        kind: &str,
        expected: Option<&ReadSelection>,
    ) -> Result<Value> {
        dto::selector(selector, kind == "lookup")?;
        let s = self
            .load_verified_selected(expected)
            .map_err(|error| match error {
                Error::Unknown("artifact_corrupt") => Error::Unknown("authority_corrupt"),
                other => other,
            })?;
        if selector["caller"]["authority_id"] != s.binding.authority_id {
            return Err(Error::Unknown("foreign_authority"));
        }
        let a = s.attempts.iter().find(|a| {
            a.observation["caller"] == selector["caller"]
                && (kind == "lookup"
                    || a.observation["reservation_ref"] == selector["reservation_ref"])
        });
        let obs = a.map(|a| a.observation.clone());
        let value = match kind {
            "lookup" => {
                let d = s.decisions.iter().find(|d| {
                    d.request["caller"] == selector["caller"]
                        && d.request["operation"] == selector["target_operation"]
                        && d.request["request_id"] == selector["request_id"]
                });
                json!({"contract":dto::CONTRACT, "selector":selector, "outcome":if d.is_some() {"found"} else {"not_found"}, "receipt_ref":d.map(|d| dto::receipt_ref(&d.receipt)).transpose()?, "receipt":d.map(|d| &d.receipt), "current":if d.is_some() {obs} else {None}})
            }
            "inspect" => {
                json!({"contract":dto::CONTRACT, "selector":selector, "outcome":if a.is_some() {"found"} else {"not_found"}, "observation":obs})
            }
            "result" => {
                let seal = a.and_then(|a| a.seal.as_ref());
                json!({"contract":dto::CONTRACT, "selector":selector, "outcome":if seal.is_some() {"available"} else if a.is_some() {"not_available"} else {"not_found"}, "observation":obs, "seal_ref":seal.map(dto::seal_ref), "seal":seal})
            }
            _ => return Err(Error::Invalid("unsupported_query")),
        };
        dto::response(&value, kind, a.and_then(|a| a.seal.as_ref()).is_some())
            .map_err(|_| Error::Unknown("authority_invariant"))?;
        Ok(value)
    }
    /// Internal result-read boundary: selected result bytes only, after complete
    /// native authority/seal/transcript/envelope verification. No writer lock.
    pub(super) fn selected_result(
        &self,
        selector: &Value,
        expected: Option<&ReadSelection>,
    ) -> Result<super::result_read::Selection> {
        use super::result_read::Selection;
        let s = self
            .load_verified_selected(expected)
            .map_err(|error| match error {
                Error::Unknown("artifact_corrupt") => error,
                Error::Unknown("selection_mismatch") => error,
                _ => Error::Unknown("authority_unavailable"),
            })?;
        if selector["caller"]["authority_id"] != s.binding.authority_id {
            return Err(Error::Invalid("selector_mismatch"));
        }
        let selected = s
            .attempts
            .iter()
            .find(|a| a.observation["caller"] == selector["caller"]);
        let Some(a) = selected else {
            // A caller cannot redirect a known reservation/result to a foreign
            // attempt, even when its bytes happen to match.
            if s.attempts.iter().any(|a| {
                a.observation["reservation_ref"] == selector["reservation_ref"]
                    || a.seal.as_ref().is_some_and(|seal| {
                        dto::seal_ref(seal) == selector["seal_ref"]
                            || seal["result"]["id"] == selector["artifact_ref"]["id"]
                    })
            }) {
                return Err(Error::Invalid("selector_mismatch"));
            }
            return Ok(Selection::NotFound);
        };
        if a.observation["reservation_ref"] != selector["reservation_ref"] {
            return Err(Error::Invalid("selector_mismatch"));
        }
        let Some(seal) = &a.seal else {
            // Unknown placeholders are valid while this reservation is unsealed,
            // but another attempt's established seal/result is a known mismatch.
            if s.attempts.iter().any(|other| {
                other.observation["caller"] != selector["caller"]
                    && other.seal.as_ref().is_some_and(|seal| {
                        dto::seal_ref(seal) == selector["seal_ref"]
                            || seal["result"]["id"] == selector["artifact_ref"]["id"]
                    })
            }) {
                return Err(Error::Invalid("selector_mismatch"));
            }
            return Ok(Selection::NotAvailable);
        };
        if dto::seal_ref(seal) != selector["seal_ref"]
            || seal["result"]["id"] != selector["artifact_ref"]["id"]
            || seal["result"]["sha256"] != selector["artifact_ref"]["sha256"]
            || seal["local_termination"] != "observed"
            || a.observation["local_termination"] != "observed"
        {
            return Err(Error::Invalid("selector_mismatch"));
        }
        // Re-read with the same anchored ownership helper; check again rather
        // than releasing bytes changed after the full verification above.
        let bytes = self
            .read_artifact(a, dto::text(&seal["result"]["id"])?, 1 << 20)
            .map_err(|_| Error::Unknown("artifact_corrupt"))?;
        if seal["result"]["bytes"] != bytes.len() || seal["result"]["sha256"] != codec::sha(&bytes)
        {
            return Err(Error::Unknown("artifact_corrupt"));
        }
        Ok(Selection::Available(bytes))
    }
    /// Internal, read-only preflight snapshot. It cannot claim or authorize effects.
    pub fn unstarted(&self, caller: &Value, admission_ref: &Value) -> Result<Option<Attempt>> {
        let s = self.load()?;
        let a = s
            .attempts
            .iter()
            .find(|a| {
                a.observation["caller"] == *caller
                    && a.observation["admission_ref"] == *admission_ref
            })
            .ok_or(Error::Invalid("admission_not_found"))?;
        if a.start_intent
            || a.admission.is_none()
            || a.observation["local_termination"] != "not_observed"
        {
            return Ok(None);
        }
        Ok(Some(a.clone()))
    }
    /// The child cannot run until its complete input is released by EOF. Serialize
    /// that release against cancel commits and resolve current exact consent,
    /// rather than a racy check-then-send. Resolver currentness is cooperative,
    /// not atomic revocation against external filesystem changes.
    /// The closure writes the one withheld required input byte and shuts down the
    /// local socket's write side, never performing model/tool execution.
    pub fn dispatch(
        &self,
        owner: &Owner,
        consent: &dyn Consent,
        release: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        let _lock = self.dir.lock()?;
        let s = self.load()?;
        let a = s
            .attempts
            .iter()
            .find(|a| a.observation["caller"] == owner.caller)
            .ok_or(Error::Unknown("attempt_missing"))?;
        check_owner(a, owner)?;
        if a.observation["local_termination"] != "not_observed" {
            return Err(Error::Unknown("already_terminal"));
        }
        if !a.observation["cancellation_ref"].is_null() {
            return Ok(false);
        }
        let admission = a
            .admission
            .as_ref()
            .ok_or(Error::Unknown("admission_missing"))?;
        if consent.resolve_admission(admission, now())? != s.binding {
            return Err(Error::Invalid("authority_binding_mismatch"));
        }
        release()?;
        Ok(true)
    }
    /// Called only by the mutator's owned runtime, never lookup/inspect. After this
    /// publication, even a crash before driver.start is start uncertainty. No retry
    /// may infer permission to start from a stale running/start_unknown status.
    pub fn claim(
        &self,
        caller: &Value,
        admission_ref: &Value,
        consent: &dyn Consent,
    ) -> Result<Option<Claim>> {
        let _lock = self.dir.lock()?;
        let mut s = self.load()?;
        let Some(i) = s.attempts.iter().position(|a| {
            a.observation["caller"] == *caller && a.observation["admission_ref"] == *admission_ref
        }) else {
            return Err(Error::Invalid("admission_not_found"));
        };
        if s.attempts[i].start_intent
            || s.attempts[i].admission.is_none()
            || s.attempts[i].observation["local_termination"] != "not_observed"
        {
            return Ok(None);
        }
        let admission = s.attempts[i]
            .admission
            .as_ref()
            .ok_or(Error::Unknown("admission_missing"))?;
        if consent.resolve_admission(admission, now())? != s.binding {
            return Err(Error::Invalid("authority_binding_mismatch"));
        }
        let mut random = [0u8; 32];
        // SAFETY: writable owned byte buffer; no flags and no secret path reads.
        if unsafe { libc::getrandom(random.as_mut_ptr().cast(), random.len(), 0) }
            != random.len() as isize
        {
            return Err(Error::Unknown("owner_entropy"));
        }
        let owner = Owner {
            caller: caller.clone(),
            execution_id: s.attempts[i].observation["execution_id"].clone(),
            secret: codec::sha(&random),
        };
        s.revision += 1;
        let a = &mut s.attempts[i];
        a.start_intent = true;
        a.owner_sha256 = Some(codec::sha(owner.secret.as_bytes()));
        if a.observation["state"] != "cancel_requested" {
            a.observation["state"] = "start_unknown".into();
        }
        stamp(a, s.revision);
        let claimed = a.clone();
        self.save(&s)?;
        Ok(Some(Claim {
            attempt: claimed,
            owner,
        }))
    }
    pub fn running(&self, owner: &Owner, engine_binding: Option<String>) -> Result<()> {
        self.update_owned(owner, |a| {
            if a.observation["state"] != "start_unknown"
                && a.observation["state"] != "cancel_requested"
            {
                return Err(Error::Unknown("start_state_changed"));
            }
            a.session.engine_binding = engine_binding;
            if a.observation["state"] != "cancel_requested" {
                a.observation["state"] = "running".into();
            }
            Ok(())
        })
    }
    pub fn cancelled(&self, caller: &Value) -> Result<bool> {
        let s = self.load()?;
        let a = s
            .attempts
            .iter()
            .find(|a| a.observation["caller"] == *caller)
            .ok_or(Error::Unknown("attempt_missing"))?;
        Ok(!a.observation["cancellation_ref"].is_null())
    }
    fn update_owned(
        &self,
        owner: &Owner,
        f: impl FnOnce(&mut Attempt) -> Result<()>,
    ) -> Result<()> {
        let _lock = self.dir.lock()?;
        let mut s = self.load()?;
        let a = s
            .attempts
            .iter_mut()
            .find(|a| a.observation["caller"] == owner.caller)
            .ok_or(Error::Unknown("attempt_missing"))?;
        check_owner(a, owner)?;
        if a.observation["local_termination"] != "not_observed" {
            return Err(Error::Unknown("already_terminal"));
        }
        f(a)?;
        s.revision += 1;
        stamp(a, s.revision);
        self.save(&s)
    }
    pub fn terminate_without_seal(&self, owner: &Owner, cause: &str) -> Result<()> {
        // The caller has already stopped/joined all local execution/tool work.
        if cause != "deadline" && cause != "unknown" && cause != "cancelled" {
            return Err(Error::Invalid("invalid_unsealed_cause"));
        }
        self.update_owned(owner, |a| {
            a.observation["state"] = "terminated".into();
            a.observation["local_termination"] = "observed".into();
            a.observation["terminal_cause"] = cause.into();
            a.task.capacity_held = false;
            Ok(())
        })
    }
    pub fn finish(
        &self,
        owner: &Owner,
        result: &[u8],
        transcript: &[u8],
        events: u64,
        cause: &str,
    ) -> Result<()> {
        if result.len() > 1048576 || transcript.len() > 8388608 || events == 0 {
            return Err(Error::Invalid("artifact_limit"));
        }
        let _lock = self.dir.lock()?;
        let mut s = self.load()?;
        let a = s
            .attempts
            .iter_mut()
            .find(|a| a.observation["caller"] == owner.caller)
            .ok_or(Error::Unknown("attempt_missing"))?;
        check_owner(a, owner)?;
        if let Some(seal) = &a.seal {
            if seal["result"]["sha256"] != codec::sha(result)
                || seal["transcript"]["sha256"] != codec::sha(transcript)
                || seal["terminal_cause"] != cause
                || seal["transcript"]["last_event"] != events
            {
                return Err(Error::Invalid("seal_retry_conflict"));
            }
            return self.dir.sync();
        }
        if a.observation["local_termination"] != "not_observed" || !a.start_intent {
            return Err(Error::Unknown("execution_not_owned"));
        }
        let admit = a
            .admission
            .as_ref()
            .ok_or(Error::Unknown("admission_missing"))?;
        let p = &admit["payload"];
        let (result_id, transcript_id) = artifact_ids(&a.observation["execution_id"])?;
        let caller = &owner.caller;
        let seal = json!({"contract":dto::CONTRACT, "caller":caller, "reservation_ref":a.observation["reservation_ref"], "admission_ref":a.observation["admission_ref"], "request_sha256":codec::hash("admit", admit), "policy_sha256":codec::hash("policy", &p["policy"]), "context_sha256":p["context_sha256"], "inputs_sha256":p["inputs_sha256"], "native_session_id":a.session.id, "native_task_id":a.task.id, "execution_id":a.observation["execution_id"], "result":{"id":result_id,"bytes":result.len(),"sha256":codec::sha(result)}, "transcript":{"id":transcript_id,"bytes":transcript.len(),"sha256":codec::sha(transcript),"first_event":1,"last_event":events}, "local_termination":"observed", "terminal_cause":cause, "semantic_acceptance":"unestablished"});
        dto::seal(&seal)?;
        // Files are immutable create-new, fsynced before the snapshot advertises
        // availability. Orphans after a crash never become accepted artifacts.
        self.write_artifact(a, &result_id, result)?;
        self.write_artifact(a, &transcript_id, transcript)?;
        a.seal = Some(seal.clone());
        a.observation["result_ref"] = dto::seal_ref(&seal);
        a.observation["local_termination"] = "observed".into();
        a.observation["terminal_cause"] = cause.into();
        a.observation["state"] = "result_available".into();
        a.task.capacity_held = false;
        s.revision += 1;
        stamp(a, s.revision);
        self.save(&s)
    }
    fn verify_seal(&self, a: &Attempt, seal: &Value) -> Result<()> {
        dto::seal(seal)?;
        let admit = a.admission.as_ref().ok_or(Error::Invalid("unbound_seal"))?;
        let p = &admit["payload"];
        let o = &a.observation;
        let (result_id, transcript_id) = artifact_ids(&o["execution_id"])?;
        dto::check(seal["result"]["id"] == result_id && seal["transcript"]["id"] == transcript_id)?;
        for k in [
            "caller",
            "reservation_ref",
            "admission_ref",
            "native_session_id",
            "native_task_id",
            "execution_id",
            "terminal_cause",
        ] {
            dto::check(seal[k] == o[k])?;
        }
        dto::check(
            seal["request_sha256"] == codec::hash("admit", admit)
                && seal["policy_sha256"] == codec::hash("policy", &p["policy"])
                && seal["context_sha256"] == p["context_sha256"]
                && seal["inputs_sha256"] == p["inputs_sha256"],
        )?;
        for (k, cap) in [("result", 1048576), ("transcript", 8388608)] {
            let artifact = &seal[k];
            let bytes = self.read_artifact(a, dto::text(&artifact["id"])?, cap)?;
            dto::check(
                artifact["sha256"] == codec::sha(&bytes)
                    && dto::uint(&artifact["bytes"])? == bytes.len() as u64,
            )?;
            if k == "transcript" {
                let lines: Vec<_> = bytes
                    .split(|b| *b == b'\n')
                    .filter(|l| !l.is_empty())
                    .collect();
                dto::check(
                    dto::uint(&artifact["first_event"])? == 1
                        && dto::uint(&artifact["last_event"])? == lines.len() as u64,
                )?;
                for (i, line) in lines.iter().enumerate() {
                    let v = codec::parse(line)?;
                    dto::check(v["event"] == (i + 1) as u64)?;
                }
            }
        }
        Ok(())
    }
    fn write_artifact(&self, a: &Attempt, id: &str, bytes: &[u8]) -> Result<()> {
        let mut encoded = codec::canonical(
            &json!({"schema":"djinn.worker-artifact.v1","id":id,"execution_id":a.observation["execution_id"],"owner_sha256":a.owner_sha256,"bytes":bytes.len(),"sha256":codec::sha(bytes)}),
        );
        encoded.push(b'\n');
        encoded.extend_from_slice(bytes);
        let name = artifact_name(id);
        if self.dir.present(&name)? {
            // Only the still-held Owner can reach this path. Identical complete
            // local envelopes permit seal-only retry, never foreign orphan adoption.
            if self.dir.read(&name, encoded.len())? != encoded {
                return Err(Error::Invalid("artifact_owner_conflict"));
            }
            self.dir.reconfirm(&name)
        } else {
            self.dir.artifact(&name, &encoded)
        }
    }
    fn read_artifact(&self, a: &Attempt, id: &str, cap: usize) -> Result<Vec<u8>> {
        let bytes = self.dir.read(&artifact_name(id), cap + 1024)?;
        let split = bytes
            .iter()
            .position(|b| *b == b'\n')
            .ok_or(Error::Invalid("artifact_envelope"))?;
        let h = codec::parse(&bytes[..split])?;
        dto::object(
            &h,
            &[
                "schema",
                "id",
                "execution_id",
                "owner_sha256",
                "bytes",
                "sha256",
            ],
        )?;
        let body = &bytes[split + 1..];
        dto::check(
            h["schema"] == "djinn.worker-artifact.v1"
                && h["id"] == id
                && h["execution_id"] == a.observation["execution_id"]
                && h["owner_sha256"]
                    == serde_json::to_value(&a.owner_sha256)
                        .map_err(|_| Error::Unknown("artifact_envelope"))?
                && body.len() <= cap
                && h["bytes"] == body.len()
                && h["sha256"] == codec::sha(body),
        )?;
        Ok(body.to_vec())
    }
}
fn check_owner(a: &Attempt, owner: &Owner) -> Result<()> {
    if !a.start_intent
        || a.observation["caller"] != owner.caller
        || a.observation["execution_id"] != owner.execution_id
        || a.owner_sha256.as_deref() != Some(codec::sha(owner.secret.as_bytes()).as_str())
    {
        return Err(Error::Unknown("execution_not_owned"));
    }
    Ok(())
}
fn artifact_ids(execution: &Value) -> Result<(String, String)> {
    let id = codec::sha(dto::text(execution)?.as_bytes());
    Ok((
        format!("wresult_{}", &id[..32]),
        format!("wtranscript_{}", &id[..32]),
    ))
}
fn artifact_name(id: &str) -> String {
    format!("artifact-{}", codec::sha(id.as_bytes()))
}
fn stamp(a: &mut Attempt, revision: u64) {
    a.observation["authority_revision"] = revision.into();
    a.observation["observed_at_unix_ms"] = now().into();
}
