use super::{
    AppState, ClipboardFilter, ClipboardRecord, ClipboardSource, NavTab, NotificationRecord,
};
use gpui_kit::{
    App, FocusHandle, KeyDownEvent, ListAlignment, ListOffset, ListState, Pixels, SharedString,
    WeakFocusHandle, Window, px,
};
use std::{cell::RefCell, collections::HashMap};

/// Source indices change on every prepend. Keys identify rows for GPUI's height
/// cache and scroll anchor; indices make rendering a visible row constant-time.
struct Row {
    key: SharedString,
    source_index: usize,
}

struct RowFocus {
    handle: FocusHandle,
    index: usize,
}

struct Projection {
    rows: Vec<Row>,
    scratch: Vec<Row>,
    focus: HashMap<SharedString, RowFocus>,
    last_focus: Option<WeakFocusHandle>,
    dirty: bool,
    filter: ClipboardFilter,
    query: String,
    rem_size: Option<Pixels>,
}

impl Projection {
    fn focused_index(&self, window: &Window, cx: &App) -> Option<usize> {
        let focused = window.focused(cx)?;
        self.focus
            .values()
            .find(|row| row.handle.contains(&focused, window))
            .map(|row| row.index)
    }

    fn reconcile_focus(&mut self, window: &mut Window, cx: &mut App) {
        let focused = self.focused_index(window, cx);
        for (index, row) in self.scratch.iter().enumerate() {
            if let Some(existing) = self.focus.get_mut(&row.key) {
                existing.index = index;
            } else {
                // Explicitly tracked handles supply their own tab-stop flag.
                self.focus.insert(
                    row.key.clone(),
                    RowFocus {
                        handle: cx.focus_handle().tab_stop(true),
                        index,
                    },
                );
            }
        }
        self.focus
            .retain(|key, row| self.scratch.get(row.index).is_some_and(|r| r.key == *key));

        // Keep the actual focused control (including a child button) when a
        // record moves. If it disappeared, prefer its next surviving sibling,
        // never an unrelated incoming record that now occupies the same slot.
        if let Some(ix) = focused
            && !self.focus.contains_key(&self.rows[ix].key)
        {
            let neighbor = self.rows[ix + 1..]
                .iter()
                .chain(self.rows[..ix].iter().rev())
                .find_map(|row| self.focus.get(&row.key));
            if let Some(row) = neighbor {
                row.handle.focus(window, cx);
            } else {
                window.blur(cx);
            }
        }
    }
}

pub(super) struct HistoryList {
    native: ListState,
    projection: RefCell<Projection>,
}

impl Default for HistoryList {
    fn default() -> Self {
        Self {
            native: ListState::new(0, ListAlignment::Top, px(150.)),
            projection: RefCell::new(Projection {
                rows: Vec::new(),
                scratch: Vec::new(),
                focus: HashMap::new(),
                last_focus: None,
                dirty: true,
                filter: ClipboardFilter::All,
                query: String::new(),
                rem_size: None,
            }),
        }
    }
}

impl HistoryList {
    pub(super) fn invalidate(&mut self) {
        self.projection.get_mut().dirty = true;
    }

    pub(super) fn invalidate_row(&mut self, key: &SharedString) {
        let p = self.projection.get_mut();
        p.dirty = true;
        // An update to a notification at the head need not change its position
        // or count, but its new title/body can wrap to a different height.
        if let Some(ix) = p.rows.iter().position(|row| &row.key == key) {
            self.native.remeasure_items(ix..ix + 1);
        }
    }

    fn prepare(
        &self,
        filter: ClipboardFilter,
        query: &str,
        window: &mut Window,
        cx: &mut App,
        fill: impl FnOnce(&str, &mut Vec<Row>),
    ) -> ListState {
        let p = &mut *self.projection.borrow_mut();
        let query = query.trim();
        if p.dirty || p.filter != filter || p.query != query {
            fill(&query.to_lowercase(), &mut p.scratch);
            p.reconcile_focus(window, cx);
            reconcile(&self.native, &p.rows, &p.scratch, &p.focus);
            std::mem::swap(&mut p.rows, &mut p.scratch);
            p.scratch.clear();
            p.dirty = false;
            p.filter = filter;
            if p.query != query {
                query.clone_into(&mut p.query);
            }
        }
        // List itself invalidates wrap measurements when its content width changes.
        let rem_size = window.rem_size();
        if p.rem_size
            .replace(rem_size)
            .is_some_and(|prev| prev != rem_size)
        {
            self.native.remeasure();
        }
        // Tab can land on a clipped row or one of its buttons. Only reveal on
        // focus changes: scrolling or a background prepend must not snap back.
        let focused = window.focused(cx).map(|handle| handle.downgrade());
        if p.last_focus != focused {
            p.last_focus = focused;
            if window.last_input_was_keyboard()
                && let Some(index) = p.focused_index(window, cx)
            {
                self.reveal(index);
            }
        }
        self.native.clone()
    }

    fn row(&self, ix: usize) -> (usize, FocusHandle) {
        let p = self.projection.borrow();
        let row = &p.rows[ix];
        (row.source_index, p.focus[&row.key].handle.clone())
    }

    fn reveal(&self, index: usize) {
        // Unknown heights cannot be summed reliably, and oversized notifications
        // need their header (including delete), not their last line, in view.
        if self
            .native
            .bounds_for_item(index)
            .is_none_or(|bounds| bounds.size.height > self.native.viewport_bounds().size.height)
        {
            self.native.scroll_to(ListOffset {
                item_ix: index,
                offset_in_item: px(0.),
            });
        } else {
            self.native.scroll_to_reveal_item(index);
        }
    }
}

fn reconcile(list: &ListState, old: &[Row], new: &[Row], focus: &HashMap<SharedString, RowFocus>) {
    let prefix = old
        .iter()
        .zip(new)
        .take_while(|(a, b)| a.key == b.key)
        .count();
    if prefix == old.len() && prefix == new.len() {
        return;
    }
    let top = list.logical_scroll_top();
    let old_anchor = old.get(top.item_ix);
    // At capacity, an insert drops the oldest row. Remove that tail first so
    // the normal prefix/suffix splice keeps every surviving row's measurement.
    let old_end = new
        .last()
        .and_then(|last| old.iter().rposition(|r| r.key == last.key))
        .map_or(old.len(), |ix| ix + 1);
    if old_end < old.len() {
        list.splice(old_end..old.len(), 0);
    }
    let suffix = old[prefix..old_end]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a.key == b.key)
        .count();
    if prefix + suffix != old_end || prefix + suffix != new.len() {
        list.splice_focusable(
            prefix..old_end - suffix,
            new[prefix..new.len() - suffix]
                .iter()
                .map(|row| Some(focus[&row.key].handle.clone())),
        );
    }
    // Stay pinned to newest at the top. Else keep the same record AND pixel
    // offset across prepends, filters and moves even inside the spliced range.
    let target = if top == ListOffset::default() {
        Some(top)
    } else {
        old_anchor
            .and_then(|anchor| new.iter().position(|r| r.key == anchor.key))
            .map(|item_ix| ListOffset { item_ix, ..top })
    };
    if let Some(target) = target
        && list.logical_scroll_top() != target
    {
        list.scroll_to(target);
    }
}

impl AppState {
    pub(crate) fn clipboard_list_state(&self, window: &mut Window, cx: &mut App) -> ListState {
        self.clipboard_list.prepare(
            self.clipboard_filter,
            &self.search_query,
            window,
            cx,
            |q, rows| {
                for (source_index, record) in self.clipboard_history.iter().enumerate() {
                    let include = match self.clipboard_filter {
                        ClipboardFilter::All => true,
                        ClipboardFilter::Favorites => record.is_favorite,
                        ClipboardFilter::Local => matches!(record.source, ClipboardSource::Local),
                        ClipboardFilter::Remote => {
                            matches!(record.source, ClipboardSource::Remote { .. })
                        }
                    };
                    if include && (q.is_empty() || record.content.to_lowercase().contains(q)) {
                        rows.push(Row {
                            key: record.id.clone(),
                            source_index,
                        });
                    }
                }
            },
        )
    }

    pub(crate) fn clipboard_row(&self, index: usize) -> (&ClipboardRecord, FocusHandle) {
        let (source, focus) = self.clipboard_list.row(index);
        (&self.clipboard_history[source], focus)
    }

    pub(crate) fn notification_list_state(&self, window: &mut Window, cx: &mut App) -> ListState {
        self.notification_list.prepare(
            ClipboardFilter::All,
            &self.search_query,
            window,
            cx,
            |q, rows| {
                for (source_index, record) in self.notification_history.iter().enumerate() {
                    if self.is_notification_blocked(&record.pkg) {
                        continue;
                    }
                    if q.is_empty()
                        || record.title.to_lowercase().contains(q)
                        || record.content.to_lowercase().contains(q)
                        || record.label.to_lowercase().contains(q)
                    {
                        rows.push(Row {
                            key: record.key.clone(),
                            source_index,
                        });
                    }
                }
            },
        )
    }

    pub(crate) fn notification_row(&self, index: usize) -> (&NotificationRecord, FocusHandle) {
        let (source, focus) = self.notification_list.row(index);
        (&self.notification_history[source], focus)
    }

    pub(crate) fn history_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        if event.keystroke.modifiers.modified()
            || !matches!(key, "up" | "down" | "delete" | "backspace")
        {
            return false;
        }
        let list = match self.active_tab {
            NavTab::Clipboard => &self.clipboard_list,
            NavTab::Notifications => &self.notification_list,
            _ => return false,
        };
        let mut p = list.projection.borrow_mut();
        let Some(index) = p.focused_index(window, cx) else {
            return false;
        };
        if matches!(key, "up" | "down") {
            let target = if key == "up" {
                index.saturating_sub(1)
            } else {
                (index + 1).min(p.rows.len() - 1)
            };
            let handle = &p.focus[&p.rows[target].key].handle;
            handle.focus(window, cx);
            p.last_focus = Some(handle.downgrade());
            list.reveal(target);
        } else if !event.is_held {
            let key = p.rows[index].key.clone();
            drop(p);
            self.clear_confirm();
            if self.active_tab == NavTab::Clipboard {
                self.delete_clipboard_record(&key);
            } else {
                self.delete_notification_by_key(&key);
                self.pending_notification_delete = Some(key.to_string());
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{Keystroke, TestAppContext};

    fn with_window(test: impl FnOnce(&mut Window, &mut App)) {
        TestAppContext::single().add_empty_window().update(test);
    }

    fn key(name: &'static str) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke::parse(name).unwrap(),
            is_held: false,
            prefer_character_input: false,
        }
    }

    #[test]
    fn blank_and_immediate_duplicate_clipboards_do_not_change_history() {
        let mut app = AppState::new();
        assert!(!app.add_clipboard_record(" \n\t", true, None, None));
        assert!(app.add_clipboard_record(" 中🦀 ", false, Some("A"), Some("一加 15T")));
        let original_id = app.clipboard_history[0].id.clone();
        assert!(!app.add_clipboard_record(" 中🦀 ", true, None, None));
        let row = &app.clipboard_history[0];
        assert_eq!(row.id, original_id);
        assert_eq!(row.content, " 中🦀 ");
        assert_eq!(row.char_count, 4);
        assert!(
            matches!(&row.source, ClipboardSource::Remote { name: Some(name), .. } if name.as_str() == "一加 15T")
        );
        assert_eq!(app.clipboard_history.len(), 1);
    }

    #[test]
    fn identical_clipboards_keep_distinct_senders_and_suppress_repeats() {
        let mut app = AppState::new();
        app.known_devices.push(crate::state::DeviceInfo {
            device_id: "B".into(),
            device_name: "一加平板 2 Pro".into(),
            ..Default::default()
        });
        assert!(app.add_clipboard_record("same text", true, None, None));
        assert!(app.add_clipboard_record("same text", false, Some("a"), Some("一加 13")));
        assert!(!app.add_clipboard_record("same text", false, Some("A"), None));
        assert!(app.add_clipboard_record("same text", false, Some("b"), None));
        assert!(!app.add_clipboard_record("same text", true, None, None));
        let sources: Vec<_> = app
            .clipboard_history
            .iter()
            .map(|row| &row.source)
            .collect();
        assert_eq!(
            sources,
            [
                &ClipboardSource::Remote {
                    device_id: Some("b".into()),
                    name: Some("一加平板 2 Pro".into()),
                },
                &ClipboardSource::Remote {
                    device_id: Some("a".into()),
                    name: Some("一加 13".into()),
                },
                &ClipboardSource::Local,
            ]
        );
        assert!(app.add_clipboard_record("unknown", false, None, None));
        assert!(matches!(
            &app.clipboard_history[0].source,
            ClipboardSource::Remote {
                device_id: None,
                name: None
            }
        ));
    }

    #[test]
    fn clipboard_projection_handles_filter_changes_and_hidden_prepends() {
        with_window(|window, cx| {
            let mut app = AppState::new();
            app.add_clipboard_record("Local", true, None, None);
            let local = app.clipboard_history[0].id.clone();
            app.add_clipboard_record("Remote", false, Some("B"), Some("平板"));
            app.clipboard_filter = ClipboardFilter::Local;
            let list = app.clipboard_list_state(window, cx);
            assert_eq!(list.item_count(), 1);
            assert_eq!(app.clipboard_row(0).0.id, local);
            let focus = app.clipboard_row(0).1;
            focus.focus(window, cx);
            app.add_clipboard_record("Second remote", false, Some("B"), Some("平板"));
            app.clipboard_list_state(window, cx);
            assert_eq!(app.clipboard_row(0).0.id, local);
            assert_eq!(app.clipboard_row(0).1, focus);
            app.clipboard_filter = ClipboardFilter::Remote;
            app.search_query = " SECOND ".into();
            app.clipboard_list_state(window, cx);
            assert_eq!(list.item_count(), 1);
            assert_eq!(app.clipboard_row(0).0.content, "Second remote");
            assert!(window.focused(cx).is_none());
            app.toggle_clipboard_favorite(&local);
            app.clipboard_filter = ClipboardFilter::Favorites;
            app.search_query.clear();
            app.clear_clipboard_records();
            app.clipboard_list_state(window, cx);
            assert_eq!(list.item_count(), 1);
            assert_eq!(app.clipboard_row(0).0.id, local);
            app.delete_clipboard_record(&local);
            app.clipboard_list_state(window, cx);
            assert_eq!(list.item_count(), 0);
        });
    }

    #[test]
    fn capped_prepend_preserves_the_scrolled_record_and_pins_the_top() {
        with_window(|window, cx| {
            let mut app = AppState::new();
            for n in 0..200 {
                app.add_clipboard_record(&n.to_string(), true, None, None);
            }
            let list = app.clipboard_list_state(window, cx);
            let offset = ListOffset {
                item_ix: 19,
                offset_in_item: px(7.),
            };
            list.scroll_to(offset);
            let (row, focus) = app.clipboard_row(19);
            let anchor = row.id.clone();
            focus.focus(window, cx);
            app.add_clipboard_record("200", true, None, None);
            app.clipboard_list_state(window, cx);
            assert_eq!(list.item_count(), 200);
            assert_eq!(
                list.logical_scroll_top(),
                ListOffset {
                    item_ix: 20,
                    ..offset
                }
            );
            assert_eq!(app.clipboard_row(20).0.id, anchor);
            assert!(app.clipboard_row(20).1.is_focused(window));
            list.scroll_to(ListOffset::default());
            app.add_clipboard_record("201", true, None, None);
            app.clipboard_list_state(window, cx);
            assert_eq!(list.logical_scroll_top(), ListOffset::default());
            assert_eq!(app.clipboard_row(0).0.content, "201");
            assert!(app.clipboard_row(21).1.is_focused(window));
        });
    }

    #[test]
    fn arrows_reveal_unmeasured_rows_and_delete_never_repeats_on_the_next_row() {
        with_window(|window, cx| {
            let mut app = AppState::new();
            app.active_tab = NavTab::Clipboard;
            for value in ["oldest", "middle", "newest"] {
                app.add_clipboard_record(value, true, None, None);
            }
            let list = app.clipboard_list_state(window, cx);
            app.clipboard_row(0).1.focus(window, cx);
            assert!(app.history_key_down(&key("down"), window, cx));
            assert!(app.clipboard_row(1).1.is_focused(window));
            assert_eq!(list.logical_scroll_top().item_ix, 1);
            assert!(!app.history_key_down(&key("enter"), window, cx));
            assert!(!app.history_key_down(&key("shift-delete"), window, cx));
            assert!(app.history_key_down(&key("delete"), window, cx));
            app.clipboard_list_state(window, cx);
            let mut repeat = key("delete");
            repeat.is_held = true;
            assert!(app.history_key_down(&repeat, window, cx));
            assert_eq!(app.clipboard_history.len(), 2);
            assert_eq!(app.clipboard_row(1).0.content, "oldest");
            assert!(app.clipboard_row(1).1.is_focused(window));
            assert!(app.history_key_down(&key("up"), window, cx));
            assert!(app.clipboard_row(0).1.is_focused(window));
            assert_eq!(list.logical_scroll_top(), ListOffset::default());
        });
    }

    #[test]
    fn unblocking_an_app_restores_its_hidden_notifications() {
        let record = |key: &str, pkg: &str| NotificationRecord {
            key: key.into(),
            pkg: pkg.into(),
            title: key.into(),
            label: "App".into(),
            content: "".into(),
            icon: None,
            timestamp: chrono::Local::now(),
        };
        with_window(|window, cx| {
            let mut app = AppState::new();
            app.add_notification_record(record("chat-1", "com.example.chat"));
            app.add_notification_record(record("other-1", "com.example.other"));
            app.notification_blocklist = vec![crate::state::BlockedNotificationApp {
                package: "com.example.chat".into(),
                label: "Chat".into(),
                icon: None,
            }];
            app.refresh_notification_visibility();
            let list = app.notification_list_state(window, cx);
            assert_eq!(list.item_count(), 1);
            assert_eq!(app.notification_row(0).0.key, "other-1");

            app.notification_blocklist.clear();
            app.refresh_notification_visibility();
            app.notification_list_state(window, cx);
            assert_eq!(list.item_count(), 2);
            assert_eq!(app.notification_row(0).0.key, "other-1");
            assert_eq!(app.notification_row(1).0.key, "chat-1");
        });
    }

    #[test]
    fn notification_replacement_reorders_and_updates_filtered_rows_without_losing_anchor() {
        let record = |key: &str, content: &str| NotificationRecord {
            key: key.into(),
            pkg: "".into(),
            title: "标题".into(),
            label: "应用".into(),
            content: content.into(),
            icon: None,
            timestamp: chrono::Local::now(),
        };
        with_window(|window, cx| {
            let mut app = AppState::new();
            app.active_tab = NavTab::Notifications;
            for key in ["a", "b", "c"] {
                app.add_notification_record(record(key, key));
            }
            let list = app.notification_list_state(window, cx);
            let offset = ListOffset {
                item_ix: 1,
                offset_in_item: px(3.),
            };
            app.notification_row(2).1.focus(window, cx);
            app.notification_list_state(window, cx);
            list.scroll_to(offset);
            app.add_notification_record(record("a", "changed\nmultiline"));
            app.notification_list_state(window, cx);
            assert_eq!(list.item_count(), 3);
            assert_eq!(
                list.logical_scroll_top(),
                ListOffset {
                    item_ix: 2,
                    ..offset
                }
            );
            assert_eq!(app.notification_row(2).0.key, "b");
            assert!(app.notification_row(0).1.is_focused(window));
            app.add_notification_record(record("a", "changed again"));
            app.search_query = "AGAIN".into();
            window.set_rem_size(px(18.));
            app.notification_list_state(window, cx);
            assert_eq!(list.item_count(), 1);
            assert_eq!(app.notification_row(0).0.content, "changed again");
            assert!(app.notification_row(0).1.is_focused(window));
            assert!(app.history_key_down(&key("backspace"), window, cx));
            app.notification_list_state(window, cx);
            assert!(window.focused(cx).is_none());
            assert_eq!(list.item_count(), 0);
            assert_eq!(app.notification_history.len(), 2);
            app.search_query.clear();
            app.notification_list_state(window, cx);
            assert_eq!(list.item_count(), 2);
            app.clear_notifications();
            app.notification_list_state(window, cx);
            assert_eq!(list.item_count(), 0);
        });
    }
}
