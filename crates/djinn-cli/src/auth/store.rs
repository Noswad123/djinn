//! Canonical, one-way provider migration using execution's stable flock.
use std::path::Path;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use super::execution::{atomic_write, lock, read_file};

pub(super) const LEGACY_IMPORTED: &str = "_djinn_auth_legacy_imported";

pub(super) fn canonical_provider(provider: &str) -> &str {
    match provider.trim_end_matches('/') {
        "copilot" | "github-copilot" => "github-copilot",
        provider => provider,
    }
}

pub(super) fn parse(content: &str) -> Result<Value> {
    if content.len() > 1024 * 1024 {
        bail!("auth content exceeds 1 MiB");
    }
    let value: Value =
        serde_json::from_str(content).map_err(|_| anyhow!("invalid auth store JSON"))?;
    if !value.is_object() {
        bail!("auth store must be an object");
    }
    imported(&value)?;
    Ok(value)
}

pub(super) fn imported(value: &Value) -> Result<Vec<String>> {
    match value.get(LEGACY_IMPORTED) {
        None => Ok(Vec::new()),
        Some(Value::Array(entries)) => {
            entries.iter().try_fold(Vec::new(), |mut providers, entry| {
                let provider = entry
                    .as_str()
                    .map(canonical_provider)
                    .ok_or_else(|| anyhow!("invalid auth migration metadata"))?;
                if !providers.iter().any(|id| id == provider) {
                    providers.push(provider.to_owned());
                }
                Ok(providers)
            })
        }
        _ => bail!("invalid auth migration metadata"),
    }
}

pub(super) fn mark(value: &mut Value, provider: &str) -> Result<()> {
    let mut providers = imported(value)?;
    let provider = canonical_provider(provider);
    if !providers.iter().any(|id| id == provider) {
        providers.push(provider.to_owned());
    }
    value[LEGACY_IMPORTED] = json!(providers);
    Ok(())
}

// Match the provider-independent UI auth shapes, including providers native
// execution cannot dispatch. Invalid legacy entries are never copied.
pub(super) fn valid(entry: &Value) -> bool {
    let string = |key| entry.get(key).is_some_and(Value::is_string);
    let optional_string = |key| entry.get(key).is_none_or(Value::is_string);
    match entry.get("type").and_then(Value::as_str) {
        Some("api") => {
            string("key")
                && entry.get("metadata").is_none_or(|metadata| {
                    metadata
                        .as_object()
                        .is_some_and(|fields| fields.values().all(Value::is_string))
                })
        }
        Some("oauth") => {
            string("access")
                && string("refresh")
                && entry.get("expires").and_then(Value::as_u64).is_some()
                && optional_string("accountId")
                && optional_string("enterpriseUrl")
        }
        Some("wellknown") => string("key") && string("token"),
        _ => false,
    }
}

pub(super) fn entry<'a>(value: &'a Value, provider: &str) -> Option<&'a Value> {
    let provider = canonical_provider(provider);
    value.get(provider).or_else(|| {
        value
            .as_object()?
            .iter()
            .find(|(id, _)| canonical_provider(id) == provider)
            .map(|(_, entry)| entry)
    })
}

pub(super) async fn import_copilot(path: &Path, token: &str) -> Result<Value> {
    let _lock = lock(path).await?;
    let mut value = read_file(path)?
        .map(|content| parse(&content))
        .transpose()?
        .unwrap_or_else(|| json!({}));
    if entry(&value, "github-copilot").is_none()
        && !imported(&value)?.iter().any(|id| id == "github-copilot")
    {
        value["github-copilot"] =
            json!({"type":"oauth", "access":"", "refresh": token, "expires":0});
        mark(&mut value, "github-copilot")?;
        atomic_write(path, &value)?;
    }
    Ok(value)
}

pub(super) async fn read(canonical: &Path, legacy: &[std::path::PathBuf]) -> Result<Value> {
    super::execution::create_auth_directory(canonical)?;
    let _lock = lock(canonical).await?;
    let mut value = read_file(canonical)?
        .map(|content| parse(&content))
        .transpose()?
        .unwrap_or_else(|| json!({}));
    let mut changed = false;
    let mut migrated = false;
    for path in legacy.iter().filter(|path| path.as_path() != canonical) {
        let legacy = match read_file(path)
            .and_then(|content| content.map(|content| parse(&content)).transpose())
        {
            Ok(Some(value)) => value,
            Ok(None) => continue,
            Err(_) => {
                eprintln!(
                    "Legacy auth store could not be imported; canonical credentials were preserved"
                );
                continue;
            }
        };
        // Resolve each family exactly as a normal read would. Importing the first
        // alias encountered can silently choose a different legacy account.
        for id in legacy
            .as_object()
            .unwrap()
            .keys()
            .map(|id| canonical_provider(id))
            .collect::<std::collections::BTreeSet<_>>()
        {
            let credential = entry(&legacy, id).unwrap();
            if id.is_empty()
                || id.starts_with("_djinn_")
                || imported(&value)?.iter().any(|done| done == id)
                || !valid(credential)
            {
                continue;
            }
            if entry(&value, id).is_none() {
                value
                    .as_object_mut()
                    .unwrap()
                    .insert(id.to_owned(), credential.clone());
                migrated = true;
            }
            mark(&mut value, id)?;
            changed = true;
        }
    }
    if changed {
        atomic_write(canonical, &value)?;
    }
    if migrated {
        eprintln!("Imported legacy provider credentials into the Djinn auth store; legacy data was not modified");
    }
    Ok(value)
}
