//! Volets du système qui n'ont pas d'équivalent dans maxbar (Caster, centre de notifications de Windows).
//!
//! Windows les ouvre toujours sur l'écran principal, au bord de son ancienne barre, même quand on travaille
//! sur un autre écran. maxbar les laisse s'ouvrir puis les pose au même bord de l'écran de la barre voulue.
//! Rien ne permet de lancer une diffusion Miracast sans le volet de Windows : il reste, mais au bon endroit.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE,
    SWP_NOZORDER,
};

use crate::{sys, tasks};

/// Appuie sur `keys` (raccourci du système) et amène le volet qui s'ouvre sur l'écran de `bar`.
pub fn open_on(keys: &'static [VIRTUAL_KEY], bar: HWND) {
    let bar = bar.0 as isize;
    std::thread::spawn(move || {
        let b = HWND(bar as *mut _);
        let before = unsafe { GetForegroundWindow() };
        sys::press_with(keys, crate::winkey::TAG);
        // Le volet prend le premier plan dès qu'il s'ouvre ; il peut se replacer pendant son entrée.
        let start = Instant::now();
        let mut flyout: Option<(HWND, Instant)> = None;
        while start.elapsed() < Duration::from_millis(1500) {
            std::thread::sleep(Duration::from_millis(12));
            let h = match flyout {
                Some((h, seen)) => {
                    if seen.elapsed() > Duration::from_millis(500) {
                        break;
                    }
                    h
                }
                None => {
                    let fg = unsafe { GetForegroundWindow() };
                    if fg.is_invalid() || fg == before || !is_shell(fg) {
                        continue;
                    }
                    flyout = Some((fg, Instant::now()));
                    fg
                }
            };
            unsafe { place(h, b) };
        }
    });
}

/// Fenêtre du shell : volets de ShellHost (paramètres rapides, Caster) et de ShellExperienceHost.
fn is_shell(h: HWND) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    let exe = tasks::exe_path(pid).to_lowercase();
    exe.ends_with("\\shellhost.exe") || exe.ends_with("\\shellexperiencehost.exe")
}

unsafe fn rect_of(m: HMONITOR) -> Option<RECT> {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    GetMonitorInfoW(m, &mut mi).as_bool().then_some(mi.rcMonitor)
}

/// Même écart aux bords droit et bas que sur l'écran d'origine (les volets y sont ancrés).
unsafe fn place(h: HWND, bar: HWND) {
    let (src, dst) = (MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), MonitorFromWindow(bar, MONITOR_DEFAULTTONEAREST));
    let mut r = RECT::default();
    if src == dst || GetWindowRect(h, &mut r).is_err() {
        return;
    }
    let (Some(s), Some(d)) = (rect_of(src), rect_of(dst)) else { return };
    let x = d.right - (s.right - r.left);
    let y = (d.bottom - (s.bottom - r.top)).max(d.top);
    let _ = SetWindowPos(h, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
}
