//! Tool preparation, bounded concurrency and durable result checkpoints.
use super::Service;
use crate::{
    core::{
        config::{Config, Model},
        images,
        mcp::Manager,
        registry,
        session::{Message, ToolCall, now},
        tools::{self, ToolOutput},
    },
    logging::{Level, log},
};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, stream::FuturesUnordered};
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

/// Upper bound on tool calls executing at the same time within one batch.
const MAX_PARALLEL_TOOLS: usize = 8;

/// Outcome of preparing one tool call, before any host side effect.
enum PreparedToolCall {
    /// Validated arguments, ready to execute.
    Ready(PreparedTool),
    /// Failed validation; recorded as an error result instead of running.
    Rejected(ToolOutput),
}

struct PreparedTool {
    cwd: PathBuf,
    name: String,
    args: Value,
    resolved_path: Option<PathBuf>,
    file_target: Option<PathBuf>,
    declaration: Option<Box<registry::Declaration>>,
    sandbox: Arc<crate::core::sandbox::Sandbox>,
    escalation: Option<String>,
}

fn is_file_tool(name: &str) -> bool {
    matches!(name, "read" | "write" | "edit")
}

fn is_file_write(name: &str) -> bool {
    matches!(name, "write" | "edit")
}

fn tool_calls_conflict(
    left: &(ToolCall, PreparedToolCall),
    right: &(ToolCall, PreparedToolCall),
) -> bool {
    let (PreparedToolCall::Ready(left), PreparedToolCall::Ready(right)) = (&left.1, &right.1)
    else {
        return false;
    };
    if is_file_tool(&left.name) && is_file_tool(&right.name) {
        if !is_file_write(&left.name) && !is_file_write(&right.name) {
            return false;
        }
        return matches!(
            (&left.file_target, &right.file_target),
            (Some(a), Some(b)) if crate::core::file_identity::same_destination(a, b)
        );
    }
    (is_file_tool(&left.name) && right.name == tools::SHELL_TOOL)
        || (left.name == tools::SHELL_TOOL && is_file_tool(&right.name))
}

impl Service {
    /// Execute one assistant message's tool calls.
    ///
    /// Arguments are validated serially before execution. Independent calls execute
    /// concurrently. One coordinator persists completed results before starting
    /// more calls, and drains in-flight operations safely if persistence fails.
    /// Message indices fix transcript order.
    pub(super) async fn execute_tools(
        &self,
        calls: Vec<ToolCall>,
        config: &Config,
        manager: &Arc<Manager>,
        cancel: &CancellationToken,
        model: &Model,
    ) -> Result<()> {
        let images = model.input.iter().any(|v| v == "image");
        let resize = model
            .input_limits
            .as_ref()
            .and_then(|limits| limits.images.as_ref())
            .and_then(|limits| limits.resize.as_ref())
            .cloned()
            .unwrap_or_default();
        let mut ids = HashSet::new();
        for call in &calls {
            ensure!(!call.id.is_empty(), "Tool call ID is empty");
            ensure!(ids.insert(&call.id), "Duplicate tool call ID: {}", call.id);
        }
        let mut prepared = Vec::with_capacity(calls.len());
        for call in calls {
            ensure!(!cancel.is_cancelled(), "Generation cancelled");
            let outcome = self.prepare_tool(&call, config, manager, cancel).await;
            prepared.push((call, outcome));
        }
        ensure!(!cancel.is_cancelled(), "Generation cancelled");
        let first_message = {
            let mut data = self.shared.data.lock().await;
            let active = data.as_mut().context("Agent unavailable")?;
            let first_message = active.session.messages.len();
            // Persist every tool intention before any side effect runs. Save failures
            // abort the turn, rather than becoming tool errors that could allow later
            // tools to run without durable records.
            for (call, _) in &prepared {
                active.session.messages.push(Message {
                    role: "tool".into(),
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    started_at: now(),
                    ..Message::default()
                });
            }
            active.session.select(&active.selection);
            drop(
                self.checkpoint_locked(data)
                    .await
                    .context("Cannot save session before executing tools")?,
            );
            self.changed();
            first_message
        };
        let dependencies: Vec<Vec<usize>> = prepared
            .iter()
            .enumerate()
            .map(|(index, current)| {
                (0..index)
                    .filter(|&previous| tool_calls_conflict(current, &prepared[previous]))
                    .collect()
            })
            .collect();
        let mut queued: VecDeque<_> = prepared.into_iter().enumerate().collect();
        let mut completed = vec![false; dependencies.len()];
        let batch_cancel = cancel.child_token();
        let run_cancel = &batch_cancel;
        let mut running = FuturesUnordered::new();
        let mut failure = None;
        loop {
            if failure.is_none() && !cancel.is_cancelled() {
                let mut waiting = VecDeque::with_capacity(queued.len());
                while let Some((index, (call, outcome))) = queued.pop_front() {
                    if running.len() < MAX_PARALLEL_TOOLS
                        && dependencies[index].iter().all(|&dep| completed[dep])
                    {
                        // Never acquire the coordinator lock inside concurrently polled
                        // futures: a queued mutex waiter there can block result commits.
                        if matches!(outcome, PreparedToolCall::Ready(_))
                            && self.shared.events.receiver_count() > 0
                        {
                            let data = self.shared.data.lock().await;
                            let active = data.as_ref().context("Agent unavailable")?;
                            self.emit_message(
                                first_message + index,
                                &active.session.messages[first_message + index],
                            );
                        }
                        running.push(async move {
                            let output = match outcome {
                                PreparedToolCall::Ready(prepared) => {
                                    self.run_tool(
                                        &call, prepared, config, manager, images, run_cancel,
                                    )
                                    .await
                                }
                                PreparedToolCall::Rejected(output) => output,
                            };
                            (index, call, output)
                        });
                    } else {
                        waiting.push_back((index, (call, outcome)));
                    }
                }
                queued = waiting;
            }
            let Some((index, call, output)) = running.next().await else {
                break;
            };
            let output = if images {
                images::prepare(
                    output,
                    resize.clone(),
                    config.images.auto_resize,
                    run_cancel.clone(),
                )
                .await
            } else {
                output
            };
            completed[index] = true;
            if let Err(error) = self
                .record_tool_result(first_message + index, &call, output, images)
                .await
                && failure.is_none()
            {
                failure = Some(error);
                // Never drop in-flight shell commands. Cancel cancellable tools
                // and continue polling every started call to its safe completion.
                batch_cancel.cancel();
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        ensure!(!cancel.is_cancelled(), "Generation cancelled");
        Ok(())
    }
    /// Validate a call without touching the host.
    async fn prepare_tool(
        &self,
        call: &ToolCall,
        config: &Config,
        manager: &Manager,
        cancel: &CancellationToken,
    ) -> PreparedToolCall {
        let started = Instant::now();
        log(
            Level::Info,
            "Tool preparation started",
            json!({
                "callId":call.id,"toolName":call.name,"argumentBytes":call.arguments.len(),
            }),
        );
        let result = async {
            let (cwd, sandbox) = {
                let data = self.shared.data.lock().await;
                let active = data.as_ref().context("Agent unavailable")?;
                (
                    PathBuf::from(&active.session.cwd),
                    active.permissions.sandbox.clone(),
                )
            };
            let original: Value =
                serde_json::from_str(&call.arguments).context("Invalid tool arguments JSON")?;
            let (name, mut args, declaration) = if matches!(
                call.name.as_str(),
                "read" | "write" | "edit" | "bash" | "mcp"
            ) || crate::core::web::is_tool(&call.name)
            {
                (call.name.clone(), original, None)
            } else {
                let (declaration, args) = manager.resolve_call(&call.name, &original)?;
                ("mcp".into(), args, Some(Box::new(declaration)))
            };
            let escalation = crate::core::sandbox::take_escalation(&name, &mut args)?;
            tools::validate(&name, &args)?;
            let (resolved_path, file_target) = if is_file_tool(&name) {
                let raw = args["path"].as_str().context("Missing path")?;
                let resolved = crate::core::paths::resolve(raw, &cwd, &self.shared.home);
                let target = crate::core::paths::canonical(&resolved)?;
                (Some(resolved), Some(target))
            } else {
                (None, None)
            };
            if crate::core::web::is_tool(&name) {
                ensure!(
                    config.search.is_some(),
                    "Web tools are disabled; configure search.baseUrl in config.json"
                );
            }
            ensure!(!cancel.is_cancelled(), "Tool execution cancelled");
            Ok(PreparedTool {
                cwd,
                name,
                args,
                resolved_path,
                file_target,
                declaration,
                sandbox: sandbox.clone(),
                escalation,
            })
        }
        .await;
        log(
            Level::Info,
            "Tool preparation finished",
            json!({
                "callId":call.id,"toolName":call.name,"durationMs":started.elapsed().as_millis(),
                "valid":result.is_ok(),"cancelled":cancel.is_cancelled(),
            }),
        );
        match result {
            Ok(args) => PreparedToolCall::Ready(args),
            // Validation failures become model-visible results.
            // The coordinator handles cancellation and persistence failures.
            Err(error) => {
                PreparedToolCall::Rejected(ToolOutput::failure(&call.name, "preparation", &error))
            }
        }
    }
    /// Run one prepared call against the host.
    async fn run_tool(
        &self,
        call: &ToolCall,
        prepared: PreparedTool,
        config: &Config,
        manager: &Arc<Manager>,
        accepts_images: bool,
        cancel: &CancellationToken,
    ) -> ToolOutput {
        let started = Instant::now();
        log(
            Level::Info,
            "Tool scheduled",
            json!({"callId":call.id,"toolName":call.name}),
        );
        let result = async {
            // The session directory is fixed for this prepared call. Do not acquire
            // the coordinator's data lock inside concurrently polled tool futures.
            let cwd = &prepared.cwd;
            ensure!(!cancel.is_cancelled(), "Tool execution cancelled");
            let write_target = if is_file_write(&prepared.name) {
                let resolved = prepared
                    .resolved_path
                    .as_deref()
                    .context("Missing file path")?;
                Some(crate::core::paths::canonical(resolved)?)
            } else {
                None
            };
            let elevated = self
                .authorize_tool(
                    &call.id,
                    &call.name,
                    &prepared.args,
                    write_target.as_deref(),
                    prepared.escalation.as_deref(),
                    cancel,
                )
                .await?;
            if let Some(expected) = &write_target {
                let resolved = prepared
                    .resolved_path
                    .as_deref()
                    .context("Missing file path")?;
                let current = crate::core::paths::canonical(resolved)?;
                ensure!(
                    crate::core::file_identity::same_destination(&current, expected),
                    "File target changed before write"
                );
            }
            if let Some(declaration) = &prepared.declaration {
                let (current, _) = manager.resolve_call(&call.name, &prepared.args["args"])?;
                ensure!(
                    current == **declaration,
                    "MCP declaration changed before execution; load the tool again"
                );
            }
            ensure!(!cancel.is_cancelled(), "Tool execution cancelled");
            log(
                Level::Info,
                "Tool host execution started",
                json!({
                    "callId":call.id,"toolName":call.name,"waitMs":started.elapsed().as_millis(),
                }),
            );
            if prepared.name == "mcp" {
                match prepared.declaration.as_deref() {
                    Some(expected) => {
                        manager
                            .execute_checked(prepared.args, cancel, Some(expected))
                            .await
                    }
                    None => manager.execute(prepared.args, cancel).await,
                }
            } else if crate::core::web::is_tool(&prepared.name) {
                crate::core::web::execute(
                    &prepared.name,
                    prepared.args,
                    config.search.as_ref().context("Web tools are disabled")?,
                    cancel,
                )
                .await
            } else {
                crate::core::sandbox::scope(
                    prepared.sandbox.clone(),
                    elevated,
                    tools::execute_verified(
                        &prepared.name,
                        prepared.args,
                        cwd,
                        &self.shared.home,
                        cancel,
                        accepts_images,
                        write_target,
                    ),
                )
                .await
            }
        }
        .await;
        log(
            Level::Info,
            "Tool host execution finished",
            json!({
                "callId":call.id,"toolName":call.name,"durationMs":started.elapsed().as_millis(),
                "isError":match &result { Ok(output) => output.is_error, Err(_) => true },
                "cancelled":cancel.is_cancelled(),
            }),
        );
        match result {
            Ok(output) => output,
            Err(error) => ToolOutput::failure(&call.name, "execution", &error),
        }
    }
    /// Write one result into its placeholder and persist it.
    async fn record_tool_result(
        &self,
        message_index: usize,
        call: &ToolCall,
        output: ToolOutput,
        images: bool,
    ) -> Result<()> {
        // Image processing may append text after MCP's first size check.
        let output = output.limit_structured();
        log(
            Level::Info,
            "Tool result checkpoint started",
            json!({
                "callId":call.id,"messageIndex":message_index,"resultBytes":output.text.len(),
                "isError":output.is_error,
            }),
        );
        let mut data = self.shared.data.lock().await;
        let active = data.as_mut().context("Agent unavailable")?;
        let message = active
            .session
            .messages
            .get_mut(message_index)
            .context("Missing tool result placeholder")?;
        ensure!(
            message.role == "tool"
                && message.tool_call_id == call.id
                && message.tool_name == call.name
                && message.finished_at.is_none(),
            "Invalid tool result placeholder"
        );
        // Bounded web output owns its pagination metadata; a second line limit
        // would discard content while leaving nextOffset beyond what the model
        // received. Oversized errors still need the generic output safety net.
        let bounded_web_output = crate::core::web::is_tool(&message.tool_name)
            && output.text.len() <= tools::OUTPUT_LIMIT;
        message.text =
            if matches!(message.tool_name.as_str(), "bash" | "read") || bounded_web_output {
                output.text
            } else {
                tools::truncate(output.text)
            };
        message.images = if images { output.images } else { vec![] };
        message.structured = output.structured;
        message.is_error = output.is_error;
        message.finished_at = Some(now());
        active.session.select(&active.selection);
        data = self
            .checkpoint_locked(data)
            .await
            .context("Cannot save tool result")?;
        let active = data.as_mut().context("Agent unavailable")?;
        self.emit_message(message_index, &active.session.messages[message_index]);
        self.changed();
        log(
            Level::Info,
            "Tool result checkpoint saved",
            json!({
                "sessionId":active.session.id,"callId":call.id,"messageIndex":message_index,
            }),
        );
        Ok(())
    }
}

#[cfg(test)]
mod sandbox_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn web_results_preserve_long_pages_and_their_continuation_metadata() {
        let root = crate::core::test_support::configured_home();
        let service = Service::new(root.path().into(), root.path().into()).unwrap();
        service
            .call("agent.initialize", json!({"resume":false}))
            .await
            .unwrap();
        let body = "short line\n".repeat(3000);
        for (name, next_offset, oversized) in [
            ("web_fetch", None, false),
            ("web_fetch", Some(body.chars().count()), false),
            ("web_fetch", None, true),
        ] {
            let call = ToolCall {
                id: uuid::Uuid::new_v4().to_string(),
                name: name.into(),
                arguments: "{}".into(),
            };
            let metadata = json!({"nextOffset":next_offset, "truncated":next_offset.is_some()});
            let mut text = format!("{metadata}\n\n[Untrusted web content]\n{body}");
            assert!(text.len() < tools::OUTPUT_LIMIT);
            if oversized {
                text.push_str(&"x".repeat(tools::OUTPUT_LIMIT));
            }
            let index = {
                let mut data = service.shared.data.lock().await;
                let active = data.as_mut().unwrap();
                active
                    .session
                    .messages
                    .push(Message::user("read page".into()));
                let index = active.session.messages.len();
                active.session.messages.push(Message {
                    role: "tool".into(),
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    started_at: now(),
                    ..Message::default()
                });
                index
            };
            let mut output = ToolOutput::text(text.clone());
            output.is_error = oversized;
            service
                .record_tool_result(index, &call, output, false)
                .await
                .unwrap();
            let data = service.shared.data.lock().await;
            let recorded = &data.as_ref().unwrap().session.messages[index].text;
            if !oversized {
                assert_eq!(recorded, &text);
                let (meta, page) = recorded
                    .split_once("\n\n[Untrusted web content]\n")
                    .unwrap();
                assert_eq!(serde_json::from_str::<Value>(meta).unwrap(), metadata);
                assert_eq!(page, body);
            } else {
                assert_eq!(recorded, &tools::truncate(text));
                assert!(recorded.ends_with("[Output truncated]"));
            }
        }
        service.close().await.unwrap();
    }

    #[tokio::test]
    async fn results_use_exact_slots_and_invalid_slots_never_append_messages() {
        let root = crate::core::test_support::configured_home();
        let service = Service::new(root.path().into(), root.path().into()).unwrap();
        service
            .call("agent.initialize", json!({"resume":false}))
            .await
            .unwrap();
        let first = ToolCall {
            id: "same".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        };
        let second = ToolCall {
            id: "same".into(),
            name: "mcp".into(),
            arguments: "{}".into(),
        };
        {
            let mut data = service.shared.data.lock().await;
            let active = data.as_mut().unwrap();
            active.session.messages.push(Message::user("test".into()));
            for call in [&first, &second] {
                active.session.messages.push(Message {
                    role: "tool".into(),
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    started_at: now(),
                    ..Message::default()
                });
            }
        }
        // Even if validation were bypassed, duplicate IDs cannot swap internal
        // results or cause truncation according to the other tool's name.
        service
            .record_tool_result(1, &first, ToolOutput::text("bash-result".into()), false)
            .await
            .unwrap();
        service
            .record_tool_result(2, &second, ToolOutput::text("mcp-result".into()), false)
            .await
            .unwrap();
        for index in [0, 1, 3, usize::MAX] {
            assert!(
                service
                    .record_tool_result(index, &first, ToolOutput::text("bad".into()), false)
                    .await
                    .is_err()
            );
        }
        let data = service.shared.data.lock().await;
        let messages = &data.as_ref().unwrap().session.messages;
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1].text, "bash-result");
        assert_eq!(messages[2].text, "mcp-result");
        drop(data);
        service.close().await.unwrap();
    }

    #[test]
    fn file_tool_conflict_rules_allow_parallel_reads_and_serialize_writes_and_bash() {
        let sandbox = crate::core::sandbox::Sandbox::new(std::path::Path::new("/tmp")).unwrap();
        let ready_file = |name: &str, target: &str| {
            (
                ToolCall {
                    id: name.into(),
                    name: name.into(),
                    arguments: "{}".into(),
                },
                PreparedToolCall::Ready(PreparedTool {
                    cwd: PathBuf::from("/tmp"),
                    name: name.into(),
                    args: Value::Null,
                    resolved_path: Some(PathBuf::from(target)),
                    file_target: Some(PathBuf::from(target)),
                    declaration: None,
                    sandbox: sandbox.clone(),
                    escalation: None,
                }),
            )
        };
        let ready_bash = (
            ToolCall {
                id: "bash".into(),
                name: "bash".into(),
                arguments: "{}".into(),
            },
            PreparedToolCall::Ready(PreparedTool {
                cwd: PathBuf::from("/tmp"),
                name: "bash".into(),
                args: Value::Null,
                resolved_path: None,
                file_target: None,
                declaration: None,
                sandbox: sandbox.clone(),
                escalation: None,
            }),
        );

        let r1 = ready_file("read", "/tmp/a.txt");
        let r2 = ready_file("read", "/tmp/a.txt");
        let w1 = ready_file("write", "/tmp/a.txt");
        let w2 = ready_file("edit", "/tmp/b.txt");
        assert!(!tool_calls_conflict(&r1, &r2));
        assert!(tool_calls_conflict(&r1, &w1));
        assert!(tool_calls_conflict(&w1, &r1));
        assert!(!tool_calls_conflict(&w1, &w2));
        assert!(tool_calls_conflict(&r1, &ready_bash));
        assert!(tool_calls_conflict(&ready_bash, &w1));
        assert!(!tool_calls_conflict(&ready_bash, &ready_bash));
    }
}
