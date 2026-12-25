use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use chrono::Local;
use gpui_kit::{ClipboardEntry, ClipboardItem};

use crate::client::DaemonClient;

const MAX_CLIPBOARD_IMAGE_BYTES: usize = 64 * 1024 * 1024;
#[cfg(target_os = "linux")]
const WAYLAND_READ_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPayload {
    Image {
        bytes: Vec<u8>,
        extension: &'static str,
    },
    Paths(Vec<PathBuf>),
}

/// Extracts an image or file list from GPUI's native clipboard item.
pub fn extract_from_gpui(item: Option<ClipboardItem>) -> Option<ClipboardPayload> {
    let item = item?;
    for entry in item.entries() {
        if let ClipboardEntry::Image(image) = entry
            && !image.bytes.is_empty()
            && image.bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES
        {
            return Some(ClipboardPayload::Image {
                bytes: image.bytes.clone(),
                extension: image.format.extension(),
            });
        }
    }
    for entry in item.entries() {
        if let ClipboardEntry::ExternalPaths(paths) = entry {
            let existing: Vec<PathBuf> = paths
                .paths()
                .iter()
                .filter(|path| path.exists())
                .cloned()
                .collect();
            if !existing.is_empty() {
                return Some(ClipboardPayload::Paths(existing));
            }
        }
    }
    None
}

/// Wayland-native fallback for clipboards offering both text and image (e.g.
/// browsers copying an image alongside its URL/HTML) or `text/uri-list` from a
/// file manager. Uses `wl-clipboard-rs` directly without spawning external tools.
#[cfg(target_os = "linux")]
pub fn read_fallback_from_system() -> Option<ClipboardPayload> {
    use wl_clipboard_rs::paste::{ClipboardType, MimeType, Seat, get_mime_types};

    const IMAGE_MIMES: [(&str, &str); 5] = [
        ("image/png", "png"),
        ("image/jpeg", "jpg"),
        ("image/webp", "webp"),
        ("image/gif", "gif"),
        ("image/bmp", "bmp"),
    ];

    let mimes = get_mime_types(ClipboardType::Regular, Seat::Unspecified).ok()?;
    for (mime, ext) in IMAGE_MIMES {
        if mimes.contains(mime)
            && let Some(bytes) =
                read_wayland_mime(MimeType::Specific(mime), MAX_CLIPBOARD_IMAGE_BYTES)
            && !bytes.is_empty()
        {
            return Some(ClipboardPayload::Image {
                bytes,
                extension: ext,
            });
        }
    }
    if mimes.contains("text/uri-list")
        && let Some(raw) = read_wayland_mime(MimeType::Specific("text/uri-list"), 1024 * 1024)
        && let Ok(text) = String::from_utf8(raw)
    {
        let paths = parse_uri_list(&text);
        if !paths.is_empty() {
            return Some(ClipboardPayload::Paths(paths));
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn read_wayland_mime(
    mime: wl_clipboard_rs::paste::MimeType<'_>,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    use std::io::{ErrorKind, Read};
    use std::os::fd::AsRawFd;
    use std::time::Instant;
    use wl_clipboard_rs::paste::{ClipboardType, Seat, get_contents};

    let (mut pipe, _) = get_contents(ClipboardType::Regular, Seat::Unspecified, mime).ok()?;
    let fd = pipe.as_raw_fd();
    // SAFETY: `fd` is owned by `pipe` for the duration of this function.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }

    let deadline = Instant::now() + WAYLAND_READ_DEADLINE;
    let mut contents = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => return Some(contents),
            Ok(n) => {
                if contents.len().saturating_add(n) > max_bytes {
                    return None;
                }
                contents.extend_from_slice(&chunk[..n]);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return None;
                }
                let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
                let mut pfd = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `pfd` points to a single valid `pollfd`.
                let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
                if rc <= 0 {
                    if rc < 0 && std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                        continue;
                    }
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn read_fallback_from_system() -> Option<ClipboardPayload> {
    None
}

/// Parses an RFC 2483 `text/uri-list` payload into existing local paths.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_uri_list(raw: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(rest) = trimmed
            .strip_prefix("file://localhost")
            .or_else(|| trimmed.strip_prefix("file://"))
        else {
            continue;
        };
        if !rest.starts_with('/') {
            continue;
        }
        if let Some(decoded) = percent_decode(rest) {
            let path = PathBuf::from(decoded);
            if path.exists() {
                paths.push(path);
            }
        }
    }
    paths
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Saves clipboard image bytes into an owner-only (0700) directory with mode 0600.
/// The daemon deletes this file automatically when sent with `cleanup_after_send = true`.
pub fn write_temp_image(bytes: &[u8], extension: &str) -> Result<PathBuf> {
    if bytes.is_empty() {
        return Err(anyhow!("Clipboard image is empty"));
    }
    if bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(anyhow!("Clipboard image exceeds 64 MiB limit"));
    }
    let dir = private_staging_dir()?;
    write_temp_image_in(&dir, bytes, extension)
}

fn write_temp_image_in(dir: &Path, bytes: &[u8], extension: &str) -> Result<PathBuf> {
    let safe_ext: String = extension
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let ext = if safe_ext.is_empty() {
        "png"
    } else {
        safe_ext.as_str()
    };

    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    for suffix in 0..1000u32 {
        let filename = if suffix == 0 {
            format!("screenshot-{stamp}.{ext}")
        } else {
            format!("screenshot-{stamp}-{suffix}.{ext}")
        };
        let candidate = dir.join(filename);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(mut file) => {
                file.write_all(bytes)
                    .with_context(|| format!("Failed to write {}", candidate.display()))?;
                file.flush()?;
                return Ok(candidate);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("Failed to create {}", candidate.display()));
            }
        }
    }
    Err(anyhow!(
        "Could not allocate temporary filename for clipboard image"
    ))
}

fn private_staging_dir() -> Result<PathBuf> {
    if let Some(runtime_dir) = DaemonClient::runtime_dir() {
        return Ok(runtime_dir);
    }
    // SAFETY: geteuid takes no pointers and has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let fallback = std::env::temp_dir().join(format!("oplus-connect-clipboard-{uid}"));
    if !fallback.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&fallback)
            .with_context(|| format!("Failed to create {}", fallback.display()))?;
    }
    let meta = fs::symlink_metadata(&fallback)?;
    if !meta.file_type().is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(anyhow!(
            "Refusing to stage clipboard image in non-private directory {}",
            fallback.display()
        ));
    }
    Ok(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn parse_uri_list_decodes_spaces_and_ignores_comments() {
        let dir = std::env::temp_dir().join(format!("oplus-uri-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("my photo 1.png");
        fs::write(&file, b"png").unwrap();

        let encoded = file.to_string_lossy().replace(' ', "%20");
        let raw = format!(
            "# comment\r\nfile://{encoded}\r\nhttps://example.com/a.png\r\nfile:///nonexistent-oplus-file\r\n"
        );
        let parsed = parse_uri_list(&raw);
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(parsed, vec![file]);
    }

    #[test]
    fn write_temp_image_creates_0600_unique_files() {
        let dir = std::env::temp_dir().join(format!("oplus-clip-test-{}", uuid::Uuid::new_v4()));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .unwrap();

        let first = write_temp_image_in(&dir, b"\x89PNG\r\n", "PNG").unwrap();
        let second = write_temp_image_in(&dir, b"\x89PNG\r\n2", "../jpg").unwrap();

        assert_ne!(first, second);
        assert_eq!(first.extension().and_then(|e| e.to_str()), Some("png"));
        assert_eq!(second.extension().and_then(|e| e.to_str()), Some("jpg"));
        assert_eq!(fs::read(&first).unwrap(), b"\x89PNG\r\n");
        assert_eq!(
            fs::metadata(&first).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
