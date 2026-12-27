/// Preset time constants for ease-out UI transitions (shorter exit than enter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionSpeed {
    Hover,
    Popover,
    Modal,
}

impl TransitionSpeed {
    const fn tau(self, entering: bool) -> f32 {
        match (self, entering) {
            (Self::Hover, true) => 0.055,
            (Self::Hover, false) => 0.045,
            (Self::Popover, true) => 0.065,
            (Self::Popover, false) => 0.045,
            (Self::Modal, true) => 0.075,
            (Self::Modal, false) => 0.050,
        }
    }
}

/// Tracks smooth 0.0..=1.0 UI transitions (hover shadows, popovers, modals)
/// that reverse cleanly mid-flight and prune settled zero entries so idle views
/// consume 0 animation frames.
#[derive(Debug, Default)]
pub struct UiTransitions {
    entries: std::collections::HashMap<String, TransitionEntry>,
}

#[derive(Debug, Clone, Copy)]
struct TransitionEntry {
    value: f32,
    target: f32,
    speed: TransitionSpeed,
    last_tick: std::time::Instant,
}

impl UiTransitions {
    const SETTLE_EPSILON: f32 = 0.004;
    const MAX_STEP_SECS: f32 = 0.05;

    pub fn set_target(
        &mut self,
        key: &str,
        active: bool,
        speed: TransitionSpeed,
        now: std::time::Instant,
    ) -> bool {
        let target = if active { 1.0 } else { 0.0 };
        if let Some(entry) = self.entries.get_mut(key) {
            entry.speed = speed;
            if (entry.target - target).abs() < f32::EPSILON {
                return false;
            }
            if (entry.target - entry.value).abs() < f32::EPSILON {
                entry.last_tick = now;
            }
            entry.target = target;
            true
        } else if active {
            self.entries.insert(
                key.to_owned(),
                TransitionEntry {
                    value: 0.0,
                    target: 1.0,
                    speed,
                    last_tick: now,
                },
            );
            true
        } else {
            false
        }
    }

    pub(crate) fn animate(
        &mut self,
        now: std::time::Instant,
        window: &gpui_kit::Window,
        cx: &gpui_kit::App,
    ) {
        if cx.reduce_motion() {
            self.entries.retain(|_, entry| {
                entry.value = entry.target;
                entry.value != 0.0
            });
        } else if self.step(now) {
            window.request_animation_frame();
        }
    }

    pub fn set_hovered(&mut self, key: &str, hovered: bool, now: std::time::Instant) -> bool {
        self.set_target(key, hovered, TransitionSpeed::Hover, now)
    }

    /// Drives a group of mutually-exclusive keys sharing `prefix` (e.g.
    /// `"toolbar:"`): activates `active_key` (if `Some`) and fades out all
    /// other keys in the same group.
    pub fn sync_exclusive_prefix(
        &mut self,
        prefix: &str,
        active_key: Option<&str>,
        speed: TransitionSpeed,
        now: std::time::Instant,
    ) {
        for (key, entry) in &mut self.entries {
            if key.starts_with(prefix) && active_key != Some(key.as_str()) {
                entry.speed = speed;
                if (entry.target - entry.value).abs() < f32::EPSILON {
                    entry.last_tick = now;
                }
                entry.target = 0.0;
            }
        }
        if let Some(key) = active_key {
            self.set_target(key, true, speed, now);
        }
    }

    pub fn clear_prefix(&mut self, prefix: &str) {
        self.entries.retain(|key, _| !key.starts_with(prefix));
    }

    pub fn progress(&self, key: &str) -> f32 {
        self.entries.get(key).map_or(0.0, |entry| entry.value)
    }

    /// Advances active transitions to `now`. Returns `true` while any entry
    /// still needs another animation frame.
    pub fn step(&mut self, now: std::time::Instant) -> bool {
        let mut animating = false;
        self.entries.retain(|_, entry| {
            let delta = entry.target - entry.value;
            if delta.abs() > Self::SETTLE_EPSILON {
                let dt = now
                    .saturating_duration_since(entry.last_tick)
                    .as_secs_f32()
                    .min(Self::MAX_STEP_SECS);
                let tau = entry.speed.tau(delta > 0.0);
                if dt > 0.0 {
                    entry.value += delta * (1.0 - (-dt / tau).exp());
                }
                entry.last_tick = now;
                if (entry.target - entry.value).abs() <= Self::SETTLE_EPSILON {
                    entry.value = entry.target;
                } else {
                    animating = true;
                }
            } else {
                entry.value = entry.target;
                entry.last_tick = now;
            }
            !(entry.target == 0.0 && entry.value == 0.0)
        });
        animating
    }
}

/// Exact 1D damped harmonic oscillator (closed-form step, unconditionally stable
/// at any display refresh rate).
#[derive(Debug, Clone, Copy)]
struct Spring1D {
    pos: f64,
    vel: f64,
    target: f64,
    damping_ratio: f64,
    stiffness: f64,
    threshold: f64,
}

impl Spring1D {
    fn settled(value: f64, damping_ratio: f64, stiffness: f64, threshold: f64) -> Self {
        Self {
            pos: value,
            vel: 0.0,
            target: value,
            damping_ratio,
            stiffness,
            threshold,
        }
    }

    fn set_target(&mut self, target: f64) -> bool {
        if (self.target - target).abs() < f64::EPSILON {
            return false;
        }
        self.target = target;
        true
    }

    fn is_settled(&self) -> bool {
        let omega0 = self.stiffness.sqrt();
        (self.pos - self.target).abs() <= self.threshold
            && self.vel.abs() <= self.threshold * omega0
    }

    fn step(&mut self, dt: f64) -> bool {
        if self.is_settled() {
            self.pos = self.target;
            self.vel = 0.0;
            return false;
        }
        if dt <= 0.0 {
            return true;
        }
        let omega0 = self.stiffness.sqrt();
        let zeta = self.damping_ratio;
        let x0 = self.pos - self.target;
        let v0 = self.vel;

        let (x, v) = if zeta < 1.0 {
            let omega_d = omega0 * (1.0 - zeta * zeta).sqrt();
            let decay = (-zeta * omega0 * dt).exp();
            let c1 = x0;
            let c2 = (v0 + zeta * omega0 * x0) / omega_d;
            let cos = (omega_d * dt).cos();
            let sin = (omega_d * dt).sin();
            let x = decay * (c1 * cos + c2 * sin);
            let v = decay
                * ((c2 * omega_d - c1 * zeta * omega0) * cos
                    - (c1 * omega_d + c2 * zeta * omega0) * sin);
            (x, v)
        } else {
            // Critically damped fallback (zeta >= 1.0).
            let decay = (-omega0 * dt).exp();
            let c1 = x0;
            let c2 = v0 + omega0 * x0;
            let x = decay * (c1 + c2 * dt);
            let v = decay * (c2 - omega0 * (c1 + c2 * dt));
            (x, v)
        };

        self.pos = self.target + x;
        self.vel = v;
        if self.is_settled() {
            self.pos = self.target;
            self.vel = 0.0;
            false
        } else {
            true
        }
    }
}

/// Visual snapshot for a Miuix-style spring-animated toggle switch.
#[derive(Debug, Clone, Copy)]
pub struct SwitchVisual {
    pub position: f32,
    pub scale: f32,
    pub color_t: f32,
}

impl SwitchVisual {
    pub fn settled(checked: bool) -> Self {
        let v = if checked { 1.0 } else { 0.0 };
        Self {
            position: v,
            scale: 1.0,
            color_t: v,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct SwitchEntry {
    position: Spring1D,
    scale: Spring1D,
    color: Spring1D,
    hovered: bool,
    pressed: bool,
    last_tick: std::time::Instant,
}

/// Drives Miuix-style switch spring physics:
/// - Thumb position: `folmeSpring(damping = 0.6, response = 0.346)` (with natural overshoot)
/// - Thumb scale: `spring(dampingRatio = 0.6, stiffness = 987)` (`1.0 <-> 1.127` on hover/press)
/// - Track color: `spring(dampingRatio = 0.99, stiffness = 438.6)`
#[derive(Debug, Default)]
pub struct SwitchSprings {
    entries: std::collections::HashMap<String, SwitchEntry>,
}

impl SwitchSprings {
    const THUMB_POS_DAMPING: f64 = 0.6;
    const THUMB_POS_RESPONSE: f64 = 0.346;
    const THUMB_SCALE_DAMPING: f64 = 0.6;
    const THUMB_SCALE_STIFFNESS: f64 = 987.0;
    const THUMB_SCALE_ACTIVE: f64 = 1.127;
    const TRACK_COLOR_DAMPING: f64 = 0.99;
    const TRACK_COLOR_STIFFNESS: f64 = 438.6;
    const MAX_STEP_SECS: f64 = 0.05;

    fn thumb_pos_stiffness() -> f64 {
        let omega = std::f64::consts::TAU / Self::THUMB_POS_RESPONSE;
        omega * omega
    }

    fn new_entry(checked: bool, now: std::time::Instant) -> SwitchEntry {
        let initial = if checked { 1.0 } else { 0.0 };
        SwitchEntry {
            position: Spring1D::settled(
                initial,
                Self::THUMB_POS_DAMPING,
                Self::thumb_pos_stiffness(),
                0.001,
            ),
            scale: Spring1D::settled(
                1.0,
                Self::THUMB_SCALE_DAMPING,
                Self::THUMB_SCALE_STIFFNESS,
                0.001,
            ),
            color: Spring1D::settled(
                initial,
                Self::TRACK_COLOR_DAMPING,
                Self::TRACK_COLOR_STIFFNESS,
                0.002,
            ),
            hovered: false,
            pressed: false,
            last_tick: now,
        }
    }

    /// Syncs a switch's checked state. First observation settles immediately
    /// without animating (`initial = false`).
    pub fn sync_checked(&mut self, key: &str, checked: bool, now: std::time::Instant) {
        let target = if checked { 1.0 } else { 0.0 };
        match self.entries.get_mut(key) {
            Some(entry) => {
                let was_settled = entry.position.is_settled()
                    && entry.scale.is_settled()
                    && entry.color.is_settled();
                let changed = entry.position.set_target(target) | entry.color.set_target(target);
                if changed && was_settled {
                    entry.last_tick = now;
                }
            }
            None => {
                self.entries
                    .insert(key.to_owned(), Self::new_entry(checked, now));
            }
        }
    }

    pub fn set_hovered(
        &mut self,
        key: &str,
        checked: bool,
        hovered: bool,
        now: std::time::Instant,
    ) -> bool {
        let entry = self
            .entries
            .entry(key.to_owned())
            .or_insert_with(|| Self::new_entry(checked, now));
        if entry.hovered == hovered {
            return false;
        }
        let was_settled =
            entry.position.is_settled() && entry.scale.is_settled() && entry.color.is_settled();
        entry.hovered = hovered;
        if !hovered {
            entry.pressed = false;
        }
        let scale_target = if entry.hovered || entry.pressed {
            Self::THUMB_SCALE_ACTIVE
        } else {
            1.0
        };
        let changed = entry.scale.set_target(scale_target);
        if changed && was_settled {
            entry.last_tick = now;
        }
        changed
    }

    pub fn set_pressed(
        &mut self,
        key: &str,
        checked: bool,
        pressed: bool,
        now: std::time::Instant,
    ) -> bool {
        let entry = self
            .entries
            .entry(key.to_owned())
            .or_insert_with(|| Self::new_entry(checked, now));
        if entry.pressed == pressed {
            return false;
        }
        let was_settled =
            entry.position.is_settled() && entry.scale.is_settled() && entry.color.is_settled();
        entry.pressed = pressed;
        let scale_target = if entry.hovered || entry.pressed {
            Self::THUMB_SCALE_ACTIVE
        } else {
            1.0
        };
        let changed = entry.scale.set_target(scale_target);
        if changed && was_settled {
            entry.last_tick = now;
        }
        changed
    }

    pub(crate) fn settle(&mut self) {
        for entry in self.entries.values_mut() {
            for spring in [&mut entry.position, &mut entry.scale, &mut entry.color] {
                spring.pos = spring.target;
                spring.vel = 0.0;
            }
        }
    }

    pub fn release_interactions(&mut self, now: std::time::Instant) {
        for entry in self.entries.values_mut() {
            if entry.hovered || entry.pressed {
                let was_settled = entry.position.is_settled()
                    && entry.scale.is_settled()
                    && entry.color.is_settled();
                entry.hovered = false;
                entry.pressed = false;
                if entry.scale.set_target(1.0) && was_settled {
                    entry.last_tick = now;
                }
            }
        }
    }

    pub fn visual(&self, key: &str, checked: bool) -> SwitchVisual {
        self.entries
            .get(key)
            .map(|entry| SwitchVisual {
                position: entry.position.pos as f32,
                scale: entry.scale.pos as f32,
                color_t: (entry.color.pos as f32).clamp(0.0, 1.0),
            })
            .unwrap_or_else(|| SwitchVisual::settled(checked))
    }

    pub fn step(&mut self, now: std::time::Instant) -> bool {
        let mut animating = false;
        for entry in self.entries.values_mut() {
            let dt = now
                .saturating_duration_since(entry.last_tick)
                .as_secs_f64()
                .min(Self::MAX_STEP_SECS);
            entry.last_tick = now;
            let a = entry.position.step(dt);
            let b = entry.scale.step(dt);
            let c = entry.color.step(dt);
            animating |= a || b || c;
        }
        animating
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ui_transitions_ease_reverse_mid_flight_and_prune_idle_entries() {
        use std::time::{Duration, Instant};

        let mut transitions = UiTransitions::default();
        let t0 = Instant::now();
        assert!(!transitions.set_hovered("orb", false, t0));
        assert!(transitions.set_hovered("orb", true, t0));
        assert!(!transitions.set_hovered("orb", true, t0));
        assert_eq!(transitions.progress("orb"), 0.0);

        let t1 = t0 + Duration::from_millis(16);
        assert!(transitions.step(t1));
        let mid = transitions.progress("orb");
        assert!(mid > 0.1 && mid < 0.9);

        // Reverse mid-flight before reaching 1.0.
        assert!(transitions.set_hovered("orb", false, t1));
        let t2 = t1 + Duration::from_millis(16);
        assert!(transitions.step(t2));
        let falling = transitions.progress("orb");
        assert!(falling < mid && falling > 0.0);

        // Exclusive prefix fades out old entry when switching to another.
        transitions.sync_exclusive_prefix(
            "toolbar:",
            Some("toolbar:A"),
            TransitionSpeed::Popover,
            t2,
        );
        let t3 = t2 + Duration::from_millis(32);
        assert!(transitions.step(t3));
        assert!(transitions.progress("toolbar:A") > 0.2);
        transitions.sync_exclusive_prefix(
            "toolbar:",
            Some("toolbar:B"),
            TransitionSpeed::Popover,
            t3,
        );
        let t4 = t3 + Duration::from_millis(16);
        assert!(transitions.step(t4));
        assert!(transitions.progress("toolbar:B") > 0.1);
        assert!(transitions.progress("toolbar:A") < 1.0);

        // Advance in small frames until settled and pruned.
        transitions.sync_exclusive_prefix("toolbar:", None, TransitionSpeed::Popover, t4);
        let mut t = t4;
        for _ in 0..50 {
            t += Duration::from_millis(16);
            if !transitions.step(t) {
                break;
            }
        }
        assert!(!transitions.step(t + Duration::from_millis(16)));
        assert_eq!(transitions.progress("orb"), 0.0);
        assert!(transitions.entries.is_empty());
    }

    #[test]
    fn switch_springs_overshoot_scale_and_settle() {
        use std::time::{Duration, Instant};

        let mut springs = SwitchSprings::default();
        let t0 = Instant::now();
        // Initial observation settles immediately without animating.
        springs.sync_checked("sw", false, t0);
        assert!(!springs.step(t0 + Duration::from_millis(16)));
        assert_eq!(springs.visual("sw", false).position, 0.0);

        // Hover enlarges thumb toward 1.127.
        assert!(springs.set_hovered("sw", false, true, t0));
        let mut t = t0;
        let mut max_scale = 1.0f32;
        for _ in 0..20 {
            t += Duration::from_millis(16);
            springs.step(t);
            max_scale = max_scale.max(springs.visual("sw", false).scale);
        }
        assert!(max_scale > 1.12);

        // Toggle on -> underdamped spring overshoots past 1.0 before settling at 1.0.
        springs.sync_checked("sw", true, t);
        let mut max_pos = 0.0f32;
        for _ in 0..80 {
            t += Duration::from_millis(16);
            let running = springs.step(t);
            max_pos = max_pos.max(springs.visual("sw", true).position);
            if !running {
                break;
            }
        }
        assert!(
            max_pos > 1.03,
            "expected Miuix underdamped overshoot, got {max_pos}"
        );
        let settled = springs.visual("sw", true);
        assert_eq!(settled.position, 1.0);
        assert_eq!(settled.color_t, 1.0);
    }
}
