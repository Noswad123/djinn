//! The capsule's own loop, shared by the isolated production child and controlled
//! tests. Only the owning supervisor can publish proof, after the child is reaped.
use super::{
    authority::{Authority, Owner},
    codec, dto,
    tools::{Registry, Sources},
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub enum Action {
    Pending,
    Tool { name: String, arguments: Value },
    Complete(Value),
}
pub trait Driver {
    fn start(&mut self, payload: &Value) -> Result<Option<String>>;
    fn poll(&mut self, previous_tool: Option<&Value>) -> Result<Action>;
    fn guard_output(&self, _: &Value) -> Result<()> {
        Ok(())
    }
    /// Abort/join futures owned by the driver. The production supervisor also
    /// reaps the entire child process before proof, covering transport threads.
    fn stop_and_join(&mut self) -> Result<()>;
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopInput {
    pub payload: Value,
    pub sources: Sources,
    pub store: PathBuf,
    pub execution_id: Value,
}
pub struct Finished {
    pub result: Vec<u8>,
    pub transcript: Vec<u8>,
    pub events: u64,
    pub cause: String,
}
impl Finished {
    pub fn publish(&self, authority: &Authority, owner: &Owner) -> Result<()> {
        if self.cause == "deadline" {
            authority.terminate_without_seal(owner, "deadline")
        } else {
            authority.finish(
                owner,
                &self.result,
                &self.transcript,
                self.events,
                &self.cause,
            )
        }
    }
}
struct Transcript {
    bytes: Vec<u8>,
    events: u64,
}
impl Transcript {
    fn event(&mut self, kind: &str, data: Value) -> Result<()> {
        let mut bytes = codec::canonical(&json!({"event":self.events+1,"type":kind,"data":data}));
        bytes.push(b'\n');
        if self.bytes.len() + bytes.len() > 8388608 {
            return Err(Error::Invalid("transcript_limit"));
        }
        self.events += 1;
        self.bytes.extend(bytes);
        Ok(())
    }
}
pub fn run_loop(
    input: LoopInput,
    driver: &mut dyn Driver,
    budget: Duration,
    mut cancelled: impl FnMut() -> Result<bool>,
    mut started: impl FnMut(Option<String>) -> Result<()>,
) -> Result<Finished> {
    let deadline = Instant::now() + budget.min(Duration::from_secs(60));
    let mut registry = Registry::new(input.payload.clone(), input.sources, input.store, deadline)?;
    let mut transcript = Transcript {
        bytes: Vec::new(),
        events: 0,
    };
    transcript.event("start", json!({"execution_id":input.execution_id}))?;
    let work = (|| {
        if cancelled()? {
            return Ok(("cancelled", Vec::new()));
        }
        let binding = driver.start(&input.payload)?;
        started(binding)?;
        let mut previous = None;
        loop {
            if Instant::now() >= deadline {
                return Err(Error::Invalid("deadline"));
            }
            if cancelled()? {
                return Ok(("cancelled", Vec::new()));
            }
            match driver.poll(previous.as_ref())? {
                Action::Pending => std::thread::sleep(Duration::from_millis(2)),
                Action::Tool { name, arguments } => {
                    if codec::canonical(&arguments).len() > codec::MAX_REQUEST {
                        return Err(Error::Invalid("tool_request_limit"));
                    }
                    driver.guard_output(&arguments)?;
                    let output = registry.invoke(&name, &arguments)?;
                    driver.guard_output(&output)?;
                    transcript.event(
                        "tool",
                        json!({"name":name,"arguments":arguments,"output":output}),
                    )?;
                    previous = Some(output);
                }
                Action::Complete(v) => {
                    dto::object(&v, &["utf8"])?;
                    driver.guard_output(&v)?;
                    let bytes = dto::text(&v["utf8"])?.as_bytes().to_vec();
                    if bytes.len() > 1048576 {
                        return Err(Error::Invalid("result_limit"));
                    }
                    if Instant::now() >= deadline {
                        return Err(Error::Invalid("deadline"));
                    }
                    return Ok(("completed", bytes));
                }
            }
        }
    })();
    driver
        .stop_and_join()
        .map_err(|_| Error::Unknown("local_stop_unconfirmed"))?;
    let (cause, result) = match work {
        Ok(v) => v,
        Err(Error::Invalid("deadline")) => ("deadline", Vec::new()),
        Err(Error::Invalid(code)) => ("failed", format!("capsule failure: {code}\n").into_bytes()),
        Err(e) => return Err(e),
    };
    transcript.event("finish", json!({"terminal_cause":cause}))?;
    Ok(Finished {
        result,
        transcript: transcript.bytes,
        events: transcript.events,
        cause: cause.into(),
    })
}

// In-process harness only. Production uses the owned process supervisor, never
// this cooperative-only execution helper. Both exercise the exact same loop.
#[cfg(test)]
pub fn execute(
    path: &std::path::Path,
    caller: &Value,
    admission_ref: &Value,
    driver: &mut dyn Driver,
    consent: &dyn super::consent::Consent,
) -> Result<bool> {
    execute_budget(
        path,
        caller,
        admission_ref,
        driver,
        Duration::from_secs(60),
        consent,
    )
}
#[cfg(test)]
pub(super) fn execute_budget(
    path: &std::path::Path,
    caller: &Value,
    admission_ref: &Value,
    driver: &mut dyn Driver,
    budget: Duration,
    consent: &dyn super::consent::Consent,
) -> Result<bool> {
    let authority = Authority::read_only(path)?;
    let Some(claim) = authority.claim(caller, admission_ref, consent)? else {
        return Ok(false);
    };
    let a = claim.attempt;
    let input = LoopInput {
        payload: a
            .admission
            .as_ref()
            .ok_or(Error::Unknown("admission_missing"))?["payload"]
            .clone(),
        sources: a.sources.ok_or(Error::Unknown("sources_missing"))?,
        store: path.into(),
        execution_id: a.observation["execution_id"].clone(),
    };
    let finished = run_loop(
        input,
        driver,
        budget,
        || authority.cancelled(caller),
        |binding| authority.running(&claim.owner, binding),
    )?;
    finished.publish(&authority, &claim.owner)?;
    Ok(true)
}
