//! Opt-in cooperative controller read, separate from unchanged pilot result DTOs.
//! Never export transcripts, private envelopes, Owner hashes or caller-chosen paths.
use super::{
    authority::{Authority, ReadSelection},
    cli, codec, dto, Error, Result,
};
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};

pub(super) const CONTRACT: &str = "djinn.worker-result-read.v1";
const MAX_RESPONSE: usize = 128 << 10;
const MAX_CHUNK: u64 = 16384;
const MAX_RESULT: u64 = 1 << 20;

pub(super) enum Selection {
    NotFound,
    NotAvailable,
    Available(Vec<u8>),
}

pub(super) fn run(store: &Path, request: &Path, trusted: bool) -> (Value, i32) {
    run_selected(store, request, trusted, None)
}
pub(super) fn run_selected(
    store: &Path,
    request: &Path,
    trusted: bool,
    expected: Option<&ReadSelection>,
) -> (Value, i32) {
    // This check precedes even request-file reads, not just authority/artifact opens.
    // It represents explicit cooperative invocation, not malicious same-UID isolation.
    let result = if trusted {
        let deadline = Instant::now() + Duration::from_secs(3);
        cli::read_document(request, false)
            .map_err(|error| match error {
                Error::Invalid("byte_limit") => Error::Invalid("read_limit"),
                Error::Invalid("deadline") => Error::Unknown("read_deadline"),
                _ => Error::Invalid("schema_invalid"),
            })
            .and_then(|raw| read_selected(store, &raw, deadline, expected))
    } else {
        Err(Error::Invalid("unauthorized"))
    };
    match result {
        Ok(value) => {
            let code = if value["outcome"] == "available" {
                0
            } else {
                2
            };
            (value, code)
        }
        Err(error) => {
            let (outcome, code) = if matches!(error, Error::Unknown(_)) {
                ("unknown", 2)
            } else {
                ("invalid_request", 1)
            };
            (
                json!({"contract":CONTRACT,"outcome":outcome,"reason":error.code()}),
                code,
            )
        }
    }
}

fn selector(raw: &[u8]) -> Result<Value> {
    if raw.len() > codec::MAX_REQUEST {
        return Err(Error::Invalid("read_limit"));
    }
    let validate = || {
        let v = codec::parse(raw)?;
        dto::object(
            &v,
            &[
                "contract",
                "caller",
                "reservation_ref",
                "seal_ref",
                "artifact_ref",
                "offset",
                "max_bytes",
            ],
        )?;
        dto::check(v["contract"] == CONTRACT)?;
        dto::caller(&v["caller"])?;
        for key in ["reservation_ref", "seal_ref", "artifact_ref"] {
            dto::exact_ref(&v[key])?;
        }
        dto::check(dto::uint(&v["offset"])? <= MAX_RESULT)?;
        dto::check((1..=MAX_CHUNK).contains(&dto::uint(&v["max_bytes"])?))?;
        Ok(v)
    };
    validate().map_err(|_: Error| Error::Invalid("schema_invalid"))
}

fn check_deadline(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        Err(Error::Unknown("read_deadline"))
    } else {
        Ok(())
    }
}

fn bounded(value: Value) -> Result<Value> {
    // Include the CLI's trailing newline and the complete echoed selector.
    if codec::canonical(&value).len() + 1 > MAX_RESPONSE {
        Err(Error::Unknown("read_limit"))
    } else {
        Ok(value)
    }
}

#[cfg(test)]
fn read(store: &Path, raw: &[u8], deadline: Instant) -> Result<Value> {
    read_selected(store, raw, deadline, None)
}
fn read_selected(
    store: &Path,
    raw: &[u8],
    deadline: Instant,
    expected: Option<&ReadSelection>,
) -> Result<Value> {
    let selector = selector(raw)?;
    check_deadline(deadline)?;
    let authority =
        Authority::read_only(store).map_err(|_| Error::Unknown("authority_unavailable"))?;
    let selected = authority
        .selected_result(&selector, expected)
        .map_err(|error| match error {
            Error::Unknown("selection_mismatch") => Error::Invalid("selector_mismatch"),
            other => other,
        })?;
    // Cooperative boundary checks only: synchronous kernel I/O is not preempted.
    check_deadline(deadline)?;
    let mut response = json!({"contract":CONTRACT,"selector":selector,"outcome":"not_found",
        "total_bytes":null,"bytes":null,"next_offset":null,"complete":null});
    match selected {
        Selection::NotFound => {}
        Selection::NotAvailable => response["outcome"] = "not_available".into(),
        Selection::Available(bytes) => {
            let start = dto::uint(&selector["offset"])? as usize;
            if start > bytes.len() {
                return Err(Error::Invalid("selector_mismatch"));
            }
            let end = (start + dto::uint(&selector["max_bytes"])? as usize).min(bytes.len());
            response["outcome"] = "available".into();
            response["total_bytes"] = bytes.len().into();
            response["bytes"] = json!(&bytes[start..end]);
            response["next_offset"] = end.into();
            response["complete"] = (end == bytes.len()).into();
        }
    }
    let response = bounded(response)?;
    check_deadline(deadline)?;
    Ok(response)
}

#[cfg(test)]
mod tests;
