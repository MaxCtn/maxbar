//! Notifications des applications, montrées dans l'îlot plutôt qu'en bannière Windows.
//!
//! Windows range chaque notification (Teams, Outlook, Chrome…) dans sa base `wpndatabase.db`, lisible par
//! l'utilisateur : on la relit toutes les 500 ms avec la SQLite de Windows (winsqlite3.dll, chargée à la
//! demande, sans dépendance à compiler). Les notifications encore dans le centre de notifications sont
//! publiées sur le sujet `notifications` ; l'îlot montre les nouvelles, le volet de l'horloge les liste.
//!
//! Pour ne pas les voir deux fois, la bannière de Windows est coupée application par application
//! (`ShowBanner = 0`, réglage utilisateur, sans droits admin). Les applications coupées par maxbar sont
//! notées dans `%APPDATA%\maxbar\banners.json` et rétablies à la fermeture ou si l'option est retirée.
//!
//! Le même fil surveille le micro et la caméra (registre `CapabilityAccessManager`) : sujet `privacy`.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use serde_json::json;
use tauri::{AppHandle, Manager};
use windows::core::{w, PCSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, HMODULE};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, RRF_RT_REG_DWORD, RRF_RT_REG_QWORD,
};

use crate::{icons, publish, sys, ConfigState};

const TICK: Duration = Duration::from_millis(500);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings";
const CONSENT: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore";
/// Messageries dont la première notification ne doit pas déjà passer en bannière.
const MESSAGING: [&str; 7] =
    ["MSTeams_", "Microsoft.OutlookForWindows_", "Microsoft.Office.", "Microsoft.YourPhone_", "5319275A.WhatsApp", "Slack", "Discord"];

/// Notifications retirées dans maxbar (le centre de notifications de Windows les garde).
static DISMISSED: Mutex<Option<HashSet<i64>>> = Mutex::new(None);
/// Liste à republier (une notification retirée, l'option changée).
static DIRTY: AtomicBool = AtomicBool::new(false);
/// Bannières à revoir (option changée).
static BANNERS: AtomicBool = AtomicBool::new(true);
/// Dernière liste publiée : de quoi ouvrir une notification.
static ITEMS: Mutex<Vec<Item>> = Mutex::new(Vec::new());

#[derive(Serialize, Clone)]
struct Item {
    id: i64,
    app: String,
    title: String,
    body: String,
    attribution: String,
    image: Option<String>,
    /// Arrivée, en millisecondes depuis 1970.
    time: i64,
    /// Rappel, alarme, urgent : reste dans l'îlot jusqu'à ce qu'on le retire.
    sticky: bool,
    /// Boutons qui ouvrent une adresse (les autres passent par l'application, hors de portée).
    actions: Vec<String>,
    #[serde(skip)]
    url: Option<String>,
    #[serde(skip)]
    action_urls: Vec<String>,
}

#[derive(Serialize, Clone)]
struct App {
    name: String,
    icon: Option<String>,
}

// ======================================================================= SQLite de Windows
type OpenFn = unsafe extern "C" fn(*const u8, *mut *mut c_void, i32, *const u8) -> i32;
type PrepareFn = unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut *mut c_void, *mut *const u8) -> i32;
type StmtFn = unsafe extern "C" fn(*mut c_void) -> i32;
type ColI64Fn = unsafe extern "C" fn(*mut c_void, i32) -> i64;
type ColPtrFn = unsafe extern "C" fn(*mut c_void, i32) -> *const c_void;
type ColIntFn = unsafe extern "C" fn(*mut c_void, i32) -> i32;
type BusyFn = unsafe extern "C" fn(*mut c_void, i32) -> i32;

const SQLITE_ROW: i32 = 100;
const SQLITE_OPEN_READONLY: i32 = 0x1;

struct Lite {
    open: OpenFn,
    prepare: PrepareFn,
    step: StmtFn,
    finalize: StmtFn,
    close: StmtFn,
    int64: ColI64Fn,
    blob: ColPtrFn,
    bytes: ColIntFn,
    busy: BusyFn,
}

impl Lite {
    fn load() -> Option<Self> {
        unsafe {
            let h: HMODULE = LoadLibraryW(w!("winsqlite3.dll")).ok()?;
            macro_rules! f {
                ($name:literal) => {
                    std::mem::transmute(GetProcAddress(h, PCSTR(concat!($name, "\0").as_ptr()))?)
                };
            }
            Some(Self {
                open: f!("sqlite3_open_v2"),
                prepare: f!("sqlite3_prepare_v2"),
                step: f!("sqlite3_step"),
                finalize: f!("sqlite3_finalize"),
                close: f!("sqlite3_close"),
                int64: f!("sqlite3_column_int64"),
                blob: f!("sqlite3_column_blob"),
                bytes: f!("sqlite3_column_bytes"),
                busy: f!("sqlite3_busy_timeout"),
            })
        }
    }
}

struct Db {
    lite: &'static Lite,
    db: *mut c_void,
}

struct Row<'a> {
    lite: &'a Lite,
    stmt: *mut c_void,
}

impl Row<'_> {
    fn int(&self, col: i32) -> i64 {
        unsafe { (self.lite.int64)(self.stmt, col) }
    }
    fn bytes(&self, col: i32) -> Vec<u8> {
        unsafe {
            let p = (self.lite.blob)(self.stmt, col) as *const u8;
            let n = (self.lite.bytes)(self.stmt, col).max(0) as usize;
            if p.is_null() || n == 0 {
                return Vec::new();
            }
            std::slice::from_raw_parts(p, n).to_vec()
        }
    }
    fn text(&self, col: i32) -> String {
        decode_bytes(self.bytes(col))
    }
}

impl Db {
    fn open(lite: &'static Lite) -> Option<Self> {
        let path = std::env::var("LOCALAPPDATA").ok()? + r"\Microsoft\Windows\Notifications\wpndatabase.db";
        let c = std::ffi::CString::new(path).ok()?;
        let mut db = std::ptr::null_mut();
        unsafe {
            if (lite.open)(c.as_ptr() as *const u8, &mut db, SQLITE_OPEN_READONLY, std::ptr::null()) != 0 {
                if !db.is_null() {
                    (lite.close)(db);
                }
                return None;
            }
            (lite.busy)(db, 300);
        }
        Some(Self { lite, db })
    }

    /// Exécute une requête ; `false` si elle échoue (base remplacée, verrouillée).
    fn query(&self, sql: &str, mut each: impl FnMut(&Row)) -> bool {
        let c = format!("{sql}\0");
        let mut stmt = std::ptr::null_mut();
        unsafe {
            if (self.lite.prepare)(self.db, c.as_ptr(), -1, &mut stmt, std::ptr::null_mut()) != 0 || stmt.is_null() {
                return false;
            }
            let row = Row { lite: self.lite, stmt };
            while (self.lite.step)(stmt) == SQLITE_ROW {
                each(&row);
            }
            (self.lite.finalize)(stmt);
        }
        true
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        unsafe {
            (self.lite.close)(self.db);
        }
    }
}

/// Textes en UTF-8, sinon en Windows-1252 (certaines applications écrivent leur XML dans la page ANSI).
fn decode_bytes(b: Vec<u8>) -> String {
    match String::from_utf8(b) {
        Ok(s) => s,
        Err(e) => {
            const HIGH: [char; 32] = [
                '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}', '\u{90}', '‘',
                '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
            ];
            e.into_bytes()
                .into_iter()
                .map(|c| if (0x80..0xa0).contains(&c) { HIGH[(c - 0x80) as usize] } else { c as char })
                .collect()
        }
    }
}

// ======================================================================= XML des notifications
/// Éléments `<tag …>contenu</tag>` ou `<tag …/>` : (attributs, contenu).
fn elements<'a>(xml: &'a str, tag: &str) -> Vec<(&'a str, &'a str)> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = xml[from..].find(&open) {
        let start = from + i + open.len();
        let next = xml[start..].chars().next();
        if !matches!(next, Some(c) if c.is_whitespace() || c == '>' || c == '/') {
            from = start;
            continue;
        }
        let Some(end) = xml[start..].find('>') else { break };
        let attrs = &xml[start..start + end];
        let after = start + end + 1;
        if attrs.ends_with('/') {
            out.push((attrs.trim_end_matches('/'), ""));
            from = after;
        } else if let Some(j) = xml[after..].find(&close) {
            out.push((attrs, &xml[after..after + j]));
            from = after + j + close.len();
        } else {
            out.push((attrs, ""));
            from = after;
        }
    }
    out
}

fn attr(attrs: &str, name: &str) -> Option<String> {
    for q in ['"', '\''] {
        let key = format!("{name}={q}");
        let mut from = 0;
        while let Some(i) = attrs[from..].find(&key) {
            let at = from + i;
            if at == 0 || attrs[..at].ends_with(char::is_whitespace) {
                let v = &attrs[at + key.len()..];
                return v.find(q).map(|j| entities(&v[..j]));
            }
            from = at + key.len();
        }
    }
    None
}

fn entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|&e| e < 12) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let c = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ if ent.starts_with("#x") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match c {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Texte d'un élément (sans balises internes), espaces resserrés.
fn inner_text(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    entities(out.trim())
}

struct Parsed {
    title: String,
    body: String,
    attribution: String,
    image: Option<String>,
    url: Option<String>,
    sticky: bool,
    call: bool,
    actions: Vec<(String, String)>,
}

fn parse(xml: &str) -> Parsed {
    let toast = elements(xml, "toast").into_iter().next().map(|e| e.0).unwrap_or("");
    let scenario = attr(toast, "scenario").unwrap_or_default();
    let launch = attr(toast, "launch").unwrap_or_default();
    let protocol = attr(toast, "activationType").is_some_and(|t| t == "protocol");
    let url = if protocol && !launch.is_empty() {
        Some(launch.clone())
    } else {
        // Chrome et Edge glissent l'adresse du site dans leurs arguments.
        launch.find("https://").or_else(|| launch.find("http://")).map(|i| {
            launch[i..].split(['|', ' ', '#']).next().unwrap_or_default().to_string()
        })
    };
    let mut texts = Vec::new();
    let mut attribution = String::new();
    for (a, inner) in elements(xml, "text") {
        let t = inner_text(inner);
        if t.is_empty() {
            continue;
        }
        if attr(a, "placement").is_some_and(|p| p == "attribution") {
            attribution = t;
        } else {
            texts.push(t);
        }
    }
    let mut image = None;
    let mut inline = None;
    for (a, _) in elements(xml, "image") {
        let Some(src) = attr(a, "src").filter(|s| !s.is_empty()) else { continue };
        match attr(a, "placement").as_deref() {
            Some("appLogoOverride") => image = Some(src),
            Some("hero") | None => inline = inline.or(Some(src)),
            _ => {}
        }
    }
    let actions = elements(xml, "action")
        .into_iter()
        .filter(|(a, _)| attr(a, "activationType").is_some_and(|t| t == "protocol"))
        .filter(|(a, _)| attr(a, "placement").is_none())
        .filter_map(|(a, _)| Some((attr(a, "content")?, attr(a, "arguments")?)))
        .take(3)
        .collect();
    let mut it = texts.into_iter().map(|t| t.replace("\r\n", "\n"));
    let mut title = it.next().unwrap_or_default();
    let mut body: Vec<String> = it.collect();
    // Certaines applis (Dolby...) mettent titre et texte dans un seul bloc : la première ligne sert de titre.
    if let Some((head, rest)) = title.split_once('\n').map(|(h, r)| (h.trim().to_string(), r.trim().to_string())) {
        title = head;
        if !rest.is_empty() {
            body.insert(0, rest);
        }
    }
    Parsed {
        title,
        body: body.join("\n"),
        attribution,
        image: image.or(inline),
        url,
        sticky: matches!(scenario.as_str(), "reminder" | "alarm" | "urgent"),
        call: scenario == "incomingCall",
        actions,
    }
}

// ======================================================================= applications et images
fn app_info(aumid: &str) -> App {
    let parsing = format!("{}{aumid}", crate::pins::APPS);
    let name = icons::shell_name(&parsing).filter(|n| !n.contains('!') && !n.contains('\\'));
    let fallback = || {
        if aumid.starts_with("Windows.") || aumid.starts_with("Microsoft.Windows.") {
            return "Windows".to_string();
        }
        let tail = aumid.rsplit(['\\', '!']).next().unwrap_or(aumid);
        let tail = tail.trim_end_matches(".exe").trim_end_matches(".EXE");
        let head = tail.split('_').next().unwrap_or(tail);
        head.rsplit('.').next().unwrap_or(head).to_string()
    };
    App { name: name.unwrap_or_else(fallback), icon: icons::from_shell(&parsing) }
}

fn mime(bytes: &[u8], path: &str) -> &'static str {
    let p = path.to_ascii_lowercase();
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF8") {
        "image/gif"
    } else if bytes.starts_with(b"RIFF") {
        "image/webp"
    } else if p.ends_with(".svg") || bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml") {
        "image/svg+xml"
    } else {
        "image/png"
    }
}

/// Image d'une notification (photo de l'expéditeur, logo) en data URL : la barre n'affiche que des images
/// locales.
fn image(src: &str, aumid: &str) -> Option<String> {
    if src.starts_with("data:") {
        return Some(src.to_string());
    }
    let bytes = if src.starts_with("http://") || src.starts_with("https://") {
        let o = Command::new("curl.exe")
            .args(["-sSL", "--ssl-no-revoke", "--max-time", "4", "--max-filesize", "2000000", src])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        o.status.success().then_some(o.stdout)?
    } else {
        let pfn = aumid.split('!').next().unwrap_or_default();
        let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
        let path = if let Some(rest) = src.strip_prefix("ms-appdata:///") {
            let (folder, file) = rest.split_once('/')?;
            let folder = match folder {
                "local" => "LocalState",
                "localcache" => "LocalCache",
                "temp" => "TempState",
                "roaming" => "RoamingState",
                _ => return None,
            };
            format!(r"{local}\Packages\{pfn}\{folder}\{}", file.replace('/', "\\"))
        } else if let Some(rest) = src.strip_prefix("file:///") {
            rest.replace("%20", " ").replace('/', "\\")
        } else if src.len() > 2 && src.as_bytes()[1] == b':' {
            src.to_string()
        } else {
            return None;
        };
        let meta = std::fs::metadata(&path).ok()?;
        if meta.len() > 2_000_000 {
            return None;
        }
        std::fs::read(&path).ok()?
    };
    if bytes.is_empty() {
        return None;
    }
    Some(format!("data:{};base64,{}", mime(&bytes, src), STANDARD.encode(&bytes)))
}

// ======================================================================= registre
fn wide(s: &str) -> Vec<u16> {
    sys::wide(s)
}

fn reg_dword(key: &str, value: &str) -> Option<u32> {
    let (k, v) = (wide(key), wide(value));
    let mut data = 0u32;
    let mut size = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    (r == ERROR_SUCCESS).then_some(data)
}

fn reg_qword(key: &str, value: &str) -> Option<u64> {
    let (k, v) = (wide(key), wide(value));
    let mut data = 0u64;
    let mut size = 8u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_QWORD,
            None,
            Some(&mut data as *mut u64 as *mut c_void),
            Some(&mut size),
        )
    };
    (r == ERROR_SUCCESS).then_some(data)
}

fn set_dword(key: &str, value: &str, data: u32) -> bool {
    let (k, v) = (wide(key), wide(value));
    unsafe {
        let mut h = HKEY::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut h,
            None,
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let ok = RegSetValueExW(h, PCWSTR(v.as_ptr()), None, REG_DWORD, Some(&data.to_le_bytes())) == ERROR_SUCCESS;
        let _ = RegCloseKey(h);
        ok
    }
}

fn subkeys(key: &str) -> Vec<String> {
    let k = wide(key);
    let mut out = Vec::new();
    unsafe {
        let mut h = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), None, KEY_READ, &mut h) != ERROR_SUCCESS {
            return out;
        }
        let mut buf = [0u16; 512];
        for i in 0.. {
            let mut len = buf.len() as u32;
            if RegEnumKeyExW(h, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        let _ = RegCloseKey(h);
    }
    out
}

// ======================================================================= bannières de Windows
fn banners_file() -> std::path::PathBuf {
    crate::config::path().with_file_name("banners.json")
}

fn banners_load() -> Vec<String> {
    std::fs::read_to_string(banners_file()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn banners_save(list: &[String]) {
    let _ = std::fs::write(banners_file(), serde_json::to_string(list).unwrap_or_default());
}

static BANNER_LOCK: Mutex<()> = Mutex::new(());

/// Coupe la bannière Windows de ces applications (sauf celles que l'utilisateur a déjà réglées).
fn banners_off(aumids: impl IntoIterator<Item = String>) {
    let _g = BANNER_LOCK.lock().unwrap();
    let mut list = banners_load();
    let before = list.len();
    for a in aumids {
        if a.is_empty() || list.contains(&a) {
            continue;
        }
        let key = format!(r"{SETTINGS}\{a}");
        if reg_dword(&key, "ShowBanner") == Some(0) {
            continue;
        }
        if set_dword(&key, "ShowBanner", 0) {
            list.push(a);
        }
    }
    if list.len() != before {
        banners_save(&list);
    }
}

/// Rétablit les bannières coupées par maxbar (fermeture, option retirée).
pub fn restore_banners() {
    let _g = BANNER_LOCK.lock().unwrap();
    for a in banners_load() {
        let key = wide(&format!(r"{SETTINGS}\{a}"));
        if reg_dword(&format!(r"{SETTINGS}\{a}"), "ShowBanner") == Some(0) {
            unsafe {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), w!("ShowBanner"));
            }
        }
    }
    banners_save(&[]);
}

// ======================================================================= micro et caméra
fn friendly(raw: &str, packaged: bool) -> String {
    let stem = if packaged {
        raw.split('_').next().unwrap_or(raw).to_string()
    } else {
        let path = raw.replace('#', "\\");
        if let Some(d) = sys::file_description(&path) {
            return d;
        }
        path.rsplit('\\').next().unwrap_or(&path).trim_end_matches(".exe").to_string()
    };
    match stem.to_ascii_lowercase().as_str() {
        "msteams" | "ms-teams" | "teams" => "Teams".into(),
        "microsoft.windowscamera" => "Caméra".into(),
        "microsoft.windowssoundrecorder" => "Magnétophone".into(),
        "chrome" => "Chrome".into(),
        "msedge" => "Edge".into(),
        "zoom" => "Zoom".into(),
        _ => stem.trim_start_matches("Microsoft.").to_string(),
    }
}

/// Applications qui utilisent le micro ou la caméra en ce moment : (nom, depuis en ms, identifiant). L'identifiant
/// (famille du paquet, ou chemin de l'exe) situe l'écran de l'app.
fn in_use(cap: &str) -> Vec<(String, i64, String)> {
    let base = format!(r"{CONSENT}\{cap}");
    let mut out: Vec<(String, i64, String)> = Vec::new();
    // En cours d'utilisation : un début noté et pas encore de fin. Relu chaque seconde : le nom de l'app (lu
    // dans son programme, coûteux) seulement pour celles-là, et une fois pour toutes.
    let active = |key: &str| {
        let start = reg_qword(key, "LastUsedTimeStart").unwrap_or(0);
        let stop = reg_qword(key, "LastUsedTimeStop").unwrap_or(1);
        (start > 0 && stop == 0).then_some(start)
    };
    let mut push = |start: u64, raw: &str, packaged: bool, id: String| {
        let name = NAMES
            .lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .entry(raw.to_string())
            .or_insert_with(|| friendly(raw, packaged))
            .clone();
        if !name.eq_ignore_ascii_case("maxbar") && !out.iter().any(|o| o.0 == name) {
            out.push((name, filetime_ms(start as i64), id.to_lowercase()));
        }
    };
    for sub in subkeys(&base) {
        if sub == "NonPackaged" {
            for s2 in subkeys(&format!(r"{base}\NonPackaged")) {
                if let Some(start) = active(&format!(r"{base}\NonPackaged\{s2}")) {
                    push(start, &s2, false, s2.replace('#', "\\"));
                }
            }
        } else if let Some(start) = active(&format!(r"{base}\{sub}")) {
            push(start, &sub, true, sub.clone());
        }
    }
    out
}

/// Noms des apps qui utilisent micro ou caméra, déjà lus.
static NAMES: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

fn filetime_ms(ft: i64) -> i64 {
    ft / 10_000 - 11_644_473_600_000
}

// ======================================================================= fil de lecture
fn island_on(app: &AppHandle) -> bool {
    app.state::<ConfigState>().0.lock().unwrap().island_notifications
}

pub fn start(app: AppHandle) {
    let _ = std::thread::Builder::new().name("notifications".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let lite: Option<&'static Lite> = Lite::load().map(|l| &*Box::leak(Box::new(l)));
        let mut db: Option<Db> = None;
        let mut sig = (-1i64, -1i64);
        let mut apps: HashMap<String, App> = HashMap::new();
        let mut images: HashMap<String, Option<String>> = HashMap::new();
        let mut parsed: HashMap<i64, Item> = HashMap::new();
        let mut privacy = String::new();
        let mut tick = 0u64;
        loop {
            if let Some(lite) = lite {
                if db.is_none() {
                    db = Db::open(lite);
                }
                // Signature de la table : nouvelle notification ou notification retirée de Windows.
                let mut now = None;
                if let Some(d) = &db {
                    let ok = d.query("select ifnull(max(Id), 0), count(*) from Notification where Type = 'toast'", |r| {
                        now = Some((r.int(0), r.int(1)));
                    });
                    if !ok {
                        db = None;
                    }
                }
                let banners = BANNERS.swap(false, Relaxed);
                if let (Some(d), Some(s)) = (&db, now) {
                    if s != sig || DIRTY.swap(false, Relaxed) || banners {
                        sig = s;
                        let mut rows: Vec<(i64, String, String, i64)> = Vec::new();
                        d.query(
                            "select n.Id, h.PrimaryId, n.Payload, n.ArrivalTime from Notification n \
                             join NotificationHandler h on h.RecordId = n.HandlerId \
                             where n.Type = 'toast' order by n.Id desc limit 40",
                            |r| rows.push((r.int(0), r.text(1), r.text(2), r.int(3))),
                        );
                        if island_on(&app) {
                            let mut aumids: Vec<String> = rows.iter().map(|r| r.1.clone()).collect();
                            if banners {
                                // Applications qui ont déjà notifié (clé créée par Windows) et messageries.
                                aumids.extend(subkeys(SETTINGS));
                                d.query("select PrimaryId from NotificationHandler", |r| {
                                    let id = r.text(0);
                                    if MESSAGING.iter().any(|m| id.starts_with(m)) {
                                        aumids.push(id);
                                    }
                                });
                            }
                            banners_off(aumids);
                        }
                        let dismissed = DISMISSED.lock().unwrap().clone().unwrap_or_default();
                        let mut items = Vec::new();
                        for (id, aumid, payload, arrival) in rows {
                            if dismissed.contains(&id) {
                                continue;
                            }
                            if !parsed.contains_key(&id) {
                                let p = parse(&payload);
                                if p.call || (p.title.is_empty() && p.body.is_empty()) {
                                    continue;
                                }
                                let img = p.image.as_ref().and_then(|src| {
                                    images.entry(src.clone()).or_insert_with(|| image(src, &aumid)).clone()
                                });
                                parsed.insert(
                                    id,
                                    Item {
                                        id,
                                        app: aumid.clone(),
                                        title: p.title,
                                        body: p.body,
                                        attribution: p.attribution,
                                        image: img,
                                        time: filetime_ms(arrival),
                                        sticky: p.sticky,
                                        actions: p.actions.iter().map(|a| a.0.clone()).collect(),
                                        url: p.url,
                                        action_urls: p.actions.into_iter().map(|a| a.1).collect(),
                                    },
                                );
                            }
                            apps.entry(aumid.clone()).or_insert_with(|| app_info(&aumid));
                            items.push(parsed[&id].clone());
                        }
                        parsed.retain(|id, _| items.iter().any(|i| i.id == *id));
                        if images.len() > 200 {
                            images.clear();
                        }
                        let used: HashMap<&String, &App> =
                            apps.iter().filter(|(k, _)| items.iter().any(|i| &i.app == *k)).collect();
                        publish(&app, "notifications", &json!({ "items": items, "apps": used }));
                        *ITEMS.lock().unwrap() = items;
                    }
                }
            }
            // Micro et caméra : toutes les secondes.
            if tick % 2 == 0 {
                let mic = in_use("microphone");
                let cam = in_use("webcam");
                let key = format!("{mic:?}{cam:?}");
                if key != privacy {
                    privacy = key;
                    let list = |v: Vec<(String, i64, String)>| {
                        v.into_iter().map(|(app, since, id)| json!({ "app": app, "since": since, "id": id })).collect::<Vec<_>>()
                    };
                    publish(&app, "privacy", &json!({ "mic": list(mic), "cam": list(cam) }));
                }
            }
            // Nouvelles applications : leurs bannières aussi (toutes les 30 s).
            if tick % 60 == 59 && island_on(&app) {
                BANNERS.store(true, Relaxed);
            }
            tick += 1;
            std::thread::sleep(TICK);
        }
    });
}

// ======================================================================= commandes
fn find(id: i64) -> Option<Item> {
    ITEMS.lock().unwrap().iter().find(|i| i.id == id).cloned()
}

fn dismiss(ids: &[i64]) {
    DISMISSED.lock().unwrap().get_or_insert_with(HashSet::new).extend(ids);
    DIRTY.store(true, Relaxed);
}

/// Ouvre ce dont parle la notification : son adresse, sinon l'application.
#[tauri::command]
pub fn notif_open(id: i64) {
    let Some(item) = find(id) else { return };
    match &item.url {
        Some(url) => sys::open(url),
        None => sys::open(&format!("{}{}", crate::pins::APPS, item.app)),
    }
    dismiss(&[id]);
}

#[tauri::command]
pub fn notif_action(id: i64, index: usize) {
    if let Some(url) = find(id).and_then(|i| i.action_urls.get(index).cloned()) {
        sys::open(&url);
        dismiss(&[id]);
    }
}

/// Retire des notifications de maxbar (Windows les garde dans son centre de notifications).
#[tauri::command]
pub fn notif_dismiss(ids: Vec<i64>) {
    dismiss(&ids);
}

/// Option « notifications dans l'îlot » changée : bannières coupées ou rétablies.
pub fn island_changed(on: bool) {
    if on {
        BANNERS.store(true, Relaxed);
    } else {
        std::thread::spawn(restore_banners);
    }
}
