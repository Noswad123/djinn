use super::{codec, dto, Error, Result};
use serde_json::Value;
use std::path::PathBuf;

/// Resolve the *current* operator document, including replacements/revocation,
/// each time the authority asks under its lock. No cached invocation-wide grant.
pub struct FileConsent(pub PathBuf);
impl Consent for FileConsent {
    fn caller(&self, caller: &Value, now: u64) -> Result<Binding> {
        let c = LocalConsent::parse(&super::cli::read_document(&self.0, true)?)?;
        c.caller(caller, super::authority::now().max(now))
    }
    fn admission(&self, request: &Value, now: u64) -> Result<()> {
        let c = LocalConsent::parse(&super::cli::read_document(&self.0, true)?)?;
        c.admission(request, super::authority::now().max(now))
    }
    fn resolve_admission(&self, request: &Value, now: u64) -> Result<Binding> {
        let c = LocalConsent::parse(&super::cli::read_document(&self.0, true)?)?;
        c.resolve_admission(request, super::authority::now().max(now))
    }
}

/// Trusted injection point. Implementations run in the control plane, never from
/// worker output. Authorization must be re-resolved at each mutation/admission.
pub trait Consent {
    fn caller(&self, caller: &Value, now: u64) -> Result<Binding>;
    fn admission(&self, request: &Value, now: u64) -> Result<()>;
    fn resolve_admission(&self, request: &Value, now: u64) -> Result<Binding> {
        let binding = self.caller(&request["caller"], now)?;
        self.admission(request, now)?;
        Ok(binding)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub authority_id: String,
    pub workspace_id: String,
    pub epoch: String,
}

/// Explicit, cooperating trusted-local-operator document; not a remote signature
/// or protection against another same-UID process. Exact file bytes hash to the
/// request's authorization_ref. Re-read on each CLI invocation (no saved grants).
#[derive(Clone)]
pub struct LocalConsent {
    document: Value,
    sha256: String,
}
impl LocalConsent {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let v = codec::parse(bytes)?;
        dto::object(
            &v,
            &[
                "schema",
                "authorization_id",
                "authority_id",
                "workspace_id",
                "epoch",
                "caller",
                "valid_from_unix_ms",
                "expires_unix_ms",
                "revoked",
                "admission",
            ],
        )?;
        dto::check(v["schema"] == "djinn.worker-local-consent.v1")?;
        for k in ["authorization_id", "authority_id", "workspace_id", "epoch"] {
            dto::id(&v[k])?;
        }
        dto::caller(&v["caller"])?;
        dto::uint(&v["valid_from_unix_ms"])?;
        dto::uint(&v["expires_unix_ms"])?;
        dto::check(v["revoked"].is_boolean() && v["caller"]["authority_id"] == v["authority_id"])?;
        if !v["admission"].is_null() {
            let a = &v["admission"];
            dto::object(
                a,
                &[
                    "assignment_revision",
                    "context_sha256",
                    "inputs_sha256",
                    "policy_sha256",
                    "provider",
                ],
            )?;
            dto::uint(&a["assignment_revision"])?;
            for k in ["context_sha256", "inputs_sha256", "policy_sha256"] {
                dto::digest(&a[k])?;
            }
            dto::provider(&a["provider"])?;
        }
        Ok(Self {
            document: v,
            sha256: codec::sha(bytes),
        })
    }
}
impl Consent for LocalConsent {
    fn caller(&self, caller: &Value, now: u64) -> Result<Binding> {
        let v = &self.document;
        if v["caller"] != *caller
            || v["revoked"] != false
            || now < dto::uint(&v["valid_from_unix_ms"])?
            || now >= dto::uint(&v["expires_unix_ms"])?
        {
            return Err(Error::Invalid("consent_denied"));
        }
        Ok(Binding {
            authority_id: dto::text(&v["authority_id"])?.into(),
            workspace_id: dto::text(&v["workspace_id"])?.into(),
            epoch: dto::text(&v["epoch"])?.into(),
        })
    }
    fn admission(&self, request: &Value, now: u64) -> Result<()> {
        self.caller(&request["caller"], now)?;
        let p = &request["payload"];
        let a = &self.document["admission"];
        let ok = !a.is_null()
            && p["authorization_ref"]["id"] == self.document["authorization_id"]
            && p["authorization_ref"]["sha256"] == self.sha256
            && [
                "assignment_revision",
                "context_sha256",
                "inputs_sha256",
                "provider",
            ]
            .iter()
            .all(|k| p[*k] == a[*k])
            && a["policy_sha256"] == codec::hash("policy", &p["policy"]);
        if ok {
            Ok(())
        } else {
            Err(Error::Invalid("consent_binding_mismatch"))
        }
    }
}
