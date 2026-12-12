//! The one place a placement becomes SteamVR calls. Everything that sets where an overlay is,
//! how wide, how bent and how its picture is stretched builds a `Place` and hands it to `apply`,
//! instead of making the same four or five calls itself (the panels, the Extra window, the cards,
//! the taskbar, Plasma's bar, the backs, the HUD, the cursor and the theater backdrop each used to).
//!
//! The calls go through `Overlays`, so a test can stand in for SteamVR: `Live` makes the real
//! calls, and the tests' `fake::Fake` writes them down. `Live` is the only thing here that touches
//! OpenVR. This file is also built by the cc-win-spike binary (with back.rs), so it uses only vr.rs
//! and geometry.rs.
//!
//! `apply` writes everything it's given every time. When a caller wants "only if it changed", it
//! still decides that itself, since each one compares different things (the taskbar and the cards
//! round to millimetres, Kvm::set_place doesn't compare at all). Moving that here would change when
//! SteamVR gets called.
use crate::geometry::{Mat, bend};
use crate::ids::Dev;
use crate::{call, vr};
use openvr_sys as sys;

pub type Handle = vr::Handle;

/// Where an overlay is placed: in the room (standing space), or relative to a tracked device (the
/// headset, a controller).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum At {
    Room(Mat),
    Device(Dev, Mat),
}

impl At {
    /// `dev` as the taskbar keeps it: None is the room, anything else a tracked device.
    pub fn on(dev: Option<Dev>, m: Mat) -> At {
        match dev {
            None => At::Room(m),
            Some(d) => At::Device(d, m),
        }
    }
}

/// An overlay's placement. Only what's set gets written, so a caller that never bent its overlay
/// doesn't start calling SetOverlayCurvature.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub at: At,
    /// Across, in metres.
    pub width: f64,
    /// The curve radius in metres (0 is flat), written as SteamVR's fraction (geometry::bend).
    pub curve: Option<f64>,
    /// The picture's stretch: 1 is the pixels' own shape.
    pub texel: Option<f32>,
    /// The part of the texture shown: u min, v min, u max, v max.
    pub bounds: Option<[f32; 4]>,
    /// What mouse events count in (x, y), from the bottom left.
    pub mouse_scale: Option<[f32; 2]>,
}

impl Place {
    pub fn new(at: At, width: f64) -> Place {
        Place { at, width, curve: None, texel: None, bounds: None, mouse_scale: None }
    }

    pub fn curve(self, radius: f64) -> Place {
        Place { curve: Some(radius), ..self }
    }

    pub fn texel(self, aspect: f32) -> Place {
        Place { texel: Some(aspect), ..self }
    }

    pub fn bounds(self, b: [f32; 4]) -> Place {
        Place { bounds: Some(b), ..self }
    }

    pub fn mouse_scale(self, s: [f32; 2]) -> Place {
        Place { mouse_scale: Some(s), ..self }
    }
}

/// What a surface asks of the runtime. Each is a SteamVR overlay flag today. OpenXR does without
/// most of them (we draw our own cursor and get every scroll).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    /// MakeOverlaysInteractiveIfVisible: the laser works it whenever it's visible.
    Interactive,
    /// SendVRDiscreteScrollEvents.
    DiscreteScroll,
    /// IgnoreTextureAlpha: alpha comes from `Surfaces::alpha`, not the picture.
    IgnoreAlpha,
    /// EnableControlBar and EnableControlBarClose: SteamVR's bar under the dashboard tab.
    ControlBar,
    ControlBarClose,
    /// The Frame's accept_gamepad_focus_vrinput: while this surface has SteamVR's input focus (a
    /// laser click on it, or its dashboard tab open), the controllers' actions go to us instead of
    /// the game. Without it an overlay app never gets /user/hand input on the Frame. Only on what
    /// reads controller actions, and only while it does (docs/steamvr-integration.md).
    VrInputFocus,
}

/// SteamVR on the Frame reuses OpenVR's old bit 4 (AcceptsGamepadEvents) for accept_gamepad_focus_vrinput.
/// It isn't in openvr_capi.h: vrclient.so's flag-name table and the dashboard's `16 & unFlags` give it.
pub const ACCEPT_GAMEPAD_FOCUS_VRINPUT: sys::VROverlayFlags = 1 << 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputMode {
    None,
    /// The runtime's laser sends this surface pointer events.
    Pointer,
}

/// Creating, showing and ordering surfaces (surface.rs's create and destroy, and the show, hide,
/// sort, alpha, colour, flag and input-method calls everywhere).
pub trait Surfaces {
    fn create(&mut self, key: &str, name: &str) -> Result<Handle, String>;
    /// The dashboard tab and its thumbnail. `None` where there's no dashboard (OpenXR).
    fn create_dashboard(&mut self, key: &str, name: &str) -> Option<Result<(Handle, Handle), String>>;
    fn destroy(&mut self, s: Handle);
    fn show(&mut self, s: Handle);
    fn hide(&mut self, s: Handle);
    fn visible(&self, s: Handle) -> bool;
    fn order(&mut self, s: Handle, order: u32);
    fn order_of(&self, s: Handle) -> u32;
    fn alpha(&mut self, s: Handle, a: f32);
    fn color(&mut self, s: Handle, rgb: [f32; 3]);
    fn flag(&mut self, s: Handle, f: Flag, on: bool);
    fn input(&mut self, s: Handle, m: InputMode);
    fn rename(&mut self, s: Handle, name: &str);
    /// A picture from a file (icons).
    fn picture_file(&mut self, s: Handle, path: &str);
}

/// SteamVR, for real: each is the one OpenVR call it was where it's called from now.
impl Surfaces for Live {
    fn create(&mut self, key: &str, name: &str) -> Result<Handle, String> {
        vr::create_overlay(key, name)
    }

    fn create_dashboard(&mut self, key: &str, name: &str) -> Option<Result<(Handle, Handle), String>> {
        Some(vr::create_dashboard_overlay(key, name))
    }

    fn destroy(&mut self, h: Handle) {
        call!(ov, DestroyOverlay, h.0);
    }

    fn show(&mut self, h: Handle) {
        call!(ov, ShowOverlay, h.0);
    }

    fn hide(&mut self, h: Handle) {
        call!(ov, HideOverlay, h.0);
    }

    fn visible(&self, h: Handle) -> bool {
        call!(ov, IsOverlayVisible, h.0)
    }

    fn order(&mut self, h: Handle, order: u32) {
        call!(ov, SetOverlaySortOrder, h.0, order);
    }

    fn order_of(&self, h: Handle) -> u32 {
        let mut order = 0;
        call!(ov, GetOverlaySortOrder, h.0, &mut order);
        order
    }

    fn alpha(&mut self, h: Handle, a: f32) {
        call!(ov, SetOverlayAlpha, h.0, a);
    }

    fn color(&mut self, h: Handle, [r, g, b]: [f32; 3]) {
        call!(ov, SetOverlayColor, h.0, r, g, b);
    }

    fn flag(&mut self, h: Handle, f: Flag, on: bool) {
        let f = match f {
            Flag::Interactive => sys::VROverlayFlags_MakeOverlaysInteractiveIfVisible,
            Flag::DiscreteScroll => sys::VROverlayFlags_SendVRDiscreteScrollEvents,
            Flag::IgnoreAlpha => sys::VROverlayFlags_IgnoreTextureAlpha,
            Flag::ControlBar => sys::VROverlayFlags_EnableControlBar,
            Flag::ControlBarClose => sys::VROverlayFlags_EnableControlBarClose,
            Flag::VrInputFocus => ACCEPT_GAMEPAD_FOCUS_VRINPUT,
        };
        call!(ov, SetOverlayFlag, h.0, f, on);
    }

    fn input(&mut self, h: Handle, m: InputMode) {
        let m = match m {
            InputMode::None => sys::VROverlayInputMethod_None,
            InputMode::Pointer => sys::VROverlayInputMethod_Mouse,
        };
        call!(ov, SetOverlayInputMethod, h.0, m);
    }

    fn rename(&mut self, h: Handle, name: &str) {
        let name = std::ffi::CString::new(name).unwrap_or_default();
        call!(ov, SetOverlayName, h.0, name.as_ptr() as *mut _);
    }

    fn picture_file(&mut self, h: Handle, path: &str) {
        vr::set_from_file(h, path);
    }
}

/// The writes behind a placement.
pub trait Overlays {
    fn width(&mut self, h: Handle, metres: f32);
    fn curvature(&mut self, h: Handle, fraction: f32);
    fn texel_aspect(&mut self, h: Handle, aspect: f32);
    fn bounds(&mut self, h: Handle, b: [f32; 4]);
    fn mouse_scale(&mut self, h: Handle, s: [f32; 2]);
    fn place_room(&mut self, h: Handle, m: &Mat);
    fn place_device(&mut self, h: Handle, dev: Dev, m: &Mat);
    /// The stretch last set, or the runtime's default: 1.0, square texels (openvr.h, IVROverlay_027,
    /// GetOverlayTexelAspect: "Defaults to 1.0"). A back matches its front's with it (back.rs).
    fn texel_aspect_of(&self, h: Handle) -> f32;
    /// The mouse scale last set; ui.rs scales the mouse's ray by it. Live asks the runtime with a
    /// zeroed answer and ignores its error, as ui.rs did. What SteamVR gives for an overlay whose
    /// scale was never set isn't documented (openvr.h names no default) and hasn't been checked,
    /// so the fake's [0, 0] is its own fallback, not the runtime's. A backend that keeps this
    /// itself needs a stated default and a fixture for it.
    fn mouse_scale_of(&self, h: Handle) -> [f32; 2];
}

/// Sets overlay `h` to `p`: the texture bounds, width, picture stretch, curvature and mouse scale
/// if they're given, then the transform. One order, for every overlay.
pub fn apply(o: &mut impl Overlays, h: Handle, p: &Place) {
    if let Some(b) = p.bounds {
        o.bounds(h, b);
    }
    o.width(h, p.width as f32);
    if let Some(a) = p.texel {
        o.texel_aspect(h, a);
    }
    if let Some(r) = p.curve {
        o.curvature(h, bend(p.width, r));
    }
    if let Some(s) = p.mouse_scale {
        o.mouse_scale(h, s);
    }
    match &p.at {
        At::Room(m) => o.place_room(h, m),
        At::Device(dev, m) => o.place_device(h, *dev, m),
    }
}

/// SteamVR, for real.
pub struct Live;

impl Overlays for Live {
    fn width(&mut self, h: Handle, metres: f32) {
        call!(ov, SetOverlayWidthInMeters, h.0, metres);
    }

    fn curvature(&mut self, h: Handle, fraction: f32) {
        call!(ov, SetOverlayCurvature, h.0, fraction);
    }

    fn texel_aspect(&mut self, h: Handle, aspect: f32) {
        call!(ov, SetOverlayTexelAspect, h.0, aspect);
    }

    fn bounds(&mut self, h: Handle, b: [f32; 4]) {
        let mut t = sys::VRTextureBounds_t { uMin: b[0], vMin: b[1], uMax: b[2], vMax: b[3] };
        call!(ov, SetOverlayTextureBounds, h.0, &mut t);
    }

    fn mouse_scale(&mut self, h: Handle, s: [f32; 2]) {
        let mut scale = sys::HmdVector2_t { v: s };
        call!(ov, SetOverlayMouseScale, h.0, &mut scale);
    }

    fn place_room(&mut self, h: Handle, m: &Mat) {
        vr::place(h, m);
    }

    fn place_device(&mut self, h: Handle, dev: Dev, m: &Mat) {
        let mut t = sys::HmdMatrix34_t { m: *m };
        call!(ov, SetOverlayTransformTrackedDeviceRelative, h.0, vr::index(dev), &mut t);
    }

    fn texel_aspect_of(&self, h: Handle) -> f32 {
        let mut aspect = 1.0;
        call!(ov, GetOverlayTexelAspect, h.0, &mut aspect);
        aspect
    }

    fn mouse_scale_of(&self, h: Handle) -> [f32; 2] {
        let mut scale = sys::HmdVector2_t { v: [0.0; 2] };
        call!(ov, GetOverlayMouseScale, h.0, &mut scale);
        scale.v
    }
}

/// A stand-in for SteamVR's writes, which writes each call down.
#[cfg(test)]
pub mod fake {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    pub enum Call {
        Width(Handle, f32),
        Curvature(Handle, f32),
        Texel(Handle, f32),
        Bounds(Handle, [f32; 4]),
        MouseScale(Handle, [f32; 2]),
        Room(Handle, Mat),
        Device(Handle, u32, Mat),
    }

    #[derive(Default)]
    pub struct Writes(pub Vec<Call>);

    impl Writes {
        /// What was written to overlay h, in order.
        pub fn of(&self, h: Handle) -> Vec<Call> {
            self.0.iter().filter(|c| call_handle(c) == h).cloned().collect()
        }

        /// The last width written to h, in metres.
        pub fn width_of(&self, h: Handle) -> Option<f32> {
            self.0.iter().rev().find_map(|c| if let Call::Width(x, w) = c { (*x == h).then_some(*w) } else { None })
        }

        pub fn curvature_of(&self, h: Handle) -> Option<f32> {
            self.0.iter().rev().find_map(|c| if let Call::Curvature(x, v) = c { (*x == h).then_some(*v) } else { None })
        }

        pub fn texel_of(&self, h: Handle) -> Option<f32> {
            self.0.iter().rev().find_map(|c| if let Call::Texel(x, v) = c { (*x == h).then_some(*v) } else { None })
        }

        /// The last room transform written to h.
        pub fn room_of(&self, h: Handle) -> Option<Mat> {
            self.0.iter().rev().find_map(|c| if let Call::Room(x, m) = c { (*x == h).then_some(*m) } else { None })
        }
    }

    fn call_handle(c: &Call) -> Handle {
        match c {
            Call::Width(h, _) | Call::Curvature(h, _) | Call::Texel(h, _) | Call::Bounds(h, _) | Call::MouseScale(h, _) | Call::Room(h, _) | Call::Device(h, ..) => *h,
        }
    }

    impl Overlays for Writes {
        fn width(&mut self, h: Handle, metres: f32) {
            self.0.push(Call::Width(h, metres));
        }

        fn curvature(&mut self, h: Handle, fraction: f32) {
            self.0.push(Call::Curvature(h, fraction));
        }

        fn texel_aspect(&mut self, h: Handle, aspect: f32) {
            self.0.push(Call::Texel(h, aspect));
        }

        fn bounds(&mut self, h: Handle, b: [f32; 4]) {
            self.0.push(Call::Bounds(h, b));
        }

        fn mouse_scale(&mut self, h: Handle, s: [f32; 2]) {
            self.0.push(Call::MouseScale(h, s));
        }

        fn place_room(&mut self, h: Handle, m: &Mat) {
            self.0.push(Call::Room(h, *m));
        }

        fn place_device(&mut self, h: Handle, dev: Dev, m: &Mat) {
            self.0.push(Call::Device(h, vr::index(dev), *m)); // OpenVR's index, as SteamVR gets it
        }

        /// The last one written, or 1.0 (SteamVR's documented default) and [0, 0] (the fake's own
        /// fallback: what SteamVR gives an unset mouse scale isn't known).
        fn texel_aspect_of(&self, h: Handle) -> f32 {
            self.texel_of(h).unwrap_or(1.0)
        }

        fn mouse_scale_of(&self, h: Handle) -> [f32; 2] {
            self.0.iter().rev().find_map(|c| if let Call::MouseScale(x, s) = c { (*x == h).then_some(*s) } else { None }).unwrap_or([0.0; 2])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{Call, Writes};
    use super::*;

    const M: Mat = [[1.0, 0.0, 0.0, 0.5], [0.0, 1.0, 0.0, 1.5], [0.0, 0.0, 1.0, -2.0]];

    /// The Frame's VR-input focus flag reaches SteamVR as bit 4, on and off: without it a focused
    /// overlay still gets no controller actions (vault Planning/Hand tracking.md, the probe runs).
    #[test]
    fn vr_input_focus_is_the_frames_bit_4() {
        let _vr = crate::vr::fake::install(Default::default()); // vr::fake, not trace::fake_vr: the bins that include this file have no trace.rs
        crate::vr::fake::take_calls();
        Live.flag(crate::vr::Handle(5), Flag::VrInputFocus, true);
        Live.flag(crate::vr::Handle(5), Flag::VrInputFocus, false);
        assert_eq!(crate::vr::fake::take_calls(), ["SetOverlayFlag 5 16 true", "SetOverlayFlag 5 16 false"]);
    }

    /// The fake reads back what was last written, and before that its fallbacks.
    #[test]
    fn the_fake_reads_back_what_was_set() {
        let (mut w, h, other) = (Writes::default(), crate::ids::SurfaceId(1), crate::ids::SurfaceId(2));
        assert_eq!((w.texel_aspect_of(h), w.mouse_scale_of(h)), (1.0, [0.0; 2]), "nothing written yet");
        w.texel_aspect(h, 0.5);
        w.mouse_scale(h, [1920.0, 1080.0]);
        w.mouse_scale(h, [1280.0, 720.0]);
        w.texel_aspect(other, 2.0);
        assert_eq!((w.texel_aspect_of(h), w.mouse_scale_of(h)), (0.5, [1280.0, 720.0]), "the last one, and only its own");
    }

    #[test]
    fn a_bare_placement_writes_only_width_and_transform() {
        let mut w = Writes::default();
        apply(&mut w, crate::vr::Handle(7), &Place::new(At::Room(M), 1.25));
        assert_eq!(w.0, vec![Call::Width(crate::vr::Handle(7), 1.25), Call::Room(crate::vr::Handle(7), M)], "no curvature, stretch, bounds or mouse scale unless asked");
    }

    #[test]
    fn everything_given_is_written_in_the_same_order_every_time() {
        let mut w = Writes::default();
        let p = Place::new(At::Device(Dev::Head, M), 0.8).curve(1.0).texel(1.5).bounds([0.1, 0.2, 0.9, 0.8]).mouse_scale([800.0, 600.0]);
        apply(&mut w, crate::vr::Handle(3), &p);
        assert_eq!(
            w.0,
            vec![
                Call::Bounds(crate::vr::Handle(3), [0.1, 0.2, 0.9, 0.8]),
                Call::Width(crate::vr::Handle(3), 0.8),
                Call::Texel(crate::vr::Handle(3), 1.5),
                Call::Curvature(crate::vr::Handle(3), bend(0.8, 1.0)),
                Call::MouseScale(crate::vr::Handle(3), [800.0, 600.0]),
                Call::Device(crate::vr::Handle(3), 0, M),
            ]
        );
    }

    #[test]
    fn the_curve_is_written_as_steamvrs_fraction_and_a_flat_one_as_zero() {
        let mut w = Writes::default();
        apply(&mut w, crate::vr::Handle(1), &Place::new(At::Room(M), 2.0).curve(2.0));
        assert!((w.curvature_of(crate::vr::Handle(1)).unwrap() - 2.0 / (2.0 * std::f32::consts::PI * 2.0)).abs() < 1e-6, "width / (2 pi r)");
        apply(&mut w, crate::vr::Handle(2), &Place::new(At::Room(M), 2.0).curve(0.0));
        assert_eq!(w.curvature_of(crate::vr::Handle(2)), Some(0.0), "a flat panel is told it's flat, so a bent one straightens");
        apply(&mut w, crate::vr::Handle(3), &Place::new(At::Room(M), 20.0).curve(0.5));
        assert_eq!(w.curvature_of(crate::vr::Handle(3)), Some(1.0), "at most a closed cylinder");
    }

    #[test]
    fn the_taskbars_device_number_picks_the_room_or_a_device() {
        let five = Dev::Controller(crate::ids::Ctl::new(5));
        assert_eq!(At::on(None, M), At::Room(M));
        assert_eq!(At::on(Some(five), M), At::Device(five, M));
        let mut w = Writes::default();
        apply(&mut w, crate::vr::Handle(9), &Place::new(At::on(Some(five), M), 0.4));
        assert_eq!(w.of(crate::vr::Handle(9)).last(), Some(&Call::Device(crate::vr::Handle(9), 5, M)));
        assert_eq!(w.room_of(crate::vr::Handle(9)), None);
    }

    #[test]
    fn each_overlays_writes_stay_its_own() {
        let mut w = Writes::default();
        apply(&mut w, crate::vr::Handle(1), &Place::new(At::Room(M), 1.0));
        apply(&mut w, crate::vr::Handle(2), &Place::new(At::Room(M), 2.0));
        assert_eq!(w.width_of(crate::vr::Handle(1)), Some(1.0));
        assert_eq!(w.width_of(crate::vr::Handle(2)), Some(2.0));
        assert_eq!(w.of(crate::vr::Handle(2)).len(), 2);
    }
}
