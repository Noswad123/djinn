use super::{
    authority::{Authority, ReadSelection},
    codec,
    consent::FileConsent,
    dto,
    fs::{self, Dir},
    provider::Provider,
    result_read, supervisor, Error, Result,
};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Args)]
pub(crate) struct WorkerArgs {
    #[command(subcommand)]
    pub command: WorkerCommand,
}
#[derive(Debug, Subcommand)]
pub(crate) enum WorkerCommand {
    /// Static capabilities only: no config, authority or provider initialization.
    Capabilities,
    /// Allocate a private durable native worker-session/task and capacity unit.
    Reserve(Mutation),
    /// Freeze final admission and supervise one explicitly bound foreground worker.
    Admit(Mutation),
    /// Read an immutable decision by the original operation key; never repair.
    Lookup(Query),
    /// Read last-persisted facts by exact reservation ref; not a live probe.
    Inspect(Query),
    /// Durably request cancellation; ACK does not prove local termination.
    Cancel(Mutation),
    /// Verify sealed artifact metadata; never emit private transcript bodies.
    Result(Query),
    /// Opt-in exact sealed result chunks only; no transcript or private metadata.
    ResultRead(ResultRead),
    #[command(name = "__capsule-child", hide = true)]
    CapsuleChild,
}
#[derive(Debug, Args)]
pub(crate) struct Mutation {
    /// Explicit absolute private authority directory (0700); parent must exist.
    #[arg(long)]
    store: PathBuf,
    /// Absolute no-follow regular JSON request file, at most 1 MiB; not stdin.
    #[arg(long)]
    request: PathBuf,
    /// Explicit trusted-local-operator consent document (0600); never a token.
    #[arg(long)]
    consent: PathBuf,
    /// Explicit private provider/endpoint/credential document; admit only.
    #[arg(long)]
    provider_file: Option<PathBuf>,
}
#[derive(Debug, Args)]
pub(crate) struct Query {
    #[arg(long)]
    store: PathBuf,
    /// Absolute bounded JSON selector file; no new operation/request key.
    #[arg(long)]
    request: PathBuf,
    #[command(flatten)]
    expected: ExpectedBinding,
}
#[derive(Debug, Args)]
pub(crate) struct ResultRead {
    #[arg(long)]
    store: PathBuf,
    #[arg(long)]
    request: PathBuf,
    /// Explicit cooperative invocation, not same-UID authentication or a JSON grant.
    #[arg(long)]
    trust_local_controller: bool,
    #[command(flatten)]
    expected: ExpectedBinding,
}
#[derive(Debug, Args)]
pub(crate) struct ExpectedBinding {
    #[arg(long, requires_all = ["expected_workspace_id", "expected_epoch", "expected_store_device", "expected_store_inode"])]
    expected_authority_id: Option<String>,
    #[arg(long, requires = "expected_authority_id")]
    expected_workspace_id: Option<String>,
    #[arg(long, requires = "expected_authority_id")]
    expected_epoch: Option<String>,
    #[arg(long, requires = "expected_authority_id")]
    expected_store_device: Option<String>,
    #[arg(long, requires = "expected_authority_id")]
    expected_store_inode: Option<String>,
}
impl ExpectedBinding {
    fn selection(&self) -> Result<Option<ReadSelection>> {
        let values = [
            &self.expected_authority_id,
            &self.expected_workspace_id,
            &self.expected_epoch,
            &self.expected_store_device,
            &self.expected_store_inode,
        ];
        if values.iter().all(|v| v.is_none()) {
            return Ok(None);
        }
        let [Some(authority), Some(workspace), Some(epoch), Some(device), Some(inode)] = values
        else {
            return Err(Error::Invalid("schema_invalid"));
        };
        for id in [authority, workspace, epoch] {
            dto::id(&json!(id))?;
        }
        let decimal = |s: &str| -> Result<u64> {
            let n = s
                .parse::<u64>()
                .map_err(|_| Error::Invalid("schema_invalid"))?;
            if n.to_string() != s {
                return Err(Error::Invalid("schema_invalid"));
            }
            Ok(n)
        };
        Ok(Some(ReadSelection {
            binding: super::consent::Binding {
                authority_id: authority.clone(),
                workspace_id: workspace.clone(),
                epoch: epoch.clone(),
            },
            root_identity: fs::Identity {
                dev: decimal(device)?,
                ino: decimal(inode)?,
            },
        }))
    }
}
pub(crate) fn run(args: WorkerArgs) -> i32 {
    if matches!(args.command, WorkerCommand::CapsuleChild) {
        return supervisor::child_main();
    }
    let (v, code) = dispatch(args);
    // A small structured error replaces overlarge responses, never truncation.
    let bytes = codec::canonical(&v);
    let (bytes, code) = if bytes.len() > codec::MAX_REQUEST {
        (
            codec::canonical(&error(&Error::Unknown("response_limit"))),
            2,
        )
    } else {
        (bytes, code)
    };
    use std::io::Write;
    let mut stdout = std::io::stdout().lock();
    if stdout
        .write_all(&bytes)
        .and_then(|_| stdout.write_all(b"\n"))
        .and_then(|_| stdout.flush())
        .is_err()
    {
        return 2;
    }
    code
}
fn error(e: &Error) -> Value {
    json!({"schema":"djinn.worker-error.v1", "contract":dto::CONTRACT, "outcome":if matches!(e, Error::Unknown(_)) {"unknown"} else {"invalid_request"}, "reason":e.code()})
}
pub(super) fn read_document(path: &Path, private: bool) -> Result<Vec<u8>> {
    dto::path(
        path.to_str().ok_or(Error::Invalid("utf8_path_required"))?,
        true,
    )?;
    let parent = Dir::absolute(path.parent().ok_or(Error::Invalid("parent_required"))?)?;
    let file = parent.file(
        path.file_name()
            .and_then(|s| s.to_str())
            .ok_or(Error::Invalid("invalid_path"))?,
    )?;
    if private {
        fs::private_file(&file)?;
    }
    fs::read(
        file,
        codec::MAX_REQUEST,
        Instant::now() + Duration::from_secs(3),
    )
}
fn dispatch(args: WorkerArgs) -> (Value, i32) {
    let result = match args.command {
        WorkerCommand::Capabilities => {
            return (
                json!({
                    "contract":dto::CONTRACT,
                    "schema":"djinn.worker-capabilities.v1",
                    "platform":"linux-single-host",
                    "profile":"readonly-linux.v1",
                    "commands":["capabilities","reserve","admit","lookup","inspect","cancel","result"],
                    "production_provider_drivers":["openai-compatible-chat.v1"],
                    "execution":"owned_foreground_process",
                    "native_qualification":"unestablished",
                    "semantic_acceptance":"unestablished",
                    "consent":"explicit_trusted_local_operator_document",
                    "live_status":"unestablished",
                    "remote_provider_quiescence":"unestablished"
                }),
                0,
            )
        }
        WorkerCommand::Reserve(a) => mutation(a, "reserve"),
        WorkerCommand::Admit(a) => mutation(a, "admit"),
        WorkerCommand::Cancel(a) => mutation(a, "cancel"),
        WorkerCommand::Lookup(a) => query(a, "lookup"),
        WorkerCommand::Inspect(a) => query(a, "inspect"),
        WorkerCommand::Result(a) => query(a, "result"),
        WorkerCommand::ResultRead(a) => {
            if !a.trust_local_controller {
                return result_read::run(&a.store, &a.request, false);
            }
            match a.expected.selection() {
                Ok(Some(expected)) => {
                    return result_read::run_selected(&a.store, &a.request, true, Some(&expected))
                }
                Ok(None) => return result_read::run(&a.store, &a.request, true),
                Err(_) => {
                    return (
                        json!({"contract":result_read::CONTRACT,"outcome":"invalid_request","reason":"schema_invalid"}),
                        1,
                    )
                }
            }
        }
        WorkerCommand::CapsuleChild => unreachable!("handled before JSON dispatch"),
    };
    match result {
        Ok(v) => {
            let code = match v["outcome"].as_str() {
                Some("rejected" | "conflict") => 1,
                Some("not_found" | "not_available") => 2,
                _ => 0,
            };
            (v, code)
        }
        Err(e) => {
            let code = if matches!(e, Error::Unknown(_)) { 2 } else { 1 };
            (error(&e), code)
        }
    }
}
fn mutation(a: Mutation, op: &str) -> Result<Value> {
    let request = codec::parse(&read_document(&a.request, false)?)?;
    dto::request(&request)?;
    dto::check(request["operation"] == op)?;
    let consent = FileConsent(a.consent);
    if op != "admit" && a.provider_file.is_some() {
        return Err(Error::Invalid("provider_file_admit_only"));
    }
    let supported = if let Some(path) = &a.provider_file {
        Provider::read(path, &request)?;
        true
    } else {
        false
    };
    if op == "admit" {
        for file in dto::array(&request["payload"]["inputs"]["files"])? {
            let root = dto::uint(&file["root_index"])? as usize;
            let selected = PathBuf::from(dto::text(
                &request["payload"]["policy"]["read_roots"][root],
            )?)
            .join(dto::text(&file["path"])?);
            if selected == consent.0 || a.provider_file.as_ref().is_some_and(|p| *p == selected) {
                return Err(Error::Invalid("private_control_input"));
            }
        }
    }
    let receipt = Authority::mutate(&a.store, &request, &consent, supported)?;
    if receipt["outcome"] == "admitted" {
        if let Some(path) = a.provider_file.as_deref() {
            supervisor::execute(&a.store, &request, &receipt, path, &consent)?;
        }
    }
    Ok(receipt)
}
fn query(a: Query, kind: &str) -> Result<Value> {
    let expected = a.expected.selection()?;
    let selector = codec::parse(&read_document(&a.request, false)?)?;
    dto::selector(&selector, kind == "lookup")?;
    let authority = Authority::read_only(&a.store)?;
    match expected.as_ref() {
        Some(expected) => authority.query_selected(&selector, kind, Some(expected)),
        None => authority.query(&selector, kind),
    }
}
