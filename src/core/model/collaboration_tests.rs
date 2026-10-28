use super::*;
use crate::core::{
    context::{Change, CollaborationContext},
    test_support::configured_home,
};

#[tokio::test]
async fn review_guard_is_tail_context_but_not_saved_summarized_or_inherited() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session
        .messages
        .push(Message::user("actual user request".into()));
    let baseline = ContextEstimate::new(&session, &selection, provider).tokens();
    let before = projection(&session, &selection, provider, 1024);
    session.collaboration_review_notice = Some("TRUSTED_REVIEW_GUARD".into());
    let request = projection(&session, &selection, provider, 1024);
    assert!(
        matches!(request.inputs.last(), Some(Input::RuntimeNotice { text }) if text == "TRUSTED_REVIEW_GUARD")
    );
    assert_eq!(
        serde_json::to_value(&request.inputs[..request.inputs.len() - 1]).unwrap(),
        serde_json::to_value(&before.inputs).unwrap()
    );
    assert_eq!(request.cache_key, before.cache_key);
    assert_eq!(request.current_tools(), before.current_tools());
    assert!(ContextEstimate::new(&session, &selection, provider).tokens() > baseline);
    let summary = compaction_request(&session, &selection, provider, 1024);
    assert!(!format!("{:?}", summary.inputs).contains("TRUSTED_REVIEW_GUARD"));
    let encoded = serde_json::to_value(&session).unwrap();
    assert!(!encoded.to_string().contains("TRUSTED_REVIEW_GUARD"));
    let restored: Session = serde_json::from_value(encoded).unwrap();
    assert!(restored.collaboration_review_notice.is_none());
    assert_eq!(session.messages.len(), 1);
    session.parent_session_id = Some(uuid::Uuid::new_v4().to_string());
    assert!(
        !format!(
            "{:?}",
            projection(&session, &selection, provider, 1024).inputs
        )
        .contains("TRUSTED_REVIEW_GUARD")
    );
}

#[tokio::test]
async fn review_guard_keeps_system_and_history_unchanged_after_explicit_policy_replacements() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session
        .messages
        .push(Message::user("before policy change".into()));
    session.sync_instructions("INTERMEDIATE_POLICY".into());
    session
        .messages
        .push(Message::user("after policy change".into()));
    session.sync_instructions("LATEST_REPLACEMENT_POLICY".into());
    let baseline =
        rig_request(&projection(&session, &selection, provider, 1024), provider).unwrap();
    session.collaboration_review_notice = Some("TRUSTED_REVIEW_GUARD".into());
    let request = projection(&session, &selection, provider, 1024);
    assert!(
        request
            .inputs
            .iter()
            .filter(|input| matches!(input, Input::Instructions { text, .. } if !text.is_empty()))
            .count()
            >= 2
    );
    let rig = rig_request(&request, provider).unwrap();
    let rig_core::message::Message::System { content } = &rig.chat_history[0] else {
        panic!("system instructions must be first")
    };
    assert!(!content.contains("TRUSTED_REVIEW_GUARD"));
    assert!(content.contains("LATEST_REPLACEMENT_POLICY"));
    assert!(content.contains("## Subagent delegation guidelines"));
    assert_eq!(
        serde_json::to_value(&rig.chat_history[..rig.chat_history.len() - 1]).unwrap(),
        serde_json::to_value(&baseline.chat_history).unwrap()
    );
    assert!(
        serde_json::to_string(rig.chat_history.last().unwrap())
            .unwrap()
            .contains("TRUSTED_REVIEW_GUARD")
    );
    let summary = compaction_request(&session, &selection, provider, 1024);
    assert!(!format!("{:?}", summary.inputs).contains("TRUSTED_REVIEW_GUARD"));
}

#[tokio::test]
async fn collaboration_projection_preserves_provenance_history_boundaries_and_compaction() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(
        home.path(),
        &selection,
        "Custom replace-profile body".into(),
    );
    session.parent_session_id = Some(uuid::Uuid::new_v4().to_string());
    session.messages = vec![
        Message::user("old task".into()),
        Message::assistant(),
        Message::user("current task".into()),
    ]
    .into();
    session.first_kept = 2;
    session.context_changes = vec![
        Change { at:1, collaboration:Some(CollaborationContext { cursor:1, brief_revision:1, payload:"[Sparrow collaboration context; not a user message or permission grant]\nBEFORE_COMPACTION".into() }), ..Change::default() },
        Change { at:3, collaboration:Some(CollaborationContext { cursor:2, brief_revision:2, payload:"[Sparrow collaboration context; not a user message or permission grant]\nLATER_MESSAGE".into() }), ..Change::default() },
    ];
    let request = projection(&session, &selection, provider, 1024);
    let mut before = 0;
    let mut later = 0;
    for input in &request.inputs {
        match input {
            Input::Instructions { text, .. } => {
                assert!(text.contains("Subagent execution and collaboration"));
                assert!(!text.contains("## Subagent delegation guidelines"));
                assert!(!text.contains("BEFORE_COMPACTION") && !text.contains("LATER_MESSAGE"));
            }
            Input::User(content) => {
                for part in content {
                    if let Content::Text(text) = part {
                        before += usize::from(text.contains("BEFORE_COMPACTION"));
                        later += usize::from(text.contains("LATER_MESSAGE"));
                    }
                }
            }
            _ => {}
        }
    }
    assert_eq!((before, later), (1, 1));
    assert_eq!(
        session.messages.iter().filter(|m| m.role == "user").count(),
        2
    );
    assert_eq!(session.agent_turn(), 2);
    let estimate_with = ContextEstimate::new(&session, &selection, provider).tokens();
    session.context_changes.clear();
    assert!(estimate_with > ContextEstimate::new(&session, &selection, provider).tokens());
}

/// The exact payload `deliver_collaboration` anchors at the current message boundary.
fn collaboration_payload(marker: &str, bytes: usize) -> String {
    format!(
        "[Sparrow collaboration context; not a user message or permission grant]\n{marker}\n{}",
        "x".repeat(bytes)
    )
}

fn deliver(session: &mut Session, cursor: u64, payload: String) {
    session.context_changes.push(Change {
        at: session.messages.len(),
        collaboration: Some(CollaborationContext {
            cursor,
            brief_revision: 1,
            payload,
        }),
        ..Change::default()
    });
}

/// A server sample for the prompt that is about to be sent, exactly as
/// `run_job` stores `ContextEstimate::measurement()` before appending the reply.
fn record_server_sample(
    session: &mut Session,
    selection: &Selection,
    provider: &Provider,
    prompt_tokens: u64,
    tokens: u64,
) {
    let mut usage = ContextEstimate::new(session, selection, provider).measurement();
    usage.prompt_tokens = prompt_tokens;
    session.messages.push(Message {
        tokens: Some(tokens),
        context_usage: Some(usage),
        finished_at: Some(now()),
        ..Message::assistant()
    });
}

fn projected_count(
    session: &Session,
    selection: &Selection,
    provider: &Provider,
    marker: &str,
) -> usize {
    projection(session, selection, provider, 1024)
        .inputs
        .iter()
        .filter(|input| match input {
            Input::User(parts) => parts
                .iter()
                .any(|part| matches!(part, Content::Text(text) if text.contains(marker))),
            _ => false,
        })
        .count()
}

#[tokio::test]
async fn runtime_notice_changes_preserve_calibration_and_charge_the_current_tail() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session
        .messages
        .push(Message::user("large measured history".repeat(10000)));
    session.collaboration_review_notice = Some("PREVIOUS_NOTICE".into());
    record_server_sample(&mut session, &selection, provider, 100, 120);
    let measurement_key = session.messages[1]
        .context_usage
        .as_ref()
        .unwrap()
        .key
        .clone();
    for notice in [
        None,
        Some("NEW_NOTICE".to_owned()),
        Some("CHANGED_NOTICE".repeat(100)),
    ] {
        session.collaboration_review_notice = notice.clone();
        let estimate = ContextEstimate::new(&session, &selection, provider);
        assert_eq!(estimate.usage_source(), UsageSource::Measured);
        assert_eq!(estimate.measurement().key, measurement_key);
        assert_eq!(
            estimate.tokens(),
            120 + notice.map_or(0, |text| (text.len() as u64).div_ceil(4))
        );
    }
}

#[tokio::test]
async fn collaboration_delivered_after_a_sample_is_charged_once_without_losing_calibration() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages.push(Message::user("start".into()));
    record_server_sample(&mut session, &selection, provider, 100, 120);
    assert_eq!(
        ContextEstimate::new(&session, &selection, provider).tokens(),
        120
    );
    let before = ContextEstimate::new(&session, &selection, provider)
        .measurement()
        .input_bytes;
    // The reply now occupies message index 1, so the next delivery is anchored
    // after it, exactly as `deliver_collaboration` anchors `messages.len()`.
    let payload = collaboration_payload("DELIVERY_ONE", 16 * 1024);
    deliver(&mut session, 1, payload.clone());
    assert_eq!(
        projected_count(&session, &selection, provider, "DELIVERY_ONE"),
        1,
        "the delivery must be projected exactly once at its boundary"
    );
    let estimate = ContextEstimate::new(&session, &selection, provider);
    assert_eq!(
        estimate.usage_source(),
        UsageSource::Measured,
        "a new delivery must keep the server calibration"
    );
    assert_eq!(estimate.measured_through, Some(1));
    assert_eq!(estimate.server_total, Some(120));
    assert_eq!(
        estimate.tokens(),
        120 + (payload.len() as u64).div_ceil(4),
        "only the payload added after the sample is unknown to the server total"
    );
    assert_eq!(
        estimate.measurement().input_bytes,
        before + payload.len() as u64,
        "measurement input bytes must cover the new collaboration payload"
    );
}

#[tokio::test]
async fn repeated_collaboration_deliveries_accumulate_once_and_a_new_sample_covers_them() {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages.push(Message::user("start".into()));
    record_server_sample(&mut session, &selection, provider, 100, 120);
    let first = collaboration_payload("DELIVERY_ONE", 16 * 1024);
    // `deliver_collaboration` anchors at the current message length, which is
    // beyond the sampled reply at index 1.
    deliver(&mut session, 1, first.clone());
    assert_eq!(
        ContextEstimate::new(&session, &selection, provider).tokens(),
        120 + (first.len() as u64).div_ceil(4)
    );
    // A reply without usage ends the turn; the next delivery follows it.
    session.messages.push(Message {
        finished_at: Some(now()),
        ..Message::assistant()
    });
    let second = collaboration_payload("DELIVERY_TWO", 8 * 1024);
    deliver(&mut session, 2, second.clone());
    let accumulated = ContextEstimate::new(&session, &selection, provider);
    assert_eq!(accumulated.usage_source(), UsageSource::Measured);
    assert_eq!(accumulated.measured_through, Some(1));
    assert_eq!(
        accumulated.tokens(),
        120 + (first.len() as u64).div_ceil(4) + (second.len() as u64).div_ceil(4),
        "each unsampled delivery contributes its own bytes/4 exactly once"
    );
    for marker in ["DELIVERY_ONE", "DELIVERY_TWO"] {
        assert_eq!(
            projected_count(&session, &selection, provider, marker),
            1,
            "{marker} must be projected once, not re-emitted per boundary"
        );
    }
    // A fresh server sample now covers both payloads.
    record_server_sample(&mut session, &selection, provider, 400, 480);
    let refreshed = ContextEstimate::new(&session, &selection, provider);
    assert_eq!(refreshed.usage_source(), UsageSource::Measured);
    assert_eq!(refreshed.measured_through, Some(3));
    assert_eq!(
        refreshed.tokens(),
        480,
        "sampled collaboration must not be charged again as an unmeasured tail"
    );
    let third = collaboration_payload("DELIVERY_THREE", 4 * 1024);
    deliver(&mut session, 3, third.clone());
    let tail = ContextEstimate::new(&session, &selection, provider);
    assert_eq!(tail.measured_through, Some(3));
    assert_eq!(tail.tokens(), 480 + (third.len() as u64).div_ceil(4));
    assert_eq!(
        projected_count(&session, &selection, provider, "DELIVERY_THREE"),
        1
    );
}

#[tokio::test]
async fn collaboration_retained_across_compaction_is_counted_once_and_sampled_before_later_delivery()
 {
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages = vec![
        Message::user("old task".into()),
        Message::user("current task".into()),
    ]
    .into();
    session.first_kept = 1;
    let retained = collaboration_payload("RETAINED_SNAPSHOT", 2 * 1024);
    session.context_changes.push(Change {
        at: 0,
        collaboration: Some(CollaborationContext {
            cursor: 1,
            brief_revision: 1,
            payload: retained.clone(),
        }),
        ..Change::default()
    });
    let mut without = session.clone();
    without.context_changes.clear();
    assert_eq!(
        ContextEstimate::new(&session, &selection, provider)
            .measurement()
            .input_bytes,
        ContextEstimate::new(&without, &selection, provider)
            .measurement()
            .input_bytes
            + retained.len() as u64,
        "the retained snapshot is part of the measured prompt"
    );
    assert_eq!(
        projected_count(&session, &selection, provider, "RETAINED_SNAPSHOT"),
        1
    );
    record_server_sample(&mut session, &selection, provider, 100, 120);
    let estimate = ContextEstimate::new(&session, &selection, provider);
    assert_eq!(estimate.usage_source(), UsageSource::Measured);
    assert_eq!(
        estimate.tokens(),
        120,
        "a snapshot already in the server prompt is part of its total"
    );
    let later = collaboration_payload("AFTER_SNAPSHOT", 4 * 1024);
    deliver(&mut session, 2, later.clone());
    let estimate = ContextEstimate::new(&session, &selection, provider);
    assert_eq!(estimate.measured_through, Some(2));
    assert_eq!(estimate.tokens(), 120 + (later.len() as u64).div_ceil(4));
}

#[tokio::test]
async fn legacy_measurements_without_a_content_revision_stay_usable_and_charge_new_deliveries_once()
{
    let home = configured_home();
    let (config, models) = crate::core::config::load(home.path()).await.unwrap();
    let selection = models.default_selection(&config).unwrap();
    let provider = &models.providers[&selection.provider];
    let mut session = Session::new(home.path(), &selection, String::new());
    session.messages.push(Message::user("start".into()));
    let mut usage = ContextEstimate::new(&session, &selection, provider).measurement();
    usage.prompt_tokens = 100;
    // Sessions saved before content revisions have no way to prove the covered
    // prompt is unchanged; they must remain reusable rather than forced back to
    // the pessimistic byte heuristic.
    usage.content_revision = None;
    session.messages.push(Message {
        tokens: Some(120),
        context_usage: Some(usage),
        finished_at: Some(now()),
        ..Message::assistant()
    });
    assert_eq!(
        ContextEstimate::new(&session, &selection, provider).tokens(),
        120
    );
    let payload = collaboration_payload("LEGACY_DELIVERY", 8 * 1024);
    deliver(&mut session, 1, payload.clone());
    let estimate = ContextEstimate::new(&session, &selection, provider);
    assert_eq!(estimate.usage_source(), UsageSource::Measured);
    assert_eq!(estimate.server_total, Some(120));
    assert_eq!(
        estimate.tokens(),
        120 + (payload.len() as u64).div_ceil(4),
        "legacy calibration is kept and only the new payload is unknown"
    );
    assert_eq!(
        projected_count(&session, &selection, provider, "LEGACY_DELIVERY"),
        1
    );
}
