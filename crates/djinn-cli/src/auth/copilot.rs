use std::path::PathBuf;

use anyhow::Result;
use serde_json::Value;

use crate::agent::workspace::clean_unique_paths;
use crate::model::resolution::copilot_config_roots;

pub(crate) fn github_cli_auth_token_from_stdout(stdout: &[u8]) -> Option<String> {
    String::from_utf8_lossy(stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
}

pub(crate) fn copilot_auth_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for root in copilot_config_roots() {
        paths.push(root.join("hosts.json"));
        paths.push(root.join("apps.json"));
    }
    clean_unique_paths(paths)
}

pub(crate) fn copilot_oauth_token_from_content(content: &str) -> Result<Option<String>> {
    let value: Value = serde_json::from_str(content)?;
    Ok(find_json_string_by_keys(
        &value,
        &["oauth_token", "oauthToken"],
    ))
}

fn find_json_string_by_keys(value: &Value, keys: &[&str]) -> Option<String> {
    match value {
        Value::Object(object) => {
            for key in keys {
                if let Some(value) = object
                    .get(*key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    return Some(value.to_string());
                }
            }
            object
                .values()
                .find_map(|value| find_json_string_by_keys(value, keys))
        }
        Value::Array(values) => values
            .iter()
            .find_map(|value| find_json_string_by_keys(value, keys)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copilot_oauth_token_reads_hosts_and_apps_json_shapes() {
        let hosts = r#"{
          "github.com": {
            "oauth_token": "ghu-host-token",
            "user": "octo"
          }
        }"#;
        let apps = r#"{
          "apps": [
            {"github": {"oauthToken": "ghu-app-token"}}
          ]
        }"#;

        assert_eq!(
            copilot_oauth_token_from_content(hosts).unwrap().as_deref(),
            Some("ghu-host-token")
        );
        assert_eq!(
            copilot_oauth_token_from_content(apps).unwrap().as_deref(),
            Some("ghu-app-token")
        );
    }

    #[test]
    fn github_cli_auth_token_parser_reads_first_nonempty_line() {
        assert_eq!(
            github_cli_auth_token_from_stdout(b"\n  gho-cli-token  \nignored\n").as_deref(),
            Some("gho-cli-token")
        );
        assert_eq!(github_cli_auth_token_from_stdout(b"\n  \n"), None);
    }
}
