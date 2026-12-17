//! Fenêtres ouvertes (équivalent de la barre des tâches), suivies via les événements Windows.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::pins::APPS;

use serde::Serialize;
use tauri::{AppHandle, Manager};
use windows::core::{Interface, BOOL, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FALSE, HWND, LPARAM, PROPERTYKEY, TRUE, WPARAM};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MENU};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumChildWindows, EnumWindows, GetAncestor, GetForegroundWindow, GetMessageW, GetWindow,
    GetWindowLongPtrW, GetWindowPlacement, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, IsZoomed, SetWindowPlacement, SW_MAXIMIZE, SW_SHOWNORMAL, WINDOWPLACEMENT, WINDOWPLACEMENT_FLAGS,
    WPF_RESTORETOMAXIMIZED,
    PostMessageW, SetForegroundWindow, ShowWindow, TranslateMessage, CHILDID_SELF, EVENT_OBJECT_CLOAKED,
    EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_SHOW,
    EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART,
    EVENT_SYSTEM_MOVESIZEEND, GA_ROOT, GWL_EXSTYLE, GW_OWNER, MSG, OBJID_WINDOW, SW_MINIMIZE, SW_RESTORE,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_CLOSE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

use crate::{appbar, icons, publish, sys, ConfigState};

#[derive(Serialize, Clone, PartialEq)]
struct Win {
    hwnd: isize,
    key: String,
    title: String,
    minimized: bool,
    /// Écran de la fenêtre (clé de `appbar::monitor_key`) : le dock d'une barre secondaire ne montre que les
    /// fenêtres de son écran.
    mon: String,
}

#[derive(Serialize, PartialEq)]
struct Tasks {
    windows: Vec<Win>,
    active: isize,
}

#[derive(Serialize, Clone, PartialEq)]
struct AppInfo {
    name: String,
    path: String,
    icon: Option<String>,
}

/// Épingle : `path` sert à lancer (exe ou raccourci), `key` à reconnaître ses fenêtres : l'exe cible, ou
/// `aumid:<id>` si le raccourci déclare un identifiant d'app.
#[derive(Serialize, Clone, PartialEq)]
struct Pin {
    path: String,
    key: String,
    /// Exe visé, en minuscules : sert aux fenêtres qui ne déclarent pas d'identifiant d'app.
    #[serde(skip)]
    exe: String,
}

/// Préfixe de la clé d'une épingle reconnue à son identifiant d'app. Plusieurs apps peuvent partager un
/// exe : une web app Chrome (`chrome.exe --app=…`) a son propre identifiant, posé sur sa fenêtre, alors
/// qu'elle tourne dans le même process que le navigateur.
const AUMID: &str = "aumid:";

/// System.AppUserModel.ID (propkey.h), redéclarée pour ne pas activer Win32_Storage_EnhancedStorage.
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };

enum Ev {
    Dirty,
    Foreground(isize),
}

static TX: OnceLock<Sender<Ev>> = OnceLock::new();
/// Dernière fenêtre active qui n'est pas la barre.
static ACTIVE: AtomicIsize = AtomicIsize::new(0);

pub fn start(app: AppHandle) {
    let (tx, rx) = mpsc::channel();
    let _ = TX.set(tx);
    std::thread::spawn(hook_thread);
    std::thread::spawn(move || worker(app, rx));
    // Filet de sécurité pour le plein écran (F11 dans une même fenêtre, sans changement de focus).
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(800));
        appbar::check_fullscreen();
        // Filet de sécurité : une fenêtre qui se replace toute seule après son ouverture (position
        // mémorisée) peut finir sous la barre sans qu'aucun événement ne le signale.
        appbar::nudge_foreground();
    });
}

/// Force un rafraîchissement (ex. après modification des épingles).
pub fn poke() {
    if let Some(tx) = TX.get() {
        let _ = tx.send(Ev::Dirty);
    }
}

/// Fenêtre active hors maxbar (cible des changements de disposition clavier).
pub fn active_window() -> HWND {
    HWND(ACTIVE.load(Relaxed) as *mut c_void)
}

fn set_active(h: HWND) {
    if !h.is_invalid() && !appbar::is_bar(h) {
        ACTIVE.store(h.0 as isize, Relaxed);
    }
}

#[derive(Default)]
struct Cache {
    apps: HashMap<String, AppInfo>,
    /// pid -> exe auquel ses fenêtres sont rattachées.
    exe_by_pid: HashMap<u32, String>,
    /// Exe visés par les épingles (rattachement des assistants au dossier d'une app épinglée).
    pins: HashSet<String>,
    /// raccourci -> exe cible
    links: HashMap<String, Option<String>>,
    /// raccourci -> identifiant d'app qu'il déclare, en minuscules
    link_ids: HashMap<String, Option<String>>,
    /// Apps restées sans icône : nombre d'essais et date du dernier.
    retries: HashMap<String, (u8, Instant)>,
}

impl Cache {
    /// L'icône n'est pas encore connue, ou a échoué et mérite un nouvel essai. Juste après l'ouverture
    /// de session, le shell ne sait pas encore fournir les icônes : sans nouvel essai, l'app resterait
    /// affichée comme une lettre jusqu'au prochain redémarrage.
    fn wants(&mut self, key: &str) -> bool {
        match self.apps.get(key) {
            None => true,
            Some(info) if info.icon.is_some() => false,
            Some(_) => {
                let (tries, last) = self.retries.entry(key.to_string()).or_insert((0, Instant::now()));
                if *tries >= 30 || last.elapsed() < Duration::from_secs(4) {
                    return false;
                }
                *tries += 1;
                *last = Instant::now();
                true
            }
        }
    }

    /// Enregistre l'app ; vrai si quelque chose a changé.
    fn store(&mut self, key: &str, info: AppInfo) -> bool {
        if self.apps.get(key) == Some(&info) {
            return false;
        }
        self.apps.insert(key.to_string(), info);
        true
    }
}

fn worker(app: AppHandle, rx: Receiver<Ev>) {
    // Raccourcis (IShellLink) et icônes du shell : COM requis sur ce thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let mut cache = Cache::default();
    set_active(unsafe { GetForegroundWindow() });
    settle_open_windows();
    let handle = |ev: Ev| {
        if let Ev::Foreground(h) = ev {
            set_active(HWND(h as *mut c_void));
            appbar::check_fullscreen();
        }
    };
    loop {
        refresh(&app, &mut cache);
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(ev) => {
                handle(ev);
                // Regroupe les rafales d'événements (ouverture d'app = dizaines d'événements).
                let end = Instant::now() + Duration::from_millis(90);
                while let Some(left) = end.checked_duration_since(Instant::now()) {
                    match rx.recv_timeout(left) {
                        Ok(ev) => handle(ev),
                        Err(_) => break,
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn refresh(app: &AppHandle, cache: &mut Cache) {
    let pinned = app.state::<ConfigState>().0.lock().unwrap().pinned.clone();
    let pins: Vec<Pin> = pinned
        .iter()
        .map(|p| {
            let exe = pin_target(p, &mut cache.links).unwrap_or_else(|| p.clone()).to_lowercase();
            let id = pin_aumid(p, &mut cache.link_ids);
            let key = id.map_or_else(|| exe.clone(), |id| format!("{AUMID}{id}"));
            Pin { path: p.clone(), key, exe }
        })
        .collect();
    let exes: HashSet<String> = pins.iter().map(|p| p.exe.clone()).collect();
    if exes != cache.pins {
        cache.pins = exes;
        cache.exe_by_pid.clear();
    }
    // identifiant d'app -> épingle ; exe -> épingle (celle de l'exe lui-même passe avant un raccourci
    // à identifiant qui le lance).
    let by_id: HashMap<&str, &str> =
        pins.iter().filter_map(|p| Some((p.key.strip_prefix(AUMID)?, p.key.as_str()))).collect();
    let mut by_exe: HashMap<&str, &str> = HashMap::new();
    for p in &pins {
        if p.key == p.exe || !by_exe.contains_key(p.exe.as_str()) {
            by_exe.insert(p.exe.as_str(), p.key.as_str());
        }
    }
    let mut new_apps = false;
    for pin in &pins {
        if cache.wants(&pin.key) {
            new_apps |= cache.store(&pin.key, pin_info(pin));
        }
    }
    publish(app, "pins", &pins);

    let mut handles: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut handles as *mut _ as isize));
    }
    let mut seen = HashSet::new();
    let mut windows = Vec::new();
    for h in handles {
        if !unsafe { is_task(h) } {
            continue;
        }
        let pid = unsafe { real_pid(h) };
        seen.insert(pid);
        let exe = cache.exe_by_pid.entry(pid).or_insert_with(|| owning_exe(pid, &cache.pins)).clone();
        let key = if exe.is_empty() { format!("hwnd:{}", h.0 as isize) } else { window_key(h, &exe, &by_id, &by_exe) };
        // L'app d'une épingle à identifiant est décrite par son raccourci (boucle des épingles), pas par l'exe.
        if !key.starts_with(AUMID) && cache.wants(&key) {
            new_apps |= cache.store(&key, app_info(&exe, Some(h)));
        }
        windows.push(Win {
            hwnd: h.0 as isize,
            key,
            title: title(h),
            minimized: unsafe { IsIconic(h).as_bool() },
            mon: appbar::monitor_key(h),
        });
    }
    cache.exe_by_pid.retain(|pid, _| seen.contains(pid));
    crate::minrect::set_windows(windows.iter().map(|w| (w.hwnd, w.key.clone())).collect());

    if new_apps {
        publish(app, "apps", &cache.apps);
    }
    publish(app, "tasks", &Tasks { windows, active: ACTIVE.load(Relaxed) });
}

/// Clé d'une fenêtre : l'épingle dont elle porte l'identifiant d'app, sinon celle de son exe. Une fenêtre
/// qui déclare un autre identifiant que le raccourci épinglé est une autre app : le navigateur Chrome
/// (« Chrome ») n'est pas rangé sous l'épingle de la web app Notes (« Chrome.www.icloud.com_/notes »).
fn window_key(h: HWND, exe: &str, by_id: &HashMap<&str, &str>, by_exe: &HashMap<&str, &str>) -> String {
    let lower = exe.to_lowercase();
    let id = if by_id.is_empty() { None } else { window_aumid(h) };
    if let Some(key) = id.as_deref().and_then(|id| by_id.get(id)) {
        return key.to_string();
    }
    match by_exe.get(lower.as_str()) {
        Some(key) if !key.starts_with(AUMID) || id.is_none() => key.to_string(),
        _ => lower,
    }
}

/// Identifiant d'app posé sur la fenêtre elle-même, en minuscules.
fn window_aumid(h: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(h).ok()?;
        let id = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?.to_string().to_lowercase();
        (!id.is_empty()).then_some(id)
    }
}

/// Identifiant d'app déclaré par un raccourci épinglé, en minuscules.
fn pin_aumid(path: &str, ids: &mut HashMap<String, Option<String>>) -> Option<String> {
    if !path.to_lowercase().ends_with(".lnk") {
        return None;
    }
    ids.entry(path.to_string())
        .or_insert_with(|| unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            let file: IPersistFile = link.cast().ok()?;
            let w = sys::wide(path);
            file.Load(PCWSTR(w.as_ptr()), STGM_READ).ok()?;
            let store: IPropertyStore = link.cast().ok()?;
            let id = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?.to_string().to_lowercase();
            (!id.is_empty()).then_some(id)
        })
        .clone()
}

/// Exe visé par une épingle (cible du raccourci), ou None si ce n'est pas un raccourci résolu.
fn pin_target(path: &str, links: &mut HashMap<String, Option<String>>) -> Option<String> {
    if !path.to_lowercase().ends_with(".lnk") {
        return None;
    }
    links
        .entry(path.to_string())
        .or_insert_with(|| {
            link_target(path).or_else(|| {
                // "Explorateur de fichiers" pointe vers un emplacement du shell, pas vers un exe.
                let stem = Path::new(path).file_stem()?.to_string_lossy().to_lowercase();
                (stem.contains("explor")).then(|| format!(r"{}\explorer.exe", windir()))
            })
        })
        .clone()
}

pub(crate) fn link_target(lnk: &str) -> Option<String> {
    if !lnk.to_lowercase().ends_with(".lnk") {
        return None;
    }
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        let w = sys::wide(lnk);
        file.Load(PCWSTR(w.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        let target = String::from_utf16_lossy(&buf[..n]);
        (!target.is_empty() && Path::new(&target).exists()).then_some(target)
    }
}

/// Icône déclarée dans le raccourci (« Changer d'icône »), en grande taille.
fn link_icon(lnk: &str) -> Option<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        let w = sys::wide(lnk);
        file.Load(PCWSTR(w.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        let mut index = 0i32;
        link.GetIconLocation(&mut buf, &mut index).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        if n == 0 {
            return None;
        }
        icons::from_resource(&expand_env(&String::from_utf16_lossy(&buf[..n])), index)
    }
}

/// Remplace les `%VARIABLE%` d'un chemin.
pub fn expand_env(s: &str) -> String {
    let mut parts = s.split('%');
    let mut out = parts.next().unwrap_or_default().to_string();
    while let Some(var) = parts.next() {
        match parts.next() {
            Some(rest) => {
                out.push_str(&std::env::var(var).unwrap_or_default());
                out.push_str(rest);
            }
            None => {
                out.push('%');
                out.push_str(var);
            }
        }
    }
    out
}

fn pin_info(pin: &Pin) -> AppInfo {
    let lnk = pin.path.to_lowercase().ends_with(".lnk");
    let target = (pin.exe != pin.path.to_lowercase()).then_some(pin.exe.as_str());
    let mut info = app_info(target.unwrap_or(&pin.path), None);
    if lnk {
        if let Some(stem) = Path::new(&pin.path).file_stem() {
            info.name = stem.to_string_lossy().to_string();
        }
        // L'icône choisie par le raccourci (ex. Discord, dont la cible Update.exe a une icône générique),
        // sinon celle de l'exe visé. L'icône du fichier .lnk lui-même porte la flèche de raccourci et
        // reste petite : seulement en dernier recours.
        if let Some(icon) = link_icon(&pin.path) {
            info.icon = Some(icon);
        } else if info.icon.is_none() || target.is_none() {
            info.icon = icons::from_path(&pin.path).or_else(|| icons::from_shell(&pin.path)).or(info.icon);
        }
    }
    info.path = pin.path.clone();
    info
}

fn windir() -> String {
    std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into())
}

/// Dossier d'une app épinglée, auquel ses autres exe sont rattachés (assistants, versions).
/// Exclut Windows et les dossiers trop généraux (Program Files...).
pub(crate) fn pin_dir(key: &str) -> Option<String> {
    if !key.ends_with(".exe") {
        return None;
    }
    let dir = Path::new(key).parent()?;
    let d = format!("{}\\", dir.to_string_lossy().trim_end_matches('\\'));
    let windows = format!("{}\\", windir().to_lowercase().trim_end_matches('\\'));
    (dir.components().count() >= 4 && !d.starts_with(&windows)).then_some(d)
}

/// Exe auquel rattacher les fenêtres d'un process. Un exe installé sous le dossier d'une app
/// épinglée lui est rattaché (steamwebhelper -> Steam, Discord\app-1.0\Discord.exe -> Discord).
fn owning_exe(pid: u32, pins: &HashSet<String>) -> String {
    let exe = exe_path(pid);
    let lower = exe.to_lowercase();
    if exe.is_empty() || pins.contains(&lower) {
        return exe;
    }
    if let Some(pin) = pins.iter().filter(|p| pin_dir(p).is_some_and(|d| lower.starts_with(&d))).max_by_key(|p| p.len())
    {
        return pin.clone();
    }
    // App empaquetée (Store, MSIX) : son exe change de dossier à chaque mise à jour et ne contient pas
    // son icône. On la suit par son identifiant, qui sert aussi à la relancer et à l'épingler.
    sys::aumid(pid).map_or(exe, |id| format!("{APPS}{id}"))
}

fn app_info(path: &str, h: Option<HWND>) -> AppInfo {
    if path.to_lowercase().starts_with("shell:") {
        let name = icons::shell_name(path).or_else(|| h.map(title)).unwrap_or_else(|| "Application".into());
        let icon = icons::from_shell(path).or_else(|| h.and_then(icons::from_window));
        return AppInfo { name, path: path.to_string(), icon };
    }
    let stem = Path::new(path).file_stem().map(|s| s.to_string_lossy().to_string());
    let name = sys::file_description(path).or(stem).or_else(|| h.map(title)).unwrap_or_else(|| "Application".into());
    let icon = (!path.is_empty())
        .then(|| icons::from_path(path).or_else(|| icons::from_shell(path)))
        .flatten()
        .or_else(|| h.and_then(icons::from_window));
    AppInfo { name, path: path.to_string(), icon }
}

unsafe extern "system" fn collect(h: HWND, lp: LPARAM) -> BOOL {
    (*(lp.0 as *mut Vec<HWND>)).push(h);
    TRUE
}

/// Règle "Alt+Tab" simplifiée : fenêtres visibles, non possédées, non outils, non masquées (cloaked).
pub(crate) unsafe fn is_task(h: HWND) -> bool {
    if !IsWindowVisible(h).as_bool() || appbar::is_bar(h) {
        return false;
    }
    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
    let app_window = ex & WS_EX_APPWINDOW.0 != 0;
    if !app_window {
        if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
            return false;
        }
        if GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
            return false;
        }
    }
    let mut cloaked = 0u32;
    let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4);
    if cloaked != 0 || GetWindowTextLengthW(h) == 0 {
        return false;
    }
    !matches!(
        sys::class_name(h).as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Windows.UI.Core.CoreWindow"
    )
}

/// Au lancement de la barre : remet à leur place les fenêtres ouvertes avant elle (titre sous la barre,
/// ou maximisées sur tout l'écran parce que la bande n'était pas encore réservée).
fn settle_open_windows() {
    let mut handles: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut handles as *mut _ as isize));
        for h in handles.into_iter().filter(|&h| is_task(h)) {
            appbar::settle(h);
        }
    }
}

fn title(h: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Les apps UWP sont hébergées par ApplicationFrameHost : on cherche le vrai process.
unsafe fn real_pid(h: HWND) -> u32 {
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, Some(&mut pid));
    if sys::class_name(h) == "ApplicationFrameWindow" {
        let mut data = (pid, 0u32);
        let _ = EnumChildWindows(Some(h), Some(uwp_child), LPARAM(&mut data as *mut _ as isize));
        if data.1 != 0 {
            return data.1;
        }
    }
    pid
}

unsafe extern "system" fn uwp_child(c: HWND, lp: LPARAM) -> BOOL {
    let data = &mut *(lp.0 as *mut (u32, u32));
    let mut pid = 0u32;
    GetWindowThreadProcessId(c, Some(&mut pid));
    if pid != data.0 {
        data.1 = pid;
        return FALSE;
    }
    TRUE
}

pub fn exe_path(pid: u32) -> String {
    unsafe {
        let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(proc);
        if ok {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        }
    }
}

/// Clic sur une fenêtre : la ramène, ou la réduit si elle est déjà au premier plan.
pub fn activate(hwnd: isize) {
    let h = HWND(hwnd as *mut c_void);
    unsafe {
        if ACTIVE.load(Relaxed) == hwnd && !IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_MINIMIZE);
            return;
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        foreground(h);
    }
}

unsafe fn foreground(h: HWND) {
    if !SetForegroundWindow(h).as_bool() {
        // Verrou de premier plan : une frappe Alt factice débloque SetForegroundWindow.
        sys::press(&[VK_MENU]);
        let _ = SetForegroundWindow(h);
    }
}

/// Amène une fenêtre sur l'écran de la barre `bar` et la met devant : même place dans la zone de travail
/// (resserrée si elle ne tient pas), toujours agrandie si elle l'était. Une fenêtre réduite revient ouverte.
pub fn bring_to(hwnd: isize, bar: HWND) {
    if move_to(hwnd, bar) {
        unsafe { foreground(HWND(hwnd as *mut c_void)) }
    } else {
        activate(hwnd);
    }
}

/// Le déplacement de `bring_to`, sans la mettre devant. Faux si elle y est déjà (ou illisible) : rien n'a bougé.
fn move_to(hwnd: isize, bar: HWND) -> bool {
    let h = HWND(hwnd as *mut c_void);
    unsafe {
        let work = |m: HMONITOR| {
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            GetMonitorInfoW(m, &mut mi).as_bool().then_some(mi.rcWork)
        };
        // Une fenêtre réduite compte pour l'écran où elle reviendra.
        let src = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let dst = MonitorFromWindow(bar, MONITOR_DEFAULTTONEAREST);
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let (Some(sw), Some(dw)) = (work(src), work(dst)) else { return false };
        if src == dst || GetWindowPlacement(h, &mut wp).is_err() {
            return false;
        }
        // rcNormalPosition est en coordonnées de l'espace de travail (origine : zone de travail de l'écran
        // principal) : seuls les écarts comptent, sauf pour borner à la zone de travail d'arrivée.
        let origin = work(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)).unwrap_or_default();
        let dws = RECT {
            left: dw.left - origin.left,
            top: dw.top - origin.top,
            right: dw.right - origin.left,
            bottom: dw.bottom - origin.top,
        };
        let r = wp.rcNormalPosition;
        let (w, hh) = ((r.right - r.left).min(dw.right - dw.left), (r.bottom - r.top).min(dw.bottom - dw.top));
        let left = (r.left + dw.left - sw.left).clamp(dws.left, dws.right - w);
        let top = (r.top + dw.top - sw.top).clamp(dws.top, dws.bottom - hh);
        wp.rcNormalPosition = RECT { left, top, right: left + w, bottom: top + hh };
        let maximized = IsZoomed(h).as_bool()
            || (IsIconic(h).as_bool() && wp.flags.contains(WPF_RESTORETOMAXIMIZED));
        // Agrandie : d'abord posée à sa place normale sur l'autre écran, puis agrandie là-bas.
        wp.showCmd = SW_SHOWNORMAL.0 as u32;
        wp.flags = WINDOWPLACEMENT_FLAGS(0);
        let _ = SetWindowPlacement(h, &wp);
        if maximized {
            let _ = ShowWindow(h, SW_MAXIMIZE);
        }
        true
    }
}

/// Fenêtre attendue après un lancement depuis une barre : elle s'ouvre sur l'écran de cette barre.
/// Sans ça, Windows rouvre chaque app (les Paramètres en tête) là où elle était la dernière fois.
struct Follow {
    bar: isize,
    /// Fenêtre active au moment du lancement : jamais déplacée (le focus peut lui revenir tout seul).
    prev: isize,
    since: Instant,
    /// Lien vers les Paramètres : seule leur fenêtre compte, déjà ouverte ou non, et elle s'ouvre agrandie.
    settings: bool,
    /// App lancée : le processus de sa première fenêtre (écran de démarrage puis fenêtre principale).
    pid: u32,
    moved: Vec<isize>,
}
static FOLLOW: Mutex<Option<Follow>> = Mutex::new(None);
const FOLLOW_FOR: Duration = Duration::from_secs(8);

/// Lancement depuis la barre `bar` : les fenêtres de l'app qui passent au premier plan dans les 8 s
/// viennent sur l'écran de cette barre.
pub fn follow(bar: HWND, settings: bool) {
    let prev = ACTIVE.load(Relaxed);
    *FOLLOW.lock().unwrap() = Some(Follow { bar: bar.0 as isize, prev, since: Instant::now(), settings, pid: 0, moved: Vec::new() });
}

/// Appelée par le hook à chaque changement de premier plan : rapide, le reste se fait à part.
fn followed(h: HWND) {
    let hw = h.0 as isize;
    let (bar, settings) = {
        let mut slot = FOLLOW.lock().unwrap();
        let Some(f) = slot.as_mut() else { return };
        if f.since.elapsed() > FOLLOW_FOR {
            *slot = None;
            return;
        }
        if f.moved.contains(&hw) || appbar::is_bar(h) {
            return;
        }
        // Une fenêtre choisie à la souris entre-temps n'est pas celle qu'on attend.
        if !f.settings && (hw == f.prev || unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0) {
            return;
        }
        f.moved.push(hw);
        (f.bar, f.settings)
    };
    std::thread::spawn(move || {
        let (h, b) = (HWND(hw as *mut c_void), HWND(bar as *mut c_void));
        // Les Paramètres (et les apps du Store) passent au premier plan avant d'avoir un titre et leur
        // vrai processus : on attend qu'ils soient reconnaissables, 2 s au plus.
        let mut found = false;
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(80));
            if !unsafe { is_task(h) } {
                continue;
            }
            let pid = unsafe { real_pid(h) };
            if settings {
                if !exe_path(pid).to_lowercase().ends_with("\\systemsettings.exe") {
                    continue;
                }
            } else {
                // App lancée : ses fenêtres suivantes (écran de démarrage puis fenêtre principale) seulement.
                let mut slot = FOLLOW.lock().unwrap();
                let Some(f) = slot.as_mut() else { return };
                if f.pid != 0 && f.pid != pid {
                    return;
                }
                f.pid = pid;
            }
            found = true;
            break;
        }
        if !found {
            return;
        }
        // L'app finit parfois de se placer juste après son apparition : on vérifie une seconde fois.
        for wait in [0, 450] {
            std::thread::sleep(Duration::from_millis(wait));
            unsafe {
                // Jamais `bring_to` ici : sur le bon écran, son repli `activate` réduirait la fenêtre active.
                move_to(hw, b);
                if settings && !IsZoomed(h).as_bool() {
                    let _ = ShowWindow(h, SW_MAXIMIZE);
                }
            }
        }
    });
}

/// Menu d'une app du dock : réduit une fenêtre, ou la rouvre et la met devant.
pub fn show(hwnd: isize, minimize: bool) {
    let h = HWND(hwnd as *mut c_void);
    unsafe {
        if minimize {
            let _ = ShowWindow(h, SW_MINIMIZE);
        } else {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            foreground(h);
        }
    }
}

/// Processus d'une fenêtre : le vrai pour une app UWP, pas son hôte ApplicationFrameHost.
pub fn pid_of(hwnd: isize) -> u32 {
    unsafe { real_pid(HWND(hwnd as *mut c_void)) }
}

/// Peut-on forcer l'arrêt de ce processus ? Jamais l'Explorateur (c'est aussi le bureau et la barre de
/// Windows), l'hôte des apps UWP (il les porte toutes) ni maxbar.
pub fn killable(pid: u32) -> bool {
    let exe = exe_path(pid).to_lowercase();
    pid != 0
        && pid != std::process::id()
        && !exe.is_empty()
        && !["\\explorer.exe", "\\applicationframehost.exe", "\\dwm.exe", "\\csrss.exe"].iter().any(|e| exe.ends_with(e))
}

/// Forcer l'arrêt : termine les processus de ces fenêtres (comme « Fin de tâche »).
pub fn kill(hwnds: &[isize]) -> Result<(), String> {
    let mut pids: Vec<u32> = hwnds.iter().map(|&h| pid_of(h)).collect();
    pids.sort_unstable();
    pids.dedup();
    if pids.iter().any(|&p| !killable(p)) {
        return Err("application protégée".into());
    }
    for pid in pids {
        unsafe {
            let proc = OpenProcess(PROCESS_TERMINATE, false, pid).map_err(|e| e.message().to_string())?;
            let done = TerminateProcess(proc, 1);
            let _ = CloseHandle(proc);
            done.map_err(|e| e.message().to_string())?;
        }
    }
    Ok(())
}

pub fn close(hwnd: isize) {
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut c_void)), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    h: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || h.is_invalid() {
        return;
    }
    // Ignore les sous-contrôles (champs de texte, etc.) sauf à la destruction (fenêtre déjà invalide).
    if event != EVENT_OBJECT_DESTROY && GetAncestor(h, GA_ROOT) != h {
        return;
    }
    match event {
        EVENT_SYSTEM_FOREGROUND => {
            appbar::on_foreground(h);
            followed(h);
        }
        EVENT_OBJECT_SHOW | EVENT_SYSTEM_MOVESIZEEND => appbar::keep_clear(h),
        _ => {}
    }
    if event == EVENT_SYSTEM_MOVESIZEEND {
        return;
    }
    let ev = if event == EVENT_SYSTEM_FOREGROUND { Ev::Foreground(h.0 as isize) } else { Ev::Dirty };
    if let Some(tx) = TX.get() {
        let _ = tx.send(ev);
    }
}

fn hook_thread() {
    let ranges = [
        (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
        (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
        (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
        (EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
    ];
    unsafe {
        for (min, max) in ranges {
            SetWinEventHook(min, max, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
