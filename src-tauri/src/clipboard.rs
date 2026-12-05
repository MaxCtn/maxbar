//! Historique du presse-papiers : textes, images et fichiers copiés depuis le lancement de maxbar.
//!
//! Une fenêtre message inscrite par AddClipboardFormatListener reçoit WM_CLIPBOARDUPDATE à chaque copie.
//! Rien n'est écrit sur le disque : l'historique disparaît à la fermeture de maxbar. Les contenus que les
//! gestionnaires de mots de passe marquent comme privés (mêmes formats que l'historique Win+V) sont ignorés.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use tauri::AppHandle;
use windows::core::{w, Error, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, RegisterClassW, SetTimer,
    TranslateMessage, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_TIMER, WNDCLASSW,
};

use crate::{appbar, publish};

const MAX_ITEMS: usize = 40;
/// Les images restent en mémoire telles quelles (une capture 1080p pèse 8 Mo) : on borne leur nombre et leur poids.
const MAX_IMAGES: usize = 8;
const IMAGE_BUDGET: usize = 48 << 20;
/// Au-delà, le texte n'est pas gardé (fichier entier, journal...).
const MAX_TEXT_BYTES: usize = 2 << 20;
const PREVIEW_CHARS: usize = 400;
const THUMB_W: usize = 200;
const THUMB_H: usize = 100;

#[derive(Clone)]
enum Data {
    Text(String),
    /// Contenu brut au format CF_DIB, rendu tel quel.
    Image(Vec<u8>),
    Files(Vec<String>),
}

/// Ce que l'interface affiche d'un élément.
#[derive(Serialize, Clone, PartialEq)]
struct Item {
    id: u64,
    kind: &'static str,
    text: String,
    meta: String,
    thumb: Option<String>,
    time: i64,
}

struct Entry {
    hash: u64,
    data: Data,
    item: Item,
}

#[derive(Serialize, PartialEq)]
struct Clip {
    items: Vec<Item>,
}

static ENTRIES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static APP: OnceLock<AppHandle> = OnceLock::new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn start(app: AppHandle) {
    let _ = APP.set(app);
    send(&ENTRIES.lock().unwrap());
    let _ = std::thread::Builder::new().name("clipboard".into()).spawn(|| unsafe { run() });
}

unsafe fn run() {
    let Ok(module) = GetModuleHandleW(None) else { return };
    let instance = HINSTANCE(module.0);
    let class = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        lpszClassName: w!("maxbar-clipboard"),
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        return;
    }
    let Ok(h) = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        w!("maxbar-clipboard"),
        PCWSTR::null(),
        WINDOW_STYLE(0),
        0,
        0,
        0,
        0,
        Some(HWND_MESSAGE),
        None,
        Some(instance),
        None,
    ) else {
        return;
    };
    // Ce qui est déjà dans le presse-papiers au lancement.
    capture();
    let _ = AddClipboardFormatListener(h);
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

/// Lecture différée après la notification : l'app qui copie tient encore le presse-papiers (une app .NET
/// ou OLE le rouvre pour finaliser sa copie). Le lire tout de suite fait échouer sa copie.
const READ_DELAY_MS: u32 = 150;
const READ_TIMER: usize = 1;

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // Plusieurs notifications rapprochées ne donnent qu'une lecture.
        WM_CLIPBOARDUPDATE => {
            SetTimer(Some(h), READ_TIMER, READ_DELAY_MS, None);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == READ_TIMER => {
            let _ = KillTimer(Some(h), READ_TIMER);
            capture();
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn send(entries: &[Entry]) {
    if let Some(app) = APP.get() {
        publish(app, "clipboard", &Clip { items: entries.iter().map(|e| e.item.clone()).collect() });
    }
}

/// Lit la nouvelle copie et la place en tête. Un contenu déjà connu remonte en tête au lieu d'être dupliqué
/// (c'est aussi ce qui se passe quand on recopie un élément depuis le panneau).
fn capture() {
    let Some(data) = (unsafe { read() }) else { return };
    let hash = fingerprint(&data);
    {
        let mut entries = ENTRIES.lock().unwrap();
        if let Some(i) = entries.iter().position(|e| e.hash == hash) {
            let mut e = entries.remove(i);
            e.item.time = now();
            entries.insert(0, e);
            send(&entries);
            return;
        }
    }
    // Miniature calculée hors du verrou.
    let Some(item) = describe(&data) else { return };
    let mut entries = ENTRIES.lock().unwrap();
    entries.insert(0, Entry { hash, data, item });
    trim(&mut entries);
    send(&entries);
}

fn trim(entries: &mut Vec<Entry>) {
    entries.truncate(MAX_ITEMS);
    let (mut count, mut weight) = (0, 0);
    entries.retain(|e| match &e.data {
        Data::Image(b) => {
            count += 1;
            weight += b.len();
            // La plus récente est toujours gardée.
            count == 1 || (count <= MAX_IMAGES && weight <= IMAGE_BUDGET)
        }
        _ => true,
    });
}

fn fingerprint(data: &Data) -> u64 {
    let mut s = DefaultHasher::new();
    match data {
        Data::Text(t) => (0u8, t).hash(&mut s),
        Data::Image(b) => (1u8, b).hash(&mut s),
        Data::Files(f) => (2u8, f).hash(&mut s),
    }
    s.finish()
}

fn describe(data: &Data) -> Option<Item> {
    let (kind, text, meta, thumb) = match data {
        Data::Text(t) => {
            let lines = t.lines().count();
            let preview: String = t.trim().chars().take(PREVIEW_CHARS).collect();
            ("text", preview, if lines > 1 { format!("{lines} lignes") } else { String::new() }, None)
        }
        Data::Image(dib) => {
            let (w, h, thumb) = thumbnail(dib)?;
            ("image", String::new(), format!("Image {w} × {h}"), Some(thumb))
        }
        Data::Files(files) => {
            let names: Vec<String> = files
                .iter()
                .map(|f| Path::new(f).file_name().map_or_else(|| f.clone(), |n| n.to_string_lossy().into_owned()))
                .collect();
            let meta = if files.len() > 1 { format!("{} fichiers", files.len()) } else { "1 fichier".into() };
            ("files", names.join(", ").chars().take(PREVIEW_CHARS).collect(), meta, None)
        }
    };
    Some(Item { id: NEXT_ID.fetch_add(1, Relaxed), kind, text, meta, thumb, time: now() })
}

// ------------------------------------------------------------------- lecture

/// Ouvre le presse-papiers ; une autre app peut le tenir quelques millisecondes.
unsafe fn open(owner: Option<HWND>) -> windows::core::Result<()> {
    let mut tries = 0;
    loop {
        match OpenClipboard(owner) {
            Ok(()) => return Ok(()),
            Err(e) if tries == 8 => return Err(e),
            Err(_) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }
}

unsafe fn read() -> Option<Data> {
    open(None).ok()?;
    let data = (|| {
        if private() {
            return None;
        }
        if available(u32::from(CF_HDROP.0)) {
            if let Some(f) = files() {
                return Some(Data::Files(f));
            }
        }
        if available(u32::from(CF_UNICODETEXT.0)) {
            if let Some(t) = text() {
                return Some(Data::Text(t));
            }
        }
        if available(u32::from(CF_DIB.0)) {
            return raw(u32::from(CF_DIB.0), 64 << 20).map(Data::Image);
        }
        None
    })();
    let _ = CloseClipboard();
    data
}

unsafe fn available(format: u32) -> bool {
    format != 0 && IsClipboardFormatAvailable(format).is_ok()
}

/// Contenu marqué « à ne pas garder » par l'app qui l'a copié (gestionnaire de mots de passe, par exemple).
unsafe fn private() -> bool {
    let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
    let ignore = RegisterClipboardFormatW(w!("Clipboard Viewer Ignore"));
    if available(exclude) || available(ignore) {
        return true;
    }
    let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
    available(history) && raw(history, 64).is_some_and(|b| b.get(..4) == Some(&[0, 0, 0, 0]))
}

unsafe fn raw(format: u32, max: usize) -> Option<Vec<u8>> {
    let handle = GetClipboardData(format).ok()?;
    let mem = HGLOBAL(handle.0);
    let size = GlobalSize(mem);
    if size == 0 || size > max {
        return None;
    }
    let ptr = GlobalLock(mem) as *const u8;
    if ptr.is_null() {
        return None;
    }
    let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
    let _ = GlobalUnlock(mem);
    Some(bytes)
}

fn utf16(bytes: &[u8]) -> impl Iterator<Item = u16> + '_ {
    bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]))
}

unsafe fn text() -> Option<String> {
    let bytes = raw(u32::from(CF_UNICODETEXT.0), MAX_TEXT_BYTES)?;
    let units: Vec<u16> = utf16(&bytes).take_while(|&u| u != 0).collect();
    let text = String::from_utf16_lossy(&units);
    (!text.trim().is_empty()).then_some(text)
}

/// CF_HDROP : structure DROPFILES (20 octets) suivie des chemins, séparés par des zéros.
unsafe fn files() -> Option<Vec<String>> {
    let bytes = raw(u32::from(CF_HDROP.0), 1 << 20)?;
    let start = u32::from_le_bytes(bytes.get(0..4)?.try_into().ok()?) as usize;
    let wide = i32::from_le_bytes(bytes.get(16..20)?.try_into().ok()?) != 0;
    if !wide {
        return None;
    }
    let units: Vec<u16> = utf16(bytes.get(start..)?).collect();
    let files: Vec<String> =
        units.split(|&u| u == 0).take_while(|s| !s.is_empty()).map(String::from_utf16_lossy).collect();
    (!files.is_empty()).then_some(files)
}

/// Miniature PNG d'une image CF_DIB 24 ou 32 bits (les autres formats sont ignorés).
fn thumbnail(dib: &[u8]) -> Option<(usize, usize, String)> {
    let u32_at = |o: usize| dib.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let header = u32_at(0)? as usize;
    let width = u32_at(4)? as i32;
    let height = u32_at(8)? as i32;
    let bpp = u16::from_le_bytes([*dib.get(14)?, *dib.get(15)?]) as usize;
    let compression = u32_at(16)?;
    let palette = u32_at(32)? as usize;
    if width <= 0 || height == 0 || !(bpp == 24 || bpp == 32) || !(compression == 0 || compression == 3) {
        return None;
    }
    let (w, h, top_down) = (width as usize, height.unsigned_abs() as usize, height < 0);
    // BI_BITFIELDS avec l'en-tête de 40 octets : les trois masques suivent l'en-tête.
    let masks = if compression == 3 && header == 40 { 12 } else { 0 };
    let offset = header + masks + palette * 4;
    let stride = (w * bpp).div_ceil(32) * 4;
    if dib.len() < offset + stride * h {
        return None;
    }
    let scale = (w as f64 / THUMB_W as f64).max(h as f64 / THUMB_H as f64).max(1.0);
    let tw = ((w as f64 / scale).round() as usize).max(1);
    let th = ((h as f64 / scale).round() as usize).max(1);
    let step = bpp / 8;
    let mut px = Vec::with_capacity(tw * th * 3);
    for ty in 0..th {
        let (y0, y1) = (ty * h / th, ((ty + 1) * h / th).max(ty * h / th + 1));
        for tx in 0..tw {
            let (x0, x1) = (tx * w / tw, ((tx + 1) * w / tw).max(tx * w / tw + 1));
            // Moyenne sur une grille de 4 × 4 points au plus dans le bloc source.
            let (sy, sx) = (((y1 - y0) / 4).max(1), ((x1 - x0) / 4).max(1));
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            for y in (y0..y1).step_by(sy) {
                let row = offset + (if top_down { y } else { h - 1 - y }) * stride;
                for x in (x0..x1).step_by(sx) {
                    let p = row + x * step;
                    b += u32::from(dib[p]);
                    g += u32::from(dib[p + 1]);
                    r += u32::from(dib[p + 2]);
                    n += 1;
                }
            }
            px.extend_from_slice(&[(r / n) as u8, (g / n) as u8, (b / n) as u8]);
        }
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, tw as u32, th as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header().ok()?;
        wr.write_image_data(&px).ok()?;
    }
    Some((w, h, format!("data:image/png;base64,{}", STANDARD.encode(out))))
}

// ------------------------------------------------------------------ écriture

/// Remplace le contenu du presse-papiers par `bytes` au format `format`.
pub fn set(format: u32, bytes: &[u8]) -> Result<(), String> {
    // Sans propriétaire, EmptyClipboard rend le presse-papiers orphelin et SetClipboardData échoue.
    let owner = Some(appbar::hwnd()).filter(|h| !h.is_invalid());
    unsafe {
        open(owner).map_err(|e| e.message())?;
        let result = (|| {
            EmptyClipboard()?;
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))?;
            let dst = GlobalLock(mem) as *mut u8;
            if dst.is_null() {
                let err = Error::from_thread();
                let _ = GlobalFree(Some(mem));
                return Err(err);
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            let _ = GlobalUnlock(mem);
            // En cas de succès, la mémoire appartient désormais au système.
            if let Err(e) = SetClipboardData(format, Some(HANDLE(mem.0))) {
                let _ = GlobalFree(Some(mem));
                return Err(e);
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        result.map_err(|e| e.message())
    }
}

pub fn set_text(text: &str) -> Result<(), String> {
    let bytes: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    set(u32::from(CF_UNICODETEXT.0), &bytes)
}

fn put(data: &Data) -> Result<(), String> {
    match data {
        Data::Text(t) => set_text(t),
        Data::Image(dib) => set(u32::from(CF_DIB.0), dib),
        Data::Files(files) => {
            // DROPFILES : début des chemins à 20 octets, chemins en UTF-16.
            let mut bytes = Vec::with_capacity(20 + files.iter().map(|f| f.len() * 2 + 2).sum::<usize>() + 2);
            bytes.extend_from_slice(&20u32.to_le_bytes());
            bytes.extend_from_slice(&[0; 12]);
            bytes.extend_from_slice(&1i32.to_le_bytes());
            for f in files {
                bytes.extend(f.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
            }
            bytes.extend_from_slice(&[0, 0]);
            set(u32::from(CF_HDROP.0), &bytes)
        }
    }
}

// ---------------------------------------------------------------- commandes

/// Remet un élément de l'historique dans le presse-papiers (il remonte alors en tête).
#[tauri::command]
pub async fn clip_copy(id: u64) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        // Copie hors du verrou : la notification de la copie repasse par `capture`, qui le prend.
        let data = ENTRIES.lock().unwrap().iter().find(|e| e.item.id == id).map(|e| e.data.clone());
        put(&data.ok_or("Élément introuvable")?)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn clip_delete(id: u64) {
    let mut entries = ENTRIES.lock().unwrap();
    entries.retain(|e| e.item.id != id);
    send(&entries);
}

/// Vide l'historique, sauf l'élément en tête : il est toujours dans le presse-papiers.
#[tauri::command]
pub fn clip_clear() {
    let mut entries = ENTRIES.lock().unwrap();
    entries.truncate(1);
    send(&entries);
}

/// Ajoute un texte tapé à la main : il est copié, et l'écoute l'ajoute à l'historique.
#[tauri::command]
pub async fn clip_add(text: String) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("Texte vide".into());
    }
    tauri::async_runtime::spawn_blocking(move || set_text(&text)).await.map_err(|e| e.to_string())?
}
