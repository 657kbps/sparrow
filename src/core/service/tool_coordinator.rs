//! Tool preparation, ordered conflict dependencies, bounded concurrency and
//! durable result checkpoints. Permission waits finish before host execution.
use super::Service;
use crate::{
    core::{
        config::{Config, Model},
        images,
        mcp::Manager,
        permissions, registry,
        session::{Message, ToolCall, now},
        tools::{self, ToolOutput},
    },
    logging::{self, Level, log},
};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{StreamExt, stream::FuturesUnordered};
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

/// Upper bound on tool calls executing at the same time within one batch.
const MAX_PARALLEL_TOOLS: usize = 8;

/// Outcome of preparing one tool call, before any host side effect.
enum PreparedToolCall {
    /// Validated and approved arguments, ready to execute.
    Ready(PreparedTool),
    /// Failed validation or permissions; recorded as an error result instead of running.
    Rejected(ToolOutput),
}

struct PreparedTool {
    cwd: PathBuf,
    name: String,
    args: Value,
    permission: ToolPermission,
    declaration: Option<Box<registry::Declaration>>,
}
impl PreparedTool {
    fn file_target(&self) -> Option<&Path> {
        self.permission
            .target
            .as_deref()
            .filter(|_| matches!(self.name.as_str(), "read" | "write" | "edit"))
    }
}

struct ToolPermission {
    checks: Vec<permissions::Check>,
    target: Option<PathBuf>,
    /// The session approvals in force when the call was prepared. Carried here
    /// so the execution-time recheck never acquires the coordinator's data lock,
    /// which is held while tool futures are polled concurrently.
    session: permissions::Ruleset,
}

impl ToolPermission {
    fn matches(&self, previous: &Self) -> bool {
        self.checks == previous.checks
            && self.session == previous.session
            && match (&self.target, &previous.target) {
                (Some(current), Some(previous)) => {
                    crate::core::file_identity::same_destination(current, previous)
                }
                (None, None) => true,
                _ => false,
            }
    }
}

// Opaque host tools may have arbitrary side effects. Keep them apart from file
// tools; dependencies between opaque calls must be split into separate turns.
fn tool_calls_conflict(
    left: &(ToolCall, PreparedToolCall),
    right: &(ToolCall, PreparedToolCall),
) -> bool {
    let (PreparedToolCall::Ready(left_tool), PreparedToolCall::Ready(right_tool)) =
        (&left.1, &right.1)
    else {
        return false;
    };
    // Lifecycle controls can acquire the foreground session lock (spawn takes
    // an inherited snapshot). Run them alone so an unpolled queued mutex waiter
    // cannot block the coordinator's result checkpoint.
    if super::background::is_tool(&left_tool.name) || super::background::is_tool(&right_tool.name) {
        return true;
    }
    match (left_tool.file_target(), right_tool.file_target()) {
        (Some(left), Some(right)) => crate::core::file_identity::overlaps(left, right),
        (None, None) => false,
        _ => true,
    }
}

impl Service {
    /// Execute one assistant message's tool calls.
    ///
    /// Permissions are settled serially before execution. Independent calls execute
    /// concurrently; conflicting file accesses retain call order. One coordinator
    /// persists completed results before starting more calls, and drains in-flight
    /// operations safely if persistence fails. Message indices fix transcript order.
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
            active
                .store
                .save(&active.session)
                .await
                .context("Cannot save session before executing tools")?;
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
        let mut pending: VecDeque<_> = prepared.into_iter().enumerate().collect();
        let mut completed = vec![false; dependencies.len()];
        let batch_cancel = cancel.child_token();
        let run_cancel = &batch_cancel;
        let mut running = FuturesUnordered::new();
        let mut failure = None;
        loop {
            if failure.is_none() && !cancel.is_cancelled() {
                while running.len() < MAX_PARALLEL_TOOLS {
                    let Some(position) = pending.iter().position(|(index, _)| {
                        dependencies[*index].iter().all(|&prior| completed[prior])
                    }) else {
                        break;
                    };
                    let (index, (call, outcome)) = pending.remove(position).unwrap();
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
                                self.run_tool(&call, prepared, config, manager, run_cancel, images)
                                    .await
                            }
                            PreparedToolCall::Rejected(output) => output,
                        };
                        (index, call, output)
                    });
                }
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
            if let Err(error) = self
                .record_tool_result(first_message + index, &call, output, images)
                .await
                && failure.is_none()
            {
                failure = Some(error);
                // Never drop in-flight filesystem writes. Cancel cancellable tools
                // and continue polling every started call to its safe completion.
                batch_cancel.cancel();
            }
            completed[index] = true;
        }
        if let Some(error) = failure {
            return Err(error);
        }
        ensure!(!cancel.is_cancelled(), "Generation cancelled");
        Ok(())
    }
    /// Validate a call and settle its permissions without touching the host.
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
            let (cwd, mut session) = {
                let data = self.shared.data.lock().await;
                let active = data.as_ref().context("Agent unavailable")?;
                (
                    PathBuf::from(active.session.cwd.clone()),
                    active.permissions.rules.clone(),
                )
            };
            if let Some(parent) = self
                .shared
                .permission_parent
                .as_ref()
                .and_then(std::sync::Weak::upgrade)
            {
                session = parent
                    .data
                    .lock()
                    .await
                    .as_ref()
                    .context("Parent agent unavailable")?
                    .permissions
                    .rules
                    .clone();
            }
            let original: Value =
                serde_json::from_str(&call.arguments).context("Invalid tool arguments JSON")?;
            let (name, args, declaration) = if matches!(
                call.name.as_str(),
                "read" | "write" | "edit" | "bash" | "pwsh" | "mcp"
            ) || super::background::is_tool(&call.name)
                || crate::core::web::is_tool(&call.name)
            {
                (call.name.clone(), original, None)
            } else {
                let (declaration, args) = manager.resolve_call(&call.name, &original)?;
                ("mcp".into(), args, Some(Box::new(declaration)))
            };
            let execution_call = ToolCall {
                name: name.clone(),
                ..call.clone()
            };
            tools::validate(&name, &args)?;
            if crate::core::web::is_tool(&name) {
                ensure!(
                    config.search.is_some(),
                    "Web tools are disabled; configure search.baseUrl in config.json"
                );
            }
            let mut approved = HashSet::new();
            for attempt in 0..16 {
                let permission = self
                    .tool_permission(&execution_call, &args, config, manager, &cwd, &session)
                    .await?;
                // The gates arrive deny-first, and a denial outranks every
                // approval, including a session grant.
                let target = permission
                    .target
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let mut confirmed = false;
                for check in &permission.checks {
                    match check.state {
                        permissions::State::Allow => {}
                        permissions::State::Deny => bail!(
                            "Permission denied: {}{}",
                            check.rule,
                            check
                                .reason
                                .as_ref()
                                .map(|r| format!(" ({r})"))
                                .unwrap_or_default()
                        ),
                        permissions::State::Ask => {
                            let key = format!(
                                "{}:{}:{}:{target}",
                                check.surface,
                                check.rule,
                                check.command.as_deref().unwrap_or("")
                            );
                            if approved.contains(&key) {
                                continue;
                            }
                            self.authorize(&execution_call, &args, check.clone(), cancel)
                                .await?;
                            approved.insert(key);
                            confirmed = true;
                        }
                    }
                }
                // Re-evaluate after waiting: the target or its symlinks may have changed.
                if !confirmed {
                    ensure!(!cancel.is_cancelled(), "Tool execution cancelled");
                    return Ok(PreparedTool {
                        cwd,
                        name,
                        args,
                        permission,
                        declaration,
                    });
                }
                ensure!(attempt < 15, "Permission targets kept changing; try again");
            }
            bail!("Permission targets kept changing; try again")
        }
        .await;
        log(
            Level::Info,
            "Tool preparation finished",
            json!({
                "callId":call.id,"toolName":call.name,"durationMs":started.elapsed().as_millis(),
                "approved":result.is_ok(),"cancelled":cancel.is_cancelled(),
            }),
        );
        match result {
            Ok(args) => PreparedToolCall::Ready(args),
            // Validation and permission failures become model-visible results.
            // The coordinator handles cancellation and persistence failures.
            Err(error) => PreparedToolCall::Rejected(ToolOutput {
                file_preview: None,
                structured: None,
                line_ranges: vec![],
                text: logging::redact(&error.to_string()),
                is_error: true,
                images: vec![],
            }),
        }
    }
    async fn tool_permission(
        &self,
        call: &ToolCall,
        args: &Value,
        config: &Config,
        manager: &Manager,
        cwd: &Path,
        session: &permissions::Ruleset,
    ) -> Result<ToolPermission> {
        // A task ceiling cannot be widened by parent/session approvals. Reused
        // both before permission prompts and under the execution-time file lock.
        self.shared
            .tool_scope
            .check(&call.name, args, cwd, &self.shared.home)?;
        if let Some(worker) = &self.shared.collaboration_worker {
            ensure!(
                !worker.paused.load(std::sync::atomic::Ordering::Relaxed),
                "Collaboration attempt was stopped"
            );
            worker
                .hub
                .check_worker(
                    &worker.actor,
                    !matches!(
                        call.name.as_str(),
                        "agent_collab"
                            | "read"
                            | "web_search"
                            | "web_fetch"
                            | "view_background"
                            | "wait_background"
                    ),
                )
                .await?;
        }
        let target = args["path"]
            .as_str()
            .or_else(|| args["args"]["path"].as_str())
            .map(|path| permissions::canonical(&permissions::resolve(path, cwd, &self.shared.home)))
            .transpose()?;
        Ok(ToolPermission {
            checks: self.tool_checks(config, manager, &call.name, args, cwd, session)?,
            // MCP may affect more than its optional path argument; it stays opaque
            // for scheduling, but the path is still part of permission verification.
            target,
            session: session.to_vec(),
        })
    }
    /// Run one prepared call against the host.
    async fn run_tool(
        &self,
        call: &ToolCall,
        prepared: PreparedTool,
        config: &Config,
        manager: &Arc<Manager>,
        cancel: &CancellationToken,
        images: bool,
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
            let _file_guard = match prepared.file_target() {
                Some(path) => Some(tools::lock_file(path, cancel).await?),
                None => None,
            };
            // Recheck after all permission waits, scheduling and file-lock waits.
            // Changed targets are rejected rather than prompting concurrently. This
            // narrows the check/use window; host tools are not a filesystem sandbox.
            let execution_call = ToolCall {
                name: prepared.name.clone(),
                ..call.clone()
            };
            if let Some(declaration) = &prepared.declaration {
                let (current, _) = manager.resolve_call(&call.name, &prepared.args["args"])?;
                ensure!(
                    current == **declaration,
                    "MCP declaration changed before execution; load the tool again"
                );
            }
            ensure!(
                self.tool_permission(
                    &execution_call,
                    &prepared.args,
                    config,
                    manager,
                    cwd,
                    &prepared.permission.session,
                )
                .await?
                .matches(&prepared.permission),
                "Permission target or rules changed before execution; submit a new call"
            );
            ensure!(!cancel.is_cancelled(), "Tool execution cancelled");
            log(
                Level::Info,
                "Tool host execution started",
                json!({
                    "callId":call.id,"toolName":call.name,"waitMs":started.elapsed().as_millis(),
                }),
            );
            if super::background::is_tool(&prepared.name) {
                self.background_tool(&prepared.name, prepared.args, cancel)
                    .await
            } else if prepared.name == tools::SHELL_TOOL && prepared.args["background"] == true {
                self.background_bash(prepared.args, cwd).await
            } else if prepared.name == "mcp" {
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
            } else if prepared.name == tools::SHELL_TOOL {
                tools::execute(
                    &prepared.name,
                    prepared.args,
                    cwd,
                    &self.shared.home,
                    cancel,
                    images,
                )
                .await
            } else {
                tools::execute_unlocked(
                    &prepared.name,
                    prepared.args,
                    cwd,
                    &self.shared.home,
                    cancel,
                    images,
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
            Err(error) => ToolOutput {
                file_preview: None,
                structured: None,
                line_ranges: vec![],
                text: logging::redact(&error.to_string()),
                is_error: true,
                images: vec![],
            },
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
            if matches!(message.tool_name.as_str(), "bash" | "pwsh") || bounded_web_output {
                output.text
            } else {
                tools::truncate(output.text)
            };
        message.images = if images { output.images } else { vec![] };
        message.structured = output.structured;
        message.tool_line_ranges = output.line_ranges;
        message.tool_file_preview = output.file_preview;
        message.is_error = output.is_error;
        message.finished_at = Some(now());
        active.session.select(&active.selection);
        active
            .store
            .save(&active.session)
            .await
            .context("Cannot save tool result")?;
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
mod tests {
    use super::*;

    fn prepared(name: &str, target: Option<&str>) -> (ToolCall, PreparedToolCall) {
        (
            ToolCall {
                id: name.into(),
                name: name.into(),
                arguments: "{}".into(),
            },
            PreparedToolCall::Ready(PreparedTool {
                cwd: PathBuf::from("/project"),
                name: name.into(),
                args: json!({}),
                permission: ToolPermission {
                    checks: vec![],
                    target: target.map(PathBuf::from),
                    session: vec![],
                },
                declaration: None,
            }),
        )
    }

    #[test]
    fn conflicts_cover_equal_paths_ancestors_and_opaque_tools() {
        let read = prepared("read", Some("/project/file"));
        for other in [
            prepared("write", Some("/project/file")),
            prepared("edit", Some("/project")),
            prepared("bash", None),
            prepared("mcp", Some("/project/unrelated")),
        ] {
            assert!(tool_calls_conflict(&read, &other));
            assert!(tool_calls_conflict(&other, &read));
        }
        assert!(!tool_calls_conflict(
            &read,
            &prepared("write", Some("/project/file2"))
        ));
        assert!(!tool_calls_conflict(
            &prepared("bash", None),
            &prepared("mcp", None)
        ));
        for control in [
            "spawn_agent",
            "prompt_agent",
            "wait_agent",
            "view_agent",
            "close_agent",
            "wait_background",
            "view_background",
            "stop_background",
        ] {
            assert!(tool_calls_conflict(
                &prepared(control, None),
                &prepared("bash", None)
            ));
            assert!(tool_calls_conflict(
                &prepared("mcp", None),
                &prepared(control, None)
            ));
        }
        let rejected = (
            ToolCall::default(),
            PreparedToolCall::Rejected(ToolOutput::text("error".into())),
        );
        assert!(!tool_calls_conflict(&read, &rejected));
        assert!(!tool_calls_conflict(&rejected, &read));
    }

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
            ("read", None, false),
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
            if name == "web_fetch" && !oversized {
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
            name: "read".into(),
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
            .record_tool_result(2, &second, ToolOutput::text("read-result".into()), false)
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
        assert_eq!(messages[2].text, "read-result");
        drop(data);
        service.close().await.unwrap();
    }
}
