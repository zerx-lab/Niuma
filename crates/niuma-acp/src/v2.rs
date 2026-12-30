//! Protocol v2: the prompt's answer only says it was accepted and a turn ends
//! with `state_update: idle`; everything else is an upsert by id, where an
//! omitted field stays, `null` clears and a value replaces.

use std::sync::Arc;

use agent_client_protocol::{
    self as acp,
    schema::MaybeUndefined,
    v2::{self, schema},
};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde::Deserialize as _;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::agent::{
    AgentInfo, Cost, Cx, Error, Handshake, PermissionKind, PermissionOption, PermissionTool, Piece,
    PlanItem, Process, SessionState, Shared, StopReason, Text, ToolKind, ToolStatus, Transport,
    Update, ask, auth_methods, config_choices, hold, locations, other_request, wire_name,
};

pub(crate) async fn serve(
    transport: Transport,
    shared: Arc<Shared>,
    process: Arc<Process>,
    ready: oneshot::Sender<Cx>,
) -> Result<(), acp::Error> {
    let asked = shared.clone();
    acp::Client
        .v2()
        .name("niuma")
        .on_receive_request(
            async move |request: acp::UntypedMessage,
                        responder: v2::Responder<Value>,
                        _: v2::ConnectionTo<acp::Agent>| {
                on_request(&asked, request, responder);
                Ok(())
            },
            acp::on_receive_request!(),
        )
        .on_receive_notification(
            async move |notification: acp::UntypedMessage, _: v2::ConnectionTo<acp::Agent>| {
                on_notification(&shared, notification);
                Ok(())
            },
            acp::on_receive_notification!(),
        )
        .connect_with(
            transport,
            move |cx: v2::ConnectionTo<acp::Agent>| async move {
                hold(cx.into_raw(), &process, ready).await;
                Ok(())
            },
        )
        .await
}

pub(crate) fn initialize_params() -> Value {
    json!({
        "protocolVersion": 2,
        "info": { "name": "niuma", "version": env!("CARGO_PKG_VERSION") },
        "capabilities": {},
    })
}

pub(crate) fn handshake(response: &Value) -> Handshake {
    let session = &response["capabilities"]["session"];
    let agent = &response["info"];
    // The session capability carries the baseline methods, resume with replay
    // and close among them.
    let sessions = session.is_object();
    Handshake {
        info: AgentInfo {
            name: agent["name"].as_str().unwrap_or_default().to_owned(),
            version: agent["version"].as_str().unwrap_or_default().to_owned(),
            protocol: 2,
            auth_methods: auth_methods(&response["authMethods"]),
            can_resume: sessions,
            can_load: sessions,
            mcp_http: session["mcp"]["http"].is_object(),
            images: session["prompt"]["image"].is_object(),
        },
        closes: sessions,
        models: None,
    }
}

/// The prompt's answer: the runtime took it, or never will.
pub(crate) fn prompted(state: &mut SessionState, answer: Result<Value, Error>) {
    let Some(turn) = &mut state.turn else {
        return;
    };
    match answer {
        Ok(_) => turn.inserted = true,
        Err(error) => {
            let result = match error {
                // A cancel drops a prompt that was not taken yet.
                Error::Protocol(_) if turn.cancelled => Ok(StopReason::Cancelled),
                error => Err(error),
            };
            state.end_turn(result);
        }
    }
}

fn on_request(shared: &Arc<Shared>, request: acp::UntypedMessage, responder: v2::Responder<Value>) {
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
    let title = request.title;
    let tool = shared.session(&session, |state| match request.subject {
        Some(schema::RequestPermissionSubject::ToolCall(subject)) => {
            let id = patch_tool(state, subject.tool_call);
            state.emit_tool(&id);
            PermissionTool {
                title,
                ..state.permission_tool(&id)
            }
        }
        Some(schema::RequestPermissionSubject::Command(subject)) => PermissionTool {
            title,
            kind: ToolKind::Execute,
            raw_input: subject
                .tool_call_id
                .and_then(|id| state.tools.get(&*id.0))
                .and_then(|tool| tool.raw_input.clone()),
            command: Some(subject.command),
        },
        _ => PermissionTool {
            title,
            kind: ToolKind::Other,
            raw_input: None,
            command: None,
        },
    });
    ask(shared, session, tool, options, responder);
}

fn on_notification(shared: &Shared, notification: acp::UntypedMessage) {
    let (method, params) = notification.into_parts();
    if method != "session/update" {
        return;
    }
    match schema::UpdateSessionNotification::deserialize(&params) {
        Ok(notification) => shared.session(&notification.session_id.0, |state| {
            on_update(shared, state, notification.update);
        }),
        Err(error) => {
            tracing::debug!(%error, "an update was not understood");
            if let Some(session) = params["sessionId"].as_str() {
                shared.session(session, |state| state.emit(Update::Other));
            }
        }
    }
}

fn on_update(shared: &Shared, state: &mut SessionState, update: schema::SessionUpdate) {
    use schema::SessionUpdate as On;
    match update {
        On::UserMessageChunk(_) | On::UserMessage(_) => {
            if let Some(turn) = &mut state.turn {
                turn.inserted = true;
            }
            state.emit(Update::Other);
        }
        On::AgentMessageChunk(chunk) => {
            let id = chunk.message_id.0.to_string();
            state.text(false, id, Text::Delta(block_text(chunk.content)));
        }
        On::AgentThoughtChunk(chunk) => {
            let id = chunk.message_id.0.to_string();
            state.text(true, id, Text::Delta(block_text(chunk.content)));
        }
        On::AgentMessage(message) => {
            let id = message.message_id.0.to_string();
            replace_text(state, false, id, message.content);
        }
        On::AgentThought(thought) => {
            let id = thought.message_id.0.to_string();
            replace_text(state, true, id, thought.content);
        }
        On::StateUpdate(schema::StateUpdate::Idle(idle)) => {
            state.running = false;
            let reason = serde_json::to_value(idle.stop_reason).unwrap_or_default();
            end_of_work(shared, state, &reason);
        }
        // Running, waiting for the user, unknown and states to come: none of
        // them is idle.
        On::StateUpdate(_) => {
            state.running = true;
            if let Some(turn) = &mut state.turn {
                turn.active = true;
            }
        }
        On::ToolCallUpdate(update) => {
            let id = patch_tool(state, update);
            state.emit_tool(&id);
        }
        On::ToolCallContentChunk(chunk) => {
            let id = chunk.tool_call_id.0.to_string();
            let tool = state.tools.entry(id.clone()).or_default();
            tool.content.extend(piece(chunk.content));
            state.emit_tool(&id);
        }
        On::TerminalUpdate(update) => {
            let id = update.terminal_id.0.to_string();
            let terminal = state.terminals.entry(id.clone()).or_default();
            patch(&mut terminal.command, update.command);
            patch(
                &mut terminal.output,
                update.output.map_value(|output| decode(&output.data)),
            );
            terminal.trim();
            state.emit_terminal(&id);
        }
        On::TerminalOutputChunk(chunk) => {
            let id = chunk.terminal_id.0.to_string();
            let terminal = state.terminals.entry(id.clone()).or_default();
            terminal.output.extend(decode(&chunk.data));
            terminal.trim();
            state.emit_terminal(&id);
        }
        On::PlanUpdate(update) => match update.plan {
            schema::PlanUpdateContent::Items(plan) => {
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
            _ => state.emit(Update::Other),
        },
        On::PlanRemoved(_) => state.emit(Update::Plan(Vec::new())),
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
        On::UsageUpdate(usage) => {
            usage.used.update_to(&mut state.usage.used);
            usage.size.update_to(&mut state.usage.size);
            usage
                .cost
                .map_value(|cost| Cost {
                    amount: cost.amount,
                    currency: cost.currency,
                })
                .update_to(&mut state.usage.cost);
            state.emit(Update::Usage {
                used: state.usage.used.unwrap_or_default(),
                size: state.usage.size.unwrap_or_default(),
                cost: state.usage.cost.clone(),
            });
        }
        On::Notice(notice) => state.emit(Update::Notice(match notice.description {
            Some(description) => format!("{}: {description}", notice.title),
            None => notice.title,
        })),
        _ => state.emit(Update::Other),
    }
}

/// Foreground work went idle. It ends the turn when the turn's own work was
/// seen: an idle snapshot repeats, and work under way before the prompt ends
/// on its own.
fn end_of_work(shared: &Shared, state: &mut SessionState, reason: &Value) {
    let Some(turn) = &mut state.turn else {
        return;
    };
    if !turn.cancelled {
        if !turn.active {
            return;
        }
        if turn.inherited && !turn.inserted {
            turn.inherited = false;
            turn.active = false;
            return;
        }
    }
    let name = reason["stopReason"].as_str().unwrap_or("end_turn");
    let error = &reason["error"];
    let result = match error["code"].as_i64() {
        Some(code @ -32000) if name == "error" => Err(shared.refused(
            code,
            error["message"].as_str().unwrap_or_default(),
            error.get("data"),
        )),
        _ => Ok(StopReason::from_wire(name, error["message"].as_str())),
    };
    state.end_turn(result);
}

fn replace_text(
    state: &mut SessionState,
    thought: bool,
    id: String,
    content: MaybeUndefined<Vec<schema::ContentBlock>>,
) {
    let text = match content {
        MaybeUndefined::Undefined => return,
        MaybeUndefined::Null => String::new(),
        MaybeUndefined::Value(blocks) => blocks.into_iter().map(block_text).collect(),
    };
    state.text(thought, id, Text::Replace(text));
}

fn patch<T: Default>(slot: &mut T, value: MaybeUndefined<T>) {
    match value {
        MaybeUndefined::Undefined => {}
        MaybeUndefined::Null => *slot = T::default(),
        MaybeUndefined::Value(value) => *slot = value,
    }
}

/// Merges a tool call's upsert into what is known of it and returns its id.
fn patch_tool(state: &mut SessionState, update: schema::ToolCallUpdate) -> String {
    let id = update.tool_call_id.0.to_string();
    let tool = state.tools.entry(id.clone()).or_default();
    patch(&mut tool.name, update.name);
    patch(&mut tool.title, update.title);
    patch(
        &mut tool.kind,
        update
            .kind
            .map_value(|kind| ToolKind::from_wire(&wire_name(&kind))),
    );
    patch(
        &mut tool.status,
        update
            .status
            .map_value(|status| ToolStatus::from_wire(&wire_name(&status))),
    );
    patch(
        &mut tool.content,
        update
            .content
            .map_value(|content| content.into_iter().filter_map(piece).collect()),
    );
    patch(
        &mut tool.locations,
        update.locations.map_value(|list| locations(&list)),
    );
    update.raw_input.update_to(&mut tool.raw_input);
    update.raw_output.update_to(&mut tool.raw_output);
    id
}

fn piece(content: schema::ToolCallContent) -> Option<Piece> {
    match content {
        schema::ToolCallContent::Content(content) => Some(Piece::Text(block_text(content.content))),
        schema::ToolCallContent::Diff(diff) => Some(Piece::Text(match diff.patch {
            Some(patch) => patch.text,
            // No patch text: at least say what happened to which file.
            None => diff
                .changes
                .iter()
                .filter_map(|change| {
                    let change = serde_json::to_value(change).ok()?;
                    Some(format!(
                        "{} {}\n",
                        change["operation"].as_str()?,
                        change["path"].as_str()?
                    ))
                })
                .collect(),
        })),
        schema::ToolCallContent::Terminal(terminal) => {
            Some(Piece::Terminal(terminal.terminal_id.0.to_string()))
        }
        _ => None,
    }
}

fn decode(data: &str) -> Vec<u8> {
    BASE64_STANDARD.decode(data).unwrap_or_default()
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
