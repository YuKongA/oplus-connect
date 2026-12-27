use super::*;
use oplus_connect_daemon::file_share::MAX_TRANSFER_HISTORY;
use std::time::Instant;

struct Entry {
    item: FileTransferRecord,
    event_at: Option<Instant>,
}

#[derive(Clone, Copy, Default, Eq, PartialEq, Debug, Ord, PartialOrd)]
pub(crate) enum TransferChange {
    #[default]
    None,
    Progress,
    Structure,
}

/// Active records are not history. Only completed attempts are capped, in
/// completion order, so long-running tasks never lose their revision.
#[derive(Default)]
pub(crate) struct TransferLog {
    active: Vec<Entry>,
    history: Vec<Entry>,
    initialized: bool,
}

impl TransferLog {
    pub fn active(&self) -> impl ExactSizeIterator<Item = &FileTransferRecord> {
        self.active.iter().map(|e| &e.item)
    }

    pub fn history(
        &self,
        filter: FileTransferFilter,
    ) -> impl Iterator<Item = &FileTransferRecord> + Clone {
        self.history
            .iter()
            .map(|e| &e.item)
            .filter(move |item| match filter {
                FileTransferFilter::All => true,
                FileTransferFilter::Outgoing => item.direction == "outgoing",
                FileTransferFilter::Incoming => item.direction == "incoming",
            })
    }

    pub fn apply_event(
        &mut self,
        item: FileTransferRecord,
        completed: impl FnOnce(&FileTransferRecord),
    ) -> TransferChange {
        let previous = self
            .active
            .iter()
            .position(|entry| entry.item.id == item.id);
        if let Some(index) = previous {
            if !item.supersedes(&self.active[index].item) {
                return TransferChange::None;
            }
            if item.is_active() {
                self.active[index] = Entry {
                    item,
                    event_at: Some(Instant::now()),
                };
                return TransferChange::Progress;
            }
            self.active.remove(index);
        } else if self.history.iter().any(|entry| entry.item.id == item.id) {
            return TransferChange::None;
        }
        let entry = Entry {
            item,
            event_at: Some(Instant::now()),
        };
        if entry.item.is_active() {
            self.active.insert(0, entry);
        } else {
            completed(&entry.item);
            self.history.insert(0, entry);
            self.history.truncate(MAX_TRANSFER_HISTORY);
        }
        TransferChange::Structure
    }

    pub fn reconcile(
        &mut self,
        items: Vec<FileTransferRecord>,
        requested_at: Instant,
        mut completed: impl FnMut(&FileTransferRecord),
    ) -> TransferChange {
        let initialized = std::mem::replace(&mut self.initialized, true);
        if self
            .active()
            .chain(self.history(FileTransferFilter::All))
            .eq(&items)
        {
            return TransferChange::None;
        }
        let mut change = TransferChange::None;
        // Index the incoming IDs once. No copies of file lists, or quadratic
        // searches when there are many live transfers. Unmatched events newer
        // than the poll remain at the front, even if history is already full.
        let positions: std::collections::HashMap<_, _> = items
            .iter()
            .enumerate()
            .map(|(i, item)| (item.id.as_str(), i))
            .collect();
        let mut prior: Vec<Option<Entry>> =
            std::iter::repeat_with(|| None).take(items.len()).collect();
        for entries in [&mut self.active, &mut self.history] {
            let mut recent = Vec::new();
            for entry in entries.drain(..) {
                if let Some(&i) = positions.get(entry.item.id.as_str()) {
                    prior[i] = Some(entry);
                } else if entry.event_at.is_some_and(|t| t >= requested_at) {
                    recent.push(entry);
                } else {
                    change = TransferChange::Structure;
                }
            }
            entries.append(&mut recent);
        }
        for (item, old) in items.into_iter().zip(prior) {
            let entry = match old {
                Some(old) if !item.supersedes(&old.item) => old,
                old => {
                    let progress = old.is_some() && item.is_active();
                    change = change.max(if progress {
                        TransferChange::Progress
                    } else {
                        TransferChange::Structure
                    });
                    if !item.is_active() && (initialized || old.is_some()) {
                        completed(&item);
                    }
                    Entry {
                        item,
                        event_at: None,
                    }
                }
            };
            if entry.item.is_active() {
                self.active.push(entry);
            } else if self.history.len() < MAX_TRANSFER_HISTORY {
                self.history.push(entry);
            }
        }
        change
    }
}

impl AppState {
    pub fn is_file_share_ready(&self, device_id: &str) -> bool {
        self.file_share_ready_devices
            .iter()
            .any(|id| id.eq_ignore_ascii_case(device_id))
    }

    pub(crate) fn can_send_to(&self, id: &str) -> bool {
        self.is_file_share_ready(id)
            && self
                .known_devices
                .iter()
                .any(|device| device.is_connected && device.device_id.eq_ignore_ascii_case(id))
    }

    pub(crate) fn ready_recipients(&self) -> impl Iterator<Item = &DeviceInfo> {
        self.known_devices
            .iter()
            .filter(|device| device.is_connected && self.is_file_share_ready(&device.device_id))
    }

    pub(crate) fn reconcile_file_share(
        &mut self,
        snapshot: Result<FileTransfersSnapshot, String>,
        accept_download_dir: bool,
    ) -> bool {
        let Ok(snapshot) = snapshot else {
            let mut changed = false;
            if self.file_share_ready {
                self.file_share_ready = false;
                changed = true;
            }
            if !self.file_share_ready_devices.is_empty() {
                self.file_share_ready_devices.clear();
                changed = true;
            }
            return changed;
        };
        let mut changed = false;
        if self.file_share_ready != snapshot.ready {
            self.file_share_ready = snapshot.ready;
            changed = true;
        }
        if self.file_share_ready_devices != snapshot.ready_device_ids {
            self.file_share_ready_devices = snapshot.ready_device_ids;
            changed = true;
        }
        if accept_download_dir {
            let next_dir = (!snapshot.download_dir.is_empty()).then_some(snapshot.download_dir);
            if self.download_dir != next_dir {
                self.download_dir = next_dir;
                changed = true;
            }
        }
        changed
    }
}

#[cfg(test)]
mod file_transfer_state_tests {
    use super::*;

    fn transfer(id: &str, state: &str, transferred: u64) -> FileTransferRecord {
        FileTransferRecord {
            id: id.into(),
            remote_task_id: None,
            device_id: "dev-1".into(),
            direction: "outgoing".into(),
            state: state.into(),
            files: vec!["photo.png".into()],
            total_bytes: 1000,
            transferred_bytes: transferred,
            destination_dir: None,
            error: None,
            timestamp: 1,
            revision: 0,
        }
    }

    #[test]
    fn history_cap_does_not_evict_active_tasks_or_reset_order() {
        let mut log = TransferLog::default();
        for id in ["t1", "t2"] {
            log.apply_event(transfer(id, "waiting", 0), |_| unreachable!());
        }
        assert_eq!(
            log.apply_event(transfer("t1", "waiting", 0), |_| unreachable!()),
            TransferChange::None
        );
        assert_eq!(
            log.apply_event(transfer("t1", "sending", 500), |_| unreachable!()),
            TransferChange::Progress
        );
        for n in 0..60 {
            log.apply_event(transfer(&format!("bulk-{n}"), "done", 1000), |_| {});
        }
        assert_eq!(
            log.active()
                .map(|t| (t.id.as_str(), t.transferred_bytes))
                .collect::<Vec<_>>(),
            [("t2", 0), ("t1", 500)]
        );
        assert_eq!(
            log.history(FileTransferFilter::All).count(),
            MAX_TRANSFER_HISTORY
        );
        let mut notified = false;
        log.apply_event(transfer("t1", "done", 1000), |_| notified = true);
        assert!(notified);
        assert_eq!(
            log.history(FileTransferFilter::All).next().unwrap().id,
            "t1"
        );
        assert_eq!(
            log.history(FileTransferFilter::All).count(),
            MAX_TRANSFER_HISTORY
        );
    }

    #[test]
    fn reconcile_updates_readiness_and_download_dir() {
        let mut state = AppState::new();
        let snap = FileTransfersSnapshot {
            ready: true,
            ready_device_ids: vec!["dev-1".into()],
            download_dir: "/home/user/Downloads/OPlusConnect".into(),
            transfers: vec![transfer("t1", "done", 1000)],
        };
        assert!(state.reconcile_file_share(Ok(snap.clone()), true));
        assert!(state.file_share_ready);
        assert!(state.is_file_share_ready("DEV-1"));
        assert!(!state.is_file_share_ready("dev-2"));
        assert_eq!(
            state.download_dir.as_deref(),
            Some("/home/user/Downloads/OPlusConnect")
        );
        assert!(!state.reconcile_file_share(Ok(snap.clone()), true));

        let stale = FileTransfersSnapshot {
            download_dir: "/home/user/OldDir".into(),
            ..snap
        };
        assert!(!state.reconcile_file_share(Ok(stale), false));
        assert_eq!(
            state.download_dir.as_deref(),
            Some("/home/user/Downloads/OPlusConnect")
        );

        assert!(state.reconcile_file_share(Err("daemon unavailable".into()), true));
        assert!(!state.file_share_ready);
        assert!(!state.is_file_share_ready("dev-1"));
        assert!(!state.reconcile_file_share(Err("daemon unavailable".into()), true));
    }

    #[test]
    fn a_disconnected_recipient_is_never_substituted() {
        let mut state = AppState::new();
        for id in ["a", "b"] {
            state.known_devices.push(DeviceInfo {
                device_id: id.into(),
                is_connected: true,
                ..Default::default()
            });
            state.file_share_ready_devices.push(id.into());
        }
        assert!(state.can_send_to("A"));
        state.mark_device_disconnected("a");
        assert!(!state.can_send_to("a"));
        assert!(state.can_send_to("B"));
        state.file_share_ready_devices.clear();
        assert!(!state.can_send_to("B"));
    }

    #[test]
    fn independent_tasks_recover_from_lost_events_in_either_order() {
        let mut log = TransferLog::default();
        let before = Instant::now();
        log.apply_event(transfer("a", "sending", 800), |_| unreachable!());
        log.apply_event(transfer("c", "waiting", 0), |_| unreachable!());
        log.reconcile(
            vec![transfer("b", "done", 1000), transfer("a", "sending", 300)],
            before,
            |_| panic!("historical completion"),
        );
        assert_eq!(
            log.active()
                .map(|t| (t.id.as_str(), t.transferred_bytes))
                .collect::<Vec<_>>(),
            [("c", 0), ("a", 800)]
        );
        assert_eq!(log.history(FileTransferFilter::All).next().unwrap().id, "b");
        for record in [
            transfer("b", "sending", 400),
            transfer("a", "sending", 800),
            transfer("a", "sending", 700),
            transfer("a", "waiting", 0),
        ] {
            assert_eq!(
                log.apply_event(record, |_| unreachable!()),
                TransferChange::None
            );
        }
        let later = Instant::now() + std::time::Duration::from_secs(1);
        log.reconcile(vec![transfer("b", "done", 1000)], later, |_| unreachable!());
        assert_eq!(log.active().len(), 0);
        assert_eq!(
            log.history(FileTransferFilter::All).next().unwrap().state,
            "done"
        );
    }

    #[test]
    fn completion_notifies_exactly_once_regardless_of_transport_or_outage() {
        for state in ["done", "cancelled", "failed"] {
            for first_poll in [false, true] {
                let mut log = TransferLog::default();
                let mut progress = transfer("a", "sending", 500);
                progress.revision = 2;
                let mut terminal = transfer("a", state, 1000);
                terminal.revision = 3;
                let mut notices = Vec::new();
                let mut notify = |item: &FileTransferRecord| notices.push(item.state.clone());
                let before = Instant::now();
                log.reconcile(vec![transfer("past", "done", 1000)], before, &mut notify);
                log.apply_event(progress.clone(), &mut notify);
                if first_poll {
                    log.reconcile(vec![terminal.clone()], before, &mut notify);
                }
                log.apply_event(terminal.clone(), &mut notify);
                log.reconcile(vec![progress.clone()], before, &mut notify);
                log.reconcile(vec![terminal.clone()], Instant::now(), &mut notify);
                log.apply_event(progress, &mut notify);
                assert_eq!(notices, [state]);
                assert_eq!(log.history(FileTransferFilter::All).next(), Some(&terminal));
                assert_eq!(log.active().len(), 0);
            }
        }
    }

    #[test]
    fn higher_revision_wins_even_when_event_arrived_during_poll() {
        let mut log = TransferLog::default();
        let before = Instant::now();
        let mut later = transfer("id", "sending", 800);
        later.revision = 8;
        let mut early = transfer("id", "sending", 500);
        early.revision = 2;
        log.apply_event(early.clone(), |_| unreachable!());
        log.reconcile(vec![later], before, |_| unreachable!());
        assert_eq!(
            log.apply_event(early, |_| unreachable!()),
            TransferChange::None
        );
        assert_eq!(log.active().next().unwrap().transferred_bytes, 800);
    }

    #[test]
    fn a_short_transfer_missed_by_the_event_stream_is_not_silent_after_startup() {
        let mut log = TransferLog::default();
        let initial = transfer("history", "done", 1000);
        log.reconcile(vec![initial.clone()], Instant::now(), |_| unreachable!());
        let new = transfer("new", "done", 1000);
        let mut alerts = Vec::new();
        log.reconcile(vec![new.clone(), initial], Instant::now(), |item| {
            alerts.push(item.id.clone())
        });
        log.apply_event(new, |_| unreachable!());
        assert_eq!(alerts, ["new"]);
    }

    #[test]
    fn poll_started_before_completion_cannot_resurrect_a_transfer() {
        let mut log = TransferLog::default();
        let before = Instant::now();
        log.apply_event(transfer("a", "done", 1000), |_| {});
        log.reconcile(
            vec![transfer("a", "sending", 300)],
            before,
            |_| unreachable!(),
        );
        assert_eq!(
            log.history(FileTransferFilter::All).next().unwrap().state,
            "done"
        );
    }
}
