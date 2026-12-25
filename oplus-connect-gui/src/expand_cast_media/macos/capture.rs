//! Native macOS display capture via Apple `ScreenCaptureKit` (macOS 14+).
use anyhow::{Context, Result, anyhow};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr};
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send, rc::Retained, runtime::ProtocolObject,
};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{CGColor, CGDirectDisplayID, CGMainDisplayID};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_core_video::{CVImageBuffer, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamOutput, SCStreamOutputType,
};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::time::Duration;

struct FrameMailbox {
    latest: Mutex<Option<CFRetained<CVImageBuffer>>>,
    error: Mutex<Option<String>>,
}

// SAFETY: `CVImageBuffer` (IOSurface-backed pixel buffer) is safe to transfer between
// ScreenCaptureKit's serial sample queue and VideoToolbox's encoder thread.
unsafe impl Send for FrameMailbox {}
unsafe impl Sync for FrameMailbox {}

#[derive(Clone)]
struct StreamHandlerIvars {
    mailbox: Arc<FrameMailbox>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "OplusExpandStreamOutput"]
    #[ivars = StreamHandlerIvars]
    struct StreamOutputHandler;

    unsafe impl NSObjectProtocol for StreamOutputHandler {}

    unsafe impl SCStreamOutput for StreamOutputHandler {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn stream_did_output_sample_buffer_of_type(
            &self,
            _stream: &SCStream,
            sample_buffer: &CMSampleBuffer,
            r#type: SCStreamOutputType,
        ) {
            if r#type != SCStreamOutputType::Screen {
                return;
            }
            if let Some(image) = unsafe { sample_buffer.image_buffer() } {
                *self
                    .ivars()
                    .mailbox
                    .latest
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(image);
            }
        }
    }

    unsafe impl SCStreamDelegate for StreamOutputHandler {
        #[unsafe(method(stream:didStopWithError:))]
        unsafe fn stream_did_stop_with_error(&self, _stream: &SCStream, error: &NSError) {
            let desc = error.localizedDescription().to_string();
            let mut slot = self
                .ivars()
                .mailbox
                .error
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some(desc);
            }
        }
    }
);

impl StreamOutputHandler {
    fn new(mailbox: Arc<FrameMailbox>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(StreamHandlerIvars { mailbox });
        unsafe { msg_send![super(this), init] }
    }
}

pub(crate) struct ScreenCaptureSession {
    stream: Retained<SCStream>,
    _handler: Retained<StreamOutputHandler>,
    _queue: dispatch2::DispatchRetained<DispatchQueue>,
    _bg_color: CFRetained<CGColor>,
    mailbox: Arc<FrameMailbox>,
}

// SAFETY: `SCStream` methods are thread-safe per Apple ScreenCaptureKit documentation
// and `ScreenCaptureSession` is owned exclusively by the ExpandCast sender worker thread.
unsafe impl Send for ScreenCaptureSession {}

impl ScreenCaptureSession {
    pub(crate) fn start(width: u32, height: u32, fps: u32) -> Result<Self> {
        let target_display_id = CGMainDisplayID();
        let display = fetch_display(target_display_id)?;

        let filter = unsafe {
            let empty_windows = NSArray::new();
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &empty_windows,
            )
        };

        let bg_color = CGColor::new_generic_rgb(0.0, 0.0, 0.0, 1.0);
        let config = unsafe { SCStreamConfiguration::new() };
        unsafe {
            config.setWidth(width as usize);
            config.setHeight(height as usize);
            config.setMinimumFrameInterval(CMTime {
                value: 1,
                timescale: fps.max(1) as i32,
                flags: CMTimeFlags::Valid,
                epoch: 0,
            });
            config.setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
            config.setScalesToFit(true);
            config.setPreservesAspectRatio(true);
            config.setShowsCursor(true);
            config.setQueueDepth(3);
            config.setBackgroundColor(&bg_color);
        }

        let mailbox = Arc::new(FrameMailbox {
            latest: Mutex::new(None),
            error: Mutex::new(None),
        });
        let handler = StreamOutputHandler::new(Arc::clone(&mailbox));
        let queue = DispatchQueue::new("oplus-connect.expand-capture", DispatchQueueAttr::SERIAL);

        let delegate: &ProtocolObject<dyn SCStreamDelegate> = ProtocolObject::from_ref(&*handler);
        let output: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(&*handler);

        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                Some(delegate),
            )
        };
        unsafe {
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    output,
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|err| {
                    anyhow!(
                        "SCStream addStreamOutput failed: {}",
                        err.localizedDescription()
                    )
                })?;
        }

        let (tx, rx) = std_mpsc::sync_channel::<Result<()>>(1);
        let start_block = RcBlock::new(move |err: *mut NSError| {
            let res = if err.is_null() {
                Ok(())
            } else {
                let desc = unsafe { (&*err).localizedDescription().to_string() };
                Err(anyhow!("SCStream startCapture failed: {desc}"))
            };
            let _ = tx.send(res);
        });
        unsafe {
            stream.startCaptureWithCompletionHandler(Some(&start_block));
        }
        rx.recv_timeout(Duration::from_secs(5))
            .context("timed out waiting for ScreenCaptureKit capture start")??;

        Ok(Self {
            stream,
            _handler: handler,
            _queue: queue,
            _bg_color: bg_color,
            mailbox,
        })
    }

    pub(crate) fn take_latest_frame(&self) -> Option<CFRetained<CVImageBuffer>> {
        self.mailbox
            .latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub(crate) fn error(&self) -> Option<String> {
        self.mailbox
            .error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for ScreenCaptureSession {
    fn drop(&mut self) {
        let (tx, rx) = std_mpsc::sync_channel::<()>(1);
        let stop_block = RcBlock::new(move |_err: *mut NSError| {
            let _ = tx.send(());
        });
        unsafe {
            self.stream
                .stopCaptureWithCompletionHandler(Some(&stop_block));
        }
        let _ = rx.recv_timeout(Duration::from_secs(2));
    }
}

struct SendDisplay(Retained<SCDisplay>);
// SAFETY: `SCDisplay` is an immutable metadata handle returned by ScreenCaptureKit.
unsafe impl Send for SendDisplay {}

fn fetch_display(target_id: CGDirectDisplayID) -> Result<Retained<SCDisplay>> {
    let (tx, rx) = std_mpsc::sync_channel::<Result<SendDisplay>>(1);
    let block = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
        if !err.is_null() {
            let desc = unsafe { (&*err).localizedDescription().to_string() };
            let _ = tx.send(Err(anyhow!(
                "SCShareableContent failed (check Screen Recording permission): {desc}"
            )));
            return;
        }
        let Some(content) = (unsafe { content.as_ref() }) else {
            let _ = tx.send(Err(anyhow!("SCShareableContent returned empty result")));
            return;
        };
        let displays = unsafe { content.displays() };
        let mut chosen: Option<Retained<SCDisplay>> = None;
        for display in displays.iter() {
            if unsafe { display.displayID() } == target_id {
                chosen = Some(display);
                break;
            }
        }
        if chosen.is_none()
            && let Some(first) = displays.firstObject()
        {
            chosen = Some(first);
        }
        match chosen {
            Some(d) => {
                let _ = tx.send(Ok(SendDisplay(d)));
            }
            None => {
                let _ = tx.send(Err(anyhow!("ScreenCaptureKit found no active displays")));
            }
        }
    });
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            false,
            true,
            &block,
        );
    }
    let received = rx
        .recv_timeout(Duration::from_secs(5))
        .context("timed out querying ScreenCaptureKit shareable content")??;
    Ok(received.0)
}
