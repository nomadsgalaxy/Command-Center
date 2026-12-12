//! One headset run that says whether SteamVR gives Command Center the controllers
//! (docs/steamvr-integration.md, "Controller input"). On the Frame only the overlay holding
//! SteamVR's input focus gets controller actions, and only if it carries the Frame's
//! accept_gamepad_focus_vrinput flag (overlay::Flag::VrInputFocus). This puts up three overlays
//! and logs what reaches us while you focus each one:
//!
//!   - "with flag": a panel 1 m ahead, a little left, that carries the flag
//!   - "no flag": the same panel a little right, without it, as the control
//!   - "CC probe": a dashboard tab that carries the flag
//!
//! Each line says whether the hand poses and skeletons are active, and what A, B, X and the right
//! stick read through our own actions. It also logs every event SteamVR's laser sends our
//! overlays (clicks, scrolls, focus), so you can see whether the laser still takes those buttons
//! while we hold focus.
//!
//!   CC_PANELS_SOCKET=cc-hand-probe-test cc-hand-probe [seconds]   (default 180)
//!
//! It's an app of its own (system.generated.cc-hand-probe) with its own manifest in
//! actions/probe, so it can't change cc-panels' bindings. It opens one SteamVR connection for
//! the whole run, which is one binding load, and no control socket.
#![allow(dead_code)]
#[path = "../events.rs"]
mod events;
#[path = "../geometry.rs"]
mod geometry;
#[path = "../ids.rs"]
mod ids;
#[path = "../limits.rs"]
mod limits;
#[path = "../overlay.rs"]
mod overlay;
#[path = "../vr.rs"]
mod vr;

use openvr_sys as sys;
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

static QUIT: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    QUIT.store(true, Relaxed);
}

/// The repository root, worked out from target/<profile>/cc-hand-probe (as cc-panels does).
pub fn root() -> PathBuf {
    let exe = std::fs::read_link("/proc/self/exe").unwrap_or_default();
    exe.ancestors().find(|a| a.ends_with("target")).and_then(|t| t.parent()).map(PathBuf::from).unwrap_or_default()
}

fn handle(path: &str, f: unsafe extern "C" fn(*mut std::os::raw::c_char, *mut u64) -> sys::EVRInputError) -> u64 {
    let p = CString::new(path).unwrap();
    let mut h = 0;
    // SAFETY: f is from SteamVR's IVRInput table, given a live NUL-terminated path and a handle to write.
    unsafe { f(p.as_ptr() as *mut _, &mut h) };
    h
}

/// The probe's actions, all in /actions/hands.
struct Hands {
    set: sys::VRActionSetHandle_t,
    /// Each hand's name, skeleton action and pose action.
    hands: [(&'static str, u64, u64); 2],
    /// A, B and X on the right controller: the laser binds them as home, back and middle click.
    buttons: [(&'static str, u64); 3],
    /// The right stick: the laser scrolls with it.
    stick: u64,
}

impl Hands {
    fn new(manifest: &std::path::Path) -> Option<Hands> {
        let m = CString::new(manifest.to_string_lossy().as_bytes()).ok()?;
        let e = call!(input, SetActionManifestPath, m.as_ptr() as *mut _);
        let input = vr::vr().input;
        let (action, set) = (input.GetActionHandle.unwrap(), input.GetActionSetHandle.unwrap());
        let a = |name: &str| handle(&format!("/actions/hands/in/{name}"), action);
        let h = Hands {
            set: handle("/actions/hands", set),
            hands: [("left", a("hand_left"), a("pose_left")), ("right", a("hand_right"), a("pose_right"))],
            buttons: [("A", a("a")), ("B", a("b")), ("X", a("x"))],
            stick: a("stick"),
        };
        eprintln!("probe: action manifest {}: error {e}", manifest.display());
        (e == 0 && h.set != 0 && h.stick != 0).then_some(h)
    }

    /// Activates the set at priority 0, as cc-panels does: it takes nothing from a game.
    fn update(&self) -> u32 {
        let mut active = sys::VRActiveActionSet_t { ulActionSet: self.set, ..Default::default() };
        call!(input, UpdateActionState, &mut active, size_of::<sys::VRActiveActionSet_t>() as u32, 1)
    }

    /// One line: each hand's pose and skeleton, then the buttons and the stick.
    fn read(&self) -> String {
        let mut out: Vec<String> = self
            .hands
            .iter()
            .map(|&(name, skel, pose)| {
                let mut p: sys::InputPoseActionData_t = Default::default();
                call!(input, GetPoseActionDataRelativeToNow, pose, sys::ETrackingUniverseOrigin_TrackingUniverseStanding, 0.0, &mut p, size_of::<sys::InputPoseActionData_t>() as u32, 0);
                let mut s: sys::InputSkeletalActionData_t = Default::default();
                call!(input, GetSkeletalActionData, skel, &mut s, size_of::<sys::InputSkeletalActionData_t>() as u32);
                format!("{name} pose {} skeleton {}", on(p.bActive), on(s.bActive))
            })
            .collect();
        for &(name, b) in &self.buttons {
            let mut d: sys::InputDigitalActionData_t = Default::default();
            call!(input, GetDigitalActionData, b, &mut d, size_of::<sys::InputDigitalActionData_t>() as u32, 0);
            out.push(format!(
                "{name} {}",
                if !d.bActive {
                    "-"
                } else if d.bState {
                    "down"
                } else {
                    "up"
                }
            ));
        }
        let mut d: sys::InputAnalogActionData_t = Default::default();
        call!(input, GetAnalogActionData, self.stick, &mut d, size_of::<sys::InputAnalogActionData_t>() as u32, 0);
        // a tenth is enough to see the stick move, and keeps a resting stick from printing a line a frame
        out.push(if d.bActive { format!("stick {:.1} {:.1}", d.x, d.y) } else { "stick -".into() });
        out.join(" | ")
    }
}

fn on(active: bool) -> &'static str {
    if active { "ACTIVE" } else { "inactive" }
}

fn event_name(t: u32) -> String {
    match t {
        sys::EVREventType_VREvent_MouseButtonDown => "laser click down".into(),
        sys::EVREventType_VREvent_MouseButtonUp => "laser click up".into(),
        sys::EVREventType_VREvent_ScrollDiscrete | sys::EVREventType_VREvent_ScrollSmooth => "laser scroll".into(),
        sys::EVREventType_VREvent_FocusEnter => "laser enters".into(),
        sys::EVREventType_VREvent_FocusLeave => "laser leaves".into(),
        sys::EVREventType_VREvent_ButtonPress => "button press".into(),
        sys::EVREventType_VREvent_ButtonUnpress => "button release".into(),
        sys::EVREventType_VREvent_DashboardActivated => "dashboard opens".into(),
        sys::EVREventType_VREvent_DashboardDeactivated => "dashboard closes".into(),
        sys::EVREventType_VREvent_OverlayShown => "shown".into(),
        sys::EVREventType_VREvent_OverlayHidden => "hidden".into(),
        sys::EVREventType_VREvent_InputFocusChanged => "input focus changed".into(),
        t => format!("event {t}"),
    }
}

/// A panel 1 m ahead of the head, `aside` metres to its right, facing you.
fn ahead(head: &geometry::Mat, aside: f32) -> geometry::Mat {
    let t = [[1.0, 0.0, 0.0, aside], [0.0, 1.0, 0.0, -0.15], [0.0, 0.0, 1.0, -1.0]];
    geometry::mul(head, &t)
}

fn panel(key: &str, name: &str, picture: &str, width: f32, flags: &[sys::VROverlayFlags]) -> Option<vr::Handle> {
    let h = vr::create_overlay(key, name).map_err(|e| eprintln!("probe: overlay {name}: {e}")).ok()?;
    set_up(h, picture, width, flags);
    Some(h)
}

fn set_up(h: vr::Handle, picture: &str, width: f32, flags: &[sys::VROverlayFlags]) {
    vr::set_from_file(h, picture);
    call!(ov, SetOverlayWidthInMeters, h.0, width);
    call!(ov, SetOverlayInputMethod, h.0, sys::VROverlayInputMethod_Mouse);
    let mut scale = sys::HmdVector2_t { v: [512.0, 512.0] };
    call!(ov, SetOverlayMouseScale, h.0, &mut scale);
    for &f in flags {
        call!(ov, SetOverlayFlag, h.0, f, true);
    }
}

fn main() {
    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(180);
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
    }
    if let Err(e) = vr::init() {
        eprintln!("probe: SteamVR: {e}");
        std::process::exit(1);
    }
    let Some(hands) = Hands::new(&root().join("crates/cc-panels/actions/probe/cc_hand_probe_actions.json")) else {
        vr::shutdown();
        std::process::exit(1);
    };
    let picture = root().join("packaging/command-center.png").to_string_lossy().into_owned();
    let head = vr::head().unwrap_or([[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 1.6], [0.0, 0.0, 1.0, 0.0]]);
    let (interactive, scroll, focus) = (sys::VROverlayFlags_MakeOverlaysInteractiveIfVisible, sys::VROverlayFlags_SendVRDiscreteScrollEvents, overlay::ACCEPT_GAMEPAD_FOCUS_VRINPUT);
    let mut overlays: Vec<(&str, vr::Handle)> = Vec::new();
    for (name, key, aside, flags) in [("with flag", "cc-hand-probe.flag", -0.35, vec![interactive, scroll, focus]), ("no flag", "cc-hand-probe.plain", 0.35, vec![interactive, scroll])] {
        if let Some(h) = panel(key, name, &picture, 0.5, &flags) {
            vr::place(h, &ahead(&head, aside));
            call!(ov, ShowOverlay, h.0);
            overlays.push((name, h));
        }
    }
    match vr::create_dashboard_overlay("cc-hand-probe.tab", "CC probe") {
        Ok((main, thumb)) => {
            set_up(main, &picture, 1.0, &[scroll, focus]);
            vr::set_from_file(thumb, &picture);
            overlays.push(("CC probe tab", main));
        }
        Err(e) => eprintln!("probe: dashboard tab: {e}"),
    }
    println!("probe: {} overlays up. Laser-click 'with flag', then 'no flag', then open the dashboard on the CC probe tab, pressing A, B, X and the right stick each time.", overlays.len());

    let start = Instant::now();
    let end = start + Duration::from_secs(secs);
    let (mut last, mut next_print) = (String::new(), start);
    while !QUIT.load(Relaxed) && Instant::now() < end {
        let t = start.elapsed().as_secs_f32();
        let err = hands.update();
        for &(name, h) in &overlays {
            let mut e: sys::VREvent_t = Default::default();
            while call!(ov, PollNextOverlayEvent, h.0, &mut e, size_of::<sys::VREvent_t>() as u32) {
                if e.eventType != sys::EVREventType_VREvent_MouseMove {
                    println!("{t:7.2}  {name}: {}", event_name(e.eventType));
                }
            }
        }
        let mut e: sys::VREvent_t = Default::default();
        while call!(sys, PollNextEvent, &mut e, size_of::<sys::VREvent_t>() as u32) {
            if matches!(e.eventType, sys::EVREventType_VREvent_DashboardActivated | sys::EVREventType_VREvent_DashboardDeactivated | sys::EVREventType_VREvent_InputFocusChanged) {
                println!("{t:7.2}  SteamVR: {}", event_name(e.eventType));
            }
        }
        // Every change, and once every 5 s so a quiet stretch still shows it's running.
        let now = hands.read() + &if err == 0 { String::new() } else { format!(" | UpdateActionState error {err}") };
        if now != last || Instant::now() >= next_print {
            println!("{t:7.2}  {now}");
            last = now;
            next_print = Instant::now() + Duration::from_secs(5);
        }
        std::thread::sleep(Duration::from_millis(11));
    }
    vr::shutdown();
}
