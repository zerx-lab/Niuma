//! Protocol v1: the prompt's answer ends the turn, tool calls are reported
//! whole and then patched, and modes and models predate config options.

use std::sync::Arc;

use agent_client_protocol::{
    self as acp,
    v1::{self, schema},
};
use serde::Deserialize as _;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::agent::{
    AgentInfo, Cost, Cx, Error, Handshake, PermissionKind, PermissionOption, Piece, PlanItem,
    Process, SessionState, Shared, StopReason, ToolKind, ToolStatus, Transport, Update, ask,
    auth_methods, config_choices, hold, line_diff, locations, other_request, wire_name,
};

pub(crate) async fn serve(
    transport: Transport,
    shared: Arc<Shared>,
    process: Arc<Process>,
    ready: oneshot::Sender<Cx>,
) -> Result<(), acp::Error> {
    let asked = shared.clone();
    acp::Client
        .v1()
        .name("niuma")
        .on_receive_request(
            async move |request: acp::UntypedMessage,
                        responder: v1::Responder<Value>,
                        _: v1::ConnectionTo<acp::Agent>| {
                on_request(&asked, request, responder);
                Ok(())
            },
            acp::on_receive_request!(),
        )
        .on_receive_notification(
            async move |notification: acp::UntypedMessage, _: v1::ConnectionTo<acp::Agent>| {
                on_notification(&shared, notification);
                Ok(())
            },
            acp::on_receive_notification!(),
        )
        .connect_with(
            transport,
            move |cx: v1::ConnectionTo<acp::Agent>| async move {
                hold(cx.into_raw(), &process, ready).await;
                Ok(())
            },
        )
        .await
}

pub(crate) fn initialize_params() -> Value {
    json!({
        "protocolVersion": 1,
        "clientCapabilities": {
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
        },
        "clientInfo": { "name": "niuma", "version": env!("CARGO_PKG_VERSION") },
    })
}

pub(crate) fn handshake(response: &Value) -> Handshake {
    let capabilities = &response["agentCapabilities"];
    let session = &capabilities["sessionCapabilities"];
    let agent = &response["agentInfo"];
    Handshake {
        info: AgentInfo {
            name: agent["name"].as_str().unwrap_or_default().to_owned(),
            version: agent["version"].as_str().unwrap_or_default().to_owned(),
            protocol: 1,
            auth_methods: auth_methods(&response["authMethods"]),
            can_resume: session["resume"].is_object(),
            can_load: capabilities["loadSession"] == true,
            mcp_http: capabilities["mcpCapabilities"]["http"] == true,
            images: capabilities["promptCapabilities"]["image"] == true,
        },
        closes: session["close"].is_object(),
        // Grok names its models here instead of on each session.
        models: response["_meta"].get("modelState").cloned(),
    }
}

/// The prompt's answer. The updates sent before it were dispatched before it
/// was routed, so they are already queued ahead of the end.
pub(crate) fn prompted(state: &mut SessionState, answer: Result<Value, Error>) {
    let cancelled = state.turn.as_ref().is_some_and(|turn| turn.cancelled);
    let result = match answer {
        Ok(response) => Ok(StopReason::from_wire(
            response["stopReason"].as_str().unwrap_or("end_turn"),
            None,
        )),
        // Some runtimes let the aborted work surface as an error.
        Err(Error::Protocol(_)) if cancelled => Ok(StopReason::Cancelled),
        Err(error) => Err(error),
    };
    state.end_turn(result);
}

fn on_request(shared: &Arc<Shared>, request: acp::UntypedMessage, responder: v1::Responder<Value>) {
    let (method, params) = request.into_parts();
    if method != "session/request_permission" {
        return other_request(&method, responder);
    }
    let request: schema::RequestPermissionRequest = match serde_json::from_value(params) {
        Ok(request) => request,
        Err(error) => {
            let error = acp::Error::invalid_params().data(Value::String(error.to_string()));
            if let Err(error) = responder.respond_with_error(error) {
                tracing::debug!(%error, "an answer was not sent");
            }
            return;
        }
    };
    let session = request.session_id.0.to_string();
    let options = request
        .options
        .into_iter()
        .map(|option| PermissionOption {
            id: option.option_id.0.to_string(),
            kind: PermissionKind::from_wire(&wire_name(&option.kind)),
            name: option.name,
        })
        .collect();
    let tool = shared.session(&session, |state| {
        let id = patch_tool(state, request.tool_call);
        state.emit_tool(&id);
        state.permission_tool(&id)
    });
    ask(shared, session, tool, options, responder);
}

fn on_notification(shared: &Shared, notification: acp::UntypedMessage) {
    let (method, params) = notification.into_parts();
    if method != "session/update" {
        return;
    }
    match schema::SessionNotification::deserialize(&params) {
        Ok(notification) => shared.session(&notification.session_id.0, |state| {
            on_update(state, notification.update);
        }),
        // A kind of update this client does not know.
        Err(error) => {
            tracing::debug!(%error, "an update was not understood");
            if let Some(session) = params["sessionId"].as_str() {
                shared.session(session, |state| state.emit(Update::Other));
            }
        }
    }
}

fn on_update(state: &mut SessionState, update: schema::SessionUpdate) {
    use schema::SessionUpdate as On;
    match update {
        On::AgentMessageChunk(chunk) => {
            let id = chunk.message_id.map(|id| id.0.to_string());
            state.chunk(false, id, block_text(chunk.content));
        }
        On::AgentThoughtChunk(chunk) => {
            let id = chunk.message_id.map(|id| id.0.to_string());
            state.chunk(true, id, block_text(chunk.content));
        }
        On::ToolCall(call) => {
            let id = call.tool_call_id.0.to_string();
            let tool = state.tools.entry(id.clone()).or_default();
            tool.title = call.title;
            tool.kind = ToolKind::from_wire(&wire_name(&call.kind));
            tool.status = ToolStatus::from_wire(&wire_name(&call.status));
            tool.content = pieces(call.content);
            tool.locations = locations(&call.locations);
            tool.raw_input = call.raw_input;
            tool.raw_output = call.raw_output;
            state.emit_tool(&id);
        }
        On::ToolCallUpdate(update) => {
            let id = patch_tool(state, update);
            state.emit_tool(&id);
        }
        On::Plan(plan) => {
            state.chunks.close();
            let items = plan
                .entries
                .into_iter()
                .map(|entry| {
                    PlanItem::from_wire(
                        entry.content,
                        &wire_name(&entry.priority),
                        &wire_name(&entry.status),
                    )
                })
                .collect();
            state.emit(Update::Plan(items));
        }
        On::CurrentModeUpdate(mode) => state.set_mode(&mode.current_mode_id.0),
        On::ConfigOptionUpdate(config) => {
            let list = serde_json::to_value(&config.config_options).unwrap_or_default();
            state.set_config(config_choices(&list));
            let options = state.options();
            state.emit(Update::Options(options));
        }
        On::SessionInfoUpdate(info) => {
            if let Some(title) = info.title.take() {
                state.emit(Update::Title(title));
            }
        }
        On::UsageUpdate(usage) => state.emit(Update::Usage {
            used: usage.used,
            size: usage.size,
            cost: usage.cost.map(|cost| Cost {
                amount: cost.amount,
                currency: cost.currency,
            }),
        }),
        On::Notice(notice) => state.emit(Update::Notice(match notice.description {
            Some(description) => format!("{}: {description}", notice.title),
            None => notice.title,
        })),
        _ => {
            state.chunks.close();
            state.emit(Update::Other);
        }
    }
}

/// Merges a tool call's patch into what is known of it and returns its id.
fn patch_tool(state: &mut SessionState, update: schema::ToolCallUpdate) -> String {
    let id = update.tool_call_id.0.to_string();
    let fields = update.fields;
    let tool = state.tools.entry(id.clone()).or_default();
    if let Some(title) = fields.title {
        tool.title = title;
    }
    if let Some(kind) = fields.kind {
        tool.kind = ToolKind::from_wire(&wire_name(&kind));
    }
    if let Some(status) = fields.status {
        tool.status = ToolStatus::from_wire(&wire_name(&status));
    }
    if let Some(content) = fields.content {
        tool.content = pieces(content);
    }
    if let Some(list) = fields.locations {
        tool.locations = locations(&list);
    }
    if fields.raw_input.is_some() {
        tool.raw_input = fields.raw_input;
    }
    if fields.raw_output.is_some() {
        tool.raw_output = fields.raw_output;
    }
    id
}

fn pieces(content: Vec<schema::ToolCallContent>) -> Vec<Piece> {
    content
        .into_iter()
        .filter_map(|item| match item {
            schema::ToolCallContent::Content(content) => {
                Some(Piece::Text(block_text(content.content)))
            }
            schema::ToolCallContent::Diff(diff) => Some(Piece::Text(line_diff(
                &diff.path.to_string_lossy(),
                diff.old_text.as_deref(),
                &diff.new_text,
            ))),
            schema::ToolCallContent::Terminal(terminal) => {
                Some(Piece::Terminal(terminal.terminal_id.0.to_string()))
            }
            _ => None,
        })
        .collect()
}

fn block_text(block: schema::ContentBlock) -> String {
    match block {
        schema::ContentBlock::Text(text) => text.text,
        schema::ContentBlock::ResourceLink(link) => link.uri,
        schema::ContentBlock::Resource(resource) => match resource.resource {
            schema::EmbeddedResourceResource::TextResourceContents(contents) => contents.text,
            _ => String::new(),
        },
        _ => String::new(),
    }
}
