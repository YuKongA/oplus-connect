use super::*;

// Initial attempt plus three quick retries, then retry every 30 seconds.
const SYNC_MAX_RETRIES: u8 = 4;
const SYNC_RETRY_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct SyncRetry {
    retries_remaining: u8,
    settled_at: Option<Instant>,
}

impl SyncRetry {
    pub(super) fn arm(&mut self) {
        self.retries_remaining = SYNC_MAX_RETRIES;
        self.settled_at = None;
    }

    pub(super) fn should_retry(&self, now: Instant) -> bool {
        self.retries_remaining > 0
            || self
                .settled_at
                .is_some_and(|last| now.duration_since(last) >= SYNC_RETRY_INTERVAL)
    }

    pub(super) fn record_failure(&mut self, now: Instant) {
        self.settled_at = Some(now);
        self.retries_remaining = self.retries_remaining.saturating_sub(1);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NotificationAction {
    Delete(String),
    Clear,
}

const MAX_NOTIFICATION_TOMBSTONES: usize = 256;

/// Serializes delete/clear RPCs so failures retry in order and a newer Clear
/// subsumes deletes queued before it.
#[derive(Default)]
pub(super) struct NotificationActions {
    pending: std::collections::VecDeque<NotificationAction>,
    in_flight: Option<NotificationAction>,
    deleted_tombstones: std::collections::VecDeque<String>,
    cleared_tombstone: bool,
}

impl NotificationActions {
    fn same(left: &NotificationAction, right: &NotificationAction) -> bool {
        match (left, right) {
            (NotificationAction::Delete(a), NotificationAction::Delete(b)) => a == b,
            (NotificationAction::Clear, NotificationAction::Clear) => true,
            _ => false,
        }
    }

    pub(super) fn push(&mut self, action: NotificationAction) {
        if matches!(action, NotificationAction::Clear) {
            self.pending
                .retain(|pending| !matches!(pending, NotificationAction::Delete(_)));
        }
        if self
            .in_flight
            .as_ref()
            .is_some_and(|in_flight| Self::same(in_flight, &action))
            || self
                .pending
                .iter()
                .any(|pending| Self::same(pending, &action))
        {
            return;
        }
        self.pending.push_back(action);
    }

    pub(super) fn start_next(&mut self) -> Option<NotificationAction> {
        if self.in_flight.is_some() {
            return None;
        }
        let action = self.pending.pop_front()?;
        self.in_flight = Some(action.clone());
        Some(action)
    }

    fn remember_deleted(&mut self, key: String) {
        if self
            .deleted_tombstones
            .iter()
            .any(|existing| existing == &key)
        {
            return;
        }
        if self.deleted_tombstones.len() >= MAX_NOTIFICATION_TOMBSTONES {
            self.deleted_tombstones.pop_front();
        }
        self.deleted_tombstones.push_back(key);
    }

    pub(super) fn succeeded(&mut self, action: NotificationAction) {
        self.in_flight = None;
        match action {
            NotificationAction::Delete(key) => self.remember_deleted(key),
            NotificationAction::Clear => {
                self.cleared_tombstone = true;
                self.deleted_tombstones.clear();
            }
        }
    }

    pub(super) fn failed(&mut self, action: NotificationAction) {
        self.in_flight = None;
        let superseded = matches!(action, NotificationAction::Delete(_))
            && self
                .pending
                .iter()
                .any(|pending| matches!(pending, NotificationAction::Clear));
        if !superseded {
            self.pending.push_front(action);
        }
    }

    pub(super) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    fn action_skips(action: &NotificationAction, key: &str) -> bool {
        match action {
            NotificationAction::Clear => true,
            NotificationAction::Delete(deleted) => deleted == key,
        }
    }

    fn has_pending_skip(&self, key: &str) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|action| Self::action_skips(action, key))
            || self
                .pending
                .iter()
                .any(|action| Self::action_skips(action, key))
    }

    pub(super) fn should_skip_replay(&self, key: &str) -> bool {
        self.cleared_tombstone
            || self.deleted_tombstones.iter().any(|deleted| deleted == key)
            || self.has_pending_skip(key)
    }

    /// Snapshot confirms which keys the daemon still stores. Completed delete
    /// tombstones disappear once absent, and the Clear marker has done its job
    /// once one snapshot has been filtered.
    pub(super) fn confirm_snapshot(&mut self, keys: &[String]) {
        self.deleted_tombstones
            .retain(|deleted| keys.iter().any(|key| key == deleted));
        self.cleared_tombstone = false;
    }

    /// A live notification from the phone proves the stream moved past the
    /// cleared/deleted moment; drop the completed tombstone so it cannot block
    /// same-key updates forever.
    pub(super) fn expire_live_tombstone(&mut self, key: &str) {
        self.deleted_tombstones.retain(|deleted| deleted != key);
        self.cleared_tombstone = false;
    }

    /// A live notification is only dropped while its delete/clear RPC is still
    /// incomplete. Completed tombstones exist for snapshot replay only, so
    /// clear them and let the new notification through.
    pub(super) fn skip_live_notification(&mut self, key: &str) -> bool {
        if self.has_pending_skip(key) {
            return true;
        }
        self.expire_live_tombstone(key);
        false
    }
}

impl RootView {
    pub fn block_notification_app(
        &mut self,
        package: String,
        label: String,
        cx: &mut Context<Self>,
    ) {
        let package = oplus_connect_daemon::state::normalize_notification_package_name(&package);
        if package.is_empty() || package.len() > 256 || package.chars().any(char::is_control) {
            self.blocklist_validation_failed(cx);
            return;
        }
        let mut updated = self
            .services
            .settings
            .desired_blocklist(&self.state.notification_blocklist);
        if updated.iter().any(|app| app.package == package) {
            return;
        }
        if updated.len() >= 256 {
            self.blocklist_validation_failed(cx);
            return;
        }
        let label = label.trim().to_string();
        let app_name = if label.is_empty() {
            package.clone()
        } else {
            label.clone()
        };
        let icon = self
            .state
            .notification_history
            .iter()
            .find(|record| record.pkg.eq_ignore_ascii_case(&package) && record.icon.is_some())
            .and_then(|record| record.icon.as_ref()?.compact_base64());
        updated.push(BlockedNotificationApp {
            package,
            label,
            icon,
        });
        self.request_notification_blocklist(updated, "notification.blocked_feedback", app_name);
        cx.notify();
    }

    pub fn unblock_notification_app(&mut self, package: &str, cx: &mut Context<Self>) {
        let package = oplus_connect_daemon::state::normalize_notification_package_name(package);
        let current = self
            .services
            .settings
            .desired_blocklist(&self.state.notification_blocklist);
        let Some(app) = current.iter().find(|app| app.package == package).cloned() else {
            return;
        };
        let app_name = if app.label.is_empty() {
            app.package
        } else {
            app.label
        };
        let updated: Vec<BlockedNotificationApp> = current
            .into_iter()
            .filter(|app| app.package != package)
            .collect();
        self.request_notification_blocklist(updated, "notification.unblocked_feedback", app_name);
        cx.notify();
    }

    fn blocklist_validation_failed(&mut self, cx: &mut Context<Self>) {
        self.toast(
            cx,
            Message::with_detail(
                "settings.feedback.notification_blocklist_failed",
                "invalid or too many blocked apps".to_string(),
            ),
        );
        cx.notify();
    }

    fn queue_blocklist_sync(&mut self, cx: &mut Context<Self>) {
        self.blocklist_sync_pending = Some(
            self.state
                .notification_blocklist
                .iter()
                .map(|app| app.package.clone())
                .collect(),
        );
        self.blocklist_sync_toast_failed = false;
        self.blocklist_sync_retry.arm();
        self.flush_blocklist_sync(cx);
    }

    /// One request is in flight at a time so daemon state always converges on
    /// the latest GUI snapshot instead of racing older blocklist posts.
    pub(super) fn flush_blocklist_sync(&mut self, cx: &mut Context<Self>) {
        if self.blocklist_sync_in_flight {
            return;
        }
        let Some(packages) = self.blocklist_sync_pending.take() else {
            return;
        };
        self.blocklist_sync_in_flight = true;
        cx.spawn(async move |this, app| {
            // DaemonClient uses Tokio sockets/timeouts; cx.spawn runs on the
            // GPUI executor, so the request itself must run on TOKIO_RT.
            let request_packages = packages.clone();
            let result = TOKIO_RT
                .spawn(async move {
                    DaemonClient::new()
                        .set_notification_blocklist(&request_packages)
                        .await
                })
                .await
                .map_err(|error| anyhow::anyhow!("blocklist sync task failed: {error}"))
                .and_then(|result| result);
            let _ = this.update(app, |view, cx| {
                view.blocklist_sync_in_flight = false;
                match result {
                    Ok(()) => {
                        view.blocklist_sync_toast_failed = false;
                        view.flush_blocklist_sync(cx);
                    }
                    Err(error) => {
                        if !view.blocklist_sync_toast_failed {
                            warn!("Failed to apply notification blocklist to daemon: {error}");
                            view.blocklist_sync_toast_failed = true;
                            view.toast(
                                cx,
                                Message::with_detail(
                                    "settings.feedback.notification_blocklist_failed",
                                    error.to_string(),
                                ),
                            );
                        }
                        // Retried by the daemon poller until a newer snapshot wins.
                        if view.blocklist_sync_pending.is_none() {
                            view.blocklist_sync_pending = Some(packages.clone());
                            view.blocklist_sync_retry.record_failure(Instant::now());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn sync_notification_blocklist_to_daemon(&mut self, cx: &mut Context<Self>) {
        self.queue_blocklist_sync(cx);
    }

    pub(super) fn handle_notification(
        &mut self,
        record: NotificationRecord,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .notification_actions
            .skip_live_notification(&record.key)
        {
            return false;
        }
        if let Some(icon) = &record.icon {
            icon.attach(cx);
        }
        self.state.add_notification_record(record);
        true
    }

    pub(super) fn handle_notification_snapshot(
        &mut self,
        records: Vec<NotificationRecord>,
        cx: &mut Context<Self>,
    ) -> bool {
        let keys: Vec<String> = records
            .iter()
            .map(|record| record.key.to_string())
            .collect();
        let mut changed = false;
        for record in records {
            // A failed delete/clear may still be queued when the event stream
            // reconnects and replays the daemon snapshot.
            if self.notification_actions.should_skip_replay(&record.key) {
                continue;
            }
            if let Some(icon) = &record.icon {
                icon.attach(cx);
            }
            self.state.add_notification_record(record);
            changed = true;
        }
        self.notification_actions.confirm_snapshot(&keys);
        changed
    }

    fn queue_notification_action(&mut self, action: NotificationAction, cx: &mut Context<Self>) {
        self.notification_actions.push(action);
        self.notification_action_retry.arm();
        self.flush_notification_actions(cx);
    }

    pub(super) fn flush_notification_actions(&mut self, cx: &mut Context<Self>) {
        let Some(action) = self.notification_actions.start_next() else {
            return;
        };
        cx.spawn(async move |this, app| {
            let request = action.clone();
            let result = TOKIO_RT
                .spawn(async move {
                    match request {
                        NotificationAction::Delete(key) => {
                            DaemonClient::new().delete_notification(&key).await
                        }
                        NotificationAction::Clear => {
                            DaemonClient::new().clear_notifications().await
                        }
                    }
                })
                .await
                .map_err(|error| anyhow::anyhow!("notification sync task failed: {error}"))
                .and_then(|result| result);
            let _ = this.update(app, |view, cx| match result {
                Ok(()) => {
                    view.notification_actions.succeeded(action);
                    if view.notification_actions.has_pending() {
                        view.notification_action_retry.arm();
                        view.flush_notification_actions(cx);
                    }
                }
                Err(error) => {
                    warn!("Failed to sync notification change to daemon: {error}");
                    view.notification_actions.failed(action);
                    view.notification_action_retry
                        .record_failure(Instant::now());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn delete_notification(&mut self, key: &str, cx: &mut Context<Self>) {
        self.state.delete_notification_by_key(key);
        self.queue_notification_action(NotificationAction::Delete(key.to_string()), cx);
        cx.notify();
    }

    pub fn clear_notifications(&mut self, cx: &mut Context<Self>) {
        self.state.clear_notifications();
        self.queue_notification_action(NotificationAction::Clear, cx);
        cx.notify();
    }

    pub(crate) fn flush_pending_notification_deletes(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.state.pending_notification_delete.take() {
            self.queue_notification_action(NotificationAction::Delete(key), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{NotificationAction, NotificationActions, SyncRetry};
    use std::time::{Duration, Instant};

    #[test]
    fn retries_back_off_after_three_retries_and_retry_every_30s() {
        let mut retry = SyncRetry::default();
        let start = Instant::now();
        assert!(!retry.should_retry(start));
        retry.arm();
        for _ in 0..4 {
            assert!(retry.should_retry(start));
            retry.record_failure(start);
        }
        assert!(!retry.should_retry(start + Duration::from_secs(29)));
        assert!(retry.should_retry(start + Duration::from_secs(30)));
        retry.arm();
        assert!(retry.should_retry(start));
    }

    #[test]
    fn notification_actions_serialize_and_clear_subsumes_queued_deletes() {
        let mut actions = NotificationActions::default();
        actions.push(NotificationAction::Delete("a".into()));
        actions.push(NotificationAction::Delete("a".into()));
        actions.push(NotificationAction::Delete("b".into()));
        actions.push(NotificationAction::Clear);
        actions.push(NotificationAction::Delete("c".into()));
        let action = actions.start_next().unwrap();
        assert_eq!(action, NotificationAction::Clear);
        assert_eq!(actions.start_next(), None);
        actions.succeeded(action);
        let action = actions.start_next().unwrap();
        assert_eq!(action, NotificationAction::Delete("c".into()));
        actions.succeeded(action);
        assert!(!actions.has_pending());
    }

    #[test]
    fn replay_skips_pending_deletes_and_clears_until_confirmed() {
        let mut actions = NotificationActions::default();
        actions.push(NotificationAction::Delete("a".into()));
        assert!(actions.should_skip_replay("a"));
        assert!(!actions.should_skip_replay("b"));
        let action = actions.start_next().unwrap();
        assert!(actions.should_skip_replay("a"));
        actions.failed(action);
        assert!(actions.should_skip_replay("a"));
        let action = actions.start_next().unwrap();
        actions.succeeded(action);
        assert!(actions.should_skip_replay("a"));
        actions.confirm_snapshot(&["a".into()]);
        assert!(actions.should_skip_replay("a"));
        actions.confirm_snapshot(&[]);
        assert!(!actions.should_skip_replay("a"));

        actions.push(NotificationAction::Delete("b".into()));
        actions.push(NotificationAction::Clear);
        assert!(actions.should_skip_replay("anything"));
        let action = actions.start_next().unwrap();
        assert!(actions.should_skip_replay("anything"));
        actions.failed(action);
        assert!(actions.should_skip_replay("anything"));
        let action = actions.start_next().unwrap();
        actions.succeeded(action);
        assert!(actions.should_skip_replay("anything"));
        actions.confirm_snapshot(&[]);
        assert!(!actions.should_skip_replay("anything"));
    }

    #[test]
    fn completed_tombstones_do_not_swallow_live_notifications() {
        let mut actions = NotificationActions::default();
        actions.push(NotificationAction::Delete("a".into()));
        let action = actions.start_next().unwrap();
        actions.succeeded(action);
        assert!(actions.should_skip_replay("a"));
        assert!(!actions.skip_live_notification("a"));
        assert!(!actions.should_skip_replay("a"));

        actions.push(NotificationAction::Clear);
        let action = actions.start_next().unwrap();
        actions.succeeded(action);
        assert!(actions.should_skip_replay("anything"));
        assert!(!actions.skip_live_notification("new-key"));
        assert!(!actions.should_skip_replay("anything"));

        actions.push(NotificationAction::Delete("b".into()));
        let action = actions.start_next().unwrap();
        assert!(actions.skip_live_notification("b"));
        assert!(actions.should_skip_replay("b"));
        actions.failed(action);
    }

    #[test]
    fn delete_tombstones_are_bounded_to_256_keys() {
        let mut actions = NotificationActions::default();
        for i in 0..300 {
            actions.push(NotificationAction::Delete(format!("k{i}")));
            let action = actions.start_next().unwrap();
            actions.succeeded(action);
        }
        assert!(!actions.should_skip_replay("k0"));
        assert!(!actions.should_skip_replay("k43"));
        assert!(actions.should_skip_replay("k44"));
        assert!(actions.should_skip_replay("k299"));
    }
}
