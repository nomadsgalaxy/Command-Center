//! The daisy wheel: typing by flicking a stick instead of aiming the laser at every key. The
//! first flick picks one of eight petals, and the second flick picks one of the petal's four
//! characters (the one on that side) and types it.
//!
//! Why flicks, and why through the laser: an OpenVR overlay app on the Frame gets no controller
//! input from its own action sets. The hand-tracking probe (2026-12-12) bound pose and skeleton
//! actions on /user/hand/* at priority 0 and they stayed inactive, which is why gaze.rs only
//! reads the head. What an overlay does get is what SteamVR's laser mouse sends the overlay the
//! laser is on: its scrolls (SteamVR's own binding puts scrolling on both thumbsticks) and its
//! left, right and middle clicks. A scroll doesn't say which stick, and there's no fourth button,
//! so a petal's character can't be a face button. It's a second flick of the same stick.
//!
//! osk.rs opens it from the key strip, feeds it the laser's events from the wheel and from its
//! panel, and owns its overlay. This file has no SteamVR in it: the layout, the flick maths,
//! what each input types, and how the wheel is drawn.
//!
//! The layout is ours, not Big Picture's. Letters go by how often they come up in English: the
//! eight commonest sit at the bottom of each petal, then the next eight on the left, then right,
//! then top.
use crate::control::ui::{self, BTN_H, PAD, Px};
use crate::grab::{Look, Paint, TagImg, line, over, rbox, tint};
use std::time::{Duration, Instant};

/// The three character sets, eight petals each, and each petal's four characters by side: top,
/// right, bottom, left (petal 0 is at the top, then clockwise). Between them they hold every
/// printable ASCII character but space, which is its own button.
pub const SETS: [[[char; 4]; 8]; 3] = [
    [['q', 'g', 'e', 'h'], ['z', 'w', 't', 'l'], ['.', 'y', 'a', 'd'], [',', 'b', 'o', 'c'], ['-', 'v', 'i', 'u'], ['/', 'k', 'n', 'm'], ['\'', 'x', 's', 'f'], ['?', 'j', 'r', 'p']],
    [['Q', 'G', 'E', 'H'], ['Z', 'W', 'T', 'L'], [':', 'Y', 'A', 'D'], [';', 'B', 'O', 'C'], ['"', 'V', 'I', 'U'], ['_', 'K', 'N', 'M'], ['@', 'X', 'S', 'F'], ['!', 'J', 'R', 'P']],
    [['#', '(', '1', '9'], ['$', ')', '2', '0'], ['%', '[', '3', '.'], ['^', ']', '4', ':'], ['\\', '{', '5', '+'], ['|', '}', '6', '='], ['`', '<', '7', '*'], ['~', '>', '8', '&']],
];
pub const SET_NAMES: [&str; 3] = ["abc", "ABC", "123"];

/// A flick ends when the scrolls stop for this long. SteamVR sends a discrete scroll about every
/// 80 ms while a stick is held over, so this is a little over two of those.
pub const SETTLE: Duration = Duration::from_millis(200);
/// Which way a scroll's y counts as up. A guess until it's seen in the headset: flip it if the
/// lit petal goes the opposite way to the stick.
pub const UP: f32 = 1.0;
/// The same for x and right.
pub const RIGHT: f32 = 1.0;

/// Which of n sectors the vector v points into, 0 at the top, then clockwise. None for no
/// direction at all.
pub fn sector(v: [f32; 2], n: usize) -> Option<usize> {
    if v[0] == 0.0 && v[1] == 0.0 {
        return None;
    }
    let width = 360.0 / n as f32;
    let deg = v[0].atan2(v[1]).to_degrees().rem_euclid(360.0); // up is 0, right is 90
    Some(((deg / width).round() as usize) % n)
}

/// What the wheel's buttons do: its row of buttons under the petals (laser clicks), and the
/// laser's right and middle clicks as shortcuts.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act {
    Set(usize),
    Space,
    Erase, // a chosen petal lets go first, then it's Backspace
    Enter,
    Close,
}

/// The row under the petals, left to right.
pub const ROW: [(&str, Act); 7] = [("abc", Act::Set(0)), ("ABC", Act::Set(1)), ("123", Act::Set(2)), ("Space", Act::Space), ("Erase", Act::Erase), ("Enter", Act::Enter), ("Close", Act::Close)];

/// What it does with them.
#[derive(Clone, PartialEq, Debug)]
pub enum Out {
    /// For kvm.rs `type_text`: characters, "\u{8}" for Backspace, "\n" for Enter.
    Text(String),
    Close,
}

/// The wheel's state between events.
#[derive(Clone, Default, Debug)]
pub struct Wheel {
    pub petal: Option<usize>, // the first flick's pick
    pub set: usize,           // which of SETS shows; ABC goes back to abc after one character
    aim: [f32; 2],            // the scrolls of the flick under way, added up
    last: Option<Instant>,    // when its last scroll came
}

impl Wheel {
    /// Where the flick under way points: a petal, or a character's side once a petal's chosen.
    pub fn aiming(&self) -> Option<usize> {
        self.last.and_then(|_| sector(self.aim, if self.petal.is_some() { 4 } else { 8 }))
    }

    /// A scroll from the laser (either stick, it can't tell).
    pub fn scroll(&mut self, dx: f32, dy: f32, now: Instant) {
        self.aim = [self.aim[0] + dx * RIGHT, self.aim[1] + dy * UP];
        self.last = Some(now);
    }

    /// Ends a flick once its scrolls have settled. The first picks a petal, the second types.
    pub fn tick(&mut self, now: Instant) -> Option<Out> {
        let last = self.last?;
        if now.duration_since(last) < SETTLE {
            return None;
        }
        let at = self.aiming();
        (self.aim, self.last) = ([0.0; 2], None);
        match (self.petal, at) {
            (_, None) => None,
            (None, Some(p)) => {
                self.petal = Some(p);
                None
            }
            (Some(p), Some(side)) => {
                self.petal = None;
                let c = SETS[self.set][p][side];
                if self.set == 1 {
                    self.set = 0; // capitals are for one character, like a phone's shift
                }
                Some(Out::Text(c.to_string()))
            }
        }
    }

    pub fn act(&mut self, a: Act) -> Option<Out> {
        match a {
            Act::Set(s) => {
                self.set = s;
                None
            }
            Act::Erase if self.petal.is_some() => {
                self.petal = None;
                None
            }
            Act::Erase => Some(Out::Text("\u{8}".into())),
            Act::Space => Some(Out::Text(" ".into())),
            Act::Enter => Some(Out::Text("\n".into())),
            Act::Close => Some(Out::Close),
        }
    }
}

// ------------------------------------------------------------------ drawing

pub const R: f64 = 160.0; // where the petals' centres sit, in ui.rs units
const PETAL: f64 = 44.0; // a petal's radius
const SPREAD: f64 = 21.0; // how far a petal's characters sit from its centre
pub const W: f64 = 2.0 * (R + PETAL + 8.0 + PAD); // room for a lit petal, which is 8 bigger
const BTN: f64 = 56.0; // a row button's width
const ROW_GAP: f64 = 4.0;
const ROW_Y: f64 = W + PAD + BTN_H / 2.0; // the row's middle
pub const H: f64 = W + 2.0 * PAD + BTN_H;

/// What the wheel is drawn from.
#[derive(Clone, PartialEq, Debug)]
pub struct Shown {
    pub petal: Option<usize>,
    pub aiming: Option<usize>,
    pub set: usize,
    pub hover: Option<usize>, // a row button under the laser
    pub theme: u32,
}

impl Shown {
    pub fn of(w: &Wheel, hover: Option<usize>, theme: u32) -> Shown {
        Shown { petal: w.petal, aiming: w.aiming(), set: w.set, hover, theme }
    }
}

fn span(b: usize) -> (f64, f64) {
    let x0 = (W - (ROW.len() as f64 * BTN + (ROW.len() - 1) as f64 * ROW_GAP)) / 2.0 + b as f64 * (BTN + ROW_GAP);
    (x0, x0 + BTN)
}

/// The row button at (x, y), in units from the top left.
pub fn hit(x: f64, y: f64) -> Option<usize> {
    ((y - ROW_Y).abs() <= BTN_H / 2.0).then(|| (0..ROW.len()).find(|&b| (span(b).0..=span(b).1).contains(&x))).flatten()
}

fn centre(k: usize, r: f64) -> (f64, f64) {
    let a = (k as f64 * 45.0).to_radians();
    (W / 2.0 + r * a.sin(), W / 2.0 - r * a.cos())
}

/// Where side s (top, right, bottom, left) sits in a petal centred at (cx, cy).
fn spot((cx, cy): (f64, f64), s: usize, spread: f64) -> (f64, f64) {
    [(cx, cy - spread), (cx + spread, cy), (cx, cy + spread), (cx - spread, cy)][s]
}

/// One pixel of the wheel at (x, y) units from its top left. The chosen petal is bigger and
/// solid, and what the stick points at is outlined, so neither relies on colour alone.
pub fn pixel(k: &Shown, p: &Paint, ascii: Option<&TagImg>, x: f64, y: f64) -> Px {
    let t = &p.t;
    if y >= W {
        let r = rbox(x - W / 2.0, y - (W + H) / 2.0, W / 2.0 - 1.0, (H - W) / 2.0 - 1.0, 8.0);
        let mut out = (t.surface, (0.5 - r).clamp(0.0, 1.0));
        for (b, (label, act)) in ROW.iter().enumerate() {
            let (x0, x1) = span(b);
            if x < x0 - 7.0 || x > x1 + 7.0 {
                continue;
            }
            let look = if *act == Act::Set(k.set) {
                Look::Carry
            } else if k.hover == Some(b) {
                Look::Lit
            } else {
                Look::Rest
            };
            out = over(out, ui::button(p, look, (x0, x1), x, y, ROW_Y));
            let ink = if look == Look::Carry { p.acc.ink } else { t.wtext };
            out = over(out, tint(ui::typed(ascii, label, x, y, (x0 + x1 - ui::typed_w(ascii, label)) / 2.0, ROW_Y), ink, ink, ink));
        }
        return over(out, (t.border, line(r + 0.5, 0.5)));
    }
    let d = (x - W / 2.0).hypot(y - W / 2.0) - (W / 2.0 - 1.0);
    let mut out = (t.surface, (0.5 - d).clamp(0.0, 1.0));
    let mid = SET_NAMES[k.set];
    out = over(out, tint(ui::typed(ascii, mid, x, y, (W - ui::typed_w(ascii, mid)) / 2.0, W / 2.0), t.wdim, t.wdim, t.wdim));
    for (n, petal) in SETS[k.set].iter().enumerate() {
        let chosen = k.petal == Some(n);
        let aimed = k.petal.is_none() && k.aiming == Some(n);
        let big = chosen || aimed;
        let (r, spread) = if big { (PETAL + 8.0, SPREAD + 4.0) } else { (PETAL, SPREAD) };
        let c = centre(n, R);
        let pd = (x - c.0).hypot(y - c.1) - r;
        if pd > 8.0 {
            continue;
        }
        let look = if chosen {
            Look::Carry
        } else if aimed {
            Look::Lit
        } else {
            Look::Rest
        };
        out = over(out, crate::grab::button(t, &p.acc, look, pd, 6.0, if big { 2.0 } else { 1.0 }));
        for (s, ch) in petal.iter().enumerate() {
            let (sx, sy) = spot(c, s, spread);
            let side = chosen && k.aiming == Some(s);
            if side {
                let sd = (x - sx).hypot(y - sy) - 11.0;
                out = over(out, (t.surface, (0.5 - sd).clamp(0.0, 1.0)));
                out = over(out, (t.wtext, line(sd + 1.0, 1.0)));
            }
            let g = ch.to_string();
            let ink = if chosen && !side { p.acc.ink } else { t.wtext };
            out = over(out, tint(ui::typed(ascii, &g, x, y, sx - ui::typed_w(ascii, &g) / 2.0, sy), ink, ink, ink));
        }
    }
    over(out, (t.border, line(d + 0.5, 0.5)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A flick toward v: a few scrolls 80 ms apart, as SteamVR sends them, then settled.
    fn flick(w: &mut Wheel, v: [f32; 2], t: &mut Instant) -> Option<Out> {
        for _ in 0..3 {
            w.scroll(v[0] * RIGHT, v[1] * UP, *t);
            *t += Duration::from_millis(80);
            assert_eq!(w.tick(*t), None, "not settled while the scrolls keep coming");
        }
        *t += SETTLE;
        w.tick(*t)
    }

    #[test]
    fn sectors_start_at_the_top_and_go_clockwise() {
        let at = |deg: f32| [deg.to_radians().sin(), deg.to_radians().cos()];
        for k in 0..8 {
            assert_eq!(sector(at(k as f32 * 45.0), 8), Some(k), "sector {k}");
            assert_eq!(sector(at(k as f32 * 45.0 + 20.0), 8), Some(k), "inside sector {k}");
        }
        assert_eq!(sector(at(350.0), 8), Some(0), "just left of the top");
        assert_eq!(sector([0.0, -1.0], 4), Some(2), "down is the bottom side");
        assert_eq!(sector([-1.0, 0.0], 4), Some(3), "left is the left side");
        assert_eq!(sector([1.0, 1.0], 8), Some(1), "a discrete notch on both axes is a diagonal");
        assert_eq!(sector([0.0, 0.0], 8), None);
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
        assert_eq!(&SETS[0].iter().map(|p| p[2]).collect::<String>(), "etaoinsr", "the commonest letters at the bottom");
    }

    #[test]
    fn two_flicks_type_a_character() {
        let (mut w, mut t) = (Wheel::default(), Instant::now());
        assert_eq!(flick(&mut w, [1.0, 0.0], &mut t), None, "the first picks a petal");
        assert_eq!(w.petal, Some(2), "right is petal 2");
        assert_eq!(flick(&mut w, [0.0, -1.0], &mut t), Some(Out::Text("a".into())), "then down types its bottom character");
        assert_eq!(w.petal, None, "and it's ready for the next");
        flick(&mut w, [0.0, 1.0], &mut t);
        assert_eq!(flick(&mut w, [-1.0, 0.0], &mut t), Some(Out::Text("h".into())), "top petal, left side");
    }

    #[test]
    fn it_shows_where_the_flick_points_before_it_settles() {
        let (mut w, t) = (Wheel::default(), Instant::now());
        assert_eq!(w.aiming(), None);
        w.scroll(-RIGHT, UP, t);
        assert_eq!(w.aiming(), Some(7), "up and left, of eight petals");
        w.tick(t + SETTLE);
        assert_eq!((w.petal, w.aiming()), (Some(7), None));
        w.scroll(0.0, -UP, t + SETTLE * 2);
        assert_eq!(w.aiming(), Some(2), "of four sides now");
    }

    #[test]
    fn capitals_are_for_one_character_and_numbers_stay() {
        let (mut w, mut t) = (Wheel::default(), Instant::now());
        w.act(Act::Set(1));
        flick(&mut w, [0.0, 1.0], &mut t);
        assert_eq!(flick(&mut w, [0.0, -1.0], &mut t), Some(Out::Text("E".into())));
        assert_eq!(w.set, 0, "back to lowercase");
        w.act(Act::Set(2));
        flick(&mut w, [0.0, 1.0], &mut t);
        assert_eq!(flick(&mut w, [0.0, -1.0], &mut t), Some(Out::Text("1".into())));
        flick(&mut w, [1.0, 0.0], &mut t);
        assert_eq!(flick(&mut w, [0.0, -1.0], &mut t), Some(Out::Text("3".into())), "still numbers");
    }

    #[test]
    fn the_buttons_edit_and_delete_lets_go_of_a_petal_first() {
        let (mut w, mut t) = (Wheel::default(), Instant::now());
        assert_eq!(w.act(Act::Erase), Some(Out::Text("\u{8}".into())));
        flick(&mut w, [0.0, 1.0], &mut t);
        assert_eq!(w.act(Act::Erase), None, "a chosen petal lets go instead");
        assert_eq!(w.petal, None);
        assert_eq!(w.act(Act::Space), Some(Out::Text(" ".into())));
        assert_eq!(w.act(Act::Enter), Some(Out::Text("\n".into())));
        assert_eq!(w.act(Act::Close), Some(Out::Close));
    }

    #[test]
    fn nothing_happens_without_a_flick() {
        let (mut w, t) = (Wheel::default(), Instant::now());
        assert_eq!(w.tick(t + SETTLE * 10), None);
        w.scroll(0.0, 0.0, t);
        assert_eq!(w.tick(t + SETTLE), None, "a scroll with no direction");
        assert_eq!(w.petal, None);
    }

    #[test]
    fn the_wheel_and_its_row_fit_their_texture() {
        for k in 0..8 {
            let (x, y) = centre(k, R);
            assert!(x - PETAL - 8.0 >= PAD && x + PETAL + 8.0 <= W - PAD, "petal {k} fits across");
            assert!(y - PETAL - 8.0 >= PAD && y + PETAL + 8.0 <= W - PAD, "petal {k} fits down");
        }
        let (a, b) = (centre(0, R), centre(1, R));
        assert!((a.0 - b.0).hypot(a.1 - b.1) > 2.0 * (PETAL + 8.0), "a lit petal doesn't touch the next");
        assert!(span(0).0 >= PAD && span(ROW.len() - 1).1 <= W - PAD, "the row fits");
        for b in 0..ROW.len() {
            let (x0, x1) = span(b);
            assert_eq!(hit((x0 + x1) / 2.0, ROW_Y), Some(b));
        }
        assert_eq!(hit(span(0).1 + ROW_GAP / 2.0, ROW_Y), None, "between buttons");
        assert_eq!(hit(W / 2.0, W / 2.0), None, "the petals aren't buttons");
    }
}
