use std::fs::{self, OpenOptions};
use std::io::{self, Cursor, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::Local;
use image::{ImageEncoder, ImageFormat, ImageReader, Limits};
use oplus_connect_daemon::file_share::send::{
    MAX_CLIPBOARD_BYTES, MAX_SEND_PATHS, new_clipboard_stage,
};

use crate::client::DaemonClient;

#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
pub(crate) use wayland::read_wayland;
#[cfg(target_os = "linux")]
pub use wayland::run_clipboard_worker_if_requested;

pub(crate) enum ClipboardRead {
    Images(Vec<Vec<u8>>),
    Empty,
    #[cfg(target_os = "linux")]
    TimedOut,
}

/// A directory, not a list of paths to delete. Any early return, cancellation,
/// or dropped weak-entity update releases even the last, partially written file.
pub(crate) struct StagedImages {
    pub paths: Vec<PathBuf>,
    pub directory: tempfile::TempDir,
    pub previews: Vec<Arc<gpui_kit::RenderImage>>,
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn extract_from_gpui(item: Option<gpui_kit::ClipboardItem>) -> Result<ClipboardRead> {
    use gpui_kit::ClipboardEntry;
    let Some(item) = item else {
        return Ok(ClipboardRead::Empty);
    };
    let mut images = Vec::new();
    let mut remaining = MAX_CLIPBOARD_BYTES;
    let mut paths = Vec::new();
    for entry in item.into_entries() {
        match entry {
            ClipboardEntry::Image(image) => {
                if image.bytes.is_empty()
                    || image.bytes.len() > remaining
                    || images.len() == MAX_SEND_PATHS
                {
                    return Ok(ClipboardRead::Empty);
                }
                remaining -= image.bytes.len();
                images.push(image.bytes);
            }
            ClipboardEntry::ExternalPaths(files) => {
                if files.paths().len() > MAX_SEND_PATHS - paths.len() {
                    return Ok(ClipboardRead::Empty);
                }
                paths.extend_from_slice(files.paths());
            }
            ClipboardEntry::String(_) => {}
        }
    }
    if !paths.is_empty() {
        // A preview image does not make a mixed file selection safe to send.
        return read_paths(paths);
    }
    Ok(if images.is_empty() {
        ClipboardRead::Empty
    } else {
        ClipboardRead::Images(images)
    })
}

/// Read a snapshot of every regular file. Never send clipboard paths, and never
/// silently drop an unrecognized member of a multi-file selection.
fn read_paths(paths: Vec<PathBuf>) -> Result<ClipboardRead> {
    if paths.is_empty() || paths.len() > MAX_SEND_PATHS {
        return Ok(ClipboardRead::Empty);
    }
    let mut images = Vec::with_capacity(paths.len());
    let mut remaining = MAX_CLIPBOARD_BYTES;
    for path in paths {
        if !fs::symlink_metadata(&path)?.is_file() {
            return Ok(ClipboardRead::Empty);
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > remaining as u64 {
            return Ok(ClipboardRead::Empty);
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.take(remaining as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.is_empty() || bytes.len() > remaining {
            return Ok(ClipboardRead::Empty);
        }
        remaining -= bytes.len();
        images.push(bytes);
    }
    Ok(ClipboardRead::Images(images))
}

pub(crate) fn stage_images(images: Vec<Vec<u8>>) -> Result<Option<StagedImages>> {
    let root = DaemonClient::runtime_dir().context("No private IPC runtime directory")?;
    stage_images_in(&root, images, MAX_CLIPBOARD_BYTES)
}

pub(crate) fn stage_images_in(
    root: &Path,
    images: Vec<Vec<u8>>,
    mut output_budget: usize,
) -> Result<Option<StagedImages>> {
    if images.is_empty() || images.len() > MAX_SEND_PATHS {
        return Ok(None);
    }
    let directory = new_clipboard_stage(root)?;
    let mut paths = Vec::with_capacity(images.len());
    let mut previews = Vec::with_capacity(images.len());
    let preview_bounds = if images.len() == 1 {
        (380, 180)
    } else {
        (184, 86)
    };
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let mut input_budget = MAX_CLIPBOARD_BYTES;
    let mut decode_budget = 256 * 1024 * 1024u64;
    for (index, bytes) in images.into_iter().enumerate() {
        if bytes.len() > input_budget {
            return Ok(None);
        }
        input_budget -= bytes.len();
        let Ok(format) = image::guess_format(&bytes) else {
            return Ok(None);
        };
        let extension = match format {
            ImageFormat::Png | ImageFormat::Tiff => "png",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Gif => "gif",
            ImageFormat::WebP => "webp",
            ImageFormat::Bmp => "bmp",
            _ => return Ok(None),
        };
        let mut reader = ImageReader::with_format(Cursor::new(&bytes), format);
        let mut limits = Limits::default();
        limits.max_image_width = Some(16384);
        limits.max_image_height = Some(16384);
        limits.max_alloc = Some(decode_budget);
        reader.limits(limits);
        let Ok(decoded) = reader.decode() else {
            return Ok(None);
        };
        let size = decoded.as_bytes().len() as u64;
        if size == 0 || size > decode_budget {
            return Ok(None);
        }
        decode_budget -= size;
        let name = if index == 0 {
            format!("screenshot-{stamp}.{extension}")
        } else {
            format!("screenshot-{stamp}-{index}.{extension}")
        };
        let path = directory.path().join(name);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let mut output = ImageWriter {
            file,
            remaining: &mut output_budget,
        };
        if format == ImageFormat::Tiff {
            // macOS frequently offers TIFF. PNG preserves the decoded samples,
            // including alpha and 16-bit channels; don't downconvert to RGBA8.
            image::codecs::png::PngEncoder::new(&mut output).write_image(
                decoded.as_bytes(),
                decoded.width(),
                decoded.height(),
                decoded.color().into(),
            )?;
        } else {
            output.write_all(&bytes)?;
        }
        output.flush()?;
        paths.push(path);
        // The preview and staged bytes share one decode, including when the
        // original was a native TIFF. Never look up the clipboard path again.
        let (width, height) = preview_bounds;
        let mut pixels = if decoded.width() > width || decoded.height() > height {
            decoded.thumbnail(width, height)
        } else {
            decoded
        }
        .into_rgba8();
        for pixel in pixels.pixels_mut() {
            pixel.0.swap(0, 2); // GPUI uses BGRA
        }
        previews.push(Arc::new(gpui_kit::RenderImage::new([image::Frame::new(
            pixels,
        )])));
    }
    Ok(Some(StagedImages {
        paths,
        directory,
        previews,
    }))
}

struct ImageWriter<'a> {
    file: fs::File,
    remaining: &'a mut usize,
}

impl Write for ImageWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > *self.remaining {
            return Err(io::Error::other("Clipboard image output is too large"));
        }
        let n = self.file.write(buf)?;
        *self.remaining -= n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// A URI list is one selection: reject remote, malformed or mixed input rather
/// than filtering it down to whatever local images happen to remain.
#[cfg(any(target_os = "linux", test))]
fn parse_uri_list(raw: &str) -> Option<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for line in raw.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let rest = line.strip_prefix("file://")?;
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        if !rest.starts_with('/') || paths.len() == MAX_SEND_PATHS {
            return None;
        }
        let mut decoded = Vec::with_capacity(rest.len());
        let mut bytes = rest.bytes();
        while let Some(byte) = bytes.next() {
            let byte = if byte == b'%' {
                let hi = char::from(bytes.next()?).to_digit(16)?;
                let lo = char::from(bytes.next()?).to_digit(16)?;
                ((hi << 4) | lo) as u8
            } else {
                byte
            };
            if byte == 0 {
                return None;
            }
            decoded.push(byte);
        }
        paths.push(PathBuf::from(String::from_utf8(decoded).ok()?));
    }
    (!paths.is_empty()).then_some(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn png() -> Vec<u8> {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD
            .decode(crate::icons::TEST_PNG)
            .unwrap()
    }

    #[test]
    fn rejects_mixed_files_even_when_the_first_image_is_valid() {
        let root = tempfile::tempdir().unwrap();
        let good = root.path().join("valid.png");
        let bad = root.path().join("disguised.png");
        let link = root.path().join("link.png");
        fs::write(&good, png()).unwrap();
        fs::write(&bad, &png()[..24]).unwrap();
        std::os::unix::fs::symlink(&good, &link).unwrap();
        for invalid in [root.path().to_owned(), link] {
            assert!(matches!(
                read_paths(vec![good.clone(), invalid]).unwrap(),
                ClipboardRead::Empty
            ));
        }
        let ClipboardRead::Images(images) = read_paths(vec![good, bad]).unwrap() else {
            panic!("both inputs should reach the image decoder");
        };
        assert!(
            stage_images_in(root.path(), images, MAX_CLIPBOARD_BYTES)
                .unwrap()
                .is_none()
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 3);
    }

    #[test]
    fn uri_list_is_all_or_nothing() {
        let first = "# comment\r\nfile://localhost/tmp/a%20b.png\r\n";
        assert_eq!(
            parse_uri_list(first).unwrap(),
            [PathBuf::from("/tmp/a b.png")]
        );
        for extra in [
            "https://example.com/x",
            "file://remote/tmp/x",
            "file:///tmp/%",
            "file:///tmp/%00",
        ] {
            assert!(parse_uri_list(&format!("{first}{extra}")).is_none());
        }
    }

    #[test]
    fn native_tiff_is_converted_to_private_lossless_png() {
        let root = tempfile::tempdir().unwrap();
        let original = ImageReader::with_format(Cursor::new(png()), ImageFormat::Png)
            .decode()
            .unwrap();
        let mut tiff = Cursor::new(Vec::new());
        original.write_to(&mut tiff, ImageFormat::Tiff).unwrap();
        let staged = stage_images_in(root.path(), vec![tiff.into_inner()], MAX_CLIPBOARD_BYTES)
            .unwrap()
            .unwrap();
        let path = &staged.paths[0];
        assert_eq!(path.extension().unwrap(), "png");
        let bytes = fs::read(path).unwrap();
        assert_eq!(image::guess_format(&bytes).unwrap(), ImageFormat::Png);
        let decoded = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png)
            .decode()
            .unwrap();
        assert_eq!(decoded.as_bytes(), original.as_bytes());
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(staged);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn output_failure_discards_partial_batch_and_current_file() {
        let root = tempfile::tempdir().unwrap();
        assert!(stage_images_in(root.path(), vec![png(), png()], png().len()).is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn review_and_transfer_use_the_original_snapshot_after_source_replacement() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("image.png");
        let original = png();
        fs::write(&source, &original).unwrap();
        let ClipboardRead::Images(images) = read_paths(vec![source.clone()]).unwrap() else {
            panic!("image should have been captured");
        };
        let mut replacement = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::new(2, 1))
            .write_to(&mut replacement, ImageFormat::Png)
            .unwrap();
        fs::write(source, replacement.into_inner()).unwrap();
        let staged = stage_images_in(root.path(), images, MAX_CLIPBOARD_BYTES)
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(&staged.paths[0]).unwrap(), original);
        assert_eq!(
            staged.previews[0].as_bytes(0).unwrap(),
            &[56, 34, 12, 128, 56, 34, 12, 128]
        );
    }
}
