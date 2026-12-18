//! Appels et messages Teams dans l'îlot.
//!
//! Teams affiche ses appels et ses messages dans de petites fenêtres à lui (pas des notifications Windows),
//! lisibles par UI Automation comme pour un lecteur d'écran. Quand une petite fenêtre de Teams apparaît :
//! - boutons « Accepter » et « Refuser » : un **appel**. Il passe dans l'îlot (photo, nom, décrocher, refuser) ;
//!   une fois l'îlot affiché, la fenêtre de Teams sort de l'écran (elle reste ouverte, ses boutons marchent
//!   toujours) et revient à sa place si l'îlot ne peut pas s'afficher ;
//! - bouton « Ignorer la notification » et rien d'autre que répondre ou réagir : un **message**. Il rejoint les
//!   notifications (notifs.rs) et la fenêtre de Teams sort de l'écran tout de suite ;
//! - autre chose (réunion à rejoindre…) : la fenêtre reste celle de Teams, ses boutons n'existent que là.
//!
//! La structure de ces fenêtres n'est pas documentée : celles qui ne sont pas des messages sont décrites dans
//! `%APPDATA%\maxbar\teams.log` pour ajuster la détection, sans les textes (conversations privées).

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::Write;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::AppHandle;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetPixel, ReleaseDC, SelectObject,
    HDC, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    SetWinEventHook, TreeScope_Descendants, HWINEVENTHOOK, UIA_ButtonControlTypeId, UIA_EditControlTypeId,
    UIA_GroupControlTypeId, UIA_ImageControlTypeId, UIA_InvokePatternId, UIA_LegacyIAccessiblePatternId,
    UIA_TextControlTypeId, UIA_CONTROLTYPE_ID,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetAncestor, GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsWindow, IsWindowVisible, KillTimer, PeekMessageW, PostThreadMessageW, SetTimer,
    SetWindowPos, TranslateMessage, CHILDID_SELF, EVENT_OBJECT_SHOW, GA_ROOT, GWL_STYLE, MSG, OBJID_WINDOW, PM_NOREMOVE,
    PW_RENDERFULLCONTENT, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP,
    WM_TIMER, WM_USER, WS_CHILD,
};

use crate::{appbar, notifs, publish, tasks};

const MSG_SHOWN: u32 = WM_APP + 1;
const MSG_ACCEPT: u32 = WM_APP + 2;
const MSG_DECLINE: u32 = WM_APP + 3;
const MSG_RESTORE: u32 = WM_APP + 4;
const MSG_OPEN: u32 = WM_APP + 5;
/// Nouvel examen d'une fenêtre : Teams la remplit après l'avoir affichée, et Chromium n'expose son contenu
/// qu'une fois l'accessibilité réveillée par une première lecture.
const T_RETRY: usize = 1;
/// Fin de l'appel (fenêtre fermée ou cachée).
const T_WATCH: usize = 2;
/// Fenêtre d'un message sortie de l'écran : photo, messages suivants, fermeture.
const T_TOAST: usize = 3;
const TOAST_MS: u32 = 400;
/// Examens d'une fenêtre, de plus en plus espacés. Les premiers sont serrés : un message quitte l'écran avant
/// qu'on ait eu le temps de voir la fenêtre de Teams en plus de l'îlot.
const RETRIES_MS: [u32; 9] = [60, 120, 180, 300, 600, 900, 1500, 2400, 3500];
/// Un appel attend la fin de l'animation d'arrivée : sa photo est copiée depuis l'écran.
const CALL_SETTLE: Duration = Duration::from_millis(450);
/// Teams réutilise la même fenêtre : juste après son apparition, elle peut encore contenir le message d'avant.
const STALE: Duration = Duration::from_millis(700);
/// Photos d'expéditeurs gardées en mémoire.
const PHOTOS_MAX: usize = 60;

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
    since: Instant,
}

/// Message déjà publié.
struct Sent {
    /// Numéro dans notifs.rs.
    id: i64,
    title: String,
    body: String,
    /// Photo de l'expéditeur obtenue.
    photo: bool,
}

impl Sent {
    fn is(&self, m: &Message) -> bool {
        self.title == m.title && self.body == m.body
    }
}

/// Fenêtre de message sortie de l'écran, tant que Teams la garde ouverte.
struct Toast {
    hwnd: isize,
    /// Position d'origine, rendue quand Teams la cache : la prochaine fois, ce peut être un appel.
    rect: RECT,
    sent: Vec<Sent>,
}

struct State {
    uia: Option<IUIAutomation>,
    pending: Option<Pending>,
    /// Position d'origine de la fenêtre d'appel sortie de l'écran.
    moved: Option<(isize, RECT)>,
    toast: Option<Toast>,
    /// Messages de la dernière fenêtre fermée (voir STALE).
    last: Vec<Sent>,
    /// Photos déjà vues, par expéditeur.
    photos: HashMap<String, String>,
    /// Processus déjà identifiés : Teams ou non.
    teams_pids: HashMap<u32, bool>,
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

/// Clic sur un message Teams : ouvre sa conversation.
pub fn open_message(id: i64) {
    post(MSG_OPEN, id as isize);
}

/// Une fenêtre de Teams est au premier plan.
pub fn in_front() -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    pid != 0 && is_teams_exe(pid)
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
        toast: None,
        last: Vec::new(),
        photos: HashMap::new(),
        teams_pids: HashMap::new(),
    });
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn run() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        THREAD.store(GetCurrentThreadId(), Relaxed);
        let uia: Option<IUIAutomation> = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok();
        with(|s| s.uia = uia);
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hook: HWINEVENTHOOK = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_show), 0, 0, flags);
        if hook.is_invalid() {
            return;
        }
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let id = msg.wParam.0 as isize;
            match msg.message {
                WM_TIMER if msg.hwnd.is_invalid() => on_timer(msg.wParam.0),
                MSG_SHOWN => hide_popup(id),
                MSG_ACCEPT => press(id, true),
                MSG_DECLINE => press(id, false),
                MSG_RESTORE => restore_popup(),
                MSG_OPEN => open_chat(id as i64),
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

/// Minuteries du thread (sans fenêtre) : identifiant renvoyé par SetTimer.
static TIMERS: Mutex<[usize; 4]> = Mutex::new([0; 4]);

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
        // Fenêtre fermée ou cachée : l'appel est décroché, refusé ou manqué.
        if gone(HWND(CALL.load(Relaxed) as *mut c_void)) {
            end_call();
        }
    } else if id == timers[T_TOAST] {
        watch_toast();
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
    let id = h.0 as isize;
    // Déjà suivie (un message de plus dans la même fenêtre) : relue tout de suite.
    if with(|s| s.toast.as_ref().is_some_and(|t| t.hwnd == id)) {
        watch_toast();
    } else {
        look_at(id);
    }
}

/// Commence l'examen d'une fenêtre.
fn look_at(hwnd: isize) {
    with(|s| s.pending = Some(Pending { hwnd, tries: 0, since: Instant::now() }));
    set_timer(T_RETRY, RETRIES_MS[0]);
}

/// Fenêtre d'un processus Teams (nouveau Teams `ms-teams.exe` ou classique `teams.exe`).
fn is_teams(h: HWND) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid != 0 && with(|s| *s.teams_pids.entry(pid).or_insert_with(|| is_teams_exe(pid)))
}

fn is_teams_exe(pid: u32) -> bool {
    let exe = tasks::exe_path(pid).to_lowercase();
    exe.ends_with("\\ms-teams.exe") || exe.ends_with("\\teams.exe")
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

// ======================================================================= lecture d'une fenêtre
/// Élément d'une fenêtre de Teams, lu par UI Automation, dans l'ordre de la page.
#[derive(Clone, Debug)]
struct Node {
    kind: UIA_CONTROLTYPE_ID,
    name: String,
    rect: RECT,
}

impl Node {
    /// Les textes réservés aux lecteurs d'écran et les boutons du cadre ont une taille nulle ou de 2 px.
    fn visible(&self) -> bool {
        self.rect.right - self.rect.left > 2 && self.rect.bottom - self.rect.top > 2
    }
    fn button(&self) -> bool {
        self.kind == UIA_ButtonControlTypeId
    }
    /// Bloc entier d'un message : son nom, pour les lecteurs d'écran, se termine par « Microsoft Teams ».
    fn block(&self) -> bool {
        self.kind == UIA_GroupControlTypeId && self.name.contains("Microsoft Teams")
    }
}

/// Ce qu'annonce une petite fenêtre de Teams. Les nombres sont des positions dans la liste des éléments.
#[derive(Debug, PartialEq)]
enum Popup {
    Call { accept: usize, decline: usize, video: bool },
    Messages(Vec<Message>),
    Other,
}

#[derive(Debug, PartialEq)]
struct Message {
    title: String,
    body: String,
    photo: Option<usize>,
    /// Bloc cliquable du message : il ouvre la conversation.
    target: Option<usize>,
}

fn has_any(s: &str, words: &[&str]) -> bool {
    words.iter().any(|w| s.contains(w))
}

/// « Répondre » seul est la réponse rapide d'un message, pas « décrocher ».
fn is_accept(low: &str) -> bool {
    has_any(low, &["accepter", "accept", "answer", "décrocher", "decrocher"])
        || (has_any(low, &["répondre", "repondre"]) && low.contains("appel"))
}

/// « Ignorer » n'y est pas : c'est la croix des messages.
const DECLINE: &[&str] = &["refuser", "decline", "rejeter", "reject", "raccrocher"];
const VIDEO: &[&str] = &["vidéo", "video", "caméra", "camera"];
/// Croix d'une notification.
const DISMISS: &[&str] = &["ignorer la notification", "dismiss"];
/// Boutons du cadre de la fenêtre (Teams les garde, invisibles) : ils ne disent rien de son contenu.
const FRAME_BUTTONS: &[&str] =
    &["réduire", "agrandir", "restaurer", "fermer", "minimize", "maximize", "restore", "close"];
/// Les autres boutons d'un message : options, réaction, réponse rapide.
const MESSAGE_BUTTONS: &[&str] = &["option", "réaction", "reaction", "react", "répondre", "reply", "envoyer", "send"];

fn classify(nodes: &[Node]) -> Popup {
    let buttons: Vec<(usize, String)> =
        nodes.iter().enumerate().filter(|(_, n)| n.button()).map(|(i, n)| (i, n.name.to_lowercase())).collect();
    let find = |ok: &dyn Fn(&str) -> bool| buttons.iter().find(|(_, b)| ok(b)).map(|b| b.0);
    let voice = find(&|b| is_accept(b) && !has_any(b, VIDEO));
    let accept = voice.or_else(|| find(&is_accept));
    if let (Some(accept), Some(decline)) = (accept, find(&|b| has_any(b, DECLINE))) {
        return Popup::Call { accept, decline, video: voice.is_none() };
    }
    let shown = || buttons.iter().filter(|(i, b)| nodes[*i].visible() && !FRAME_BUTTONS.contains(&b.as_str()));
    let crosses: Vec<usize> = shown().filter(|(_, b)| has_any(b, DISMISS)).map(|b| b.0).collect();
    if !shown().all(|(_, b)| has_any(b, DISMISS) || has_any(b, MESSAGE_BUTTONS)) {
        return Popup::Other;
    }
    let list: Vec<Message> = crosses.iter().filter_map(|&cross| message(nodes, cross)).collect();
    if list.is_empty() {
        Popup::Other
    } else {
        Popup::Messages(list)
    }
}

/// Message dont la croix est l'élément `cross` : viennent ensuite la photo, l'expéditeur, puis le texte.
fn message(nodes: &[Node], cross: usize) -> Option<Message> {
    let mut photo = None;
    // Un même texte est coupé en plusieurs éléments (mention, lien) : réunis par ligne.
    let mut lines: Vec<(i32, String)> = Vec::new();
    for (i, n) in nodes.iter().enumerate().skip(cross + 1) {
        if n.button() || n.kind == UIA_EditControlTypeId || n.block() {
            break;
        }
        let text = n.name.trim();
        if !n.visible() {
            continue;
        }
        if n.kind == UIA_ImageControlTypeId && lines.is_empty() {
            photo = photo.or(Some(i));
        } else if n.kind == UIA_TextControlTypeId && !text.is_empty() {
            match lines.last_mut() {
                Some((top, line)) if (n.rect.top - *top).abs() < 6 => {
                    line.push(' ');
                    line.push_str(text);
                }
                _ => lines.push((n.rect.top, text.to_string())),
            }
        }
    }
    let mut lines = lines.into_iter().map(|l| l.1);
    let title = lines.next()?;
    let target = nodes[..cross].iter().rposition(Node::block);
    Some(Message { title, body: lines.collect::<Vec<_>>().join("\n"), photo, target })
}

/// Contenu d'une fenêtre de Teams : éléments décrits, et de quoi agir dessus (mêmes positions).
fn read(h: HWND) -> Option<(Vec<Node>, Vec<IUIAutomationElement>)> {
    let uia = with(|s| s.uia.clone())?;
    unsafe {
        let root = uia.ElementFromHandle(h).ok()?;
        let all = root.FindAll(TreeScope_Descendants, &uia.CreateTrueCondition().ok()?).ok()?;
        let mut nodes = Vec::new();
        let mut elements = Vec::new();
        for i in 0..all.Length().unwrap_or(0).min(400) {
            let Ok(e) = all.GetElement(i) else { continue };
            nodes.push(Node {
                kind: e.CurrentControlType().unwrap_or_default(),
                name: e.CurrentName().map(|b| b.to_string()).unwrap_or_default(),
                rect: e.CurrentBoundingRectangle().unwrap_or_default(),
            });
            elements.push(e);
        }
        Some((nodes, elements))
    }
}

/// Nom de la personne qui appelle : d'après une phrase du genre « Appel entrant de X », sinon le premier texte
/// qui n'est pas un libellé de Teams.
fn caller_name(nodes: &[Node]) -> String {
    const PREFIXES: &[&str] =
        &["appel vidéo entrant de ", "appel audio entrant de ", "appel entrant de ", "incoming call from ", "appel de "];
    let texts = || nodes.iter().filter(|n| n.kind == UIA_TextControlTypeId).map(|n| (n.visible(), n.name.trim()));
    for (_, text) in texts() {
        let low = text.to_lowercase();
        for p in PREFIXES {
            if let Some(pos) = low.find(p) {
                let name = text.get(pos + p.len()..).unwrap_or("").trim().trim_end_matches('.').trim();
                if !name.is_empty() {
                    return name.to_string();
                }
            }
        }
    }
    const GENERIC: &[&str] = &[
        "teams", "appel", "call", "vous appelle", "is calling", "accepter", "refuser", "vidéo", "video", "audio",
        "notification", "sans titre", "untitled",
    ];
    texts()
        .filter(|(visible, t)| *visible && !t.is_empty() && t.chars().count() <= 60)
        .find(|(_, t)| !has_any(&t.to_lowercase(), GENERIC))
        .map(|(_, t)| t.to_string())
        .unwrap_or_default()
}

/// Photo d'un appel : l'image carrée la plus grande, entre 20 et 160 px.
fn call_photo(nodes: &[Node]) -> Option<RECT> {
    let images = nodes.iter().filter(|n| n.kind == UIA_ImageControlTypeId).map(|n| n.rect);
    images.filter(is_photo).max_by_key(|r| r.right - r.left)
}

fn is_photo(r: &RECT) -> bool {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    (20..=160).contains(&w) && (w - h).abs() <= 4
}

// ======================================================================= examen
/// Prochain examen de la fenêtre ; faux s'il n'y en a plus.
fn retry(tries: usize) -> bool {
    let Some(&ms) = RETRIES_MS.get(tries + 1) else { return false };
    with(|s| {
        if let Some(p) = s.pending.as_mut() {
            p.tries += 1;
        }
    });
    set_timer(T_RETRY, ms);
    true
}

fn examine() {
    let Some((h, tries, since)) = with(|s| s.pending.as_ref().map(|p| (p.hwnd, p.tries, p.since))) else { return };
    let hwnd = HWND(h as *mut c_void);
    if gone(hwnd) {
        with(|s| s.pending = None);
        return;
    }
    let nodes = read(hwnd).map(|r| r.0).unwrap_or_default();
    let popup = classify(&nodes);
    let wait = match &popup {
        Popup::Call { .. } => since.elapsed() < CALL_SETTLE,
        Popup::Messages(list) => {
            let old = with(|s| list.iter().all(|m| s.last.iter().any(|l| l.is(m))));
            (old || list.iter().any(|m| m.body.is_empty())) && since.elapsed() < STALE
        }
        Popup::Other => true,
    };
    if wait && retry(tries) {
        return;
    }
    with(|s| s.pending = None);
    // Pas de barre à l'écran (jeu en plein écran) : Teams garde sa propre fenêtre.
    let bar = !appbar::bar_hidden();
    match popup {
        Popup::Call { video, .. } => {
            log(hwnd, &nodes, "appel");
            if bar {
                ring(hwnd, &nodes, video);
            }
        }
        Popup::Messages(list) => {
            if bar && APP.get().is_some_and(notifs::island_on) {
                take_toast(hwnd, list);
            }
        }
        Popup::Other => log(hwnd, &nodes, "autre"),
    }
}

/// Fenêtre fermée ou cachée.
fn gone(h: HWND) -> bool {
    h.is_invalid() || unsafe { !IsWindow(Some(h)).as_bool() || !IsWindowVisible(h).as_bool() }
}

// ======================================================================= appels
fn ring(h: HWND, nodes: &[Node], video: bool) {
    let id = h.0 as isize;
    let avatar = call_photo(nodes).and_then(|r| capture(None, r));
    CALL.store(id, Relaxed);
    if let Some(app) = APP.get() {
        publish(app, "call", &Some(Call { id, caller: caller_name(nodes), avatar, video }));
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
    if unsafe { GetWindowRect(h, &mut r) }.is_ok() {
        with(|s| s.moved = Some((id, r)));
        move_out(h);
    }
}

/// Remet la fenêtre de Teams à sa place (îlot fermé sans décrocher ni refuser, ou bouton introuvable).
fn restore_popup() {
    if let Some((id, r)) = with(|s| s.moved.take()) {
        put_back(id, r);
    }
}

/// Appuie sur le bouton de Teams. Lu à nouveau : les éléments d'accessibilité ne survivent pas d'un appel à l'autre.
fn press(id: isize, accept: bool) {
    if id == 0 || CALL.load(Relaxed) != id {
        return;
    }
    let done = read(HWND(id as *mut c_void)).is_some_and(|(nodes, elements)| match classify(&nodes) {
        Popup::Call { accept: yes, decline: no, .. } => click(&elements[if accept { yes } else { no }]),
        _ => false,
    });
    if !done {
        // Bouton introuvable : Teams reprend la main avec sa fenêtre.
        restore_popup();
    }
}

fn end_call() {
    kill_timer(T_WATCH);
    CALL.store(0, Relaxed);
    // Cachée par Teams, mais gardée pour la suite : à sa place d'origine.
    restore_popup();
    if let Some(app) = APP.get() {
        publish(app, "call", &None::<Call>);
    }
}

// ======================================================================= messages
/// Message reconnu : la fenêtre de Teams sort de l'écran et le message rejoint les notifications.
fn take_toast(h: HWND, list: Vec<Message>) {
    end_toast();
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(h, &mut rect) }.is_err() {
        return;
    }
    move_out(h);
    let mut toast = Toast { hwnd: h.0 as isize, rect, sent: Vec::new() };
    send(&mut toast, list);
    with(|s| s.toast = Some(toast));
    set_timer(T_TOAST, TOAST_MS);
}

/// Publie les messages de la fenêtre qui ne l'ont pas encore été.
fn send(toast: &mut Toast, list: Vec<Message>) {
    for m in list {
        if toast.sent.iter().any(|s| s.is(&m)) {
            continue;
        }
        let image = with(|s| s.photos.get(&m.title).cloned());
        let photo = image.is_some();
        let id = notifs::teams_message(m.title.clone(), m.body.clone(), image);
        toast.sent.push(Sent { id, title: m.title, body: m.body, photo });
    }
}

/// Tant que la fenêtre est ouverte, hors de l'écran : photo de l'expéditeur, messages qui s'y ajoutent.
fn watch_toast() {
    let Some(mut toast) = with(|s| s.toast.take()) else {
        kill_timer(T_TOAST);
        return;
    };
    let h = HWND(toast.hwnd as *mut c_void);
    if gone(h) {
        with(|s| s.toast = Some(toast));
        end_toast();
        return;
    }
    let mut r = RECT::default();
    if unsafe { GetWindowRect(h, &mut r) }.is_ok() && r.left > -30000 {
        // Teams l'a replacée (message ajouté, taille changée) : elle ressort.
        toast.rect = r;
        move_out(h);
    }
    let nodes = read(h).map(|r| r.0).unwrap_or_default();
    let popup = classify(&nodes);
    if let Popup::Messages(list) = popup {
        for m in &list {
            let Some(sent) = toast.sent.iter_mut().find(|s| !s.photo && s.is(m)) else { continue };
            let rect = m.photo.map(|i| nodes[i].rect).filter(is_photo);
            let Some(image) = rect.and_then(|r| capture(Some(h), r)) else { continue };
            sent.photo = true;
            notifs::teams_photo(sent.id, image.clone());
            with(|s| {
                if s.photos.len() >= PHOTOS_MAX {
                    s.photos.clear();
                }
                s.photos.insert(m.title.clone(), image);
            });
        }
        send(&mut toast, list);
        with(|s| s.toast = Some(toast));
    } else {
        let call = popup != Popup::Other;
        with(|s| s.toast = Some(toast));
        // Un appel arrive dans la même fenêtre : il suit son propre chemin, depuis sa vraie place.
        if call {
            end_toast();
            look_at(h.0 as isize);
        }
    }
}

/// Fenêtre de message fermée par Teams (ou remplacée) : remise à sa place, pour la prochaine fois.
fn end_toast() {
    kill_timer(T_TOAST);
    let Some(toast) = with(|s| s.toast.take()) else { return };
    put_back(toast.hwnd, toast.rect);
    with(|s| s.last = toast.sent);
}

/// Ouvre la conversation d'un message : clic dans sa fenêtre si Teams l'a encore, puis Teams devant.
fn open_chat(id: i64) {
    let found = with(|s| {
        let toast = s.toast.as_ref()?;
        let m = toast.sent.iter().find(|m| m.id == id)?;
        Some((toast.hwnd, m.title.clone(), m.body.clone()))
    });
    if let Some((h, title, body)) = found {
        if let Some((nodes, elements)) = read(HWND(h as *mut c_void)) {
            if let Popup::Messages(list) = classify(&nodes) {
                if let Some(i) = list.iter().find(|m| m.title == title && m.body == body).and_then(|m| m.target) {
                    click(&elements[i]);
                }
            }
        }
    }
    notifs::open_teams();
}

// ======================================================================= fenêtre de Teams
/// Active un élément : bouton, sinon action par défaut (bloc cliquable d'une page).
fn click(e: &IUIAutomationElement) -> bool {
    unsafe {
        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
            if p.Invoke().is_ok() {
                return true;
            }
        }
        e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
            .is_ok_and(|p| p.DoDefaultAction().is_ok())
    }
}

/// Hors de l'écran, toujours ouverte : ses boutons marchent encore.
fn move_out(h: HWND) {
    unsafe {
        let _ = SetWindowPos(h, None, -32000, -32000, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn put_back(id: isize, r: RECT) {
    let h = HWND(id as *mut c_void);
    unsafe {
        if IsWindow(Some(h)).as_bool() {
            let _ = SetWindowPos(h, None, r.left, r.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

/// Photo de la personne, à l'endroit `r` de l'écran : copie de l'écran, ou de la fenêtre elle-même si elle en
/// est sortie. None si l'image n'est pas encore dessinée (une seule couleur).
fn capture(window: Option<HWND>, r: RECT) -> Option<String> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 || w > 256 || h > 256 {
        return None;
    }
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(dc, bmp.into());
        let copied = match window {
            None => BitBlt(dc, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY).is_ok(),
            Some(win) => print_part(win, r, screen, dc),
        };
        let middle = GetPixel(dc, w / 2, h / 2);
        let drawn = copied && (1..10).any(|i| GetPixel(dc, w * i / 10, h / 2) != middle || GetPixel(dc, w / 2, h * i / 10) != middle);
        SelectObject(dc, old);
        let png = if drawn { crate::icons::from_bitmap(bmp) } else { None };
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        png
    }
}

/// Partie `r` (coordonnées d'écran) d'une fenêtre, même hors de l'écran, copiée dans `dc`.
unsafe fn print_part(win: HWND, r: RECT, screen: HDC, dc: HDC) -> bool {
    let mut wr = RECT::default();
    if GetWindowRect(win, &mut wr).is_err() {
        return false;
    }
    let full = CreateCompatibleDC(Some(screen));
    let bmp = CreateCompatibleBitmap(screen, wr.right - wr.left, wr.bottom - wr.top);
    let old = SelectObject(full, bmp.into());
    // PW_RENDERFULLCONTENT : les pages web sont dessinées par la carte graphique.
    let ok = PrintWindow(win, full, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool()
        && BitBlt(dc, 0, 0, r.right - r.left, r.bottom - r.top, Some(full), r.left - wr.left, r.top - wr.top, SRCCOPY)
            .is_ok();
    SelectObject(full, old);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(full);
    ok
}

// ======================================================================= journal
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

/// Décrit une fenêtre examinée, pour ajuster la détection : noms des boutons, longueur seulement des textes.
fn log(h: HWND, nodes: &[Node], what: &str) {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(h, &mut r) };
    let mut text = format!("fenêtre {} {},{},{},{} : {what}", h.0 as isize, r.left, r.top, r.right, r.bottom);
    for n in nodes.iter().filter(|n| n.visible()).take(80) {
        let name = if n.button() { format!("{:?}", n.name) } else { format!("({} car.)", n.name.chars().count()) };
        let r = n.rect;
        text.push_str(&format!("\n  type={} {name} rect={},{},{},{}", n.kind.0, r.left, r.top, r.right, r.bottom));
    }
    append(&text);
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: UIA_CONTROLTYPE_ID = UIA_TextControlTypeId;
    const BUTTON: UIA_CONTROLTYPE_ID = UIA_ButtonControlTypeId;

    fn node(kind: UIA_CONTROLTYPE_ID, name: &str, r: [i32; 4]) -> Node {
        Node { kind, name: name.into(), rect: RECT { left: r[0], top: r[1], right: r[2], bottom: r[3] } }
    }

    /// Cadre de la fenêtre, tel que Teams l'expose.
    fn frame() -> Vec<Node> {
        let button = |name| node(BUTTON, name, [0; 4]);
        vec![node(TEXT, "Sans titre", [0; 4]), button("Réduire"), button("Agrandir"), button("Fermer")]
    }

    /// Un message : structure relevée dans Teams, textes inventés.
    fn chat(who: &str, text: &str, y: i32) -> Vec<Node> {
        vec![
            node(UIA_GroupControlTypeId, &format!("{text} {who} Microsoft Teams"), [1550, y, 1910, y + 164]),
            node(TEXT, &format!("{text} {who}"), [1729, y + 81, 1731, y + 83]),
            node(TEXT, "Microsoft Teams", [1729, y + 81, 1789, y + 121]),
            node(TEXT, "Microsoft Teams", [1594, y + 14, 1681, y + 30]),
            node(BUTTON, "Autre options", [1806, y + 6, 1838, y + 38]),
            node(BUTTON, "Envoyer une réaction", [1838, y + 6, 1870, y + 38]),
            node(BUTTON, "Ignorer la notification", [1870, y + 6, 1902, y + 38]),
            node(UIA_ImageControlTypeId, "", [1566, y + 44, 1614, y + 92]),
            node(TEXT, who, [1626, y + 44, 1805, y + 63]),
            node(TEXT, text, [1626, y + 64, 1880, y + 103]),
            node(UIA_EditControlTypeId, "Envoyer une réponse rapide", [1567, y + 113, 1861, y + 143]),
            node(BUTTON, "Répondre", [1863, y + 116, 1887, y + 140]),
        ]
    }

    fn messages(nodes: &[Node]) -> Vec<(String, String)> {
        match classify(nodes) {
            Popup::Messages(l) => l.into_iter().map(|m| (m.title, m.body)).collect(),
            p => panic!("pas un message : {p:?}"),
        }
    }

    #[test]
    fn un_message_n_est_pas_un_appel() {
        let mut n = frame();
        n.extend(chat("MARTIN Camille", "je t'appelle après, tu peux répondre ?", 816));
        assert_eq!(messages(&n), [("MARTIN Camille".into(), "je t'appelle après, tu peux répondre ?".into())]);
        let Popup::Messages(l) = classify(&n) else { unreachable!() };
        assert_eq!((l[0].target, l[0].photo), (Some(4), Some(11)));
    }

    #[test]
    fn cadre_visible_autour_d_un_message() {
        let mut n = frame();
        n.iter_mut().for_each(|b| b.rect = RECT { left: 1674, top: 761, right: 1720, bottom: 792 });
        n.extend(chat("MARTIN Camille", "salut", 816));
        assert_eq!(messages(&n), [("MARTIN Camille".into(), "salut".into())]);
    }

    #[test]
    fn plusieurs_messages_dans_la_meme_fenetre() {
        let mut n = chat("MARTIN Camille", "un", 600);
        n.extend(chat("DURAND Alex", "deux", 780));
        assert_eq!(messages(&n), [("MARTIN Camille".into(), "un".into()), ("DURAND Alex".into(), "deux".into())]);
    }

    #[test]
    fn texte_coupe_par_une_mention() {
        let mut n = chat("MARTIN Camille", "salut", 816);
        let at = n.iter().position(|n| n.name == "salut").unwrap();
        n.insert(at + 1, node(TEXT, "Alex", [1700, 881, 1730, 900]));
        n.insert(at + 2, node(TEXT, "à demain", [1626, 900, 1700, 919]));
        assert_eq!(messages(&n)[0].1, "salut Alex\nà demain");
    }

    /// Un appel : même fenêtre qu'un message, avec elle aussi « Ignorer la notification ».
    #[test]
    fn appel_audio_et_video() {
        let mut n = vec![
            node(UIA_GroupControlTypeId, "MARTIN Camille vous appelle Microsoft Teams", [1550, 740, 1910, 980]),
            node(TEXT, "Microsoft Teams", [1729, 859, 1789, 899]),
            node(TEXT, "Microsoft Teams", [1594, 754, 1681, 770]),
            node(BUTTON, "Autre options", [1838, 746, 1870, 778]),
            node(BUTTON, "Ignorer la notification", [1870, 746, 1902, 778]),
            node(UIA_ImageControlTypeId, "", [1690, 790, 1770, 870]),
            node(TEXT, "MARTIN Camille", [1573, 880, 1887, 899]),
            node(TEXT, "vous appelle", [1691, 896, 1769, 915]),
            node(BUTTON, "Accepter avec la vidéo", [1566, 932, 1669, 964]),
            node(BUTTON, "Accepter avec l'audio", [1678, 932, 1782, 964]),
            node(BUTTON, "Refuser l'appel", [1791, 932, 1894, 964]),
        ];
        assert_eq!(classify(&n), Popup::Call { accept: 9, decline: 10, video: false });
        assert_eq!(caller_name(&n), "MARTIN Camille");
        assert_eq!(call_photo(&n).map(|r| r.left), Some(1690));
        n.remove(9);
        assert_eq!(classify(&n), Popup::Call { accept: 8, decline: 9, video: true });
    }

    #[test]
    fn une_reunion_a_rejoindre_reste_dans_teams() {
        let mut n = chat("Point hebdo", "La réunion a commencé", 816);
        n.push(node(BUTTON, "Rejoindre", [1566, 930, 1700, 960]));
        assert_eq!(classify(&n), Popup::Other);
        assert_eq!(classify(&frame()), Popup::Other);
    }
}
