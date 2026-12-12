//! The daisy wheel: typing with a controller's sticks and buttons instead of aiming a laser at
//! a keyboard. The left stick picks one of eight petals, and a face button types one of the
//! petal's four characters, the one sitting on the same side as the button (Y top, B right,
//! A bottom, X left). Controllers without four face buttons pick the character with the right
//! stick and type it with the right trigger instead (`Scheme`).
//!
//! osk.rs opens it from the key strip and owns it; this file is the part with no SteamVR in it:
//! the layout, the stick maths, what each press types, and how the wheel is drawn. Where the
//! presses come from is gaze.rs's `Input::pad`.
//!
//! The layout is ours, not Big Picture's. Letters go by how often they come up in English:
//! the eight commonest sit under A, the easiest press, one per petal, then the next eight under
//! X, then B, then Y.
use crate::control::ui::{self, PAD, Px};
use crate::gaze::Pad;
use crate::grab::{Look, Paint, TagImg, line, over, rbox, tint};

/// How you pick the character in a petal.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Scheme {
    #[default]
    /// Four face buttons (the Frame's right controller, a gamepad): the button on the
    /// character's side types it.
    Face,
    /// Two sticks and a trigger (Index, Quest and anything else): the right stick picks the
    /// character, the right trigger types it.
    Sticks,
}

impl Scheme {
    pub fn of(p: &Pad) -> Scheme {
        if p.four { Scheme::Face } else { Scheme::Sticks }
    }
}

/// The three character sets, eight petals each, and each petal's four characters by side:
/// top, right, bottom, left (petal 0 is at the top, then clockwise). Between them they hold
/// every printable ASCII character but space, which is its own button.
pub const SETS: [[[char; 4]; 8]; 3] = [
    [['q', 'g', 'e', 'h'], ['z', 'w', 't', 'l'], ['.', 'y', 'a', 'd'], [',', 'b', 'o', 'c'], ['-', 'v', 'i', 'u'], ['/', 'k', 'n', 'm'], ['\'', 'x', 's', 'f'], ['?', 'j', 'r', 'p']],
    [['Q', 'G', 'E', 'H'], ['Z', 'W', 'T', 'L'], [':', 'Y', 'A', 'D'], [';', 'B', 'O', 'C'], ['"', 'V', 'I', 'U'], ['_', 'K', 'N', 'M'], ['@', 'X', 'S', 'F'], ['!', 'J', 'R', 'P']],
    [['#', '(', '1', '9'], ['$', ')', '2', '0'], ['%', '[', '3', '.'], ['^', ']', '4', ':'], ['\\', '{', '5', '+'], ['|', '}', '6', '='], ['`', '<', '7', '*'], ['~', '>', '8', '&']],
];
pub const SET_NAMES: [&str; 3] = ["abc", "ABC", "123"];

/// A stick picks a sector once it's pushed this far, and lets go of it below RELEASE.
const DEAD: f32 = 0.5;
const RELEASE: f32 = 0.35;
/// Degrees a stick can stray past a sector's edge before the next one takes over, so a stick
/// resting on a border doesn't flicker between two.
const STICKY: f32 = 8.0;

/// Which of n sectors the stick v points into (0 at the top, then clockwise), given the one it
/// pointed into last. None in the middle.
pub fn sector(v: [f32; 2], was: Option<usize>, n: usize) -> Option<usize> {
    let r = v[0].hypot(v[1]);
    if r < RELEASE || (r < DEAD && was.is_none()) {
        return None;
    }
    let width = 360.0 / n as f32;
    let deg = v[0].atan2(v[1]).to_degrees().rem_euclid(360.0); // up is 0, right is 90
    if let Some(w) = was {
        let off = (deg - w as f32 * width + 540.0).rem_euclid(360.0) - 180.0;
        if off.abs() <= width / 2.0 + STICKY {
            return Some(w);
        }
    }
    Some(((deg / width).round() as usize) % n)
}

/// What a press does.
#[derive(Clone, PartialEq, Debug)]
pub enum Out {
    /// For kvm.rs `type_text`: characters, "\u{8}" for Backspace, "\n" for Enter.
    Text(String),
    /// A key by its evdev code (the d-pad's arrows), for kvm.rs `strip_key`.
    Key(u16),
    /// Menu or View: close the wheel.
    Close,
}

/// The wheel's state between frames.
#[derive(Clone, Default, Debug)]
pub struct Wheel {
    pub petal: Option<usize>,
    pub slot: Option<usize>, // the right stick's pick (Scheme::Sticks)
    pub set: usize,          // which of SETS shows
    pub scheme: Scheme,
    was: Option<u32>, // last frame's buttons; None until the first frame, so held ones don't count
}

const ARROWS: [(u32, u16); 4] = [(Pad::UP, 103), (Pad::DOWN, 108), (Pad::LEFT, 105), (Pad::RIGHT, 106)];
/// The face buttons in slot order: top, right, bottom, left.
const FACE: [u32; 4] = [Pad::Y, Pad::B, Pad::A, Pad::X];

impl Wheel {
    /// The set showing: held triggers (Face) or trigger and bumper (Sticks) switch to caps or
    /// to numbers and symbols, which wins if both are held.
    pub fn set(p: &Pad) -> usize {
        let (sym, caps) = match Scheme::of(p) {
            Scheme::Face => (Pad::LT, Pad::RT),
            Scheme::Sticks => (Pad::LB, Pad::LT),
        };
        if p.held(sym) {
            2
        } else if p.held(caps) {
            1
        } else {
            0
        }
    }

    /// One frame of the pad: what it typed. A press counts when it goes down, never while held.
    pub fn step(&mut self, p: &Pad) -> Vec<Out> {
        self.petal = sector(p.left, self.petal, 8);
        let scheme = Scheme::of(p);
        (self.set, self.scheme) = (Wheel::set(p), scheme);
        self.slot = if scheme == Scheme::Sticks { sector(p.right, self.slot, 4) } else { None };
        let Some(was) = self.was.replace(p.buttons) else { return vec![] };
        let down = |b: u32| p.held(b) && was & b == 0;
        let mut out = vec![];
        let ch = |slot: usize| self.petal.map(|k| Out::Text(SETS[self.set][k][slot].to_string()));
        match scheme {
            Scheme::Face => {
                out.extend(FACE.iter().enumerate().filter(|(_, b)| down(**b)).filter_map(|(s, _)| ch(s)));
                out.extend(down(Pad::LB).then(|| Out::Text("\u{8}".into())));
                out.extend(down(Pad::RB).then(|| Out::Text(" ".into())));
            }
            Scheme::Sticks => {
                out.extend(self.slot.filter(|_| down(Pad::RT)).and_then(ch));
                out.extend(down(Pad::B).then(|| Out::Text("\u{8}".into())));
                out.extend(down(Pad::A).then(|| Out::Text(" ".into())));
            }
        }
        out.extend(down(Pad::RCLICK).then(|| Out::Text("\n".into())));
        out.extend(ARROWS.iter().filter(|(b, _)| down(*b)).map(|(_, k)| Out::Key(*k)));
        out.extend(down(Pad::CLOSE).then_some(Out::Close));
        out
    }
}

// ------------------------------------------------------------------ drawing

pub const R: f64 = 150.0; // where the petals' centres sit, in ui.rs units
const PETAL: f64 = 44.0; // a petal's radius
const SPREAD: f64 = 21.0; // how far a petal's characters sit from its centre
pub const W: f64 = 2.0 * (R + PETAL + 8.0 + PAD); // room for a chosen petal, which is 8 bigger
const LEGEND: f64 = 44.0; // two lines of controls under the wheel
pub const H: f64 = W + LEGEND;

/// What the wheel is drawn from.
#[derive(Clone, PartialEq, Debug)]
pub struct Shown {
    pub petal: Option<usize>,
    pub slot: Option<usize>,
    pub set: usize,
    pub scheme: Scheme,
    pub theme: u32,
}

fn centre(k: usize, r: f64) -> (f64, f64) {
    let a = (k as f64 * 45.0).to_radians();
    (W / 2.0 + r * a.sin(), W / 2.0 - r * a.cos())
}

/// Where slot s (top, right, bottom, left) sits in a petal centred at (cx, cy).
fn spot((cx, cy): (f64, f64), s: usize, spread: f64) -> (f64, f64) {
    [(cx, cy - spread), (cx + spread, cy), (cx, cy + spread), (cx - spread, cy)][s]
}

fn legend(scheme: Scheme) -> [&'static str; 2] {
    match scheme {
        Scheme::Face => ["LB delete  RB space  RS enter", "LT 123  RT ABC  Menu close"],
        Scheme::Sticks => ["RT type  B delete  A space", "RS enter  LB 123  LT ABC  Menu close"],
    }
}

/// One pixel of the wheel at (x, y) units from its top left. The petal you're on is bigger and
/// outlined in the accent, so it doesn't rely on colour alone.
pub fn pixel(k: &Shown, p: &Paint, ascii: Option<&TagImg>, x: f64, y: f64) -> Px {
    let t = &p.t;
    let d = (x - W / 2.0).hypot(y - W / 2.0) - (W / 2.0 - 1.0);
    let mut out = if y < W { (t.surface, (0.5 - d).clamp(0.0, 1.0)) } else { ([0.0; 3], 0.0) };
    if y >= W - 2.0 {
        let r = rbox(x - W / 2.0, y - (W + LEGEND / 2.0), W / 2.0 - 1.0, LEGEND / 2.0 - 1.0, 8.0);
        out = over(out, (t.surface, (0.5 - r).clamp(0.0, 1.0)));
        for (n, s) in legend(k.scheme).iter().enumerate() {
            let cy = W + LEGEND / 4.0 + n as f64 * LEGEND / 2.0;
            out = over(out, tint(ui::typed(ascii, s, x, y, (W - ui::typed_w(ascii, s)) / 2.0, cy), t.wdim, t.wdim, t.wdim));
        }
        return over(out, (t.border, line(r + 0.5, 0.5)));
    }
    let mid = SET_NAMES[k.set];
    out = over(out, tint(ui::typed(ascii, mid, x, y, (W - ui::typed_w(ascii, mid)) / 2.0, W / 2.0), t.wdim, t.wdim, t.wdim));
    for (n, petal) in SETS[k.set].iter().enumerate() {
        let on = k.petal == Some(n);
        let (r, spread) = if on { (PETAL + 8.0, SPREAD + 4.0) } else { (PETAL, SPREAD) };
        let c = centre(n, R);
        let pd = (x - c.0).hypot(y - c.1) - r;
        if pd > 8.0 {
            continue;
        }
        out = over(out, crate::grab::button(t, &p.acc, if on { Look::Lit } else { Look::Rest }, pd, 6.0, if on { 2.0 } else { 1.0 }));
        for (s, ch) in petal.iter().enumerate() {
            let (sx, sy) = spot(c, s, spread);
            if on && k.slot == Some(s) {
                let sd = (x - sx).hypot(y - sy) - 11.0;
                out = over(out, (p.acc.line, (0.5 - sd).clamp(0.0, 1.0)));
            }
            let g = ch.to_string();
            let ink = if on && k.slot == Some(s) { p.acc.ink } else { t.wtext };
            out = over(out, tint(ui::typed(ascii, &g, x, y, sx - ui::typed_w(ascii, &g) / 2.0, sy), ink, ink, ink));
        }
    }
    over(out, (t.border, line(d + 0.5, 0.5)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(buttons: u32) -> Pad {
        Pad { buttons, four: true, ..Default::default() }
    }

    #[test]
    fn eight_sectors_start_at_the_top_and_go_clockwise() {
        let at = |deg: f32| [deg.to_radians().sin(), deg.to_radians().cos()];
        for k in 0..8 {
            assert_eq!(sector(at(k as f32 * 45.0), None, 8), Some(k), "sector {k}");
            assert_eq!(sector(at(k as f32 * 45.0 + 20.0), None, 8), Some(k), "inside sector {k}");
        }
        assert_eq!(sector(at(350.0), None, 8), Some(0), "just left of the top");
        assert_eq!(sector([0.0, -1.0], None, 4), Some(2), "down is the bottom slot");
        assert_eq!(sector([-1.0, 0.0], None, 4), Some(3), "left is the left slot");
    }

    #[test]
    fn the_middle_picks_nothing_and_a_pick_holds_until_it_lets_go() {
        assert_eq!(sector([0.0, 0.4], None, 8), None, "not pushed far enough yet");
        assert_eq!(sector([0.0, 0.4], Some(0), 8), Some(0), "but enough to keep one");
        assert_eq!(sector([0.0, 0.3], Some(0), 8), None, "let go");
        assert_eq!(sector([0.0, 0.0], None, 8), None);
    }

    #[test]
    fn a_stick_on_a_border_doesnt_flicker() {
        let at = |deg: f32| [deg.to_radians().sin(), deg.to_radians().cos()];
        assert_eq!(sector(at(25.0), Some(0), 8), Some(0), "past the edge by 2.5 degrees: stays");
        assert_eq!(sector(at(29.0), Some(0), 8), Some(0), "by 6.5: stays");
        assert_eq!(sector(at(32.0), Some(0), 8), Some(1), "by 9.5: the next one");
        assert_eq!(sector(at(338.0), Some(0), 8), Some(0), "and the other way round the top");
        assert_eq!(sector(at(20.0), Some(1), 8), Some(1), "coming back from petal 1");
    }

    #[test]
    fn the_sets_hold_every_printable_character() {
        let all: std::collections::BTreeSet<char> = SETS.iter().flatten().flatten().copied().collect();
        for c in '!'..='~' {
            assert!(all.contains(&c), "{c:?} can't be typed");
        }
        for (i, set) in SETS.iter().enumerate() {
            let mut seen: Vec<char> = set.iter().flatten().copied().collect();
            seen.sort();
            let n = seen.len();
            seen.dedup();
            assert_eq!(seen.len(), n, "set {i} has a character twice");
            assert!(seen.iter().all(|c| ui::ASCII.contains(*c)), "set {i} draws from ascii.rgba");
        }
        for (k, petal) in SETS[0].iter().enumerate() {
            for (s, c) in petal.iter().enumerate() {
                if c.is_ascii_lowercase() {
                    assert_eq!(SETS[1][k][s], c.to_ascii_uppercase(), "caps keeps {c} where it is");
                }
            }
        }
        assert_eq!(&SETS[0].iter().map(|p| p[2]).collect::<String>(), "etaoinsr", "the commonest letters under A");
    }

    #[test]
    fn a_face_button_types_its_side_of_the_petal() {
        let mut w = Wheel::default();
        let up = Pad { left: [0.0, 1.0], ..pad(0) };
        assert_eq!(w.step(&up), vec![], "the first frame only learns what's held");
        assert_eq!(w.step(&Pad { buttons: Pad::A, ..up }), vec![Out::Text("e".into())]);
        assert_eq!(w.step(&Pad { buttons: Pad::A, ..up }), vec![], "held isn't pressed again");
        assert_eq!(w.step(&Pad { buttons: Pad::Y, ..up }), vec![Out::Text("q".into())]);
        let right = Pad { left: [1.0, 0.0], ..pad(0) };
        w.step(&right);
        assert_eq!(w.step(&Pad { buttons: Pad::B, ..right }), vec![Out::Text("y".into())], "petal 2 is right, then B");
        w.step(&right);
        assert_eq!(w.step(&Pad { buttons: Pad::X | Pad::RT, ..right }), vec![Out::Text("D".into())], "RT held: caps");
        w.step(&right);
        assert_eq!(w.step(&Pad { buttons: Pad::A | Pad::LT, ..right }), vec![Out::Text("3".into())], "LT held: numbers");
    }

    #[test]
    fn the_other_buttons_edit_and_close() {
        let mut w = Wheel::default();
        w.step(&pad(0));
        assert_eq!(w.step(&pad(Pad::A)), vec![], "no petal, no character");
        w.step(&pad(0));
        assert_eq!(w.step(&pad(Pad::LB)), vec![Out::Text("\u{8}".into())]);
        assert_eq!(w.step(&pad(Pad::RB)), vec![Out::Text(" ".into())]);
        assert_eq!(w.step(&pad(Pad::RCLICK)), vec![Out::Text("\n".into())]);
        assert_eq!(w.step(&pad(Pad::UP | Pad::RIGHT)), vec![Out::Key(103), Out::Key(106)]);
        assert_eq!(w.step(&pad(Pad::CLOSE)), vec![Out::Close]);
    }

    #[test]
    fn a_button_held_when_it_opens_types_nothing() {
        let mut w = Wheel::default();
        let held = Pad { left: [0.0, 1.0], ..pad(Pad::A | Pad::CLOSE) };
        assert_eq!(w.step(&held), vec![]);
        assert_eq!(w.step(&held), vec![]);
    }

    #[test]
    fn two_sticks_pick_and_the_trigger_types() {
        let mut w = Wheel::default();
        let aim = Pad { left: [0.0, -1.0], right: [-1.0, 0.0], four: false, ..Default::default() };
        w.step(&aim);
        assert_eq!((w.petal, w.slot), (Some(4), Some(3)));
        assert_eq!(w.step(&Pad { buttons: Pad::RT, ..aim }), vec![Out::Text("u".into())]);
        w.step(&aim);
        assert_eq!(w.step(&Pad { buttons: Pad::RT | Pad::LT, ..aim }), vec![Out::Text("U".into())], "LT held: caps");
        w.step(&aim);
        assert_eq!(w.step(&Pad { buttons: Pad::Y, ..aim }), vec![], "Y isn't a letter here");
        assert_eq!(w.step(&Pad { buttons: Pad::A, ..aim }), vec![Out::Text(" ".into())]);
        assert_eq!(w.step(&Pad { buttons: Pad::B, ..aim }), vec![Out::Text("\u{8}".into())]);
        let centred = Pad { right: [0.0, 0.0], ..aim };
        w.step(&centred);
        assert_eq!(w.step(&Pad { buttons: Pad::RT, ..centred }), vec![], "no character picked");
    }

    #[test]
    fn the_wheel_fits_its_texture() {
        for k in 0..8 {
            let (x, y) = centre(k, R);
            assert!(x - PETAL - 8.0 >= PAD && x + PETAL + 8.0 <= W - PAD, "petal {k} fits across");
            assert!(y - PETAL - 8.0 >= PAD && y + PETAL + 8.0 <= W - PAD, "petal {k} fits down");
        }
        let (a, b) = (centre(0, R), centre(1, R));
        assert!((a.0 - b.0).hypot(a.1 - b.1) > 2.0 * (PETAL + 8.0), "a chosen petal doesn't touch the next");
    }
}
