use super::{
    codec, dto,
    fs::{self, Dir, Identity},
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sources {
    pub roots: Vec<Identity>,
    pub files: Vec<Identity>,
}

// Same path guardrails as native reads, plus private runtime/auth/session trees.
// There is no grant override; these are applied even to explicitly selected files.
fn guard(path: &str) -> Result<()> {
    let lower = path.to_ascii_lowercase();
    let p: Vec<_> = lower.split('/').collect();
    let dirs = [
        ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".secrets", "secrets",
    ];
    let names = [
        ".env",
        ".envrc",
        ".netrc",
        ".npmrc",
        ".pypirc",
        "auth.json",
        "credentials",
        "credentials.json",
        "credentials.toml",
        "secrets.json",
        "secrets.toml",
        "secrets.yaml",
        "secrets.yml",
        "id_rsa",
        "id_dsa",
        "id_ecdsa",
        "id_ed25519",
    ];
    let sequences: &[&[&str]] = &[
        &[".docker", "config.json"],
        &[".cargo", "credentials"],
        &[".cargo", "credentials.toml"],
        &[".config", "gcloud"],
        &[".config", "gh", "hosts.yml"],
        &[".config", "github-copilot"],
        &[".config", "opencode"],
        &[".local", "share", "opencode"],
        &[".config", "djinn"],
        &[".cache", "djinn"],
        &[".local", "share", "djinn"],
    ];
    let leaf = p.last().copied().unwrap_or("");
    if p.iter().any(|s| dirs.contains(s))
        || names.contains(&leaf)
        || leaf.starts_with(".env.")
        || [".pem", ".key", ".p12", ".pfx"]
            .iter()
            .any(|s| leaf.ends_with(s))
        || sequences
            .iter()
            .any(|s| p.windows(s.len()).any(|w| w == *s))
    {
        return Err(Error::Invalid("secret_guardrail"));
    }
    Ok(())
}
fn roots(policy: &Value, store: &Path) -> Result<Vec<Dir>> {
    let mut out = Vec::new();
    for root in dto::array(&policy["read_roots"])? {
        let path = dto::text(root)?;
        guard(path)?;
        // No source grant may overlap the private authority or its artifacts.
        if store.starts_with(path) || Path::new(path).starts_with(store) {
            return Err(Error::Invalid("private_store_overlap"));
        }
        out.push(Dir::absolute(Path::new(path))?);
    }
    Ok(out)
}
pub fn freeze(payload: &Value, store: &Path, deadline: Instant) -> Result<Sources> {
    let dirs = roots(&payload["policy"], store)?;
    let mut files = Vec::new();
    for entry in dto::array(&payload["inputs"]["files"])? {
        let index = dto::uint(&entry["root_index"])? as usize;
        let path = dto::text(&entry["path"])?;
        guard(&format!(
            "{}/{}",
            dto::text(&payload["policy"]["read_roots"][index])?,
            path
        ))?;
        let f = dirs[index].file(path)?;
        let identity = Identity::of(&fs::regular(&f)?);
        let bytes = fs::read(f, 1048576, deadline)?;
        dto::check(
            bytes.len() as u64 == dto::uint(&entry["bytes"])?
                && entry["sha256"] == codec::sha(&bytes),
        )?;
        files.push(identity);
    }
    let identities = dirs.iter().map(Dir::identity).collect::<Result<Vec<_>>>()?;
    // Re-open every absolute root after all reads; don't silently pin a detached
    // old directory after a rename/replacement during source validation.
    let current = roots(&payload["policy"], store)?;
    dto::check(
        current
            .iter()
            .map(Dir::identity)
            .collect::<Result<Vec<_>>>()?
            == identities,
    )?;
    Ok(Sources {
        roots: identities,
        files,
    })
}

/// A fresh registry with exactly the immutable admitted names. No Default, no
/// broad registry, no inherited grant/config/permission interface, no write path.
pub struct Registry {
    payload: Value,
    sources: Sources,
    store: PathBuf,
    deadline: Instant,
    rounds: usize,
}
impl Registry {
    pub fn new(
        payload: Value,
        sources: Sources,
        store: PathBuf,
        deadline: Instant,
    ) -> Result<Self> {
        dto::policy(&payload["policy"])?;
        dto::inputs(
            &payload["inputs"],
            dto::array(&payload["policy"]["read_roots"])?.len(),
        )?;
        Ok(Self {
            payload,
            sources,
            store,
            deadline,
            rounds: 0,
        })
    }
    pub fn names(&self) -> Vec<&str> {
        self.payload["policy"]["tools"]
            .as_array()
            .expect("validated")
            .iter()
            .map(|v| v.as_str().expect("validated"))
            .collect()
    }
    fn read_selected(&self, index: usize) -> Result<Vec<u8>> {
        if Instant::now() >= self.deadline {
            return Err(Error::Invalid("deadline"));
        }
        let dirs = roots(&self.payload["policy"], &self.store)?;
        for (i, dir) in dirs.iter().enumerate() {
            if dir.identity()? != self.sources.roots[i] {
                return Err(Error::Invalid("root_drift"));
            }
        }
        let entry = &self.payload["inputs"]["files"][index];
        let root = dto::uint(&entry["root_index"])? as usize;
        let path = dto::text(&entry["path"])?;
        guard(path)?;
        let file = dirs[root].file(path)?;
        if Identity::of(&fs::regular(&file)?) != self.sources.files[index] {
            return Err(Error::Invalid("file_drift"));
        }
        let bytes = fs::read(file, 1048576, self.deadline)?;
        if entry["sha256"] != codec::sha(&bytes)
            || dto::uint(&entry["bytes"])? != bytes.len() as u64
        {
            return Err(Error::Invalid("source_drift"));
        }
        let current = roots(&self.payload["policy"], &self.store)?;
        for (i, dir) in current.iter().enumerate() {
            if dir.identity()? != self.sources.roots[i] {
                return Err(Error::Invalid("root_drift"));
            }
        }
        Ok(bytes)
    }
    pub fn invoke(&mut self, name: &str, args: &Value) -> Result<Value> {
        if Instant::now() >= self.deadline {
            return Err(Error::Invalid("deadline"));
        }
        if !self.names().contains(&name) {
            return Err(Error::Invalid("tool_denied"));
        }
        if self.rounds >= 8 {
            return Err(Error::Invalid("tool_round_limit"));
        }
        self.rounds += 1;
        let result = match name {
            "read_file" => {
                dto::object(args, &["root_index", "path"])?;
                dto::uint(&args["root_index"])?;
                dto::path(dto::text(&args["path"])?, false)?;
                let i = dto::array(&self.payload["inputs"]["files"])?
                    .iter()
                    .position(|e| {
                        e["root_index"] == args["root_index"] && e["path"] == args["path"]
                    })
                    .ok_or(Error::Invalid("unselected_source"))?;
                let bytes = self.read_selected(i)?;
                if bytes.len() > 65536 {
                    return Err(Error::Invalid("tool_output_limit"));
                }
                json!({"utf8": std::str::from_utf8(&bytes).map_err(|_| Error::Invalid("source_not_utf8"))?})
            }
            "search_files" => {
                dto::object(args, &["literal"])?;
                let needle = dto::text(&args["literal"])?;
                if needle.is_empty() || needle.len() > 4096 {
                    return Err(Error::Invalid("search_limit"));
                }
                let mut matches = Vec::new();
                let mut output_bytes = 2usize;
                for i in 0..dto::array(&self.payload["inputs"]["files"])?.len() {
                    let bytes = self.read_selected(i)?;
                    let text = std::str::from_utf8(&bytes)
                        .map_err(|_| Error::Invalid("source_not_utf8"))?;
                    for (line, content) in text.lines().enumerate() {
                        if Instant::now() >= self.deadline {
                            return Err(Error::Invalid("deadline"));
                        }
                        if content.contains(needle) {
                            let entry = &self.payload["inputs"]["files"][i];
                            let m = json!({"root_index": entry["root_index"], "path":entry["path"], "line":line+1, "utf8":content});
                            output_bytes += codec::canonical(&m).len() + 1;
                            if output_bytes > 65500 {
                                return Err(Error::Invalid("tool_output_limit"));
                            }
                            matches.push(m);
                        }
                    }
                }
                json!({"matches":matches})
            }
            _ => return Err(Error::Invalid("tool_denied")),
        };
        if codec::canonical(&result).len() > 65536 {
            return Err(Error::Invalid("tool_output_limit"));
        }
        Ok(result)
    }
}
