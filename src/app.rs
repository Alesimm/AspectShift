use std::collections::HashSet;
use std::f32::consts::TAU;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use egui::{
    Align, Align2, Color32, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Frame, Id,
    Key, Layout, Margin, Order, Pos2, Rect, RichText, Rounding, ScrollArea, Sense, Shape, Stroke,
    TextureHandle, TextureOptions, Ui, Vec2, ViewportCommand, WindowLevel,
};

use crate::config::{is_valid_resolution, AppConfig, DisplayApplyMode};
use crate::custom_res::{
    create_nvidia_custom_resolution, detect_gpu_vendor, normalize_hz, open_gpu_control_panel,
    GpuVendor,
};
use crate::display::{
    apply_resolution, enumerate_monitors, monitor_for_window, query_current_mode, restore_native,
    DisplayMode, MonitorInfo,
};
use crate::hotkeys::{GlobalHotkeyListener, HotkeyAction};
use crate::integration::{is_in_start_menu, register_in_start_menu, remove_from_start_menu};
use crate::presets::{builtin_presets, format_aspect_ratio, PresetCategory, ResolutionPreset};
use crate::toast::ScreenToast;
use crate::updater::{
    apply_downloaded_update, open_github_releases, ReleaseInfo, UpdateEvent, UpdateManager,
};
use crate::window_stretch::{
    apply_borderless_window, find_foreground_window, restore_window_borders,
    scan_candidate_windows, BorderlessBackup, CandidateWindow,
};

// Paleta minimalista en tonos grafito, pizarra, índigo suave y verde salvia
const BG_DARK: Color32 = Color32::from_rgb(18, 19, 22);
const BG_PANEL: Color32 = Color32::from_rgb(23, 25, 30);
const BG_CARD: Color32 = Color32::from_rgb(28, 31, 38);
const BG_CARD_HOVER: Color32 = Color32::from_rgb(38, 42, 53);
const BG_CARD_ACTIVE: Color32 = Color32::from_rgb(29, 38, 55);

const ACCENT: Color32 = Color32::from_rgb(110, 142, 247);
const ACCENT_HOVER: Color32 = Color32::from_rgb(128, 157, 252);
const ACCENT_SOFT: Color32 = Color32::from_rgb(142, 168, 250);
const STATUS_OK: Color32 = Color32::from_rgb(86, 182, 159);
const STATUS_WARN: Color32 = Color32::from_rgb(218, 165, 85);
const STATUS_ERR: Color32 = Color32::from_rgb(226, 108, 108);

const TEXT_PRIMARY: Color32 = Color32::from_rgb(236, 238, 242);
const TEXT_MUTED: Color32 = Color32::from_rgb(148, 155, 166);
const TEXT_DIM: Color32 = Color32::from_rgb(99, 106, 117);
const BORDER: Color32 = Color32::from_rgb(40, 44, 53);
const BORDER_HOVER: Color32 = Color32::from_rgb(68, 76, 94);

const SAFE_CONFIRM_SECONDS: f32 = 12.0;

/// Interpola suavemente entre dos colores para animaciones fluidas.
fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0_f32, 1.0_f32);
    let mix = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * t).round() as u8 };
    Color32::from_rgba_unmultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

/// Dibuja una estrella vectorial de 5 puntas sin depender de fuentes externas.
fn draw_star(painter: &egui::Painter, center: Pos2, radius: f32, filled: bool, color: Color32) {
    let inner = radius * 0.44_f32;
    let mut pts = Vec::with_capacity(10);
    for i in 0..10 {
        let angle = -TAU * 0.25_f32 + (i as f32) * (TAU / 10.0_f32);
        let r = if i % 2 == 0 { radius } else { inner };
        pts.push(Pos2::new(
            center.x + r * angle.cos(),
            center.y + r * angle.sin(),
        ));
    }

    if filled {
        painter.add(Shape::convex_polygon(pts, color, Stroke::NONE));
    } else {
        pts.push(pts[0]);
        painter.add(Shape::line(pts, Stroke::new(1.1_f32, color)));
    }
}

/// Dibuja una equis limpia para eliminar presets personalizados.
fn draw_cross(painter: &egui::Painter, center: Pos2, half: f32, color: Color32) {
    let stroke = Stroke::new(1.3_f32, color);
    painter.line_segment(
        [
            Pos2::new(center.x - half, center.y - half),
            Pos2::new(center.x + half, center.y + half),
        ],
        stroke,
    );
    painter.line_segment(
        [
            Pos2::new(center.x + half, center.y - half),
            Pos2::new(center.x - half, center.y + half),
        ],
        stroke,
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusKind {
    Ready,
    Success,
    Warning,
    Error,
}

struct PendingConfirmation {
    device_name: String,
    previous_mode: DisplayMode,
    started_at: Instant,
}

/// Resultado de tareas lentas ejecutadas fuera del hilo de la interfaz.
enum BackgroundResult {
    StartMenu(Result<String, String>),
    NvidiaCreated {
        device_name: String,
        width: u32,
        height: u32,
        result: Result<String, String>,
    },
}

/// Ventana a la que se le quitaron los bordes, con su estado original para deshacerlo.
struct BorderlessEntry {
    backup: BorderlessBackup,
    title: String,
}

/// Estado principal de la interfaz de AspectShift.
pub struct AspectShiftApp {
    config: AppConfig,
    monitors: Vec<MonitorInfo>,
    selected_monitor: usize,
    selected_hz: Option<u32>,

    selected_category: PresetCategory,
    category_changed_at: Instant,
    builtin: Vec<ResolutionPreset>,

    custom_w_input: String,
    custom_h_input: String,
    presets_cache: Vec<ResolutionPreset>,
    presets_dirty: bool,

    candidate_windows: Vec<CandidateWindow>,
    // 0 significa ninguna ventana seleccionada; 1.. corresponde a candidate_windows[idx - 1]
    selected_window_idx: usize,
    borderless_windows: Vec<BorderlessEntry>,

    status_text: String,
    status_kind: StatusKind,
    gpu_vendor: GpuVendor,
    missing_resolution: Option<(u32, u32)>,
    show_settings_page: bool,
    show_guide_modal: bool,
    show_updated_modal: bool,
    last_mode_poll: Instant,

    pending_confirm: Option<PendingConfirmation>,
    screen_toast: ScreenToast,
    /// Monitores cuya resolución cambió en esta sesión (para "Restaurar al salir").
    changed_devices: HashSet<String>,

    bg_tx: Sender<BackgroundResult>,
    bg_rx: Receiver<BackgroundResult>,
    start_menu_busy: bool,
    nvidia_busy: bool,

    update_manager: UpdateManager,
    available_update: Option<ReleaseInfo>,
    dismissed_update_tag: Option<String>,
    update_checking: bool,
    update_downloading: bool,
    in_start_menu: bool,

    logo_texture: Option<TextureHandle>,
    hotkey_listener: GlobalHotkeyListener,
    egui_ctx: egui::Context,
}

impl AspectShiftApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        icon_rgba_64: &[u8],
        just_updated: bool,
    ) -> Self {
        Self::configure_fonts(&cc.egui_ctx);
        Self::configure_theme(&cc.egui_ctx);

        let config = AppConfig::load();
        let monitors = enumerate_monitors();
        let adapter_hint = monitors
            .first()
            .map(|m| m.friendly_name.as_str())
            .unwrap_or("");
        let gpu_vendor = detect_gpu_vendor(adapter_hint);
        let candidate_windows = scan_candidate_windows();

        let logo_texture = if icon_rgba_64.len() == 64 * 64 * 4 {
            let image = egui::ColorImage::from_rgba_unmultiplied([64, 64], icon_rgba_64);
            Some(cc.egui_ctx.load_texture(
                "aspectshift_logo",
                image,
                TextureOptions::LINEAR,
            ))
        } else {
            None
        };

        let hotkey_listener = GlobalHotkeyListener::start(cc.egui_ctx.clone());
        let (status_text, status_kind) = if !hotkey_listener.conflicts.is_empty() {
            (
                format!(
                    "Atajo ocupado por otra app: {}",
                    hotkey_listener.conflicts.join(", ")
                ),
                StatusKind::Warning,
            )
        } else if let Some(m) = monitors.first() {
            (
                format!(
                    "{} × {} @ {} Hz",
                    m.current_mode.width, m.current_mode.height, m.current_mode.hz
                ),
                StatusKind::Ready,
            )
        } else {
            ("Listo".to_string(), StatusKind::Ready)
        };

        let screen_toast = ScreenToast::new();
        let update_manager = UpdateManager::new();
        update_manager.start_periodic_checks(cc.egui_ctx.clone());
        let (bg_tx, bg_rx) = mpsc::channel();

        Self {
            custom_w_input: config.last_stretch_res.0.to_string(),
            custom_h_input: config.last_stretch_res.1.to_string(),
            presets_cache: Vec::new(),
            presets_dirty: true,
            config,
            monitors,
            selected_monitor: 0,
            selected_hz: None,
            selected_category: PresetCategory::Featured,
            category_changed_at: Instant::now() - Duration::from_secs(1),
            builtin: builtin_presets(),
            candidate_windows,
            selected_window_idx: 0,
            borderless_windows: Vec::new(),
            status_text,
            status_kind,
            gpu_vendor,
            missing_resolution: None,
            show_settings_page: false,
            show_guide_modal: false,
            show_updated_modal: just_updated,
            last_mode_poll: Instant::now(),
            pending_confirm: None,
            screen_toast,
            changed_devices: HashSet::new(),
            bg_tx,
            bg_rx,
            start_menu_busy: false,
            nvidia_busy: false,
            update_manager,
            available_update: None,
            dismissed_update_tag: None,
            update_checking: true,
            update_downloading: false,
            in_start_menu: is_in_start_menu(),
            logo_texture,
            hotkey_listener,
            egui_ctx: cc.egui_ctx.clone(),
        }
    }

    /// Carga únicamente Segoe UI desde Windows (con respaldo a Arial) para ahorrar memoria y espacio.
    fn configure_fonts(ctx: &egui::Context) {
        let mut fonts = FontDefinitions::default();
        let font_bytes = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf")
            .or_else(|_| std::fs::read(r"C:\Windows\Fonts\arial.ttf"));

        if let Ok(bytes) = font_bytes {
            fonts
                .font_data
                .insert("ui_sans".to_owned(), FontData::from_owned(bytes));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "ui_sans".to_owned());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .insert(0, "ui_sans".to_owned());
        }

        ctx.set_fonts(fonts);
    }

    fn configure_theme(ctx: &egui::Context) {
        let mut style = (*ctx.style()).clone();
        style.animation_time = 0.22_f32;
        style.visuals = egui::Visuals::dark();
        style.visuals.panel_fill = BG_DARK;
        style.visuals.window_fill = BG_PANEL;
        style.visuals.extreme_bg_color = Color32::from_rgb(14, 15, 18);
        style.visuals.faint_bg_color = BG_CARD;
        style.visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(110, 142, 247, 56);
        style.visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);

        style.visuals.widgets.noninteractive.bg_fill = BG_CARD;
        style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
        style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);

        style.visuals.widgets.inactive.bg_fill = BG_CARD;
        style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
        style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
        style.visuals.widgets.inactive.rounding = Rounding::same(6.0_f32);

        style.visuals.widgets.hovered.bg_fill = BG_CARD_HOVER;
        style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_HOVER);
        style.visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
        style.visuals.widgets.hovered.rounding = Rounding::same(6.0_f32);

        style.visuals.widgets.active.bg_fill = ACCENT;
        style.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT_SOFT);
        style.visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
        style.visuals.widgets.active.rounding = Rounding::same(6.0_f32);

        style.spacing.item_spacing = Vec2::new(6.0_f32, 6.0_f32);
        style.spacing.button_padding = Vec2::new(9.0_f32, 4.0_f32);
        ctx.set_style(style);
    }

    /// Dibuja un botón minimalista con transiciones suaves de color, borde y presión.
    fn animated_button(
        ui: &mut Ui,
        id_salt: impl std::hash::Hash,
        label: &str,
        font_size: f32,
        primary: bool,
        active: bool,
        enabled: bool,
    ) -> egui::Response {
        let btn_id = Id::new(id_salt);
        let galley = ui.painter().layout_no_wrap(
            label.to_string(),
            FontId::new(font_size, FontFamily::Proportional),
            TEXT_PRIMARY,
        );
        let size = Vec2::new(
            (galley.size().x + 18.0_f32).max(44.0_f32),
            (galley.size().y + 10.0_f32).max(24.0_f32),
        );
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (rect, response) = ui.allocate_exact_size(size, sense);

        let hover_t = ui.ctx().animate_bool_with_time(
            btn_id.with("hover"),
            enabled && response.hovered(),
            0.18_f32,
        );
        let active_t =
            ui.ctx()
                .animate_bool_with_time(btn_id.with("active"), active, 0.20_f32);
        let press_t = ui.ctx().animate_bool_with_time(
            btn_id.with("press"),
            enabled && response.is_pointer_button_down_on(),
            0.09_f32,
        );

        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }

        let visual_rect = rect.translate(Vec2::new(0.0_f32, 0.8_f32 * press_t));
        let (base_fill, hover_fill, base_stroke, hover_stroke, base_text, hover_text) = if primary
        {
            (
                ACCENT,
                ACCENT_HOVER,
                ACCENT,
                ACCENT_SOFT,
                Color32::WHITE,
                Color32::WHITE,
            )
        } else {
            (
                BG_CARD,
                BG_CARD_HOVER,
                BORDER,
                BORDER_HOVER,
                TEXT_MUTED,
                TEXT_PRIMARY,
            )
        };

        let mut fill = lerp_color(base_fill, hover_fill, hover_t);
        let mut stroke_col = lerp_color(base_stroke, hover_stroke, hover_t);
        let mut text_col = lerp_color(base_text, hover_text, hover_t);

        if !primary {
            fill = lerp_color(fill, BG_CARD_ACTIVE, active_t);
            stroke_col = lerp_color(stroke_col, ACCENT, active_t);
            text_col = lerp_color(text_col, TEXT_PRIMARY, active_t);
        }

        if !enabled {
            fill = BG_PANEL;
            stroke_col = BORDER;
            text_col = TEXT_DIM;
        } else if press_t > 0.01_f32 {
            fill = lerp_color(fill, BG_DARK, 0.14_f32 * press_t);
        }

        let painter = ui.painter_at(visual_rect.expand(1.0_f32));
        painter.rect(
            visual_rect,
            Rounding::same(6.0_f32),
            fill,
            Stroke::new(1.0_f32, stroke_col),
        );
        painter.text(
            visual_rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::new(font_size, FontFamily::Proportional),
            text_col,
        );

        response
    }

    fn current_monitor(&self) -> Option<&MonitorInfo> {
        self.monitors.get(self.selected_monitor)
    }

    fn set_status(&mut self, text: impl Into<String>, kind: StatusKind) {
        self.status_text = text.into();
        self.status_kind = kind;
    }

    /// Cambia el monitor activo y reinicia la frecuencia elegida (cada pantalla tiene sus propios Hz).
    fn select_monitor(&mut self, idx: usize) {
        if idx < self.monitors.len() && idx != self.selected_monitor {
            self.selected_monitor = idx;
            self.selected_hz = None;
        }
    }

    /// Relee el modo vivo de todos los monitores: al cambiar uno, Windows puede reubicar a los demás.
    fn refresh_live_modes(&mut self) {
        for mon in &mut self.monitors {
            if let Some(live) = query_current_mode(&mon.device_name) {
                mon.current_mode = live;
            }
        }
    }

    fn selected_window(&self) -> Option<&CandidateWindow> {
        self.selected_window_idx
            .checked_sub(1)
            .and_then(|i| self.candidate_windows.get(i))
    }

    fn full_refresh_devices_and_windows(&mut self) {
        let prev_dev = self
            .current_monitor()
            .map(|m| m.device_name.clone())
            .unwrap_or_default();
        self.monitors = enumerate_monitors();
        if let Some(pos) = self.monitors.iter().position(|m| m.device_name == prev_dev) {
            self.selected_monitor = pos;
        } else {
            self.selected_monitor = 0;
            self.selected_hz = None;
        }
        if let Some(hz) = self.selected_hz {
            let still_supported = self
                .current_monitor()
                .is_some_and(|m| m.all_supported_hz.contains(&hz));
            if !still_supported {
                self.selected_hz = None;
            }
        }

        // Conserva la ventana elegida por su handle, no por su posición en la lista (que cambia al reordenar)
        let prev_hwnd = self.selected_window().map(|w| w.hwnd);
        self.candidate_windows = scan_candidate_windows();
        self.selected_window_idx = prev_hwnd
            .and_then(|h| self.candidate_windows.iter().position(|w| w.hwnd == h))
            .map(|i| i + 1)
            .unwrap_or(0);
        self.presets_dirty = true;
    }

    /// Para los atajos globales: actúa sobre el monitor de la ventana en primer plano (si no es AspectShift).
    fn focus_hotkey_monitor(&mut self) {
        let Some(mon) = find_foreground_window().and_then(|w| monitor_for_window(w.hwnd)) else {
            return;
        };
        if let Some(idx) = self
            .monitors
            .iter()
            .position(|m| m.device_name == mon.device_name)
        {
            self.select_monitor(idx);
        }
    }

    fn notify_resolution_changed(&self, mode: DisplayMode, is_native: bool) {
        let label = if is_native {
            format!("Nativa · {} × {} · {} Hz", mode.width, mode.height, mode.hz)
        } else {
            format!("{} × {} · {} Hz", mode.width, mode.height, mode.hz)
        };
        self.screen_toast
            .show(mode.pos_x, mode.pos_y, mode.width, label, is_native);
    }

    /// Cambia la resolución únicamente del monitor elegido sin alterar ni mover ventanas abiertas.
    fn trigger_apply_resolution(&mut self, width: u32, height: u32) {
        let Some(mon) = self.current_monitor().cloned() else {
            self.set_status("No se encontró ningún monitor activo.", StatusKind::Error);
            return;
        };

        let previous_mode = mon.current_mode;
        let target_hz = self.selected_hz.or(Some(mon.current_mode.hz));
        match apply_resolution(
            &mon.device_name,
            width,
            height,
            target_hz,
            self.config.force_gpu_stretch_flag,
            self.config.display_apply_mode,
        ) {
            Ok(res) => {
                self.refresh_live_modes();
                if let Some(m) = self.monitors.get_mut(self.selected_monitor) {
                    m.current_mode = res.applied_mode;
                }

                let native = mon.native_mode;
                let is_native = width == native.width && height == native.height;
                if is_native {
                    self.changed_devices.remove(&mon.device_name);
                } else {
                    self.changed_devices.insert(mon.device_name.clone());
                    if self.config.last_stretch_res != (width, height) {
                        self.config.last_stretch_res = (width, height);
                        self.config.save();
                    }
                }

                if self.config.confirm_resolution_change {
                    // Si ya había una confirmación pendiente en este monitor se conserva el modo ORIGINAL,
                    // así "Revertir" vuelve al punto de partida y no a un cambio intermedio sin confirmar.
                    let original = self
                        .pending_confirm
                        .take()
                        .filter(|p| p.device_name == mon.device_name)
                        .map(|p| p.previous_mode)
                        .unwrap_or(previous_mode);
                    let applied = res.applied_mode;
                    self.pending_confirm = ((original.width, original.height)
                        != (applied.width, applied.height))
                        .then(|| PendingConfirmation {
                            device_name: mon.device_name.clone(),
                            previous_mode: original,
                            started_at: Instant::now(),
                        });
                } else {
                    self.pending_confirm = None;
                }

                self.missing_resolution = None;
                self.notify_resolution_changed(res.applied_mode, is_native);
                self.set_status(res.message, StatusKind::Success);
            }
            Err(err) => {
                if err.not_registered {
                    self.missing_resolution = Some((width, height));
                    let text = if self.gpu_vendor == GpuVendor::Nvidia {
                        format!(
                            "{}×{} no está creada en el controlador NVIDIA.",
                            width, height
                        )
                    } else {
                        format!(
                            "{}×{} no registrada (creación automática solo para NVIDIA).",
                            width, height
                        )
                    };
                    self.set_status(text, StatusKind::Warning);
                } else {
                    self.missing_resolution = None;
                    self.set_status(err.message, StatusKind::Error);
                }
            }
        }
    }

    /// Crea la resolución en NVIDIA en segundo plano (NVAPI puede tardar) y luego la aplica.
    fn trigger_create_nvidia_resolution(&mut self, width: u32, height: u32) {
        if self.nvidia_busy {
            return;
        }
        let Some(mon) = self.current_monitor().cloned() else {
            return;
        };
        let hz = normalize_hz(self.selected_hz.unwrap_or(mon.native_mode.hz));
        let tx = self.bg_tx.clone();
        let ctx = self.egui_ctx.clone();
        let device_name = mon.device_name.clone();

        let spawned = thread::Builder::new()
            .name("aspectshift-nvapi".to_string())
            .spawn(move || {
                let result = create_nvidia_custom_resolution(
                    &device_name,
                    width,
                    height,
                    mon.native_mode.width,
                    mon.native_mode.height,
                    hz,
                );
                let _ = tx.send(BackgroundResult::NvidiaCreated {
                    device_name,
                    width,
                    height,
                    result,
                });
                ctx.request_repaint();
            });

        if spawned.is_ok() {
            self.nvidia_busy = true;
            self.set_status(
                format!("Creando {}×{} @ {} Hz en NVIDIA...", width, height, hz),
                StatusKind::Ready,
            );
        } else {
            self.set_status("No se pudo iniciar la creación en NVIDIA.", StatusKind::Error);
        }
    }

    /// Registra o quita el acceso directo en segundo plano (usa PowerShell y tarda ~1 s).
    fn trigger_toggle_start_menu(&mut self) {
        if self.start_menu_busy {
            return;
        }
        let remove = self.in_start_menu;
        let tx = self.bg_tx.clone();
        let ctx = self.egui_ctx.clone();
        let spawned = thread::Builder::new()
            .name("aspectshift-start-menu".to_string())
            .spawn(move || {
                let res = if remove {
                    remove_from_start_menu()
                } else {
                    register_in_start_menu()
                };
                let _ = tx.send(BackgroundResult::StartMenu(res));
                ctx.request_repaint();
            });
        if spawned.is_ok() {
            self.start_menu_busy = true;
        }
    }

    fn poll_background_tasks(&mut self) {
        while let Ok(result) = self.bg_rx.try_recv() {
            match result {
                BackgroundResult::StartMenu(res) => {
                    self.start_menu_busy = false;
                    self.in_start_menu = is_in_start_menu();
                    match res {
                        Ok(msg) => self.set_status(msg, StatusKind::Success),
                        Err(err) => self.set_status(err, StatusKind::Warning),
                    }
                }
                BackgroundResult::NvidiaCreated {
                    device_name,
                    width,
                    height,
                    result,
                } => {
                    self.nvidia_busy = false;
                    match result {
                        Ok(_) => {
                            self.full_refresh_devices_and_windows();
                            if let Some(idx) =
                                self.monitors.iter().position(|m| m.device_name == device_name)
                            {
                                self.select_monitor(idx);
                            }
                            self.missing_resolution = None;
                            self.trigger_apply_resolution(width, height);
                        }
                        Err(err) => self.set_status(err, StatusKind::Warning),
                    }
                }
            }
        }
    }

    fn trigger_open_gpu_panel(&mut self) {
        match open_gpu_control_panel(self.gpu_vendor) {
            Ok(msg) => self.set_status(msg, StatusKind::Ready),
            Err(err) => self.set_status(err, StatusKind::Warning),
        }
    }

    fn trigger_restore_native(&mut self) {
        self.missing_resolution = None;
        let Some(mon) = self.current_monitor().cloned() else {
            return;
        };

        match restore_native(
            &mon.device_name,
            Some(mon.native_mode),
            self.config.display_apply_mode,
        ) {
            Ok(res) => {
                if self
                    .pending_confirm
                    .as_ref()
                    .is_some_and(|p| p.device_name == mon.device_name)
                {
                    self.pending_confirm = None;
                }
                self.refresh_live_modes();
                if let Some(m) = self.monitors.get_mut(self.selected_monitor) {
                    m.current_mode = res.applied_mode;
                }
                self.changed_devices.remove(&mon.device_name);
                self.notify_resolution_changed(res.applied_mode, true);
                self.set_status(res.message, StatusKind::Success);
            }
            Err(err) => self.set_status(err.message, StatusKind::Error),
        }
    }

    fn revert_pending_confirmation(&mut self) {
        let Some(pending) = self.pending_confirm.take() else {
            return;
        };
        let prev = pending.previous_mode;
        match apply_resolution(
            &pending.device_name,
            prev.width,
            prev.height,
            Some(prev.hz),
            self.config.force_gpu_stretch_flag,
            self.config.display_apply_mode,
        ) {
            Ok(res) => {
                self.refresh_live_modes();
                if let Some(m) = self
                    .monitors
                    .iter_mut()
                    .find(|m| m.device_name == pending.device_name)
                {
                    m.current_mode = res.applied_mode;
                    if (prev.width, prev.height) == (m.native_mode.width, m.native_mode.height) {
                        self.changed_devices.remove(&pending.device_name);
                    }
                }
                self.missing_resolution = None;
                self.notify_resolution_changed(res.applied_mode, false);
                self.set_status(
                    format!(
                        "Revertida a {} × {} @ {} Hz",
                        res.applied_mode.width, res.applied_mode.height, res.applied_mode.hz
                    ),
                    StatusKind::Warning,
                );
            }
            Err(err) => self.set_status(err.message, StatusKind::Error),
        }
    }

    fn borderless_index(&self, win: &CandidateWindow) -> Option<usize> {
        self.borderless_windows
            .iter()
            .position(|e| e.backup.hwnd == win.hwnd && e.backup.pid == win.pid)
    }

    /// Quita los bordes (o los restaura si ya se quitaron) conservando la ventana en su monitor actual.
    fn trigger_toggle_borderless(&mut self, from_hotkey: bool) {
        let target = if from_hotkey {
            find_foreground_window()
        } else {
            self.selected_window().cloned()
        };

        let Some(win) = target else {
            let msg = if from_hotkey {
                "Enfoca la ventana que deseas ajustar antes de usar Ctrl+Alt+B."
            } else {
                "Elige una ventana en la lista desplegable para quitarle los bordes."
            };
            self.set_status(msg, StatusKind::Warning);
            return;
        };

        if let Some(idx) = self.borderless_index(&win) {
            let entry = self.borderless_windows.remove(idx);
            match restore_window_borders(&entry.backup, &entry.title) {
                Ok(msg) => self.set_status(msg, StatusKind::Success),
                Err(err) => self.set_status(err, StatusKind::Warning),
            }
            return;
        }

        match apply_borderless_window(&win) {
            Ok((msg, backup)) => {
                self.borderless_windows.push(BorderlessEntry {
                    backup,
                    title: win.title.clone(),
                });
                self.set_status(msg, StatusKind::Success);
            }
            Err(err) => self.set_status(err, StatusKind::Warning),
        }
    }

    /// Recalcula la lista visible solo cuando cambia la categoría, los favoritos o las personalizadas.
    fn ensure_presets_cache(&mut self) {
        if !self.presets_dirty {
            return;
        }
        self.presets_dirty = false;

        let mut all = self.builtin.clone();
        for custom in self.config.custom_as_presets() {
            if !all
                .iter()
                .any(|p| p.width == custom.width && p.height == custom.height)
            {
                all.push(custom);
            }
        }

        self.presets_cache = match self.selected_category {
            PresetCategory::Featured => {
                let favs: Vec<ResolutionPreset> = all
                    .iter()
                    .filter(|p| self.config.is_favorite(p.width, p.height))
                    .cloned()
                    .collect();
                if favs.is_empty() {
                    all.into_iter().take(9).collect()
                } else {
                    favs
                }
            }
            PresetCategory::Custom => {
                let mut customs = self.config.custom_as_presets();
                for p in &self.builtin {
                    if self.config.is_favorite(p.width, p.height)
                        && !customs
                            .iter()
                            .any(|c| c.width == p.width && c.height == p.height)
                    {
                        customs.push(p.clone());
                    }
                }
                customs
            }
            cat => all.into_iter().filter(|p| p.category == cat).collect(),
        };
    }

    fn render_header(&mut self, ui: &mut Ui) {
        let compact = ui.available_width() < 410.0_f32;
        // En el ancho mínimo (340 px) la píldora no cabe junto a los botones sin solaparse
        let show_pill = ui.available_width() >= 360.0_f32;

        Frame::none()
            .fill(BG_PANEL)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .inner_margin(Margin::symmetric(12.0_f32, 8.0_f32))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0_f32;

                    if let Some(tex) = &self.logo_texture {
                        ui.add(
                            egui::Image::new(tex)
                                .fit_to_exact_size(Vec2::new(20.0_f32, 20.0_f32)),
                        );
                    }

                    ui.label(
                        RichText::new("AspectShift")
                            .font(FontId::new(14.5_f32, FontFamily::Proportional))
                            .strong()
                            .color(TEXT_PRIMARY),
                    );

                    if let Some(mon) = self.current_monitor().filter(|_| show_pill) {
                        let m = mon.current_mode;
                        let pill_text = if compact {
                            format!("{}×{}", m.width, m.height)
                        } else {
                            format!("{}×{} · {}Hz", m.width, m.height, m.hz)
                        };
                        Frame::none()
                            .fill(BG_CARD)
                            .stroke(Stroke::new(1.0_f32, BORDER))
                            .rounding(Rounding::same(5.0_f32))
                            .inner_margin(Margin::symmetric(7.0_f32, 2.0_f32))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(pill_text).size(11.0_f32).color(TEXT_MUTED),
                                );
                            });
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0_f32;

                        let opts_label = if compact { "Ajustes" } else { "Opciones" };
                        if Self::animated_button(
                            ui,
                            "hdr_opts_btn",
                            opts_label,
                            11.5_f32,
                            false,
                            self.show_settings_page,
                            true,
                        )
                        .on_hover_text("Abrir o cerrar la página de configuración")
                        .clicked()
                        {
                            self.show_settings_page = !self.show_settings_page;
                        }

                        if Self::animated_button(
                            ui,
                            "hdr_native_btn",
                            "Nativa",
                            11.5_f32,
                            false,
                            false,
                            true,
                        )
                        .on_hover_text("Restaurar resolución nativa (Ctrl+Alt+N)")
                        .clicked()
                        {
                            self.trigger_restore_native();
                        }
                    });
                });
            });
    }

    fn render_category_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(5.0_f32, 5.0_f32);

            for (idx, cat) in PresetCategory::ALL.into_iter().enumerate() {
                let is_sel = self.selected_category == cat;
                if Self::animated_button(
                    ui,
                    ("cat_tab", idx),
                    cat.label(),
                    11.5_f32,
                    false,
                    is_sel,
                    true,
                )
                .clicked()
                    && !is_sel
                {
                    self.selected_category = cat;
                    self.category_changed_at = Instant::now();
                    self.presets_dirty = true;
                }
            }
        });
    }

    fn settings_section(ui: &mut Ui, title: &str, add_contents: impl FnOnce(&mut Ui)) {
        Frame::none()
            .fill(BG_PANEL)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .rounding(Rounding::same(7.0_f32))
            .inner_margin(Margin::symmetric(10.0_f32, 8.0_f32))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.spacing_mut().item_spacing = Vec2::new(6.0_f32, 6.0_f32);
                ui.label(
                    RichText::new(title)
                        .size(11.5_f32)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                add_contents(ui);
            });
    }

    fn muted_label(text: &str) -> RichText {
        RichText::new(text).size(11.0_f32).color(TEXT_MUTED)
    }

    fn hint_label(ui: &mut Ui, text: impl Into<String>) {
        ui.add(
            egui::Label::new(RichText::new(text.into()).size(10.5_f32).color(TEXT_DIM)).wrap(),
        );
    }

    fn render_settings_page(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Configuración")
                    .size(14.0_f32)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.label(
                RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                    .size(10.5_f32)
                    .color(TEXT_DIM),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if Self::animated_button(
                    ui,
                    "settings_back_btn",
                    "← Volver",
                    11.0_f32,
                    false,
                    false,
                    true,
                )
                .on_hover_text("Volver a la vista de resoluciones (Esc)")
                .clicked()
                {
                    self.show_settings_page = false;
                }
            });
        });

        ui.add_space(6.0_f32);

        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0_f32;
                self.settings_display_section(ui);
                self.settings_custom_section(ui);
                self.settings_engine_section(ui);
                self.settings_window_section(ui);
                self.settings_app_section(ui);
            });
    }

    /// 1. Pantalla y tasa de refresco
    fn settings_display_section(&mut self, ui: &mut Ui) {
        let monitor_labels: Vec<String> = self
            .monitors
            .iter()
            .enumerate()
            .map(|(i, m)| m.display_label(i))
            .collect();
        let hz_list = self
            .current_monitor()
            .map(|m| m.all_supported_hz.clone())
            .unwrap_or_else(|| vec![60]);
        let monitor_info = self.current_monitor().map(|m| {
            format!(
                "{} · Nativa {}×{} @ {} Hz",
                m.friendly_name, m.native_mode.width, m.native_mode.height, m.native_mode.hz
            )
        });

        let mut new_monitor_idx = self.selected_monitor;
        let mut selected_hz = self.selected_hz;
        let mut refresh_clicked = false;

        Self::settings_section(ui, "Pantalla y frecuencia", |ui| {
            ui.horizontal_wrapped(|ui| {
                if monitor_labels.len() > 1 {
                    ui.label(Self::muted_label("Pantalla:"));
                    egui::ComboBox::from_id_salt("monitor_selector")
                        .width(110.0_f32)
                        .selected_text(
                            RichText::new(format!("Pantalla {}", new_monitor_idx + 1))
                                .size(11.0_f32),
                        )
                        .show_ui(ui, |ui| {
                            for (idx, label) in monitor_labels.iter().enumerate() {
                                ui.selectable_value(&mut new_monitor_idx, idx, label);
                            }
                        });
                }

                ui.label(Self::muted_label("Frecuencia:"));
                let selected_hz_text = match selected_hz {
                    None => "Auto".to_string(),
                    Some(hz) => format!("{} Hz", hz),
                };
                egui::ComboBox::from_id_salt("hz_selector")
                    .width(82.0_f32)
                    .selected_text(RichText::new(selected_hz_text).size(11.0_f32))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut selected_hz, None, "Auto");
                        for hz in hz_list {
                            ui.selectable_value(&mut selected_hz, Some(hz), format!("{} Hz", hz));
                        }
                    })
                    .response
                    .on_hover_text("Auto conserva la frecuencia actual del monitor");

                if Self::animated_button(
                    ui,
                    "opt_refresh_btn",
                    "Actualizar",
                    11.0_f32,
                    false,
                    false,
                    true,
                )
                .on_hover_text("Recargar monitores y ventanas")
                .clicked()
                {
                    refresh_clicked = true;
                }
            });

            if let Some(info) = &monitor_info {
                ui.add(
                    egui::Label::new(RichText::new(info).size(10.5_f32).color(TEXT_DIM))
                        .truncate(),
                );
            }
        });

        if new_monitor_idx != self.selected_monitor {
            self.select_monitor(new_monitor_idx);
        } else {
            self.selected_hz = selected_hz;
        }
        if refresh_clicked {
            self.full_refresh_devices_and_windows();
            self.set_status(
                format!(
                    "{} pantalla(s) y {} ventana(s) detectadas",
                    self.monitors.len(),
                    self.candidate_windows.len()
                ),
                StatusKind::Ready,
            );
        }
    }

    /// 2. Resolución personalizada
    fn settings_custom_section(&mut self, ui: &mut Ui) {
        let mut custom_apply: Option<(u32, u32)> = None;
        let mut custom_save: Option<(u32, u32)> = None;
        let mut custom_create_nv: Option<(u32, u32)> = None;
        let mut custom_open_panel = false;
        let gpu_vendor = self.gpu_vendor;
        let nvidia_busy = self.nvidia_busy;

        Self::settings_section(ui, "Resolución personalizada", |ui| {
            let parsed_pair = match (
                self.custom_w_input.trim().parse::<u32>(),
                self.custom_h_input.trim().parse::<u32>(),
            ) {
                (Ok(w), Ok(h)) if is_valid_resolution(w, h) => Some((w, h)),
                _ => None,
            };

            ui.horizontal_wrapped(|ui| {
                let w_resp = ui.add(
                    egui::TextEdit::singleline(&mut self.custom_w_input)
                        .desired_width(52.0_f32)
                        .char_limit(4)
                        .hint_text("1440"),
                );
                ui.label(RichText::new("×").size(11.5_f32).color(TEXT_DIM));
                let h_resp = ui.add(
                    egui::TextEdit::singleline(&mut self.custom_h_input)
                        .desired_width(52.0_f32)
                        .char_limit(4)
                        .hint_text("1080"),
                );

                let enter_pressed = (w_resp.lost_focus() || h_resp.lost_focus())
                    && ui.input(|i| i.key_pressed(Key::Enter));

                if Self::animated_button(
                    ui,
                    "opt_apply_custom",
                    "Aplicar",
                    11.0_f32,
                    true,
                    false,
                    parsed_pair.is_some(),
                )
                .clicked()
                    || (enter_pressed && parsed_pair.is_some())
                {
                    custom_apply = parsed_pair;
                }

                if Self::animated_button(
                    ui,
                    "opt_save_custom",
                    "Guardar",
                    11.0_f32,
                    false,
                    false,
                    parsed_pair.is_some(),
                )
                .on_hover_text("Guarda la resolución en Personalizadas y Destacadas")
                .clicked()
                {
                    custom_save = parsed_pair;
                }

                if gpu_vendor == GpuVendor::Nvidia {
                    let label = if nvidia_busy {
                        "Creando..."
                    } else {
                        "Crear en NVIDIA"
                    };
                    if Self::animated_button(
                        ui,
                        "opt_create_nv_btn",
                        label,
                        11.0_f32,
                        false,
                        false,
                        parsed_pair.is_some() && !nvidia_busy,
                    )
                    .on_hover_text(
                        "Registra esta resolución directamente en el driver NVIDIA y la aplica al instante",
                    )
                    .clicked()
                    {
                        custom_create_nv = parsed_pair;
                    }
                } else if Self::animated_button(
                    ui,
                    "opt_open_gpu_panel",
                    "Panel GPU",
                    11.0_f32,
                    false,
                    false,
                    true,
                )
                .on_hover_text("La creación automática solo está disponible en NVIDIA")
                .clicked()
                {
                    custom_open_panel = true;
                }
            });

            let has_input =
                !self.custom_w_input.trim().is_empty() || !self.custom_h_input.trim().is_empty();
            if parsed_pair.is_none() && has_input {
                Self::hint_label(ui, "Usa números entre 640–7680 (ancho) y 480–4320 (alto).");
            } else if let Some((w, h)) = parsed_pair {
                Self::hint_label(ui, format!("Relación de aspecto: {}", format_aspect_ratio(w, h)));
            }
        });

        if let Some((w, h)) = custom_apply {
            self.trigger_apply_resolution(w, h);
        } else if let Some((w, h)) = custom_save {
            let tag = Some(format!("{} Personalizada", format_aspect_ratio(w, h)));
            self.config.add_custom_preset(w, h, tag);
            self.config.save();
            self.presets_dirty = true;
            self.set_status(format!("Guardada {}×{}", w, h), StatusKind::Success);
        } else if let Some((w, h)) = custom_create_nv {
            self.trigger_create_nvidia_resolution(w, h);
        } else if custom_open_panel {
            self.trigger_open_gpu_panel();
        }
    }

    /// 3. Motor de cambio y seguridad
    fn settings_engine_section(&mut self, ui: &mut Ui) {
        let mut mode_changed: Option<DisplayApplyMode> = None;
        let current_mode = self.config.display_apply_mode;
        let mut force_stretch = self.config.force_gpu_stretch_flag;
        let mut confirm_safe = self.config.confirm_resolution_change;
        let mut stretch_changed = false;
        let mut confirm_changed = false;

        Self::settings_section(ui, "Motor de cambio y seguridad", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(Self::muted_label("Motor:"));

                if Self::animated_button(
                    ui,
                    "adv_mode_fast_btn",
                    "Rápido (Sin parpadeo)",
                    11.0_f32,
                    false,
                    current_mode == DisplayApplyMode::FastVirtual,
                    true,
                )
                .on_hover_text(
                    "Usa escalado virtual CCD manteniendo la señal física sin pantalla negra; ideal para escritorio y ventanas sin bordes",
                )
                .clicked()
                    && current_mode != DisplayApplyMode::FastVirtual
                {
                    mode_changed = Some(DisplayApplyMode::FastVirtual);
                }

                if Self::animated_button(
                    ui,
                    "adv_mode_driver_btn",
                    "Compatible (Driver)",
                    11.0_f32,
                    false,
                    current_mode == DisplayApplyMode::CompatibleDriver,
                    true,
                )
                .on_hover_text(
                    "Usa únicamente modos registrados en el controlador gráfico; recomendado para pantalla completa exclusiva",
                )
                .clicked()
                    && current_mode != DisplayApplyMode::CompatibleDriver
                {
                    mode_changed = Some(DisplayApplyMode::CompatibleDriver);
                }
            });

            ui.horizontal_wrapped(|ui| {
                stretch_changed = ui
                    .checkbox(&mut force_stretch, Self::muted_label("Escalado GPU"))
                    .on_hover_text(
                        "Estira la imagen a pantalla completa en lugar de mantener franjas negras",
                    )
                    .changed();

                confirm_changed = ui
                    .checkbox(&mut confirm_safe, Self::muted_label("Confirmar cambio"))
                    .on_hover_text(
                        "Si la pantalla no se ve bien tras cambiar, revierte automáticamente en 12 segundos",
                    )
                    .changed();
            });

            Self::hint_label(
                ui,
                match current_mode {
                    DisplayApplyMode::FastVirtual => {
                        "Modo rápido activo: aplica resoluciones mediante escalado virtual CCD sin reiniciar el monitor."
                    }
                    DisplayApplyMode::CompatibleDriver => {
                        "Modo compatible activo: aplica modos nativos del driver gráfico (permite registrar resoluciones)."
                    }
                },
            );
        });

        if stretch_changed || confirm_changed {
            self.config.force_gpu_stretch_flag = force_stretch;
            self.config.confirm_resolution_change = confirm_safe;
            self.config.save();
        }

        if let Some(new_mode) = mode_changed {
            self.config.display_apply_mode = new_mode;
            self.config.save();
            self.missing_resolution = None;
            let text = match new_mode {
                DisplayApplyMode::FastVirtual => "Motor configurado: Rápido (Sin parpadeo)",
                DisplayApplyMode::CompatibleDriver => "Motor configurado: Compatible (Driver)",
            };
            self.set_status(text, StatusKind::Ready);
        }
    }

    /// 4. Ajuste de ventana sin bordes
    fn settings_window_section(&mut self, ui: &mut Ui) {
        let mut toggle_clicked = false;
        let selected_win_label = match self.selected_window() {
            Some(w) => {
                let mut s: String = w.title.chars().take(24).collect();
                if w.title.chars().count() > 24 {
                    s.push('…');
                }
                s
            }
            None => "Seleccionar ventana...".to_string(),
        };
        let is_borderless = self
            .selected_window()
            .and_then(|w| self.borderless_index(w))
            .is_some();
        let windows_snapshot: Vec<String> =
            self.candidate_windows.iter().map(|w| w.title.clone()).collect();
        let mut new_win_idx = self.selected_window_idx;
        let borderless_count = self.borderless_windows.len();

        Self::settings_section(ui, "Ventana sin bordes", |ui| {
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("window_selector")
                    .width(175.0_f32)
                    .selected_text(RichText::new(selected_win_label).size(11.0_f32))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut new_win_idx, 0, "Ninguna (no modificar ventanas)");
                        if windows_snapshot.is_empty() {
                            ui.label(Self::muted_label("No hay ventanas: pulsa Actualizar"));
                        }
                        for (i, title) in windows_snapshot.iter().enumerate() {
                            ui.selectable_value(&mut new_win_idx, i + 1, title);
                        }
                    });

                let label = if is_borderless {
                    "Restaurar bordes"
                } else {
                    "Quitar bordes"
                };
                if Self::animated_button(
                    ui,
                    "opt_borderless_btn",
                    label,
                    11.0_f32,
                    false,
                    is_borderless,
                    new_win_idx > 0,
                )
                .on_hover_text("Adapta (o restaura) únicamente la ventana seleccionada en su monitor actual")
                .clicked()
                {
                    toggle_clicked = true;
                }
            });

            if borderless_count > 0 {
                Self::hint_label(
                    ui,
                    format!(
                        "{} ventana(s) sin bordes en esta sesión. Ctrl+Alt+B alterna la ventana enfocada.",
                        borderless_count
                    ),
                );
            }
        });

        self.selected_window_idx = new_win_idx;
        if toggle_clicked {
            self.trigger_toggle_borderless(false);
        }
    }

    /// 5. Preferencias y aplicación
    fn settings_app_section(&mut self, ui: &mut Ui) {
        let mut restore_exit = self.config.restore_native_on_exit;
        let mut always_top = self.config.always_on_top;
        let mut restore_changed = false;
        let mut top_changed = false;
        let mut toggle_guide = false;
        let mut check_updates = false;
        let mut toggle_start_menu = false;
        let update_busy = self.update_checking || self.update_downloading;
        let show_guide = self.show_guide_modal;
        let in_start_menu = self.in_start_menu;
        let start_menu_busy = self.start_menu_busy;

        Self::settings_section(ui, "Aplicación", |ui| {
            ui.horizontal_wrapped(|ui| {
                restore_changed = ui
                    .checkbox(&mut restore_exit, Self::muted_label("Restaurar al salir"))
                    .on_hover_text("Al cerrar, devuelve a su resolución nativa cada monitor modificado")
                    .changed();

                top_changed = ui
                    .checkbox(&mut always_top, Self::muted_label("Siempre visible"))
                    .changed();
            });

            ui.horizontal_wrapped(|ui| {
                if Self::animated_button(ui, "opt_guide_btn", "Guía", 11.0_f32, false, show_guide, true)
                    .clicked()
                {
                    toggle_guide = true;
                }

                let check_label = if update_busy {
                    "Buscando..."
                } else {
                    "Buscar actualización"
                };
                if Self::animated_button(
                    ui,
                    "opt_check_update_btn",
                    check_label,
                    11.0_f32,
                    false,
                    false,
                    !update_busy,
                )
                .clicked()
                {
                    check_updates = true;
                }

                let start_menu_label = if start_menu_busy {
                    "Procesando..."
                } else if in_start_menu {
                    "Quitar de Inicio"
                } else {
                    "Añadir a Inicio"
                };
                if Self::animated_button(
                    ui,
                    "opt_start_menu_btn",
                    start_menu_label,
                    11.0_f32,
                    false,
                    in_start_menu,
                    !start_menu_busy,
                )
                .on_hover_text(
                    "Registra AspectShift en el Menú Inicio para que aparezca como Aplicación al buscar en Windows",
                )
                .clicked()
                {
                    toggle_start_menu = true;
                }
            });
        });

        if restore_changed || top_changed {
            self.config.restore_native_on_exit = restore_exit;
            self.config.always_on_top = always_top;
            self.config.save();
        }
        if top_changed {
            let level = if always_top {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            };
            ui.ctx().send_viewport_cmd(ViewportCommand::WindowLevel(level));
        }
        if toggle_guide {
            self.show_guide_modal = !self.show_guide_modal;
        }
        if check_updates {
            self.update_checking = true;
            self.update_manager.check_for_updates(ui.ctx().clone(), true);
        }
        if toggle_start_menu {
            self.trigger_toggle_start_menu();
        }
    }

    fn render_update_banner(&mut self, ui: &mut Ui) {
        if self.show_updated_modal {
            let mut close_banner = false;
            let mut open_gh = false;

            Frame::none()
                .fill(BG_CARD_ACTIVE)
                .stroke(Stroke::new(1.0_f32, STATUS_OK))
                .rounding(Rounding::same(6.0_f32))
                .inner_margin(Margin::symmetric(10.0_f32, 6.0_f32))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (dot_rect, _) =
                            ui.allocate_exact_size(Vec2::new(8.0_f32, 8.0_f32), Sense::hover());
                        ui.painter()
                            .circle_filled(dot_rect.center(), 3.2_f32, STATUS_OK);

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let (x_rect, x_resp) = ui.allocate_exact_size(
                                Vec2::new(18.0_f32, 18.0_f32),
                                Sense::click(),
                            );
                            if x_resp.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            let x_col = if x_resp.hovered() {
                                TEXT_PRIMARY
                            } else {
                                TEXT_MUTED
                            };
                            draw_cross(ui.painter(), x_rect.center(), 3.5_f32, x_col);
                            if x_resp.clicked() {
                                close_banner = true;
                            }

                            if Self::animated_button(
                                ui,
                                "banner_updated_gh_btn",
                                "Ver GitHub",
                                11.0_f32,
                                false,
                                false,
                                true,
                            )
                            .clicked()
                            {
                                open_gh = true;
                            }

                            // El texto usa el espacio sobrante y se recorta sin empujar los botones
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "Actualizado a v{} · Más info en GitHub",
                                            env!("CARGO_PKG_VERSION")
                                        ))
                                        .size(11.5_f32)
                                        .color(TEXT_PRIMARY),
                                    )
                                    .truncate(),
                                );
                            });
                        });
                    });
                });

            ui.add_space(6.0_f32);

            if open_gh {
                open_github_releases();
                self.show_updated_modal = false;
            } else if close_banner {
                self.show_updated_modal = false;
            }
        }

        let Some(info) = self.available_update.clone() else {
            return;
        };
        if self.dismissed_update_tag.as_deref() == Some(info.version_tag.as_str()) {
            return;
        }

        let mut start_download = false;
        let mut dismiss = false;

        Frame::none()
            .fill(BG_CARD_ACTIVE)
            .stroke(Stroke::new(1.0_f32, ACCENT))
            .rounding(Rounding::same(6.0_f32))
            .inner_margin(Margin::symmetric(10.0_f32, 6.0_f32))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (dot_rect, _) =
                        ui.allocate_exact_size(Vec2::new(8.0_f32, 8.0_f32), Sense::hover());
                    ui.painter()
                        .circle_filled(dot_rect.center(), 3.2_f32, ACCENT_SOFT);

                    let banner_text = format!("Nueva versión {} disponible", info.version_tag);

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (x_rect, x_resp) = ui.allocate_exact_size(
                            Vec2::new(18.0_f32, 18.0_f32),
                            Sense::click(),
                        );
                        if x_resp.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        let x_col = if x_resp.hovered() {
                            TEXT_PRIMARY
                        } else {
                            TEXT_MUTED
                        };
                        draw_cross(ui.painter(), x_rect.center(), 3.5_f32, x_col);
                        if x_resp.clicked() && !self.update_downloading {
                            dismiss = true;
                        }

                        let btn_label = if self.update_downloading {
                            "Descargando..."
                        } else {
                            "Actualizar"
                        };
                        if Self::animated_button(
                            ui,
                            "banner_update_btn",
                            btn_label,
                            11.0_f32,
                            true,
                            false,
                            !self.update_downloading,
                        )
                        .clicked()
                        {
                            start_download = true;
                        }

                        // El texto ocupa el espacio restante y se recorta en ventanas estrechas
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(banner_text)
                                        .size(11.5_f32)
                                        .color(TEXT_PRIMARY),
                                )
                                .truncate(),
                            );
                        });
                    });
                });
            });

        ui.add_space(6.0_f32);

        if dismiss {
            self.dismissed_update_tag = Some(info.version_tag);
        } else if start_download {
            self.update_downloading = true;
            self.status_text = format!("Descargando {}...", info.version_tag);
            self.status_kind = StatusKind::Ready;
            self.update_manager.download_release(ui.ctx().clone(), info);
        }
    }

    fn render_resolution_grid(&mut self, ui: &mut Ui) {
        // Se toma prestada la lista en caché para no clonarla en cada fotograma
        self.ensure_presets_cache();
        let presets = std::mem::take(&mut self.presets_cache);
        let active_mode = self
            .current_monitor()
            .map(|m| (m.current_mode.width, m.current_mode.height))
            .unwrap_or((0, 0));
        let native_size = self
            .current_monitor()
            .map(|m| (m.native_mode.width, m.native_mode.height));
        let fast_mode = self.config.display_apply_mode == DisplayApplyMode::FastVirtual;

        if presets.is_empty() {
            ui.add_space(12.0_f32);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new("Aún no hay resoluciones aquí")
                        .size(12.0_f32)
                        .color(TEXT_MUTED),
                );
                ui.label(
                    RichText::new("Guárdalas desde Opciones → Resolución personalizada")
                        .size(10.5_f32)
                        .color(TEXT_DIM),
                );
            });
        }

        // Suaviza la entrada de las tarjetas al cambiar de categoría
        let elapsed_cat = self.category_changed_at.elapsed().as_secs_f32();
        let cat_fade = if elapsed_cat < 0.20_f32 {
            ui.ctx().request_repaint();
            let t = (elapsed_cat / 0.20_f32).clamp(0.0_f32, 1.0_f32);
            0.35_f32 + 0.65_f32 * (1.0_f32 - (1.0_f32 - t).powi(2))
        } else {
            1.0_f32
        };

        let spacing = 8.0_f32;
        let avail_w = ui.available_width().max(120.0_f32);
        let min_card_w = 138.0_f32;
        let cols = ((avail_w + spacing) / (min_card_w + spacing))
            .floor()
            .clamp(1.0_f32, 4.0_f32) as usize;
        let card_w = ((avail_w - spacing * (cols as f32 - 1.0_f32)) / cols as f32)
            .floor()
            .max(100.0_f32);
        let card_h = 62.0_f32;

        let mut action_apply: Option<(u32, u32)> = None;
        let mut action_toggle_fav: Option<(u32, u32)> = None;
        let mut action_delete_custom: Option<(u32, u32)> = None;

        ui.scope(|ui| {
            ui.multiply_opacity(cat_fade);

            for row in presets.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = spacing;
                    for preset in row {
                        let is_active = active_mode == (preset.width, preset.height);
                        let is_fav = self.config.is_favorite(preset.width, preset.height);
                        let is_driver_ready = self
                            .current_monitor()
                            .map(|m| {
                                m.supported_resolutions
                                    .contains(&(preset.width, preset.height))
                            })
                            .unwrap_or(true);
                        let card_id = Id::new(("res_card", preset.width, preset.height));

                        let (rect, response) =
                            ui.allocate_exact_size(Vec2::new(card_w, card_h), Sense::click());

                        let hover_t = ui.ctx().animate_bool_with_time(
                            card_id.with("hover"),
                            response.hovered(),
                            0.20_f32,
                        );
                        let active_t = ui.ctx().animate_bool_with_time(
                            card_id.with("active"),
                            is_active,
                            0.26_f32,
                        );
                        let press_t = ui.ctx().animate_bool_with_time(
                            card_id.with("press"),
                            response.is_pointer_button_down_on(),
                            0.10_f32,
                        );

                        // Elevación en hover y asentamiento táctil al pulsar
                        let y_offset = -1.6_f32 * hover_t + 1.4_f32 * press_t;
                        let visual_rect = rect.translate(Vec2::new(0.0_f32, y_offset));

                        let star_rect = Rect::from_min_size(
                            Pos2::new(visual_rect.right() - 25.0_f32, visual_rect.top() + 6.0_f32),
                            Vec2::new(18.0_f32, 18.0_f32),
                        );
                        let del_rect = if preset.is_custom {
                            Some(Rect::from_min_size(
                                Pos2::new(
                                    visual_rect.right() - 45.0_f32,
                                    visual_rect.top() + 6.0_f32,
                                ),
                                Vec2::new(18.0_f32, 18.0_f32),
                            ))
                        } else {
                            None
                        };

                        let pointer_pos = response
                            .interact_pointer_pos()
                            .or_else(|| ui.ctx().pointer_hover_pos());
                        let star_hovered =
                            pointer_pos.map(|p| star_rect.contains(p)).unwrap_or(false);
                        let del_hovered = del_rect
                            .and_then(|r| pointer_pos.map(|p| r.contains(p)))
                            .unwrap_or(false);

                        if response.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }

                        if response.clicked() {
                            if star_hovered {
                                action_toggle_fav = Some((preset.width, preset.height));
                            } else if del_hovered {
                                action_delete_custom = Some((preset.width, preset.height));
                            } else {
                                action_apply = Some((preset.width, preset.height));
                            }
                        }

                        let painter = ui.painter_at(visual_rect.expand(3.0_f32));
                        let bg_hover = lerp_color(BG_CARD, BG_CARD_HOVER, hover_t);
                        let mut bg_fill = lerp_color(bg_hover, BG_CARD_ACTIVE, active_t);
                        if press_t > 0.01_f32 {
                            bg_fill = lerp_color(bg_fill, BG_PANEL, 0.20_f32 * press_t);
                        }

                        let border_hover = lerp_color(BORDER, BORDER_HOVER, hover_t);
                        let border_col = lerp_color(border_hover, ACCENT, active_t);
                        let border_w = 1.0_f32 + 0.5_f32 * active_t;

                        painter.rect(
                            visual_rect,
                            Rounding::same(7.0_f32),
                            bg_fill,
                            Stroke::new(border_w, border_col),
                        );

                        let res_label = format!("{} × {}", preset.width, preset.height);
                        let title_size = if card_w < 135.0_f32 { 13.5_f32 } else { 15.0_f32 };
                        painter.text(
                            Pos2::new(visual_rect.left() + 10.0_f32, visual_rect.top() + 17.0_f32),
                            Align2::LEFT_CENTER,
                            res_label,
                            FontId::new(title_size, FontFamily::Proportional),
                            TEXT_PRIMARY,
                        );

                        let star_col = if is_fav {
                            ACCENT_SOFT
                        } else if star_hovered {
                            TEXT_PRIMARY
                        } else {
                            lerp_color(Color32::TRANSPARENT, TEXT_DIM, hover_t)
                        };
                        if is_fav || hover_t > 0.05_f32 {
                            draw_star(&painter, star_rect.center(), 5.0_f32, is_fav, star_col);
                        }

                        if let Some(drect) = del_rect {
                            let dcol = if del_hovered {
                                STATUS_WARN
                            } else {
                                lerp_color(TEXT_DIM, TEXT_MUTED, hover_t)
                            };
                            draw_cross(&painter, drect.center(), 3.6_f32, dcol);
                        }

                        painter.text(
                            Pos2::new(visual_rect.left() + 10.0_f32, visual_rect.top() + 37.0_f32),
                            Align2::LEFT_CENTER,
                            &preset.tag,
                            FontId::new(10.5_f32, FontFamily::Proportional),
                            TEXT_DIM,
                        );

                        let aspect_col = lerp_color(TEXT_MUTED, ACCENT_SOFT, active_t);
                        painter.text(
                            Pos2::new(
                                visual_rect.right() - 10.0_f32,
                                visual_rect.top() + 37.0_f32,
                            ),
                            Align2::RIGHT_CENTER,
                            preset.aspect_label(),
                            FontId::new(10.5_f32, FontFamily::Proportional),
                            aspect_col,
                        );

                        // Barra inferior de proporción respecto a 16:9
                        let bar_outer = Rect::from_min_max(
                            Pos2::new(
                                visual_rect.left() + 10.0_f32,
                                visual_rect.bottom() - 9.0_f32,
                            ),
                            Pos2::new(
                                visual_rect.right() - 10.0_f32,
                                visual_rect.bottom() - 6.5_f32,
                            ),
                        );
                        painter.rect_filled(
                            bar_outer,
                            Rounding::same(1.5_f32),
                            Color32::from_rgb(20, 22, 28),
                        );

                        let base_ratio = preset.visual_bar_ratio();
                        let anim_ratio =
                            base_ratio + (1.0_f32 - base_ratio) * 0.05_f32 * hover_t;
                        let inner_w = bar_outer.width() * anim_ratio;
                        let bar_inner = Rect::from_min_size(
                            Pos2::new(bar_outer.center().x - inner_w * 0.5_f32, bar_outer.top()),
                            Vec2::new(inner_w, bar_outer.height()),
                        );
                        let bar_idle = lerp_color(TEXT_DIM, ACCENT_SOFT, hover_t);
                        let bar_col = lerp_color(bar_idle, STATUS_OK, active_t);
                        painter.rect_filled(bar_inner, Rounding::same(1.5_f32), bar_col);

                        let fits_panel = native_size
                            .map(|(nw, nh)| preset.width <= nw && preset.height <= nh)
                            .unwrap_or(true);
                        let tip = if is_driver_ready {
                            "Lista en el controlador gráfico — clic para aplicar"
                        } else if fast_mode && fits_panel {
                            "No registrada en el driver — se aplicará mediante escalado rápido virtual"
                        } else if fast_mode {
                            "Mayor que la nativa — requiere crearla en el driver gráfico"
                        } else {
                            "No registrada en el driver — clic para ver opción de crearla"
                        };
                        response.on_hover_text(tip);
                    }
                });
                ui.add_space(2.0_f32);
            }
        });

        self.presets_cache = presets;

        if let Some((w, h)) = action_toggle_fav {
            let added = self.config.toggle_favorite(w, h);
            self.config.save();
            self.presets_dirty = true;
            let text = if added {
                format!("Añadida {}×{} a Destacadas", w, h)
            } else {
                format!("Quitada {}×{} de Destacadas", w, h)
            };
            self.set_status(text, StatusKind::Ready);
        }

        if let Some((w, h)) = action_delete_custom {
            self.config.remove_custom_preset(w, h);
            self.config.save();
            self.presets_dirty = true;
            self.set_status(format!("Eliminada {}×{}", w, h), StatusKind::Ready);
        }

        if let Some((w, h)) = action_apply {
            self.trigger_apply_resolution(w, h);
        }
    }

    fn render_footer(&mut self, ui: &mut Ui) {
        let dot_col = match self.status_kind {
            StatusKind::Ready => TEXT_DIM,
            StatusKind::Success => STATUS_OK,
            StatusKind::Warning => STATUS_WARN,
            StatusKind::Error => STATUS_ERR,
        };
        let avail_w = ui.available_width();
        let show_hotkeys = self.missing_resolution.is_none()
            && avail_w > 460.0_f32
            && self.status_text.chars().count() < 34;

        let mut create_target: Option<(u32, u32)> = None;
        let mut open_panel = false;

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0_f32, 4.0_f32);

            let (dot_rect, _) =
                ui.allocate_exact_size(Vec2::new(8.0_f32, 14.0_f32), Sense::hover());
            ui.painter().circle_filled(dot_rect.center(), 3.2_f32, dot_col);

            ui.add(
                egui::Label::new(
                    RichText::new(&self.status_text)
                        .size(11.0_f32)
                        .color(TEXT_MUTED),
                )
                .wrap(),
            );

            if let Some((mw, mh)) = self.missing_resolution {
                if self.gpu_vendor == GpuVendor::Nvidia {
                    let label = if self.nvidia_busy {
                        "Creando...".to_string()
                    } else {
                        format!("Crear {}×{}", mw, mh)
                    };
                    if Self::animated_button(
                        ui,
                        "ftr_create_nv",
                        &label,
                        10.5_f32,
                        true,
                        false,
                        !self.nvidia_busy,
                    )
                    .clicked()
                    {
                        create_target = Some((mw, mh));
                    }
                }
                if Self::animated_button(
                    ui,
                    "ftr_open_panel",
                    "Panel GPU",
                    10.5_f32,
                    self.gpu_vendor != GpuVendor::Nvidia,
                    false,
                    true,
                )
                .clicked()
                {
                    open_panel = true;
                }
            } else if show_hotkeys {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new("Ctrl+Alt+S / N / B")
                            .size(10.5_f32)
                            .color(TEXT_DIM),
                    );
                });
            }
        });

        if let Some((w, h)) = create_target {
            self.trigger_create_nvidia_resolution(w, h);
        } else if open_panel {
            self.trigger_open_gpu_panel();
        }
    }

    /// Fondo oscuro que además captura los clics para que no lleguen a las tarjetas de debajo.
    fn modal_backdrop(ctx: &egui::Context, id: &str) {
        egui::Area::new(Id::new(id))
            .order(Order::Middle)
            .fixed_pos(Pos2::ZERO)
            .interactable(true)
            .show(ctx, |ui| {
                let screen = ctx.screen_rect();
                ui.allocate_rect(screen, Sense::click_and_drag());
                ui.painter().rect_filled(
                    screen,
                    Rounding::ZERO,
                    Color32::from_rgba_unmultiplied(0, 0, 0, 175),
                );
            });
    }

    fn render_confirm_modal(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.pending_confirm else {
            return;
        };

        let elapsed = pending.started_at.elapsed().as_secs_f32();
        if elapsed >= SAFE_CONFIRM_SECONDS {
            self.revert_pending_confirmation();
            return;
        }

        // Basta con despertar 4 veces por segundo para la cuenta atrás (no a 60 fps)
        ctx.request_repaint_after(Duration::from_millis(250));
        let remaining = (SAFE_CONFIRM_SECONDS - elapsed).ceil() as u32;

        Self::modal_backdrop(ctx, "confirm_modal_backdrop");

        let modal_w = (ctx.screen_rect().width() - 32.0_f32).clamp(260.0_f32, 340.0_f32);
        let mut keep_clicked = false;
        let mut revert_clicked = false;

        egui::Window::new("Confirmar cambio")
            .order(Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, 118.0_f32))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0_f32;
                ui.label(
                    RichText::new("¿Deseas conservar la resolución actual?")
                        .size(12.5_f32)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new(format!(
                        "Se restaurará la anterior automáticamente en {} s.",
                        remaining
                    ))
                    .size(11.5_f32)
                    .color(TEXT_MUTED),
                );

                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if Self::animated_button(
                            ui,
                            "confirm_keep_btn",
                            "Conservar",
                            11.5_f32,
                            true,
                            false,
                            true,
                        )
                        .clicked()
                        {
                            keep_clicked = true;
                        }

                        if Self::animated_button(
                            ui,
                            "confirm_revert_btn",
                            "Revertir",
                            11.5_f32,
                            false,
                            false,
                            true,
                        )
                        .clicked()
                        {
                            revert_clicked = true;
                        }
                    });
                });
            });

        if keep_clicked {
            self.pending_confirm = None;
        } else if revert_clicked {
            self.revert_pending_confirmation();
        }
    }

    fn render_guide_modal(&mut self, ctx: &egui::Context) {
        if !self.show_guide_modal {
            return;
        }

        Self::modal_backdrop(ctx, "guide_modal_backdrop");

        let modal_w = (ctx.screen_rect().width() - 32.0_f32).clamp(280.0_f32, 430.0_f32);
        let modal_h = (ctx.screen_rect().height() - 32.0_f32).clamp(240.0_f32, 310.0_f32);

        egui::Window::new("Guía rápida")
            .order(Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, modal_h))
            .show(ctx, |ui| {
                ScrollArea::vertical().show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0_f32;

                    ui.label(
                        RichText::new("1. Escalado a pantalla completa (GPU)")
                            .size(12.5_f32)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.label(
                        RichText::new(
                            "• NVIDIA: Panel NVIDIA → Ajustar tamaño y posición del escritorio → Pantalla completa → Realizar escalado en: GPU.\n• AMD: Adrenalin → Pantalla → Activar Escalado de GPU y Modo: Panel completo.",
                        )
                        .size(11.5_f32)
                        .color(TEXT_MUTED),
                    );

                    ui.separator();

                    ui.label(
                        RichText::new("2. Motor rápido y resoluciones personalizadas")
                            .size(12.5_f32)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.label(
                        RichText::new(
                            "En Opciones → Motor de cambio y seguridad puedes alternar entre Rápido (Sin parpadeo, escalado virtual CCD ideal para escritorio y ventanas sin bordes) y Compatible (Driver). Si un programa en pantalla completa exclusiva requiere un modo nativo del controlador, créalo desde NVIDIA o el panel de tu GPU.",
                        )
                        .size(11.5_f32)
                        .color(TEXT_MUTED),
                    );

                    ui.separator();

                    ui.label(
                        RichText::new("3. Atajos globales")
                            .size(12.5_f32)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.label(
                        RichText::new(
                            "Actúan sobre el monitor de la ventana enfocada.\n• Ctrl + Alt + S: Aplicar última resolución estirada.\n• Ctrl + Alt + N: Restaurar resolución nativa.\n• Ctrl + Alt + B: Quitar o restaurar bordes de la ventana enfocada.",
                        )
                        .size(11.5_f32)
                        .color(TEXT_MUTED),
                    );
                });

                ui.add_space(6.0_f32);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if Self::animated_button(
                        ui,
                        "modal_close_btn",
                        "Cerrar",
                        11.5_f32,
                        true,
                        false,
                        true,
                    )
                    .clicked()
                    {
                        self.show_guide_modal = false;
                    }
                });
            });
    }
}

impl eframe::App for AspectShiftApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Some(ev) = self.update_manager.poll() {
            match ev {
                UpdateEvent::CheckResult { manual, result } => {
                    self.update_checking = false;
                    match result {
                        Ok(Some(info)) => {
                            if manual {
                                self.dismissed_update_tag = None;
                            }
                            self.available_update = Some(info);
                        }
                        Ok(None) => {
                            if manual {
                                self.status_text = format!(
                                    "Ya tienes la última versión (v{})",
                                    env!("CARGO_PKG_VERSION")
                                );
                                self.status_kind = StatusKind::Success;
                            }
                        }
                        Err(err) => {
                            if manual {
                                self.status_text = err;
                                self.status_kind = StatusKind::Warning;
                            }
                        }
                    }
                }
                UpdateEvent::DownloadFinished(res) => {
                    self.update_downloading = false;
                    match res {
                        Ok(temp_exe) => match apply_downloaded_update(&temp_exe) {
                            Ok(()) => {
                                ctx.send_viewport_cmd(ViewportCommand::Close);
                            }
                            Err(err) => {
                                self.status_text = err;
                                self.status_kind = StatusKind::Error;
                            }
                        },
                        Err(err) => {
                            self.status_text = err;
                            self.status_kind = StatusKind::Warning;
                        }
                    }
                }
            }
        }

        self.poll_background_tasks();

        while let Some(action) = self.hotkey_listener.poll() {
            match action {
                HotkeyAction::ApplyFavoriteStretch => {
                    self.focus_hotkey_monitor();
                    let (w, h) = self.config.last_stretch_res;
                    self.trigger_apply_resolution(w, h);
                }
                HotkeyAction::RestoreNative => {
                    self.focus_hotkey_monitor();
                    self.trigger_restore_native();
                }
                HotkeyAction::ApplyWindowBorderless => {
                    self.trigger_toggle_borderless(true);
                }
            }
        }

        if self.last_mode_poll.elapsed() > Duration::from_secs(3) {
            self.refresh_live_modes();
            self.last_mode_poll = Instant::now();
        }

        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            if self.pending_confirm.is_some() {
                self.revert_pending_confirmation();
            } else if self.show_guide_modal {
                self.show_guide_modal = false;
            } else if self.show_updated_modal {
                self.show_updated_modal = false;
            } else if self.show_settings_page {
                self.show_settings_page = false;
            }
        }

        egui::TopBottomPanel::top("header_panel")
            .frame(Frame::none())
            .show(ctx, |ui| {
                self.render_header(ui);
            });

        egui::TopBottomPanel::bottom("footer_panel")
            .frame(
                Frame::none()
                    .fill(BG_PANEL)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .inner_margin(Margin::symmetric(12.0_f32, 6.0_f32)),
            )
            .show(ctx, |ui| {
                self.render_footer(ui);
            });

        egui::CentralPanel::default()
            .frame(
                Frame::none()
                    .fill(BG_DARK)
                    .inner_margin(Margin::symmetric(12.0_f32, 8.0_f32)),
            )
            .show(ctx, |ui| {
                self.render_update_banner(ui);

                if self.show_settings_page {
                    self.render_settings_page(ui);
                } else {
                    self.render_category_bar(ui);
                    ui.add_space(6.0_f32);

                    ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            self.render_resolution_grid(ui);
                        });
                }
            });

        self.render_confirm_modal(ctx);
        self.render_guide_modal(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Un cambio sin confirmar nunca debe quedarse aplicado al cerrar la aplicación
        if self.pending_confirm.is_some() {
            self.revert_pending_confirmation();
        }

        if self.config.restore_native_on_exit {
            let apply_mode = self.config.display_apply_mode;
            for mon in &self.monitors {
                if self.changed_devices.contains(&mon.device_name) {
                    let _ = restore_native(&mon.device_name, Some(mon.native_mode), apply_mode);
                }
            }
        }
    }
}
