//! One Wayland selection per worker. Even Watcher::new can block in a
//! compositor round trip, before the library exposes a cancellation handle.
use super::{ClipboardRead, MAX_CLIPBOARD_BYTES, MAX_SEND_PATHS, parse_uri_list, read_paths};
use anyhow::{Result, ensure};
use std::io::{self, Read, Write};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::{Semaphore, oneshot};
use tokio::time::{Instant, timeout_at};
use wl_clipboard_rs::paste::Seat;
use wl_clipboard_rs::watch::{ClipboardEvent, ClipboardType, Watcher};

const WORKER: &str = "--read-wayland-clipboard";
const READ_TIMEOUT: Duration = Duration::from_secs(2);

/// Called synchronously at activation. Never queue a request for a later
/// selection. Dropping the receiver cancels the worker, including discovery.
pub(crate) fn read_wayland() -> Option<oneshot::Receiver<Result<ClipboardRead>>> {
    static READER: Semaphore = Semaphore::const_new(1);
    let permit = READER.try_acquire().ok()?;
    let deadline = Instant::now() + READ_TIMEOUT;
    let (mut tx, rx) = oneshot::channel();
    crate::TOKIO_RT.spawn(async move {
        if tx.is_closed() {
            return;
        }
        let result = run_worker(deadline, &mut tx).await;
        drop(permit);
        let _ = tx.send(result);
    });
    Some(rx)
}

async fn run_worker(
    deadline: Instant,
    tx: &mut oneshot::Sender<Result<ClipboardRead>>,
) -> Result<ClipboardRead> {
    if Instant::now() >= deadline {
        return Ok(ClipboardRead::TimedOut);
    }
    let mut child = Command::new("/proc/self/exe")
        .arg(WORKER)
        .arg(std::process::id().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let output = child.stdout.take().expect("worker stdout is piped");
    supervise(&mut child, output, deadline, tx).await
}

async fn supervise(
    child: &mut Child,
    output: impl AsyncRead + Unpin,
    deadline: Instant,
    tx: &mut oneshot::Sender<Result<ClipboardRead>>,
) -> Result<ClipboardRead> {
    let read = async {
        let snapshot = read_snapshot(output).await?;
        ensure!(child.wait().await?.success(), "Clipboard reader failed");
        Ok(snapshot)
    };
    let result = tokio::select! {
        biased;
        _ = tx.closed() => Ok(ClipboardRead::Empty),
        result = timeout_at(deadline, read) => match result {
            Ok(Ok(snapshot)) if Instant::now() < deadline => return Ok(snapshot),
            Ok(Err(error)) => Err(error),
            _ => Ok(ClipboardRead::TimedOut),
        },
    };
    // kill().await also reaps the process. Don't release the slot until the
    // provider's pipe and the compositor connection have actually gone away.
    child.kill().await?;
    result
}

/// Entry point before logging, tray, Tokio or the in-process daemon starts.
#[doc(hidden)]
pub fn run_clipboard_worker_if_requested() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(WORKER)) {
        return;
    }
    let parent = args
        .next()
        .and_then(|s| s.to_str()?.parse::<libc::pid_t>().ok());
    // SAFETY: these calls take only integer arguments. Check the original
    // parent after installing the signal to cover exit during exec/startup.
    let guarded = unsafe {
        libc::prctl(
            libc::PR_SET_PDEATHSIG,
            libc::SIGKILL as libc::c_ulong,
            0,
            0,
            0,
        ) == 0
            && Some(libc::getppid()) == parent
    };
    if !guarded {
        std::process::exit(1);
    }
    let result = read_selection().and_then(|snapshot| {
        write_snapshot(io::stdout().lock(), snapshot)?;
        Ok(())
    });
    std::process::exit(i32::from(result.is_err()));
}

fn read_selection() -> Result<ClipboardRead> {
    let mut watcher = Watcher::new(ClipboardType::Regular, Seat::Unspecified)?;
    // new() has already round-tripped. Drain the initial state only: if a
    // compositor omitted it, next_event must not wait for a later copy.
    watcher.cancel_handle().cancel();
    let Some(ClipboardEvent::Changed {
        mime_types,
        mut offer,
        ..
    }) = watcher.next_event()?
    else {
        return Ok(ClipboardRead::Empty);
    };
    receive_selection(&mime_types, |mime| Ok(offer.receive(mime)?))
}

fn receive_selection<R: Read>(
    mimes: &[String],
    receive: impl FnOnce(&str) -> Result<R>,
) -> Result<ClipboardRead> {
    // File managers also advertise a preview of the first item. Never fall
    // back to it if the actual selection cannot be read in full.
    const FORMATS: [&str; 7] = [
        "text/uri-list",
        "image/png",
        "image/jpeg",
        "image/webp",
        "image/gif",
        "image/bmp",
        "image/tiff",
    ];
    let find = |format: &str| {
        mimes.iter().find(|mime| {
            let base = mime.split_once(';').map_or(mime.as_str(), |(base, _)| base);
            base.trim().eq_ignore_ascii_case(format)
        })
    };
    let Some(mime) = FORMATS.into_iter().find_map(find) else {
        return Ok(ClipboardRead::Empty);
    };
    let files = find("text/uri-list").is_some();
    if !files
        && [
            "x-special/gnome-copied-files",
            "application/x-kde4-urilist",
            "application/x-kde-urilist",
        ]
        .into_iter()
        .any(|format| find(format).is_some())
    {
        return Ok(ClipboardRead::Empty);
    }
    let limit = if files {
        1024 * 1024
    } else {
        MAX_CLIPBOARD_BYTES
    };
    let Some(bytes) = read_bounded(receive(mime)?, limit)? else {
        return Ok(ClipboardRead::Empty);
    };
    if files {
        let Some(paths) = std::str::from_utf8(&bytes).ok().and_then(parse_uri_list) else {
            return Ok(ClipboardRead::Empty);
        };
        read_paths(paths)
    } else {
        Ok(ClipboardRead::Images(vec![bytes]))
    }
}

fn read_bounded(pipe: impl Read, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    pipe.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    Ok((!bytes.is_empty() && bytes.len() <= limit).then_some(bytes))
}

// Length-prefixed bytes only. No clipboard paths, shared files or logs cross
// this boundary. Reject partial replies and enforce the batch limits again.
fn write_snapshot(mut output: impl Write, snapshot: ClipboardRead) -> io::Result<()> {
    let ClipboardRead::Images(images) = snapshot else {
        output.write_all(&0u32.to_be_bytes())?;
        return output.flush();
    };
    output.write_all(&(images.len() as u32).to_be_bytes())?;
    for bytes in images {
        output.write_all(&(bytes.len() as u32).to_be_bytes())?;
        output.write_all(&bytes)?;
    }
    output.flush()
}

async fn read_snapshot(mut input: impl AsyncRead + Unpin) -> Result<ClipboardRead> {
    let count = input.read_u32().await? as usize;
    if count == 0 {
        return Ok(ClipboardRead::Empty);
    }
    ensure!(count <= MAX_SEND_PATHS, "Too many clipboard images");
    let mut remaining = MAX_CLIPBOARD_BYTES;
    let mut images = Vec::with_capacity(count);
    for _ in 0..count {
        let size = input.read_u32().await? as usize;
        ensure!(
            size > 0 && size <= remaining,
            "Invalid clipboard image size"
        );
        remaining -= size;
        let mut bytes = vec![0; size];
        input.read_exact(&mut bytes).await?;
        images.push(bytes);
    }
    Ok(ClipboardRead::Images(images))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_list_preserves_all_files_after_the_selection_changes() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("one.png");
        let second = root.path().join("two.png");
        std::fs::write(&first, b"A").unwrap();
        std::fs::write(&second, b"B").unwrap();
        let offer = format!("file://{}\nfile://{}", first.display(), second.display());
        let selection = receive_selection(&["image/png".into(), "text/uri-list".into()], |mime| {
            assert_eq!(mime, "text/uri-list");
            Ok(offer.as_bytes())
        })
        .unwrap();
        std::fs::write(first, b"B").unwrap();
        std::fs::remove_file(second).unwrap();
        let ClipboardRead::Images(images) = selection else {
            panic!("offer was lost")
        };
        assert_eq!(images, [vec![b'A'], vec![b'B']]);
    }

    #[test]
    fn invalid_file_list_never_falls_back_to_its_preview() {
        let mimes = ["image/png".into(), "text/uri-list;charset=utf-8".into()];
        let captured = receive_selection(&mimes, |mime| {
            assert_eq!(mime, mimes[1]);
            Ok(b"file:///tmp/image.png\nhttps://example.com/file".as_slice())
        })
        .unwrap();
        assert!(matches!(captured, ClipboardRead::Empty));
    }

    #[test]
    fn offer_cannot_exceed_the_byte_limit() {
        assert!(read_bounded(&b"abcd"[..], 3).unwrap().is_none());
        assert_eq!(read_bounded(&b"abcd"[..], 4).unwrap().unwrap(), b"abcd");
    }

    #[tokio::test]
    async fn truncated_and_oversized_worker_replies_are_rejected() {
        let mut bytes = Vec::new();
        write_snapshot(&mut bytes, ClipboardRead::Images(vec![vec![1], vec![2]])).unwrap();
        bytes.pop();
        assert!(read_snapshot(bytes.as_slice()).await.is_err());
        bytes[4..8].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(read_snapshot(bytes.as_slice()).await.is_err());
    }

    #[tokio::test]
    async fn stalled_and_cancelled_workers_are_reaped_before_the_next_read() {
        // Re-enter just this test as a real child; stderr is independent of
        // libtest's stdout. Never contact the system clipboard or compositor.
        const MODE: &str = "OPLUS_TEST_CLIPBOARD_WORKER";
        if let Ok(mode) = std::env::var(MODE) {
            let mut output = io::stderr().lock();
            output.write_all(b"!").unwrap();
            if mode == "stall" {
                let mut byte = [0];
                io::stdin().read_exact(&mut byte).unwrap();
            } else {
                write_snapshot(&mut output, ClipboardRead::Images(vec![b"fresh".to_vec()]))
                    .unwrap();
            }
            return;
        }
        for mode in ["expiry", "cancel", "late", "fresh"] {
            let mut child = Command::new("/proc/self/exe")
                .arg("--exact")
                .arg("file_clipboard::wayland::tests::stalled_and_cancelled_workers_are_reaped_before_the_next_read")
                .arg("--nocapture")
                .env(MODE, if matches!(mode, "fresh" | "late") { "fresh" } else { "stall" })
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn().unwrap();
            let mut pipe = child.stderr.take().unwrap();
            let ready = timeout_at(Instant::now() + READ_TIMEOUT, pipe.read_u8())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(ready, b'!');
            let (mut tx, rx) = oneshot::channel();
            let mut deadline = Instant::now() + READ_TIMEOUT;
            match mode {
                "expiry" => deadline = Instant::now(),
                "late" => {
                    assert!(child.wait().await.unwrap().success());
                    deadline = Instant::now();
                }
                "cancel" => drop(rx),
                _ => {}
            }
            let result = supervise(&mut child, pipe, deadline, &mut tx)
                .await
                .unwrap();
            assert!(child.id().is_none(), "child was not reaped");
            match (mode, result) {
                ("expiry" | "late", ClipboardRead::TimedOut) | ("cancel", ClipboardRead::Empty) => {
                }
                ("fresh", ClipboardRead::Images(images)) => assert_eq!(images[0], b"fresh"),
                _ => panic!("unexpected reply for {mode}"),
            }
        }
    }
}
