use std::collections::{BTreeSet, HashSet};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_PREFERRED_MODE,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_ROTATION, DISPLAYCONFIG_ROTATION_ROTATE270,
    DISPLAYCONFIG_ROTATION_ROTATE90, DISPLAYCONFIG_TARGET_PREFERRED_MODE,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE,
    DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
    DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SCALING_ASPECTRATIOCENTEREDMAX,
    DISPLAYCONFIG_SCALING_IDENTITY, DISPLAYCONFIG_SCALING_STRETCHED,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_VIDEO_SIGNAL_INFO, QDC_ONLY_ACTIVE_PATHS,
    QDC_VIRTUAL_MODE_AWARE, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
    SDC_VIRTUAL_MODE_AWARE,
};
use windows_sys::Win32::Foundation::RECTL;
use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsExW, GetMonitorInfoW,
    MonitorFromWindow, CDS_FULLSCREEN, HMONITOR, MONITORINFO, MONITORINFOEXW,
    MONITOR_DEFAULTTONEAREST,
    DEVMODEW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_PRIMARY_DEVICE,
    DISP_CHANGE_BADDUALVIEW, DISP_CHANGE_BADFLAGS, DISP_CHANGE_BADMODE, DISP_CHANGE_BADPARAM,
    DISP_CHANGE_FAILED, DISP_CHANGE_NOTUPDATED, DISP_CHANGE_RESTART, DISP_CHANGE_SUCCESSFUL,
    DM_DISPLAYFIXEDOUTPUT, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION,
    ENUM_CURRENT_SETTINGS, ENUM_REGISTRY_SETTINGS,
};

use crate::config::DisplayApplyMode;

const DMDFO_DEFAULT: u32 = 0;
const DMDFO_STRETCH: u32 = 1;

/// Modo de pantalla activo o nativo de un monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
    pub bpp: u32,
    pub pos_x: i32,
    pub pos_y: i32,
}

impl Default for DisplayMode {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            hz: 60,
            bpp: 32,
            pos_x: 0,
            pos_y: 0,
        }
    }
}

/// Información recopilada de cada monitor conectado y activo.
#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub device_name: String,
    pub friendly_name: String,
    pub is_primary: bool,
    pub current_mode: DisplayMode,
    pub native_mode: DisplayMode,
    pub supported_resolutions: HashSet<(u32, u32)>,
    pub all_supported_hz: Vec<u32>,
}

impl MonitorInfo {
    pub fn display_label(&self, index: usize) -> String {
        let primary_tag = if self.is_primary { " [Principal]" } else { "" };
        format!("Pantalla {}{}", index + 1, primary_tag)
    }
}

/// Rectángulo físico en vivo de un monitor (coordenadas del escritorio virtual).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorRect {
    pub device_name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

unsafe fn monitor_rect_from_handle(hmon: HMONITOR) -> Option<MonitorRect> {
    if hmon.is_null() {
        return None;
    }
    let mut info: MONITORINFOEXW = zeroed();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(hmon, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) == 0 {
        return None;
    }
    let rc = info.monitorInfo.rcMonitor;
    Some(MonitorRect {
        device_name: from_wide_slice(&info.szDevice),
        x: rc.left,
        y: rc.top,
        width: (rc.right - rc.left).max(0) as u32,
        height: (rc.bottom - rc.top).max(0) as u32,
    })
}

/// Devuelve el monitor (posición y tamaño actuales) donde se encuentra la ventana indicada.
pub fn monitor_for_window(hwnd: isize) -> Option<MonitorRect> {
    if hwnd == 0 {
        return None;
    }
    unsafe { monitor_rect_from_handle(MonitorFromWindow(hwnd as _, MONITOR_DEFAULTTONEAREST)) }
}

/// Resultado de un cambio de resolución exitoso.
#[derive(Debug, Clone)]
pub struct DisplayChangeResult {
    pub applied_mode: DisplayMode,
    pub message: String,
}

/// Error detallado al intentar aplicar una resolución en el controlador.
#[derive(Debug, Clone)]
pub struct DisplayError {
    pub not_registered: bool,
    pub message: String,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide_slice(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end]).trim().to_string()
}

fn query_mode_internal(device_name: &str, mode_num: u32) -> Option<(DisplayMode, DEVMODEW)> {
    let dev_wide = to_wide_null(device_name);
    unsafe {
        let mut dm: DEVMODEW = zeroed();
        dm.dmSize = size_of::<DEVMODEW>() as u16;
        let ok = EnumDisplaySettingsExW(dev_wide.as_ptr(), mode_num, &mut dm, 0);
        if ok == 0 || dm.dmPelsWidth == 0 || dm.dmPelsHeight == 0 {
            return None;
        }
        let pos = dm.Anonymous1.Anonymous2.dmPosition;
        let mode = DisplayMode {
            width: dm.dmPelsWidth,
            height: dm.dmPelsHeight,
            hz: normalize_reported_hz(dm.dmDisplayFrequency),
            bpp: dm.dmBitsPerPel.max(32),
            pos_x: pos.x,
            pos_y: pos.y,
        };
        Some((mode, dm))
    }
}

/// `0` y `1` significan "frecuencia predeterminada del hardware"; se muestran como 60 Hz.
fn normalize_reported_hz(hz: u32) -> u32 {
    if hz <= 1 {
        60
    } else {
        hz
    }
}

/// Ajusta un tamaño de panel (siempre horizontal) a la orientación actual del escritorio.
fn oriented_size(width: u32, height: u32, rotation: DISPLAYCONFIG_ROTATION) -> (u32, u32) {
    if rotation == DISPLAYCONFIG_ROTATION_ROTATE90 || rotation == DISPLAYCONFIG_ROTATION_ROTATE270 {
        (height, width)
    } else {
        (width, height)
    }
}

/// Decide la resolución nativa: el modo preferido del panel (EDID) manteniendo los Hz del usuario si existen.
fn resolve_native_mode(
    reg_mode: DisplayMode,
    preferred: Option<(u32, u32, u32)>,
    supports: impl Fn(u32, u32, u32) -> bool,
) -> DisplayMode {
    let Some((pw, ph, phz)) = preferred else {
        return reg_mode;
    };
    if pw == 0 || ph == 0 || (pw == reg_mode.width && ph == reg_mode.height) {
        return reg_mode;
    }
    let hz = if supports(pw, ph, reg_mode.hz) {
        reg_mode.hz
    } else {
        normalize_reported_hz(phz)
    };
    DisplayMode {
        width: pw,
        height: ph,
        hz,
        ..reg_mode
    }
}

/// Consulta en CCD el modo preferido del panel físico (ancho, alto, Hz) ya orientado.
unsafe fn query_preferred_mode(
    paths: &[DISPLAYCONFIG_PATH_INFO],
    device_name: &str,
) -> Option<(u32, u32, u32)> {
    let idx = find_path_for_device(paths, device_name)?;
    let path = &paths[idx];
    let mut pref: DISPLAYCONFIG_TARGET_PREFERRED_MODE = zeroed();
    pref.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_PREFERRED_MODE,
        size: size_of::<DISPLAYCONFIG_TARGET_PREFERRED_MODE>() as u32,
        adapterId: path.targetInfo.adapterId,
        id: path.targetInfo.id,
    };
    if DisplayConfigGetDeviceInfo(&mut pref.header) != 0 || pref.width == 0 || pref.height == 0 {
        return None;
    }
    let sync = pref.targetMode.targetVideoSignalInfo.vSyncFreq;
    let hz = if sync.Denominator > 0 {
        (sync.Numerator as f64 / sync.Denominator as f64).round() as u32
    } else {
        0
    };
    let (w, h) = oriented_size(pref.width, pref.height, path.targetInfo.rotation);
    Some((w, h, hz))
}

/// Consulta el modo actual del monitor indicado.
pub fn query_current_mode(device_name: &str) -> Option<DisplayMode> {
    query_mode_internal(device_name, ENUM_CURRENT_SETTINGS).map(|(m, _)| m)
}

fn query_registry_mode(device_name: &str) -> Option<DisplayMode> {
    query_mode_internal(device_name, ENUM_REGISTRY_SETTINGS).map(|(m, _)| m)
}

/// Enumera todos los monitores activos, sus modos y tasas de refresco soportadas.
pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let mut monitors = Vec::new();
    let mut dev_index = 0u32;

    unsafe {
        let ccd_paths = query_active_ccd_config(QDC_ONLY_ACTIVE_PATHS).map(|(paths, _)| paths);
        loop {
            let mut dd: DISPLAY_DEVICEW = zeroed();
            dd.cb = size_of::<DISPLAY_DEVICEW>() as u32;

            let res = EnumDisplayDevicesW(null(), dev_index, &mut dd, 0);
            if res == 0 {
                break;
            }
            dev_index += 1;

            if (dd.StateFlags & DISPLAY_DEVICE_ACTIVE) == 0 {
                continue;
            }

            let device_name = from_wide_slice(&dd.DeviceName);
            let adapter_name = from_wide_slice(&dd.DeviceString);
            let is_primary = (dd.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE) != 0;

            let mut mon_dd: DISPLAY_DEVICEW = zeroed();
            mon_dd.cb = size_of::<DISPLAY_DEVICEW>() as u32;
            let dev_wide = to_wide_null(&device_name);
            let friendly_name = if EnumDisplayDevicesW(dev_wide.as_ptr(), 0, &mut mon_dd, 0) != 0 {
                let mon_str = from_wide_slice(&mon_dd.DeviceString);
                if !mon_str.is_empty() && mon_str != "Generic PnP Monitor" {
                    format!("{} ({})", mon_str, adapter_name)
                } else if !adapter_name.is_empty() {
                    adapter_name.clone()
                } else {
                    device_name.trim_start_matches(r"\\.\").to_string()
                }
            } else if !adapter_name.is_empty() {
                adapter_name.clone()
            } else {
                device_name.trim_start_matches(r"\\.\").to_string()
            };

            let current_mode = query_current_mode(&device_name).unwrap_or_default();
            let reg_mode = query_registry_mode(&device_name).unwrap_or(current_mode);

            let mut supported_resolutions = HashSet::new();
            let mut supported_modes: HashSet<(u32, u32, u32)> = HashSet::new();
            let mut all_hz_set: BTreeSet<u32> = BTreeSet::new();

            let mut mode_idx = 0u32;
            loop {
                let mut dm: DEVMODEW = zeroed();
                dm.dmSize = size_of::<DEVMODEW>() as u16;
                if EnumDisplaySettingsExW(dev_wide.as_ptr(), mode_idx, &mut dm, 0) == 0 {
                    break;
                }
                mode_idx += 1;

                if dm.dmBitsPerPel < 24 || dm.dmPelsWidth < 640 || dm.dmPelsHeight < 480 {
                    continue;
                }

                let w = dm.dmPelsWidth;
                let h = dm.dmPelsHeight;
                let hz = dm.dmDisplayFrequency;

                supported_resolutions.insert((w, h));
                supported_modes.insert((w, h, normalize_reported_hz(hz)));
                if hz > 1 {
                    all_hz_set.insert(hz);
                }
            }

            let mut all_supported_hz: Vec<u32> = all_hz_set.into_iter().collect();
            all_supported_hz.sort_by(|a, b| b.cmp(a));
            if all_supported_hz.is_empty() {
                all_supported_hz.push(current_mode.hz);
            }

            // El modo preferido del panel evita confundir la nativa en monitores verticales, 4:3 o con súper resolución
            let preferred = ccd_paths
                .as_ref()
                .and_then(|paths| query_preferred_mode(paths, &device_name));
            let native_mode = resolve_native_mode(reg_mode, preferred, |w, h, hz| {
                supported_modes.contains(&(w, h, hz))
            });

            monitors.push(MonitorInfo {
                device_name,
                friendly_name,
                is_primary,
                current_mode,
                native_mode,
                supported_resolutions,
                all_supported_hz,
            });
        }
    }

    monitors.sort_by_key(|m| !m.is_primary);
    monitors
}

/// Calcula la región de destino dentro de `PathSourceSize` para escalado virtual estirado o centrado.
fn compute_virtual_region(
    src_w: u32,
    src_h: u32,
    path_w: i32,
    path_h: i32,
    force_stretch: bool,
) -> RECTL {
    if force_stretch || (src_w as i32 == path_w && src_h as i32 == path_h) {
        return RECTL {
            left: 0,
            top: 0,
            right: path_w,
            bottom: path_h,
        };
    }

    let safe_sw = src_w.max(1) as f64;
    let safe_sh = src_h.max(1) as f64;
    let safe_pw = path_w.max(1) as f64;
    let safe_ph = path_h.max(1) as f64;
    let scale = (safe_pw / safe_sw).min(safe_ph / safe_sh);

    let scaled_w = ((safe_sw * scale).round() as i32).clamp(1, path_w);
    let scaled_h = ((safe_sh * scale).round() as i32).clamp(1, path_h);
    let left = (path_w - scaled_w) / 2;
    let top = (path_h - scaled_h) / 2;

    RECTL {
        left,
        top,
        right: left + scaled_w,
        bottom: top + scaled_h,
    }
}

unsafe fn query_active_ccd_config(
    qdc_flags: u32,
) -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    let mut path_count = 0u32;
    let mut mode_count = 0u32;
    if GetDisplayConfigBufferSizes(qdc_flags, &mut path_count, &mut mode_count) != 0
        || path_count == 0
        || mode_count == 0
    {
        return None;
    }

    let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![zeroed(); path_count as usize];
    let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![zeroed(); mode_count as usize];
    if QueryDisplayConfig(
        qdc_flags,
        &mut path_count,
        paths.as_mut_ptr(),
        &mut mode_count,
        modes.as_mut_ptr(),
        null_mut(),
    ) != 0
    {
        return None;
    }
    paths.truncate(path_count as usize);
    modes.truncate(mode_count as usize);
    Some((paths, modes))
}

unsafe fn find_path_for_device(
    paths: &[DISPLAYCONFIG_PATH_INFO],
    device_name: &str,
) -> Option<usize> {
    for (i, p) in paths.iter().enumerate() {
        let mut src_name: DISPLAYCONFIG_SOURCE_DEVICE_NAME = zeroed();
        src_name.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: p.sourceInfo.adapterId,
            id: p.sourceInfo.id,
        };
        if DisplayConfigGetDeviceInfo(&mut src_name.header) == 0
            && from_wide_slice(&src_name.viewGdiDeviceName) == device_name
        {
            return Some(i);
        }
    }
    None
}

fn requested_hz_differs(tgt_info: &DISPLAYCONFIG_VIDEO_SIGNAL_INFO, target_hz: Option<u32>) -> bool {
    let Some(req_hz) = target_hz else {
        return false;
    };
    let cur_hz = if tgt_info.vSyncFreq.Denominator > 0 {
        (tgt_info.vSyncFreq.Numerator as f64 / tgt_info.vSyncFreq.Denominator as f64).round()
            as u32
    } else {
        0
    };
    req_hz > 1 && cur_hz > 1 && req_hz.abs_diff(cur_hz) > 1
}

fn verify_applied_ccd_result(
    device_name: &str,
    width: u32,
    height: u32,
    start: Instant,
) -> Option<DisplayChangeResult> {
    // Algunos controladores tardan unos milisegundos en reflejar el modo nuevo: se reintenta antes de
    // declarar fallo para no aplicar un segundo cambio (y un parpadeo extra) con otro motor.
    let mut verified = query_current_mode(device_name)?;
    for _ in 0..6 {
        if verified.width == width && verified.height == height {
            break;
        }
        thread::sleep(Duration::from_millis(25));
        verified = query_current_mode(device_name)?;
    }
    if verified.width != width || verified.height != height {
        return None;
    }
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    Some(DisplayChangeResult {
        applied_mode: verified,
        message: format!(
            "{} × {} @ {} Hz ({:.1} ms)",
            verified.width, verified.height, verified.hz, elapsed_ms
        ),
    })
}

/// Cambia la resolución mediante modo virtual CCD congelando la señal física y `PathSourceSize` para evitar parpadeos.
fn try_apply_resolution_ccd_virtual(
    device_name: &str,
    width: u32,
    height: u32,
    target_hz: Option<u32>,
    force_stretch_scaling: bool,
) -> Option<DisplayChangeResult> {
    let start = Instant::now();
    unsafe {
        let (mut paths, mut modes) =
            query_active_ccd_config(QDC_ONLY_ACTIVE_PATHS | QDC_VIRTUAL_MODE_AWARE)?;
        let path_idx = find_path_for_device(&paths, device_name)?;

        let src_raw = paths[path_idx].sourceInfo.Anonymous.modeInfoIdx;
        let tgt_raw = paths[path_idx].targetInfo.Anonymous.modeInfoIdx;
        let src_idx = ((src_raw >> 16) & 0xFFFF) as usize;
        let desk_idx = (tgt_raw & 0xFFFF) as usize;
        let tgt_idx = ((tgt_raw >> 16) & 0xFFFF) as usize;

        if src_idx >= modes.len()
            || tgt_idx >= modes.len()
            || desk_idx >= modes.len()
            || modes[src_idx].infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
            || modes[tgt_idx].infoType != DISPLAYCONFIG_MODE_INFO_TYPE_TARGET
            || modes[desk_idx].infoType != DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE
        {
            return None;
        }

        let tgt_info = modes[tgt_idx].Anonymous.targetMode.targetVideoSignalInfo;
        let active_w = tgt_info.activeSize.cx;
        let active_h = tgt_info.activeSize.cy;
        if width > active_w || height > active_h || requested_hz_differs(&tgt_info, target_hz) {
            return None;
        }

        let mut path_size = modes[desk_idx].Anonymous.desktopImageInfo.PathSourceSize;
        if path_size.x <= 0 || path_size.y <= 0 {
            path_size.x = active_w as i32;
            path_size.y = active_h as i32;
            modes[desk_idx].Anonymous.desktopImageInfo.PathSourceSize = path_size;
        }

        modes[src_idx].Anonymous.sourceMode.width = width;
        modes[src_idx].Anonymous.sourceMode.height = height;
        modes[desk_idx].Anonymous.desktopImageInfo.DesktopImageClip = RECTL {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        modes[desk_idx].Anonymous.desktopImageInfo.DesktopImageRegion =
            compute_virtual_region(width, height, path_size.x, path_size.y, force_stretch_scaling);
        paths[path_idx].targetInfo.scaling = DISPLAYCONFIG_SCALING_IDENTITY;

        let base_flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_VIRTUAL_MODE_AWARE;
        let mut rc = SetDisplayConfig(
            paths.len() as u32,
            paths.as_ptr(),
            modes.len() as u32,
            modes.as_ptr(),
            base_flags,
        );
        if rc != 0 {
            rc = SetDisplayConfig(
                paths.len() as u32,
                paths.as_ptr(),
                modes.len() as u32,
                modes.as_ptr(),
                base_flags | SDC_ALLOW_CHANGES,
            );
        }
        if rc != 0 {
            return None;
        }

        verify_applied_ccd_result(device_name, width, height, start)
    }
}

/// Cambia la resolución mediante CCD estándar congelando el TargetMode físico (sin forzar reinicios con SDC_NO_OPTIMIZATION).
fn try_apply_resolution_ccd_standard(
    device_name: &str,
    width: u32,
    height: u32,
    target_hz: Option<u32>,
    force_stretch_scaling: bool,
    allow_changes_fallback: bool,
) -> Option<DisplayChangeResult> {
    let start = Instant::now();
    unsafe {
        let (mut paths, mut modes) = query_active_ccd_config(QDC_ONLY_ACTIVE_PATHS)?;
        let path_idx = find_path_for_device(&paths, device_name)?;

        let src_idx = paths[path_idx].sourceInfo.Anonymous.modeInfoIdx as usize;
        let tgt_idx = paths[path_idx].targetInfo.Anonymous.modeInfoIdx as usize;
        if src_idx >= modes.len()
            || tgt_idx >= modes.len()
            || modes[src_idx].infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
            || modes[tgt_idx].infoType != DISPLAYCONFIG_MODE_INFO_TYPE_TARGET
        {
            return None;
        }

        let tgt_info = modes[tgt_idx].Anonymous.targetMode.targetVideoSignalInfo;
        let active_w = tgt_info.activeSize.cx;
        let active_h = tgt_info.activeSize.cy;
        if width > active_w || height > active_h || requested_hz_differs(&tgt_info, target_hz) {
            return None;
        }

        modes[src_idx].Anonymous.sourceMode.width = width;
        modes[src_idx].Anonymous.sourceMode.height = height;
        paths[path_idx].targetInfo.scaling = if width == active_w && height == active_h {
            DISPLAYCONFIG_SCALING_IDENTITY
        } else if force_stretch_scaling {
            DISPLAYCONFIG_SCALING_STRETCHED
        } else {
            DISPLAYCONFIG_SCALING_ASPECTRATIOCENTEREDMAX
        };

        let mut rc = SetDisplayConfig(
            paths.len() as u32,
            paths.as_ptr(),
            modes.len() as u32,
            modes.as_ptr(),
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG,
        );

        if rc != 0 && allow_changes_fallback {
            rc = SetDisplayConfig(
                paths.len() as u32,
                paths.as_ptr(),
                modes.len() as u32,
                modes.as_ptr(),
                SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
            );
        }

        if rc != 0 {
            return None;
        }

        verify_applied_ccd_result(device_name, width, height, start)
    }
}

/// Aplica una nueva resolución únicamente sobre el monitor seleccionado sin alterar otras pantallas.
pub fn apply_resolution(
    device_name: &str,
    width: u32,
    height: u32,
    target_hz: Option<u32>,
    force_stretch_scaling: bool,
    apply_mode: DisplayApplyMode,
) -> Result<DisplayChangeResult, DisplayError> {
    match apply_mode {
        DisplayApplyMode::FastVirtual => {
            if let Some(res) = try_apply_resolution_ccd_virtual(
                device_name,
                width,
                height,
                target_hz,
                force_stretch_scaling,
            ) {
                return Ok(res);
            }
            if let Some(res) = try_apply_resolution_ccd_standard(
                device_name,
                width,
                height,
                target_hz,
                force_stretch_scaling,
                true,
            ) {
                return Ok(res);
            }
        }
        DisplayApplyMode::CompatibleDriver => {
            if let Some(res) = try_apply_resolution_ccd_standard(
                device_name,
                width,
                height,
                target_hz,
                force_stretch_scaling,
                false,
            ) {
                return Ok(res);
            }
        }
    }

    let start = Instant::now();
    let dev_wide = to_wide_null(device_name);

    let (_, mut base_dm) =
        query_mode_internal(device_name, ENUM_CURRENT_SETTINGS).ok_or_else(|| DisplayError {
            not_registered: false,
            message: "No se pudo leer la configuración actual del monitor.".to_string(),
        })?;

    base_dm.dmSize = size_of::<DEVMODEW>() as u16;
    base_dm.dmPelsWidth = width;
    base_dm.dmPelsHeight = height;
    // Preserva la posición del monitor en el escritorio extendido junto con el nuevo tamaño
    base_dm.dmFields |= DM_PELSWIDTH | DM_PELSHEIGHT | DM_POSITION;

    if let Some(hz) = target_hz {
        if hz > 1 {
            base_dm.dmDisplayFrequency = hz;
            base_dm.dmFields |= DM_DISPLAYFREQUENCY;
        }
    }

    unsafe {
        let mut dm_attempt = base_dm;
        if force_stretch_scaling {
            dm_attempt.Anonymous1.Anonymous2.dmDisplayFixedOutput = DMDFO_STRETCH;
            dm_attempt.dmFields |= DM_DISPLAYFIXEDOUTPUT;
        } else {
            dm_attempt.Anonymous1.Anonymous2.dmDisplayFixedOutput = DMDFO_DEFAULT;
        }

        // Intento 1: Cambio limpio con flags = 0 para respetar el resto de monitores
        let mut code =
            ChangeDisplaySettingsExW(dev_wide.as_ptr(), &mut dm_attempt, null_mut(), 0, null());

        // Intento 2: Reintentar sin el flag DM_DISPLAYFIXEDOUTPUT si el controlador no lo admite
        if code != DISP_CHANGE_SUCCESSFUL && force_stretch_scaling {
            let mut dm_no_fixed = base_dm;
            dm_no_fixed.dmFields &= !DM_DISPLAYFIXEDOUTPUT;
            code = ChangeDisplaySettingsExW(
                dev_wide.as_ptr(),
                &mut dm_no_fixed,
                null_mut(),
                0,
                null(),
            );
        }

        // Intento 3: Dejar que el controlador elija la frecuencia si rechazó la solicitada
        if code == DISP_CHANGE_BADMODE && target_hz.is_some() {
            let mut dm_auto_hz = base_dm;
            dm_auto_hz.dmFields &= !(DM_DISPLAYFIXEDOUTPUT | DM_DISPLAYFREQUENCY);
            let retry_code = ChangeDisplaySettingsExW(
                dev_wide.as_ptr(),
                &mut dm_auto_hz,
                null_mut(),
                0,
                null(),
            );
            if retry_code == DISP_CHANGE_SUCCESSFUL {
                code = retry_code;
            }
        }

        // Intento 4: Respaldo con CDS_FULLSCREEN si el driver exige modo temporal explícito
        if code != DISP_CHANGE_SUCCESSFUL {
            let mut dm_fs = base_dm;
            dm_fs.dmFields &= !DM_DISPLAYFIXEDOUTPUT;
            let retry_code = ChangeDisplaySettingsExW(
                dev_wide.as_ptr(),
                &mut dm_fs,
                null_mut(),
                CDS_FULLSCREEN,
                null(),
            );
            if retry_code == DISP_CHANGE_SUCCESSFUL {
                code = retry_code;
            }
        }

        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

        if code == DISP_CHANGE_SUCCESSFUL || code == DISP_CHANGE_RESTART {
            let verified = query_current_mode(device_name).unwrap_or(DisplayMode {
                width,
                height,
                hz: target_hz.unwrap_or(normalize_reported_hz(base_dm.dmDisplayFrequency)),
                bpp: base_dm.dmBitsPerPel,
                pos_x: base_dm.Anonymous1.Anonymous2.dmPosition.x,
                pos_y: base_dm.Anonymous1.Anonymous2.dmPosition.y,
            });
            let msg = format!(
                "{} × {} @ {} Hz ({:.1} ms)",
                verified.width, verified.height, verified.hz, elapsed_ms
            );
            Ok(DisplayChangeResult {
                applied_mode: verified,
                message: msg,
            })
        } else {
            Err(explain_disp_change_error(code, width, height))
        }
    }
}

fn with_native_label(mut res: DisplayChangeResult, start: Instant) -> DisplayChangeResult {
    res.message = format!(
        "Nativa {} × {} @ {} Hz ({:.1} ms)",
        res.applied_mode.width,
        res.applied_mode.height,
        res.applied_mode.hz,
        start.elapsed().as_secs_f64() * 1000.0
    );
    res
}

/// Restaura la resolución nativa guardada en el registro para el monitor indicado.
pub fn restore_native(
    device_name: &str,
    native_fallback: Option<DisplayMode>,
    apply_mode: DisplayApplyMode,
) -> Result<DisplayChangeResult, DisplayError> {
    let start = Instant::now();

    if let Some(native) = native_fallback {
        let ccd_attempt = match apply_mode {
            DisplayApplyMode::FastVirtual => try_apply_resolution_ccd_virtual(
                device_name,
                native.width,
                native.height,
                Some(native.hz),
                false,
            )
            .or_else(|| {
                try_apply_resolution_ccd_standard(
                    device_name,
                    native.width,
                    native.height,
                    Some(native.hz),
                    false,
                    true,
                )
            }),
            DisplayApplyMode::CompatibleDriver => try_apply_resolution_ccd_standard(
                device_name,
                native.width,
                native.height,
                Some(native.hz),
                false,
                false,
            ),
        };
        if let Some(res) = ccd_attempt {
            return Ok(with_native_label(res, start));
        }
    }

    let dev_wide = to_wide_null(device_name);

    unsafe {
        let code = ChangeDisplaySettingsExW(dev_wide.as_ptr(), null(), null_mut(), 0, null_mut());
        let after = query_current_mode(device_name);

        if let (Some(curr), Some(native)) = (after, native_fallback) {
            if curr.width != native.width || curr.height != native.height {
                if let Ok(res) = apply_resolution(
                    device_name,
                    native.width,
                    native.height,
                    Some(native.hz),
                    false,
                    apply_mode,
                ) {
                    return Ok(with_native_label(res, start));
                }
            }
        }

        if code == DISP_CHANGE_SUCCESSFUL {
            let verified = after.or(native_fallback).unwrap_or_default();
            Ok(with_native_label(
                DisplayChangeResult {
                    applied_mode: verified,
                    message: String::new(),
                },
                start,
            ))
        } else if let Some(native) = native_fallback {
            apply_resolution(
                device_name,
                native.width,
                native.height,
                Some(native.hz),
                false,
                apply_mode,
            )
        } else {
            Err(DisplayError {
                not_registered: false,
                message: "No se pudo determinar la resolución nativa de este monitor.".to_string(),
            })
        }
    }
}

fn explain_disp_change_error(code: i32, width: u32, height: u32) -> DisplayError {
    match code {
        DISP_CHANGE_BADMODE => DisplayError {
            not_registered: true,
            message: format!("{}×{} no está registrada en el controlador (código -2).", width, height),
        },
        DISP_CHANGE_FAILED => DisplayError {
            not_registered: false,
            message: format!(
                "El driver rechazó {}×{} (código -1). Comprueba los Hz.",
                width, height
            ),
        },
        DISP_CHANGE_BADFLAGS => DisplayError {
            not_registered: false,
            message: "Flags de visualización inválidos (código -4).".to_string(),
        },
        DISP_CHANGE_BADPARAM => DisplayError {
            not_registered: false,
            message: "Parámetros de resolución fuera de rango (código -5).".to_string(),
        },
        DISP_CHANGE_NOTUPDATED => DisplayError {
            not_registered: false,
            message: "No se pudo actualizar el perfil de pantalla (código -3).".to_string(),
        },
        DISP_CHANGE_BADDUALVIEW => DisplayError {
            not_registered: false,
            message: "Configuración incompatible con modo multipantalla (código -6).".to_string(),
        },
        other => DisplayError {
            not_registered: false,
            message: format!("Error al aplicar {}×{} (código {}).", width, height, other),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_virtual_region_stretched_fills_panel() {
        let rc = compute_virtual_region(1440, 1080, 1920, 1080, true);
        assert_eq!((rc.left, rc.top, rc.right, rc.bottom), (0, 0, 1920, 1080));
    }

    #[test]
    fn compute_virtual_region_centered_preserves_aspect_ratio() {
        let rc = compute_virtual_region(1440, 1080, 1920, 1080, false);
        assert_eq!((rc.left, rc.top, rc.right, rc.bottom), (240, 0, 1680, 1080));
    }

    #[test]
    fn compute_virtual_region_handles_odd_and_taller_sources() {
        // 5:4 en panel 16:10 con medidas impares: centrado y dentro de los límites
        let rc = compute_virtual_region(1281, 1025, 1920, 1200, false);
        assert!(rc.left >= 0 && rc.right <= 1920 && rc.top >= 0 && rc.bottom <= 1200);
        assert_eq!(rc.bottom - rc.top, 1200);
        assert!((rc.left - (1920 - rc.right)).abs() <= 1);

        // Fuente más alta que el panel en proporción: franjas arriba y abajo
        let rc = compute_virtual_region(1920, 1080, 1280, 1024, false);
        assert_eq!((rc.left, rc.right), (0, 1280));
        assert_eq!(rc.bottom - rc.top, 720);
        assert_eq!(rc.top, 152);
    }

    #[test]
    fn oriented_size_swaps_for_portrait_rotation() {
        assert_eq!(oriented_size(1920, 1080, DISPLAYCONFIG_ROTATION_ROTATE90), (1080, 1920));
        assert_eq!(oriented_size(1920, 1080, DISPLAYCONFIG_ROTATION_ROTATE270), (1080, 1920));
        assert_eq!(oriented_size(1920, 1080, 1), (1920, 1080));
    }

    #[test]
    fn native_mode_prefers_panel_mode_and_keeps_user_refresh() {
        let reg = DisplayMode {
            width: 1440,
            height: 1080,
            hz: 144,
            ..DisplayMode::default()
        };
        // Sin modo preferido se usa el del registro
        assert_eq!(resolve_native_mode(reg, None, |_, _, _| true), reg);

        // Panel 2560×1440 que admite 144 Hz: conserva los Hz del usuario
        let n = resolve_native_mode(reg, Some((2560, 1440, 60)), |w, h, hz| {
            (w, h, hz) == (2560, 1440, 144)
        });
        assert_eq!((n.width, n.height, n.hz), (2560, 1440, 144));

        // Si esos Hz no existen en la nativa se usan los del panel
        let n = resolve_native_mode(reg, Some((2560, 1440, 60)), |_, _, _| false);
        assert_eq!((n.width, n.height, n.hz), (2560, 1440, 60));

        // Monitor vertical o 5:4: nunca se fuerza un modo 16:9
        let portrait = DisplayMode {
            width: 1080,
            height: 1920,
            hz: 60,
            ..DisplayMode::default()
        };
        assert_eq!(
            resolve_native_mode(portrait, Some((1080, 1920, 60)), |_, _, _| true),
            portrait
        );
    }
}
