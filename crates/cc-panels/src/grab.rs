//! Moving and resizing panels the way SteamVR windows do it. The look follows the Plasma
//! session (theme.rs): each panel sits in a Breeze-like frame, its folder tabs act as a
//! titlebar, and there's a grab bar under it. Point any laser at them (a controller's, or the
//! mouse's SteamVR laser) and pull the trigger. Not the grip, because on the Frame SteamVR
//! keeps the grip for switching a controller between gamepad and hands. What the trigger does depends on where:
//!   - the bar or an edge of the card: the panel rides rigidly on that device until you let
//!     go, and the joystick (or the wheel) pushes it away or pulls it closer, faster the longer
//!     you keep at it, between 0.25 and 5 m. With settings.json "docking" on, hold that hand at
//!     your other controller (or your face) until it buzzes and let go, and the panel docks there,
//!     pulled within reach. Docked, it rides along until you grab it again;
//!   - the curve button beside the bar: a tap flips the panel between flat and curved round you
//!     (SteamVR's "Toggle Curvature"). Held, the point you took rides on the device: pull it
//!     toward you to bend the panel, push it back to flatten it. The joystick or wheel bends it
//!     too, 3 cm a notch;
//!   - the button left of the bar, on an aligned monitor that got moved off its aligned place
//!     (say you pulled it closer to read it): puts it back. After a relocalization those places
//!     moved with the room, so it aligns that monitor again instead;
//!   - a corner of the card: the corner follows the laser along the panel's diagonal and
//!     resizes it about its centre, so it shrinks and grows from any corner and keeps its shape;
//!   - the bottom-right corner is the resize handle, as on SteamVR's own windows: it scales the
//!     panel about its centre, but a window panel takes any width and height there (its window
//!     follows, windows.rs), while a remote screen keeps the remote monitor's shape. In theater
//!     mode it's just a corner like the others.
//! The Machines and Preferences windows (control/) get a card too, in a slot after the
//! panels' (`Extra`), taken in turn.
//! Letting go saves the panel into the "home" spot. The card and bar stay shown but fully
//! transparent when nobody needs them, since SteamVR's laser still hits them. A laser or the
//! cursor near the panel fades them in, and they fade out slowly after (docs/panel-move-design.md).
//!
//! The card is one overlay per panel, drawn as a whole (a rounded rectangle around the
//! picture, with the grab bar and the tag painted in) and sitting just behind it. That way its
//! frame, border and glow have one depth and no joins. It used to be nine separate
//! pieces at slightly different depths, and they overlapped when seen at an angle. It also
//! means a panel costs SteamVR only two overlays of the 128 every app shares. The picture sits
//! in front and keeps every laser inside it; where on the card a laser lands says whether it's
//! the bar, an edge or a corner.
use crate::geometry::{Mat, Placement, Pose, V3, angles, curve_for_width, dot, inv_rigid, mul, norm, panel_matrix, radius_for, sagitta, surface_point};
use crate::ids::Dev;
use crate::kvm::Kvm;
use crate::limits::{CURVE_NOTCH, LASER_PUSH_RANGE, LASER_PUSH_STEP, MAX_WIDTH, MIN_WIDTH, PUSH_ACCEL, PUSH_RATE, PUSH_STREAK, ZOOM, ZOOM_NOTCH};
use crate::overlay::{At, Flag, InputMode, Live, Overlays, Place, Surfaces, apply};
use crate::poll::Pointing;
use crate::stage::Stage;
use crate::texture::Textures;
use crate::theme::{self, Accent, Rgb, Theme, Tokens};
use crate::{HIDDEN, Source, panels, vr};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

/// A border tag's image (width, height, RGBA) from assets.rs. It shows the machine and
/// monitor, or the app, in the card's folder tab.
pub type TagImg = (usize, usize, Vec<u8>);
/// The tag is a folder tab, like on a manila folder: the card's outline rises from its top
/// edge, goes over the tag's text and comes back down, with the frame and glow following it.
/// The card reaches TAB frame widths higher than on the other sides to hold it, but the border
/// itself keeps the same spacing all round.
const TAB: f64 = 0.4;

/// Where the tag goes for a panel w wide, h high, with frame g and a tag image `aspect` wide
/// per high. Returns (image width, its centre u, v, and the tab's inner span u0..u1 and top).
/// The text is 0.4 g high and starts past the rounded corner, and the image leaves room around
/// the text for its glow.
fn legend(w: f64, h: f64, g: f64, aspect: f64, ctls: usize) -> (f64, f64, f64, (f64, f64, f64)) {
    // Flush with the window's left edge (my call), so the tab's side runs straight on from the frame's.
    let start = -w / 2.0 + 0.15 * g;
    let room = if ctls > 0 { controls(w, h, g, ctls).2.0 - 0.3 * g - start } else { w - 0.3 * g };
    let iw = (0.4 * g * 128.0 / 64.0 * aspect).min(room.max(g)); // never past the far corner, nor the controls
    let pad = iw / aspect * 32.0 / 128.0;
    let end = start + iw - 2.0 * pad;
    let v = h / 2.0 + LINE * g + 0.2 * g; // the text just above the card's top line
    (iw, start - pad + iw / 2.0, v, (start - 0.15 * g, end + 0.15 * g, v + 0.16 * g))
}

/// A window's controls sit in the right-hand folder tab, mirroring the tag's. Left to right,
/// ending past the corner: minimize (v, hides the panel and its taskbar chip brings it back),
/// theater (^) and close (x).
pub const CTLS: usize = 3;
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ctl {
    Minimize,
    Theater,
    Close,
}
const CTL: [Ctl; CTLS] = [Ctl::Minimize, Ctl::Theater, Ctl::Close];

/// The controls for a panel w × h with frame g. Returns each button's centre u, their shared v,
/// and the tab's inner span u0..u1 and top (like legend()'s) around the last n buttons (close
/// alone is 1).
fn controls(w: f64, h: f64, g: f64, n: usize) -> ([f64; CTLS], f64, (f64, f64, f64)) {
    let step = 0.6 * g;
    let last = w / 2.0 - 0.3 * g; // flush with the window's right edge (my call), like the tag on the left
    let us: [f64; CTLS] = std::array::from_fn(|k| last - (CTLS - 1 - k) as f64 * step);
    let v = h / 2.0 + LINE * g + 0.2 * g; // the tag's text line
    (us, v, (us[CTLS - n] - 0.3 * g, last + 0.3 * g, v + 0.16 * g))
}

/// A smooth minimum: the union of two distance fields with a rounded join k wide.
fn smin(a: f64, b: f64, k: f64) -> f64 {
    let h = ((k - (a - b).abs()) / k).max(0.0);
    a.min(b) - h * h * k / 4.0
}

/// The part of the card a laser is on: an edge moves the panel, a corner resizes it.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    Bar,
    Edge,          // the top or bottom edge (and the tag): carries the panel
    Knob,          // the curve button beside the bar: hold it, then push or pull to bend the panel
    Zoom,          // a window panel's zoom button, next to that: hold it and pull to make the text bigger
    Snap,          // left of the bar: back to the aligned place (or align again after a relocalization)
    Face,          // left of that: turns the panel in place to face the eye
    Keys,          // right of the zoom button's place: SteamVR's keyboard, typing to this panel (osk.rs)
    Ctl(usize),    // a window control in the right-hand tab (CTL)
    Corner(usize), // indexed like CORNER_SIGN
}
/// Each corner's side: (right +1 / left -1, top +1 / bottom -1).
pub const CORNER_SIGN: [(f64, f64); 4] = [(-1.0, 1.0), (1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)];
const BOTTOM_RIGHT: usize = 3; // the corner that stretches (Mode::Stretch)

// The card fades in quickly when a cursor or laser comes near, and fades out slowly (~1.5 s) after.
const FADE_IN: f32 = 0.15;
const FADE_OUT: f32 = 0.008;
const LINGER: Duration = Duration::from_millis(400); // a nearby laser still counts for this long after it leaves
const HOLD_SLOP: f64 = 0.25; // calibration knob: a hovered part stays held this many frames (g) past its edge (~4 mm)
const HOLD: Duration = Duration::from_secs(20); // ...but a laser sitting still on it holds it at most this long, in case a FocusLeave never comes
pub const LOST: Duration = Duration::from_millis(500); // a carrying device that's untracked this long drops the panel
// Knobs: an aligned monitor that's moved this far (centre, width, curve radius) or turned
// this much from its aligned place gets the snap-back button.
const SNAP_MOVE: f64 = 0.01; // m
const SNAP_TURN: f64 = 0.5; // degrees
const FACE_TURN: f64 = 3.0; // degrees: a panel turned less than this from facing the eye gets no face-me button

// ------------------------------------------------------------------ the look
//
// It's Plasma's look, whatever style is set (docs/plasma-look-design.md (b)). The frame is the
// scheme's titlebar colour, opaque, with Breeze's corner radius and a 1 px border. The window
// controls are Breeze's decoration buttons, the bar is a scrollbar handle, and the knobs are
// round buttons. The brand shows up in the accent: a laser nearby brightens the border into
// the panel kind's colour with a soft glow (like the cards on nomadsgalaxy.com), a corner
// under a laser thickens into a grip, and close lights up magenta. Sizes are in Breeze pixels
// (bp). The tag's text, 0.4 g, is Breeze's 10 pt title (13.3 px), so 1 bp = 0.03 g.

/// Each kind of panel has its own accent so its frame tells you what it is: Warp Cyan for a
/// remote machine's screen (krdp), Violet for a Frame window (each its own panel, windows.rs).
pub use crate::theme::{CYAN as REMOTE, VIOLET};
const BP: f64 = 0.03; // one Breeze pixel, in frame widths

/// What a card paints with: the scheme's tokens, plus its accent and close's magenta fitted to them.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Paint {
    pub(crate) t: Tokens,
    pub(crate) acc: Accent,
    mag: Accent,
    radius: f64, // corners, in bp
}

impl Paint {
    pub(crate) fn new(th: &Theme, accent: Rgb) -> Paint {
        Paint { t: th.win, acc: th.win.accent(accent), mag: th.win.accent(th.alert), radius: th.radius }
    }
}

/// Draws an RGBA image by calling `f` at each pixel's centre, which returns (colour, alpha 0..1).
pub fn draw(w: usize, h: usize, f: impl Fn(f64, f64) -> ([f64; 3], f64)) -> Vec<u8> {
    let mut px = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let (c, a) = f(x as f64 + 0.5, y as f64 + 0.5);
            px[(y * w + x) * 4..][..4].copy_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, (a.clamp(0.0, 1.0) * 255.0) as u8]);
        }
    }
    px
}

/// Signed distance to a rectangle of half sizes hw × hh about 0 with corners rounded r.
pub fn rbox(x: f64, y: f64, hw: f64, hh: f64, r: f64) -> f64 {
    let (qx, qy) = (x.abs() - hw + r, y.abs() - hh + r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

pub fn mix(a: [f64; 3], b: [f64; 3], t: f64) -> [f64; 3] {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

/// Paint `top` over `under` (both with their alpha).
pub fn over(under: ([f64; 3], f64), top: ([f64; 3], f64)) -> ([f64; 3], f64) {
    let a = top.1 + under.1 * (1.0 - top.1);
    if a <= 0.0 {
        return (under.0, 0.0);
    }
    (mix(under.0, top.0, top.1 / a), a)
}

/// Coverage of a line `half` px either side of 0 at signed distance d (a soft 1 px edge).
pub fn line(d: f64, half: f64) -> f64 {
    (half + 0.5 - d.abs()).clamp(0.0, 1.0)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Look {
    Rest,
    Lit,   // a laser or the cursor near it
    Carry, // the panel is being carried or resized
}

/// The card's colour at signed distance d (card pixels, < 0 inside its outline), with bp card
/// pixels to a Breeze pixel. Inside is the opaque frame with a 1 bp border along its edge (the
/// accent when lit, 2 bp while carried). Outside, when lit, is the accent's glow. Past that the
/// card is transparent and only there to give the laser something to hit.
const LINE: f64 = 0.3; // the outline's distance from the picture, in frame widths (10 bp)
fn card(d: f64, bp: f64, p: &Paint, look: Look) -> ([f64; 3], f64) {
    let fill = (p.t.frame, (0.5 - d).clamp(0.0, 1.0));
    let glow = if look != Look::Rest && d > 0.0 { p.acc.glow * (1.0 - d / (10.0 * bp)).max(0.0).powi(2) } else { 0.0 };
    let half = (0.5 * bp * if look == Look::Carry { 2.0 } else { 1.0 }).max(0.5);
    let edge = if look == Look::Rest { p.t.border } else { p.acc.line };
    over(over((p.acc.line, glow), fill), (edge, line(d + half, half)))
}

/// Which part of the card a point is on (u, v from the panel's centre, in metres). None means
/// it's inside the picture.
fn part_at(u: f64, v: f64, w: f64, h: f64) -> Option<Part> {
    let (out_u, out_v) = (u.abs() > w / 2.0, v.abs() > h / 2.0);
    match (out_u, out_v) {
        (false, false) => None,
        (true, true) => CORNER_SIGN.iter().position(|&(sx, sy)| sx * u > 0.0 && sy * v > 0.0).map(Part::Corner),
        (true, false) | (false, true) => Some(Part::Edge),
    }
}

/// A card's hover after a laser event of `kind` on it, `part` being what's under the event's x
/// and y, and `was` the hover before. A move hovers what's under it and a leave hovers nothing.
/// An Enter's x and y aren't a position (events.rs: on OpenVR they're whatever SteamVR left
/// there), so it keeps what was there, and the first move after it says what's under the laser.
fn hovered(kind: crate::events::PointerKind, part: Option<Part>, was: Option<Part>) -> Option<Part> {
    use crate::events::PointerKind as P;
    match kind {
        P::Move => part,
        P::Leave => None,
        _ => was,
    }
}

/// focus' bits: a laser on a slot's picture, and on its card.
const PICTURE: u8 = 1;
const CARD: u8 = 2;

/// The part of a card (for a w × h picture) at (u, v) from the picture's middle, held the same
/// way as prefs.rs held(). A button, the bar or a corner counts where it actually is. On the
/// plain frame (or the picture) within HOLD_SLOP frames of the part it was on, it stays on that
/// part. Otherwise a laser riding a part's edge lights it on and off, and each flip costs a
/// repaint and a whole-card upload. The Extra has a dead zone too: its buttons end 7 mm from
/// its edge, so a press that slips off one shouldn't turn into a carry. There it keeps the
/// part it was on, or none.
fn held_part(spec: &CardSpec, w: f64, h: f64, extra: bool, was: Option<Part>, u: f64, v: f64) -> Option<Part> {
    let g = spec.g;
    let dead = |u: f64, v: f64| extra && u.abs() < w / 2.0 + g / 2.0 && v.abs() < h / 2.0 + g / 2.0;
    let at = |u: f64, v: f64| {
        if let Some(c) = spec.on_ctl(u, v) {
            Some(Part::Ctl(c))
        } else if spec.on_knob(u, v) {
            Some(Part::Knob)
        } else if spec.on_zoom(u, v) {
            Some(Part::Zoom)
        } else if spec.on_snap(u, v) {
            Some(Part::Snap)
        } else if spec.on_face(u, v) {
            Some(Part::Face)
        } else if spec.on_keys(u, v) {
            Some(Part::Keys)
        } else if spec.on_bar(u, v) {
            Some(Part::Bar)
        } else if dead(u, v) {
            None
        } else {
            part_at(u, v, w, h)
        }
    };
    let here = at(u, v);
    if here.is_some_and(|p| p != Part::Edge) {
        return here;
    }
    let s = HOLD_SLOP * g;
    let near = |p: Part| dead(u, v) || [(s, 0.0), (-s, 0.0), (0.0, s), (0.0, -s)].iter().any(|&(du, dv)| at(u + du, v + dv) == Some(p));
    was.filter(|&p| near(p)).or(here)
}

/// Everything needed to draw the card for a panel w × h (metres) with a frame g wide, as a
/// tw × th image covering (w + 2g) × (h + 2g). It's a rounded rectangle around the picture
/// (its corners round about the picture's corners), with `grip`'s corner thickened into a grip.
#[derive(Clone)]
struct CardSpec {
    w: f64,
    h: f64,
    g: f64,
    tab: Option<(f64, f64, f64)>,              // the folder tab's inner span u0..u1 and top (legend())
    tag: Option<(Arc<TagImg>, f64, f64, f64)>, // its image, and where: width, centre u, v
    bar: (f64, Look),                          // the grab bar's width, and its look
    knob: Look,                                // the curve button's look
    zoom: Option<Look>,                        // a window panel's zoom button, and its look
    snap: Option<(Look, Glyph)>,               // the snap-back (or align) button left of the bar, and its look
    face: Option<Look>,                        // the face-me button left of that (none when it faces you), and its look
    keys: Option<Look>,                        // a live panel's keyboard button, right of where zoom goes, and its look
    ctl: Option<[Look; CTLS]>,                 // a window panel's controls, and their looks
    ctls: usize,                               // how many of them, from the right (close alone: 1)
    size: (usize, usize),
    paint: Paint,
    look: Look,
    grip: Option<usize>, // the corner thickened into a grip
}

impl CardSpec {
    /// How much higher than its other sides the card reaches, for the tab.
    fn top(&self) -> f64 {
        if self.tab.is_some() || self.ctl.is_some() { TAB * self.g } else { 0.0 }
    }

    /// The window control under (u, v).
    fn on_ctl(&self, u: f64, v: f64) -> Option<usize> {
        self.ctl?;
        let (us, cv, _) = controls(self.w, self.h, self.g, self.ctls);
        let g = self.g;
        (CTLS - self.ctls..CTLS).find(|&k| (u - us[k]).abs() <= 0.3 * g && (v - cv).abs() <= 0.3 * g)
    }

    fn ctl_rect(&self) -> (usize, usize, usize, usize) {
        let (_, _, (u0, u1, top)) = controls(self.w, self.h, self.g, self.ctls);
        self.rect(u0 - 0.2 * self.g, u1 + 0.2 * self.g, self.h / 2.0, top + 0.3 * self.g)
    }

    /// The grab bar's centre v and height, with room for its glow. It sits under the picture,
    /// clear of the hairline.
    fn bar_box(&self) -> (f64, f64) {
        let bw = self.bar.0;
        (-(self.h / 2.0 + 0.6 * self.g + bw * 12.0 / BAR_W as f64), bw * BAR_H as f64 / BAR_W as f64)
    }

    /// How much lower than its other sides the card reaches, for a bar wider than the frame holds.
    fn bottom(&self) -> f64 {
        let (bv, bh) = self.bar_box();
        (-bv + bh / 2.0 - self.h / 2.0 - self.g).max(0.0)
    }

    fn scale(&self) -> (f64, f64) {
        (self.size.0 as f64 / (self.w + 2.0 * self.g), self.size.1 as f64 / (self.h + 2.0 * self.g + self.top() + self.bottom()))
    }

    /// The texture's pixel rectangle (x0, x1, y0, y1) over u0..u1, v0..v1, a pixel wider all round.
    fn rect(&self, u0: f64, u1: f64, v0: f64, v1: f64) -> (usize, usize, usize, usize) {
        let (sx, sy) = self.scale();
        let x = |u: f64| ((u + self.w / 2.0 + self.g) * sx).max(0.0);
        let y = |v: f64| ((self.h / 2.0 + self.g + self.top() - v) * sy).max(0.0);
        let (tw, th) = self.size;
        ((x(u0) as usize).saturating_sub(1), (x(u1).ceil() as usize + 1).min(tw), (y(v1) as usize).saturating_sub(1), (y(v0).ceil() as usize + 1).min(th))
    }

    fn corner_rect(&self, c: usize) -> (usize, usize, usize, usize) {
        let (cx, cy) = CORNER_SIGN[c];
        let (a, b) = (self.w / 2.0, self.w / 2.0 + self.g);
        let (lo, hi) = (self.h / 2.0, self.h / 2.0 + self.g);
        let (u0, u1) = if cx > 0.0 { (a, b) } else { (-b, -a) };
        let (v0, v1) = if cy > 0.0 { (lo, hi) } else { (-hi, -lo) };
        self.rect(u0, u1, v0, v1)
    }

    /// The bar and the buttons beside it, with their glows. It includes the snap button's room
    /// whether the button's there or not, so one repaint can put it in or take it out.
    fn bar_rect(&self) -> (usize, usize, usize, usize) {
        let (bv, bh) = self.bar_box();
        let (ku, _, r) = if self.keys.is_some() {
            self.keys_at()
        } else if self.zoom.is_some() {
            self.zoom_at()
        } else {
            self.knob_at()
        };
        self.rect(self.snap_at().0 - 4.6 * r, ku + 2.0 * r, bv - bh / 2.0, bv + bh / 2.0) // and the face-me button's
    }

    /// Is (u, v) on the grab bar's pill?
    fn on_bar(&self, u: f64, v: f64) -> bool {
        let ((bv, bh), bw) = (self.bar_box(), self.bar.0);
        u.abs() <= bw / 2.0 && (v - bv).abs() <= bh / 4.0
    }

    /// The curve button, a round ghost button as tall as the pill, just right of the bar.
    /// Returns (centre u, v, radius).
    fn knob_at(&self) -> (f64, f64, f64) {
        let ((bv, bh), bw) = (self.bar_box(), self.bar.0);
        let r = bh / 4.0;
        (bw / 2.0 + 0.6 * r, bv, r) // the pill's own glow room is about one r inside its box
    }

    /// The snap button: the curve button's mirror, just left of the bar.
    fn snap_at(&self) -> (f64, f64, f64) {
        let (ku, kv, r) = self.knob_at();
        (-ku, kv, r)
    }

    fn on_snap(&self, u: f64, v: f64) -> bool {
        let (su, sv, r) = self.snap_at();
        self.snap.is_some() && (u - su).hypot(v - sv) <= r * 1.3
    }

    /// The face-me button, left of where the snap button goes whether it's shown or not.
    /// Pressing face-me can bring the snap button up, and that mustn't land under the laser.
    fn face_at(&self) -> (f64, f64, f64) {
        let (su, sv, r) = self.snap_at();
        (su - 2.6 * r, sv, r)
    }

    fn on_face(&self, u: f64, v: f64) -> bool {
        let (fu, fv, r) = self.face_at();
        self.face.is_some() && (u - fu).hypot(v - fv) <= r * 1.3
    }

    fn on_knob(&self, u: f64, v: f64) -> bool {
        let (ku, kv, r) = self.knob_at();
        (u - ku).hypot(v - kv) <= r * 1.3
    }

    /// The zoom button: right of the curve button.
    fn zoom_at(&self) -> (f64, f64, f64) {
        let (ku, kv, r) = self.knob_at();
        (ku + 2.6 * r, kv, r)
    }

    fn on_zoom(&self, u: f64, v: f64) -> bool {
        let (zu, zv, r) = self.zoom_at();
        self.zoom.is_some() && (u - zu).hypot(v - zv) <= r * 1.3
    }

    /// The keyboard button: right of where the zoom button goes, whether it's there or not, so it
    /// sits in the same place on every panel.
    fn keys_at(&self) -> (f64, f64, f64) {
        let (zu, zv, r) = self.zoom_at();
        (zu + 2.6 * r, zv, r)
    }

    fn on_keys(&self, u: f64, v: f64) -> bool {
        let (ku, kv, r) = self.keys_at();
        self.keys.is_some() && (u - ku).hypot(v - kv) <= r * 1.3
    }

    fn pixel(&self, x: f64, y: f64) -> ([f64; 3], f64) {
        let (w, h, g) = (self.w, self.h, self.g);
        let (sx, sy) = self.scale();
        let (u, v) = (x / sx - (w + 2.0 * g) / 2.0, h / 2.0 + g + self.top() - y / sy);
        let p = &self.paint;
        if u.abs() <= w / 2.0 && v.abs() <= h / 2.0 {
            return (p.t.frame, 0.0); // the picture's own area, which is in front
        }
        // The outline is a rounded rectangle LINE out from the picture, with the folder tabs
        // (boxes over the tag's text and the controls) joined on with rounded shoulders, all
        // as one distance field.
        let (l, r) = (LINE * g, p.radius * BP * g);
        let mut d = rbox(u, v, w / 2.0 + l, h / 2.0 + l, r);
        let ctl = self.ctl.map(|looks| (looks, controls(w, h, g, self.ctls)));
        // The controls' tab runs out to the card's right edge. A step a third of a frame in from
        // the corner read as a glitch; flush, it reads as the titlebar's corner. Its right half
        // joins without the rounding, which would bulge where the two edges meet.
        // The tag's tab is flush with the left edge the same way (my call), with its
        // left half joined hard. `side` is the half that meets the card's edge (-1 left, +1 right).
        for (u0, u1, top, side) in [self.tab.map(|t| (-w / 2.0, t.1, t.2, -1.0)), ctl.map(|c| (c.1.2.0, w / 2.0, c.1.2.2, 1.0))].into_iter().flatten() {
            let tab = rbox(u - (u0 + u1) / 2.0, v - (h / 2.0 + top) / 2.0, (u1 - u0) / 2.0 + l, (top - h / 2.0) / 2.0 + l, r);
            d = if side * (u - (u0 + u1) / 2.0) > 0.0 { d.min(tab) } else { smin(d, tab, 0.15 * g) };
        }
        let bp = BP * g * sx; // a Breeze pixel, in card pixels
        let mut out = card(d * sx, bp, p, self.look);
        // The grip is the corner's stretch of the border, drawn 3 bp thick in the accent while a laser is on it.
        let du = (u.abs() - w / 2.0).max(0.0);
        let dv = (v.abs() - h / 2.0).max(0.0);
        match (self.grip, part_at(u, v, w, h)) {
            (Some(c), Some(Part::Corner(k))) if c == k => {
                let a = line(d * sx + 1.5 * bp, 1.5 * bp) * (du.min(dv) * sx).clamp(0.0, 1.0);
                out = over(out, (p.acc.line, a));
            }
            _ => {}
        }
        // The grab bar under the picture, drawn in its own 256-wide units.
        let ((bv, bh), bw) = (self.bar_box(), self.bar.0);
        let (bx, by) = ((u + bw / 2.0) / bw * BAR_W as f64, (bv + bh / 2.0 - v) / bh * BAR_H as f64);
        if (0.0..BAR_W as f64).contains(&bx) && (0.0..BAR_H as f64).contains(&by) {
            out = over(out, bar_pixel(p, self.bar.1, bx, by, sx * bw / BAR_W as f64, BP * g * BAR_W as f64 / bw));
        }
        let (ku, kv, r) = self.knob_at();
        if (u - ku).abs() < 2.0 * r && (v - kv).abs() < 2.0 * r {
            out = over(out, knob_pixel(&p.t, &p.acc, self.knob, (u - ku) * sx, (v - kv) * sx, r * sx, Glyph::Curve, bp));
        }
        let (su, sv, r) = self.snap_at();
        if let Some((look, glyph)) = self.snap.filter(|_| (u - su).abs() < 2.0 * r && (v - sv).abs() < 2.0 * r) {
            out = over(out, knob_pixel(&p.t, &p.acc, look, (u - su) * sx, (v - sv) * sx, r * sx, glyph, bp));
        }
        let (fu, fv, r) = self.face_at();
        if let Some(look) = self.face.filter(|_| (u - fu).abs() < 2.0 * r && (v - fv).abs() < 2.0 * r) {
            out = over(out, knob_pixel(&p.t, &p.acc, look, (u - fu) * sx, (v - fv) * sx, r * sx, Glyph::Face, bp));
        }
        let (zu, zv, r) = self.zoom_at();
        if let Some(look) = self.zoom.filter(|_| (u - zu).abs() < 2.0 * r && (v - zv).abs() < 2.0 * r) {
            out = over(out, knob_pixel(&p.t, &p.acc, look, (u - zu) * sx, (v - zv) * sx, r * sx, Glyph::Zoom, bp));
        }
        let (yu, yv, r) = self.keys_at();
        if let Some(look) = self.keys.filter(|_| (u - yu).abs() < 2.0 * r && (v - yv).abs() < 2.0 * r) {
            out = over(out, knob_pixel(&p.t, &p.acc, look, (u - yu) * sx, (v - yv) * sx, r * sx, Glyph::Keys, bp));
        }
        // The window controls, in their own units.
        if let Some((looks, (us, cv, _))) = ctl {
            for (k, cu) in us.iter().enumerate().skip(CTLS - self.ctls) {
                let (x, y) = ((u - cu) / g, (v - cv) / g); // frame widths from the button's centre
                if x.abs() < 0.32 && y.abs() < 0.32 {
                    out = over(out, ctl_pixel(CTL[k], looks[k], p, x, y, g * sx));
                }
            }
        }
        // The tag, in its folder tab.
        if let Some((img, iw, tu, tv)) = &self.tag {
            let ih = iw * img.1 as f64 / img.0 as f64;
            let (fx, fy) = (img.0 as f64 / iw, img.1 as f64 / ih); // the tag's pixels per metre
            let (ix, iy) = ((u - tu + iw / 2.0) * fx, (tv + ih / 2.0 - v) * fy);
            if ix > -1.0 && iy > -1.0 && ix < img.0 as f64 + 1.0 && iy < img.1 as f64 + 1.0 {
                let (hx, hy) = (0.5 * fx / sx, 0.5 * fy / sy); // half this card pixel, in tag pixels
                out = over(out, tint(average(img, ix - hx, iy - hy, ix + hx, iy + hy), p.t.text, p.t.dim, p.acc.line));
            }
        }
        out
    }

    fn texture(&self) -> Vec<u8> {
        draw(self.size.0, self.size.1, |x, y| self.pixel(x, y))
    }

    /// A card nobody sees (alpha 0, it's only there to catch lasers). It keeps the card's shape
    /// for placing it and for lasers, but at a sixteenth of the pixels each way, transparent and
    /// at Rest, so the first look anyone actually sees (Lit or Carry) draws it in full.
    fn stub(&mut self) -> Vec<u8> {
        self.size = (self.size.0.div_ceil(16), self.size.1.div_ceil(16));
        self.look = Look::Rest;
        vec![0; self.size.0 * self.size.1 * 4]
    }

    /// Repaints just a corner or the bar when a grip or a hover comes or goes. That's a few
    /// thousand pixels instead of the whole card.
    fn repaint(&self, buf: &mut [u8], (x0, x1, y0, y1): (usize, usize, usize, usize)) {
        let tw = self.size.0;
        for y in y0..y1 {
            for x in x0..x1 {
                let (c, a) = self.pixel(x as f64 + 0.5, y as f64 + 0.5);
                buf[(y * tw + x) * 4..][..4].copy_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, (a.clamp(0.0, 1.0) * 255.0) as u8]);
            }
        }
    }
}

/// Full card draws happen off the main thread, because a 1920x598 card is 70-150 ms of pixels,
/// which is a lot of the main loop's ticks. There's one worker, and only each panel's latest
/// request waits for it. Each result comes back with its request's number, and one that a newer
/// request has overtaken gets dropped (`answers`).
type Job = (u64, String, CardSpec); // request number, the panel's name (for the log), the card
#[derive(Default)]
struct Jobs {
    queue: Mutex<BTreeMap<usize, Job>>,
    wake: Condvar,
}

impl Jobs {
    /// Queues panel i's card, replacing any it was still waiting for.
    fn put(&self, i: usize, job: Job) {
        self.queue.lock().unwrap().insert(i, job);
        self.wake.notify_one();
    }

    fn cancel(&self, i: usize) {
        self.queue.lock().unwrap().remove(&i);
    }

    /// The next card to draw. Blocks until there is one.
    fn next(&self) -> (usize, Job) {
        let mut q = self.queue.lock().unwrap();
        loop {
            if let Some(job) = q.pop_first() {
                return job;
            }
            q = self.wake.wait(q).unwrap();
        }
    }
}

struct Painter {
    jobs: Arc<Jobs>,
    done: mpsc::Receiver<(usize, u64, Vec<u8>)>, // panel, request number, texture
    seq: u64,
}

impl Painter {
    fn new() -> Painter {
        let jobs = Arc::new(Jobs::default());
        let (tx, done) = mpsc::channel();
        let q = jobs.clone();
        std::thread::Builder::new()
            .name("cc-cards".into())
            .spawn(move || {
                loop {
                    let (i, (seq, name, spec)) = q.next();
                    let draw = || vr::timed(|| format!("{name}: card drawn {}x{}", spec.size.0, spec.size.1), || spec.texture());
                    // A panic here would leave every card waiting for an answer that never
                    // comes, so end the process, same as when cards were drawn on the main
                    // thread. The panic hook has already logged it and systemd starts it again.
                    let Ok(buf) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(draw)) else {
                        crate::trace::flush();
                        std::process::exit(101);
                    };
                    if tx.send((i, seq, buf)).is_err() {
                        return;
                    }
                    vr::wake(); // the main loop may be idling, so wake it to upload this now
                }
            })
            .expect("the card painter thread");
        Painter { jobs, done, seq: 0 }
    }

    /// Asks for panel i's card (replacing any it was still waiting for) and returns the request's number.
    fn ask(&mut self, i: usize, name: &str, spec: CardSpec) -> u64 {
        self.seq += 1;
        self.jobs.put(i, (self.seq, name.into(), spec));
        self.seq
    }
}

/// Does a texture drawn for request `seq` answer the panel's latest request (`pending`)?
fn answers(pending: &Option<(u64, Drawn)>, seq: u64) -> bool {
    pending.as_ref().is_some_and(|(s, _)| *s == seq)
}

/// A window control at (x, y) frame widths from its centre (px is pixels per frame width).
/// It's Breeze's decoration button: an 18 bp circle with a 10 bp glyph stroked 1.5 bp. At rest
/// it's just the glyph. Lit, it gets an accent-tinted circle (close goes solid magenta with a
/// dark x, like Breeze's red). Pressed, it's a solid accent circle.
pub(crate) fn ctl_pixel(ctl: Ctl, look: Look, p: &Paint, x: f64, y: f64, px: f64) -> ([f64; 3], f64) {
    let stroke = (0.75 * BP * px).max(0.7);
    let seg = |ax: f64, ay: f64, bx: f64, by: f64| {
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        line((x - ax - t * dx).hypot(y - ay - t * dy) * px, stroke)
    };
    let s = 5.0 * BP;
    let ink_a = match ctl {
        Ctl::Minimize => seg(-s, s * 0.5, 0.0, -s * 0.5).max(seg(0.0, -s * 0.5, s, s * 0.5)), // v
        Ctl::Theater => seg(-s, -s * 0.5, 0.0, s * 0.5).max(seg(0.0, s * 0.5, s, -s * 0.5)),  // ^
        Ctl::Close => seg(-s, -s, s, s).max(seg(-s, s, s, -s)),                               // x
    };
    let close = ctl == Ctl::Close;
    let a = if close { &p.mag } else { &p.acc };
    let inside = (0.5 - (x.hypot(y) - 9.0 * BP) * px).clamp(0.0, 1.0);
    let (disc, ink) = match look {
        Look::Rest => ((a.line, 0.0), p.t.text),
        Look::Lit if !close => ((a.fill.0, a.fill.1 * inside), p.t.text),
        Look::Lit | Look::Carry => ((a.line, inside), a.ink),
    };
    over(disc, (ink, ink_a))
}

/// Turns a tag mask's pixel into colours. In assets.rs's mask, R is the name, G the secondary text and B the dot.
pub fn tint((c, a): ([f64; 3], f64), text: Rgb, dim: Rgb, dot: Rgb) -> ([f64; 3], f64) {
    let sum = c[0] + c[1] + c[2];
    if sum <= 0.0 {
        return (text, 0.0);
    }
    ([0, 1, 2].map(|i| (text[i] * c[0] + dim[i] * c[1] + dot[i] * c[2]) / sum), a)
}

/// The tag image's colour over x0..x1, y0..y1 (in its pixels), averaged by alpha. A card pixel
/// smaller than the tag's takes the nearest one, and a larger one doesn't alias the text.
pub fn average(img: &TagImg, x0: f64, y0: f64, x1: f64, y1: f64) -> ([f64; 3], f64) {
    let (w, h, px) = (img.0 as isize, img.1 as isize, &img.2);
    let (xa, xb) = ((x0.round() as isize).max(0), (x1.round() as isize).max(x0.round() as isize + 1).min(w));
    let (ya, yb) = ((y0.round() as isize).max(0), (y1.round() as isize).max(y0.round() as isize + 1).min(h));
    let (mut c, mut a, mut n) = ([0.0; 3], 0.0, 0.0);
    for y in ya..yb {
        for x in xa..xb {
            let p = &px[((y * w + x) * 4) as usize..][..4];
            let pa = p[3] as f64 / 255.0;
            for k in 0..3 {
                c[k] += p[k] as f64 * pa;
            }
            (a, n) = (a + pa, n + 1.0);
        }
    }
    if a <= 0.0 { ([0.0; 3], 0.0) } else { (c.map(|x| x / a), a / n) }
}

/// The card's texture size. The frame gets at least 60 px, for a crisp hairline and tag text
/// 24 px high, but the whole thing stays within 1.5 M pixels since SteamVR limits raw uploads.
fn card_size(w: f64, h: f64, g: f64) -> (usize, usize) {
    let (fw, fh) = (w + 2.0 * g, h + 2.0 * g);
    let mut scale = (1024.0 / fw).max(60.0 / g);
    scale = scale.min((1.5e6 / (fw * fh)).sqrt()).min(1920.0 / fw).min(1920.0 / fh); // and no side over 1920
    (((fw * scale).floor() as usize).max(8), ((fh * scale).floor() as usize).max(8))
}

const BAR_W: usize = 256;
const BAR_H: usize = 48; // the pill is 24 high, with room for its glow

/// The grab bar at (x, y) of its BAR_W × BAR_H box, with k card pixels to one of its own and bp
/// of its own to a Breeze pixel. It's Breeze's scrollbar handle: a pill in the button colour
/// with a 1 bp border and three grip dots in the dim text colour. Lit, the border takes the
/// accent over an accent tint, with the glow. Carrying, it's solid accent. The edges stay a card
/// pixel soft at any k.
fn bar_pixel(p: &Paint, look: Look, x: f64, y: f64, k: f64, bp: f64) -> ([f64; 3], f64) {
    let r = 12.0;
    let (w, cy) = (BAR_W as f64, BAR_H as f64 / 2.0);
    let cx = x.clamp(r + 12.0, w - r - 12.0);
    let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - r; // < 0 inside the pill
    let mut px = button(&p.t, &p.acc, look, d * k, r * k, bp * k);
    let dot = if look == Look::Carry { p.acc.ink } else { p.t.dim };
    for n in [-1.0, 0.0, 1.0] {
        let dd = ((x - (w / 2.0 + n * 11.0)).powi(2) + (y - cy).powi(2)).sqrt();
        px = over(px, (dot, ((1.5 * bp - dd) * k + 0.5).clamp(0.0, 1.0)));
    }
    px
}

/// A Breeze button's body at signed distance d (pixels, < 0 inside) from its outline, with a
/// glow that falls off over `reach` pixels and bp pixels to a Breeze pixel. At rest it's the
/// button colour with a 1 bp border. Lit, it gets an accent tint and border and glows. Held,
/// it's solid accent and glows.
pub(crate) fn button(t: &Tokens, acc: &Accent, look: Look, d: f64, reach: f64, bp: f64) -> ([f64; 3], f64) {
    let inside = (0.5 - d).clamp(0.0, 1.0);
    let glow = (acc.line, if look != Look::Rest && d > 0.0 { acc.glow * (1.0 - d / reach).max(0.0).powi(2) } else { 0.0 });
    let half = (0.5 * bp).max(0.5);
    let (fill, edge) = match look {
        Look::Rest => (t.raised, t.border),
        Look::Lit => (over((t.raised, 1.0), acc.fill).0, acc.line),
        Look::Carry => (acc.line, acc.line),
    };
    over(over(glow, (fill, inside)), (edge, line(d + half, half)))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Glyph {
    Curve, // a screen bent toward you, seen from above
    Zoom,  // a magnifier
    Snap,  // back to the aligned place: an arrow curling back
    Align, // align again: a target
    Face,  // face me: an eye
    Keys,  // the keyboard: a key outline with a row of keys and a space bar
}

/// A round button at (x, y) pixels from its centre, r pixels in radius, bp pixels to a Breeze
/// pixel. It's the bar's handle made round (Kirigami's RoundButton), with its glyph stroked
/// 1.5 bp in the text colour, and it lights up or goes solid the same way the bar does.
#[allow(clippy::too_many_arguments)]
pub fn knob_pixel(t: &Tokens, acc: &Accent, look: Look, x: f64, y: f64, r: f64, glyph: Glyph, bp: f64) -> ([f64; 3], f64) {
    let d = x.hypot(y) - r; // < 0 inside
    let stroke = (0.75 * bp).max(0.6);
    let glyph_a = match glyph {
        // an arc with its ends up (the lower half of a circle)
        Glyph::Curve => {
            let big = 0.8 * r;
            let arc = (x.hypot(y - big + 0.25 * r) - big).abs();
            if x.abs() < 0.55 * r && y < 0.2 * r { line(arc, stroke) } else { 0.0 }
        }
        // a ring up and left, with its handle going down and right
        Glyph::Zoom => {
            let (cx, cy, rr) = (-0.12 * r, 0.12 * r, 0.3 * r);
            let ring = line((x - cx).hypot(y - cy) - rr, stroke);
            let t = ((x - cx) - (y - cy)) / 2f64.sqrt(); // along the handle's diagonal
            let off = ((x - cx) + (y - cy)) / 2f64.sqrt();
            let handle = if t > rr && t < rr + 0.32 * r { line(off, stroke * 1.2) } else { 0.0 };
            ring.max(handle)
        }
        // three quarters of a ring, open at the top right, with an arrowhead on that end
        Glyph::Snap => {
            let rr = 0.38 * r;
            let a = y.atan2(x); // y is up, so the gap runs from 0 to 90 degrees
            let ring = if !(0.0..std::f64::consts::FRAC_PI_2).contains(&a) { line(x.hypot(y) - rr, stroke) } else { 0.0 };
            let tip = [rr, 0.0]; // the ring's end at 0 degrees, with the head pointing down (clockwise)
            let seg = |ax: f64, ay: f64, bx: f64, by: f64| {
                let (dx, dy) = (bx - ax, by - ay);
                let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                line((x - ax - t * dx).hypot(y - ay - t * dy), stroke)
            };
            let h = 0.2 * r;
            ring.max(seg(tip[0] - h, tip[1] + h, tip[0], tip[1])).max(seg(tip[0] + h, tip[1] + h, tip[0], tip[1]))
        }
        // a ring with a dot, the kind of target align looks for
        Glyph::Align => line(x.hypot(y) - 0.36 * r, stroke).max(((0.1 * r - x.hypot(y)) + 0.5).clamp(0.0, 1.0)),
        // an eye: a lens shape (where two circles overlap) around a pupil
        Glyph::Face => {
            let (rr, c) = (0.5 * r, 0.3 * r);
            let lens = (x.hypot(y - c) - rr).max(x.hypot(y + c) - rr);
            line(lens, stroke).max(((0.12 * r - x.hypot(y)) + 0.5).clamp(0.0, 1.0))
        }
        Glyph::Keys => {
            let outline = line((x.abs() - 0.5 * r).max(y.abs() - 0.32 * r), stroke);
            let space = if x.abs() < 0.24 * r { line(y + 0.13 * r, stroke) } else { 0.0 };
            let key = [-0.3, -0.1, 0.1, 0.3].iter().map(|k| ((0.06 * r - (x - k * r).hypot(y - 0.1 * r)) + 0.5).clamp(0.0, 1.0)).fold(0.0, f64::max);
            outline.max(space).max(key)
        }
    };
    let ink = if look == Look::Carry { acc.ink } else { t.text };
    over(button(t, acc, look, d, r, bp), (ink, glyph_a))
}

/// Shows an RGBA picture on h through its GPU buffers (gpu::show_raw), falling back to SetOverlayRaw.
pub fn set_raw(h: vr::Handle, px: &[u8], w: usize, ht: usize) -> bool {
    if crate::gpu::show_raw(h, px, w, ht) {
        return true;
    }
    match vr::timed(|| format!("SetOverlayRaw {w}x{ht}"), || crate::texture::Live.present_pixels(h, px, w, ht)) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("controls: SteamVR refused a {w}x{ht} texture: {e}");
            false
        }
    }
}

/// Creates a panel's card overlay. It gets drawn on its first update.
pub fn create(name: &str, slot: Option<usize>) -> vr::Handle {
    let h = crate::surface::create(crate::surface::Kind::Card, slot, &format!("controlcenter.card.{name}"), &format!("Command Center card {name}")).unwrap_or(crate::vr::Handle::NONE);
    // Sort order puts it under its picture. That's set along with the panels' paint order (paint_order).
    crate::overlay::Live.input(h, InputMode::Pointer);
    crate::overlay::Live.flag(h, Flag::Interactive, true);
    crate::overlay::Live.flag(h, Flag::DiscreteScroll, true);
    crate::overlay::Live.alpha(h, 0.0);
    crate::overlay::Live.show(h);
    h
}

/// The controls' size from the panel's width and distance: never under about 1.7 degrees, so
/// they stay easy to hit on a small or far panel. Returns the bar's width and the card's frame, which is 1.4 grips
/// so the corners are easy to hit.
fn chrome(pl: &Placement) -> (f64, f64) {
    let head = crate::stage::Live.head();
    let dist = norm(&[pl.c[0] - head[0], pl.c[1] - head[1], pl.c[2] - head[2]]).max(0.2);
    let least = dist * 0.03;
    let bar = (0.012 * dist * pl.width).sqrt().clamp(least, least.max(pl.width * 0.5));
    (bar, 1.4 * (bar * 0.13).max(dist * 0.018))
}

/// How far under panel pl's picture its card reaches (its frame, or its grab bar where that's
/// lower), so osk.rs's key strip goes just under it.
pub fn card_below(pl: &Placement) -> f64 {
    let (bw, g) = chrome(pl);
    (0.6 * g + bw * (12.0 + BAR_H as f64 / 2.0) / BAR_W as f64).max(g)
}

// ------------------------------------------------------------------ carrying and resizing

#[derive(Clone, Copy)]
enum Mode {
    Move { rel: Mat },                             // device -> panel
    Resize { sx: f64, sy: f64, gx: f64, gy: f64 }, // the corner, and where on it it was grabbed
    Stretch { gx: f64, gy: f64, free: bool },      // the bottom-right corner with the top-left fixed; free means any shape (a window's)
    Curve { local: [f64; 3], z0: f64, s0: f64 },   // the curve button: the point grabbed rides on the device
    Zoom { local: [f64; 3], z0: f64, zoom0: f64 }, // the zoom button: same idea
}

struct Drag {
    dev: Dev,
    mode: Mode,
    lost: Option<Instant>,
    streak: Option<Streak>,             // the push or pull going on, for its speed-up
    since: Instant,                     // when it started, to tell a tap on the curve button from a pull
    bent0: f64,                         // ...and how bent the panel was then (its sagitta, metres)
    others: Vec<crate::ids::Ctl>,       // a carry's dock targets: the other controllers (none with docking off)
    arm: Option<(Dock, Instant, bool)>, // the target the hand's in, since when, and whether it's armed (DOCK_DWELL)
}

/// What a docked panel rides on (the spec's rule 7). World is not docked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dock {
    Hand(crate::ids::Ctl), // a controller
    Head,
}

/// A carry let go with the carrying hand this near another controller docks the panel on that
/// controller, and this near the head (a hand at your face) docks it on the head (metres).
const DOCK_HAND: f64 = 0.15;
const DOCK_HEAD: f64 = 0.15; // calibration knob: not so far out that pulling a panel close to read it docks it
/// Calibration knob: the hand has to stay in a target this long before letting go docks there,
/// and a buzz says when it's armed, so a carry that only passes by doesn't dock.
const DOCK_DWELL: Duration = Duration::from_millis(400);
/// A hand dock pulls the panel's centre in to at most this far from the hand, keeping how it's
/// turned, so a panel docked from across the room doesn't swing about with every turn of the wrist.
const DOCK_REACH: f64 = 0.6;
/// A head dock keeps the panel's distance from the head, within these (metres).
const HEAD_REACH: (f64, f64) = (0.4, 2.0);
/// A dock's controller has to be reported switched off this long in a row before its panel is
/// left in the room, so one bad frame from SteamVR (every device "disconnected" for a moment)
/// doesn't drop every hand dock.
const OFF_DEBOUNCE: Duration = Duration::from_millis(100);

/// rel (a panel's pose relative to what it docks on) with its offset brought within reach.
fn within_reach(dock: Dock, mut rel: Mat) -> Mat {
    let t = [rel[0][3] as f64, rel[1][3] as f64, rel[2][3] as f64];
    let d = norm(&t);
    let (lo, hi) = if dock == Dock::Head { HEAD_REACH } else { (0.0, DOCK_REACH) };
    let want = d.clamp(lo, hi);
    if d > 1e-9 && (want - d).abs() > 1e-9 {
        for (r, row) in rel.iter_mut().enumerate() {
            row[3] = (t[r] * want / d) as f32;
        }
    }
    rel
}

/// Where a panel let go by a hand at `hand` goes: onto one of the other `controllers` (their
/// positions), onto the head, or the world (None).
fn dock_for(hand: V3, head: V3, controllers: &[(crate::ids::Ctl, V3)]) -> Option<Dock> {
    let d = |a: V3, b: V3| norm(&[a[0] - b[0], a[1] - b[1], a[2] - b[2]]);
    let near = controllers.iter().map(|&(c, p)| (c, d(hand, p))).filter(|&(_, x)| x < DOCK_HAND).min_by(|a, b| a.1.total_cmp(&b.1));
    match near {
        Some((c, _)) => Some(Dock::Hand(c)),
        None => (d(hand, head) < DOCK_HEAD).then_some(Dock::Head),
    }
}

/// A press on the curve button let go this soon, having bent it this little (metres of sagitta),
/// is a tap: it flips the panel between flat and curved (`toggled`) instead.
const TAP: Duration = Duration::from_millis(350);
const TAP_BEND: f64 = 0.005;

/// The curve a tap on the curve button gives a panel `width` wide, `dist` from the eye (SteamVR's
/// "Toggle Curvature"): a flat one curves round you at that distance, never tighter than a half
/// circle, and a curved one goes flat again.
fn toggled(width: f64, curve: f64, dist: f64) -> f64 {
    if curve > 0.0 { 0.0 } else { dist.max(crate::geometry::least_radius(width)) }
}

/// Notches that keep coming the same way: since when, the last one, and which way (out is away).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Streak {
    since: Instant,
    last: Instant,
    out: bool,
    notches: f64, // how many it's had (fractions add up), for its rate
}

/// The streak after `n` notches at `now`, the way `out`: it goes on, or starts over after a pause
/// or a turn back. Returns it, how long it's been going (seconds), and its rate (notches a second).
fn streak(was: Option<Streak>, now: Instant, out: bool, n: f64) -> (Streak, f64, f64) {
    let s = match was {
        Some(s) if s.out == out && now.duration_since(s.last).as_secs_f64() <= PUSH_STREAK => Streak { last: now, notches: s.notches + n.abs(), ..s },
        _ => Streak { since: now, last: now, out, notches: n.abs() },
    };
    let held = now.duration_since(s.since).as_secs_f64();
    (s, held, if held > 0.0 { s.notches / held } else { 0.0 })
}

/// How many times the first step a push or pull takes, after going on `held` seconds at `rate`
/// notches a second.
fn accel(held: f64, rate: f64) -> f64 {
    1.0 + (PUSH_ACCEL.1 - 1.0) * (held / PUSH_ACCEL.0).clamp(0.0, 1.0) * (rate / PUSH_RATE).clamp(0.0, 1.0)
}

/// What a panel's card looks like right now, as uploaded and placed.
struct Drawn {
    spec: CardSpec, // as drawn (patched in place for a grip or the bar's look)
    dims: [i64; 3], // the (w, h, g) in mm it was drawn for
    card_at: Instant,
    placed: Option<(Mat, i64, i64, i64)>, // the panel's matrix, width, height and curve (mm) it was placed for
    tag: u32,                             // the panel's tag version (its change count) it was drawn with
    theme: u32,                           // the theme it was drawn with (theme::generation)
}

pub struct Grab {
    drags: Vec<Option<Drag>>,
    near: Vec<Option<Instant>>, // when a laser was last on the panel or its controls
    focus: Vec<u8>,             // a laser's on the panel's picture (1) or its card (2), so it stays near
    fade: Vec<f32>,
    hover: Vec<Option<Part>>, // the part a laser is on
    drawn: Vec<Option<Drawn>>,
    hidden: bool,                       // every panel's hidden, so their controls are too
    shown: Vec<bool>,                   // each panel's controls are shown (not while hidden, and not for an empty window slot)
    cards: Vec<Vec<u8>>,                // each card's texture as uploaded (patched in place for a grip)
    turned: Vec<bool>,                  // each card's texture went up rotated a quarter turn (its panel curves top to bottom)
    painter: Painter,                   // full card draws, on their own thread
    pending: Vec<Option<(u64, Drawn)>>, // the full draw each card is waiting for: its request's number, and what it'll be
    done: Vec<Option<(u64, Vec<u8>)>>,  // each card's latest texture back from the painter, and its request's number
    order: Vec<usize>,                  // the panels from farthest to nearest, as last painted
    pressed: Vec<(usize, Ctl)>,         // window controls pressed, for windows.rs to act on
    dim: vr::Handle,                    // theater mode's backdrop: dark, in front of your eyes, painted just under the panel
    dim_alpha: f32,
    dimmed: Vec<bool>,          // faded out because another panel is in theater mode
    theater: usize,             // the panel in theater mode as last painted (MAX means none)
    dim_gen: u32,               // the theme the backdrop was painted for
    painted: Option<Instant>,   // when paint_order last ran (None: run it now)
    moving: bool,               // something moved or faded this frame, so main.rs keeps the display's rate
    card_input: bool,           // a laser's event on a card since the last tick (poll_cards)
    pub released: Vec<Dev>,     // devices whose button came up on a panel or card this frame (a hold that started on the taskbar)
    extra: Option<Extra>,       // the window in the slot after the panels', while it's open
    scanned: Vec<Option<Pose>>, // each panel's aligned place (home.json "scanned"), reread every second
    scanned_read: Option<Instant>,
    stale: Vec<Option<Pose>>,                          // those places as of the last relocalization; if they're still the same, they moved with the room
    aligns: Vec<usize>,                                // align buttons pressed after a relocalization, for machines.rs
    taps: Vec<usize>,                                  // the curve button tapped (not pulled), for settle
    drops: Vec<(usize, Option<Dock>)>,                 // carries a controller let go, and the target it had armed, for settle
    docked: Vec<Option<(Dock, Mat, Option<Instant>)>>, // what each slot rides on, its pose relative to that, and since when that's untracked
    pub docking: bool,                                 // settings.json "docking", read at start (main.rs): off, nothing docks
    off_since: Vec<Option<Instant>>,                   // since when a docked slot's controller has been reported off (OFF_DEBOUNCE)
    keyboards: Vec<usize>,                             // keyboard buttons pressed, for osk.rs
    backs: crate::back::Backs,                         // panels turned away from you show their backs (back.rs)
    pub game: bool,                                    // a VR game is running (the taskbar knows), so no backs
}

/// A window that isn't a panel (Machines, Preferences) but gets a card like theirs. It takes
/// the last slot of Grab's lists. It's not in Kvm, since its place lives here, and not in
/// paint_order either, since its sort orders are fixed.
struct Extra {
    name: &'static str,        // its spot: spots.home.<name>
    open: &'static AtomicBool, // its window's open flag; the card's close clears it
    win: vr::Handle,
    card: vr::Handle,
    accent: Rgb,
    pl: Placement,
    shown: bool,
}

impl Extra {
    /// Moves it to m, w wide (keeping its shape) and bent to curve.
    fn place(&mut self, o: &mut impl Overlays, m: &Mat, w: f64, curve: f64) {
        self.pl = Placement::from_matrix(m, w, self.pl.height / self.pl.width, curve);
        apply(o, self.win, &Place::new(At::Room(*m), w).curve(curve));
    }
}

/// Whose card it is, for drawing and polling: a panel's or the Extra's.
struct Owner {
    name: &'static str,
    card: vr::Handle,
    overlay: vr::Handle,
    accent: Rgb,
    tag: (u32, Option<Arc<TagImg>>),
    live: bool,
    away: bool,
    window: bool, // a window panel, so any shape and it can zoom
    ctls: usize,  // how many controls it has, counted from the right
    bare: bool,   // an app's popup (a menu): no card at all, since it rides on its window's panel
    keys: bool,   // a live panel, so the keyboard button can type to it
}

/// Theater mode's backdrop: an opaque dark square 8 m wide, 2 m in front of the headset. It
/// moves with your head so it always fills your view (about ±63°), and it stays hidden until
/// theater mode needs it. Its colour gets repainted for each theme (`paint_backdrop`).
fn backdrop() -> vr::Handle {
    let h = crate::surface::create(crate::surface::Kind::Backdrop, None, "controlcenter.theater", "Command Center theater").unwrap_or(crate::vr::Handle::NONE);
    apply(&mut Live, h, &Place::new(At::Device(Dev::Head, [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, -2.0]]), 8.0));
    crate::overlay::Live.alpha(h, 0.0);
    h
}

/// The backdrop's colour: the scheme's window colour pushed close to black, so theater stays
/// a dark room even on a light scheme.
fn backdrop_colour(t: &Tokens) -> [u8; 4] {
    let c = mix(t.surface, [0.0; 3], 0.85);
    [c[0] as u8, c[1] as u8, c[2] as u8, 255]
}

fn paint_backdrop(h: vr::Handle) {
    let _ = crate::texture::Live.present_pixels(h, &backdrop_colour(&theme::get().win).repeat(16), 4, 4);
}

// The mouse (Dev::Mouse; kvm.rs card_mouse): its pose and laser are kvm's ray as of the last poll.
static MOUSE_RAY: Mutex<Option<Mat>> = Mutex::new(None);

/// The mouse's ray as of the last poll, its pose and its laser (stage::Live asks).
pub fn mouse_ray() -> Option<Mat> {
    *MOUSE_RAY.lock().unwrap()
}

/// Where a device's laser meets the panel, in the device's own frame so it rides along like a
/// carried panel, and how far in front of the panel's middle that point is.
pub fn taken(pl: &Placement, dev: Dev) -> Option<([f64; 3], f64)> {
    taken_by(&Live, pl, dev)
}

/// `taken` through a stage (SteamVR, or a test's stand-in).
pub fn taken_by(s: &impl Stage, pl: &Placement, dev: Dev) -> Option<([f64; 3], f64)> {
    let (l, d) = (s.laser(dev)?, s.device(dev)?);
    let o = [l[0][3] as f64, l[1][3] as f64, l[2][3] as f64];
    let dir = [-l[0][2] as f64, -l[1][2] as f64, -l[2][2] as f64];
    let (t, _, _) = pl.hit(&o, &dir)?;
    let at = [0, 1, 2].map(|r| o[r] + dir[r] * t);
    Some((to_device(&d, &at), dot(&[at[0] - pl.c[0], at[1] - pl.c[1], at[2] - pl.c[2]], &pl.z)))
}

/// How far a point fixed to a device (from `taken`) is in front of the panel's middle now.
pub fn depth_of(pl: &Placement, m: &Mat, local: &[f64; 3]) -> f64 {
    let at = [0, 1, 2].map(|r| m[r][0] as f64 * local[0] + m[r][1] as f64 * local[1] + m[r][2] as f64 * local[2] + m[r][3] as f64);
    dot(&[at[0] - pl.c[0], at[1] - pl.c[1], at[2] - pl.c[2]], &pl.z)
}

/// A world point in a device's own frame. This works because its pose is rigid.
fn to_device(d: &Mat, p: &[f64; 3]) -> [f64; 3] {
    let q = [0, 1, 2].map(|r| p[r] - d[r][3] as f64);
    [0, 1, 2].map(|c| (0..3).map(|r| d[r][c] as f64 * q[r]).sum())
}

/// Where a device's laser meets the panel's surface, extended past its edges, as (u, v).
pub fn laser_on(pl: &Placement, dev: Dev) -> Option<(f64, f64)> {
    laser_on_by(&Live, pl, dev)
}

/// `laser_on` through a stage.
pub fn laser_on_by(s: &impl Stage, pl: &Placement, dev: Dev) -> Option<(f64, f64)> {
    let l = s.laser(dev)?;
    let o = [l[0][3] as f64, l[1][3] as f64, l[2][3] as f64];
    let d = [-l[0][2] as f64, -l[1][2] as f64, -l[2][2] as f64];
    pl.hit(&o, &d).map(|(_, u, v)| (u, v))
}

/// A corner's new width from where the laser puts it. The corner moves along the panel's
/// diagonal and the centre stays put, so the panel keeps its aspect and doesn't wander.
pub fn width_for(sx: f64, sy: f64, cu: f64, cv: f64, aspect: f64) -> f64 {
    2.0 * (sx * cu + aspect * sy * cv) / (1.0 + aspect * aspect)
}

/// Puts the bottom-right corner at (cu, cv) (from the centre, along the surface) while the centre
/// stays where it is, as SteamVR's resize handle does ("keep floating frames centered when
/// resizing"), and returns the panel's new matrix, width, height and curve. With `aspect` (height
/// per width) it keeps its shape and the corner moves along the diagonal. With None it takes any
/// shape up to `max` (w, h), which is how a window works, as big as the output. The curve grows
/// with the width only past a half circle. (cu, cv) is the corner itself, not the laser: the caller
/// takes off the grab's offset from the corner that start() kept (gx, gy), so w = 2·cu holds and
/// a grab a little inside the handle doesn't jump.
fn stretched(pl: &Placement, cu: f64, cv: f64, aspect: Option<f64>, max: (f64, f64)) -> (Mat, f64, f64, f64) {
    let (w, h) = match aspect {
        Some(a) => {
            let w = width_for(1.0, -1.0, cu, cv, a).clamp(MIN_WIDTH, MAX_WIDTH);
            (w, a * w)
        }
        None => ((2.0 * cu).clamp(MIN_WIDTH, max.0.clamp(MIN_WIDTH, MAX_WIDTH)), (-2.0 * cv).clamp(MIN_WIDTH, max.1.clamp(MIN_WIDTH, MAX_WIDTH))),
    };
    (pl.matrix(), w, h, curve_for_width(pl.curve, w))
}

impl Grab {
    pub fn new(n: usize) -> Grab {
        Grab::with_backdrop(n, backdrop())
    }

    /// `new` with the theater backdrop's overlay given, so a test can make one without SteamVR.
    pub(crate) fn with_backdrop(n: usize, dim: vr::Handle) -> Grab {
        let n = n + 1; // plus the Extra's slot
        Grab {
            drags: (0..n).map(|_| None).collect(),
            near: vec![None; n],
            focus: vec![0; n],
            fade: vec![0.0; n],
            hover: vec![None; n],
            drawn: (0..n).map(|_| None).collect(),
            hidden: false,
            shown: vec![true; n],
            cards: vec![Vec::new(); n],
            turned: vec![false; n],
            painter: Painter::new(),
            pending: (0..n).map(|_| None).collect(),
            done: vec![None; n],
            order: Vec::new(),
            pressed: Vec::new(),
            dim,
            dim_alpha: 0.0,
            dimmed: vec![false; n],
            theater: usize::MAX,
            dim_gen: u32::MAX,
            painted: None,
            moving: false,
            card_input: false,
            released: Vec::new(),
            extra: None,
            scanned: Vec::new(),
            scanned_read: None,
            stale: Vec::new(),
            aligns: Vec::new(),
            taps: Vec::new(),
            drops: Vec::new(),
            docked: vec![None; n],
            docking: false,
            off_since: vec![None; n],
            keyboards: Vec::new(),
            backs: Default::default(),
            game: false,
        }
    }

    /// The Extra's slot, right after the panels'.
    pub fn slot(&self) -> usize {
        self.drags.len() - 1
    }

    /// Who owns slot i's card. None for the Extra's slot while it's closed.
    fn owner(&self, i: usize) -> Option<Owner> {
        if let Some(p) = panels().get(i) {
            let window = matches!(p.src, Source::Window(_));
            let ctls = if window {
                CTLS
            } else if p.v.pop.is_some() {
                1
            } else {
                0
            }; // a pop-out gets just close (popout.rs)
            let bare = window && crate::windows::is_popup(i);
            return Some(Owner { name: &p.v.name, card: p.card, overlay: p.overlay, accent: p.accent, tag: p.tag(), live: p.live(), away: p.away(), window, ctls, bare, keys: p.live() });
        }
        let x = self.extra.as_ref().filter(|_| i == self.slot())?;
        Some(Owner { name: x.name, card: x.card, overlay: x.win, accent: x.accent, tag: (0, None), live: true, away: !x.shown, window: false, ctls: 1, bare: false, keys: false })
    }

    /// Where slot i's owner is.
    fn at(&self, i: usize, k: &Kvm) -> Placement {
        match &self.extra {
            Some(x) if i == self.slot() => x.pl,
            _ => k.place[i],
        }
    }

    /// Moves slot i's owner to m, w wide and bent to curve. h is its height; None keeps its shape, and the Extra always keeps its shape.
    fn put(&mut self, i: usize, k: &mut Kvm, s: &mut impl Stage, m: &Mat, w: f64, h: Option<f64>, curve: f64) {
        if i == self.slot() {
            if let Some(x) = self.extra.as_mut() {
                x.place(s, m, w, curve);
            }
            return;
        }
        match h {
            Some(h) => k.set_place_with(s, i, m, w, h, curve),
            None => k.set_pose_with(s, i, m, w, curve),
        }
    }

    /// Whether another window has the Extra's slot. It's one at a time, so opening one closes the other.
    pub fn extra_taken(&self) -> bool {
        self.extra.is_some()
    }

    /// Gives a window a card like a panel's (`Extra`) at pl. It's placed right away and its card
    /// is made under it with sort order `sort`. The card's close stores false in `open`. The slot
    /// has to be free first (extra_taken).
    pub fn open_extra(&mut self, name: &'static str, win: vr::Handle, sort: u32, accent: Rgb, pl: Placement, open: &'static AtomicBool) {
        let card = create(name, None);
        crate::overlay::Live.order(card, sort);
        let mut x = Extra { name, open, win, card, accent, pl, shown: false }; // its owner's first tick shows it (set_extra_shown)
        x.place(&mut Live, &pl.matrix(), pl.width, pl.curve);
        self.extra = Some(x);
    }

    /// Destroys name's card and clears its slot. The window itself is the caller's to close. If another window has the slot, it does nothing.
    pub fn close_extra(&mut self, name: &str) {
        let Some(x) = self.extra.take_if(|x| x.name == name) else { return };
        crate::gpu::forget(x.card);
        crate::surface::destroy(x.card);
        let i = self.slot();
        self.docked[i] = None;
        (self.drags[i], self.drawn[i], self.near[i], self.hover[i], self.fade[i], self.focus[i]) = (None, None, None, None, 0.0, 0);
        (self.pending[i], self.done[i], self.shown[i], self.dimmed[i]) = (None, None, true, false);
        self.painter.jobs.cancel(i);
    }

    /// A recall (control.rs `place`): moves the Extra's window to m, w wide and bent to curve,
    /// and ends any carry. If it's closed (or the slot is another window's) it does nothing,
    /// since it'll open where it was saved anyway.
    pub fn place_extra(&mut self, name: &str, m: &Mat, w: f64, curve: f64) {
        let Some(x) = self.extra.as_mut().filter(|x| x.name == name) else { return };
        x.place(&mut Live, m, w, curve);
        let i = self.slot();
        self.drags[i] = None;
    }

    /// The Extra's window and where it is, while it's showing (gather.rs).
    pub fn extra_shown(&self) -> Option<(&'static str, Placement)> {
        self.extra.as_ref().filter(|x| x.shown).map(|x| (x.name, x.pl))
    }

    /// Gives the Extra's window a new shape (height over width, from machines.rs's rows or its
    /// form), keeping its middle and width. Its card follows through draw's resize.
    pub fn reshape_extra(&mut self, aspect: f64) {
        if let Some(x) = self.extra.as_mut() {
            x.pl = Placement::from_matrix(&x.pl.matrix(), x.pl.width, aspect, x.pl.curve);
        }
    }

    /// Shows or hides the Extra's window. Its card follows.
    pub fn set_extra_shown(&mut self, shown: bool) {
        if let Some(x) = self.extra.as_mut() {
            x.shown = shown;
        }
    }

    /// An event on panel i's own picture. A laser there brings its controls in. A button
    /// release ends that device's drags, since it may be over another panel by then, and
    /// returns true if it ended any.
    pub fn panel_event(&mut self, i: usize, e: &crate::events::SurfaceEvent, k: &mut Kvm) -> bool {
        use crate::events::{PointerKind as P, SurfaceEvent as S};
        let S::Pointer(pe) = e else { return false };
        match pe.kind {
            P::Move | P::Enter => {
                self.touch(i, PICTURE, true);
                false
            }
            P::Leave => {
                self.touch(i, PICTURE, false);
                false
            }
            P::Up(_) => self.end_by(pe.from, k),
            _ => false,
        }
    }

    /// A laser came onto (or moved on) slot i's picture or card (`bit` is focus's bit), or left
    /// it. The slot counts as near while a laser's on either one, even resting, because a still
    /// mouse or a steady hand sends no moves (HOLD at most). After it's off both, it stays near
    /// for LINGER.
    fn touch(&mut self, i: usize, bit: u8, on: bool) {
        if on {
            self.focus[i] |= bit
        } else {
            self.focus[i] &= !bit
        }
        let until = Instant::now() + if self.focus[i] != 0 { HOLD } else { LINGER };
        self.near[i] = Some(if on { until } else { self.near[i].map_or(until, |t| t.min(until)) });
    }

    /// The part of panel i's card under a laser at (x, y). The card's mouse scale is its size in
    /// metres, measured from the bottom left.
    fn card_part(&self, i: usize, (x, y): (f32, f32), k: &Kvm) -> Option<Part> {
        let pl = &self.at(i, k);
        let spec = &self.drawn[i].as_ref()?.spec;
        let g = spec.g;
        let fw = pl.width + 2.0 * g;
        // metres from the card's bottom left; on a turned card (its panel curves top to bottom), the
        // event's bottom left is the card's bottom right
        let (mx, my) = surface_point(pl.vert, fw, x as f64, y as f64);
        let (u, v) = (mx - fw / 2.0, my - (pl.height / 2.0 + g + spec.bottom()));
        held_part(spec, pl.width, pl.height, i == self.slot(), self.hover[i], u, v)
    }

    /// Handles events on every card and on the backs. A press on a back carries the panel, so you can turn it round.
    pub fn poll(&mut self, k: &mut Kvm) {
        let s = &mut Live;
        for (i, dev, down) in self.backs.events() {
            if down {
                self.start(i, Part::Bar, dev, k, s)
            } else {
                self.end_by(dev, k);
            }
        }
        self.poll_mouse(k, s);
        self.poll_cards(k, s);
    }

    /// The mouse's part of `poll`: its presses and wheel on a card when there's no laser.
    fn poll_mouse(&mut self, k: &mut Kvm, s: &mut impl Stage) {
        *MOUSE_RAY.lock().unwrap() = k.awake.then(|| k.ray());
        // The mouse's presses on a card with no laser (kvm.rs card_mouse) land where its ray meets the card.
        for (i, down) in std::mem::take(&mut k.card_mouse) {
            if !down {
                self.end_by(Dev::Mouse, k);
                continue;
            }
            let i = if i == usize::MAX { self.slot() } else { i };
            let pl = self.at(i, k);
            let part = self.drawn[i].as_ref().zip(laser_on_by(s, &pl, Dev::Mouse)).and_then(|(d, (u, v))| held_part(&d.spec, pl.width, pl.height, i == self.slot(), self.hover[i], u, v));
            eprintln!("{}: card pressed by the mouse on {part:?}", self.owner(i).map_or("", |o| o.name));
            crate::windows::shell_outside();
            self.press(i, part, Dev::Mouse, k, s);
        }
        let notches = std::mem::take(&mut k.card_wheel);
        if let Some(i) = (notches != 0.0).then(|| self.drags.iter().position(|d| d.as_ref().is_some_and(|d| d.dev == Dev::Mouse))).flatten() {
            self.scroll(i, notches, k, s);
        }
    }

    /// The lasers' part of `poll`: SteamVR's events on each card.
    fn poll_cards(&mut self, k: &mut Kvm, s: &mut impl Stage) {
        for i in 0..self.drags.len() {
            let Some(p) = self.owner(i) else { continue };
            {
                while let Some(ev) = crate::poll::Live.next(p.card) {
                    if let crate::events::SurfaceEvent::Pointer(pe) = ev {
                        self.card_event(i, &pe, k, s);
                    }
                }
            }
        }
    }

    /// One laser event on slot i's card.
    fn card_event(&mut self, i: usize, pe: &crate::events::PointerEvent, k: &mut Kvm, s: &mut impl Stage) {
        use crate::events::{Button, PointerKind as P};
        self.card_input = true; // a hover can change, so main.rs takes the display's rate
        let part = self.card_part(i, (pe.x, pe.y), k);
        match pe.kind {
            P::Move | P::Enter | P::Leave => {
                self.touch(i, CARD, pe.kind != P::Leave);
                self.hover[i] = hovered(pe.kind, part, self.hover[i]);
            }
            P::Down(Button::Left) => {
                eprintln!("{}: card pressed by device {} on {part:?}", self.owner(i).map_or("", |o| o.name), crate::stage::Live.label(pe.from));
                crate::windows::shell_outside(); // a click outside Plasma's open popup
                if crate::stage::Live.is_controller(pe.from) && k.awake {
                    k.set_awake(false); // whichever device was pressed last is primary (R-2)
                }
                self.press(i, part, pe.from, k, s);
            }
            P::Up(_) => {
                self.end_by(pe.from, k);
            }
            P::Scroll { dy, smooth: false, .. } => self.scroll(i, dy as f64, k, s),
            _ => {}
        }
    }

    /// The wheel (or joystick) on slot i while it's held. A carry gets pushed away or pulled
    /// closer, a bend gets 3 cm more (or less) curve a notch, and a zoom changes 10% a notch.
    fn scroll(&mut self, i: usize, notches: f64, k: &mut Kvm, s: &mut impl Stage) {
        match self.drags[i].as_mut().map(|d| &mut d.mode) {
            Some(Mode::Move { .. }) if notches == 0.0 => {} // no notch: the streak goes on
            Some(Mode::Move { .. }) => {
                let d = self.drags[i].as_mut().unwrap();
                let (st, held, rate) = streak(d.streak, Instant::now(), notches > 0.0, notches);
                d.streak = Some(st);
                self.push(i, notches * accel(held, rate), k, s)
            }
            Some(Mode::Curve { s0, .. }) => *s0 = (*s0 + CURVE_NOTCH * notches).max(0.0),
            Some(Mode::Zoom { zoom0, .. }) => *zoom0 = (*zoom0 * ZOOM_NOTCH.powf(notches)).clamp(ZOOM.0, ZOOM.1),
            _ => {}
        }
    }

    /// A press on a part of slot i's card: either a button, or the start of a drag on dev.
    fn press(&mut self, i: usize, part: Option<Part>, dev: Dev, k: &mut Kvm, s: &mut impl Stage) {
        match part {
            // the Extra's close; its window does the closing on its own tick
            Some(Part::Ctl(_)) if i == self.slot() => {
                if let Some(x) = &self.extra {
                    x.open.store(false, Relaxed);
                }
            }
            Some(Part::Ctl(c)) => self.pressed.push((i, CTL[c])),
            Some(Part::Snap) => self.snap(i, k, s),
            Some(Part::Face) => self.face(i, k, s),
            Some(Part::Keys) => self.keyboards.push(i),
            Some(part) => self.start(i, part, dev, k, s),
            None => {}
        }
    }

    fn start(&mut self, i: usize, part: Part, dev: Dev, k: &Kvm, s: &impl Stage) {
        let pl = &self.at(i, k);
        let mode = match part {
            // theater mode has its own size, so there this corner works like the others
            Part::Corner(BOTTOM_RIGHT) if crate::THEATER.load(Relaxed) != i => {
                let Some((u, v)) = laser_on_by(s, pl, dev) else { return };
                Mode::Stretch { gx: u - pl.width / 2.0, gy: v + pl.height / 2.0, free: self.owner(i).is_some_and(|o| o.window) }
            }
            Part::Corner(c) => {
                let (sx, sy) = CORNER_SIGN[c];
                let Some((u, v)) = laser_on_by(s, pl, dev) else { return };
                Mode::Resize { sx, sy, gx: u - sx * pl.width / 2.0, gy: v - sy * pl.height / 2.0 }
            }
            Part::Knob => {
                // The edges come toward you as far as the point you grabbed does.
                let Some((local, z0)) = taken_by(s, pl, dev) else { return };
                let s0 = sagitta(pl.width, pl.curve);
                Mode::Curve { local, z0, s0 }
            }
            Part::Ctl(_) | Part::Snap | Part::Face | Part::Keys => return, // buttons, not drags (poll handles them)
            Part::Zoom => {
                let Some((local, z0)) = taken_by(s, pl, dev) else { return };
                Mode::Zoom { local, z0, zoom0: panels()[i].zoom() }
            }
            Part::Bar | Part::Edge => {
                let Some(d) = s.device(dev) else { return };
                self.docked[i] = None; // grabbed again: torn off, and the drop decides anew
                Mode::Move { rel: mul(&inv_rigid(&d), &pl.matrix()) }
            }
        };
        let what = match mode {
            Mode::Resize { .. } | Mode::Stretch { .. } => "resized",
            Mode::Curve { .. } => "curved",
            Mode::Zoom { .. } => "zoomed",
            Mode::Move { .. } => "carried",
        };
        // a controller's carry can dock: its targets are the other controllers, looked up once here
        let others = if self.docking && matches!(mode, Mode::Move { .. }) && dev != Dev::Mouse { s.controllers().into_iter().filter(|&c| Dev::Controller(c) != dev).collect() } else { Vec::new() };
        self.drags[i] = Some(Drag { dev, mode, lost: None, streak: None, since: Instant::now(), bent0: sagitta(pl.width, pl.curve), others, arm: None });
        eprintln!("{}: {what} by device {}", self.owner(i).map_or("", |o| o.name), crate::stage::Live.label(dev));
    }

    /// Letting go: the panel stays where it is and its new place is saved into "home".
    fn end(&mut self, i: usize, k: &Kvm) {
        let Some(d) = self.drags[i].take() else { return };
        if matches!(d.mode, Mode::Move { .. }) && d.dev != Dev::Mouse && crate::THEATER.load(Relaxed) != i {
            let armed = d.arm.filter(|a| a.2).map(|a| a.0);
            return self.drops.push((i, armed)); // settle docks it, or puts it in the world and saves it
        }
        if let Mode::Curve { .. } = d.mode {
            let pl = self.at(i, k);
            if d.since.elapsed() < TAP && (sagitta(pl.width, pl.curve) - d.bent0).abs() < TAP_BEND {
                return self.taps.push(i); // update() flips it, and saves it then
            }
        }
        self.save(i, k);
    }

    /// A carry's hand at `hand`: which dock target it's in, for how long, and whether that's armed
    /// yet (DOCK_DWELL, with a buzz). Only with docking on.
    fn arm(&mut self, i: usize, hand: &Mat, s: &mut impl Stage, now: Instant) {
        if !self.docking || self.drags[i].as_ref().is_none_or(|d| d.dev == Dev::Mouse) || crate::THEATER.load(Relaxed) == i {
            return;
        }
        let pos = |m: Mat| [m[0][3] as f64, m[1][3] as f64, m[2][3] as f64];
        let others: Vec<(crate::ids::Ctl, V3)> = self.drags[i].as_ref().unwrap().others.iter().filter_map(|&c| Some((c, pos(s.device(Dev::Controller(c))?)))).collect();
        let want = dock_for(pos(*hand), s.head(), &others);
        let card = self.owner(i).map_or_else(|| s.panel(i).overlay, |o| o.card); // a slot with no owner is only a test's
        let d = self.drags[i].as_mut().unwrap();
        d.arm = match (want, d.arm) {
            (None, _) => None,
            (Some(w), Some((a, since, armed))) if a == w => {
                let now_armed = armed || now.duration_since(since) >= DOCK_DWELL;
                if now_armed && !armed {
                    s.pulse(card);
                }
                Some((a, since, now_armed))
            }
            (Some(w), _) => Some((w, now, false)),
        };
    }

    /// What was let go since the last frame. A carry let go in a dock target it had armed docks
    /// there, pulled within reach (`within_reach`); anywhere else it's in the world and saved. A tap on the curve button flips
    /// its panel flat or curved.
    fn settle(&mut self, k: &mut Kvm, s: &mut impl Stage) {
        for (i, dock) in std::mem::take(&mut self.drops) {
            let on = match dock {
                Some(Dock::Hand(c)) => s.device(Dev::Controller(c)),
                Some(Dock::Head) => s.head_pose(),
                None => None,
            };
            match (dock, on) {
                (Some(dock), Some(m)) => {
                    let rel = within_reach(dock, mul(&inv_rigid(&m), &self.at(i, k).matrix()));
                    let pl = self.at(i, k);
                    self.put(i, k, s, &mul(&m, &rel), pl.width, None, pl.curve);
                    self.docked[i] = Some((dock, rel, None));
                    eprintln!("{}: docked on {dock:?} (home keeps its last place in the room)", self.owner(i).map_or("", |o| o.name));
                }
                _ => {
                    self.docked[i] = None;
                    self.save(i, k);
                }
            }
        }
        for i in std::mem::take(&mut self.taps) {
            let pl = self.at(i, k);
            let curve = toggled(pl.width, pl.curve, norm(&[0, 1, 2].map(|r| pl.c[r] - s.head()[r])));
            self.put(i, k, s, &pl.matrix(), pl.width, None, curve);
            self.save(i, k);
        }
    }

    /// Saves slot i's place into "home", same as releasing a carry does.
    fn save(&self, i: usize, k: &Kvm) {
        if self.docked.get(i).is_some_and(Option::is_some) {
            return; // docked: home keeps its last place in the room
        }
        #[cfg(test)]
        tests::SAVES.with(|n| n.set(n.get() + 1));
        crate::gather::placed(i); // let go of on purpose: its own place again, not a gather's
        let pl = self.at(i, k);
        if crate::THEATER.load(Relaxed) == i {
            return; // theater mode's place is just for now, not its spot
        }
        let (name, saved) = match panels().get(i) {
            Some(p) => (p.v.name.as_str(), p.save_spot(&pl)),
            None => {
                let Some(x) = &self.extra else { return };
                (x.name, crate::config::save_home_pose(x.name, None, &pl.pose(), pl.height, None))
            }
        };
        match saved {
            Ok(()) => eprintln!("{name}: placed ({:.2} m wide), saved to home", pl.width),
            Err(e) => eprintln!("{name}: placed, but saving home failed: {e}"),
        }
    }

    /// A device's button came up somewhere (the taskbar's frame counts too), so whatever it was
    /// carrying or resizing gets put down.
    pub fn end_by(&mut self, dev: Dev, k: &Kvm) -> bool {
        self.released.push(dev);
        let mut any = false;
        for i in 0..self.drags.len() {
            if self.drags[i].as_ref().is_some_and(|d| d.dev == dev) {
                self.end(i, k);
                any = true;
            }
        }
        any
    }

    /// An aligned monitor's snap button. It puts the monitor back in its aligned place and saves
    /// that as home, like a move. After a relocalization it asks for an align of that monitor
    /// instead, which machines.rs runs (take_aligns).
    fn snap(&mut self, i: usize, k: &mut Kvm, s: &mut impl Stage) {
        match self.snap_glyph(i, &k.place[i]) {
            Some(Glyph::Align) => self.aligns.push(i),
            Some(_) => {
                let (Some(pose), p) = (self.scanned[i], &panels()[i]) else { return };
                (self.drags[i], self.docked[i]) = (None, None);
                p.set_vert(pose.vert); // curved top to bottom means turned (kvm.rs set_place)
                k.set_pose_with(s, i, &panel_matrix(&pose), pose.width, pose.curve);
                match p.save_spot(&k.place[i]) {
                    Ok(()) => eprintln!("{}: back to its aligned place, saved to home", p.v.name),
                    Err(e) => eprintln!("{}: back to its aligned place, but saving home failed: {e}", p.v.name),
                }
            }
            None => {}
        }
    }

    /// The face-me button turns slot i in place to face the eye and saves it like a move.
    /// It's instant, since no move here eases.
    fn face(&mut self, i: usize, k: &mut Kvm, s: &mut impl Stage) {
        let pl = self.at(i, k);
        (self.drags[i], self.docked[i]) = (None, None);
        let eye = s.head();
        self.put(i, k, s, &panel_matrix(&facing(&pl, &eye)), pl.width, Some(pl.height), pl.curve);
        self.save(i, k);
    }

    /// The snap button for panel i at pl. It's Align when a relocalization left its aligned
    /// place unchanged (so that place moved with the room), Snap when the panel's off that
    /// place, and otherwise none. Only aligned remote screens get one, and not in theater mode,
    /// since that place is just for now.
    fn snap_glyph(&self, i: usize, pl: &Placement) -> Option<Glyph> {
        let aligned = self.scanned.get(i).copied().flatten()?;
        if crate::THEATER.load(Relaxed) == i {
            return None;
        }
        if self.stale.get(i).copied().flatten() == Some(aligned) {
            return Some(Glyph::Align);
        }
        moved(&pl.pose(), &aligned).then_some(Glyph::Snap)
    }

    /// The Frame relocalized (main.rs), so every aligned place is off now until it's aligned again.
    pub fn relocalized(&mut self) {
        self.stale = self.scanned.clone();
    }

    /// The aligned places as last read, and as of the last relocalization, for a test: `relocalized`
    /// copies the one to the other.
    #[cfg(test)]
    pub(crate) fn scanned_for_test(&mut self, n: usize) -> (usize, usize) {
        if n > 0 {
            self.scanned = vec![None; n];
        }
        (self.scanned.len(), self.stale.len())
    }

    /// Align buttons pressed since the last call (panel numbers).
    pub fn take_aligns(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.aligns)
    }

    /// Keyboard buttons pressed since the last call (panel numbers).
    pub fn take_keyboards(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.keyboards)
    }

    /// The window controls pressed since the last call.
    pub fn take_pressed(&mut self) -> Vec<(usize, Ctl)> {
        std::mem::take(&mut self.pressed)
    }

    /// A spot recall or `place` takes the panel away from whoever's carrying it.
    pub fn cancel(&mut self, i: usize) {
        self.drags[i] = None;
        self.docked[i] = None; // a recall puts it in the world
    }

    /// Whether anything was carried, a laser or the cursor was near a panel, or a card or the
    /// theater backdrop was fading, as of the last update.
    pub fn moving(&self) -> bool {
        self.moving
    }

    /// Whether it's being carried or resized right now.
    pub fn busy(&self, i: usize) -> bool {
        self.drags[i].is_some()
    }

    /// Whether it's being resized by a corner or zoomed right now. The window follows a few times a second.
    pub fn resizing(&self, i: usize) -> bool {
        matches!(self.drags[i], Some(Drag { mode: Mode::Resize { .. } | Mode::Stretch { .. } | Mode::Zoom { .. }, .. }))
    }

    /// Whether a window panel is being stretched to any shape right now. Its height is the
    /// dragged one, not its window's (yet).
    pub fn stretching(&self, i: usize) -> bool {
        matches!(self.drags[i], Some(Drag { mode: Mode::Stretch { free: true, .. }, .. }))
    }

    /// Joystick or wheel while carrying pushes it away or pulls it closer along the line from
    /// the head, 8% a notch.
    fn push(&mut self, i: usize, notches: f64, k: &mut Kvm, s: &mut impl Stage) {
        let Some(Drag { dev, mode: Mode::Move { rel }, .. }) = self.drags[i].as_mut() else { return };
        let Some(d) = s.device(*dev) else { return };
        let head = s.head();
        let mut p = mul(&d, rel);
        let to = [0, 1, 2].map(|r| p[r][3] as f64 - head[r]);
        let len = norm(&to);
        let next = (len * (1.0 + LASER_PUSH_STEP * notches).max(0.0)).clamp(LASER_PUSH_RANGE.0, LASER_PUSH_RANGE.1); // a fast pull stops at the near end, not past the head
        for r in 0..3 {
            p[r][3] = (head[r] + to[r] / (len + 1e-9) * next) as f32;
        }
        *rel = mul(&inv_rigid(&d), &p);
        let pl = self.at(i, k);
        self.put(i, k, s, &p, pl.width, None, pl.curve);
    }

    /// Runs every frame. Carried panels follow their device and resized ones follow their
    /// laser, then the bar and card follow their panel, fade, and take their look.
    pub fn update(&mut self, k: &mut Kvm) {
        let now = Instant::now();
        self.settle(k, &mut Live);
        self.carry(k, &mut Live, now);
        self.refresh(k, now);
    }

    /// Whether slot i keeps main.rs at the display's rate this tick, its fade having stepped from
    /// `before`: while it's carried or resized, while its card fades, and while a laser is on its
    /// picture (until near's HOLD, in case no FocusLeave comes). SteamVR's overlay events are polled
    /// and a controller doesn't wake the loop, so on the idle tick a click on a resting laser could
    /// wait up to 40 ms. A card that's only shown, with a laser resting on it or near, doesn't keep
    /// it (live, 2026-12-12: 72 ticks a second for minutes, 147 wakes/s); a laser's events on the
    /// card do (card_input, in carry), for main.rs' HOLD after.
    fn keeps_rate(&self, i: usize, before: f32, now: Instant) -> bool {
        self.drags[i].is_some() || self.fade[i] != before || (self.focus[i] & PICTURE != 0 && self.near[i].is_some_and(|t| now < t))
    }

    /// The carrying, resizing and bending: each held panel follows its device or laser, and a
    /// device that's gone untracked for LOST puts it down.
    fn carry(&mut self, k: &mut Kvm, s: &mut impl Stage, now: Instant) {
        self.moving = self.drags.iter().any(Option::is_some) || std::mem::take(&mut self.card_input);
        for i in 0..self.drags.len() {
            if self.drags[i].is_some() {
                continue;
            }
            let Some((dock, rel, lost)) = self.docked[i] else { continue };
            let on = match dock {
                Dock::Hand(c) => s.device(Dev::Controller(c)),
                Dock::Head => s.head_pose(),
            };
            let off = matches!(dock, Dock::Hand(c) if !s.connected(Dev::Controller(c)));
            if !off {
                self.off_since[i] = None;
            }
            match on {
                Some(m) => {
                    self.docked[i] = Some((dock, rel, None));
                    let pl = self.at(i, k);
                    self.put(i, k, s, &mul(&m, &rel), pl.width, None, pl.curve); // it rides along, like a carry that never ends
                }
                // the headset untracked: it keeps its place on the head, since world poses are off then too
                None if dock == Dock::Head => {}
                // its controller switched off, for OFF_DEBOUNCE in a row: it stays in the room where it last was (not saved)
                None if off && now.duration_since(*self.off_since[i].get_or_insert(now)) >= OFF_DEBOUNCE => {
                    (self.docked[i], self.off_since[i]) = (None, None);
                    eprintln!("{}: the controller it was docked on is off, so it's left in the room", self.owner(i).map_or("", |o| o.name));
                }
                // ...or only out of tracking for LOST
                None if lost.is_some_and(|t| now - t > LOST) => {
                    self.docked[i] = None;
                    eprintln!("{}: what it was docked on is gone, so it's left in the room", self.owner(i).map_or("", |o| o.name));
                }
                None => self.docked[i] = Some((dock, rel, lost.or(Some(now)))),
            }
        }
        for i in 0..self.drags.len() {
            let Some(drag) = self.drags[i].as_mut() else { continue };
            let tracked = s.device(drag.dev);
            if tracked.is_none() {
                if drag.lost.is_some_and(|t| now - t > LOST) {
                    self.end(i, k);
                } else {
                    drag.lost = drag.lost.or(Some(now));
                }
                continue;
            }
            drag.lost = None;
            let (dev, mode) = (drag.dev, drag.mode);
            let pl = self.at(i, k);
            match mode {
                Mode::Move { rel } => {
                    let m = mul(&tracked.unwrap(), &rel);
                    self.put(i, k, s, &m, pl.width, None, pl.curve);
                    self.arm(i, &tracked.unwrap(), s, now);
                }
                Mode::Resize { sx, sy, gx, gy } => {
                    let Some((u, v)) = laser_on_by(s, &pl, dev) else { continue };
                    let aspect = pl.height / pl.width;
                    let width = width_for(sx, sy, u - gx, v - gy, aspect).clamp(MIN_WIDTH, MAX_WIDTH);
                    if (width - pl.width).abs() > 1e-4 {
                        self.put(i, k, s, &pl.matrix(), width, None, curve_for_width(pl.curve, width));
                    }
                }
                Mode::Stretch { gx, gy, free } => {
                    let Some((u, v)) = laser_on_by(s, &pl, dev) else { continue };
                    let max = if free { crate::windows::max_size(&panels()[i]) } else { (MAX_WIDTH, MAX_WIDTH) };
                    let (m, w, h, curve) = stretched(&pl, u - gx, v - gy, (!free).then(|| pl.height / pl.width), max);
                    if (w - pl.width).abs() > 1e-4 || (h - pl.height).abs() > 1e-4 {
                        self.put(i, k, s, &m, w, free.then_some(h), curve);
                    }
                }
                Mode::Zoom { local, z0, zoom0 } => {
                    // Pull toward you for bigger text (twice as big for 17 cm), push for smaller.
                    // The panel keeps its size and the window reflows (windows.rs).
                    let z = depth_of(&pl, &tracked.unwrap(), &local);
                    panels()[i].set_zoom(zoom0 * (4.0 * (z - z0)).exp());
                }
                Mode::Curve { local, z0, s0 } => {
                    // Pull the edge toward you to bend the panel, push it back to flatten.
                    let z = depth_of(&pl, &tracked.unwrap(), &local);
                    let curve = radius_for(s0 + z - z0, pl.width);
                    if (curve - pl.curve).abs() > 1e-3 {
                        self.put(i, k, s, &pl.matrix(), pl.width, None, curve);
                    }
                }
            }
        }
    }

    /// The rest of the frame's work: what the mouse needs to know about the cards, the aligned
    /// places, the cards' fades and looks, and the theater backdrop. All of it talks to SteamVR.
    fn refresh(&mut self, k: &mut Kvm, now: Instant) {
        // The Extra's place and its card's margins, for the mouse (kvm.rs land()). This is as
        // of now, whether it's open, carried, reshaped or closed.
        let slot = self.slot();
        k.extra = self.extra.as_ref().filter(|x| x.shown && !HIDDEN.load(Relaxed)).map(|x| {
            let m = self.drawn[slot].as_ref().map_or([chrome(&x.pl).1; 3], |d| [d.spec.g, d.spec.g + d.spec.bottom(), d.spec.g + d.spec.top()]);
            (x.pl, m)
        });
        // Same for each panel's card margins (kvm.rs card_hit).
        // A popup has none, so the pointer around it is on the window behind.
        k.cards = k
            .place
            .iter()
            .enumerate()
            .map(|(i, pl)| if crate::windows::is_popup(i) { [0.0; 3] } else { self.drawn[i].as_ref().map_or([chrome(pl).1; 3], |d| [d.spec.g, d.spec.g + d.spec.bottom(), d.spec.g + d.spec.top()]) })
            .collect();
        // Reread the aligned places once a second, since an align or a workspace switch changes them.
        if self.scanned_read.is_none_or(|t| now - t > Duration::from_secs(1)) {
            self.scanned_read = Some(now);
            let keys: Vec<(&str, i32)> = panels().iter().map(|p| (p.v.name.as_str(), if matches!(p.src, Source::Rdp) { p.v.screen } else { -1 })).collect();
            self.scanned = crate::config::scanned_poses(&keys);
            for (s, p) in self.scanned.iter_mut().zip(panels()) {
                if !matches!(p.src, Source::Rdp) {
                    *s = None; // windows aren't aligned
                }
            }
        }
        for (i, seq, buf) in self.painter.done.try_iter() {
            self.done[i] = Some((seq, buf)); // keep only the latest, an older one is stale anyway
        }
        let hidden = HIDDEN.load(Relaxed);
        if hidden != self.hidden {
            self.hidden = hidden;
            if hidden {
                for i in 0..self.drags.len() {
                    self.end(i, k); // there's nothing left to release on, so put it down where it is
                }
            }
        }
        for i in 0..self.drags.len() {
            let Some(p) = self.owner(i) else { continue };
            // Hidden panels' controls shouldn't catch lasers, and neither should ones that are
            // away (minimized, or hidden for theater mode). An empty window slot has none.
            let show = !hidden && p.live && !p.away && !p.bare;
            if show != self.shown[i] {
                self.shown[i] = show;
                if show {
                    crate::overlay::Live.show(p.card)
                } else {
                    crate::overlay::Live.hide(p.card)
                };
                if !p.live {
                    (self.drags[i], self.drawn[i], self.near[i], self.hover[i], self.fade[i], self.focus[i]) = (None, None, None, None, 0.0, 0);
                    (self.pending[i], self.done[i]) = (None, None);
                    self.painter.jobs.cancel(i);
                }
            }
            if !p.live {
                continue;
            }
            // Our own cursor on a panel brings its controls in too, so the mouse can find them.
            // On the Extra it brings in the Extra's card, not the card of the panel behind it.
            let ours = k.awake && if i == self.slot() { k.on_extra } else { k.active == i && !k.on_extra };
            let want = !hidden && !p.bare && (self.drags[i].is_some() || self.near[i].is_some_and(|t| now < t) || ours);
            let before = self.fade[i];
            // Don't fade in over a stub (only a stub is at Rest). The fade waits for the full
            // card the painter is drawing, otherwise it'd be over before that's back.
            let stub = self.drawn[i].as_ref().is_none_or(|d| d.spec.look == Look::Rest);
            if !(want && stub) {
                self.fade[i] = (self.fade[i] + if want { FADE_IN } else { -FADE_OUT }).clamp(0.0, 1.0);
            }
            let first = self.drawn[i].is_none();
            let visible = want || self.fade[i] > 0.0;
            let seen = visible && self.shown[i]; // not while hidden or away, since its overlay is too
            self.draw(i, &p, &self.at(i, k), visible, seen, now);
            // When another panel's in theater mode, this one goes away along with its card.
            // SteamVR's sort order alone didn't keep nearer panels under the backdrop, and a
            // faded picture shows up as a violet sheet on the Frame. It comes back when theater
            // ends, unless it's minimized (its taskbar chip, or its v), which hides it the same way.
            let dim = p.away;
            if dim != self.dimmed[i] {
                self.dimmed[i] = dim;
                // the card too, because an invisible card still catches lasers (in front of the theater panel)
                if dim {
                    self.end(i, k); // put it down where it is, there's nothing left to release on
                    crate::overlay::Live.hide(p.overlay);
                    crate::overlay::Live.hide(p.card);
                } else if !hidden {
                    crate::overlay::Live.show(p.overlay);
                    if !p.bare {
                        crate::overlay::Live.show(p.card);
                    }
                }
            }
            self.moving |= self.keeps_rate(i, before, now);
            if self.fade[i] != before || want || first || dim {
                crate::overlay::Live.alpha(p.card, if dim { 0.0 } else { self.fade[i] });
            }
        }
        // Theater mode: the room and every other panel go dark behind it, like Steam's does,
        // fading in and out over about half a second.
        let theater = crate::THEATER.load(Relaxed);
        if self.dim_gen != theme::generation() {
            self.dim_gen = theme::generation();
            paint_backdrop(self.dim);
        }
        let target = if theater != usize::MAX && !hidden { 0.88 } else { 0.0 };
        if self.dim_alpha != target {
            self.moving = true;
            self.dim_alpha = if target > self.dim_alpha { (self.dim_alpha + 0.04).min(target) } else { (self.dim_alpha - 0.06).max(target) };
            crate::overlay::Live.alpha(self.dim, self.dim_alpha);
            if self.dim_alpha > 0.0 {
                crate::overlay::Live.show(self.dim)
            } else {
                crate::overlay::Live.hide(self.dim)
            };
        }
        if theater != self.theater {
            self.theater = theater;
            self.order.clear(); // sort again now so the theater panel goes on top
            self.painted = None;
        }
        self.paint_order(k);
        let fronts: Vec<crate::back::Front> = (0..self.drags.len())
            .filter_map(|i| {
                // not owner(), since its tag (a lock and a clone) isn't needed here
                let (overlay, ok) = match panels().get(i) {
                    Some(p) => (p.overlay, p.live() && !p.away()),
                    None => self.extra.as_ref().filter(|_| i == self.slot()).map(|x| (x.win, x.shown))?,
                };
                Some(crate::back::Front { i, overlay, pl: self.at(i, k), ok: ok && !hidden && !self.game, held: self.drags[i].is_some() })
            })
            .collect();
        self.backs.tick(&fronts, &crate::stage::Live.head());
    }

    /// SteamVR doesn't depth-test overlays against each other, it just paints them in sort
    /// order. So panels get painted back to front, each as a group (its card, then its picture,
    /// then its bar), and a nearer panel and its frame cover a farther one. Which one's nearer is
    /// decided where they overlap in view (see `in_front`), not by their centres, because a wide
    /// curved panel's wing can be in front of a panel whose centre is nearer. This runs a few
    /// times a second, and the sort orders only change when the order does. The label and
    /// cursor stay on top.
    fn paint_order(&mut self, k: &Kvm) {
        // (by time, not ticks, because the main loop's rate changes, main.rs Pace)
        if self.painted.is_some_and(|t| t.elapsed() < Duration::from_millis(230)) {
            return;
        }
        self.painted = Some(Instant::now());
        let eye = crate::stage::Live.head();
        let n = panels().len();
        // once per panel, not per pair, since chrome() asks SteamVR where the head is
        let margin: Vec<f64> = (0..n).map(|i| chrome(&k.place[i]).1).collect();
        let live = |i: usize| panels()[i].live();
        // front[a][b]: a covers b where they overlap
        let front: Vec<Vec<bool>> = (0..n).map(|a| (0..n).map(|b| a != b && live(a) && live(b) && in_front(&k.place[a], margin[a], &k.place[b], margin[b], &eye)).collect()).collect();
        // Back to front: keep taking a panel that covers none of the rest. Ties and cycles
        // are broken by distance.
        let dist = |i: usize| {
            let c = k.place[i].c;
            norm(&[c[0] - eye[0], c[1] - eye[1], c[2] - eye[2]])
        };
        let mut left: Vec<usize> = (0..n).filter(|&i| live(i)).collect();
        left.sort_by(|&a, &b| dist(b).total_cmp(&dist(a)));
        let mut order = Vec::new();
        while !left.is_empty() {
            let pick = left.iter().position(|&a| left.iter().all(|&b| !front[a][b])).unwrap_or(0);
            order.push(left.remove(pick));
        }
        // In theater mode its panel goes last with its menus over it, the backdrop just under it,
        // and everything else under that.
        let theater = crate::THEATER.load(Relaxed);
        let (mut top, mut order): (Vec<usize>, Vec<usize>) = order.into_iter().partition(|&i| theater != usize::MAX && crate::windows::root(i) == theater);
        let under = order.len(); // the theater panel's rank
        order.append(&mut top);
        if order == self.order {
            return;
        }
        if theater != usize::MAX {
            crate::overlay::Live.order(self.dim, 10 + under as u32 * 4 - 1);
        }
        for (rank, &i) in order.iter().enumerate() {
            let (p, base) = (&panels()[i], 10 + rank as u32 * 4);
            crate::overlay::Live.order(p.card, base);
            crate::overlay::Live.order(p.overlay, base + 1);
        }
        self.backs.resort();
        self.order = order;
    }

    /// Places, sizes and draws panel i's card (with its bar and tag) for where it is and how it
    /// should look. When nobody can see it (faded out, hidden or away), it's only a stub of its
    /// shape (`stub`).
    fn draw(&mut self, i: usize, p: &Owner, pl: &Placement, visible: bool, seen: bool, now: Instant) {
        let (bar_w, g) = chrome(pl);
        let drag = self.drags[i].as_ref().map(|d| &d.mode);
        // It stays Lit until it's faded out (the glow fades with it), and goes to Rest only once it's invisible.
        let look = if drag.is_some() {
            Look::Carry
        } else if visible {
            Look::Lit
        } else {
            Look::Rest
        };
        let held = match drag {
            Some(Mode::Resize { sx, sy, .. }) => CORNER_SIGN.iter().position(|&c| c == (*sx, *sy)),
            Some(Mode::Stretch { .. }) => Some(BOTTOM_RIGHT),
            _ => None,
        };
        let hovered = match self.hover[i] {
            Some(Part::Corner(c)) => Some(c),
            _ => None,
        };
        let grip = held.or(hovered);
        let bar_look = match (drag, self.hover[i]) {
            (Some(Mode::Move { .. }), _) => Look::Carry,
            (_, Some(Part::Bar)) => Look::Lit,
            _ => Look::Rest,
        };
        let knob_look = match (drag, self.hover[i]) {
            (Some(Mode::Curve { .. }), _) => Look::Carry,
            (_, Some(Part::Knob)) => Look::Lit,
            _ => Look::Rest,
        };
        let window = p.window;
        let zoom_look = window.then_some(match (drag, self.hover[i]) {
            (Some(Mode::Zoom { .. }), _) => Look::Carry,
            (_, Some(Part::Zoom)) => Look::Lit,
            _ => Look::Rest,
        });
        let ctl_look = (p.ctls > 0).then(|| std::array::from_fn(|c| if self.hover[i] == Some(Part::Ctl(c)) { Look::Lit } else { Look::Rest }));
        let snap = self.snap_glyph(i, pl).map(|g| (if self.hover[i] == Some(Part::Snap) { Look::Lit } else { Look::Rest }, g));
        // shown past FACE_TURN and hidden again only under 2/3 of it, so head sway doesn't make it blink
        let shown = self.drawn[i].as_ref().is_some_and(|d| d.spec.face.is_some());
        let face = (turn(&pl.pose(), &facing(pl, &crate::stage::Live.head())) > if shown { FACE_TURN * 2.0 / 3.0 } else { FACE_TURN }).then_some(if self.hover[i] == Some(Part::Face) {
            Look::Lit
        } else {
            Look::Rest
        });
        let keys = p.keys.then_some(if self.hover[i] == Some(Part::Keys) { Look::Lit } else { Look::Rest });
        let mm = |x: f64| (x * 1000.0).round() as i64;
        let dims = [mm(pl.width), mm(pl.height), mm(g)];
        let (tag_n, tag) = p.tag.clone();
        let drawn_in = theme::generation();
        // A full draw came back from the painter. Show it if it answers the latest request (a
        // stale one gets dropped), repaint any grip or hover since then into it below, then do
        // one upload.
        let mut upload = false;
        let mut was = None; // what was shown before, so we can keep it if SteamVR refuses the new one
        if let Some((seq, buf)) = self.done[i].take()
            && answers(&self.pending[i], seq)
        {
            let d = self.pending[i].take().map(|p| p.1);
            was = Some((std::mem::replace(&mut self.drawn[i], d), std::mem::replace(&mut self.cards[i], buf)));
            upload = true;
        }
        // Draw the card again for a new look, a new tag, or a new size. A new size means 2% of
        // the panel, or an eighth of the frame (at least 3 mm; the frame follows the head's
        // distance), compared to the size it was drawn (or last asked) for.
        // While resizing, it redraws at most ~8 times a second, and never while a draw is still
        // out. A newer ask would make that one stale, and with the size changing every frame
        // none would ever land, so the card stretches a little in between.
        // It doesn't redraw while it's unseen (it gets drawn when it's next wanted), or for
        // fading out to Rest, since nobody sees that and the next Lit draws again.
        // A theme switch redraws only while it's seen, and only if what the card paints with
        // changed (a panel-only switch doesn't).
        // Unseen, a first draw or a new tag is a stub at Rest, and the first look anyone sees
        // draws it in full. Before this, a window opening drew two full Rest cards nobody saw.
        // Full draws are the painter's job, and the card shows what it has until one comes back.
        // A first draw that's seen right away is a stub until then too.
        let asked = self.pending[i].is_some();
        let again = match self.pending[i].as_mut().map(|p| &mut p.1).or(self.drawn[i].as_mut()) {
            None => true,
            Some(d) => {
                let old = d.dims;
                let resized = (0..2).any(|n| (dims[n] - old[n]).abs() * 50 > dims[n].abs()) || (dims[2] - old[2]).abs() > (dims[2] / 8).max(3);
                let resize_now = resized && seen && !asked && (now - d.card_at > Duration::from_millis(120) || drag.is_none());
                let mut repaint = false;
                if drawn_in != d.theme && seen {
                    repaint = Paint::new(&theme::get(), p.accent) != d.spec.paint;
                    d.theme = drawn_in; // if it's unchanged, don't check again every frame
                }
                resize_now || (seen && look != d.spec.look && look != Look::Rest) || tag_n != d.tag || repaint
            }
        };
        if again {
            let (tab, tag) = match tag {
                Some(t) => {
                    let (iw, u, v, tab) = legend(pl.width, pl.height, g, t.0 as f64 / t.1 as f64, p.ctls);
                    (Some(tab), Some((t, iw, u, v)))
                }
                None => (None, None),
            };
            let paint = Paint::new(&theme::get(), p.accent);
            let mut spec = CardSpec {
                w: pl.width,
                h: pl.height,
                g,
                tab,
                tag,
                bar: (bar_w, bar_look),
                knob: knob_look,
                zoom: zoom_look,
                snap,
                face,
                keys,
                ctl: ctl_look,
                ctls: p.ctls,
                size: (0, 0),
                paint,
                look,
                grip,
            };
            spec.size = card_size(pl.width, pl.height + spec.top() + spec.bottom(), g);
            let card = |spec| Drawn { spec, dims, card_at: now, placed: None, tag: tag_n, theme: drawn_in };
            if self.drawn[i].is_none() || !seen {
                // a stub right now (it's cheap), replacing any full draw still out
                let mut stub = spec.clone();
                let buf = stub.stub();
                (self.pending[i], self.done[i]) = (None, None);
                self.painter.jobs.cancel(i);
                let shown = (std::mem::replace(&mut self.drawn[i], Some(card(stub))), std::mem::replace(&mut self.cards[i], buf));
                was = was.or(Some(shown));
                upload = true;
            }
            if seen {
                let seq = self.painter.ask(i, p.name, spec.clone());
                self.pending[i] = Some((seq, card(spec)));
            }
        }
        // A grip or the bar's look changed, so repaint just those bits of what's shown. A full
        // draw that's still out picks them up when it's back (above). Skip stubs, they stay
        // transparent.
        if let Some(d) = self.drawn[i].as_mut().filter(|d| d.spec.look != Look::Rest) {
            let mut rects = Vec::new();
            if grip != d.spec.grip {
                rects.extend([d.spec.grip, grip].into_iter().flatten().map(|c| d.spec.corner_rect(c)));
            }
            if bar_look != d.spec.bar.1 || knob_look != d.spec.knob || zoom_look != d.spec.zoom || snap != d.spec.snap || face != d.spec.face || keys != d.spec.keys {
                rects.push(d.spec.bar_rect());
            }
            if ctl_look != d.spec.ctl {
                d.spec.ctl = ctl_look;
                rects.push(d.spec.ctl_rect());
            }
            if !rects.is_empty() {
                (d.spec.grip, d.spec.bar.1, d.spec.knob, d.spec.zoom, d.spec.snap, d.spec.face, d.spec.keys) = (grip, bar_look, knob_look, zoom_look, snap, face, keys);
                for r in rects {
                    d.spec.repaint(&mut self.cards[i], r);
                }
                upload = true;
            }
        }
        // A panel curved top to bottom is turned a quarter round for SteamVR (kvm.rs set_place),
        // so its card goes up turned too and bends with it.
        if self.turned[i] != pl.vert && self.drawn[i].is_some() {
            upload = true;
            if let Some(d) = self.drawn[i].as_mut() {
                d.placed = None; // place it again, turned or not
            }
        }
        if upload && let Some(d) = self.drawn[i].as_ref() {
            // a new texture's size may differ, so it gets placed again (placed is None)
            // ponytail: the whole card uploads on the main loop (Prefs' is ~5 MB, 6-15 ms), same
            // as ui::Painter's windows (it only moves the draw off). Getting it off the loop needs
            // its own thread owning the card's SetOverlayRaw, since OpenVR doesn't promise its
            // overlay calls are thread-safe, or a GPU texture per card patched by rect and
            // SetOverlayTexture.
            let (w, h) = d.spec.size;
            let ok = if pl.vert {
                // ponytail: the whole card gets rotated on the CPU every upload (~1.5 Mpx); do it patch by patch if that ever shows up
                let mut t = vec![0u8; self.cards[i].len()];
                unsafe { crate::gpu::copy_rect(self.cards[i].as_ptr(), w * 4, t.as_mut_ptr(), h * 4, w, h, true) };
                set_raw(p.card, &t, h, w)
            } else {
                set_raw(p.card, &self.cards[i], w, h)
            };
            if ok {
                self.turned[i] = pl.vert;
            } else if let Some((d, buf)) = was {
                (self.drawn[i], self.cards[i]) = (d, buf); // SteamVR's still showing that one
            }
        }
        let Some(d) = self.drawn[i].as_mut() else { return };
        // Follow the panel, but only when it moved or changed size. The card's sized for the
        // frame it was drawn with, so it fits the picture exactly between redraws too.
        let placed = Some((pl.matrix(), mm(pl.width), mm(pl.height), mm(pl.curve)));
        if d.placed != placed {
            d.placed = placed;
            apply(&mut Live, p.card, &card_place(&pl, &d.spec));
        }
    }
}

/// Where a panel's card goes and how it's shaped, for panel `pl` and the card drawn for it:
/// 2 mm behind the picture, as wide as the frame (and as high), bent with the picture, its
/// mouse events counted in metres.
fn card_place(pl: &Placement, s: &CardSpec) -> Place {
    let (top, bottom) = (s.top(), s.bottom()); // the tab's room on top, the bar's below
    let (fw, fh) = (pl.width + 2.0 * s.g, pl.height + 2.0 * s.g + top + bottom);
    let (tw, th) = (s.size.0 as f64, s.size.1 as f64);
    let at = pl.on_surface(0.0, (top - bottom) / 2.0, -0.002); // 2 mm behind the picture
    // turned (its panel curves top to bottom): x' is up and y' is left, same as the picture's overlay
    let (ow, oh, at) = if pl.vert { (fh, fw, [0, 1, 2].map(|r| [at[r][1], -at[r][0], at[r][2], at[r][3]])) } else { (fw, fh, at) };
    let (tw, th) = if pl.vert { (th, tw) } else { (tw, th) };
    // the texel aspect makes the card exactly oh high; the mouse scale makes events metres
    Place::new(At::Room(at), ow).texel((ow * th / (oh * tw)) as f32).curve(pl.curve).mouse_scale([ow as f32, oh as f32])
}

/// The angle in degrees between two poses' rotations.
fn turn(now: &Pose, at: &Pose) -> f64 {
    let (a, b) = (panel_matrix(now), panel_matrix(at));
    let trace: f64 = (0..3).map(|r| (0..3).map(|c| a[c][r] as f64 * b[c][r] as f64).sum::<f64>()).sum(); // trace of a's rotation⁻¹ · b's
    ((trace - 1.0) / 2.0).clamp(-1.0, 1.0).acos().to_degrees()
}

/// pl turned in place to face the eye. It keeps its centre, size, curve and vert, and its
/// front (the normal at its middle) points at the eye, upright (roll 0).
fn facing(pl: &Placement, eye: &V3) -> Pose {
    let (yaw, pitch) = angles(&[0, 1, 2].map(|r| pl.c[r] - eye[r])); // the direction you'd look to see it
    Pose { yaw, pitch, roll: 0.0, ..pl.pose() }
}

/// Is a panel at `now` off its aligned place `at`? That means moved, turned, resized or bent
/// past the knobs (SNAP_MOVE, SNAP_TURN), or curved the other way.
fn moved(now: &Pose, at: &Pose) -> bool {
    let turn = turn(now, at);
    let shift = (0..3).map(|r| (now.centre[r] - at.centre[r]).powi(2)).sum::<f64>().sqrt();
    shift > SNAP_MOVE || turn > SNAP_TURN || (now.width - at.width).abs() > SNAP_MOVE || now.vert != at.vert || (now.curve - at.curve).abs() > SNAP_MOVE
}

/// Does panel `a` (with its card's margin) cover panel `b` as seen from the eye? Sight lines
/// through points on b (card included) that also pass through a vote for whichever panel they
/// hit first, and a covers b if more hit a first. If they don't overlap in view, it's false.
fn in_front(a: &Placement, ga: f64, b: &Placement, gb: f64, eye: &[f64; 3]) -> bool {
    let (mut a_first, mut b_first) = (0, 0);
    const N: usize = 9;
    for i in 0..N {
        for j in 0..N {
            let u = (i as f64 / (N - 1) as f64 - 0.5) * (b.width + 2.0 * gb);
            let v = (j as f64 / (N - 1) as f64 - 0.5) * (b.height + 2.0 * gb);
            let m = b.on_surface(u, v, 0.0);
            let q = [m[0][3] as f64, m[1][3] as f64, m[2][3] as f64];
            let to = [q[0] - eye[0], q[1] - eye[1], q[2] - eye[2]];
            let d = norm(&to);
            if d < 1e-6 {
                continue;
            }
            let dir = to.map(|x| x / d);
            let Some((t, hu, hv)) = a.hit(eye, &dir) else { continue };
            if !a.covers(hu, hv, ga) {
                continue; // this sight line misses a
            }
            if t < d { a_first += 1 } else { b_first += 1 }
        }
    }
    a_first > b_first
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_corner_resizes_about_the_centre() {
        let (w, a) = (1.6, 0.5625);
        for (sx, sy) in CORNER_SIGN {
            // The corner left where it is keeps the same width.
            assert!((width_for(sx, sy, sx * w / 2.0, sy * a * w / 2.0, a) - w).abs() < 1e-9);
            // Dragging it 10% further out along the diagonal makes it 10% wider.
            assert!((width_for(sx, sy, sx * w * 0.55, sy * a * w * 0.55, a) - w * 1.1).abs() < 1e-9);
        }
    }

    #[test]
    fn the_bottom_right_corner_scales_about_the_centre() {
        use crate::geometry::{Pose, panel_matrix};
        let at = |m: Mat| [m[0][3] as f64, m[1][3] as f64, m[2][3] as f64];
        let near = |a: [f64; 3], b: [f64; 3]| norm(&[a[0] - b[0], a[1] - b[1], a[2] - b[2]]) < 1e-5;
        let pose = Pose { centre: [0.3, 1.5, -1.4], yaw: 25.0, pitch: 6.0, roll: 2.0, width: 1.2, curve: 0.0, vert: false };
        for curve in [0.0, 1.8] {
            let pl = Placement::from_matrix(&panel_matrix(&pose), 1.2, 0.5625, curve);
            let big = (MAX_WIDTH, MAX_WIDTH);
            // A window takes any shape: the corner lands where the laser put it, and the centre stays.
            let (cu, cv) = (0.9, -0.1); // 1.8 wide, 0.2 high
            let (m, w, h, c) = stretched(&pl, cu, cv, None, big);
            assert!((w - 1.8).abs() < 1e-9 && (h - 0.2).abs() < 1e-9, "curve {curve}: {w} x {h}");
            assert!(near(at(m), pl.c), "curve {curve}: the centre moved");
            let np = Placement::from_matrix(&m, w, h / w, c);
            assert!(near(at(np.on_surface(w / 2.0, -h / 2.0, 0.0)), at(pl.on_surface(cu, cv, 0.0))), "curve {curve}: the corner isn't at the laser");
            // A remote screen keeps its shape, about the same centre.
            let (m, w, h, _) = stretched(&pl, cu, cv, Some(0.5625), big);
            assert!((h / w - 0.5625).abs() < 1e-9 && w > 1.2 && near(at(m), pl.c), "curve {curve}: {w} x {h}");
            // Left where it is, nothing changes.
            let (m, w, h, _) = stretched(&pl, 0.6, -0.3375, Some(0.5625), big);
            assert!((w - 1.2).abs() < 1e-9 && (h - 0.675).abs() < 1e-9 && near(at(m), pl.c));
            // Dragged past the centre, it's the smallest panel, still where it was.
            let (m, w, h, _) = stretched(&pl, -1.0, 1.0, None, big);
            assert_eq!((w, h), (MIN_WIDTH, MIN_WIDTH));
            assert!(near(at(m), pl.c));
            // A window can't get bigger than the output, so the corner stops there.
            let (_, w, h, _) = stretched(&pl, 3.0, -2.0, None, (1.83, 1.03));
            assert_eq!((w, h), (1.83, 1.03));
        }
        // Widened past a half circle, the curve grows (a new cylinder).
        let pl = Placement::from_matrix(&panel_matrix(&Pose { width: 5.6, curve: 1.8, ..pose }), 5.6, 0.5625, 1.8);
        let (_, w, _, c) = stretched(&pl, 3.2, -1.575, None, (MAX_WIDTH, MAX_WIDTH));
        assert!((w - 6.0).abs() < 1e-9 && c > 1.8, "{w} m, curve {c}");
    }

    #[test]
    fn a_curved_wing_covers_a_panel_whose_centre_is_nearer() {
        use crate::geometry::{Pose, panel_matrix};
        // My layout on 2026-10-01: desk-wide is 4.29 m on a 1.915 m radius, and
        // desk-portrait sits off to its right, behind its wing, but with its centre nearer the eye.
        let wide = Pose { centre: [0.2677, 1.8979, -2.3907], yaw: -11.0, pitch: 7.456, roll: 0.0, width: 4.2898, curve: 1.915, vert: false };
        let portrait = Pose { centre: [2.0466, 1.7031, -0.8611], yaw: -73.987, pitch: 1.611, roll: 0.0, width: 0.9, curve: 0.0, vert: false };
        let w = Placement::from_matrix(&panel_matrix(&wide), wide.width, 1.2065 / 4.2898, wide.curve);
        let p = Placement::from_matrix(&panel_matrix(&portrait), portrait.width, 1.6 / 0.9, 0.0);
        let eye = [0.0, 1.6, 0.0];
        assert!(norm(&[p.c[0], p.c[1] - 1.6, p.c[2]]) < norm(&[w.c[0], w.c[1] - 1.6, w.c[2]]));
        assert!(in_front(&w, 0.05, &p, 0.05, &eye), "the wing should cover the portrait");
        assert!(!in_front(&p, 0.05, &w, 0.05, &eye));
    }

    #[test]
    fn a_point_grabbed_in_a_devices_frame_comes_back_where_it_was() {
        // a point grabbed in a device's frame comes back where it was
        let (c, sn) = (0.6f32.cos(), 0.6f32.sin());
        let d: Mat = [[c, 0.0, sn, 0.3], [0.0, 1.0, 0.0, 1.2], [-sn, 0.0, c, -0.5]];
        let p = [1.0, 1.5, -2.0];
        let l = to_device(&d, &p);
        let back = [0, 1, 2].map(|r| d[r][0] as f64 * l[0] + d[r][1] as f64 * l[1] + d[r][2] as f64 * l[2] + d[r][3] as f64);
        assert!((0..3).all(|r| (back[r] - p[r]).abs() < 1e-5), "{back:?}");
    }

    #[test]
    fn a_hovered_part_holds_past_its_edge() {
        let img = Arc::new((80, 12, [200u8, 220, 255, 255].repeat(80 * 12)));
        let (w, h, g) = (1.19, 0.34, 0.03);
        let spec = spec_for(w, h, g, 0.1, Look::Lit, &img, &Theme::default(), REMOTE);
        let (bv, bh) = spec.bar_box();
        let held = |was, u, v| held_part(&spec, w, h, false, was, u, v);
        assert_eq!(held(None, 0.0, bv), Some(Part::Bar));
        let off = bv - bh / 4.0 - 0.1 * g; // just under the bar
        assert_eq!(held(Some(Part::Bar), 0.0, off), Some(Part::Bar), "a few mm off it: still on it");
        assert_eq!(held(None, 0.0, off), Some(Part::Edge), "coming from elsewhere: the frame");
        assert_eq!(held(Some(Part::Bar), 0.0, off - g), Some(Part::Edge), "well off it");
        assert_eq!(held(Some(Part::Edge), 0.0, bv), Some(Part::Bar), "onto another part: that one");
        let corner = held(None, w / 2.0 + 0.5 * g, -h / 2.0 - 0.5 * g);
        assert_eq!(corner, Some(Part::Corner(3)));
        assert_eq!(held(corner, w / 2.0 - 0.1 * g, -h / 2.0 - 0.5 * g), corner, "a grip doesn't flicker along its edge");
        assert_eq!(held(None, w / 2.0 - 0.1 * g, -h / 2.0 - 0.5 * g), Some(Part::Edge));
        // the Extra's dead zone around its buttons keeps whatever it was on, or nothing
        let (us, cv, _) = controls(w, h, g, CTLS);
        let close = held_part(&spec, w, h, true, None, us[CTLS - 1], cv);
        assert_eq!(close, Some(Part::Ctl(CTLS - 1)));
        let dead = (0.0, h / 2.0 + 0.3 * g);
        assert_eq!(held_part(&spec, w, h, true, close, dead.0, dead.1), close);
        assert_eq!(held_part(&spec, w, h, true, None, dead.0, dead.1), None);
        assert_eq!(held_part(&spec, w, h, false, None, dead.0, dead.1), Some(Part::Edge), "a panel's: its frame");
    }

    /// Only a move says what a card's laser is over: an Enter keeps the hover as it was, since
    /// its x and y aren't a position, and a leave clears it.
    #[test]
    fn a_cards_hover_comes_from_a_move_not_an_enter() {
        use crate::events::PointerKind as P;
        assert_eq!(hovered(P::Enter, Some(Part::Edge), None), None, "an Enter's x and y aren't where the laser is");
        assert_eq!(hovered(P::Enter, Some(Part::Edge), Some(Part::Bar)), Some(Part::Bar));
        assert_eq!(hovered(P::Move, Some(Part::Edge), None), Some(Part::Edge));
        assert_eq!(hovered(P::Move, None, Some(Part::Bar)), None, "a move off every part");
        assert_eq!(hovered(P::Leave, Some(Part::Edge), Some(Part::Bar)), None);
    }

    #[test]
    fn card_parts() {
        let (w, h) = (1.6, 0.9);
        assert_eq!(part_at(0.0, 0.0, w, h), None);
        assert_eq!(part_at(0.81, 0.0, w, h), Some(Part::Edge));
        assert_eq!(part_at(-0.81, 0.0, w, h), Some(Part::Edge));
        assert_eq!(part_at(0.0, -0.46, w, h), Some(Part::Edge));
        assert_eq!(part_at(-0.81, 0.46, w, h), Some(Part::Corner(0)));
        assert_eq!(part_at(0.81, 0.46, w, h), Some(Part::Corner(1)));
        assert_eq!(part_at(-0.81, -0.46, w, h), Some(Part::Corner(2)));
        assert_eq!(part_at(0.81, -0.46, w, h), Some(Part::Corner(3)));
    }

    /// A card for a w × h panel with frame g and bar bw, with a tag image `img`, in a theme.
    fn spec_for(w: f64, h: f64, g: f64, bw: f64, look: Look, img: &Arc<TagImg>, th: &Theme, accent: Rgb) -> CardSpec {
        let (iw, u, v, tab) = legend(w, h, g, img.0 as f64 / img.1 as f64, CTLS);
        let mut s = CardSpec {
            w,
            h,
            g,
            tab: Some(tab),
            tag: Some((img.clone(), iw, u, v)),
            bar: (bw, Look::Rest),
            knob: Look::Rest,
            zoom: Some(Look::Rest),
            snap: None,
            face: None,
            keys: None,
            ctl: Some([Look::Rest; CTLS]),
            ctls: CTLS,
            size: (0, 0),
            paint: Paint::new(th, accent),
            look,
            grip: None,
        };
        s.size = card_size(w, h + s.top() + s.bottom(), g);
        s
    }

    #[test]
    fn face_me_turns_the_panel_in_place_to_the_eye() {
        let eye = [0.3, 1.6, 0.1];
        for (curve, vert) in [(0.0, false), (1.2, false), (1.2, true)] {
            let at = Pose { centre: [-0.8, 1.0, -1.1], yaw: 40.0, pitch: 15.0, roll: 9.0, width: 1.0, curve, vert };
            let pl = Placement { vert, ..Placement::from_matrix(&panel_matrix(&at), at.width, 0.56, curve) };
            let f = facing(&pl, &eye);
            assert!(turn(&pl.pose(), &f) > FACE_TURN, "turned away: the button shows");
            let m = Placement { vert, ..Placement::from_matrix(&panel_matrix(&f), f.width, 0.56, f.curve) };
            let to = [0, 1, 2].map(|r| eye[r] - m.c[r]);
            assert!(dot(&m.z, &to) / norm(&to) > 1.0 - 1e-6, "its normal points at the eye ({curve}, {vert})");
            assert!((0..3).all(|r| (m.c[r] - pl.c[r]).abs() < 1e-6), "centre kept");
            assert!(m.x[1].abs() < 1e-6 && f.roll == 0.0, "upright");
            assert_eq!((f.width, f.curve, f.vert), (at.width, at.curve, at.vert));
            assert!(turn(&m.pose(), &facing(&m, &eye)) < FACE_TURN, "facing: no button");
        }
    }

    thread_local! {
        /// How many times save() got past its docked check on this test's thread.
        pub static SAVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn a_push_speeds_up_while_it_goes_on_and_starts_over_after_a_pause_or_a_turn() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let (mut s, held, rate) = streak(None, t0, true, 1.0);
        assert_eq!((held, rate), (0.0, 0.0), "the first notch has no time behind it");
        assert_eq!(accel(held, rate), 1.0, "the first notch: the plain step");
        assert_eq!(accel(0.0, PUSH_RATE * 10.0), 1.0, "however quick, no time held is no speed-up");
        assert!(accel(0.016, PUSH_RATE * 10.0) < 1.05, "one frame held, however quick: about the plain step");
        let (mut held, mut rate) = (0.0, 0.0);
        for n in 1..=8 {
            (s, held, rate) = streak(Some(s), ms(n * 200), true, 1.0); // five notches a second
        }
        assert!(held >= PUSH_ACCEL.0 && accel(held, rate) == PUSH_ACCEL.1, "1.6 s of quick notches: full speed ({rate}/s)");
        assert!(accel(0.5, PUSH_RATE) > 1.0 && accel(0.5, PUSH_RATE) < accel(1.0, PUSH_RATE), "it ramps");
        assert_eq!(streak(Some(s), ms(1600 + 400), true, 1.0).1, 0.0, "a pause starts over");
        assert_eq!(streak(Some(s), ms(1700), false, 1.0).1, 0.0, "so does a pull after a push");
    }

    #[test]
    fn a_light_steady_push_stays_slow_and_a_quick_fractional_one_ramps() {
        let t0 = Instant::now();
        let run = |step: f64| {
            let (mut s, mut held, mut rate) = streak(None, t0, true, step);
            for n in 1..=125u64 {
                (s, held, rate) = streak(Some(s), t0 + Duration::from_millis(n * 16), true, step); // every frame for 2 s
            }
            accel(held, rate)
        };
        assert!(run(0.02) < 2.0, "a light push, 1.25 notches a second: {}", run(0.02));
        assert_eq!(run(0.1), PUSH_ACCEL.1, "0.1 a frame is 6 notches a second, a quick push: full speed");
    }

    #[test]
    fn keyboard_button_is_hit_right_of_zoom_and_repainted_with_the_bar() {
        let img = Arc::new((80, 12, [200u8, 220, 255, 255].repeat(80 * 12)));
        let mut spec = spec_for(1.19, 0.34, 0.03, 0.1, Look::Lit, &img, &Theme::default(), REMOTE);
        let (ku, kv, r) = spec.keys_at();
        assert!(ku > spec.zoom_at().0 && !spec.on_keys(ku, kv), "right of zoom; none drawn, none hit");
        spec.keys = Some(Look::Rest);
        assert_eq!(held_part(&spec, spec.w, spec.h, false, None, ku, kv), Some(Part::Keys));
        let (zu, zv, _) = spec.zoom_at();
        assert_eq!(held_part(&spec, spec.w, spec.h, false, None, zu, zv), Some(Part::Zoom), "zoom keeps its own");
        let (_, x1, _, _) = spec.bar_rect();
        let (sx, _) = spec.scale();
        assert!(x1 as f64 >= (ku + 1.3 * r + spec.w / 2.0 + spec.g) * sx, "its repaint covers it");
        spec.zoom = None; // a remote screen: same place, so the button doesn't move between panels
        assert_eq!(spec.keys_at().0, ku);
    }

    #[test]
    fn snap_button_shows_only_off_the_aligned_place_and_is_hit_left_of_the_bar() {
        let at = Pose { centre: [0.2, 1.1, -0.9], yaw: 12.0, pitch: -5.0, roll: 0.0, width: 1.19, curve: 1.0, vert: false };
        let pl = Placement::from_matrix(&panel_matrix(&at), at.width, 0.28, at.curve);
        assert!(!moved(&pl.pose(), &at), "just aligned: no button");
        let near = |f: &dyn Fn(&mut Pose)| {
            let mut p = at;
            f(&mut p);
            moved(&p, &at)
        };
        assert!(!near(&|p| p.centre[2] += 0.005) && near(&|p| p.centre[2] += 0.02), "1 cm");
        assert!(!near(&|p| p.yaw += 0.3) && near(&|p| p.yaw += 1.0), "0.5 degrees");
        assert!(near(&|p| p.curve = 0.0) && near(&|p| p.vert = true) && near(&|p| p.width = 1.3));
        let img = Arc::new((80, 12, [200u8, 220, 255, 255].repeat(80 * 12)));
        let mut spec = spec_for(1.19, 0.34, 0.03, 0.1, Look::Lit, &img, &Theme::default(), REMOTE);
        let (su, sv, _) = spec.snap_at();
        assert!(su < -spec.bar.0 / 2.0 && !spec.on_snap(su, sv), "left of the bar; none drawn, none hit");
        spec.snap = Some((Look::Rest, Glyph::Snap));
        assert!(spec.on_snap(su, sv) && !spec.on_bar(su, sv) && !spec.on_knob(su, sv));
        let (x0, x1, _, _) = spec.bar_rect();
        let (sx, _) = spec.scale();
        assert!((x0 as f64) < (su - 1.3 * spec.knob_at().2 + spec.w / 2.0 + spec.g) * sx && x1 > x0, "its repaint covers it");
    }

    /// Breeze Light's tokens (BreezeLight.colors), for a light card.
    fn light() -> Theme {
        let t = Tokens {
            frame: [222.0, 224.0, 226.0],
            surface: [239.0, 240.0, 241.0],
            raised: [252.0; 3],
            text: [35.0, 38.0, 41.0],
            dim: [112.0, 125.0, 138.0],
            wtext: [35.0, 38.0, 41.0],
            wdim: [112.0, 125.0, 138.0],
            border: mix([222.0, 224.0, 226.0], [35.0, 38.0, 41.0], 0.25),
            dark: false,
        };
        Theme { win: t, shell: t, radius: 5.0, alert: theme::MAGENTA, accent: theme::VIOLET }
    }

    #[test]
    fn card_textures_fit_and_stay_crisp() {
        let img = Arc::new((80, 12, [200u8, 220, 255, 255].repeat(80 * 12)));
        // desk-wide, desk-portrait, the laptop and a small one; the last one's bar is wider than its frame holds
        for ((w, h, g, bw), scheme) in
            [(3.2, 0.9, 0.05, 0.25), (0.9, 1.6, 0.035, 0.15), (1.2, 0.675, 0.04, 0.17), (0.2, 0.11, 0.02, 0.1)].into_iter().zip([Theme::default(), light(), light(), Theme::default()])
        {
            let (tw, th) = card_size(w, h, g);
            assert!(tw * th <= 1_500_000, "{tw}x{th}");
            assert!(g * tw as f64 / (w + 2.0 * g) >= 14.0, "frame only {} px", g * tw as f64 / (w + 2.0 * g));
            assert!(tw <= 1920 && th <= 1920, "{tw}x{th}");
            let mut spec = spec_for(w, h, g, bw, Look::Lit, &img, &scheme, REMOTE);
            let (tw, th) = spec.size;
            let mut buf = spec.texture();
            assert_eq!(buf.len(), tw * th * 4);
            // The bar and tag are drawn in, so the pill's middle and the tag's are mostly opaque.
            let px = |buf: &[u8], u: f64, v: f64| {
                let (x0, _, y0, _) = spec.rect(u, u, v, v);
                buf[((y0 + 1) * tw + x0 + 1) * 4 + 3]
            };
            assert!(px(&buf, 0.0, spec.bar_box().0) > 100, "no bar");
            let t = spec.tag.as_ref().map(|t| (t.2, t.3)).unwrap();
            assert!(px(&buf, t.0, t.1) > 100, "no tag");
            assert!(spec.on_bar(0.0, spec.bar_box().0) && !spec.on_bar(0.0, 0.0));
            let (ku, kv, _) = spec.knob_at();
            assert!(spec.on_knob(ku, kv) && !spec.on_bar(ku + spec.bar.0 * 0.05, kv), "the knob is beside the bar");
            assert!(ku + 2.0 * spec.knob_at().2 < w / 2.0 + g, "the knob fits on the card");
            let (us, cv, (u0, _, _)) = controls(w, h, g, CTLS);
            assert_eq!(us.map(|u| spec.on_ctl(u, cv)), [Some(0), Some(1), Some(2)]);
            assert_eq!(CTL, [Ctl::Minimize, Ctl::Theater, Ctl::Close]); // v ^ x
            let tab_end = spec.tab.unwrap().1;
            assert!(tab_end < u0 || w < 0.5, "the tag's tab stops before the controls' ({tab_end} vs {u0})");
            let (zu, zv, zr) = spec.zoom_at();
            assert!(spec.on_zoom(zu, zv) && !spec.on_knob(zu, zv), "the zoom button is its own");
            assert!(zu + 2.0 * zr < w / 2.0 + g, "the zoom button fits on the card");
            // Patching a corner's grip or the bar's look in place has to give exactly the same
            // texture as drawing the whole thing with it.
            (spec.grip, spec.bar.1, spec.knob, spec.zoom, spec.ctl) = (Some(1), Look::Carry, Look::Lit, Some(Look::Carry), Some([Look::Lit, Look::Rest, Look::Carry]));
            spec.repaint(&mut buf, spec.corner_rect(1));
            spec.repaint(&mut buf, spec.ctl_rect());
            spec.repaint(&mut buf, spec.bar_rect());
            assert!(buf == spec.texture(), "patch differs");
            // Between the picture and its outline, the frame is opaque and in the scheme's titlebar colour.
            let (x, _, y, _) = spec.rect(0.0, 0.0, -h / 2.0 - 0.15 * g, -h / 2.0 - 0.15 * g);
            let at = &buf[((y + 1) * tw + x + 1) * 4..][..4];
            let f = spec.paint.t.frame.map(|c| c as u8);
            assert_eq!(at, [f[0], f[1], f[2], 255], "the frame");
        }
    }

    #[test]
    fn close_alone_is_where_a_windows_close_is() {
        let img = Arc::new((80, 12, [200u8, 220, 255, 255].repeat(80 * 12)));
        let mut spec = spec_for(0.44, 0.17, 0.03, 0.1, Look::Lit, &img, &Theme::default(), REMOTE);
        spec.ctls = 1; // like the Machines window's
        let (us, cv, (u0, u1, _)) = controls(0.44, 0.17, 0.03, 1);
        assert_eq!(us, controls(0.44, 0.17, 0.03, CTLS).0);
        assert!(u0 > us[1] && u0 < us[2] && u1 > us[2], "its tab round close alone");
        assert_eq!(us.map(|u| spec.on_ctl(u, cv)), [None, None, Some(2)]);
        assert_eq!(CTL[2], Ctl::Close);
    }

    #[test]
    fn an_unseen_card_is_a_stub_of_its_shape() {
        let img = Arc::new((80, 12, [200u8, 220, 255, 255].repeat(80 * 12)));
        let full = spec_for(1.2, 0.675, 0.04, 0.17, Look::Lit, &img, &Theme::default(), VIOLET);
        let mut stub = full.clone();
        let buf = stub.stub();
        assert_eq!(buf.len(), stub.size.0 * stub.size.1 * 4);
        assert!(stub.size.0 * 8 < full.size.0 && stub.size.1 * 8 < full.size.1, "{:?} of {:?}", stub.size, full.size);
        assert!(buf.iter().all(|&b| b == 0), "transparent");
        assert_eq!(stub.look, Look::Rest, "a seen look differs: drawn in full then");
        // lasers find the same parts on it, and it's placed at the same height
        assert_eq!((stub.top(), stub.bottom()), (full.top(), full.bottom()));
        let ((bv, _), (ku, kv, _), (us, cv, _)) = (full.bar_box(), full.knob_at(), controls(1.2, 0.675, 0.04, CTLS));
        assert!(stub.on_bar(0.0, bv) && stub.on_knob(ku, kv) && stub.on_ctl(us[2], cv) == Some(2));
    }

    #[test]
    fn only_the_latest_card_asked_for_is_drawn_and_shown() {
        let img = Arc::new((80, 12, [200u8, 220, 255, 255].repeat(80 * 12)));
        let spec = |look| spec_for(0.2, 0.11, 0.02, 0.1, look, &img, &Theme::default(), VIOLET);
        // In the queue, a newer request for a panel replaces its older one, and other panels wait their turn.
        let jobs = Jobs::default();
        jobs.put(0, (1, "a".into(), spec(Look::Lit)));
        jobs.put(1, (2, "b".into(), spec(Look::Lit)));
        jobs.put(0, (3, "a".into(), spec(Look::Carry)));
        jobs.put(2, (4, "c".into(), spec(Look::Lit)));
        jobs.cancel(2);
        let (i, (seq, _, s)) = jobs.next();
        assert_eq!((i, seq, s.look), (0, 3, Look::Carry));
        assert_eq!(jobs.next().1.0, 2);
        assert!(jobs.queue.lock().unwrap().is_empty(), "coalesced and cancelled");
        // Drawn on the worker: whatever comes back, only the latest request's texture gets shown.
        let mut p = Painter::new();
        let old = p.ask(0, "a", spec(Look::Lit));
        let new = p.ask(0, "a", spec(Look::Carry));
        let want = spec(Look::Carry);
        let pending = Some((new, Drawn { spec: want.clone(), dims: [0; 3], card_at: Instant::now(), placed: None, tag: 0, theme: 0 }));
        loop {
            let (i, seq, buf) = p.done.recv_timeout(Duration::from_secs(10)).expect("drawn");
            assert_eq!(i, 0);
            if seq == old {
                assert!(!answers(&pending, seq), "stale: dropped");
                continue;
            }
            assert!(seq == new && answers(&pending, seq));
            assert!(buf == want.texture(), "the latest card");
            break;
        }
        assert!(!answers(&None, new), "nothing asked for: nothing shown");
    }

    #[test]
    fn tag_mask_tints() {
        let (text, dim, dot) = ([1.0, 2.0, 3.0], [10.0, 20.0, 30.0], [100.0, 0.0, 50.0]);
        assert_eq!(tint(([255.0, 0.0, 0.0], 0.5), text, dim, dot), (text, 0.5), "R: the name");
        assert_eq!(tint(([0.0, 128.0, 0.0], 1.0), text, dim, dot), (dim, 1.0), "G: the secondary text");
        assert_eq!(tint(([0.0, 0.0, 9.0], 1.0), text, dim, dot), (dot, 1.0), "B: the dot");
        assert_eq!(tint(([0.0; 3], 0.0), text, dim, dot).1, 0.0);
        // The backdrop stays dark on a light scheme.
        assert!(backdrop_colour(&light().win)[..3].iter().all(|&c| c < 40));
    }

    /// Dev tool: CC_DUMP=<dir> [CC_SCHEME=<a .colors file>] cargo test -- --ignored dump writes
    /// the cards out as raw RGBA, named card_<look>_<scheme>_<kind>_WxH.rgba. It does a remote
    /// machine's (using the first tag-*.rgba in the dir that isn't an app's or a chip's) and a
    /// window's (tag-app-*), each at rest, lit and carried, in the scheme (Breeze Dark if none).
    #[test]
    #[ignore]
    fn dump() {
        let dir = std::env::var("CC_DUMP").unwrap();
        let (th, scheme) = match std::env::var("CC_SCHEME") {
            Ok(p) => (theme::from_scheme(&p), std::path::Path::new(&p).file_stem().unwrap().to_string_lossy().into_owned()),
            Err(_) => (Theme::default(), "builtin".into()),
        };
        let tags: Vec<std::path::PathBuf> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        let find = |app: bool| {
            let p = tags.iter().find(|p| {
                let n = p.file_name().unwrap().to_string_lossy();
                n.starts_with("tag-") && n.ends_with(".rgba") && !n.starts_with("tag-chip-") && n.starts_with("tag-app-") == app
            });
            Arc::new(p.and_then(|p| crate::load_tag(&p.to_string_lossy())).unwrap_or((80, 12, [255u8, 0, 0, 255].repeat(80 * 12))))
        };
        for (kind, img, accent) in [("remote", find(false), REMOTE), ("window", find(true), VIOLET)] {
            for (n, l) in [("rest", Look::Rest), ("lit", Look::Lit), ("carry", Look::Carry)] {
                let mut spec = spec_for(1.2, 0.675, 0.05, 0.17, l, &img, &th, accent);
                (spec.grip, spec.bar.1, spec.knob, spec.zoom, spec.ctl) = ((l != Look::Rest).then_some(1), l, l, Some(l), Some([l; CTLS]));
                std::fs::write(format!("{dir}/card_{n}_{scheme}_{kind}_{}x{}.rgba", spec.size.0, spec.size.1), spec.texture()).unwrap();
            }
        }
    }

    // ---- carrying, pushing, resizing and bending, with a stand-in for SteamVR's devices and overlays

    mod carrying {
        use super::*;
        use crate::geometry::bend;
        use crate::stage::fake::{Fake, OverFake, aimed, apart, put};
        use std::time::Duration;

        const HAND: Dev = Dev::Controller(crate::ids::Ctl::new(1));
        const TWO: Dev = Dev::Controller(crate::ids::Ctl::new(2)); // another controller
        const EYE: V3 = [0.0, 1.6, 0.0]; // where Fake::with_panels puts the head

        fn flat() -> Placement {
            Placement::from_matrix(&panel_matrix(&Pose { centre: [0.0, 1.4, -1.5], width: 1.6, ..Default::default() }), 1.6, 0.5625, 0.0)
        }

        fn world(pl: Placement) -> (Grab, Kvm, Fake) {
            let mut k = Kvm::idle();
            k.place = vec![pl];
            (Grab::with_backdrop(1, crate::vr::Handle::NONE), k, Fake::with_panels(1))
        }

        /// The hand at `from`, its laser pointing at `at`.
        fn point(f: &mut Fake, dev: Dev, from: V3, at: V3) {
            f.devices.insert(dev, aimed(from, at));
        }

        fn surface_point(pl: &Placement, u: f64, v: f64) -> V3 {
            let m = pl.on_surface(u, v, 0.0);
            [m[0][3] as f64, m[1][3] as f64, m[2][3] as f64]
        }

        fn far(a: &V3, b: &V3) -> f64 {
            norm(&[a[0] - b[0], a[1] - b[1], a[2] - b[2]])
        }

        fn is_move(g: &Grab) -> bool {
            matches!(g.drags[0], Some(Drag { mode: Mode::Move { .. }, .. }))
        }

        fn laser(kind: crate::events::PointerKind) -> crate::events::PointerEvent {
            crate::events::PointerEvent { kind, x: 0.5, y: 0.5, from: HAND, age: 0.0 }
        }

        /// A laser resting on a panel's picture keeps the display's rate, so a click on it isn't left
        /// waiting for the idle tick. One resting on (or near) a card that's only shown doesn't.
        #[test]
        fn a_laser_on_the_picture_keeps_the_rate_and_a_shown_card_doesnt() {
            use crate::events::{PointerKind as P, SurfaceEvent as S};
            let (mut g, mut k, _) = world(flat());
            let now = Instant::now();
            g.fade[0] = 1.0; // its card's shown, and still
            assert!(!g.keeps_rate(0, 1.0, now), "nothing on it");
            g.panel_event(0, &S::Pointer(laser(P::Move)), &mut k);
            assert!(g.keeps_rate(0, 1.0, now), "a laser on the picture, resting (no more events)");
            assert!(!g.keeps_rate(0, 1.0, now + HOLD + Duration::from_secs(1)), "...until near's HOLD, in case no FocusLeave comes");
            g.panel_event(0, &S::Pointer(laser(P::Leave)), &mut k);
            assert!(!g.keeps_rate(0, 1.0, now), "off the picture: near (LINGER) alone doesn't");
            g.focus[0] = CARD;
            g.near[0] = Some(now + HOLD);
            assert!(!g.keeps_rate(0, 1.0, now), "a laser resting on the card");
            assert!(g.keeps_rate(0, 1.0 - FADE_OUT, now), "a fade does");
        }

        /// A laser's event on a card keeps the display's rate for that tick (main.rs holds it after),
        /// and a still one lets it go.
        #[test]
        fn a_laser_working_a_card_keeps_the_rate_for_its_tick() {
            let (mut g, mut k, mut f) = world(flat());
            g.carry(&mut k, &mut f, Instant::now());
            assert!(!g.moving(), "nothing happening");
            g.card_event(0, &laser(crate::events::PointerKind::Move), &mut k, &mut f);
            g.carry(&mut k, &mut f, Instant::now());
            assert!(g.moving(), "a move on the card");
            g.carry(&mut k, &mut f, Instant::now());
            assert!(!g.moving(), "and the next tick, with no event, doesn't");
        }

        #[test]
        fn a_carried_panel_rides_rigidly_on_the_hand() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, [0.3, 1.2, -0.4], p.c);
            let before = f.devices[&HAND];
            g.start(0, Part::Bar, HAND, &k, &f);
            assert!(is_move(&g), "the bar picks the panel up");
            // 20 cm right, 10 cm up, turned to look somewhere else
            let after = aimed([0.5, 1.3, -0.4], [0.2, 1.4, -1.5]);
            f.devices.insert(HAND, after);
            g.carry(&mut k, &mut f, Instant::now());
            let want = mul(&after, &mul(&inv_rigid(&before), &p.matrix()));
            assert!(apart(&k.place[0].matrix(), &want) < 1e-4, "the panel moved the way the hand did, tilt and all");
            assert!(apart(&f.writes.room_of(f.overlay(0)).unwrap(), &want) < 1e-4, "and that's what SteamVR was told");
            assert!((k.place[0].width - 1.6).abs() < 1e-9 && (k.place[0].height - 0.9).abs() < 1e-9, "carrying doesn't resize");
        }

        #[test]
        fn the_wheel_pushes_and_pulls_along_the_line_from_the_head_by_8_percent_a_notch() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, [0.3, 1.2, -0.4], p.c);
            g.start(0, Part::Bar, HAND, &k, &f);
            let d0 = far(&k.place[0].c, &f.head);
            g.scroll(0, 1.0, &mut k, &mut f);
            assert!((far(&k.place[0].c, &f.head) - d0 * 1.08).abs() < 1e-4, "away a notch");
            let d1 = far(&k.place[0].c, &f.head);
            g.scroll(0, -2.0, &mut k, &mut f);
            assert!((far(&k.place[0].c, &f.head) - d1 * 0.84).abs() < 1e-4, "closer two");
            // on the same line from the head
            let (a, b) = ([0, 1, 2].map(|r| p.c[r] - f.head[r]), [0, 1, 2].map(|r| k.place[0].c[r] - f.head[r]));
            assert!((crate::geometry::dot(&a, &b) / (norm(&a) * norm(&b)) - 1.0).abs() < 1e-9);
            // the hand held still keeps it there
            let pushed = k.place[0].matrix();
            g.carry(&mut k, &mut f, Instant::now());
            assert!(apart(&k.place[0].matrix(), &pushed) < 1e-4);
            assert!(apart(&f.writes.room_of(f.overlay(0)).unwrap(), &pushed) < 1e-4);
        }

        #[test]
        fn pushing_stops_at_a_quarter_metre_and_five_metres() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, [0.3, 1.2, -0.4], p.c);
            g.start(0, Part::Bar, HAND, &k, &f);
            g.scroll(0, 100.0, &mut k, &mut f);
            assert!((far(&k.place[0].c, &f.head) - LASER_PUSH_RANGE.1).abs() < 1e-4);
            g.scroll(0, -100.0, &mut k, &mut f);
            assert!((far(&k.place[0].c, &f.head) - LASER_PUSH_RANGE.0).abs() < 1e-4);
        }

        #[test]
        fn dragging_a_corner_resizes_about_the_centre_keeping_the_shape() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, EYE, surface_point(&p, -0.8, 0.45)); // the top-left corner
            g.start(0, Part::Corner(0), HAND, &k, &f);
            assert!(matches!(g.drags[0], Some(Drag { mode: Mode::Resize { .. }, .. })));
            point(&mut f, HAND, EYE, surface_point(&p, -1.2, 0.675)); // 1.5x along the diagonal
            g.carry(&mut k, &mut f, Instant::now());
            let n = k.place[0];
            assert!((n.width - 2.4).abs() < 1e-3 && (n.height / n.width - 0.5625).abs() < 1e-6, "{} x {}", n.width, n.height);
            assert!(far(&n.c, &p.c) < 1e-6, "the middle stays put");
            assert!((f.writes.width_of(f.overlay(0)).unwrap() as f64 - n.width).abs() < 1e-6, "and SteamVR was told");
        }

        #[test]
        fn a_corner_stops_at_the_least_and_most_a_panel_is_across() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, EYE, surface_point(&p, -0.8, 0.45));
            g.start(0, Part::Corner(0), HAND, &k, &f);
            point(&mut f, HAND, EYE, surface_point(&p, -8.0, 4.5));
            g.carry(&mut k, &mut f, Instant::now());
            assert_eq!(k.place[0].width, MAX_WIDTH);
            point(&mut f, HAND, EYE, surface_point(&p, -0.05, 0.028));
            g.carry(&mut k, &mut f, Instant::now());
            assert_eq!(k.place[0].width, MIN_WIDTH);
        }

        #[test]
        fn a_curved_panel_that_a_corner_grows_keeps_its_curve() {
            let p = Placement { curve: 1.2, ..flat() };
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, EYE, surface_point(&p, -0.8, 0.45));
            g.start(0, Part::Corner(0), HAND, &k, &f);
            point(&mut f, HAND, EYE, surface_point(&p, -1.2, 0.675));
            g.carry(&mut k, &mut f, Instant::now());
            assert_eq!(k.place[0].curve, 1.2, "2.4 m wide fits on a 1.2 m radius");
            assert_eq!(f.writes.curvature_of(f.overlay(0)), Some(bend(k.place[0].width, 1.2)));
            // (A laser reaches round a curved panel only as far as a half circle, so it can't make one
            // wider than pi R. The radius growing with the width is Right Ctrl + Shift + wheel's case.)
        }

        #[test]
        fn the_bottom_right_corner_scales_about_the_centre_like_steamvrs_handle() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, EYE, surface_point(&p, 0.8, -0.45));
            g.start(0, Part::Corner(BOTTOM_RIGHT), HAND, &k, &f);
            assert!(matches!(g.drags[0], Some(Drag { mode: Mode::Stretch { free: false, .. }, .. })), "a monitor keeps its shape");
            point(&mut f, HAND, EYE, surface_point(&p, 1.3, -0.75));
            g.carry(&mut k, &mut f, Instant::now());
            let n = k.place[0];
            assert!(n.width > 2.0 && (n.height / n.width - 0.5625).abs() < 1e-6, "{} x {}", n.width, n.height);
            assert!(far(&p.c, &n.c) < 1e-4, "the centre didn't move");
        }

        #[test]
        fn let_go_by_the_other_hand_it_docks_there_and_rides_along_until_torn_off() {
            const OTHER: Dev = Dev::Controller(crate::ids::Ctl::new(2));
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, [0.3, 1.2, -0.4], p.c);
            point(&mut f, OTHER, [0.38, 1.2, -0.4], p.c); // 8 cm away: in reach
            g.docking = true;
            g.start(0, Part::Bar, HAND, &k, &f);
            let t0 = Instant::now();
            g.carry(&mut k, &mut f, t0);
            g.carry(&mut k, &mut f, t0 + DOCK_DWELL / 2);
            assert!(f.pulses.is_empty(), "not armed yet");
            g.carry(&mut k, &mut f, t0 + DOCK_DWELL);
            assert_eq!(f.pulses.len(), 1, "a buzz when it arms");
            g.carry(&mut k, &mut f, t0 + DOCK_DWELL * 2);
            assert_eq!(f.pulses.len(), 1, "only once");
            g.end_by(HAND, &k);
            g.settle(&mut k, &mut f);
            assert!(matches!(g.docked[0], Some((Dock::Hand(c), _, None)) if Dev::Controller(c) == OTHER), "{:?}", g.docked[0].map(|d| d.0));
            // the other hand moves 30 cm left: the panel goes with it, the same way round
            let was = k.place[0];
            let mut m = f.devices[&OTHER];
            m[0][3] -= 0.3;
            f.devices.insert(OTHER, m);
            g.carry(&mut k, &mut f, Instant::now());
            assert!((k.place[0].c[0] - (was.c[0] - 0.3)).abs() < 1e-5 && far(&[k.place[0].c[1], k.place[0].c[2], 0.0], &[was.c[1], was.c[2], 0.0]) < 1e-5);
            // grabbed again and let go out of reach: torn off, in the world
            point(&mut f, HAND, [-0.5, 1.2, -0.4], k.place[0].c);
            g.start(0, Part::Bar, HAND, &k, &f);
            assert!(g.docked[0].is_none(), "torn off while it's carried");
            g.end_by(HAND, &k);
            g.settle(&mut k, &mut f);
            assert!(g.docked[0].is_none());
        }

        #[test]
        fn a_hand_out_of_sight_when_the_carry_starts_can_still_take_the_dock() {
            const OTHER: Dev = Dev::Controller(crate::ids::Ctl::new(2));
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, [0.3, 1.2, -0.4], p.c);
            f.hidden.push(OTHER); // on, but out of the cameras' sight
            g.docking = true;
            g.start(0, Part::Bar, HAND, &k, &f);
            point(&mut f, OTHER, [0.38, 1.2, -0.4], p.c); // back in sight, at the carrying hand
            f.hidden.clear();
            let t0 = Instant::now();
            g.carry(&mut k, &mut f, t0);
            g.carry(&mut k, &mut f, t0 + DOCK_DWELL);
            g.end_by(HAND, &k);
            g.settle(&mut k, &mut f);
            assert!(matches!(g.docked[0], Some((Dock::Hand(c), _, None)) if Dev::Controller(c) == OTHER));
        }

        #[test]
        fn a_carry_that_only_passes_a_target_or_has_docking_off_stays_in_the_world() {
            const OTHER: Dev = Dev::Controller(crate::ids::Ctl::new(2));
            for (docking, dwell) in [(true, DOCK_DWELL / 2), (false, DOCK_DWELL * 2)] {
                let p = flat();
                let (mut g, mut k, mut f) = world(p);
                point(&mut f, HAND, [0.3, 1.2, -0.4], p.c);
                point(&mut f, OTHER, [0.38, 1.2, -0.4], p.c);
                g.docking = docking;
                g.start(0, Part::Bar, HAND, &k, &f);
                let t0 = Instant::now();
                g.carry(&mut k, &mut f, t0);
                g.carry(&mut k, &mut f, t0 + dwell);
                g.end_by(HAND, &k);
                g.settle(&mut k, &mut f);
                assert!(g.docked[0].is_none() && f.pulses.is_empty(), "docking {docking}, {dwell:?} in the target");
            }
        }

        /// Docks slot 0 on controller 2 from a hand at `hand`, the panel where world() puts it.
        fn docked_on_other(p: Placement, hand: V3) -> (Grab, Kvm, Fake) {
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, hand, p.c);
            point(&mut f, TWO, [hand[0] + 0.05, hand[1], hand[2]], p.c);
            g.docking = true;
            g.start(0, Part::Bar, HAND, &k, &f);
            let t0 = Instant::now();
            g.carry(&mut k, &mut f, t0);
            g.carry(&mut k, &mut f, t0 + DOCK_DWELL);
            g.end_by(HAND, &k);
            g.settle(&mut k, &mut f);
            assert!(matches!(g.docked[0], Some((Dock::Hand(c), _, None)) if c == crate::ids::Ctl::new(2)));
            (g, k, f)
        }

        #[test]
        fn a_hand_dock_pulls_a_far_panel_in_to_its_reach() {
            let p = Placement { c: [0.0, 1.5, -3.0], ..flat() };
            let (_, k, f) = docked_on_other(p, [0.3, 1.2, -0.4]);
            let hand = f.devices[&TWO];
            let d = far(&k.place[0].c, &[hand[0][3] as f64, hand[1][3] as f64, hand[2][3] as f64]);
            assert!((d - DOCK_REACH).abs() < 1e-5, "{d} m from the hand");
            assert!(far(&k.place[0].x, &p.x) < 1e-6 && far(&k.place[0].z, &p.z) < 1e-6, "turned the same way");
            let rel = within_reach(Dock::Head, crate::stage::fake::aimed([0.0, 0.0, 0.0], [0.0, 0.0, -0.1]));
            assert!(norm(&[rel[0][3] as f64, rel[1][3] as f64, rel[2][3] as f64]) < 1e-9, "at the head itself: left alone");
            let mut near = crate::stage::fake::aimed([0.0, 0.0, -0.1], [0.0, 0.0, -1.0]);
            near = within_reach(Dock::Head, near);
            assert!((near[2][3] + HEAD_REACH.0 as f32).abs() < 1e-6, "a head dock at 10 cm goes out to 40");
        }

        #[test]
        fn a_docked_panel_whose_controller_goes_away_stays_in_the_room() {
            let p = flat();
            let (mut g, mut k, mut f) = docked_on_other(p, [0.3, 1.2, -0.4]);
            let at = k.place[0].c;
            f.devices.remove(&TWO); // out of tracking, still on
            let t0 = Instant::now();
            g.carry(&mut k, &mut f, t0);
            assert!(g.docked[0].is_some(), "a blink of lost tracking isn't gone");
            g.carry(&mut k, &mut f, t0 + LOST + Duration::from_millis(10));
            assert!(g.docked[0].is_none() && k.place[0].c == at, "left where it was");
            // switched off: after OFF_DEBOUNCE, not LOST
            let (mut g, mut k, mut f) = docked_on_other(p, [0.3, 1.2, -0.4]);
            let back = f.devices[&TWO];
            f.devices.remove(&TWO);
            f.off.push(TWO);
            let t0 = Instant::now();
            g.carry(&mut k, &mut f, t0);
            assert!(g.docked[0].is_some(), "one frame reported off is a hiccup");
            f.off.clear();
            f.devices.insert(TWO, back);
            g.carry(&mut k, &mut f, t0 + Duration::from_millis(16));
            assert!(g.docked[0].is_some(), "back the next frame: still docked");
            f.devices.remove(&TWO);
            f.off.push(TWO);
            g.carry(&mut k, &mut f, t0 + Duration::from_millis(32));
            g.carry(&mut k, &mut f, t0 + Duration::from_millis(32) + OFF_DEBOUNCE);
            assert!(g.docked[0].is_none(), "off for 100 ms: it's really off, and LOST isn't waited for");
        }

        #[test]
        fn a_head_dock_waits_out_an_untracked_headset() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            f.head_pose = Some(crate::stage::fake::aimed(EYE, [0.0, 1.6, -1.0]));
            point(&mut f, HAND, [0.05, 1.57, -0.05], p.c);
            g.docking = true;
            g.start(0, Part::Bar, HAND, &k, &f);
            let t0 = Instant::now();
            g.carry(&mut k, &mut f, t0);
            g.carry(&mut k, &mut f, t0 + DOCK_DWELL);
            g.end_by(HAND, &k);
            g.settle(&mut k, &mut f);
            f.head_pose = None; // the headset lost its tracking
            g.carry(&mut k, &mut f, t0);
            g.carry(&mut k, &mut f, t0 + LOST * 4);
            assert!(matches!(g.docked[0], Some((Dock::Head, _, None))), "still on the head");
        }

        #[test]
        fn bending_a_docked_panel_doesnt_save_its_docked_place_as_home() {
            let p = flat();
            let (mut g, mut k, mut f) = docked_on_other(p, [0.3, 1.2, -0.4]);
            let saved = SAVES.with(|n| n.get());
            point(&mut f, HAND, EYE, k.place[0].c);
            g.start(0, Part::Knob, HAND, &k, &f); // a tap
            g.end_by(HAND, &k);
            g.settle(&mut k, &mut f);
            g.start(0, Part::Knob, HAND, &k, &f); // and a hold
            g.scroll(0, 1.0, &mut k, &mut f);
            g.carry(&mut k, &mut f, Instant::now());
            g.end_by(HAND, &k);
            g.settle(&mut k, &mut f);
            assert_eq!(SAVES.with(|n| n.get()), saved, "home keeps its last place in the room");
            assert!(g.docked[0].is_some(), "and it's still docked");
        }

        #[test]
        fn taking_the_resize_handle_without_moving_changes_nothing() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, EYE, surface_point(&p, 0.8 - 0.02, -0.45 + 0.02)); // a little inside the corner
            g.start(0, Part::Corner(BOTTOM_RIGHT), HAND, &k, &f);
            g.carry(&mut k, &mut f, Instant::now());
            g.carry(&mut k, &mut f, Instant::now());
            assert_eq!((k.place[0].width, k.place[0].height, k.place[0].c), (p.width, p.height, p.c), "no jump");
        }

        #[test]
        fn a_zero_notch_doesnt_break_a_push_streak() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, [0.3, 1.2, -0.4], p.c);
            g.start(0, Part::Bar, HAND, &k, &f);
            g.scroll(0, 1.0, &mut k, &mut f);
            let st = g.drags[0].as_ref().unwrap().streak;
            g.scroll(0, 0.0, &mut k, &mut f);
            assert_eq!(g.drags[0].as_ref().unwrap().streak, st);
        }

        #[test]
        fn let_go_by_a_hand_at_your_face_it_docks_on_the_head() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            let head = crate::stage::fake::aimed(EYE, [0.0, 1.6, -1.0]);
            f.head_pose = Some(head);
            point(&mut f, HAND, [0.05, 1.57, -0.05], p.c); // 8 cm from the eye
            g.docking = true;
            g.start(0, Part::Bar, HAND, &k, &f);
            let t0 = Instant::now();
            g.carry(&mut k, &mut f, t0);
            g.carry(&mut k, &mut f, t0 + DOCK_DWELL);
            g.end_by(HAND, &k);
            g.settle(&mut k, &mut f);
            assert!(matches!(g.docked[0], Some((Dock::Head, _, None))));
            let mut turned = head;
            turned[1][3] += 0.2; // stood up 20 cm
            f.head_pose = Some(turned);
            let was = k.place[0].c;
            g.carry(&mut k, &mut f, Instant::now());
            assert!((k.place[0].c[1] - was[1] - 0.2).abs() < 1e-5, "it rose with the head");
            // and moved nothing else: docked by the head's pose and kept by it, not by head_now's,
            // which the fake puts 5 cm to the side
            assert!((k.place[0].c[0] - was[0]).abs() < 1e-5 && (k.place[0].c[2] - was[2]).abs() < 1e-5, "only up: {:?} from {was:?}", k.place[0].c);
            g.cancel(0);
            assert!(g.docked[0].is_none(), "a recall puts it in the world");
            assert_eq!(
                dock_for([0.0, 1.0, 0.0], EYE, &[(crate::ids::Ctl::new(3), [0.0, 1.1, 0.0]), (crate::ids::Ctl::new(4), [0.0, 1.05, 0.0])]),
                Some(Dock::Hand(crate::ids::Ctl::new(4))),
                "the nearer controller"
            );
            assert_eq!(dock_for([0.0, 1.0, 0.0], EYE, &[]), None, "nowhere near: the world");
        }

        #[test]
        fn a_tap_on_the_curve_button_flips_it_curved_round_you_and_flat_again() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, EYE, p.c);
            g.start(0, Part::Knob, HAND, &k, &f);
            g.end_by(HAND, &k);
            g.settle(&mut k, &mut f);
            let dist = far(&p.c, &f.head);
            assert!((k.place[0].curve - dist).abs() < 1e-9, "curved round the eye: {} for {dist}", k.place[0].curve);
            assert_eq!(f.writes.curvature_of(f.overlay(0)), Some(bend(k.place[0].width, dist)));
            g.start(0, Part::Knob, HAND, &k, &f);
            g.end_by(HAND, &k);
            g.settle(&mut k, &mut f);
            assert_eq!(k.place[0].curve, 0.0, "and flat again");
            // a held press that bent it isn't a tap
            g.start(0, Part::Knob, HAND, &k, &f);
            g.scroll(0, 2.0, &mut k, &mut f); // 6 cm of bend on the wheel
            g.carry(&mut k, &mut f, Instant::now());
            g.end_by(HAND, &k);
            g.settle(&mut k, &mut f);
            assert!(k.place[0].curve > 0.0 && (k.place[0].curve - dist).abs() > 1e-3, "the pull's own curve: {}", k.place[0].curve);
            assert_eq!(toggled(4.0, 0.0, 1.0), 4.0 / std::f64::consts::PI, "never past a half circle");
        }

        #[test]
        fn pulling_the_curve_button_toward_you_bends_the_panel_and_pushing_it_back_flattens_it() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, EYE, p.c);
            g.start(0, Part::Knob, HAND, &k, &f);
            assert!(matches!(g.drags[0], Some(Drag { mode: Mode::Curve { .. }, .. })));
            // the hand 10 cm toward the user: the edges come 10 cm toward them
            let mut moved = f.devices[&HAND];
            for r in 0..3 {
                moved[r][3] += 0.1 * p.z[r] as f32;
            }
            f.devices.insert(HAND, moved);
            g.carry(&mut k, &mut f, Instant::now());
            let want = radius_for(0.1, 1.6);
            assert!(want > 0.0 && (k.place[0].curve - want).abs() < 1e-4, "{} vs {want}", k.place[0].curve);
            assert!((f.writes.curvature_of(f.overlay(0)).unwrap() - bend(1.6, k.place[0].curve)).abs() < 1e-7, "written as the fraction of the radius it got");
            assert!(apart(&k.place[0].matrix(), &p.matrix()) < 1e-6, "bending doesn't move it");
            point(&mut f, HAND, EYE, p.c); // and back
            g.carry(&mut k, &mut f, Instant::now());
            assert_eq!(k.place[0].curve, 0.0, "flat again");
            assert_eq!(f.writes.curvature_of(f.overlay(0)), Some(0.0));
        }

        #[test]
        fn grabbing_the_curve_button_of_a_curved_panel_does_not_make_it_jump() {
            let p = Placement { curve: 2.0, ..flat() };
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, EYE, surface_point(&p, 0.0, 0.0));
            g.start(0, Part::Knob, HAND, &k, &f);
            let writes = f.writes.0.len();
            g.carry(&mut k, &mut f, Instant::now());
            assert_eq!(f.writes.0.len(), writes, "the hand hasn't moved, so nothing is written");
            assert_eq!(k.place[0].curve, 2.0);
        }

        #[test]
        fn a_hand_that_goes_untracked_puts_the_panel_down_after_half_a_second() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            point(&mut f, HAND, [0.3, 1.2, -0.4], p.c);
            g.start(0, Part::Bar, HAND, &k, &f);
            let t = Instant::now();
            f.devices.remove(&HAND);
            g.carry(&mut k, &mut f, t);
            g.carry(&mut k, &mut f, t + Duration::from_millis(400));
            assert!(is_move(&g), "40% of the way there it still waits");
            // it comes back: the clock starts over
            point(&mut f, HAND, [0.3, 1.2, -0.4], p.c);
            g.carry(&mut k, &mut f, t + Duration::from_millis(450));
            f.devices.remove(&HAND);
            g.carry(&mut k, &mut f, t + Duration::from_millis(900));
            g.carry(&mut k, &mut f, t + Duration::from_millis(1300));
            assert!(is_move(&g), "400 ms since it went again");
            g.carry(&mut k, &mut f, t + Duration::from_millis(1500));
            assert!(g.drags[0].is_none(), "past LOST: put down where it is");
        }

        /// The golden tests' world (golden.rs): today's SteamVR stage (`overlay::Live`, `stage::Live`)
        /// over the fake SteamVR, so the code phase 0 moves is what's pinned, with the head at EYE
        /// looking ahead. Hold the guard for the whole test.
        fn golden_world(p: Placement) -> (Grab, Kvm, OverFake, crate::vr::fake::Guard) {
            let vr = crate::trace::fake_vr();
            put(Dev::Head, Some(aimed(EYE, [0.0, 1.6, -1.0])), false);
            let mut k = Kvm::idle();
            k.place = vec![p];
            let g = Grab::with_backdrop(1, crate::vr::Handle::NONE);
            crate::vr::fake::take_calls(); // the set-up isn't what's pinned
            (g, k, OverFake::with_panels(1), vr)
        }

        /// A device at `from`, its laser pointing at `at`, in the fake SteamVR.
        fn aim(dev: Dev, from: V3, at: V3) {
            put(dev, Some(aimed(from, at)), false);
        }

        /// What SteamVR was told since the last step, the pointer moves sent, and what's held.
        fn golden_observe(log: &mut crate::golden::Log, g: &Grab, k: &Kvm, s: &mut OverFake) {
            use crate::golden::{mat, num};
            log.vr_calls();
            for (i, x, y) in s.moves.drain(..) {
                log.line(format!("pointer move on panel {i} to {} {}", num(x), num(y)));
            }
            let drag = match &g.drags[0] {
                Some(d) => {
                    let mode = match d.mode {
                        Mode::Move { .. } => "carrying",
                        Mode::Resize { .. } => "resizing",
                        Mode::Stretch { .. } => "stretching",
                        Mode::Curve { .. } => "curving",
                        Mode::Zoom { .. } => "zooming",
                    };
                    format!("by {}, {mode}, lost {}", vr::index(d.dev), d.lost.is_some())
                }
                None => "none".into(),
            };
            log.line(format!("drag {drag}"));
            // the controller by OpenVR's index, as the fixtures have always written it
            let docked = g.docked[0].as_ref().map(|d| match d.0 {
                Dock::Hand(c) => format!("Hand({})", c.raw()),
                Dock::Head => "Head".into(),
            });
            log.line(format!("docked {}", docked.map_or("None".into(), |d| format!("Some({d})"))));
            let pl = &k.place[0];
            log.line(format!("panel {} wide, curve {}, {}", num(pl.width), num(pl.curve), mat(&pl.matrix())));
        }

        /// Golden (golden.rs): the bar carried through three poses, pushed away a notch and pulled
        /// back two, then let go.
        #[test]
        fn golden_carry() {
            let p = flat();
            let (mut g, mut k, mut s, _vr) = golden_world(p);
            let mut log = crate::golden::Log::default();
            log.step("the right hand takes the bar");
            aim(HAND, [0.3, 1.2, -0.4], p.c);
            g.start(0, Part::Bar, HAND, &k, &s);
            golden_observe(&mut log, &g, &k, &mut s);
            for (n, from) in [[0.35, 1.25, -0.4], [0.2, 1.3, -0.35], [0.1, 1.2, -0.5]].iter().enumerate() {
                log.step(&format!("carried, pose {}", n + 1));
                aim(HAND, *from, [0.0, 1.4, -1.5]);
                g.carry(&mut k, &mut s, Instant::now());
                golden_observe(&mut log, &g, &k, &mut s);
            }
            log.step("pushed away a notch");
            g.scroll(0, 1.0, &mut k, &mut s);
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("pulled back two");
            g.scroll(0, -2.0, &mut k, &mut s);
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("let go");
            log.line(format!("ended any: {}", g.end_by(HAND, &k)));
            g.settle(&mut k, &mut s);
            golden_observe(&mut log, &g, &k, &mut s);
            crate::golden::check("grab-carry", &log.0);
        }

        /// Golden: the bottom-right corner dragged out, back in past where it started, and let go.
        #[test]
        fn golden_resize() {
            let p = flat();
            let (mut g, mut k, mut s, _vr) = golden_world(p);
            let mut log = crate::golden::Log::default();
            log.step("the bottom-right corner taken");
            aim(HAND, EYE, surface_point(&p, 0.8, -0.45));
            g.start(0, Part::Corner(BOTTOM_RIGHT), HAND, &k, &s);
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("dragged out");
            aim(HAND, EYE, surface_point(&p, 1.3, -0.75));
            g.carry(&mut k, &mut s, Instant::now());
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("dragged back in, smaller than it started");
            aim(HAND, EYE, surface_point(&p, 0.5, -0.3));
            g.carry(&mut k, &mut s, Instant::now());
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("let go");
            log.line(format!("ended any: {}", g.end_by(HAND, &k)));
            g.settle(&mut k, &mut s);
            golden_observe(&mut log, &g, &k, &mut s);
            crate::golden::check("grab-resize", &log.0);
        }

        /// Golden: a carry held at the other hand until it arms (the buzz), let go there so it
        /// docks, then that hand moves and the panel rides along.
        #[test]
        fn golden_dock() {
            const OTHER: Dev = Dev::Controller(crate::ids::Ctl::new(2));
            let p = flat();
            let (mut g, mut k, mut s, _vr) = golden_world(p);
            let mut log = crate::golden::Log::default();
            g.docking = true;
            log.step("the right hand takes the bar, the other hand 8 cm away");
            aim(HAND, [0.3, 1.2, -0.4], p.c);
            aim(OTHER, [0.38, 1.2, -0.4], p.c);
            g.start(0, Part::Bar, HAND, &k, &s);
            golden_observe(&mut log, &g, &k, &mut s);
            let t0 = Instant::now();
            for (what, at) in [("held there, not armed yet", t0), ("half the dwell", t0 + DOCK_DWELL / 2), ("the whole dwell: it arms", t0 + DOCK_DWELL), ("twice the dwell", t0 + DOCK_DWELL * 2)] {
                log.step(what);
                g.carry(&mut k, &mut s, at);
                golden_observe(&mut log, &g, &k, &mut s);
            }
            log.step("let go: it docks on the other hand");
            log.line(format!("ended any: {}", g.end_by(HAND, &k)));
            g.settle(&mut k, &mut s);
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("the other hand moves 30 cm left");
            aim(OTHER, [0.08, 1.2, -0.4], [-0.3, 1.4, -1.5]);
            g.carry(&mut k, &mut s, Instant::now());
            golden_observe(&mut log, &g, &k, &mut s);
            crate::golden::check("grab-dock", &log.0);
        }

        /// Golden: a carry with SteamVR's vsync running, so this frame's picture is 18 ms from the
        /// eyes (4 ms since vsync at 90 Hz, plus 11 ms to photons). The poses the carry reads are
        /// asked for at that time (vr::to_photons), which is Frame::predicted in the boundary.
        #[test]
        fn golden_carry_reads_poses_at_the_predicted_time() {
            let p = flat();
            let (mut g, mut k, mut s, _vr) = golden_world(p);
            crate::vr::fake::SCRIPT.lock().unwrap().get_or_insert_with(Default::default).vsync = Some((0.004, 90.0, 0.011));
            let mut log = crate::golden::Log::default();
            let times = |log: &mut crate::golden::Log| {
                let t = std::mem::take(&mut crate::vr::fake::SCRIPT.lock().unwrap().get_or_insert_with(Default::default).pose_times);
                let mut t: Vec<String> = t.iter().map(|&x| crate::golden::num(x as f64)).collect();
                t.sort();
                t.dedup();
                log.line(format!("poses asked for at {}", t.join(", ")));
            };
            log.step("the right hand takes the bar");
            aim(HAND, [0.3, 1.2, -0.4], p.c);
            g.start(0, Part::Bar, HAND, &k, &s);
            times(&mut log);
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("carried");
            aim(HAND, [0.35, 1.25, -0.4], p.c);
            g.carry(&mut k, &mut s, Instant::now());
            times(&mut log);
            golden_observe(&mut log, &g, &k, &mut s);
            crate::golden::check("grab-carry-predicted", &log.0);
        }

        /// Golden: a carry whose controller goes untracked, blinks back, then goes for good,
        /// after which a controller with another index picks the panel up and the old one's
        /// late Up arrives. What happens today is what's pinned.
        #[test]
        fn golden_device_lost_mid_drag() {
            const NEW: Dev = Dev::Controller(crate::ids::Ctl::new(5)); // the controller back on, under another index
            let p = flat();
            let (mut g, mut k, mut s, _vr) = golden_world(p);
            let mut log = crate::golden::Log::default();
            let t = Instant::now();
            let ms = |n: u64| t + Duration::from_millis(n);
            log.step("the bar picked up and carried");
            aim(HAND, [0.3, 1.2, -0.4], p.c);
            g.start(0, Part::Bar, HAND, &k, &s);
            aim(HAND, [0.35, 1.25, -0.4], p.c);
            g.carry(&mut k, &mut s, t);
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("the controller goes untracked (still on), 400 ms");
            put(HAND, None, false);
            g.carry(&mut k, &mut s, ms(1));
            g.carry(&mut k, &mut s, ms(400));
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("it blinks back, moved");
            aim(HAND, [0.4, 1.25, -0.4], p.c);
            g.carry(&mut k, &mut s, ms(450));
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("it goes again, for longer than LOST");
            put(HAND, None, false);
            g.carry(&mut k, &mut s, ms(900));
            g.carry(&mut k, &mut s, ms(1500));
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("switched off; back under another index, it picks the bar up again");
            put(HAND, None, true);
            aim(NEW, [0.4, 1.25, -0.4], p.c);
            g.start(0, Part::Bar, NEW, &k, &s);
            aim(NEW, [0.45, 1.25, -0.4], p.c);
            g.carry(&mut k, &mut s, ms(1600));
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("the old index's Up arrives late");
            log.line(format!("ended any: {}", g.end_by(HAND, &k)));
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("the new one lets go");
            log.line(format!("ended any: {}", g.end_by(NEW, &k)));
            golden_observe(&mut log, &g, &k, &mut s);
            crate::golden::check("grab-device-lost-mid-drag", &log.0);
        }

        /// Golden: the left and right controllers swap roles mid-carry. The wrist taskbar asks
        /// for the off hand's controller each frame, so it moves to the other one, while the
        /// drag keeps the index it started with.
        #[test]
        fn golden_roles_swap_mid_drag() {
            use openvr_sys as sys;
            const LEFT: Dev = Dev::Controller(crate::ids::Ctl::new(1));
            const RIGHT: Dev = Dev::Controller(crate::ids::Ctl::new(2));
            let roles = |l: Dev, r: Dev| {
                let mut s = crate::vr::fake::SCRIPT.lock().unwrap();
                s.get_or_insert_with(Default::default).roles =
                    vec![(sys::ETrackedControllerRole_TrackedControllerRole_LeftHand, vr::index(l)), (sys::ETrackedControllerRole_TrackedControllerRole_RightHand, vr::index(r))];
            };
            let p = flat();
            let (mut g, mut k, mut s, _vr) = golden_world(p);
            let dir = std::env::temp_dir().join(format!("cc-golden-roles-{}", std::process::id()));
            let mut bar = crate::taskbar::Taskbar::new(dir.to_str().unwrap());
            aim(LEFT, [-0.2, 1.1, -0.3], EYE);
            aim(RIGHT, [0.3, 1.2, -0.4], p.c);
            crate::vr::fake::take_calls(); // the taskbar's set-up isn't what this pins
            let mut log = crate::golden::Log::default();
            log.step("roles left 1, right 2; the right hand picks the bar up");
            roles(LEFT, RIGHT);
            g.start(0, Part::Bar, RIGHT, &k, &s);
            g.carry(&mut k, &mut s, Instant::now());
            log.line(format!("wrist on {:?}", bar.wrist_frame()));
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("the roles swap: left 2, right 1");
            roles(RIGHT, LEFT);
            g.carry(&mut k, &mut s, Instant::now());
            log.line(format!("wrist on {:?}", bar.wrist_frame()));
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("device 1, the right-hand role now, lets go");
            log.line(format!("ended any: {}", g.end_by(LEFT, &k)));
            log.line(format!("wrist on {:?}", bar.wrist_frame()));
            golden_observe(&mut log, &g, &k, &mut s);
            log.step("device 2 lets go");
            log.line(format!("ended any: {}", g.end_by(RIGHT, &k)));
            log.line(format!("wrist on {:?}", bar.wrist_frame()));
            golden_observe(&mut log, &g, &k, &mut s);
            crate::golden::check("grab-roles-swap-mid-drag", &log.0);
        }

        #[test]
        fn the_mouse_picks_up_a_card_when_there_is_no_laser_and_the_wheel_pushes_it() {
            let p = flat();
            let (mut g, mut k, mut f) = world(p);
            let img = Arc::new((80, 12, [200u8, 220, 255, 255].repeat(80 * 12)));
            let spec = spec_for(p.width, p.height, 0.03, 0.1, Look::Lit, &img, &Theme::default(), REMOTE);
            let bar_v = spec.bar_box().0;
            g.drawn[0] = Some(Drawn { spec, dims: [0; 3], card_at: Instant::now(), placed: None, tag: 0, theme: 0 });
            // the mouse's ray points at the grab bar
            point(&mut f, Dev::Mouse, EYE, surface_point(&p, 0.0, bar_v));
            k.card_mouse = vec![(0, true)];
            g.poll_mouse(&mut k, &mut f);
            assert!(matches!(g.drags[0], Some(Drag { dev: Dev::Mouse, mode: Mode::Move { .. }, .. })), "the bar, held by the mouse");
            let d0 = far(&k.place[0].c, &f.head);
            k.card_wheel = 1.0;
            g.poll_mouse(&mut k, &mut f);
            assert!((far(&k.place[0].c, &f.head) - d0 * 1.08).abs() < 1e-4, "the wheel pushes it away");
            assert_eq!(k.card_wheel, 0.0);
            k.card_mouse = vec![(0, false)];
            g.poll_mouse(&mut k, &mut f);
            assert!(g.drags[0].is_none(), "let go");
        }
    }

    // ---- a card's placement

    mod cards {
        use super::*;
        use crate::geometry::bend;
        use crate::overlay::fake::{Call, Writes};

        fn card(vert: bool, curve: f64) -> (Placement, CardSpec) {
            let img = Arc::new((80, 12, [200u8, 220, 255, 255].repeat(80 * 12)));
            let spec = spec_for(1.19, 0.34, 0.03, 0.1, Look::Lit, &img, &Theme::default(), REMOTE);
            let m = panel_matrix(&Pose { centre: [0.2, 1.3, -1.4], yaw: 20.0, pitch: -5.0, roll: 3.0, ..Default::default() });
            (Placement { vert, ..Placement::from_matrix(&m, 1.19, 0.34 / 1.19, curve) }, spec)
        }

        #[test]
        fn a_card_is_as_wide_as_its_frame_2_mm_behind_the_picture_and_counts_events_in_metres() {
            let (pl, spec) = card(false, 0.0);
            let (top, bottom) = (spec.top(), spec.bottom());
            let (fw, fh) = (pl.width + 2.0 * spec.g, pl.height + 2.0 * spec.g + top + bottom);
            let mut w = Writes::default();
            apply(&mut w, crate::vr::Handle(7), &card_place(&pl, &spec));
            let at = pl.on_surface(0.0, (top - bottom) / 2.0, -0.002);
            let (tw, th) = (spec.size.0 as f64, spec.size.1 as f64);
            assert_eq!(
                w.0,
                vec![
                    Call::Width(crate::vr::Handle(7), fw as f32),
                    Call::Texel(crate::vr::Handle(7), (fw * th / (fh * tw)) as f32),
                    Call::Curvature(crate::vr::Handle(7), 0.0),
                    Call::MouseScale(crate::vr::Handle(7), [fw as f32, fh as f32]),
                    Call::Room(crate::vr::Handle(7), at),
                ]
            );
        }

        #[test]
        fn a_card_bends_with_its_panel_over_its_own_width() {
            let (pl, spec) = card(false, 1.5);
            let mut w = Writes::default();
            apply(&mut w, crate::vr::Handle(7), &card_place(&pl, &spec));
            let fw = pl.width + 2.0 * spec.g;
            assert_eq!(w.curvature_of(crate::vr::Handle(7)), Some(bend(fw, 1.5)), "the card is wider than the picture, so it bends over more of the circle");
            assert!(w.curvature_of(crate::vr::Handle(7)).unwrap() > bend(pl.width, 1.5));
        }

        #[test]
        fn a_card_on_a_panel_curved_top_to_bottom_is_turned_with_it() {
            let (pl, spec) = card(true, 1.5);
            let (top, bottom) = (spec.top(), spec.bottom());
            let (fw, fh) = (pl.width + 2.0 * spec.g, pl.height + 2.0 * spec.g + top + bottom);
            let place = card_place(&pl, &spec);
            assert_eq!(place.width, fh, "its height is the width SteamVR sees");
            assert_eq!(place.mouse_scale, Some([fh as f32, fw as f32]), "and events count that way round");
            let flat = pl.on_surface(0.0, (top - bottom) / 2.0, -0.002);
            let want = [0, 1, 2].map(|r| [flat[r][1], -flat[r][0], flat[r][2], flat[r][3]]);
            assert_eq!(place.at, At::Room(want), "x runs up the card and y to its left");
            let (tw, th) = (spec.size.1 as f64, spec.size.0 as f64);
            assert_eq!(place.texel, Some((fh * th / (fw * tw)) as f32), "its texture is turned too");
        }
    }
}
