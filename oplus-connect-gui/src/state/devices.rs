use super::{AppState, DeviceInfo, DiscoveredDevice, RemoteDevicePayload};
use std::net::Ipv4Addr;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HubDevice {
    pub device: DeviceInfo,
    pub is_saved: bool,
    pub is_nearby: bool,
    pub discovered_port: Option<u16>,
}

/// Collected once per batch on a background worker. Device state and its reducer
/// must never shell out to `ip` or read the machine-id on the foreground thread.
pub(crate) struct LocalDeviceInfo {
    pdid: String,
    addresses: Vec<Ipv4Addr>,
}

impl LocalDeviceInfo {
    pub(crate) fn discover() -> Self {
        use oplus_connect_daemon::net_utils::{pdid, private_interface_ips};
        Self {
            pdid: pdid(),
            addresses: private_interface_ips(),
        }
    }

    fn is_peer(&self, id: &str) -> bool {
        !id.is_empty() && !id.eq_ignore_ascii_case(&self.pdid)
    }

    fn is_local_address(&self, address: &str) -> bool {
        address
            .trim()
            .parse::<Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback() || self.addresses.contains(&ip))
    }

    pub(crate) fn sanitize_device(&self, device: &mut DeviceInfo) -> bool {
        if device
            .ip_address
            .as_deref()
            .is_some_and(|address| address.trim().is_empty() || self.is_local_address(address))
        {
            device.ip_address = None;
        }
        self.is_peer(&device.device_id)
    }

    pub(crate) fn sanitize_remote(&self, remote: &mut Option<RemoteDevicePayload>) {
        if let Some(payload) = remote {
            if !self.is_peer(&payload.device_id) {
                *remote = None;
            } else if self.is_local_address(&payload.device_address) {
                payload.device_address.clear();
            }
        }
    }

    pub(crate) fn sanitize_discovered(&self, device: &DiscoveredDevice) -> bool {
        self.is_peer(&device.device_id)
            && !device.ip_address.trim().is_empty()
            && !self.is_local_address(&device.ip_address)
    }
}

impl DeviceInfo {
    fn from_remote(remote: &RemoteDevicePayload) -> Self {
        Self {
            device_id: remote.device_id.clone(),
            device_name: remote.device_name.clone(),
            device_model: remote.device_model.clone(),
            device_type: remote.device_type.clone(),
            brand: remote.brand.clone(),
            os_version: remote.os_version.clone(),
            battery: remote.battery_level,
            is_charging: remote.battery_charging,
            connect_type: remote.connect_type.clone(),
            ip_address: (!remote.device_address.trim().is_empty())
                .then(|| remote.device_address.clone()),
            is_connected: true,
            last_seen: 0,
        }
    }

    fn same_cache_fields(&self, other: &Self) -> bool {
        self.device_id == other.device_id
            && self.device_name == other.device_name
            && self.device_model == other.device_model
            && self.device_type == other.device_type
            && self.brand == other.brand
            && self.os_version == other.os_version
            && self.connect_type == other.connect_type
            && self.ip_address == other.ip_address
            && self.is_connected == other.is_connected
    }

    fn same_battery(&self, other: &Self) -> bool {
        self.battery == other.battery && self.is_charging == other.is_charging
    }

    fn disconnect(&mut self) {
        self.is_connected = false;
        self.battery = 0;
        self.is_charging = false;
    }
}

impl AppState {
    /// `/devices` is sampled before `/get_remote_device`. Fold the newer
    /// observation into the list before applying either to the cache. A failed
    /// list tells us nothing about the other peers' connection state.
    pub(crate) fn reconcile_devices(
        &mut self,
        devices: Option<Vec<DeviceInfo>>,
        remote: Result<Option<RemoteDevicePayload>, String>,
    ) -> bool {
        let complete = devices.is_some();
        let mut live = devices.unwrap_or_default();
        live.retain(|d| d.is_connected);
        // Fold the newer single-device observation into the list before
        // applying either to the cache. The list remains the source of truth
        // for how many devices are connected; there is no "current" device.
        if let Ok(Some(r)) = &remote {
            let incoming = DeviceInfo::from_remote(r);
            if let Some(known) = live
                .iter_mut()
                .find(|d| d.device_id.eq_ignore_ascii_case(&incoming.device_id))
            {
                *known = incoming;
            } else {
                live.push(incoming);
            }
        }
        self.apply_device_list(live, complete)
    }

    fn apply_device_list(&mut self, live: Vec<DeviceInfo>, complete: bool) -> bool {
        let mut changed = false;
        if complete {
            for known in &mut self.known_devices {
                if known.is_connected
                    && !live
                        .iter()
                        .any(|d| d.device_id.eq_ignore_ascii_case(&known.device_id))
                {
                    known.disconnect();
                    self.known_devices_dirty = true;
                    changed = true;
                }
            }
        }
        let seen = chrono::Utc::now().timestamp();
        for device in live {
            changed |= self.upsert_device(device, seen);
        }
        if changed {
            self.sort_known_devices();
        }
        changed
    }

    /// The producer has checked that this is a connected peer.
    pub(crate) fn remember_connected_device(&mut self, device: DeviceInfo) -> bool {
        let changed = self.upsert_device(device, chrono::Utc::now().timestamp());
        if changed {
            self.sort_known_devices();
        }
        changed
    }

    fn upsert_device(&mut self, mut incoming: DeviceInfo, seen: i64) -> bool {
        if let Some(known) = self
            .known_devices
            .iter_mut()
            .find(|k| k.device_id.eq_ignore_ascii_case(&incoming.device_id))
        {
            if known.same_cache_fields(&incoming) {
                let changed = !known.same_battery(&incoming);
                known.battery = incoming.battery;
                known.is_charging = incoming.is_charging;
                known.last_seen = seen;
                return changed;
            }
            incoming.last_seen = seen;
            *known = incoming;
        } else {
            incoming.last_seen = seen;
            self.known_devices.push(incoming);
        }
        self.known_devices_dirty = true;
        true
    }

    pub(crate) fn mark_device_disconnected(&mut self, device_id: &str) {
        if let Some(device) = self
            .known_devices
            .iter_mut()
            .find(|device| device.is_connected && device.device_id.eq_ignore_ascii_case(device_id))
        {
            device.disconnect();
            self.known_devices_dirty = true;
            self.sort_known_devices();
        }
    }

    pub(crate) fn reconcile_discovered_devices(
        &mut self,
        mut incoming: Vec<DiscoveredDevice>,
    ) -> bool {
        incoming.sort_by(|left, right| {
            left.device_id
                .to_ascii_uppercase()
                .cmp(&right.device_id.to_ascii_uppercase())
        });
        incoming.dedup_by(|left, right| left.device_id.eq_ignore_ascii_case(&right.device_id));

        let mut changed = false;

        // Refresh saved offline devices when active discovery sees them at a
        // newer LAN address (e.g. after DHCP lease renewal).
        for discovered in &incoming {
            if let Some(known) = self.known_devices.iter_mut().find(|device| {
                !device.is_connected && device.device_id.eq_ignore_ascii_case(&discovered.device_id)
            }) {
                let mut updated = false;
                if known.ip_address.as_deref() != Some(discovered.ip_address.as_str()) {
                    known.ip_address = Some(discovered.ip_address.clone());
                    updated = true;
                }
                if known.device_name.trim().is_empty() && !discovered.device_name.trim().is_empty()
                {
                    known.device_name = discovered.device_name.clone();
                    updated = true;
                }
                if known.device_type.trim().is_empty() && !discovered.device_type.trim().is_empty()
                {
                    known.device_type = discovered.device_type.clone();
                    updated = true;
                }
                if updated {
                    self.known_devices_dirty = true;
                    changed = true;
                }
            }
        }

        let same_visible = self.discovered_devices.len() == incoming.len()
            && self
                .discovered_devices
                .iter()
                .zip(incoming.iter())
                .all(|(a, b)| {
                    a.device_id.eq_ignore_ascii_case(&b.device_id)
                        && a.device_name == b.device_name
                        && a.device_type == b.device_type
                        && a.ip_address == b.ip_address
                        && a.port == b.port
                });
        if !same_visible {
            self.discovered_devices = incoming;
            changed = true;
        } else {
            // Still update `last_seen` timestamps without forcing a repaint.
            self.discovered_devices = incoming;
        }
        if changed {
            self.hub.take();
        }
        changed
    }

    /// Unified list for the Devices hub: connected devices first, then nearby
    /// LAN-discovered peers (both saved and newly discovered), then offline saved peers.
    pub(crate) fn hub_devices(&self) -> &[HubDevice] {
        self.hub.get_or_init(|| self.build_hub())
    }

    fn build_hub(&self) -> Vec<HubDevice> {
        let mut items: Vec<HubDevice> =
            Vec::with_capacity(self.known_devices.len() + self.discovered_devices.len());

        for known in &self.known_devices {
            let matched = self
                .discovered_devices
                .iter()
                .find(|d| d.device_id.eq_ignore_ascii_case(&known.device_id));
            let mut device = known.clone();
            if let Some(nearby) = matched
                && !device.is_connected
            {
                device.ip_address = Some(nearby.ip_address.clone());
                if device.device_name.trim().is_empty() {
                    device.device_name = nearby.device_name.clone();
                }
                if device.device_type.trim().is_empty() {
                    device.device_type = nearby.device_type.clone();
                }
            }
            items.push(HubDevice {
                device,
                is_saved: true,
                is_nearby: matched.is_some(),
                discovered_port: matched.map(|d| d.port).filter(|&p| p != 0),
            });
        }

        for nearby in &self.discovered_devices {
            if items.iter().any(|item| {
                item.device
                    .device_id
                    .eq_ignore_ascii_case(&nearby.device_id)
            }) {
                continue;
            }
            items.push(HubDevice {
                device: DeviceInfo {
                    device_id: nearby.device_id.clone(),
                    device_name: nearby.device_name.clone(),
                    device_model: String::new(),
                    device_type: nearby.device_type.clone(),
                    brand: String::new(),
                    os_version: String::new(),
                    battery: 0,
                    is_charging: false,
                    connect_type: "wifi".to_string(),
                    ip_address: Some(nearby.ip_address.clone()),
                    is_connected: false,
                    last_seen: nearby.last_seen as i64,
                },
                is_saved: false,
                is_nearby: true,
                discovered_port: (nearby.port != 0).then_some(nearby.port),
            });
        }

        items.sort_by(|left, right| {
            right
                .device
                .is_connected
                .cmp(&left.device.is_connected)
                .then_with(|| right.is_nearby.cmp(&left.is_nearby))
                .then_with(|| right.is_saved.cmp(&left.is_saved))
                .then_with(|| right.device.last_seen.cmp(&left.device.last_seen))
                .then_with(|| left.device.device_id.cmp(&right.device.device_id))
        });

        items
    }

    pub(crate) fn restore_devices(&mut self, devices: Vec<DeviceInfo>) {
        self.known_devices = devices;
        self.hub.take();
    }

    pub(crate) fn forget_device(&mut self, id: &str) -> bool {
        let len = self.known_devices.len();
        self.known_devices
            .retain(|device| !device.device_id.eq_ignore_ascii_case(id));
        if len == self.known_devices.len() {
            return false;
        }
        self.hub.take();
        self.known_devices_dirty = true;
        true
    }

    pub(crate) fn selected_hub_index(&self) -> Option<usize> {
        let devices = self.hub_devices();
        self.selected_device_id
            .as_deref()
            .and_then(|id| {
                devices
                    .iter()
                    .position(|item| item.device.device_id.eq_ignore_ascii_case(id))
            })
            .or_else(|| (!devices.is_empty()).then_some(0))
    }

    pub(crate) fn toolbar_key(&self) -> Option<String> {
        if self.active_tab != super::NavTab::DeviceDetail || self.device_actions_collapsed {
            return None;
        }
        let device = &self.hub_devices()[self.selected_hub_index()?].device;
        Some(format!("toolbar:{}", device.device_id.to_ascii_uppercase()))
    }

    pub(crate) fn collapse_toolbar(&mut self) -> bool {
        if self.active_tab != super::NavTab::DeviceDetail
            || self.device_actions_collapsed
            || self.hub_devices().is_empty()
        {
            return false;
        }
        self.device_actions_collapsed = true;
        true
    }

    fn sort_known_devices(&mut self) {
        self.hub.take();
        self.known_devices.sort_by(|left, right| {
            right
                .is_connected
                .cmp(&left.is_connected)
                .then_with(|| right.last_seen.cmp(&left.last_seen))
                .then_with(|| left.device_id.cmp(&right.device_id))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(id: &str) -> DeviceInfo {
        DeviceInfo {
            device_id: id.into(),
            device_type: "phone".into(),
            is_connected: true,
            ..Default::default()
        }
    }

    fn remote(id: &str) -> RemoteDevicePayload {
        RemoteDevicePayload {
            device_id: id.into(),
            device_name: "Current name".into(),
            device_model: String::new(),
            device_type: "phone".into(),
            brand: String::new(),
            os_version: String::new(),
            battery_level: 79,
            battery_charging: false,
            connect_type: "wlan".into(),
            lan_ip: "192.168.1.2:10150".into(),
            local_ip: "192.168.1.1:0".into(),
            device_address: "192.168.1.2".into(),
            support_link_change: true,
        }
    }

    #[test]
    fn disconnect_leaves_other_peers_online_and_waits_for_the_dial_outcome() {
        let mut state = AppState::new();
        state.known_devices = vec![peer("a"), peer("b")];
        state.connect_pending = Some("a".into());
        state.mark_device_disconnected("A");
        assert_eq!(state.known_devices[0].device_id, "b");
        assert!(state.known_devices[0].is_connected);
        assert!(!state.known_devices[1].is_connected);
        assert!(!state.take_pending_connect("B"));
        assert!(state.take_pending_connect("A"));
    }

    #[test]
    fn mixed_poll_uses_final_identity_and_reports_secondary_changes() {
        let mut state = AppState::new();
        let mut a = peer("A");
        let b = peer("B");
        let poll = |s: &mut AppState, list| s.reconcile_devices(Some(list), Ok(Some(remote("B"))));
        assert!(poll(&mut state, vec![b.clone()]));
        assert!(std::mem::take(&mut state.known_devices_dirty));
        assert!(poll(&mut state, vec![a.clone(), b.clone()]));
        assert!(std::mem::take(&mut state.known_devices_dirty));
        assert!(state.known_devices.iter().any(|d| d.device_id == "B"));
        assert!(!poll(&mut state, vec![a.clone(), b.clone()]));
        assert!(!state.known_devices_dirty);

        a.battery = 65;
        a.is_charging = true;
        assert!(poll(&mut state, vec![a.clone(), b.clone()]));
        assert!(!state.known_devices_dirty);
        a.device_type = "tablet".into();
        assert!(poll(&mut state, vec![a.clone(), b]));
        assert!(std::mem::take(&mut state.known_devices_dirty));

        // B arrived after /devices was sampled. It must never flip offline
        // and back online during this poll, even in the persistence queue.
        assert!(!poll(&mut state, vec![a]));
        assert!(!state.known_devices_dirty);
        assert!(poll(&mut state, vec![]));
        assert!(state.known_devices_dirty);
        assert_eq!(state.known_devices[0].device_id, "B");
        assert!(!state.known_devices[1].is_connected);
    }

    #[test]
    fn failed_device_list_preserves_peers_but_empty_list_disconnects_them() {
        let mut state = AppState::new();
        state.reconcile_devices(Some(vec![peer("A"), peer("B")]), Ok(Some(remote("B"))));
        state.known_devices_dirty = false;
        assert!(!state.reconcile_devices(None, Err("IPC unavailable".into())));
        assert!(state.reconcile_devices(None, Ok(Some(remote("A")))));
        assert!(state.known_devices.iter().all(|d| d.is_connected));
        assert!(state.reconcile_devices(Some(vec![]), Err("IPC unavailable".into())));
        assert!(state.known_devices.iter().all(|d| !d.is_connected));
    }

    #[test]
    fn list_and_remote_filter_the_local_identity_and_reconnect_address() {
        let local = LocalDeviceInfo {
            pdid: "HOST".into(),
            addresses: vec!["192.168.1.2".parse().unwrap()],
        };
        assert!(!local.sanitize_device(&mut peer("hOsT")));
        let mut payload = Some(remote("host"));
        local.sanitize_remote(&mut payload);
        assert!(payload.is_none());
        let mut payload = Some(remote("A"));
        let mut device = DeviceInfo::from_remote(payload.as_ref().unwrap());
        assert!(local.sanitize_device(&mut device));
        local.sanitize_remote(&mut payload);
        assert!(device.ip_address.is_none());
        assert_eq!(device, DeviceInfo::from_remote(&payload.unwrap()));
        device.ip_address = Some("192.168.1.3".into());
        assert!(local.sanitize_device(&mut device));
        assert_eq!(device.ip_address.as_deref(), Some("192.168.1.3"));
    }

    #[test]
    fn implicit_selection_collapses_and_reacts_to_device_changes() {
        let mut state = AppState::new();
        state.remember_connected_device(peer("a"));
        assert_eq!(state.toolbar_key().as_deref(), Some("toolbar:A"));
        assert!(state.collapse_toolbar());
        assert!(state.toolbar_key().is_none());
        state.mark_device_disconnected("a");
        assert!(!state.hub_devices()[0].device.is_connected);
        assert!(state.forget_device("A"));
        assert!(state.hub_devices().is_empty());
    }
    #[test]
    fn discovered_devices_merge_into_hub_and_refresh_saved_offline_ip() {
        let mut state = AppState::new();
        let mut saved_offline = peer("SAVED1");
        saved_offline.is_connected = false;
        saved_offline.device_name = "Old Phone".into();
        saved_offline.ip_address = Some("192.168.10.50".into());

        let mut saved_offline_away = peer("AWAY1");
        saved_offline_away.is_connected = false;
        saved_offline_away.device_name = "Away Tablet".into();

        let connected = peer("CONN1");
        state.known_devices = vec![connected, saved_offline, saved_offline_away];

        let changed = state.reconcile_discovered_devices(vec![
            DiscoveredDevice {
                device_id: "saved1".into(),
                device_name: "Old Phone".into(),
                device_type: "phone".into(),
                ip_address: "192.168.10.99".into(),
                port: 10152,
                last_seen: 200,
            },
            DiscoveredDevice {
                device_id: "NEW1".into(),
                device_name: "一加 15T".into(),
                device_type: "phone".into(),
                ip_address: "192.168.10.210".into(),
                port: 10155,
                last_seen: 201,
            },
        ]);
        assert!(changed);
        assert!(state.known_devices_dirty);
        assert_eq!(
            state
                .known_devices
                .iter()
                .find(|d| d.device_id == "SAVED1")
                .unwrap()
                .ip_address
                .as_deref(),
            Some("192.168.10.99")
        );
        // Transient discovered peer must NOT be added to persisted known_devices.
        assert!(!state.known_devices.iter().any(|d| d.device_id == "NEW1"));

        let hub = state.hub_devices();
        assert_eq!(hub.len(), 4);
        assert_eq!(hub[0].device.device_id, "CONN1");
        assert!(hub[0].device.is_connected);
        assert_eq!(hub[1].device.device_id, "SAVED1");
        assert!(hub[1].is_saved && hub[1].is_nearby);
        assert_eq!(hub[1].discovered_port, Some(10152));
        assert_eq!(hub[2].device.device_id, "NEW1");
        assert!(!hub[2].is_saved && hub[2].is_nearby);
        assert_eq!(hub[2].discovered_port, Some(10155));
        assert_eq!(hub[3].device.device_id, "AWAY1");
        assert!(hub[3].is_saved && !hub[3].is_nearby);
    }
}
