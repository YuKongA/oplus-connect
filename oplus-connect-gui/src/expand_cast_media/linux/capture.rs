//! Native Linux PipeWire portal capture via `libpipewire-0.3` (`pw_stream`).
use anyhow::{Result, bail};
use core::ffi::{CStr, c_char, c_int};
use std::marker::PhantomData;
use std::os::fd::{AsRawFd, OwnedFd};
use std::ptr::NonNull;
use std::time::Duration;

#[repr(C)]
struct OplusPwCapture {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct RawCapturedView {
    pub(crate) plane0: *const u8,
    pub(crate) stride0: u32,
    pub(crate) plane1: *const u8,
    pub(crate) stride1: u32,
    pub(crate) plane2: *const u8,
    pub(crate) stride2: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) fmt: c_int,
}

/// Borrowed view into the capture session's readout buffer; lifetime prevents
/// calling `take_latest` or dropping the session while pointers are live.
pub(crate) struct CapturedView<'a> {
    raw: RawCapturedView,
    _borrow: PhantomData<&'a ()>,
}

impl<'a> CapturedView<'a> {
    pub(crate) fn raw(&self) -> &RawCapturedView {
        &self.raw
    }

    #[cfg(test)]
    pub(crate) fn from_bgra_slice(buf: &'a [u8], width: u32, height: u32) -> Self {
        assert_eq!(buf.len(), (width * height * 4) as usize);
        Self {
            raw: RawCapturedView {
                plane0: buf.as_ptr(),
                stride0: width * 4,
                plane1: std::ptr::null(),
                stride1: 0,
                plane2: std::ptr::null(),
                stride2: 0,
                width,
                height,
                fmt: 1, // BGRA
            },
            _borrow: PhantomData,
        }
    }
}

unsafe extern "C" {
    fn oplus_pw_capture_start(
        portal_fd: c_int,
        node_id: u32,
        pin_w: u32,
        pin_h: u32,
        err: *mut c_char,
        err_len: usize,
    ) -> *mut OplusPwCapture;
    fn oplus_pw_capture_wait_negotiated(
        cap: *mut OplusPwCapture,
        timeout_ms: u32,
        out_w: *mut u32,
        out_h: *mut u32,
        out_fmt: *mut c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    fn oplus_pw_capture_error(cap: *mut OplusPwCapture, err: *mut c_char, err_len: usize) -> c_int;
    fn oplus_pw_capture_take_latest(cap: *mut OplusPwCapture, out: *mut RawCapturedView) -> c_int;
    fn oplus_pw_capture_current_view(cap: *mut OplusPwCapture, out: *mut RawCapturedView) -> c_int;
    fn oplus_pw_capture_stop(cap: *mut OplusPwCapture);
}

fn c_err_string(buf: &[c_char]) -> String {
    // SAFETY: `oplus_pw_capture_*` always NUL-terminates `err`.
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

pub(crate) struct PipeWireCaptureSession {
    raw: NonNull<OplusPwCapture>,
}

// SAFETY: `OplusPwCapture` synchronizes its triple-buffered slot swap with a pthread mutex;
// `take_latest`/`current_view`/`drop` are called exclusively from the sender worker thread.
unsafe impl Send for PipeWireCaptureSession {}

impl PipeWireCaptureSession {
    pub(crate) fn start(fd: &OwnedFd, node: u32, pin: Option<(u32, u32)>) -> Result<Self> {
        let (pin_w, pin_h) = pin.unwrap_or((0, 0));
        let mut err = [0 as c_char; 256];
        let raw = unsafe {
            oplus_pw_capture_start(
                fd.as_raw_fd(),
                node,
                pin_w,
                pin_h,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        let Some(raw) = NonNull::new(raw) else {
            bail!("{}", c_err_string(&err));
        };
        Ok(Self { raw })
    }

    pub(crate) fn wait_negotiated(&self, timeout: Duration) -> Result<(u32, u32)> {
        let timeout_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
        let mut w = 0u32;
        let mut h = 0u32;
        let mut fmt: c_int = 0;
        let mut err = [0 as c_char; 256];
        let rc = unsafe {
            oplus_pw_capture_wait_negotiated(
                self.raw.as_ptr(),
                timeout_ms,
                &mut w,
                &mut h,
                &mut fmt,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc < 0 {
            bail!("PipeWire capture error: {}", c_err_string(&err));
        }
        if rc == 0 {
            bail!("video caps not negotiated within {timeout_ms}ms");
        }
        tracing::info!(
            width = w,
            height = h,
            fmt,
            "PipeWire portal capture negotiated"
        );
        Ok((w, h))
    }

    pub(crate) fn take_error(&self) -> Option<String> {
        let mut err = [0 as c_char; 256];
        let failed =
            unsafe { oplus_pw_capture_error(self.raw.as_ptr(), err.as_mut_ptr(), err.len()) };
        if failed != 0 {
            Some(c_err_string(&err))
        } else {
            None
        }
    }

    pub(crate) fn take_latest(&mut self) -> Option<CapturedView<'_>> {
        let mut raw = RawCapturedView::default();
        let ok = unsafe { oplus_pw_capture_take_latest(self.raw.as_ptr(), &mut raw) };
        if ok != 0 {
            Some(CapturedView {
                raw,
                _borrow: PhantomData,
            })
        } else {
            None
        }
    }

    pub(crate) fn current_view(&self) -> Option<CapturedView<'_>> {
        let mut raw = RawCapturedView::default();
        let ok = unsafe { oplus_pw_capture_current_view(self.raw.as_ptr(), &mut raw) };
        if ok != 0 {
            Some(CapturedView {
                raw,
                _borrow: PhantomData,
            })
        } else {
            None
        }
    }
}

impl Drop for PipeWireCaptureSession {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by `oplus_pw_capture_start` and is destroyed once.
        unsafe { oplus_pw_capture_stop(self.raw.as_ptr()) };
    }
}
