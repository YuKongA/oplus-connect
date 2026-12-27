use crate::cast_input::{self, InputFrame};
use crate::cast_media::VideoFrame;
use crate::cast_session::InputSender;
use crate::i18n::Locale;
use crate::theme::ThemePalette;
use crate::views::components::ControlExt;
use crate::views::components::WindowDragExt;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Height of the floating cast window's top toolbar (logical px).
pub const CAST_TOP_BAR_HEIGHT: f32 = 38.0;
const CAST_TOOL_SIZE: f32 = 24.0;
/// Horizontal bezel margin around the rounded phone screen (logical px).
pub const CAST_BEZEL_PAD_X: f32 = 2.0;
/// Normal desktop window corner radius when chrome is expanded (logical px).
pub const CAST_WINDOW_CORNER_RADIUS: f32 = 12.0;

// G2-continuous 3-cubic smooth corner curve: curvature ramps smoothly from κ = 0
// on straight edges at 1.5286648·r into an evenly rounded central arc (κ ≈ 1.05/r),
// avoiding both circular G1 kinks and superellipse 45° pinching.
const SCREEN_CORNER_RATIO: f32 = 0.088;
const CONTINUOUS_CORNER_REACH: f32 = 1.528_664_8;
const CORNER_P0: (f32, f32) = (CONTINUOUS_CORNER_REACH, 0.0);
const CORNER_C1: (f32, f32) = (1.088_493_2, 0.0);
const CORNER_C2: (f32, f32) = (0.868_406_9, 0.0);
const CORNER_P1: (f32, f32) = (0.669_934_3, 0.065_496);
const CORNER_C3: (f32, f32) = (0.384_134, 0.159_81);
const CORNER_C4: (f32, f32) = (CORNER_C3.1, CORNER_C3.0);
const CORNER_P2: (f32, f32) = (CORNER_P1.1, CORNER_P1.0);
const CORNER_C5: (f32, f32) = (CORNER_C2.1, CORNER_C2.0);
const CORNER_C6: (f32, f32) = (CORNER_C1.1, CORNER_C1.0);
const CORNER_P3: (f32, f32) = (CORNER_P0.1, CORNER_P0.0);

// Chrome auto-hide timings, trigger inset, and critically damped spring constants.
const CHROME_INITIAL_HOLD: Duration = Duration::from_millis(2200);
const CHROME_LEAVE_BAR_HOLD: Duration = Duration::from_millis(850);
const CHROME_LEAVE_WINDOW_HOLD: Duration = Duration::from_millis(650);
const CHROME_EDGE_TRIGGER_PX: f32 = 16.0;
const CHROME_INTERACTIVE_THRESHOLD: f32 = 0.25;
const SPRING_OMEGA_SHOW: f32 = 20.0;
const SPRING_OMEGA_HIDE: f32 = 15.0;

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Tests whether a logical window coordinate lies in the top or bottom chrome
/// trigger band (the bar itself plus a narrow strip along the screen's top or
/// bottom edge). Moving through the middle of the phone screen stays quiet.
fn is_pointer_in_chrome_edge(
    x: f32,
    y: f32,
    video_rect: (f32, f32, f32, f32),
    full_width_top_bar: bool,
) -> bool {
    let (vx0, vy0, vw, vh) = video_rect;
    let sx0 = (vx0 - CAST_BEZEL_PAD_X).max(0.0);
    let sx1 = vx0 + vw + CAST_BEZEL_PAD_X;
    let sy0 = (vy0 - CAST_TOP_BAR_HEIGHT).max(0.0);
    let sy1 = vy0 + vh + cast_input::NAV_BAR_HEIGHT;

    let in_x = x >= sx0 && x <= sx1;
    let in_top = if full_width_top_bar {
        y >= 0.0 && y <= vy0 + CHROME_EDGE_TRIGGER_PX
    } else {
        in_x && y >= sy0 && y <= vy0 + CHROME_EDGE_TRIGGER_PX
    };
    let in_bottom = in_x && y >= (vy0 + vh - CHROME_EDGE_TRIGGER_PX).max(vy0) && y <= sy1;
    in_top || in_bottom
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpringStep {
    Animating,
    Settled,
}

/// Critically damped spring + hold timer controlling floating chrome reveal/collapse.
struct ChromeSpring {
    pos: f32,
    vel: f32,
    hovering_chrome: bool,
    pressed_chrome: bool,
    keyboard_focus: bool,
    visible_until: Instant,
    last_tick: Instant,
}

impl ChromeSpring {
    fn new(now: Instant) -> Self {
        Self {
            pos: 1.0,
            vel: 0.0,
            hovering_chrome: false,
            pressed_chrome: false,
            keyboard_focus: false,
            visible_until: now + CHROME_INITIAL_HOLD,
            last_tick: now,
        }
    }

    fn should_show(&self, now: Instant) -> bool {
        self.keyboard_focus
            || self.hovering_chrome
            || self.pressed_chrome
            || now < self.visible_until
    }

    fn target(&self, now: Instant) -> f32 {
        if self.should_show(now) { 1.0 } else { 0.0 }
    }

    fn needs_animation(&self, now: Instant) -> bool {
        let target = self.target(now);
        (self.pos - target).abs() >= 0.0015 || self.vel.abs() >= 0.015
    }

    fn pending_hold_duration(&self, now: Instant) -> Option<Duration> {
        if self.keyboard_focus || self.hovering_chrome || self.pressed_chrome {
            return None;
        }
        self.visible_until.checked_duration_since(now)
    }

    fn set_hovering_chrome(&mut self, hovering: bool, now: Instant) {
        let was = self.hovering_chrome;
        self.hovering_chrome = hovering;
        if hovering || was {
            self.visible_until = now + CHROME_LEAVE_BAR_HOLD;
        }
    }

    fn set_pressed_chrome(&mut self, pressed: bool, now: Instant) {
        let was = self.pressed_chrome;
        self.pressed_chrome = pressed;
        if pressed || was {
            self.visible_until = now + CHROME_LEAVE_BAR_HOLD;
        }
    }

    fn on_pointer_leave(&mut self, now: Instant) {
        let leave_deadline = now + CHROME_LEAVE_WINDOW_HOLD;
        if self.hovering_chrome {
            self.hovering_chrome = false;
            self.visible_until = leave_deadline;
        } else if self.visible_until > leave_deadline {
            self.visible_until = leave_deadline;
        }
    }

    fn reset_clock(&mut self, now: Instant) {
        self.last_tick = now;
    }

    fn step(&mut self, now: Instant) -> SpringStep {
        let should_show = self.should_show(now);
        let target = if should_show { 1.0 } else { 0.0 };
        if (self.pos - target).abs() < 0.0015 && self.vel.abs() < 0.015 {
            self.vel = 0.0;
            self.last_tick = now;
            self.pos = target;
            return SpringStep::Settled;
        }
        let raw_dt = now.duration_since(self.last_tick);
        if raw_dt < Duration::from_millis(2) {
            return SpringStep::Animating;
        }
        let dt = raw_dt.as_secs_f32().clamp(0.002, 0.033);
        self.last_tick = now;

        let omega = if should_show {
            SPRING_OMEGA_SHOW
        } else {
            SPRING_OMEGA_HIDE
        };
        let accel = omega * omega * (target - self.pos) - 2.0 * omega * self.vel;
        self.vel += accel * dt;
        self.pos = (self.pos + self.vel * dt).clamp(0.0, 1.0);
        if (self.pos <= 0.0 && !should_show) || (self.pos >= 1.0 && should_show) {
            self.vel = 0.0;
        }
        SpringStep::Animating
    }

    fn pos(&self) -> f32 {
        self.pos.clamp(0.0, 1.0)
    }

    fn collapse_progress(&self) -> f32 {
        1.0 - self.pos()
    }

    /// Outer shell stays solid while shrinking down to the phone screen, then
    /// vanishes cleanly in the final sliver behind the rounded screen bezel.
    fn shell_alpha(&self) -> f32 {
        smoothstep(0.0, 0.14, self.pos())
    }

    /// Top tool buttons and bottom nav bar icons dissolve cleanly before the
    /// shrinking shell edges tuck behind the phone screen.
    fn controls_alpha(&self) -> f32 {
        smoothstep(0.25, 0.90, self.pos())
    }

    /// macOS native traffic light buttons stay fixed in the window frame, so
    /// they fade out before the shrinking top edge crosses them.
    #[cfg(any(target_os = "macos", test))]
    fn traffic_light_alpha(&self) -> f32 {
        smoothstep(0.55, 0.96, self.pos())
    }

    fn is_interactive(&self) -> bool {
        self.pos > CHROME_INTERACTIVE_THRESHOLD
    }
}

// Drain each wheel notch gradually to preserve the phone's continuous scrolling.
#[derive(Default)]
struct WheelState {
    budget: f32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    task: Option<Task<()>>,
}

impl WheelState {
    fn accumulate(&mut self, lines: f32, point: (i32, i32), size: (u32, u32)) {
        self.budget = (self.budget + lines / 3.0).clamp(-6.0, 6.0);
        (self.x, self.y) = point;
        (self.width, self.height) = size;
    }

    fn has_step(&self) -> bool {
        self.budget.abs() >= 1.0
    }

    fn take_step(&mut self) -> Option<InputFrame> {
        if !self.has_step() {
            return None;
        }
        let delta = self.budget.signum();
        self.budget -= delta;
        Some(cast_input::scroll(
            0,
            delta as i32,
            self.x,
            self.y,
            self.width,
            self.height,
        ))
    }

    fn release(&mut self) {
        // Dropping the GPUI task cancels its timer before input is released.
        *self = Self::default();
    }
}

// Navigation & toolbar glyphs as 16-unit SVGs; GPUI paints them as alpha masks
// tinted by the icon color.
const NAV_MENU_GLYPH: &[u8] = include_bytes!("../../assets/nav/ic_sysbar_recent.svg");
const NAV_HOME_GLYPH: &[u8] = include_bytes!("../../assets/nav/ic_sysbar_home.svg");
const NAV_BACK_GLYPH: &[u8] = include_bytes!("../../assets/nav/ic_sysbar_back.svg");
#[cfg(target_os = "macos")]
const PIN_GLYPH: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" d="M9.8 2.4l3.8 3.8-.9.9-1.4-.4-2.4 2.4.5 1.8-.9.9-2.5-2.5-3.2 3.2-.5-.5 3.2-3.2-2.5-2.5.9-.9 1.8.5 2.4-2.4-.4-1.4.9-.9z"/></svg>"#;

/// Computes the proportional phone screen nominal corner radius from dimensions.
/// Keeping this strictly proportional guarantees the cached video-space corner
/// mask and logical-space vector bezel stay locked together at every window size.
pub fn screen_corner_radius(video_w: f32, video_h: f32) -> f32 {
    (video_w.min(video_h) * SCREEN_CORNER_RATIO).max(0.0)
}

/// Interpolates the outer window shell corner radius: keeps the normal window
/// corner radius when expanded (`collapse = 0.0`) and expands smoothly to the
/// phone screen's corner radius as the window shrinks (`collapse = 1.0`).
pub fn shell_corner_radius(collapse: f32, screen_radius: f32) -> f32 {
    let t = collapse.clamp(0.0, 1.0);
    CAST_WINDOW_CORNER_RADIUS + (screen_radius - CAST_WINDOW_CORNER_RADIUS) * t
}

fn continuous_corner_radius(radius: f32, width: f32, height: f32) -> f32 {
    radius
        .max(0.0)
        .min((width.min(height) * 0.48) / CONTINUOUS_CORNER_REACH)
}

fn eval_cubic(
    p0: (f32, f32),
    c1: (f32, f32),
    c2: (f32, f32),
    p3: (f32, f32),
    t: f32,
) -> (f32, f32) {
    let mt = 1.0 - t;
    let mt2 = mt * mt;
    let t2 = t * t;
    let b0 = mt2 * mt;
    let b1 = 3.0 * mt2 * t;
    let b2 = 3.0 * mt * t2;
    let b3 = t2 * t;
    (
        b0 * p0.0 + b1 * c1.0 + b2 * c2.0 + b3 * p3.0,
        b0 * p0.1 + b1 * c1.1 + b2 * c2.1 + b3 * p3.1,
    )
}

fn point_to_segment_dist_sq(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let abx = b.0 - a.0;
    let aby = b.1 - a.1;
    let len_sq = abx * abx + aby * aby;
    let t = if len_sq > 1e-12 {
        (((p.0 - a.0) * abx + (p.1 - a.1) * aby) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = p.0 - (a.0 + abx * t);
    let dy = p.1 - (a.1 + aby * t);
    dx * dx + dy * dy
}

/// Builds a G2-continuous 3-cubic smooth-corner rectangle path (Apple continuous
/// corner curve) using native cubic Bézier segments, matching `SmoothCornerMask`
/// to the subpixel.
fn build_smooth_corner_path(
    bounds: Bounds<Pixels>,
    radius: f32,
    inset: f32,
    mut builder: PathBuilder,
) -> Option<Path> {
    let x0 = f32::from(bounds.origin.x) + inset;
    let y0 = f32::from(bounds.origin.y) + inset;
    let w = (f32::from(bounds.size.width) - inset * 2.0).max(1.0);
    let h = (f32::from(bounds.size.height) - inset * 2.0).max(1.0);
    let x1 = x0 + w;
    let y1 = y0 + h;
    let r = continuous_corner_radius((radius - inset).max(0.0), w, h);
    let reach = r * CONTINUOUS_CORNER_REACH;

    if reach <= 0.5 {
        builder.move_to(point(px(x0), px(y0)));
        builder.line_to(point(px(x1), px(y0)));
        builder.line_to(point(px(x1), px(y1)));
        builder.line_to(point(px(x0), px(y1)));
        builder.close();
        return builder.build().ok();
    }

    let tr = |p: (f32, f32)| point(px(x1 - p.0 * r), px(y0 + p.1 * r));
    let br = |p: (f32, f32)| point(px(x1 - p.0 * r), px(y1 - p.1 * r));
    let bl = |p: (f32, f32)| point(px(x0 + p.0 * r), px(y1 - p.1 * r));
    let tl = |p: (f32, f32)| point(px(x0 + p.0 * r), px(y0 + p.1 * r));

    // Top edge + top-right continuous corner (horizontal -> vertical).
    builder.move_to(point(px(x0 + reach), px(y0)));
    builder.line_to(tr(CORNER_P0));
    builder.cubic_bezier_to(tr(CORNER_P1), tr(CORNER_C1), tr(CORNER_C2));
    builder.cubic_bezier_to(tr(CORNER_P2), tr(CORNER_C3), tr(CORNER_C4));
    builder.cubic_bezier_to(tr(CORNER_P3), tr(CORNER_C5), tr(CORNER_C6));

    // Right edge + bottom-right continuous corner (vertical -> horizontal).
    builder.line_to(br(CORNER_P3));
    builder.cubic_bezier_to(br(CORNER_P2), br(CORNER_C6), br(CORNER_C5));
    builder.cubic_bezier_to(br(CORNER_P1), br(CORNER_C4), br(CORNER_C3));
    builder.cubic_bezier_to(br(CORNER_P0), br(CORNER_C2), br(CORNER_C1));

    // Bottom edge + bottom-left continuous corner (horizontal -> vertical).
    builder.line_to(bl(CORNER_P0));
    builder.cubic_bezier_to(bl(CORNER_P1), bl(CORNER_C1), bl(CORNER_C2));
    builder.cubic_bezier_to(bl(CORNER_P2), bl(CORNER_C3), bl(CORNER_C4));
    builder.cubic_bezier_to(bl(CORNER_P3), bl(CORNER_C5), bl(CORNER_C6));

    // Left edge + top-left continuous corner (vertical -> horizontal).
    builder.line_to(tl(CORNER_P3));
    builder.cubic_bezier_to(tl(CORNER_P2), tl(CORNER_C6), tl(CORNER_C5));
    builder.cubic_bezier_to(tl(CORNER_P1), tl(CORNER_C4), tl(CORNER_C3));
    builder.cubic_bezier_to(tl(CORNER_P0), tl(CORNER_C2), tl(CORNER_C1));

    builder.close();
    builder.build().ok()
}

fn smooth_corner_canvas(
    radius: f32,
    fill: Option<Hsla>,
    stroke: Option<(f32, Hsla)>,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            if let Some(fill_color) = fill
                && let Some(path) =
                    build_smooth_corner_path(bounds, radius, 0.0, PathBuilder::fill())
            {
                window.paint_path(path, fill_color);
            }
            if let Some((stroke_width, stroke_color)) = stroke
                && let Some(path) = build_smooth_corner_path(
                    bounds,
                    radius,
                    stroke_width * 0.5,
                    PathBuilder::stroke(px(stroke_width)),
                )
            {
                window.paint_path(path, stroke_color);
            }
        },
    )
    .absolute()
    .inset_0()
}

/// Sparse per-frame alpha mask for the four G2-continuous 3-cubic smooth corners
/// of a BGRA video frame. Built once per `(width, height)` and applied in-place
/// without touching RGB bytes (preventing dark halos under linear sampling).
struct SmoothCornerMask {
    width: u32,
    height: u32,
    expected_len: usize,
    pixels: Vec<(usize, u8)>,
}

impl SmoothCornerMask {
    fn new(width: u32, height: u32) -> Self {
        let expected_len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        let mut pixels = Vec::new();
        if width < 4 || height < 4 {
            return Self {
                width,
                height,
                expected_len,
                pixels,
            };
        }

        let w = width as f32;
        let h = height as f32;
        let r = continuous_corner_radius(screen_corner_radius(w, h), w, h);
        let reach = r * CONTINUOUS_CORNER_REACH;
        let patch = (reach.ceil() as u32 + 2).min(width / 2).min(height / 2);

        // Sample the 3 cubic Bézier segments into a monotonic polyline ordered by
        // increasing u ∈ [0, reach] (and decreasing v ∈ [reach, 0]).
        const SUB_STEPS: usize = 48;
        let segs = [
            (CORNER_P3, CORNER_C6, CORNER_C5, CORNER_P2),
            (CORNER_P2, CORNER_C4, CORNER_C3, CORNER_P1),
            (CORNER_P1, CORNER_C2, CORNER_C1, CORNER_P0),
        ];
        let mut curve = Vec::with_capacity(segs.len() * SUB_STEPS + 1);
        for (seg_idx, &(a, b, c, d)) in segs.iter().enumerate() {
            let start = usize::from(seg_idx > 0);
            for i in start..=SUB_STEPS {
                let t = i as f32 / SUB_STEPS as f32;
                let (u, v) = eval_cubic(a, b, c, d, t);
                curve.push((u * r, v * r));
            }
        }

        let stride = width as usize;
        for py in 0..patch {
            let v = py as f32 + 0.5;
            let row_top = py as usize * stride;
            let row_bottom = (height - 1 - py) as usize * stride;

            for px_col in 0..patch {
                let u = px_col as f32 + 0.5;
                if u >= reach {
                    break;
                }
                // Locate curve segment bracketing `u` (curve.u is monotonically increasing).
                let idx = curve.partition_point(|&(cu, _)| cu < u);
                let v_curve = if idx == 0 {
                    curve[0].1
                } else if idx >= curve.len() {
                    0.0
                } else {
                    let (u0, v0) = curve[idx - 1];
                    let (u1, v1) = curve[idx];
                    let t = if u1 > u0 { (u - u0) / (u1 - u0) } else { 0.0 };
                    v0 + (v1 - v0) * t
                };

                let alpha = if v > v_curve + 2.0 {
                    break;
                } else if v < v_curve - 2.0 {
                    0
                } else {
                    let lo = idx.saturating_sub(14);
                    let hi = (idx + 14).min(curve.len() - 1);
                    let mut min_dist_sq = f32::MAX;
                    for i in lo..hi {
                        let d2 = point_to_segment_dist_sq((u, v), curve[i], curve[i + 1]);
                        if d2 < min_dist_sq {
                            min_dist_sq = d2;
                        }
                    }
                    let dist = min_dist_sq.sqrt();
                    let sdf = if v < v_curve { dist } else { -dist };
                    let coverage = (0.5 - sdf).clamp(0.0, 1.0);
                    let a = (coverage * 255.0).round() as u8;
                    if a == 255 {
                        break;
                    }
                    a
                };

                let x_left = px_col as usize;
                let x_right = (width - 1 - px_col) as usize;
                pixels.push(((row_top + x_left) * 4 + 3, alpha));
                pixels.push(((row_top + x_right) * 4 + 3, alpha));
                pixels.push(((row_bottom + x_left) * 4 + 3, alpha));
                pixels.push(((row_bottom + x_right) * 4 + 3, alpha));
            }
        }

        Self {
            width,
            height,
            expected_len,
            pixels,
        }
    }

    fn apply(&self, bgra: &mut [u8]) {
        if bgra.len() < self.expected_len {
            return;
        }
        for &(alpha_offset, alpha) in &self.pixels {
            bgra[alpha_offset] = alpha;
        }
    }
}

pub struct CastWindow {
    frame: Option<Arc<RenderImage>>,
    corner_mask: Option<SmoothCornerMask>,
    size: (u32, u32),
    input: InputSender,
    #[cfg(target_os = "macos")]
    pinned: bool,
    chrome: ChromeSpring,
    chrome_animating: bool,
    chrome_hide_task: Option<Task<()>>,
    chrome_hide_deadline: Option<Instant>,
    #[cfg(target_os = "macos")]
    macos_window_configured: bool,
    #[cfg(target_os = "macos")]
    last_macos_controls_alpha: f32,
    #[cfg(target_os = "macos")]
    last_macos_pinned: Option<bool>,
    #[cfg(target_os = "macos")]
    last_macos_shadow_expanded: Option<bool>,
    title_locale: Option<Locale>,
    focus: FocusHandle,
    input_focus: FocusHandle,
    // Pin on macOS, Close on Linux: always available even with input disabled.
    window_tool_focus: FocusHandle,
    pressed: bool,
    // Throttle motion only; a release must never be dropped.
    last_pointer: Option<(u8, i32, i32, Instant)>,
    // Immediate hover cancels the phone's fling.
    release_at: Option<Instant>,
    wheel: WheelState,
    keyboard: cast_input::KeyboardState,
    subscriptions: Vec<Subscription>,
}

impl CastWindow {
    pub fn new(input: InputSender, cx: &mut Context<Self>) -> Self {
        let now = Instant::now();
        let mut this = Self {
            frame: None,
            corner_mask: None,
            size: (720, 1560),
            input,
            #[cfg(target_os = "macos")]
            pinned: false,
            chrome: ChromeSpring::new(now),
            chrome_animating: false,
            chrome_hide_task: None,
            chrome_hide_deadline: None,
            #[cfg(target_os = "macos")]
            macos_window_configured: false,
            #[cfg(target_os = "macos")]
            last_macos_controls_alpha: -1.0,
            #[cfg(target_os = "macos")]
            last_macos_pinned: None,
            #[cfg(target_os = "macos")]
            last_macos_shadow_expanded: None,
            title_locale: None,
            focus: cx.focus_handle(),
            input_focus: cx.focus_handle().tab_stop(true),
            window_tool_focus: cx.focus_handle().tab_stop(true),
            pressed: false,
            last_pointer: None,
            release_at: None,
            wheel: WheelState::default(),
            keyboard: cast_input::KeyboardState::default(),
            subscriptions: Vec::new(),
        };
        // Show chrome briefly on open so controls are discoverable, then smoothly
        // retract to the floating rounded phone screen.
        this.sync_chrome_state(cx);
        this
    }

    pub(crate) fn set_input_preference(&mut self, allowed: bool, cx: &mut Context<Self>) {
        self.input.set_preference(allowed);
        if !allowed {
            self.clear_revoked_input();
        }
        cx.notify();
    }

    // The media worker knows which downs made it onto the wire. Don't fill a
    // backlogged (possibly full) UI queue with releases for a revoked epoch.
    fn clear_revoked_input(&mut self) {
        self.wheel.release();
        self.keyboard = cast_input::KeyboardState::default();
        self.pressed = false;
        self.last_pointer = None;
        self.release_at = None;
    }

    pub fn release_input(&mut self) {
        self.wheel.release();
        if self.pressed {
            self.pressed = false;
            if let Some((_, x, y, _)) = self.last_pointer {
                self.send_pointer(cast_input::ACTION_UP, x, y);
            }
        }
        let input = &self.input;
        self.keyboard.release(|frame| {
            let _ = input.send(frame);
        });
        self.last_pointer = None;
    }

    fn focus_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if self.chrome.keyboard_focus {
            self.chrome.keyboard_focus = false;
            self.chrome.visible_until = Instant::now() + CHROME_LEAVE_BAR_HOLD;
            self.sync_chrome_state(cx);
            cx.notify();
        }
    }

    // This transparent window intentionally has no kit Root. Reserve F6 for
    // local controls; only intercept Tab and Escape once focus has left video.
    fn toolbar_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let local = self.chrome.keyboard_focus;
        match event.keystroke.key.as_str() {
            "f6" if event.is_held => {}
            "f6" if !local => {
                self.release_input();
                // A hidden toolbar isn't in the previous frame's tab map. Reveal
                // it immediately and focus a stable handle on the first paint.
                self.chrome.keyboard_focus = true;
                self.chrome.pos = 1.0;
                self.chrome.vel = 0.0;
                self.sync_chrome_state(cx);
                let first = if self.input.allowed() {
                    &self.input_focus
                } else {
                    &self.window_tool_focus
                };
                window.focus(first, cx);
                cx.notify();
            }
            "f6" | "escape" if local => self.focus_video(window, cx),
            "tab" if local && event.keystroke.modifiers.shift => window.focus_prev(cx),
            "tab" if local => window.focus_next(cx),
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn handle_chrome_pointer_move(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let video_rect = self.video_rect(window);
        let hovering = !self.pressed
            && is_pointer_in_chrome_edge(
                f32::from(position.x),
                f32::from(position.y),
                video_rect,
                cfg!(target_os = "macos"),
            );
        self.chrome.set_hovering_chrome(hovering, Instant::now());
        self.sync_chrome_state(cx);
    }

    fn handle_chrome_pointer_leave(&mut self, cx: &mut Context<Self>) {
        self.chrome.on_pointer_leave(Instant::now());
        self.sync_chrome_state(cx);
    }

    fn set_chrome_pressed(&mut self, pressed: bool, cx: &mut Context<Self>) {
        self.chrome.set_pressed_chrome(pressed, Instant::now());
        self.sync_chrome_state(cx);
    }

    fn sync_chrome_state(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        if self.chrome.needs_animation(now) {
            self.chrome_hide_task = None;
            self.chrome_hide_deadline = None;
            if !self.chrome_animating {
                self.chrome_animating = true;
                self.chrome.reset_clock(now);
                cx.notify();
            }
            return;
        }
        self.chrome_animating = false;
        self.sync_chrome_hold_timer(now, cx);
    }

    fn sync_chrome_hold_timer(&mut self, now: Instant, cx: &mut Context<Self>) {
        if let Some(wait) = self.chrome.pending_hold_duration(now) {
            let deadline = self.chrome.visible_until;
            if self.chrome_hide_deadline != Some(deadline) || self.chrome_hide_task.is_none() {
                self.chrome_hide_deadline = Some(deadline);
                let executor = cx.background_executor().clone();
                self.chrome_hide_task = Some(cx.spawn(async move |this, app| {
                    executor.timer(wait + Duration::from_millis(5)).await;
                    let _ = this.update(app, |view, cx| {
                        if view.chrome_hide_deadline == Some(deadline) {
                            view.chrome_hide_task = None;
                            view.chrome_hide_deadline = None;
                            view.sync_chrome_state(cx);
                        }
                    });
                }));
            }
        } else {
            self.chrome_hide_task = None;
            self.chrome_hide_deadline = None;
        }
    }

    #[cfg(target_os = "macos")]
    fn toggle_pin(&mut self, cx: &mut Context<Self>) {
        self.pinned = !self.pinned;
        cx.notify();
    }

    fn queue_scroll(&mut self, lines: f32, point: (i32, i32), cx: &mut Context<Self>) {
        let input = &self.input;
        if !input.enabled() || input.is_closed() {
            return;
        };
        self.wheel.accumulate(lines, point, self.size);
        if !self.wheel.has_step() {
            self.wheel.task.take();
            return;
        }
        if self.wheel.task.is_some() {
            return;
        }
        let input = input.clone();
        let executor = cx.background_executor().clone();
        self.wheel.task = Some(cx.spawn(async move |this, app| {
            loop {
                executor.timer(Duration::from_millis(16)).await;
                let draining = this.update(app, |view, _| {
                    if let Some(packet) = view.wheel.take_step()
                        && input.send(packet).is_ok()
                        && view.wheel.has_step()
                    {
                        return true;
                    }
                    view.wheel.task.take();
                    false
                });
                if !matches!(draining, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn key_changed(&mut self, event: &Keystroke, pressed: bool) {
        if !self.input.enabled() {
            return;
        }
        let meta = cast_input::meta_state(
            event.modifiers.shift,
            event.modifiers.control,
            event.modifiers.alt,
        );
        let input = &self.input;
        self.keyboard.key_changed(
            cast_input::android_keycode(&event.key),
            meta,
            pressed,
            |frame| {
                let _ = input.send(frame);
            },
        );
    }

    fn send_pointer(&mut self, action: u8, x: i32, y: i32) {
        let now = Instant::now();
        // Always forward presses and releases, even at the same coordinates.
        let throttle = matches!(
            action,
            cast_input::ACTION_MOVE | cast_input::ACTION_HOVER_MOVE
        );
        if action == cast_input::ACTION_HOVER_MOVE
            && let Some(at) = self.release_at
            && at.elapsed() < Duration::from_millis(250)
        {
            return;
        }
        if action == cast_input::ACTION_UP {
            self.release_at = Some(now);
        }
        if throttle && let Some((last_action, last_x, last_y, at)) = self.last_pointer {
            let unchanged = last_action == action && last_x == x && last_y == y;
            let too_soon = at.elapsed() < Duration::from_millis(16);
            if unchanged || too_soon {
                return;
            }
        }
        self.last_pointer = Some((action, x, y, now));
        self.send(cast_input::touch(action, x, y, self.size.0, self.size.1));
    }

    fn send(&self, frame: InputFrame) {
        let _ = self.input.send(frame);
    }

    /// Exact logical `(left, top, video_w, video_h)` of the rounded phone screen
    /// inside the window, shared between layout painting and input mapping.
    fn video_rect(&self, window: &Window) -> (f32, f32, f32, f32) {
        let bounds = window.bounds();
        let inner_w = (f32::from(bounds.size.width) - CAST_BEZEL_PAD_X * 2.0).max(1.0);
        let win_h = f32::from(bounds.size.height);
        let (rel_left, top, scale) = cast_input::picture_rect(
            (inner_w, win_h),
            CAST_TOP_BAR_HEIGHT,
            cast_input::NAV_BAR_HEIGHT,
            self.size,
        );
        let video_w = (self.size.0.max(1) as f32 * scale).max(1.0);
        let video_h = (self.size.1.max(1) as f32 * scale).max(1.0);
        (rel_left + CAST_BEZEL_PAD_X, top, video_w, video_h)
    }

    /// Map a window point into phone pixels through the displayed rounded screen.
    fn phone_point(&self, position: Point<Pixels>, window: &Window) -> (i32, i32) {
        let bounds = window.bounds();
        let inner_w = (f32::from(bounds.size.width) - CAST_BEZEL_PAD_X * 2.0).max(1.0);
        cast_input::to_phone(
            (
                f32::from(position.x) - CAST_BEZEL_PAD_X,
                f32::from(position.y),
            ),
            (inner_w, f32::from(bounds.size.height)),
            CAST_TOP_BAR_HEIGHT,
            cast_input::NAV_BAR_HEIGHT,
            self.size,
        )
    }

    /// Press and release once with an Android navigation keycode.
    fn send_nav_key(&self, keycode: u8) {
        let input = &self.input;
        let _ = input.send(cast_input::key(keycode.into(), 0, true));
        let _ = input.send(cast_input::key(keycode.into(), 0, false));
    }

    /// Keeps floating chrome expanded while a toolbar or nav button is held down.
    fn bind_chrome_press(
        el: Stateful<Div>,
        stop_propagation: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        // Clicks (especially Android navigation) must not move keyboard
        // focus away from the video. Keyboard activation still uses GPUI.
        el.capture_any_mouse_down(|_, window, _| window.prevent_default())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if stop_propagation {
                        cx.stop_propagation();
                    }
                    if this.chrome.is_interactive() {
                        this.set_chrome_pressed(true, cx);
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.set_chrome_pressed(false, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.set_chrome_pressed(false, cx);
                }),
            )
    }

    fn tool_circle_button(
        id: &'static str,
        active: bool,
        interactive: bool,
        tooltip: (&'static str, Option<&'static str>),
        palette: ThemePalette,
        icon: AnyElement,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (tooltip_label, hint) = tooltip;
        let bg = if active {
            palette.accent_bg
        } else {
            palette.subtle_btn_bg
        };
        let hover_bg = if active {
            palette.accent.opacity(0.22)
        } else {
            palette.subtle_btn_hover
        };
        Self::bind_chrome_press(
            div()
                .id(id)
                .size(px(CAST_TOOL_SIZE))
                .rounded_full()
                .bg(bg)
                .when(interactive, |el| {
                    el.cursor_pointer().hover(move |s| s.bg(hover_bg))
                })
                .flex()
                .items_center()
                .justify_center()
                .control(tooltip_label, interactive, palette)
                .tooltip(move |window, cx| {
                    let tooltip = match hint {
                        Some(hint) => Tooltip::new(format!("{tooltip_label}\n{hint}")),
                        None => Tooltip::new(tooltip_label),
                    };
                    crate::theme::Theme::apply_ui_font(tooltip, cx).build(window, cx)
                }),
            true,
            cx,
        )
        .child(icon)
    }

    fn top_bar(
        &self,
        locale: Locale,
        palette: ThemePalette,
        opacity: f32,
        interactive: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let input_tip = locale.text(if !self.input.allowed() {
            "cast.input_disabled"
        } else if self.input.enabled() {
            "cast.input_on"
        } else {
            "cast.input_off"
        });
        let input_btn = Self::tool_circle_button(
            "cast-tool-input",
            self.input.enabled(),
            interactive && self.input.allowed(),
            (input_tip, Some(locale.text("cast.keyboard_hint"))),
            palette,
            Icon::new(IconName::Keyboard)
                .size(px(13.0))
                .text_color(if self.input.enabled() {
                    palette.accent
                } else {
                    palette.text_secondary
                })
                .into_any_element(),
            cx,
        )
        .when(interactive && self.input.allowed(), |el| {
            el.track_focus(&self.input_focus)
        })
        .on_click(cx.listener(|this, _, _, cx| {
            if !this.chrome.is_interactive() || !this.input.allowed() {
                return;
            }
            this.input.toggle_pause();
            if !this.input.enabled() {
                this.clear_revoked_input();
            }
            cx.notify();
        }));

        #[cfg(target_os = "macos")]
        let pin_btn = {
            let pin_tip = locale.text(if self.pinned {
                "cast.unpin"
            } else {
                "cast.pin"
            });
            Some(
                Self::tool_circle_button(
                    "cast-tool-pin",
                    self.pinned,
                    interactive,
                    (pin_tip, None),
                    palette,
                    Icon::default()
                        .data(PIN_GLYPH)
                        .size(px(13.0))
                        .text_color(if self.pinned {
                            palette.accent
                        } else {
                            palette.text_secondary
                        })
                        .into_any_element(),
                    cx,
                )
                .when(interactive, |el| el.track_focus(&self.window_tool_focus))
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.chrome.is_interactive() {
                        return;
                    }
                    this.toggle_pin(cx);
                })),
            )
        };
        #[cfg(not(target_os = "macos"))]
        let pin_btn: Option<Stateful<Div>> = None;

        #[cfg(not(target_os = "macos"))]
        let close_btn = Some(
            Self::bind_chrome_press(
                div()
                    .id("cast-win-close")
                    .control(locale.text("window.close"), interactive, palette)
                    .when(interactive, |el| el.track_focus(&self.window_tool_focus))
                    .size(px(CAST_TOOL_SIZE))
                    .rounded_full()
                    .bg(palette.subtle_btn_bg)
                    .when(interactive, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(palette.danger_bg).text_color(palette.danger))
                    })
                    .text_color(palette.text_secondary)
                    .flex()
                    .items_center()
                    .justify_center(),
                true,
                cx,
            )
            .on_click(cx.listener(|this, _, window, _| {
                if this.chrome.is_interactive() {
                    this.input.stop();
                    window.remove_window();
                }
            }))
            .child(Icon::new(IconName::X).size(px(13.0))),
        );
        #[cfg(target_os = "macos")]
        let close_btn: Option<Stateful<Div>> = None;

        div()
            .id("cast-top-bar")
            .h(px(CAST_TOP_BAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .px(px(if cfg!(target_os = "macos") {
                10.
            } else {
                (CAST_TOP_BAR_HEIGHT - CAST_TOOL_SIZE) / 2.
            }))
            .flex()
            .items_center()
            .justify_between()
            .opacity(opacity)
            .window_drag_area()
            .child(div().flex_1().h_full())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .flex_shrink_0()
                    .children(pin_btn)
                    .child(input_btn)
                    .children(close_btn),
            )
    }

    /// Bottom bar split into three equal clickable pills matching Android nav keys.
    fn nav_bar(
        &self,
        locale: Locale,
        palette: ThemePalette,
        opacity: f32,
        interactive: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let nav_button = |id: &'static str,
                          glyph: &'static [u8],
                          label: &'static str,
                          keycode: u8,
                          cx: &mut Context<Self>| {
            Self::bind_chrome_press(
                div()
                    .id(id)
                    .flex_1()
                    .h_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(interactive, |el| el.cursor_pointer())
                    .control(label, interactive, palette)
                    .tooltip(move |window, cx| {
                        crate::theme::Theme::apply_ui_font(Tooltip::new(label), cx)
                            .build(window, cx)
                    }),
                false,
                cx,
            )
            .on_click(cx.listener(move |this, _, _, _| {
                if this.chrome.is_interactive() && this.input.enabled() {
                    this.send_nav_key(keycode);
                }
            }))
            .child(
                div()
                    .size_full()
                    .max_w(px(88.0))
                    .rounded(px(7.0))
                    .when(interactive, |el| {
                        el.hover(move |style| style.bg(palette.surface_hover))
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::default()
                            .data(glyph)
                            .size(px(17.0))
                            .text_color(palette.text_secondary),
                    ),
            )
        };

        div()
            .id("cast-nav-bar")
            .h(px(cast_input::NAV_BAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .px(px(6.0))
            .flex()
            .items_center()
            .opacity(opacity)
            .child(nav_button(
                "cast-nav-menu",
                NAV_MENU_GLYPH,
                locale.text("cast.nav.recent_apps"),
                cast_input::KEYCODE_APP_SWITCH,
                cx,
            ))
            .child(nav_button(
                "cast-nav-home",
                NAV_HOME_GLYPH,
                locale.text("cast.nav.home"),
                cast_input::KEYCODE_HOME,
                cx,
            ))
            .child(nav_button(
                "cast-nav-back",
                NAV_BACK_GLYPH,
                locale.text("cast.nav.back"),
                cast_input::KEYCODE_BACK,
                cx,
            ))
    }

    pub fn dimensions(&self) -> (u32, u32) {
        self.size
    }

    /// Transfer the frame buffer without a second per-frame copy, applying only
    /// the sparse G2 smooth-corner alpha mask to the four corner patches.
    pub fn set_frame(
        &mut self,
        mut frame: VideoFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .corner_mask
            .as_ref()
            .is_none_or(|mask| mask.width != frame.width || mask.height != frame.height)
        {
            self.corner_mask = Some(SmoothCornerMask::new(frame.width, frame.height));
        }
        if let Some(mask) = self.corner_mask.as_ref() {
            mask.apply(&mut frame.data);
        }
        let Some(buffer) = image::ImageBuffer::from_raw(frame.width, frame.height, frame.data)
        else {
            return;
        };
        self.size = (frame.width, frame.height);
        let image = Arc::new(RenderImage::new([image::Frame::new(buffer)]));
        if let Some(old) = self.frame.replace(image)
            && let Err(error) = window.drop_image(old)
        {
            tracing::warn!(%error, "could not evict previous cast image");
        }
        cx.notify();
    }
}

impl Drop for CastWindow {
    fn drop(&mut self) {
        // Native close can precede the root's deferred close notification.
        // The media worker, not this window's queue, owns final releases.
        self.input.stop();
    }
}

impl Render for CastWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = Locale::current(cx);
        let palette = crate::theme::Theme::sync_for_window(window, cx);
        let window_title = locale.text("app.cast_title");
        if self.title_locale != Some(locale) {
            window.set_window_title(window_title);
            self.title_locale = Some(locale);
        }
        if self.subscriptions.is_empty() {
            window.focus(&self.focus, cx);
            self.subscriptions
                .push(cx.on_focus_lost(window, |this, window, cx| {
                    // For example, settings disabled the focused nav button.
                    this.focus_video(window, cx);
                }));
            self.subscriptions
                .push(cx.on_blur(&self.focus, window, |this, _, cx| {
                    this.release_input();
                    this.set_chrome_pressed(false, cx);
                }));
            self.subscriptions
                .push(cx.observe_window_activation(window, |this, window, cx| {
                    if !window.is_window_active() {
                        this.release_input();
                        this.set_chrome_pressed(false, cx);
                    }
                }));
            self.subscriptions
                .push(cx.observe_window_appearance(window, |_, window, cx| {
                    crate::theme::Theme::sync_for_window(window, cx);
                    window.refresh();
                }));
        }

        // Advance the critically damped spring locked to the display's vsync
        // (120Hz on ProMotion / 60Hz on standard displays) via request_animation_frame.
        let now = Instant::now();
        if self.chrome_animating || self.chrome.needs_animation(now) {
            let step = if cx.reduce_motion() {
                self.chrome.pos = self.chrome.target(now);
                self.chrome.vel = 0.0;
                self.chrome.last_tick = now;
                SpringStep::Settled
            } else {
                self.chrome.step(now)
            };
            match step {
                SpringStep::Animating => {
                    self.chrome_animating = true;
                    window.request_animation_frame();
                }
                SpringStep::Settled => {
                    self.chrome_animating = false;
                    self.sync_chrome_hold_timer(now, cx);
                }
            }
        }

        let collapse = self.chrome.collapse_progress();
        let shell_alpha = self.chrome.shell_alpha();
        let controls_alpha = self.chrome.controls_alpha();
        let interactive = self.chrome.is_interactive();
        let show_shell = shell_alpha > 0.002;

        #[cfg(target_os = "macos")]
        {
            let traffic_alpha = self.chrome.traffic_light_alpha();
            let settled_expanded = if !self.chrome_animating {
                Some(self.chrome.pos() >= 0.5)
            } else {
                None
            };
            let shadow_changed =
                settled_expanded.is_some() && settled_expanded != self.last_macos_shadow_expanded;
            if shadow_changed {
                self.last_macos_shadow_expanded = settled_expanded;
            }
            let alpha_changed = (traffic_alpha - self.last_macos_controls_alpha).abs() > 0.002;
            let pin_changed = self.last_macos_pinned != Some(self.pinned);
            if !self.macos_window_configured || alpha_changed || pin_changed || shadow_changed {
                let configured = macos_window::sync_chrome(
                    window_title,
                    traffic_alpha,
                    self.pinned,
                    !self.macos_window_configured,
                    shadow_changed,
                );
                if configured {
                    self.macos_window_configured = true;
                    self.last_macos_controls_alpha = traffic_alpha;
                    self.last_macos_pinned = Some(self.pinned);
                }
            }
        }

        let (_, _, video_w, video_h) = self.video_rect(window);
        let screen_r = screen_corner_radius(video_w, video_h);
        let shell_w = video_w + CAST_BEZEL_PAD_X * 2.0;
        let shell_h = video_h + CAST_TOP_BAR_HEIGHT + cast_input::NAV_BAR_HEIGHT;
        let shell_r = shell_corner_radius(collapse, screen_r);
        let top_inset = collapse * CAST_TOP_BAR_HEIGHT;
        let bottom_inset = collapse * cast_input::NAV_BAR_HEIGHT;
        let side_inset = collapse * CAST_BEZEL_PAD_X;

        let shell_bg: Hsla = if palette.is_dark {
            rgb(0x242428).into()
        } else {
            rgb(0xEDEDEE).into()
        };
        let shell_border: Hsla = if palette.is_dark {
            rgba(0xFFFFFF1C).into()
        } else {
            rgb(0xC8C8CA).into()
        };
        let bezel_border: Hsla = if palette.is_dark {
            rgba(0xFFFFFF22).into()
        } else {
            rgba(0x00000022).into()
        };

        let video_surface = div()
            .id("cast-video-surface")
            .absolute()
            .left(px(CAST_BEZEL_PAD_X))
            .top(px(CAST_TOP_BAR_HEIGHT))
            .w(px(video_w))
            .h(px(video_h))
            .track_focus(&self.focus)
            .aria_label(locale.text("cast.title"))
            .aria_description(locale.text("cast.keyboard_hint"))
            .aria_keyshortcuts("F6")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus_video(window, cx);
                    if !this.input.enabled() || this.pressed {
                        return;
                    }
                    this.pressed = true;
                    let (x, y) = this.phone_point(event.position, window);
                    this.send_pointer(cast_input::ACTION_DOWN, x, y);
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    if !this.pressed {
                        return;
                    }
                    this.pressed = false;
                    let (x, y) = this.phone_point(event.position, window);
                    this.send_pointer(cast_input::ACTION_UP, x, y);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, _cx| {
                if !this.input.enabled() {
                    return;
                }
                let (x, y) = this.phone_point(event.position, window);
                if this.pressed && event.pressed_button != Some(MouseButton::Left) {
                    this.pressed = false;
                    this.send_pointer(cast_input::ACTION_UP, x, y);
                    return;
                }
                let action = if this.pressed {
                    cast_input::ACTION_MOVE
                } else {
                    cast_input::ACTION_HOVER_MOVE
                };
                this.send_pointer(action, x, y);
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    if !this.pressed {
                        return;
                    }
                    this.pressed = false;
                    let (x, y) = this.phone_point(event.position, window);
                    this.send_pointer(cast_input::ACTION_UP, x, y);
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                if !this.input.enabled() {
                    return;
                }
                // Three desktop lines make one phone scroll unit.
                let lines = match event.delta {
                    ScrollDelta::Lines(lines) => lines.y,
                    ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / 40.0,
                };
                if !lines.is_finite() || lines == 0.0 {
                    return;
                }
                let point = this.phone_point(event.position, window);
                this.queue_scroll(lines, point, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, _cx| {
                this.key_changed(&event.keystroke, true);
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _window, _cx| {
                if event.keystroke.key != "f6" {
                    this.key_changed(&event.keystroke, false);
                }
            }))
            .on_modifiers_changed(cx.listener(
                |this, event: &ModifiersChangedEvent, _window, _cx| {
                    if !this.input.enabled() {
                        return;
                    }
                    let meta = cast_input::meta_state(
                        event.modifiers.shift,
                        event.modifiers.control,
                        event.modifiers.alt,
                    );
                    let input = &this.input;
                    this.keyboard.modifiers_changed(meta, |frame| {
                        let _ = input.send(frame);
                    });
                },
            ))
            .when(self.frame.is_none(), |el| {
                el.child(smooth_corner_canvas(
                    screen_r,
                    Some(rgb(0x14161A).into()),
                    None,
                ))
            })
            .children(self.frame.clone().map(|frame| {
                img(ImageSource::Render(frame))
                    .size_full()
                    .object_fit(ObjectFit::Fill)
            }))
            .child(smooth_corner_canvas(
                screen_r,
                None,
                Some((1.0, bezel_border)),
            ));

        // Collapsing outer shell sits behind the stationary smooth-corner phone screen.
        // When expanded it keeps the normal desktop window corner radius; as it
        // shrinks inward to the phone screen, its smooth corners expand to match
        // the screen's corner radius and vanish behind the bezel.
        let shell_backdrop = show_shell.then(|| {
            div()
                .id("cast-floating-shell")
                .absolute()
                .left(px(side_inset))
                .right(px(side_inset))
                .top(px(top_inset))
                .bottom(px(bottom_inset))
                .flex()
                .flex_col()
                .justify_between()
                .child(smooth_corner_canvas(
                    shell_r,
                    Some(shell_bg.opacity(shell_alpha)),
                    Some((1.0, shell_border.opacity(shell_alpha))),
                ))
                .child(self.top_bar(locale, palette, controls_alpha, interactive, cx))
                .child(self.nav_bar(
                    locale,
                    palette,
                    controls_alpha,
                    interactive && self.input.enabled(),
                    cx,
                ))
        });
        let stage = div()
            .id("cast-stage")
            .relative()
            .w(px(shell_w))
            .h(px(shell_h))
            .children(shell_backdrop)
            .child(video_surface);

        crate::theme::Theme::apply_ui_font(
            div()
                .id("cast-window-root")
                .size_full()
                .bg(transparent_black())
                .flex()
                .items_center()
                .justify_center(),
            cx,
        )
        .capture_key_down(cx.listener(Self::toolbar_key))
        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
            this.handle_chrome_pointer_move(event.position, window, cx);
        }))
        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            if !*hovered {
                this.handle_chrome_pointer_leave(cx);
            }
        }))
        .child(stage)
    }
}

#[cfg(target_os = "macos")]
mod macos_window {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSApplication, NSColor, NSFloatingWindowLevel, NSNormalWindowLevel, NSWindow,
        NSWindowButton, NSWindowStyleMask,
    };

    fn find_cast_window(
        mtm: MainThreadMarker,
        expected_title: &str,
    ) -> Option<objc2::rc::Retained<NSWindow>> {
        let app = NSApplication::sharedApplication(mtm);
        let windows = app.windows();
        windows
            .iter()
            .find(|win| win.title().to_string() == expected_title)
    }

    pub(super) fn sync_chrome(
        title: &str,
        alpha: f32,
        pinned: bool,
        configure_clear_bg: bool,
        invalidate_shadow: bool,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(win) = find_cast_window(mtm, title) else {
            return false;
        };
        if configure_clear_bg {
            // Override GPUI's alpha=0.0001 background with true clearColor so
            // macOS trims the window silhouette & drop shadow to the visible
            // rounded phone screen once the outer shell shrinks away.
            win.setOpaque(false);
            win.setBackgroundColor(Some(&NSColor::clearColor()));
            win.setHasShadow(true);
        }
        let desired_level = if pinned {
            NSFloatingWindowLevel
        } else {
            NSNormalWindowLevel
        };
        if win.level() != desired_level {
            win.setLevel(desired_level);
        }
        let btn_alpha = if win.styleMask().contains(NSWindowStyleMask::FullScreen) {
            1.0
        } else {
            f64::from(alpha.clamp(0.0, 1.0))
        };
        for kind in [
            NSWindowButton::CloseButton,
            NSWindowButton::MiniaturizeButton,
            NSWindowButton::ZoomButton,
        ] {
            if let Some(button) = win.standardWindowButton(kind) {
                button.setAlphaValue(btn_alpha);
            }
        }
        if invalidate_shadow {
            win.invalidateShadow();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Bounds, CAST_TOP_BAR_HEIGHT, CAST_WINDOW_CORNER_RADIUS, CHROME_INITIAL_HOLD,
        CHROME_LEAVE_BAR_HOLD, CHROME_LEAVE_WINDOW_HOLD, ChromeSpring, Duration, Instant,
        PathBuilder, SCREEN_CORNER_RATIO, SmoothCornerMask, SpringStep, Task, WheelState,
        build_smooth_corner_path, cast_input, is_pointer_in_chrome_edge, point, px,
        screen_corner_radius, shell_corner_radius, size,
    };

    #[test]
    fn cast_focus_routes_remote_tab_and_keeps_local_navigation_on_the_toolbar() {
        use super::{CastWindow, InputSender};
        use gpui_kit::{KeyUpEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext};

        let (cancel, _) = tokio::sync::watch::channel(false);
        let (input, mut rx) = InputSender::channel(true, cancel);
        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::i18n::init_with_preference(Default::default(), cx);
            crate::theme::Theme::init_with_mode(Default::default(), cx);
            cx.set_reduce_motion(true);
        });
        let handle = app.open_window(size(px(364.), px(862.)), |_, cx| {
            let mut view = CastWindow::new(input.clone(), cx);
            view.chrome.visible_until = Instant::now();
            view
        });
        let view = handle.root(&mut app).unwrap();
        let mut ui = VisualTestContext::from_window(handle.into(), &app);
        ui.run_until_parked();
        let key = |ui: &mut VisualTestContext, name: &'static str| {
            ui.simulate_keystrokes(name);
            ui.simulate_event(KeyUpEvent {
                keystroke: Keystroke::parse(name).unwrap(),
            });
        };
        let mut assert_remote_key = |code| {
            for pressed in [true, false] {
                assert_eq!(rx.try_recv().unwrap().1, cast_input::key(code, 0, pressed));
            }
        };
        ui.update(|window, cx| {
            let view = view.read(cx);
            assert!(view.focus.is_focused(window));
            assert!(!view.chrome.is_interactive());
        });
        key(&mut ui, "tab");
        assert_remote_key(61);
        key(&mut ui, "f6");
        ui.update(|window, cx| {
            let view = view.read(cx);
            assert!(view.input_focus.is_focused(window));
            assert!(
                view.chrome
                    .should_show(Instant::now() + Duration::from_secs(10))
            );
        });
        key(&mut ui, "tab");
        ui.update(|window, cx| assert!(!view.read(cx).input_focus.is_focused(window)));
        key(&mut ui, "shift-tab");
        key(&mut ui, "enter");
        assert!(!input.enabled());
        key(&mut ui, "space");
        assert!(input.enabled());
        key(&mut ui, "escape");
        ui.update(|window, cx| assert!(view.read(cx).focus.is_focused(window)));
        ui.simulate_click(point(px(182.), px(840.)), Modifiers::default());
        assert_remote_key(cast_input::KEYCODE_HOME.into());
        key(&mut ui, "tab");
        assert_remote_key(61);
        key(&mut ui, "f6");
        key(&mut ui, "f6");
        ui.update(|window, cx| assert!(view.read(cx).focus.is_focused(window)));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn chrome_edge_trigger_ignores_middle_of_phone_screen() {
        // Video rect inside a 364x862 logical window: left=2, top=38, w=360, h=780.
        let rect = (2.0, CAST_TOP_BAR_HEIGHT, 360.0, 780.0);
        // Top bar and top 16px of video wake chrome.
        assert!(is_pointer_in_chrome_edge(180.0, 12.0, rect, true));
        assert!(is_pointer_in_chrome_edge(180.0, 50.0, rect, true));
        // Middle of phone screen stays quiet.
        assert!(!is_pointer_in_chrome_edge(180.0, 400.0, rect, true));
        assert!(!is_pointer_in_chrome_edge(180.0, 70.0, rect, true));
        assert!(!is_pointer_in_chrome_edge(180.0, 790.0, rect, true));
        // Bottom 16px of video and bottom nav bar wake chrome.
        assert!(is_pointer_in_chrome_edge(180.0, 808.0, rect, true));
        assert!(is_pointer_in_chrome_edge(180.0, 840.0, rect, true));
        // Non-macOS top bar respects horizontal shell bounds, macOS allows full width.
        assert!(is_pointer_in_chrome_edge(0.0, 10.0, rect, true));
        assert!(!is_pointer_in_chrome_edge(420.0, 10.0, rect, false));
        assert!(is_pointer_in_chrome_edge(420.0, 10.0, rect, true));
    }

    #[test]
    fn chrome_spring_holds_on_open_collapses_smoothly_and_reverses_on_edge_hover() {
        let t0 = Instant::now();
        let mut spring = ChromeSpring::new(t0);
        assert!(spring.should_show(t0));
        assert!(!spring.needs_animation(t0));
        assert!(spring.is_interactive());
        assert_eq!(spring.shell_alpha(), 1.0);
        assert_eq!(spring.controls_alpha(), 1.0);
        assert_eq!(spring.traffic_light_alpha(), 1.0);
        assert_eq!(spring.collapse_progress(), 0.0);

        // Still held just before the initial 2.2s grace period expires.
        let almost_expired = t0 + CHROME_INITIAL_HOLD - Duration::from_millis(10);
        assert!(spring.should_show(almost_expired));

        // After 2.2s, spring collapses monotonically to 0 without overshoot (even at 120Hz ~8ms).
        let mut now = t0 + CHROME_INITIAL_HOLD + Duration::from_millis(10);
        spring.reset_clock(now);
        assert!(spring.needs_animation(now));
        let mut prev = spring.pos;
        let mut settled = false;
        for _ in 0..140 {
            now += Duration::from_millis(8);
            match spring.step(now) {
                SpringStep::Animating => {
                    assert!(spring.pos <= prev + 1e-5);
                    assert!(spring.pos >= 0.0);
                    prev = spring.pos;
                }
                SpringStep::Settled => {
                    settled = true;
                    break;
                }
            }
        }
        assert!(settled);
        assert_eq!(spring.pos, 0.0);
        assert_eq!(spring.collapse_progress(), 1.0);
        assert_eq!(spring.shell_alpha(), 0.0);
        assert_eq!(spring.controls_alpha(), 0.0);
        assert_eq!(spring.traffic_light_alpha(), 0.0);
        assert!(!spring.is_interactive());

        // Hovering an edge springs open cleanly; leaving into video center holds 850ms.
        spring.set_hovering_chrome(true, now);
        spring.reset_clock(now);
        for _ in 0..140 {
            now += Duration::from_millis(8);
            if matches!(spring.step(now), SpringStep::Settled) {
                break;
            }
        }
        assert_eq!(spring.pos, 1.0);

        spring.set_hovering_chrome(false, now);
        assert!(spring.should_show(now + CHROME_LEAVE_BAR_HOLD - Duration::from_millis(20)));
        assert!(!spring.should_show(now + CHROME_LEAVE_BAR_HOLD + Duration::from_millis(20)));

        // Leaving window uses the shorter 650ms hold; holding a chrome button forces visible.
        spring.set_hovering_chrome(true, now);
        spring.on_pointer_leave(now);
        assert!(spring.should_show(now + CHROME_LEAVE_WINDOW_HOLD - Duration::from_millis(20)));
        assert!(!spring.should_show(now + CHROME_LEAVE_WINDOW_HOLD + Duration::from_millis(20)));

        spring.set_pressed_chrome(true, now);
        assert!(spring.should_show(now + Duration::from_secs(10)));
    }

    #[test]
    fn screen_and_shell_corner_radii_morph_from_window_to_screen() {
        let portrait = screen_corner_radius(360.0, 780.0);
        assert!((portrait - 360.0 * SCREEN_CORNER_RATIO).abs() < 0.01);
        assert_eq!(screen_corner_radius(780.0, 360.0), portrait);
        // Expanded window keeps normal window corner radius; shrinking expands to screen radius.
        assert_eq!(
            shell_corner_radius(0.0, portrait),
            CAST_WINDOW_CORNER_RADIUS
        );
        assert!((shell_corner_radius(1.0, portrait) - portrait).abs() < 1e-4);
        assert!(
            shell_corner_radius(0.5, portrait) > CAST_WINDOW_CORNER_RADIUS
                && shell_corner_radius(0.5, portrait) < portrait
        );
    }

    #[test]
    fn smooth_corner_mask_clears_corners_preserves_rgb_and_leaves_center_opaque() {
        let (w, h) = (360u32, 780u32);
        let mask = SmoothCornerMask::new(w, h);
        // Every pixel starts opaque with non-zero RGB (0xAA, 0xBB, 0xCC, 0xFF).
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for chunk in bgra.as_chunks_mut::<4>().0 {
            *chunk = [0xAA, 0xBB, 0xCC, 0xFF];
        }
        mask.apply(&mut bgra);

        let pixel = |x: u32, y: u32| -> &[u8] {
            let i = ((y * w + x) * 4) as usize;
            &bgra[i..i + 4]
        };
        // All 4 extreme corners are transparent while preserving RGB to avoid dark halos.
        for &(x, y) in &[(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
            assert_eq!(pixel(x, y), &[0xAA, 0xBB, 0xCC, 0]);
        }
        // Center and mid-edges remain untouched and fully opaque.
        assert_eq!(pixel(w / 2, h / 2)[3], 255);
        assert_eq!(pixel(w / 2, 0)[3], 255);
        assert_eq!(pixel(0, h / 2)[3], 255);
        // Along the 45-degree diagonal, alpha transitions monotonically from 0 to 255.
        let mut saw_partial = false;
        let mut prev = 0u8;
        for d in 0..40 {
            let a = pixel(d, d)[3];
            assert!(a >= prev);
            if a > 0 && a < 255 {
                saw_partial = true;
            }
            prev = a;
        }
        assert!(saw_partial);
        assert_eq!(prev, 255);

        // Native 3-cubic smooth corner path builds cleanly for both fill and inset stroke.
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(360.0), px(780.0)));
        let r = screen_corner_radius(360.0, 780.0);
        assert!(build_smooth_corner_path(bounds, r, 0.0, PathBuilder::fill()).is_some());
        assert!(build_smooth_corner_path(bounds, r, 0.5, PathBuilder::stroke(px(1.0))).is_some());
    }

    #[test]
    fn fractional_scroll_waits_for_a_whole_step_and_uses_latest_coordinates() {
        let mut wheel = WheelState::default();
        wheel.accumulate(1.5, (0, 0), (20, 30));
        assert!(wheel.take_step().is_none());
        wheel.accumulate(3.0, (3, 4), (40, 50));
        assert_eq!(
            wheel.take_step(),
            Some(cast_input::scroll(0, 1, 3, 4, 40, 50))
        );
        assert!(!wheel.has_step());
        assert_eq!(wheel.budget, 0.5);
        wheel.accumulate(-4.5, (2, 3), (50, 40));
        assert_eq!(
            wheel.take_step(),
            Some(cast_input::scroll(0, -1, 2, 3, 50, 40))
        );
        assert_eq!(wheel.budget, 0.0);
    }

    #[test]
    fn releasing_wheel_disarms_timer_and_discards_pending_fraction() {
        let mut wheel = WheelState::default();
        wheel.accumulate(4.5, (2, 3), (10, 20));
        wheel.task = Some(Task::ready(()));
        wheel.release();
        assert!(wheel.task.is_none());
        assert!(wheel.take_step().is_none());
        wheel.accumulate(1.5, (1, 1), (10, 20));
        assert!(!wheel.has_step());
    }

    #[test]
    fn wheel_bursts_clamp_both_directions_and_stop_when_drained() {
        let mut wheel = WheelState::default();
        for sign in [-1, 1] {
            wheel.accumulate(sign as f32 * 120.0, (0, 0), (10, 20));
            for _ in 0..6 {
                assert_eq!(
                    wheel.take_step(),
                    Some(cast_input::scroll(0, sign, 0, 0, 10, 20))
                );
            }
            assert!(!wheel.has_step());
            assert!(wheel.take_step().is_none());
        }
    }
}
