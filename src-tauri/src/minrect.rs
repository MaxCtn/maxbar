//! Animation de réduction et de restauration des fenêtres : elle part de l'icône de l'app dans maxbar.
//!
//! Quand une fenêtre se réduit ou revient, Windows demande aux shells où se trouve son bouton
//! (HSHELL_GETMINRECT) et anime la fenêtre vers ce rectangle. Explorer répond d'abord, avec la position
//! dans sa barre des tâches cachée en bas de l'écran ; une fenêtre inscrite par RegisterShellHookWindow
//! passe après lui et peut corriger la réponse. Sans ça, les fenêtres filent vers le bas.

use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::sync::Mutex;

use serde::Deserialize;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DeregisterShellHookWindow, DispatchMessageW, GetMessageW, RegisterClassW,
    RegisterShellHookWindow, RegisterWindowMessageW, TranslateMessage, HSHELL_GETMINRECT, MSG, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::appbar;

/// Ce que pointe le lParam de HSHELL_GETMINRECT. Contrairement au SHELLHOOKINFO documenté, le rectangle
/// y est en entiers 16 bits (constaté sur Windows 11 : `9E 00 36 04 9F 00 66 04` = 158, 1078, 159, 1126).
#[repr(C)]
struct MinRect {
    hwnd: HWND,
    left: i16,
    top: i16,
    right: i16,
    bottom: i16,
}

/// Bouton d'une app dans la barre, en px CSS relatifs à la fenêtre (envoyé par l'interface).
#[derive(Deserialize, Clone)]
pub struct Button {
    key: String,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// Boutons de chaque barre (étiquette de sa fenêtre -> boutons).
static BUTTONS: Mutex<Option<HashMap<String, Vec<Button>>>> = Mutex::new(None);
/// Fenêtre -> clé de son app (celle de son bouton).
static WINDOWS: Mutex<Option<HashMap<isize, String>>> = Mutex::new(None);
static HOOK: AtomicIsize = AtomicIsize::new(0);
static SHELLHOOK: AtomicU32 = AtomicU32::new(0);

pub fn set_buttons(label: &str, buttons: Vec<Button>) {
    BUTTONS.lock().unwrap().get_or_insert_with(HashMap::new).insert(label.to_string(), buttons);
}

pub fn set_windows(windows: HashMap<isize, String>) {
    *WINDOWS.lock().unwrap() = Some(windows);
}

/// Rectangle écran du bouton de la fenêtre `h` : dans la barre de son écran, sinon dans la barre
/// principale. None pour une fenêtre sans bouton, ou quand ces barres sont cachées : la réponse
/// d'Explorer convient alors.
fn target(h: isize) -> Option<RECT> {
    let key = WINDOWS.lock().unwrap().as_ref()?.get(&h)?.clone();
    let here = appbar::label_on(&appbar::monitor_key(HWND(h as *mut _)));
    let labels = here.into_iter().chain(std::iter::once(appbar::MAIN.to_string()));
    for label in labels {
        let button = {
            let guard = BUTTONS.lock().unwrap();
            guard.as_ref().and_then(|all| all.get(&label)).and_then(|list| list.iter().find(|b| b.key == key).cloned())
        };
        if let Some(b) = button {
            if let Some(rc) = appbar::to_screen(&label, b.x, b.y, b.w, b.h) {
                return Some(rc);
            }
        }
    }
    None
}

pub fn start() {
    std::thread::spawn(|| unsafe { run() });
}

pub fn stop() {
    let h = HWND(HOOK.swap(0, Relaxed) as *mut _);
    if !h.is_invalid() {
        unsafe {
            let _ = DeregisterShellHookWindow(h);
        }
    }
}

unsafe fn run() {
    let Ok(module) = GetModuleHandleW(None) else { return };
    let instance = HINSTANCE(module.0);
    let class = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        lpszClassName: w!("maxbar-minrect"),
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        return;
    }
    let Ok(h) = CreateWindowExW(
        WS_EX_TOOLWINDOW,
        w!("maxbar-minrect"),
        PCWSTR::null(),
        WS_POPUP,
        0,
        0,
        0,
        0,
        None,
        None,
        Some(instance),
        None,
    ) else {
        return;
    };
    SHELLHOOK.store(RegisterWindowMessageW(w!("SHELLHOOK")), Relaxed);
    HOOK.store(h.0 as isize, Relaxed);
    let _ = RegisterShellHookWindow(h);
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != 0 && msg == SHELLHOOK.load(Relaxed) && wp.0 as u32 == HSHELL_GETMINRECT && lp.0 != 0 {
        let info = &mut *(lp.0 as *mut MinRect);
        let Some(rc) = target(info.hwnd.0 as isize) else { return LRESULT(0) };
        (info.left, info.top, info.right, info.bottom) =
            (rc.left as i16, rc.top as i16, rc.right as i16, rc.bottom as i16);
        return LRESULT(1);
    }
    DefWindowProcW(h, msg, wp, lp)
}
