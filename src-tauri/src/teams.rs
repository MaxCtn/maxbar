//! Appels Teams entrants dans l'îlot : photo de la personne qui appelle, décrocher, refuser.
//!
//! Teams affiche un appel entrant dans une petite fenêtre à lui (pas une notification Windows), lisible par
//! UI Automation comme pour un lecteur d'écran : nom de la personne, boutons « Accepter » et « Refuser ».
//! Quand une petite fenêtre de Teams apparaît, on y cherche ces deux boutons. S'ils y sont, l'appel passe dans
//! l'îlot ; une fois l'îlot affiché, la fenêtre de Teams sort de l'écran (elle reste ouverte, ses boutons
//! marchent toujours) et revient à sa place si l'îlot ne peut pas s'afficher. Décrocher ou refuser depuis
//! l'îlot appuie sur le bouton de Teams.
//!
//! La structure exacte de cette fenêtre n'est pas documentée : chaque fenêtre examinée est décrite dans
//! `%APPDATA%\maxbar\teams.log` pour ajuster la détection.

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::Write;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use serde::Serialize;
use tauri::AppHandle;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    SRCCOPY,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern, SetWinEventHook, TreeScope_Descendants,
    HWINEVENTHOOK, UIA_ButtonControlTypeId, UIA_ImageControlTypeId, UIA_InvokePatternId, UIA_TextControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetAncestor, GetMessageW, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsWindow,
    IsWindowVisible, KillTimer, PeekMessageW, PostThreadMessageW, SetTimer, SetWindowPos, TranslateMessage,
    CHILDID_SELF, EVENT_OBJECT_SHOW, GA_ROOT, GWL_STYLE, MSG, OBJID_WINDOW, PM_NOREMOVE, SWP_NOACTIVATE, SWP_NOSIZE,
    SWP_NOZORDER, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_TIMER, WM_USER, WS_CHILD,
};

use crate::{appbar, publish, tasks};

const MSG_SHOWN: u32 = WM_APP + 1;
const MSG_ACCEPT: u32 = WM_APP + 2;
const MSG_DECLINE: u32 = WM_APP + 3;
const MSG_RESTORE: u32 = WM_APP + 4;
/// Nouvel examen d'une fenêtre : Teams la remplit après l'avoir affichée, et Chromium n'expose son contenu
/// qu'une fois l'accessibilité réveillée par une première lecture.
const T_RETRY: usize = 1;
/// Fin de l'appel (fenêtre fermée ou cachée).
const T_WATCH: usize = 2;
/// Premier examen après l'animation d'arrivée de la fenêtre : la photo est copiée depuis l'écran.
const RETRIES_MS: [u32; 5] = [450, 900, 1500, 2400, 3500];

static THREAD: AtomicU32 = AtomicU32::new(0);
static APP: OnceLock<AppHandle> = OnceLock::new();
/// Fenêtre d'appel affichée dans l'îlot.
static CALL: AtomicIsize = AtomicIsize::new(0);

/// Appel publié vers l'interface (sujet "call").
#[derive(Serialize, Clone, PartialEq)]
struct Call {
    id: isize,
    caller: String,
    /// Photo de la personne (PNG en data URL), si Teams en affiche une.
    avatar: Option<String>,
    video: bool,
}

/// Fenêtre de Teams en cours d'examen et nombre d'essais déjà faits.
struct Pending {
    hwnd: isize,
    tries: usize,
}

struct State {
    uia: Option<IUIAutomation>,
    pending: Option<Pending>,
    /// Position d'origine de la fenêtre de Teams sortie de l'écran.
    moved: Option<(isize, RECT)>,
    /// Processus déjà identifiés : Teams ou non.
    teams_pids: HashMap<u32, bool>,
    /// Fenêtres déjà décrites dans le journal.
    logged: Vec<isize>,
}

pub fn start(app: AppHandle) {
    let _ = APP.set(app);
    let _ = std::thread::Builder::new().name("teams-calls".into()).spawn(run);
}

/// L'îlot affiche l'appel : la fenêtre de Teams peut quitter l'écran.
#[tauri::command]
pub fn call_shown(id: isize) {
    post(MSG_SHOWN, id);
}

/// Décrocher (`accept`) ou refuser (`decline`) l'appel affiché dans l'îlot ; `show` remet la fenêtre de Teams.
#[tauri::command]
pub fn call_action(id: isize, action: String) {
    let msg = match action.as_str() {
        "accept" => MSG_ACCEPT,
        "decline" => MSG_DECLINE,
        _ => MSG_RESTORE,
    };
    post(msg, id);
}

fn post(msg: u32, id: isize) {
    let thread = THREAD.load(Relaxed);
    if thread != 0 {
        unsafe {
            let _ = PostThreadMessageW(thread, msg, WPARAM(id as usize), LPARAM(0));
        }
    }
}

thread_local! {
    static STATE: std::cell::RefCell<State> = std::cell::RefCell::new(State {
        uia: None,
        pending: None,
        moved: None,
        teams_pids: HashMap::new(),
        logged: Vec::new(),
    });
}

fn run() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        THREAD.store(GetCurrentThreadId(), Relaxed);
        let uia: Option<IUIAutomation> = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok();
        STATE.with(|s| s.borrow_mut().uia = uia);
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hook: HWINEVENTHOOK = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_show), 0, 0, flags);
        if hook.is_invalid() {
            return;
        }
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            match msg.message {
                WM_TIMER if msg.hwnd.is_invalid() => on_timer(msg.wParam.0),
                MSG_SHOWN => hide_popup(msg.wParam.0 as isize),
                MSG_ACCEPT => press(msg.wParam.0 as isize, true),
                MSG_DECLINE => press(msg.wParam.0 as isize, false),
                MSG_RESTORE => restore_popup(),
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

/// Minuteries du thread (sans fenêtre) : identifiant renvoyé par SetTimer.
static TIMERS: Mutex<[usize; 3]> = Mutex::new([0; 3]);

fn set_timer(kind: usize, ms: u32) {
    let mut timers = TIMERS.lock().unwrap();
    unsafe {
        if timers[kind] != 0 {
            let _ = KillTimer(None, timers[kind]);
        }
        timers[kind] = SetTimer(None, 0, ms, None);
    }
}

fn kill_timer(kind: usize) {
    let mut timers = TIMERS.lock().unwrap();
    if timers[kind] != 0 {
        unsafe {
            let _ = KillTimer(None, timers[kind]);
        }
        timers[kind] = 0;
    }
}

fn on_timer(id: usize) {
    let timers = *TIMERS.lock().unwrap();
    if id == timers[T_RETRY] {
        kill_timer(T_RETRY);
        examine();
    } else if id == timers[T_WATCH] {
        let h = HWND(CALL.load(Relaxed) as *mut c_void);
        // Fenêtre fermée ou cachée : l'appel est décroché, refusé ou manqué.
        if h.is_invalid() || unsafe { !IsWindow(Some(h)).as_bool() || !IsWindowVisible(h).as_bool() } {
            end_call();
        }
    }
}

unsafe extern "system" fn on_show(
    _hook: HWINEVENTHOOK,
    _event: u32,
    h: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || h.is_invalid() {
        return;
    }
    if GetAncestor(h, GA_ROOT) != h || GetWindowLongPtrW(h, GWL_STYLE) as u32 & WS_CHILD.0 != 0 {
        return;
    }
    if !is_teams(h) {
        return;
    }
    if !popup_sized(h) {
        note_window(h);
        return;
    }
    STATE.with(|s| s.borrow_mut().pending = Some(Pending { hwnd: h.0 as isize, tries: 0 }));
    set_timer(T_RETRY, RETRIES_MS[0]);
}

/// Fenêtre d'un processus Teams (nouveau Teams `ms-teams.exe` ou classique `teams.exe`).
fn is_teams(h: HWND) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if pid == 0 {
        return false;
    }
    STATE.with(|s| {
        *s.borrow_mut().teams_pids.entry(pid).or_insert_with(|| {
            let exe = tasks::exe_path(pid).to_lowercase();
            exe.ends_with("\\ms-teams.exe") || exe.ends_with("\\teams.exe")
        })
    })
}

/// Taille d'une notification, pas de la fenêtre principale (dont l'arbre d'accessibilité est énorme).
fn popup_sized(h: HWND) -> bool {
    let mut r = RECT::default();
    if unsafe { GetWindowRect(h, &mut r) }.is_err() {
        return false;
    }
    let (w, ht) = (r.right - r.left, r.bottom - r.top);
    (150..=820).contains(&w) && (60..=560).contains(&ht)
}

/// Ce que contient une fenêtre de Teams, lu par UI Automation.
#[derive(Default)]
struct Found {
    accept: Option<IUIAutomationElement>,
    accept_video: Option<IUIAutomationElement>,
    decline: Option<IUIAutomationElement>,
    texts: Vec<String>,
    root_name: String,
    avatar: Option<RECT>,
    dump: Vec<String>,
}

fn lower(s: &str) -> String {
    s.to_lowercase()
}

fn has_any(s: &str, words: &[&str]) -> bool {
    words.iter().any(|w| s.contains(w))
}

const ACCEPT: &[&str] = &["accepter", "accept", "répondre", "repondre", "answer", "décrocher", "decrocher"];
const DECLINE: &[&str] = &["refuser", "decline", "rejeter", "reject", "ignorer", "raccrocher"];
const VIDEO: &[&str] = &["vidéo", "video", "caméra", "camera"];

fn read(uia: &IUIAutomation, h: HWND) -> Option<Found> {
    unsafe {
        let root = uia.ElementFromHandle(h).ok()?;
        let mut f = Found { root_name: root.CurrentName().map(|b| b.to_string()).unwrap_or_default(), ..Default::default() };
        let all = root.FindAll(TreeScope_Descendants, &uia.CreateTrueCondition().ok()?).ok()?;
        let mut best_img = 0;
        for i in 0..all.Length().unwrap_or(0).min(400) {
            let Ok(e) = all.GetElement(i) else { continue };
            let kind = e.CurrentControlType().unwrap_or_default();
            let name = e.CurrentName().map(|b| b.to_string()).unwrap_or_default();
            let rect = e.CurrentBoundingRectangle().unwrap_or_default();
            if f.dump.len() < 80 {
                f.dump.push(format!(
                    "  type={} name={:?} rect={},{},{},{}",
                    kind.0, name, rect.left, rect.top, rect.right, rect.bottom
                ));
            }
            let low = lower(&name);
            if kind == UIA_ButtonControlTypeId {
                if has_any(&low, ACCEPT) {
                    if has_any(&low, VIDEO) {
                        f.accept_video.get_or_insert(e);
                    } else {
                        f.accept.get_or_insert(e);
                    }
                } else if has_any(&low, DECLINE) {
                    f.decline.get_or_insert(e);
                }
            } else if kind == UIA_TextControlTypeId && !name.trim().is_empty() {
                f.texts.push(name.trim().to_string());
            } else if kind == UIA_ImageControlTypeId {
                // Photo : l'image carrée la plus grande, entre 20 et 160 px.
                let (w, ht) = (rect.right - rect.left, rect.bottom - rect.top);
                if (20..=160).contains(&w) && (w - ht).abs() <= 4 && w > best_img {
                    best_img = w;
                    f.avatar = Some(rect);
                }
            }
        }
        Some(f)
    }
}

/// Nom de la personne qui appelle : d'après une phrase du genre « Appel entrant de X », sinon le premier texte
/// qui n'est pas un libellé de Teams.
fn caller_name(f: &Found) -> String {
    const PREFIXES: &[&str] =
        &["appel vidéo entrant de ", "appel audio entrant de ", "appel entrant de ", "incoming call from ", "appel de "];
    for s in std::iter::once(&f.root_name).chain(f.texts.iter()) {
        let low = lower(s);
        for p in PREFIXES {
            if let Some(pos) = low.find(p) {
                let start = pos + p.len();
                let name = s.get(start..).unwrap_or("").trim().trim_end_matches('.').trim();
                if !name.is_empty() {
                    return name.to_string();
                }
            }
        }
    }
    const GENERIC: &[&str] = &[
        "teams", "appel", "call", "vous appelle", "is calling", "accepter", "refuser", "vidéo", "video", "audio",
        "notification",
    ];
    f.texts.iter().find(|t| !has_any(&lower(t), GENERIC) && t.chars().count() <= 60).cloned().unwrap_or_default()
}

fn examine() {
    let Some((h, tries)) = STATE.with(|s| s.borrow().pending.as_ref().map(|p| (p.hwnd, p.tries))) else { return };
    let hwnd = HWND(h as *mut c_void);
    if unsafe { !IsWindow(Some(hwnd)).as_bool() || !IsWindowVisible(hwnd).as_bool() } {
        STATE.with(|s| s.borrow_mut().pending = None);
        return;
    }
    let found = STATE.with(|s| s.borrow().uia.clone()).and_then(|uia| read(&uia, hwnd));
    let call = found.as_ref().filter(|f| (f.accept.is_some() || f.accept_video.is_some()) && f.decline.is_some());
    let last = tries + 1 >= RETRIES_MS.len();
    if call.is_none() && !last {
        STATE.with(|s| {
            if let Some(p) = s.borrow_mut().pending.as_mut() {
                p.tries += 1;
            }
        });
        set_timer(T_RETRY, RETRIES_MS[tries + 1]);
        return;
    }
    STATE.with(|s| s.borrow_mut().pending = None);
    if let Some(f) = found.as_ref() {
        log(hwnd, f, call.is_some());
    }
    let Some(f) = call else { return };
    // Pas de barre à l'écran (jeu en plein écran) : Teams garde sa propre fenêtre.
    if appbar::bar_hidden() {
        return;
    }
    let caller = caller_name(f);
    let avatar = f.avatar.and_then(capture);
    CALL.store(h, Relaxed);
    let video = f.accept.is_none();
    if let Some(app) = APP.get() {
        publish(app, "call", &Some(Call { id: h, caller, avatar, video }));
    }
    set_timer(T_WATCH, 500);
}

/// L'îlot montre l'appel : la fenêtre de Teams sort de l'écran, toujours ouverte.
fn hide_popup(id: isize) {
    if id == 0 || CALL.load(Relaxed) != id {
        return;
    }
    let h = HWND(id as *mut c_void);
    let mut r = RECT::default();
    unsafe {
        if GetWindowRect(h, &mut r).is_err() {
            return;
        }
        STATE.with(|s| s.borrow_mut().moved = Some((id, r)));
        let _ = SetWindowPos(h, None, -32000, -32000, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Remet la fenêtre de Teams à sa place (îlot fermé sans décrocher ni refuser, ou bouton introuvable).
fn restore_popup() {
    let Some((id, r)) = STATE.with(|s| s.borrow_mut().moved.take()) else { return };
    let h = HWND(id as *mut c_void);
    unsafe {
        if IsWindow(Some(h)).as_bool() {
            let _ = SetWindowPos(h, None, r.left, r.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

/// Appuie sur le bouton de Teams. Lu à nouveau : les éléments d'accessibilité ne survivent pas d'un appel à l'autre.
fn press(id: isize, accept: bool) {
    if id == 0 || CALL.load(Relaxed) != id {
        return;
    }
    let h = HWND(id as *mut c_void);
    let found = STATE.with(|s| s.borrow().uia.clone()).and_then(|uia| read(&uia, h));
    let button = found.and_then(|f| if accept { f.accept.or(f.accept_video) } else { f.decline });
    let done = button
        .and_then(|b| unsafe { b.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId).ok() })
        .is_some_and(|p| unsafe { p.Invoke().is_ok() });
    if !done {
        // Bouton introuvable : Teams reprend la main avec sa fenêtre.
        restore_popup();
    }
}

fn end_call() {
    kill_timer(T_WATCH);
    CALL.store(0, Relaxed);
    STATE.with(|s| s.borrow_mut().moved = None);
    if let Some(app) = APP.get() {
        publish(app, "call", &None::<Call>);
    }
}

/// Photo de la personne : copie de l'écran à l'endroit de l'image (la fenêtre de Teams est encore affichée).
fn capture(r: RECT) -> Option<String> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 || w > 256 || h > 256 {
        return None;
    }
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(dc, bmp.into());
        let ok = BitBlt(dc, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY).is_ok();
        SelectObject(dc, old);
        let png = if ok { crate::icons::from_bitmap(bmp) } else { None };
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        png
    }
}

/// Fenêtre de Teams écartée pour sa taille : une ligne au journal, pour vérifier que l'appel n'en est pas une.
fn note_window(h: HWND) {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(h, &mut r) };
    append(&format!("fenêtre {} ignorée (taille) {},{},{},{}", h.0 as isize, r.left, r.top, r.right, r.bottom));
}

fn append(line: &str) {
    let path = crate::config::path().with_file_name("teams.log");
    // Journal limité : on repart de zéro au-delà de 200 Ko.
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 200_000) {
        let _ = std::fs::remove_file(&path);
    }
    let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else { return };
    let when = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let _ = writeln!(file, "[{when}] {line}");
}

/// Décrit une fenêtre examinée (une seule fois chacune) pour ajuster la détection.
fn log(h: HWND, f: &Found, call: bool) {
    let id = h.0 as isize;
    let first = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.logged.contains(&id) {
            return false;
        }
        s.logged.push(id);
        true
    });
    if !first {
        return;
    }
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(h, &mut r) };
    let mut text = format!(
        "fenêtre {id} {},{},{},{} nom={:?} appel={} appelant={:?}",
        r.left,
        r.top,
        r.right,
        r.bottom,
        f.root_name,
        call,
        caller_name(f)
    );
    for line in &f.dump {
        text.push('\n');
        text.push_str(line);
    }
    append(&text);
}
