//! One explicit OpenAI-compatible chat-completion mode, no ambient auth/config.
use super::{
    codec, dto,
    runtime::{Action, Driver},
    Error, Result,
};
use serde_json::{json, Value};
use std::net::IpAddr;
use std::path::Path;
use std::time::{Duration, Instant};

pub const MODE: &str = "openai-compatible-chat.v1";
pub struct Provider {
    document: Value,
    raw: String,
}
impl Provider {
    pub fn read(path: &Path, request: &Value) -> Result<Self> {
        let bytes = super::cli::read_document(path, true)?;
        Self::parse(&bytes, &request["payload"]["provider"])
    }
    pub fn parse(bytes: &[u8], binding: &Value) -> Result<Self> {
        let v = codec::parse(bytes)?;
        dto::object(
            &v,
            &[
                "schema",
                "mode",
                "provider_id",
                "model_id",
                "credential_id",
                "endpoint",
                "bearer_token",
                "allow_loopback_http",
            ],
        )?;
        dto::check(v["schema"] == "djinn.worker-provider.v1" && v["mode"] == MODE)?;
        for k in ["provider_id", "model_id", "credential_id"] {
            dto::id(&v[k])?;
        }
        dto::provider(binding)?;
        if binding["provider_id"] != v["provider_id"]
            || binding["model_id"] != v["model_id"]
            || binding["credential_ref"].is_null()
            || binding["credential_ref"]["id"] != v["credential_id"]
            || binding["credential_ref"]["sha256"] != codec::sha(bytes)
        {
            return Err(Error::Invalid("provider_binding_mismatch"));
        }
        let endpoint = dto::text(&v["endpoint"])?;
        if endpoint.len() > 2048 {
            return Err(Error::Invalid("provider_endpoint"));
        }
        let url = reqwest::Url::parse(endpoint).map_err(|_| Error::Invalid("provider_endpoint"))?;
        dto::check(v["allow_loopback_http"].is_boolean())?;
        let loopback = url
            .host_str()
            .and_then(|h| h.trim_matches(['[', ']']).parse::<IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.host_str().is_none()
            || !(url.scheme() == "https"
                || (url.scheme() == "http" && loopback && v["allow_loopback_http"] == true))
        {
            return Err(Error::Invalid("provider_endpoint"));
        }
        let token = dto::text(&v["bearer_token"])?;
        if token.len() < 8
            || token.len() > 4096
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
        {
            return Err(Error::Invalid("provider_credential"));
        }
        Ok(Self {
            document: v,
            raw: std::str::from_utf8(bytes)
                .map_err(|_| Error::Invalid("provider_json"))?
                .into(),
        })
    }
    pub fn into_driver(self, deadline: Instant) -> Result<OpenAiDriver> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| Error::Unknown("provider_runtime"))?;
        Ok(OpenAiDriver {
            provider: self,
            runtime: Some(rt),
            pending: None,
            messages: Vec::new(),
            tools: Vec::new(),
            awaiting_tool: None,
            deadline,
        })
    }
    pub fn source_utf8(&self) -> &str {
        &self.raw
    }
    fn guard(&self, v: &Value) -> Result<()> {
        let bytes = codec::canonical(v);
        if bytes
            .windows(
                self.document["bearer_token"]
                    .as_str()
                    .expect("validated")
                    .len(),
            )
            .any(|w| {
                w == self.document["bearer_token"]
                    .as_str()
                    .expect("validated")
                    .as_bytes()
            })
        {
            return Err(Error::Invalid("provider_secret_echo"));
        }
        Ok(())
    }
}
type Pending = tokio::task::JoinHandle<std::result::Result<Vec<u8>, &'static str>>;
pub struct OpenAiDriver {
    provider: Provider,
    runtime: Option<tokio::runtime::Runtime>,
    pending: Option<Pending>,
    messages: Vec<Value>,
    tools: Vec<Value>,
    awaiting_tool: Option<String>,
    deadline: Instant,
}
impl OpenAiDriver {
    fn response(&mut self, bytes: &[u8]) -> Result<Action> {
        let v =
            codec::parse_bounded(bytes, 8 << 20).map_err(|_| Error::Invalid("provider_json"))?;
        self.provider.guard(&v)?;
        let choices =
            dto::array(&v["choices"]).map_err(|_| Error::Invalid("provider_response_shape"))?;
        if choices.len() != 1 {
            return Err(Error::Invalid("provider_response_shape"));
        }
        let choice = &choices[0];
        let m = &choice["message"];
        let obj = m
            .as_object()
            .ok_or(Error::Invalid("provider_response_shape"))?;
        if obj
            .keys()
            .any(|k| !["role", "content", "tool_calls", "refusal"].contains(&k.as_str()))
            || m["role"] != "assistant"
            || !m["refusal"].is_null()
        {
            return Err(Error::Invalid("provider_response_shape"));
        }
        if !m["tool_calls"].is_null() && !dto::array(&m["tool_calls"])?.is_empty() {
            let calls = dto::array(&m["tool_calls"])?;
            // Refuse the WHOLE multi-tool response. Do not execute its first call.
            if calls.len() != 1
                || choice["finish_reason"] != "tool_calls"
                || !(m["content"].is_null() || m["content"] == "")
            {
                return Err(Error::Invalid("provider_parallel_tools_unsupported"));
            }
            let call = &calls[0];
            dto::object(call, &["id", "type", "function"])?;
            dto::id(&call["id"])?;
            dto::check(call["type"] == "function")?;
            let f = &call["function"];
            dto::object(f, &["name", "arguments"])?;
            let name = dto::text(&f["name"])?;
            if !self.tools.iter().any(|t| t["function"]["name"] == name) {
                return Err(Error::Invalid("tool_denied"));
            }
            // Keep the provider's string until the v1 strict codec has rejected
            // duplicates, floats, unsafe integers, aliases and trailing data.
            let arguments = codec::parse(dto::text(&f["arguments"])?.as_bytes())
                .map_err(|_| Error::Invalid("provider_tool_arguments"))?;
            self.provider.guard(&arguments)?;
            self.awaiting_tool = Some(dto::text(&call["id"])?.into());
            self.messages.push(m.clone());
            Ok(Action::Tool {
                name: name.into(),
                arguments,
            })
        } else {
            if choice["finish_reason"] != "stop" {
                return Err(Error::Invalid("provider_incomplete"));
            }
            let text = dto::text(&m["content"])?;
            if text.len() > 1048576 {
                return Err(Error::Invalid("result_limit"));
            }
            Ok(Action::Complete(json!({"utf8":text})))
        }
    }
}
impl Driver for OpenAiDriver {
    fn start(&mut self, p: &Value) -> Result<Option<String>> {
        self.provider.guard(&json!({"context":p["context_utf8"]}))?;
        self.messages = vec![
            json!({"role":"system","content":"Use only the provided tools and selected file manifest. Return a cited finding; never claim controller acceptance or grants."}),
            json!({"role":"user","content":format!("{}\nSelected input manifest: {}",dto::text(&p["context_utf8"])?,String::from_utf8(codec::canonical(&p["inputs"])).map_err(|_|Error::Invalid("inputs_utf8"))?)}),
        ];
        for t in dto::array(&p["policy"]["tools"])? {
            let name = dto::text(t)?;
            let parameters = if name == "read_file" {
                json!({"type":"object","properties":{"root_index":{"type":"integer","minimum":0},"path":{"type":"string"}},"required":["root_index","path"],"additionalProperties":false})
            } else {
                json!({"type":"object","properties":{"literal":{"type":"string"}},"required":["literal"],"additionalProperties":false})
            };
            self.tools.push(json!({"type":"function","function":{"name":name,"description":"Read only explicitly selected manifest inputs.","parameters":parameters}}));
        }
        Ok(None)
    }
    fn poll(&mut self, previous: Option<&Value>) -> Result<Action> {
        if Instant::now() >= self.deadline {
            return Err(Error::Invalid("deadline"));
        }
        if self.pending.is_none() {
            if let Some(id) = self.awaiting_tool.take() {
                let output = previous.ok_or(Error::Invalid("tool_output_missing"))?;
                self.provider.guard(output)?;
                self.messages.push(json!({"role":"tool","tool_call_id":id,"content":String::from_utf8(codec::canonical(output)).map_err(|_|Error::Invalid("tool_output_utf8"))?}));
            }
            let mut request = json!({"model":self.provider.document["model_id"],"messages":self.messages,"stream":false,"n":1});
            if !self.tools.is_empty() {
                request["tools"] = self.tools.clone().into();
                request["parallel_tool_calls"] = false.into();
            }
            let body = codec::canonical(&request);
            if body.len() > 2 << 20 {
                return Err(Error::Invalid("provider_request_limit"));
            }
            self.provider.guard(&request)?;
            let endpoint = dto::text(&self.provider.document["endpoint"])?.to_owned();
            let token = dto::text(&self.provider.document["bearer_token"])?.to_owned();
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            self.pending = Some(
                self.runtime
                    .as_ref()
                    .ok_or(Error::Unknown("provider_runtime"))?
                    .spawn(async move {
                        djinn_agent::worker_capsule_http_once(
                            &endpoint,
                            &token,
                            body,
                            tokio::time::Instant::now() + remaining,
                        )
                        .await
                    }),
            );
        }
        let rt = self
            .runtime
            .as_ref()
            .ok_or(Error::Unknown("provider_runtime"))?;
        rt.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        if !self.pending.as_ref().expect("pending").is_finished() {
            return Ok(Action::Pending);
        }
        let result = rt
            .block_on(self.pending.take().expect("pending"))
            .map_err(|_| Error::Invalid("provider_transport"))?
            .map_err(Error::Invalid)?;
        self.response(&result)
    }
    fn guard_output(&self, v: &Value) -> Result<()> {
        self.provider.guard(v)
    }
    fn stop_and_join(&mut self) -> Result<()> {
        if let Some(task) = self.pending.take() {
            task.abort();
            if let Some(rt) = &self.runtime {
                let _ = rt.block_on(task);
            }
        }
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_timeout(Duration::from_millis(100));
        }
        Ok(())
    }
}
