use super::*;
use serde_json::json;

#[tokio::test]
async fn automatic_noops_leave_session_and_revision_unchanged() {
    let root = crate::core::test_support::configured_home();
    let service = Service::new(root.path().into(), root.path().into()).unwrap();
    service.call("agent.initialize", json!({})).await.unwrap();
    let (mut selection, provider, mut config, before) = {
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        (
            active.selection.clone(),
            active.models.providers[&active.selection.provider].clone(),
            active.config.clone(),
            serde_json::to_value(&active.session).unwrap(),
        )
    };
    let revision = service.state().await.unwrap().revision;
    let cancel = CancellationToken::new();
    // Disabled, unknown context window, comfortably below threshold, and no
    // eligible cut even when above threshold all avoid publishing a notice.
    for (enabled, window) in [(false, 1), (true, 0), (true, 1_000_000), (true, 1)] {
        config.compaction.enabled = enabled;
        config.compaction.reserve_tokens = Some(0);
        selection.model.context_window = window;
        service
            .compact(&selection, &provider, &config, &cancel, false)
            .await
            .unwrap();
        let data = service.shared.data.lock().await;
        assert_eq!(
            serde_json::to_value(&data.as_ref().unwrap().session).unwrap(),
            before
        );
        drop(data);
        assert_eq!(service.state().await.unwrap().revision, revision);
    }
    service.close().await.unwrap();
}

#[tokio::test]
async fn manual_compaction_bypasses_disabled_setting_but_requires_a_cut() {
    let root = crate::core::test_support::configured_home();
    let service = Service::new(root.path().into(), root.path().into()).unwrap();
    service.call("agent.initialize", json!({})).await.unwrap();
    let (selection, provider, mut config) = {
        let data = service.shared.data.lock().await;
        let active = data.as_ref().unwrap();
        (
            active.selection.clone(),
            active.models.providers[&active.selection.provider].clone(),
            active.config.clone(),
        )
    };
    config.compaction.enabled = false;
    let revision = service.state().await.unwrap().revision;
    let error = service
        .compact(
            &selection,
            &provider,
            &config,
            &CancellationToken::new(),
            true,
        )
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "No conversation to compact");
    assert_eq!(service.state().await.unwrap().revision, revision);
    assert!(
        service
            .shared
            .data
            .lock()
            .await
            .as_ref()
            .unwrap()
            .session
            .notices
            .is_empty()
    );
    service.close().await.unwrap();
}
