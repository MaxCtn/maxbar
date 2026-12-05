//! Petits utilitaires Win32 : chaînes larges, lancement, touches, version info, autostart.

use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HWND, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, OpenProcess, SetPriorityClass, WaitForSingleObject, HIGH_PRIORITY_CLASS,
    NORMAL_PRIORITY_CLASS, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, SW_SHOWNORMAL};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("maxbar");

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Une seule instance : le mutex reste ouvert et possédé toute la vie du process. `wait` : délai laissé à
/// une instance précédente pour se fermer (relance par le chien de garde). Une instance morte sans le
/// rendre le laisse « abandonné », ce qui compte comme libre.
pub fn single_instance(wait: Duration) -> bool {
    unsafe {
        let Ok(mutex) = CreateMutexW(None, false, w!("Local\\maxbar-single-instance")) else { return true };
        let r = WaitForSingleObject(mutex, wait.as_millis().min(u32::MAX as u128) as u32);
        r == WAIT_OBJECT_0 || r == WAIT_ABANDONED
    }
}

/// Ouvre un exe, un raccourci, un dossier ou une URL via le shell.
pub fn open(target: &str) {
    let t = wide(target);
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(t.as_ptr()), None, None, SW_SHOWNORMAL);
    }
}

/// Appuie puis relâche une combinaison (ex. Win, Win+N).
pub fn press(keys: &[VIRTUAL_KEY]) {
    let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                ..Default::default()
            },
        },
    };
    let mut inputs: Vec<INPUT> = keys.iter().map(|&k| key(k, false)).collect();
    inputs.extend(keys.iter().rev().map(|&k| key(k, true)));
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// "FileDescription" d'un exe (ex. "Google Chrome"), sinon None.
pub fn file_description(path: &str) -> Option<String> {
    let p = wide(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(p.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(p.as_ptr()), None, size, data.as_mut_ptr() as *mut c_void).ok()?;

        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if !VerQueryValueW(data.as_ptr() as *const c_void, w!("\\VarFileInfo\\Translation"), &mut ptr, &mut len)
            .as_bool()
            || len < 4
        {
            return None;
        }
        let pair = *(ptr as *const [u16; 2]);
        let sub = wide(&format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", pair[0], pair[1]));
        if !VerQueryValueW(data.as_ptr() as *const c_void, PCWSTR(sub.as_ptr()), &mut ptr, &mut len).as_bool()
            || len == 0
        {
            return None;
        }
        let text = std::slice::from_raw_parts(ptr as *const u16, len as usize);
        // Certaines apps déclarent une longueur fausse : on coupe au premier NUL.
        let text = &text[..text.iter().position(|&c| c == 0).unwrap_or(text.len())];
        let s = String::from_utf16_lossy(text).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Identifiant d'une app empaquetée (Store, MSIX) : stable d'une mise à jour à l'autre, contrairement
/// au chemin de son exe sous WindowsApps. None pour une app de bureau classique.
pub fn aumid(pid: u32) -> Option<String> {
    unsafe {
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let rc = GetApplicationUserModelId(proc, &mut len, Some(PWSTR(buf.as_mut_ptr())));
        let _ = CloseHandle(proc);
        if rc != ERROR_SUCCESS || len < 2 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize - 1]))
    }
}

/// Priorité haute le temps du démarrage (ouverture de session : tout le monde se bat pour le disque
/// et le processeur), puis retour à la normale.
pub fn boost_startup() {
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
    }
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(30));
        unsafe {
            let _ = SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS);
        }
    });
}

// ------------------------------------------------------------------ autostart
//
// Windows lance les programmes de la clé « Run » avec un gros retard après l'ouverture de session
// (plus d'une minute mesurée). Une tâche planifiée « à l'ouverture de session » part tout de suite.

const TASK_NAME: &str = "maxbar";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// La tâche planifiée existe (vérifié en arrière-plan au démarrage : lancer schtasks prend ~50 ms).
static TASK: AtomicBool = AtomicBool::new(false);

fn schtasks(args: &[&str]) -> bool {
    Command::new("schtasks.exe").args(args).creation_flags(CREATE_NO_WINDOW).status().is_ok_and(|s| s.success())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn create_task() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let user = xml_escape(&format!("{}\\{}", env("USERDOMAIN"), env("USERNAME")));
    let dir = exe.parent().map(|d| d.display().to_string()).unwrap_or_default();
    // Priorité 4 = normale (7 par défaut : processeur ET disque en priorité basse).
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Lance maxbar dès l'ouverture de session.</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
    <Enabled>true</Enabled>
  </Settings>
  <Actions Context="Author"><Exec><Command>{}</Command><WorkingDirectory>{}</WorkingDirectory></Exec></Actions>
</Task>
"#,
        xml_escape(&exe.display().to_string()),
        xml_escape(&dir),
    );
    let file = std::env::temp_dir().join("maxbar-task.xml");
    // schtasks attend de l'UTF-16 avec BOM.
    let bytes: Vec<u8> = std::iter::once(0xFEFFu16).chain(xml.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    if std::fs::write(&file, bytes).is_err() {
        return false;
    }
    let ok = schtasks(&["/create", "/tn", TASK_NAME, "/xml", &file.to_string_lossy(), "/f"]);
    let _ = std::fs::remove_file(&file);
    ok
}

fn run_key_set() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, None, None, None).is_ok() }
}

fn clear_run_key() {
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
    }
}

/// Au démarrage, hors du fil principal : lit l'état de la tâche et remplace l'ancienne entrée « Run ».
/// `done` est appelé quand l'état est connu (pour cocher le menu).
pub fn init_autostart(done: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        let mut task = schtasks(&["/query", "/tn", TASK_NAME]);
        if run_key_set() && create_task() {
            clear_run_key();
            task = true;
        }
        TASK.store(task, Relaxed);
        done();
    });
}

pub fn autostart_enabled() -> bool {
    TASK.load(Relaxed) || run_key_set()
}

pub fn set_autostart(on: bool) {
    if !on {
        schtasks(&["/delete", "/tn", TASK_NAME, "/f"]);
        TASK.store(false, Relaxed);
        clear_run_key();
        return;
    }
    if create_task() {
        TASK.store(true, Relaxed);
        clear_run_key();
        return;
    }
    // Planificateur indisponible : on retombe sur la clé « Run ».
    unsafe {
        let Ok(exe) = std::env::current_exe() else { return };
        let v = wide(&format!("\"{}\"", exe.display()));
        let _ = RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_VALUE,
            REG_SZ.0,
            Some(v.as_ptr() as *const c_void),
            (v.len() * 2) as u32,
        );
    }
}
