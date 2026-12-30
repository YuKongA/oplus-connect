use super::*;

use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::UnixStream,
};

// Poll faster until /status proves the daemon is serving.
const STARTUP_POLL_INTERVAL: Duration = Duration::from_millis(400);
const STEADY_POLL_INTERVAL: Duration = Duration::from_secs(2);

pub(super) fn start_service(tx: mpsc::Sender<AppEvent>, initial_download_dir: Option<String>) {
    // Mark startup as owned before spawning: quit must join even a service
    // which hasn't yet acquired its IPC socket or published a handle.
    let mut slot = IN_PROCESS_DAEMON.lock().unwrap_or_else(|p| p.into_inner());
    *slot = Some(TOKIO_RT.spawn(async move {
        let daemon_state = oplus_connect_daemon::state::AppState::new_with_persisted_blocklist();
        if let Some(dir) = initial_download_dir
            && let Err(error) = daemon_state
                .file_share
                .set_download_dir(Some(std::path::PathBuf::from(dir)))
        {
            warn!("Ignoring persisted download directory: {error}");
        }
        let (result, handle) = match oplus_connect_daemon::start_daemon_service(daemon_state).await
        {
            // None means another daemon owns the runtime directory.
            Ok(handle) => (Ok(()), handle),
            Err(error) => (Err(error.to_string()), None),
        };
        let _ = tx.send(AppEvent::DaemonStartup(result)).await;
        handle
    }));
}

pub(super) fn start_daemon_poller(tx: mpsc::Sender<AppEvent>) -> tokio::task::JoinHandle<()> {
    let client = DaemonClient::new();

    TOKIO_RT.spawn(async move {
        loop {
            let devices_requested_at = Instant::now();
            let status = client.get_status().await.map_err(|e| e.to_string());
            let reachable = status.is_ok();
            let mut devices = client.get_devices().await.map_err(|e| e.to_string());
            let mut remote = client.get_remote_device().await.map_err(|e| e.to_string());
            let mut discovered_devices = if reachable {
                client
                    .get_discovered_devices()
                    .await
                    .map_err(|e| e.to_string())
            } else {
                Err("daemon unavailable".to_string())
            };
            let transfers_requested_at = Instant::now();
            let file_transfers = if reachable {
                client.get_file_transfers().await.map_err(|e| e.to_string())
            } else {
                Err("daemon unavailable".to_string())
            };
            if devices.as_ref().is_ok_and(|list| !list.is_empty())
                || matches!(remote, Ok(Some(_)))
                || discovered_devices
                    .as_ref()
                    .is_ok_and(|list| !list.is_empty())
            {
                let Ok(local) = tokio::task::spawn_blocking(state::LocalDeviceInfo::discover).await
                else {
                    warn!("Device identity lookup failed");
                    continue;
                };
                if let Ok(list) = &mut devices {
                    list.retain_mut(|d| local.sanitize_device(d));
                }
                if let Ok(details) = &mut remote {
                    local.sanitize_remote(details);
                }
                if let Ok(list) = &mut discovered_devices {
                    list.retain(|d| local.sanitize_discovered(d));
                }
            }

            if tx
                .send(AppEvent::DaemonPolled(Box::new(DaemonPollSnapshot {
                    status,
                    devices,
                    devices_requested_at,
                    remote,
                    discovered_devices,
                    transfers_requested_at,
                    file_transfers,
                })))
                .await
                .is_err()
            {
                break;
            }

            let interval = if reachable {
                STEADY_POLL_INTERVAL
            } else {
                STARTUP_POLL_INTERVAL
            };
            tokio::time::sleep(interval).await;
        }
    })
}

async fn requested_device(id: &str, kind: DeviceKind) -> Option<DeviceInfo> {
    let mut peer = DaemonClient::new()
        .get_devices()
        .await
        .ok()?
        .into_iter()
        .find(|d| d.is_connected && d.kind() == kind && d.device_id.eq_ignore_ascii_case(id))?;
    let local = tokio::task::spawn_blocking(state::LocalDeviceInfo::discover)
        .await
        .ok()?;
    local.sanitize_device(&mut peer).then_some(peer)
}

fn decode_notification(
    data: &serde_json::Value,
    icons: &mut icons::NotificationIcons,
) -> NotificationRecord {
    let icon_encoded = data["icon"].as_str();
    let icon = icon_encoded.and_then(|encoded| {
        let image = icons.decode(encoded);
        if image.is_none() {
            warn!("Invalid notification icon ({} bytes base64)", encoded.len());
        }
        image
    });
    let key = data["key"].as_str().unwrap_or_default();
    let pkg = oplus_connect_daemon::state::normalize_notification_package(
        key,
        data["pkg"].as_str().unwrap_or_default(),
    );
    NotificationRecord {
        key: key.into(),
        pkg: pkg.into(),
        label: data["label"].as_str().unwrap_or_default().into(),
        title: data["title"].as_str().unwrap_or_default().into(),
        content: data["content"].as_str().unwrap_or_default().into(),
        icon,
        timestamp: data["timestamp"]
            .as_u64()
            .and_then(|secs| chrono::DateTime::from_timestamp(secs as i64, 0))
            .map(|utc| utc.with_timezone(&chrono::Local))
            .unwrap_or_else(chrono::Local::now),
    }
}

pub(super) fn start_event_stream_listener(
    tx: mpsc::Sender<AppEvent>,
) -> tokio::task::JoinHandle<()> {
    TOKIO_RT.spawn(async move {
        let mut warned = false;
        let mut icons = icons::NotificationIcons::default();
        loop {
            if tx.is_closed() {
                return;
            }
            let Some(socket_path) = DaemonClient::event_socket_path() else {
                if !warned {
                    warned = true;
                    warn!("No private daemon IPC directory; retrying in 3s...");
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            };
            match UnixStream::connect(&socket_path).await {
                Ok(stream) => {
                    info!("Connected to IPC event stream at {:?}", socket_path);
                    if tx.send(AppEvent::EventStreamConnected).await.is_err() {
                        return;
                    }
                    // Phone notifications usually arrive before this stream
                    // connects; load the daemon's stored snapshot first, then
                    // replay buffered live events in order.
                    let requested_at = Instant::now();
                    match DaemonClient::new().get_notifications().await {
                        Ok(stored) => {
                            info!("Loaded {} stored notifications from daemon", stored.len());
                            // The daemon stores newest first; replay oldest first so
                            // same-second timestamps keep the daemon's order.
                            let records: Vec<_> = stored
                                .into_iter()
                                .rev()
                                .map(|item| decode_notification(&item, &mut icons))
                                .collect();
                            if tx
                                .send(AppEvent::NotificationSnapshot {
                                    records,
                                    requested_at,
                                })
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        Err(error) => warn!("Cannot load stored notifications: {error}"),
                    }
                    let reader = BufReader::new(stream);
                    let mut lines = reader.lines();

                    loop {
                        let line = tokio::select! {
                            _ = tx.closed() => return,
                            line = lines.next_line() => line,
                        };
                        let Ok(Some(line)) = line else { break };
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }

                        if let Ok(mut val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                            let event = if val.get("event").and_then(|event| event.as_str())
                                == Some("file_transfer_update")
                            {
                                let Some(data) = val.get_mut("data") else {
                                    continue;
                                };
                                let Ok(record) = serde_json::from_value(data.take()) else {
                                    continue;
                                };
                                AppEvent::Transfer(record)
                            } else if val.get("event").and_then(|event| event.as_str())
                                == Some("tablet_share_request")
                            {
                                let Some(id) = val
                                    .get("device_id")
                                    .and_then(|id| id.as_str())
                                    .filter(|id| !id.is_empty())
                                else {
                                    continue;
                                };
                                let Some(mode @ 0..=2) =
                                    val.get("mode").and_then(|mode| mode.as_u64())
                                else {
                                    continue;
                                };
                                let Some(device) = requested_device(id, DeviceKind::Tablet).await
                                else {
                                    continue;
                                };
                                AppEvent::TabletShareRequest {
                                    device,
                                    mode: mode as u8,
                                }
                            } else if val.get("event").and_then(|event| event.as_str())
                                == Some("phone_cast_request")
                            {
                                let Some(id) = val
                                    .get("device_id")
                                    .and_then(|id| id.as_str())
                                    .filter(|id| !id.is_empty())
                                else {
                                    continue;
                                };
                                let Some(device) = requested_device(id, DeviceKind::Phone).await
                                else {
                                    continue;
                                };
                                AppEvent::PhoneCastRequest { device }
                            } else if val.get("event").and_then(|event| event.as_str())
                                == Some("discovered_devices_updated")
                            {
                                let Some(mut list) = val
                                    .get("data")
                                    .and_then(|data| data.get("devices"))
                                    .and_then(|devices| {
                                        serde_json::from_value::<Vec<DiscoveredDevice>>(
                                            devices.clone(),
                                        )
                                        .ok()
                                    })
                                else {
                                    continue;
                                };
                                if !list.is_empty() {
                                    let Ok(local) = tokio::task::spawn_blocking(
                                        state::LocalDeviceInfo::discover,
                                    )
                                    .await
                                    else {
                                        continue;
                                    };
                                    list.retain(|d| local.sanitize_discovered(d));
                                }
                                AppEvent::DiscoveredDevices(list)
                            } else if val.get("event").and_then(|event| event.as_str())
                                == Some("notification_callback")
                            {
                                let Some(data) = val.get("data") else {
                                    continue;
                                };
                                // Decode before enqueue, on the ordered background stream:
                                // neither source buffers nor late icon jobs reach the UI.
                                AppEvent::Notification(decode_notification(data, &mut icons))
                            } else {
                                AppEvent::IpcMessage(val)
                            };
                            if tx.send(event).await.is_err() {
                                return;
                            }
                        }
                    }
                    // Expirations can be lost across a stream outage.
                    if tx.send(AppEvent::EventStreamDisconnected).await.is_err() {
                        return;
                    }
                }
                Err(err) => {
                    warn!("Cannot connect to event stream: {}. Retrying in 3s...", err);
                }
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    })
}
