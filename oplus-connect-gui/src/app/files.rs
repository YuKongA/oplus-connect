use super::*;

use std::path::PathBuf;

impl RootView {
    pub(crate) fn send_paths_to_device(
        &self,
        device_id: String,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.submit_transfer(device_id, paths, None, cx);
    }

    pub(super) fn submit_transfer(
        &self,
        device_id: String,
        paths: Vec<PathBuf>,
        staging: Option<tempfile::TempDir>,
        cx: &mut Context<Self>,
    ) {
        use crate::client::FileSendError;
        if paths.is_empty() {
            return;
        }
        if device_id.trim().is_empty() || !self.state.can_send_to(&device_id) {
            if let Some(directory) = staging {
                TOKIO_RT.spawn_blocking(move || drop(directory));
            }
            self.toast(cx, "file_share.not_ready");
            return;
        }
        let count = paths.len();
        // This task retains the originals until the RPC ends, independently of
        // the view. An accepting daemon already owns separate links by then.
        let sending = TOKIO_RT.spawn(async move {
            let result = DaemonClient::new()
                .send_files(&device_id, &paths, staging.is_some())
                .await;
            if let Some(directory) = staging {
                TOKIO_RT.spawn_blocking(move || drop(directory));
            }
            result
        });
        cx.spawn(async move |this, app| {
            let result = sending
                .await
                .unwrap_or_else(|error| Err(FileSendError::Unconfirmed(error.into())));
            let _ = this.update(app, |view, cx| {
                let locale = Locale::current(cx);
                match result {
                    Ok(_) => {
                        if count == 1 {
                            view.toast(cx, "file_share.sending_one");
                        } else {
                            view.toast(cx, tr!(locale, "file_share.sending_many", count = count));
                        }
                    }
                    Err(FileSendError::Unconfirmed(error)) => {
                        warn!("File transfer submission not confirmed: {error}");
                        view.toast(cx, "file_share.send_unconfirmed");
                    }
                    Err(FileSendError::NotSubmitted(error) | FileSendError::Rejected(error)) => {
                        view.toast(
                            cx,
                            Message::with_detail("file_share.send_failed", error.to_string()),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn pick_and_send_files(
        &mut self,
        device_id: String,
        directories: bool,
        cx: &mut Context<Self>,
    ) {
        let locale = Locale::current(cx);
        let prompt = locale.text(if directories {
            "file_share.pick_folder_prompt"
        } else {
            "file_share.pick_files_prompt"
        });
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: true,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this, app| {
            let picked = receiver.await;
            let _ = this.update(app, |view, cx| match picked {
                Ok(Ok(Some(paths))) if !paths.is_empty() => {
                    view.send_paths_to_device(device_id, paths, cx);
                }
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    view.toast(
                        cx,
                        Message::with_detail("file_share.picker_failed", error.to_string()),
                    );
                    cx.notify();
                }
                Err(_) => {}
            });
        })
        .detach();
    }

    pub(crate) fn send_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choose_recipient(window, cx, |view, target, cx| {
            view.pick_and_send_files(target, true, cx)
        });
    }

    pub(super) fn drop_files(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_recipient(window, cx, move |view, target, cx| {
            view.send_paths_to_device(target, paths, cx)
        });
    }

    pub(crate) fn send_clipboard_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use file_clipboard::ClipboardRead;
        self.review_clipboard(window, cx, |cx| {
            // A synchronous decode already running on a background thread cannot
            // be interrupted by dropping its Task. Bound that work too.
            static PREPARING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
            let Ok(permit) = PREPARING.try_acquire() else {
                return Task::ready(Err("file_share.clipboard_busy".into()));
            };
            #[cfg(target_os = "linux")]
            let Some(read) = file_clipboard::read_wayland() else {
                return Task::ready(Err("file_share.clipboard_busy".into()));
            };
            #[cfg(not(target_os = "linux"))]
            let read = cx.read_from_clipboard_async();
            cx.spawn(async move |_, app| {
                let failure = |error: anyhow::Error| {
                    Message::with_detail("file_share.prepare_image_failed", error.to_string())
                };
                #[cfg(target_os = "linux")]
                let payload = read.await.map_err(anyhow::Error::from).and_then(|r| r);
                #[cfg(not(target_os = "linux"))]
                let payload = {
                    let item = read.await.ok().flatten();
                    app.background_executor()
                        .spawn(async move { file_clipboard::extract_from_gpui(item) })
                        .await
                };
                let images = match payload.map_err(failure)? {
                    ClipboardRead::Images(images) => images,
                    ClipboardRead::Empty => return Err("file_share.no_clipboard_image".into()),
                    #[cfg(target_os = "linux")]
                    ClipboardRead::TimedOut => return Err("file_share.clipboard_timeout".into()),
                };
                app.background_executor()
                    .spawn(async move {
                        let _permit = permit;
                        file_clipboard::stage_images(images)
                    })
                    .await
                    .map_err(failure)?
                    .ok_or_else(|| "file_share.no_clipboard_image".into())
            })
        });
    }

    pub fn cancel_file_transfer(&mut self, task_id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, app| {
            let client = DaemonClient::new();
            let result = client.cancel_file_transfer(&task_id).await;
            let _ = this.update(app, |view, cx| {
                if let Err(error) = result {
                    view.toast(
                        cx,
                        Message::with_detail("file_share.cancel_failed", error.to_string()),
                    );
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn push_download_dir_to_daemon(&mut self, cx: &mut Context<Self>) {
        if !self.state.daemon_running || self.services.settings.saving_download_dir() {
            return;
        }
        let Some(request) = self
            .download_dir_sync
            .begin(self.state.download_dir_setting.as_deref())
        else {
            return;
        };
        cx.spawn(async move |this, app| {
            let result = DaemonClient::new()
                .set_download_dir(request.setting.as_deref())
                .await;
            let _ = this.update(app, |view, cx| {
                if !view
                    .download_dir_sync
                    .finish(result.is_ok(), Instant::now())
                {
                    view.push_download_dir_to_daemon(cx);
                    return;
                }
                match result {
                    Ok(dir) => view.state.download_dir = Some(dir),
                    Err(error) if request.notify_error => view.toast(
                        cx,
                        Message::with_detail(
                            "settings.feedback.download_dir_failed",
                            error.to_string(),
                        ),
                    ),
                    Err(error) => warn!("Failed to apply download directory to daemon: {error}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn pick_download_dir(&mut self, cx: &mut Context<Self>) {
        let prompt = Locale::current(cx).text("settings.file_share.pick_prompt");
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this, app| {
            let picked = receiver.await;
            let _ = this.update(app, |view, cx| match picked {
                Ok(Ok(Some(paths))) if !paths.is_empty() => match paths[0].to_str() {
                    Some(dir) => view.set_download_dir(Some(dir.to_owned()), cx),
                    None => {
                        view.toast(
                            cx,
                            Message::with_detail(
                                "settings.feedback.download_dir_failed",
                                "Selected path is not valid UTF-8",
                            ),
                        );
                        cx.notify();
                    }
                },
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    view.toast(
                        cx,
                        Message::with_detail("file_share.picker_failed", error.to_string()),
                    );
                    cx.notify();
                }
                Err(_) => {}
            });
        })
        .detach();
    }

    pub fn open_download_dir(&self, cx: &mut Context<Self>) {
        let Some(path) = self.state.download_dir.as_deref().map(PathBuf::from) else {
            return;
        };
        let opening = cx
            .background_executor()
            .spawn(async move { std::fs::create_dir_all(&path).map(|_| path) });
        cx.spawn(async move |this, app| {
            let result = opening.await;
            let _ = this.update(app, |view, cx| match result {
                Ok(path) => cx.open_with_system(&path),
                Err(error) => view.toast(
                    cx,
                    Message::with_detail(
                        "settings.feedback.download_dir_failed",
                        error.to_string(),
                    ),
                ),
            });
        })
        .detach();
    }
}
