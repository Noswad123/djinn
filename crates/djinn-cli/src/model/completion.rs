use std::io::{self, IsTerminal};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use djinn_agent::{
    tools_with_policies_file_history_and_gate, AgentProgressEvent, AgentRuntime, ModelClient,
    ModelMessage, ModelRequest, PermissionGate,
};
use djinn_memory::{
    AgentSessionId, AgentSessionStore, JsonlAgentSessionStore, JsonlFileHistoryStore,
};

use crate::auth::execution::ResolvedNativeModel;
use crate::model::resolution::is_copilot_model;
use crate::permission::gate::TerminalPermissionGate;
use crate::policy::resolution::{
    resolve_agent_permission_policy, resolve_agent_read_access_policy,
};

pub(crate) fn complete_openai_messages_with_progress<F>(
    store: &JsonlAgentSessionStore,
    id: &AgentSessionId,
    messages: Vec<ModelMessage>,
    model: ResolvedNativeModel,
    api_key: Option<String>,
    base_url: Option<String>,
    max_tool_rounds: usize,
    profile: &str,
    allowed_tools: Vec<String>,
    interactive_permissions: bool,
    on_progress: F,
) -> Result<djinn_agent::ModelResponse>
where
    F: FnMut(AgentProgressEvent) -> Result<()>,
{
    let ResolvedNativeModel { model, client } = model;
    if client.is_none() && is_copilot_model(&model) {
        let client = crate::auth::execution::live_copilot_client(api_key, base_url)?;
        return complete_messages_with_client(
            store,
            id,
            messages,
            model,
            max_tool_rounds,
            profile,
            allowed_tools,
            interactive_permissions,
            client,
            on_progress,
        );
    }

    // Implicit defaults must use the client whose account selected the model.
    let client = match client {
        Some(client) => client,
        None => resolve_openai_client(api_key, base_url)?,
    };
    complete_messages_with_client(
        store,
        id,
        messages,
        model,
        max_tool_rounds,
        profile,
        allowed_tools,
        interactive_permissions,
        client,
        on_progress,
    )
}

fn complete_messages_with_client<M, F>(
    store: &JsonlAgentSessionStore,
    id: &AgentSessionId,
    messages: Vec<ModelMessage>,
    model: String,
    max_tool_rounds: usize,
    profile: &str,
    allowed_tools: Vec<String>,
    interactive_permissions: bool,
    client: M,
    mut on_progress: F,
) -> Result<djinn_agent::ModelResponse>
where
    M: ModelClient + 'static,
    F: FnMut(AgentProgressEvent) -> Result<()>,
{
    let workspace = store.load_session(id)?.meta.workspace;
    let read_access = resolve_agent_read_access_policy(profile, Path::new(&workspace))?;
    let permissions = resolve_agent_permission_policy(profile, Path::new(&workspace))?;
    let file_history = Arc::new(JsonlFileHistoryStore::default_in(
        &djinn_core::default_data_dir(),
    ));
    let permission_gate: Option<Arc<dyn PermissionGate>> = if interactive_permissions
        && io::stdin().is_terminal()
        && (io::stdout().is_terminal() || io::stderr().is_terminal())
    {
        Some(Arc::new(TerminalPermissionGate::new()))
    } else {
        None
    };
    let mut registry = tools_with_policies_file_history_and_gate(
        workspace.clone(),
        read_access,
        permissions,
        Some(file_history),
        permission_gate,
    )?;
    registry.retain_names(&allowed_tools)?;
    let runtime = AgentRuntime::new(client, store.clone(), registry);
    let tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .with_context(|| "creating Tokio runtime for agent request")?;
    tokio.block_on(runtime.complete_with_tools_and_progress(
        id,
        ModelRequest {
            model,
            messages,
            tools: Vec::new(),
        },
        max_tool_rounds,
        |event| on_progress(event),
    ))
}

pub(crate) fn resolve_openai_client(
    api_key: Option<String>,
    base_url: Option<String>,
) -> Result<crate::auth::execution::LiveOpenAiClient> {
    crate::auth::execution::live_openai_client(api_key, base_url)
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_dispatch_source_keeps_bound_clients_and_string_only_json() {
        let completion = include_str!("completion.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        assert!(completion.contains("model: ResolvedNativeModel"));
        assert!(completion.contains("client.is_none() && is_copilot_model(&model)"));
        assert!(completion.contains(
            "Some(client) => client,\n        None => resolve_openai_client(api_key, base_url)?"
        ));

        let promotion = include_str!("../promotion/generation.rs");
        assert!(promotion.contains("model: ResolvedNativeModel"));
        assert!(promotion.contains(
            "if let Some(client) = client {\n        Box::new(client)\n    } else if is_copilot_model(&model)"
        ));
        assert!(promotion.contains("model: Some(model.model)"));

        let ask = include_str!("../commands/agent_ask.rs");
        assert_eq!(ask.matches("\"model\": model.model.clone()").count(), 2);
        assert!(!ask.contains("\"model\": model,"));
    }
}
