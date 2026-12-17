//! Aperçus des fenêtres au survol du dock : miniatures en direct du compositeur (DWM), dessinées sur la
//! fenêtre de la barre aux emplacements que l'interface leur réserve (comme la barre des tâches).

use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{FALSE, HWND, RECT, TRUE};
use windows::Win32::Graphics::Dwm::{
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_SOURCECLIENTAREAONLY,
    DWM_TNP_VISIBLE,
};

use crate::appbar;

/// Emplacement d'un aperçu, en pixels CSS de la page de la barre.
#[derive(Deserialize)]
pub struct Slot {
    hwnd: isize,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// Aperçu posé : taille réelle (pixels CSS) une fois la fenêtre ajustée à son emplacement, ou `ok: false`
/// quand le compositeur n'a rien à montrer (l'interface affiche alors l'icône de l'app).
#[derive(Serialize)]
pub struct Shown {
    hwnd: isize,
    ok: bool,
    w: f64,
    h: f64,
}

/// (barre, fenêtre source, miniature).
static THUMBS: Mutex<Vec<(String, isize, isize)>> = Mutex::new(Vec::new());

pub fn show(label: &str, slots: Vec<Slot>) -> Vec<Shown> {
    let Some((dest, scale)) = appbar::bar_window(label) else { return Vec::new() };
    let mut thumbs = THUMBS.lock().unwrap();
    // Fenêtres qui ne sont plus survolées : leur miniature est rendue.
    thumbs.retain(|(l, src, id)| {
        let keep = l != label || slots.iter().any(|s| s.hwnd == *src);
        if !keep {
            unsafe {
                let _ = DwmUnregisterThumbnail(*id);
            }
        }
        keep
    });
    let px = |v: f64| (v * scale).round() as i32;
    let mut out = Vec::new();
    for s in slots {
        let existing = thumbs.iter().find(|(l, src, _)| l == label && *src == s.hwnd).map(|t| t.2);
        let id = match existing {
            Some(id) => id,
            None => match unsafe { DwmRegisterThumbnail(dest, HWND(s.hwnd as *mut _)) } {
                Ok(id) => {
                    thumbs.push((label.to_string(), s.hwnd, id));
                    id
                }
                Err(_) => {
                    out.push(Shown { hwnd: s.hwnd, ok: false, w: 0.0, h: 0.0 });
                    continue;
                }
            },
        };
        let size = unsafe { DwmQueryThumbnailSourceSize(id) }.unwrap_or_default();
        // Fenêtre réduite sans image gardée par le compositeur : une simple barre de titre.
        if size.cx < 40 || size.cy < 40 {
            hide_one(&mut thumbs, label, s.hwnd);
            out.push(Shown { hwnd: s.hwnd, ok: false, w: 0.0, h: 0.0 });
            continue;
        }
        // Ajustée à l'emplacement sans déformation, centrée, jamais agrandie.
        let (bw, bh) = (px(s.w) as f64, px(s.h) as f64);
        let k = (bw / size.cx as f64).min(bh / size.cy as f64).min(1.0);
        let (w, h) = ((size.cx as f64 * k).round() as i32, (size.cy as f64 * k).round() as i32);
        let left = px(s.x) + ((bw as i32 - w) / 2);
        let top = px(s.y) + ((bh as i32 - h) / 2);
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: RECT { left, top, right: left + w, bottom: top + h },
            opacity: 255,
            fVisible: TRUE,
            fSourceClientAreaOnly: FALSE,
            ..Default::default()
        };
        let ok = unsafe { DwmUpdateThumbnailProperties(id, &props) }.is_ok();
        out.push(Shown { hwnd: s.hwnd, ok, w: w as f64 / scale, h: h as f64 / scale });
    }
    out
}

fn hide_one(thumbs: &mut Vec<(String, isize, isize)>, label: &str, hwnd: isize) {
    thumbs.retain(|(l, src, id)| {
        let drop = l == label && *src == hwnd;
        if drop {
            unsafe {
                let _ = DwmUnregisterThumbnail(*id);
            }
        }
        !drop
    });
}

/// Retire tous les aperçus de la barre `label`.
pub fn hide(label: &str) {
    THUMBS.lock().unwrap().retain(|(l, _, id)| {
        if l == label {
            unsafe {
                let _ = DwmUnregisterThumbnail(*id);
            }
        }
        l != label
    });
}
