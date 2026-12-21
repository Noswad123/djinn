//! Authenticated catalog contract: openai/codex at
//! 8aedba0c4f5e0f52abb8e49388d9cc8b1f84ec1e (models manager / models endpoint).
use std::collections::HashSet;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde::Deserialize;

use super::{http_client, OAuth};

const BODY_LIMIT: usize = 1024 * 1024;
const MODEL_LIMIT: usize = 4096;
const TIMEOUT: Duration = Duration::from_secs(5);
const VERSION: &str = env!("CARGO_PKG_VERSION");
const REMEDIATION: &str = "set an explicit model or check the Codex endpoint and authentication";

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Visibility {
    List,
    Hide,
    None,
}

#[derive(Deserialize)]
struct Model {
    slug: String,
    priority: i32,
    visibility: Visibility,
}

#[derive(Deserialize)]
struct Catalog {
    models: Vec<Model>,
}

fn endpoint(responses: &str) -> Result<reqwest::Url> {
    let invalid = || {
        anyhow!("invalid DJINN_CODEX_API_ENDPOINT; expected an http(s) URL ending in /responses without credentials, query, or fragment")
    };
    let mut url = reqwest::Url::parse(responses).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    // Match a complete literal path segment, not an arbitrary suffix or encoded path.
    let parent = url.path().strip_suffix("/responses").ok_or_else(invalid)?;
    if parent.split('/').any(|part| part.contains('%')) {
        return Err(invalid());
    }
    let path = format!("{parent}/models");
    url.set_path(&path);
    url.query_pairs_mut().append_pair("client_version", VERSION);
    Ok(url)
}

fn select(bytes: &[u8]) -> Result<String> {
    if bytes.len() > BODY_LIMIT {
        bail!("Codex model catalog exceeds 1 MiB; {REMEDIATION}");
    }
    let invalid = || anyhow!("invalid Codex model catalog; {REMEDIATION}");
    let mut catalog: Catalog = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if catalog.models.is_empty() || catalog.models.len() > MODEL_LIMIT {
        bail!("Codex model catalog must contain 1..=4096 models; {REMEDIATION}");
    }
    let mut slugs = HashSet::new();
    for model in &catalog.models {
        if model.slug.trim().is_empty()
            || model.slug.len() > 512
            || !slugs.insert(model.slug.as_str())
        {
            return Err(invalid());
        }
    }
    // Stable sorting preserves server order for tied priorities. OAuth models
    // remain eligible even when supported_in_api is false.
    catalog.models.sort_by_key(|model| model.priority);
    let selected = catalog
        .models
        .iter()
        .find(|model| model.visibility == Visibility::List)
        .unwrap_or(&catalog.models[0]);
    Ok(selected.slug.clone())
}

pub(super) async fn default_model(responses: &str, oauth: &OAuth) -> Result<String> {
    let url = endpoint(responses)?;
    let client = http_client()?;
    tokio::time::timeout(TIMEOUT, async {
        let mut request = client
            .get(url)
            .bearer_auth(&oauth.access)
            .header("Accept", "application/json")
            .header("originator", "opencode")
            .header("User-Agent", concat!("djinn/", env!("CARGO_PKG_VERSION")))
            .header("version", VERSION);
        if let Some(account_id) = &oauth.account_id {
            request = request.header("ChatGPT-Account-Id", account_id);
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| anyhow!("Codex model catalog request failed; {REMEDIATION}"))?;
        if response.status() != reqwest::StatusCode::OK {
            bail!(
                "Codex model catalog request failed (HTTP {}); {REMEDIATION}",
                response.status().as_u16()
            );
        }
        if response
            .content_length()
            .is_some_and(|length| length > BODY_LIMIT as u64)
        {
            bail!("Codex model catalog exceeds 1 MiB; {REMEDIATION}");
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow!("cannot read Codex model catalog; {REMEDIATION}"))?
        {
            if chunk.len() > BODY_LIMIT - bytes.len() {
                bail!("Codex model catalog exceeds 1 MiB; {REMEDIATION}");
            }
            bytes.extend_from_slice(&chunk);
        }
        select(&bytes)
    })
    .await
    .map_err(|_| {
        anyhow!("Codex model catalog timed out after 5s before model dispatch; {REMEDIATION}")
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn choose(models: serde_json::Value) -> Result<String> {
        select(&serde_json::to_vec(&json!({"models": models})).unwrap())
    }

    #[test]
    fn visible_priority_stable_ties_and_api_only_flag_ignored() {
        assert_eq!(choose(json!([
            {"slug":"hidden", "priority":-10, "visibility":"hide"},
            {"slug":"later", "priority":5, "visibility":"list"},
            {"slug":" exact slug ", "priority":0, "visibility":"list", "supported_in_api":false},
            {"slug":"tied", "priority":0, "visibility":"list"}
        ])).unwrap(), " exact slug ");
    }

    #[test]
    fn hidden_fallback_is_first_priority_row_with_stable_ties() {
        assert_eq!(
            choose(json!([
                {"slug":"later", "priority":10, "visibility":"hide"},
                {"slug":"first", "priority":-1, "visibility":"none"},
                {"slug":"tied", "priority":-1, "visibility":"hide"}
            ]))
            .unwrap(),
            "first"
        );
    }

    #[test]
    fn malformed_empty_duplicate_and_bounded_fields_rejected() {
        for bytes in [b"not-json".as_slice(), b"{}", b"null", b"{\"models\":{}}"] {
            assert!(select(bytes).is_err());
        }
        assert!(choose(json!([])).is_err());
        let valid = json!({"slug":"valid", "priority":0, "visibility":"list"});
        assert!(choose(json!([valid.clone(), valid.clone()])).is_err());
        for bad in [
            json!({"slug":"", "priority":0, "visibility":"list"}),
            json!({"slug":" \t\n", "priority":0, "visibility":"list"}),
            json!({"slug":"x".repeat(513), "priority":0, "visibility":"list"}),
            json!({"slug":"x", "priority":2147483648_i64, "visibility":"list"}),
            json!({"slug":"x", "priority":-2147483649_i64, "visibility":"list"}),
            json!({"slug":"x", "priority":0.5, "visibility":"list"}),
            json!({"slug":"x", "priority":"0", "visibility":"list"}),
            json!({"slug":"x", "priority":0, "visibility":"unknown"}),
            json!({"slug":"x", "priority":0, "visibility":null}),
            json!({"slug":"x", "visibility":"list"}),
            json!({"slug":"x", "priority":0}),
        ] {
            assert!(choose(json!([valid.clone(), bad])).is_err());
        }
        let models: Vec<_> = (0..MODEL_LIMIT + 1)
            .map(|n| {
                json!({
                    "slug":format!("model-{n}"), "priority":0, "visibility":"list"
                })
            })
            .collect();
        assert!(choose(json!(models)).is_err());
        assert!(select(&vec![b' '; BODY_LIMIT + 1]).is_err());
        assert_eq!(
            choose(json!([{
                "slug":"x".repeat(512), "priority":i32::MIN, "visibility":"list",
                "unknown_metadata":{"ignored":true}
            }]))
            .unwrap()
            .len(),
            512
        );
    }

    #[test]
    fn endpoint_derives_only_a_safe_responses_sibling() {
        assert_eq!(
            endpoint("https://chatgpt.com/backend-api/codex/responses")
                .unwrap()
                .as_str(),
            format!("https://chatgpt.com/backend-api/codex/models?client_version={VERSION}")
        );
        assert_eq!(
            endpoint("http://127.0.0.1:1234/custom/responses")
                .unwrap()
                .path(),
            "/custom/models"
        );
        for invalid in [
            "not-a-url",
            "https://host/not-responses",
            "https://host/responses/",
            "https://host/responses?private=1",
            "https://host/responses#fragment",
            "https://user:password@host/responses",
            "ftp://host/responses",
            "https://host/respon%73es",
            "https://host/encoded%2fpath/responses",
        ] {
            assert!(endpoint(invalid).is_err(), "{invalid}");
        }
    }
}
