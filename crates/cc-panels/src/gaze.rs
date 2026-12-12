//! The headset's eye tracker, done the supported way: an eyetracking action bound to
//! /user/head/eyetracking (see actions/), read with GetEyeTrackingDataRelativeToNow. I only use
//! it to tell which panel you're looking at, so its few degrees of error don't matter much.
//!
//! `Input` is the boundary (docs/openxr-plan.md, phase 0 step 5) and `Gaze` its OpenVR side, the
//! only code here that touches OpenVR; main.rs reads where you look through it.
//!
//! It also reads the controllers' sticks and buttons for the daisy wheel (wheel.rs), through a
//! second action set, `/actions/wheel`, that's only active while the wheel is open. Both sets run
//! at priority 0, so a game keeps every input we read.
use crate::geometry::V3;
use crate::{call, root};
use openvr_sys as sys;
use std::ffi::{CStr, CString};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Samples that stay invalid this long after valid ones get logged once. The headset coming off
/// does it too, so this only says "look here", not that anything broke.
const LOST_AFTER: Duration = Duration::from_secs(5);

/// Controller input that isn't pointing.
pub trait Input {
    /// Where the eyes look, as an origin and a unit direction in standing space, if the runtime has
    /// eye tracking and a valid sample right now.
    fn gaze(&self) -> Option<(V3, V3)>;
    /// Stops reading it while a VR game runs (`gaze` starts it again). Not `release`, which
    /// `Textures` has: a backend implements both.
    fn pause(&self);
    /// The sticks and buttons, for the daisy wheel. `on` says whether the wheel is open: only
    /// then is anything read, and false lets go of the controllers (None).
    fn pad(&self, on: bool) -> Option<Pad>;
}

/// The sticks and buttons the daisy wheel reads, the same for any controller or gamepad.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Pad {
    pub left: [f32; 2], // the left stick, -1..1, up and right positive
    pub right: [f32; 2],
    pub buttons: u32, // the ones held, by the constants below
    /// Four face buttons on one hand (A, B, X, Y), so each types a character (`four_face_buttons`).
    pub four: bool,
}

impl Pad {
    pub const A: u32 = 1;
    pub const B: u32 = 1 << 1;
    pub const X: u32 = 1 << 2;
    pub const Y: u32 = 1 << 3;
    pub const LB: u32 = 1 << 4; // bumpers
    pub const RB: u32 = 1 << 5;
    pub const LT: u32 = 1 << 6; // triggers
    pub const RT: u32 = 1 << 7;
    pub const RCLICK: u32 = 1 << 8; // the right stick pressed in
    pub const UP: u32 = 1 << 9; // the d-pad
    pub const DOWN: u32 = 1 << 10;
    pub const LEFT: u32 = 1 << 11;
    pub const RIGHT: u32 = 1 << 12;
    pub const CLOSE: u32 = 1 << 13; // Menu or View (Start or Back on a gamepad)

    pub fn held(&self, b: u32) -> bool {
        self.buttons & b != 0
    }
}

/// The one place that knows which controllers have A, B, X and Y on one hand, by SteamVR's
/// controller type: the Frame's right controller, and a gamepad. No controller in the right
/// hand means a gamepad. Everything else (Index, Quest) picks with the right stick instead.
pub fn four_face_buttons(controller_type: Option<&str>) -> bool {
    matches!(controller_type, None | Some("frame_controller" | "gamepad"))
}

/// The wheel's action names, in the order `Wheel::buttons` holds them, and the Pad bit each sets.
const WHEEL_BUTTONS: [(&CStr, u32); 14] = [
    (c"/actions/wheel/in/a", Pad::A),
    (c"/actions/wheel/in/b", Pad::B),
    (c"/actions/wheel/in/x", Pad::X),
    (c"/actions/wheel/in/y", Pad::Y),
    (c"/actions/wheel/in/left_bumper", Pad::LB),
    (c"/actions/wheel/in/right_bumper", Pad::RB),
    (c"/actions/wheel/in/left_trigger", Pad::LT),
    (c"/actions/wheel/in/right_trigger", Pad::RT),
    (c"/actions/wheel/in/right_stick_click", Pad::RCLICK),
    (c"/actions/wheel/in/up", Pad::UP),
    (c"/actions/wheel/in/down", Pad::DOWN),
    (c"/actions/wheel/in/left", Pad::LEFT),
    (c"/actions/wheel/in/right", Pad::RIGHT),
    (c"/actions/wheel/in/close", Pad::CLOSE),
];

struct Wheel {
    set: sys::VRActionSetHandle_t,
    sticks: [sys::VRActionHandle_t; 2],
    buttons: [sys::VRActionHandle_t; WHEEL_BUTTONS.len()],
}

pub struct Gaze {
    action: sys::VRActionHandle_t,
    set: sys::VRActionSetHandle_t,
    health: Mutex<Health>,
    wheel: Wheel,
    wheel_on: AtomicBool,
    four: Mutex<Option<bool>>, // the right hand's controller, looked up when the wheel opens
}

/// Whether the tracker is still giving valid samples, so a live test can tell if priority 0 stopped it.
#[derive(Default)]
struct Health {
    last_valid: Option<Instant>,
    warned: bool,
}

impl Health {
    /// Notes one sample. Gives a line to log when valid samples have stopped, once, and another
    /// when they start again.
    fn note(&mut self, valid: bool, now: Instant) -> Option<&'static str> {
        if valid {
            self.last_valid = Some(now);
            return std::mem::take(&mut self.warned).then_some("gaze: valid eye samples again");
        }
        let lost = self.last_valid.is_some_and(|t| now.duration_since(t) >= LOST_AFTER);
        (lost && !std::mem::replace(&mut self.warned, true)).then_some("gaze: no valid eye samples for 5 s after valid ones (the headset off, or the action set's priority 0 not getting the tracker)")
    }
}

impl Gaze {
    pub fn new() -> Option<Gaze> {
        let manifest = root().join("crates/cc-panels/actions/cc_panels_actions.json");
        let m = CString::new(manifest.to_string_lossy().as_bytes()).ok()?;
        let e = call!(input, SetActionManifestPath, m.as_ptr() as *mut _);
        let (mut action, mut set) = (0, 0);
        call!(input, GetActionHandle, c"/actions/gaze/in/gaze".as_ptr() as *mut _, &mut action);
        call!(input, GetActionSetHandle, c"/actions/gaze".as_ptr() as *mut _, &mut set);
        eprintln!("gaze: action manifest {}: error {e}", manifest.display());
        let handle = |name: &CStr| {
            let mut h = 0;
            call!(input, GetActionHandle, name.as_ptr() as *mut _, &mut h);
            h
        };
        let mut wheel = Wheel { set: 0, sticks: [handle(c"/actions/wheel/in/left_stick"), handle(c"/actions/wheel/in/right_stick")], buttons: WHEEL_BUTTONS.map(|(n, _)| handle(n)) };
        call!(input, GetActionSetHandle, c"/actions/wheel".as_ptr() as *mut _, &mut wheel.set);
        let health = Mutex::new(Health::default());
        (e == 0 && action != 0).then_some(Gaze { action, set, health, wheel, wheel_on: AtomicBool::new(false), four: Mutex::new(None) })
    }

    /// Makes the gaze's set active, and the wheel's too while it's open, both at priority 0.
    fn update(&self) {
        let mut sets: [sys::VRActiveActionSet_t; 2] = Default::default();
        for (a, s) in sets.iter_mut().zip([self.set, self.wheel.set]) {
            a.ulActionSet = s;
            a.nPriority = 0; // not the global overlay priority: that needs an experimental SteamVR setting and never took the controllers
        }
        let n = if self.wheel_on.load(Ordering::Relaxed) && self.wheel.set != 0 { 2 } else { 1 };
        call!(input, UpdateActionState, sets.as_mut_ptr(), size_of::<sys::VRActiveActionSet_t>() as u32, n);
    }
}

/// SteamVR's controller type for the device in the right hand, if there is one.
fn right_hand_type() -> Option<String> {
    let d = call!(sys, GetTrackedDeviceIndexForControllerRole, sys::ETrackedControllerRole_TrackedControllerRole_RightHand);
    if d == sys::k_unTrackedDeviceIndexInvalid as u32 {
        return None;
    }
    let mut buf = [0 as std::os::raw::c_char; 64];
    let mut err = 0;
    call!(sys, GetStringTrackedDeviceProperty, d, sys::ETrackedDeviceProperty_Prop_ControllerType_String, buf.as_mut_ptr(), buf.len() as u32, &mut err);
    // SAFETY: buf starts zeroed and SteamVR writes at most buf.len() bytes, ending in a NUL
    let t = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned();
    (err == 0 && !t.is_empty()).then_some(t)
}

impl Input for Gaze {
    /// Lets go of the action set while a VR game runs. It's active at priority 0, which takes
    /// nothing from the scene app (global overlay priority would, but only with SteamVR's
    /// experimental "overlay input overrides", which is off), so this is just tidiness.
    fn pause(&self) {
        self.wheel_on.store(false, Ordering::Relaxed);
        call!(input, UpdateActionState, std::ptr::null_mut(), size_of::<sys::VRActiveActionSet_t>() as u32, 0);
    }

    fn pad(&self, on: bool) -> Option<Pad> {
        let was = self.wheel_on.swap(on, Ordering::Relaxed);
        if !on {
            if was {
                *self.four.lock().unwrap() = None;
                self.update(); // just the gaze's set again: the controllers go back to being only the game's
            }
            return None;
        }
        self.update();
        let four = *self.four.lock().unwrap().get_or_insert_with(|| four_face_buttons(right_hand_type().as_deref()));
        let stick = |a| {
            let mut d: sys::InputAnalogActionData_t = Default::default();
            let err = call!(input, GetAnalogActionData, a, &mut d, size_of::<sys::InputAnalogActionData_t>() as u32, sys::k_ulInvalidInputValueHandle);
            if err == 0 && d.bActive { [d.x, d.y] } else { [0.0; 2] }
        };
        let mut buttons = 0;
        for (a, (_, bit)) in self.wheel.buttons.iter().zip(WHEEL_BUTTONS) {
            let mut d: sys::InputDigitalActionData_t = Default::default();
            let err = call!(input, GetDigitalActionData, *a, &mut d, size_of::<sys::InputDigitalActionData_t>() as u32, sys::k_ulInvalidInputValueHandle);
            if err == 0 && d.bActive && d.bState {
                buttons |= bit;
            }
        }
        Some(Pad { left: stick(self.wheel.sticks[0]), right: stick(self.wheel.sticks[1]), buttons, four })
    }

    /// Where you're looking: an origin and a unit direction in standing space, if the
    /// tracker has a valid sample right now.
    fn gaze(&self) -> Option<(V3, V3)> {
        self.update();
        let mut e: sys::VREyeTrackingData_t = Default::default();
        let err = call!(input, GetEyeTrackingDataRelativeToNow, self.action, sys::ETrackingUniverseOrigin_TrackingUniverseStanding, 0.0, &mut e, size_of::<sys::VREyeTrackingData_t>() as u32);
        let valid = err == 0 && e.bActive && e.bValid;
        if let Some(line) = self.health.lock().unwrap().note(valid, Instant::now()) {
            eprintln!("{line}");
        }
        if !valid {
            return None;
        }
        let o = e.vGazeOrigin.v.map(|x| x as f64);
        let t = e.vGazeTarget.v.map(|x| x as f64);
        let d = [t[0] - o[0], t[1] - o[1], t[2] - o[2]];
        let n = crate::geometry::norm(&d);
        (n > 1e-6).then(|| (o, d.map(|x| x / n)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_frame_and_gamepads_type_with_four_face_buttons() {
        assert!(four_face_buttons(Some("frame_controller")));
        assert!(four_face_buttons(Some("gamepad")));
        assert!(four_face_buttons(None), "nothing in the right hand: a gamepad");
        assert!(!four_face_buttons(Some("knuckles")), "Index: A and B only");
        assert!(!four_face_buttons(Some("oculus_touch")), "Quest: X and Y are on the other hand");
    }

    #[test]
    fn the_manifest_has_every_action_the_wheel_reads() {
        let m = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/actions/cc_panels_actions.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&m).unwrap();
        let names: Vec<&str> = v["actions"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
        for (n, _) in WHEEL_BUTTONS {
            assert!(names.contains(&n.to_str().unwrap()), "{n:?}");
        }
        assert!(names.contains(&"/actions/wheel/in/left_stick") && names.contains(&"/actions/wheel/in/right_stick"));
        let bits = WHEEL_BUTTONS.iter().fold(0, |a, (_, b)| a | b);
        assert_eq!(bits.count_ones() as usize, WHEEL_BUTTONS.len(), "a bit each");
    }

    #[test]
    fn it_says_once_when_valid_samples_stop_and_again_when_they_return() {
        let (mut h, t0) = (Health::default(), Instant::now());
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert_eq!(h.note(false, at(0)), None, "never valid: nothing to lose");
        assert_eq!(h.note(true, at(1)), None);
        assert_eq!(h.note(false, at(2)), None, "just a blink");
        assert_eq!(h.note(false, at(5)), None, "4 s");
        assert!(h.note(false, at(6)).is_some_and(|l| l.contains("no valid eye samples")), "5 s: said");
        assert_eq!(h.note(false, at(30)), None, "once");
        assert!(h.note(true, at(31)).is_some_and(|l| l.contains("again")), "back");
        assert_eq!(h.note(true, at(32)), None);
        assert!(h.note(false, at(60)).is_some(), "and a second loss is said too");
    }
}
