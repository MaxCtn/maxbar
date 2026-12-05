//! Épingles de l'ancienne barre des tâches Windows.
//!
//! Le dossier « User Pinned\TaskBar » ne contient que les raccourcis des apps de bureau. La liste
//! complète et ordonnée (apps du Store comprises : Terminal, Claude, Outlook...) est dans le registre,
//! valeur `Taskband\Favorites` : une suite d'entrées [1 octet][taille u32][liste d'identifiants shell].

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IShellItem, SHCreateItemFromIDList, SIGDN, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_PARENTRELATIVEPARSING,
};

use crate::{icons, tasks};

const TASKBAND: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Taskband");
/// Préfixe d'une épingle d'app empaquetée : `shell:AppsFolder\<AUMID>`.
pub const APPS: &str = "shell:AppsFolder\\";

/// Épingles de la barre Windows, dans leur ordre : raccourcis .lnk ou `shell:AppsFolder\<AUMID>`.
pub fn windows() -> Vec<String> {
    let pins = taskband();
    if pins.is_empty() {
        folder()
    } else {
        pins
    }
}

/// Épingles Windows d'abord, puis celles de `existing` qui n'y sont pas déjà (sous une autre forme).
pub fn merge(existing: &[String]) -> Vec<String> {
    let mut pins = windows();
    if pins.is_empty() {
        return existing.to_vec();
    }
    let targets: Vec<String> = pins.iter().filter_map(|p| tasks::link_target(p)).map(|t| t.to_lowercase()).collect();
    for old in existing {
        // Exe d'une app du Store (chemin qui change à chaque mise à jour) -> son identifiant stable.
        let pin = packaged(old).unwrap_or_else(|| old.clone());
        let lower = pin.to_lowercase();
        let known = pins.iter().any(|p| p.eq_ignore_ascii_case(&pin))
            // Exe déjà couvert par un raccourci (steamwebhelper.exe sous le dossier de Steam.lnk).
            || (lower.ends_with(".exe")
                && targets.iter().any(|t| *t == lower || tasks::pin_dir(t).is_some_and(|d| lower.starts_with(&d))));
        if !known {
            pins.push(pin);
        }
    }
    pins
}

fn taskband() -> Vec<String> {
    let Some(data) = favorites() else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    let mut at = 0;
    while at + 5 <= data.len() && data[at] != 0xFF {
        let size = u32::from_le_bytes([data[at + 1], data[at + 2], data[at + 3], data[at + 4]]) as usize;
        let Some(idl) = data.get(at + 5..at + 5 + size) else { break };
        if let Some(pin) = resolve(idl) {
            if !out.iter().any(|p| p.eq_ignore_ascii_case(&pin)) {
                out.push(pin);
            }
        }
        at += 5 + size;
    }
    out
}

fn favorites() -> Option<Vec<u8>> {
    unsafe {
        let mut size = 0u32;
        let value = w!("Favorites");
        RegGetValueW(HKEY_CURRENT_USER, TASKBAND, value, RRF_RT_REG_BINARY, None, None, Some(&mut size)).ok().ok()?;
        let mut data = vec![0u8; size as usize];
        let ptr = data.as_mut_ptr() as *mut c_void;
        RegGetValueW(HKEY_CURRENT_USER, TASKBAND, value, RRF_RT_REG_BINARY, None, Some(ptr), Some(&mut size))
            .ok()
            .ok()?;
        data.truncate(size as usize);
        Some(data)
    }
}

fn resolve(idl: &[u8]) -> Option<String> {
    // Copie terminée par des zéros : la liste du registre n'est pas forcément bien close.
    let mut buf = idl.to_vec();
    buf.extend([0u8; 4]);
    unsafe {
        let item: IShellItem = SHCreateItemFromIDList(buf.as_ptr() as *const ITEMIDLIST).ok()?;
        let path = name(&item, SIGDN_DESKTOPABSOLUTEPARSING)?;
        let b = path.as_bytes();
        if b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return Path::new(&path).exists().then_some(path);
        }
        // Élément virtuel (app empaquetée) : son nom relatif au dossier Applications est son AUMID.
        let uri = format!("{APPS}{}", name(&item, SIGDN_PARENTRELATIVEPARSING)?);
        icons::shell_item(&uri).map(|_| uri)
    }
}

unsafe fn name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    let p = item.GetDisplayName(kind).ok()?;
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as *const c_void));
    s.filter(|s| !s.is_empty())
}

/// `...\WindowsApps\Nom_Version_Arch__Editeur\app.exe` -> `shell:AppsFolder\Nom_Editeur!App`,
/// l'identifiant exact étant lu dans l'index du lanceur.
fn packaged(path: &str) -> Option<String> {
    let lower = path.to_lowercase();
    let rest = &path[lower.find("\\windowsapps\\")? + 13..];
    let folder = rest.split('\\').next()?;
    let (name, publisher) = (folder.split('_').next()?, folder.rsplit('_').next()?);
    let family = format!("{name}_{publisher}!").to_lowercase();
    let cache = std::fs::read_to_string(crate::config::path().with_file_name("apps.json")).ok()?;
    let cache: serde_json::Value = serde_json::from_str(cache.trim_start_matches('\u{feff}')).ok()?;
    cache.get("apps")?.as_array()?.iter().find_map(|a| {
        let id = a.get("id")?.as_str()?;
        id.to_lowercase().starts_with(&family).then(|| format!("{APPS}{id}"))
    })
}

/// Repli : les seuls raccourcis du dossier des épingles, l'Explorateur en premier.
fn folder() -> Vec<String> {
    let dir = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
    let mut pins: Vec<String> = std::fs::read_dir(dir)
        .map(|it| {
            it.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")))
                .map(|p| p.to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    // Trier sur le nom du raccourci, pas sur le chemin (qui contient « Internet Explorer »).
    pins.sort_by_key(|p| {
        let name = Path::new(p).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        (!name.contains("explor"), name)
    });
    pins
}
