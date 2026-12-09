use std::ffi::c_void;
use std::mem::{size_of, zeroed};

use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_EXSTYLE, GWL_STYLE, HWND_TOP,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SWP_SHOWWINDOW, SW_RESTORE,
    WS_BORDER, WS_CAPTION, WS_DLGFRAME, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_STATICEDGE,
    WS_EX_TOOLWINDOW, WS_EX_WINDOWEDGE, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
    WS_THICKFRAME, WS_VISIBLE,
};

use crate::display::monitor_for_window;

/// Máximo de caracteres mostrados por título (los más largos se recortan, no se descartan).
const MAX_TITLE_CHARS: usize = 120;

/// Representa una ventana de aplicación visible candidata a ajuste sin bordes.
#[derive(Debug, Clone)]
pub struct CandidateWindow {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
}

/// Estado original de una ventana antes de quitarle los bordes, para poder restaurarla.
#[derive(Debug, Clone, Copy)]
pub struct BorderlessBackup {
    pub hwnd: isize,
    pub pid: u32,
    style: isize,
    ex_style: isize,
    rect: (i32, i32, i32, i32),
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    pid
}

/// Ventanas ocultas por DWM (aplicaciones suspendidas u otros escritorios virtuales).
fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            &mut cloaked as *mut u32 as *mut c_void,
            size_of::<u32>() as u32,
        ) == 0
            && cloaked != 0
    }
}

/// Recorta un título largo conservando caracteres completos.
fn shorten_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.chars().count() > MAX_TITLE_CHARS {
        let mut s: String = trimmed.chars().take(MAX_TITLE_CHARS - 1).collect();
        s.push('…');
        s
    } else {
        trimmed.to_string()
    }
}

fn read_window_title(hwnd: HWND) -> Option<String> {
    unsafe {
        if IsWindowVisible(hwnd) == 0 || is_cloaked(hwnd) {
            return None;
        }
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex_style & WS_EX_TOOLWINDOW != 0 {
            return None;
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return None;
        }
        let len = len.min(1024);
        let mut buf = vec![0u16; (len + 1) as usize];
        let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), len + 1);
        if copied <= 0 {
            return None;
        }
        let title = shorten_title(&String::from_utf16_lossy(&buf[..copied as usize]));
        if title.is_empty() || is_system_window_title(&title) {
            return None;
        }
        Some(title)
    }
}

/// Excluye ventanas internas del sistema que nunca deben modificarse.
fn is_system_window_title(title: &str) -> bool {
    let lower = title.to_lowercase();
    lower == "program manager"
        || lower == "settings"
        || lower == "configuración"
        || lower == "windows input experience"
        || lower == "experiencia de entrada de windows"
        || lower == "microsoft text input application"
}

/// Construye un candidato si la ventana es apta y no pertenece a este proceso.
fn candidate_from(hwnd: HWND) -> Option<CandidateWindow> {
    let pid = window_pid(hwnd);
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    let title = read_window_title(hwnd)?;
    Some(CandidateWindow {
        hwnd: hwnd as isize,
        pid,
        title,
    })
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if let Some(candidate) = candidate_from(hwnd) {
        let list = &mut *(lparam as *mut Vec<CandidateWindow>);
        list.push(candidate);
    }
    1
}

/// Enumera todas las ventanas visibles ordenadas alfabéticamente.
pub fn scan_candidate_windows() -> Vec<CandidateWindow> {
    let mut list: Vec<CandidateWindow> = Vec::new();
    unsafe {
        let ptr = &mut list as *mut Vec<CandidateWindow> as LPARAM;
        EnumWindows(Some(enum_windows_proc), ptr);
    }
    list.sort_by_cached_key(|w| w.title.to_lowercase());
    list
}

/// Devuelve únicamente la ventana actualmente en primer plano (si no es AspectShift ni del sistema).
pub fn find_foreground_window() -> Option<CandidateWindow> {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_null() {
        return None;
    }
    candidate_from(fg)
}

/// Comprueba que el handle siga vivo y pertenezca al mismo proceso (Windows reutiliza handles).
fn validate_window(hwnd: HWND, expected_pid: u32, title_hint: &str) -> Result<(), String> {
    unsafe {
        if IsWindow(hwnd) == 0 || window_pid(hwnd) != expected_pid {
            return Err(format!(
                "La ventana '{}' ya no existe. Pulsa Actualizar para recargar la lista.",
                title_hint
            ));
        }
        if IsWindowVisible(hwnd) == 0 {
            return Err(format!("La ventana '{}' ya no está visible.", title_hint));
        }
    }
    Ok(())
}

/// Quita los bordes y barra de título de la ventana indicada y la ajusta al monitor donde se encuentra.
/// Devuelve un respaldo del estado previo para poder deshacer el cambio.
pub fn apply_borderless_window(
    target: &CandidateWindow,
) -> Result<(String, BorderlessBackup), String> {
    let hwnd = target.hwnd as HWND;
    validate_window(hwnd, target.pid, &target.title)?;

    unsafe {
        if IsIconic(hwnd) != 0 || IsZoomed(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }

        let mut rect: RECT = zeroed();
        GetWindowRect(hwnd, &mut rect);
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let backup = BorderlessBackup {
            hwnd: target.hwnd,
            pid: target.pid,
            style,
            ex_style,
            rect: (rect.left, rect.top, rect.right, rect.bottom),
        };

        // Monitor real y actualizado donde está la ventana (no se mueve a otra pantalla)
        let mon = monitor_for_window(target.hwnd)
            .ok_or_else(|| "No se pudo detectar el monitor de la ventana.".to_string())?;

        let strip_mask = WS_CAPTION
            | WS_THICKFRAME
            | WS_MINIMIZEBOX
            | WS_MAXIMIZEBOX
            | WS_SYSMENU
            | WS_DLGFRAME
            | WS_BORDER;
        let new_style = (((style as u32) & !strip_mask) | WS_POPUP | WS_VISIBLE) as isize;
        SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);

        let ex_strip =
            WS_EX_DLGMODALFRAME | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE | WS_EX_WINDOWEDGE;
        let new_ex_style = ((ex_style as u32) & !ex_strip) as isize;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex_style);

        let ok = SetWindowPos(
            hwnd,
            HWND_TOP,
            mon.x,
            mon.y,
            mon.width as i32,
            mon.height as i32,
            SWP_FRAMECHANGED | SWP_SHOWWINDOW | SWP_NOZORDER | SWP_NOOWNERZORDER,
        );

        if ok == 0 {
            // Deja la ventana como estaba si el sistema rechazó el cambio (p. ej. proceso elevado)
            SetWindowLongPtrW(hwnd, GWL_STYLE, style);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style);
            return Err(format!(
                "No se pudo ajustar '{}'. Si corre como Administrador, abre AspectShift también como Administrador.",
                target.title
            ));
        }

        Ok((
            format!(
                "Sin bordes: '{}' ({}×{})",
                target.title, mon.width, mon.height
            ),
            backup,
        ))
    }
}

/// Devuelve a la ventana sus bordes, estilos y posición originales.
pub fn restore_window_borders(backup: &BorderlessBackup, title_hint: &str) -> Result<String, String> {
    let hwnd = backup.hwnd as HWND;
    validate_window(hwnd, backup.pid, title_hint)?;
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_STYLE, backup.style);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, backup.ex_style);
        let (l, t, r, b) = backup.rect;
        let ok = SetWindowPos(
            hwnd,
            HWND_TOP,
            l,
            t,
            (r - l).max(1),
            (b - t).max(1),
            SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE,
        );
        if ok == 0 {
            return Err(format!("No se pudieron restaurar los bordes de '{}'.", title_hint));
        }
    }
    Ok(format!("Bordes restaurados: '{}'", title_hint))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_titles_are_ignored_but_user_titles_are_not() {
        assert!(is_system_window_title("Program Manager"));
        assert!(is_system_window_title("Configuración"));
        assert!(!is_system_window_title("aspectshift - Editor"));
        assert!(!is_system_window_title("Documento sin título"));
    }

    #[test]
    fn long_titles_are_shortened_on_char_boundaries() {
        let long = "ñ".repeat(300);
        let short = shorten_title(&long);
        assert_eq!(short.chars().count(), MAX_TITLE_CHARS);
        assert!(short.ends_with('…'));
        assert_eq!(shorten_title("  Hola  "), "Hola");
    }

    #[test]
    fn own_process_windows_are_never_candidates() {
        assert!(scan_candidate_windows()
            .iter()
            .all(|w| w.pid != std::process::id()));
    }
}
