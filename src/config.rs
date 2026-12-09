use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::presets::{PresetCategory, ResolutionPreset};

/// Límites aceptados para resoluciones guardadas o introducidas por el usuario.
pub const MIN_WIDTH: u32 = 640;
pub const MAX_WIDTH: u32 = 7680;
pub const MIN_HEIGHT: u32 = 480;
pub const MAX_HEIGHT: u32 = 4320;

/// Comprueba que una resolución esté dentro del rango soportado por la aplicación.
pub fn is_valid_resolution(width: u32, height: u32) -> bool {
    (MIN_WIDTH..=MAX_WIDTH).contains(&width) && (MIN_HEIGHT..=MAX_HEIGHT).contains(&height)
}

/// Estrategia de aplicación de resolución en Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DisplayApplyMode {
    #[default]
    FastVirtual,
    CompatibleDriver,
}

/// Entrada de resolución personalizada guardada por el usuario.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomPresetEntry {
    pub width: u32,
    pub height: u32,
    pub label: String,
}

/// Configuración persistente y portable almacenada en `aspectshift_config.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub favorites: Vec<(u32, u32)>,
    pub custom_presets: Vec<CustomPresetEntry>,
    pub last_stretch_res: (u32, u32),
    pub display_apply_mode: DisplayApplyMode,
    pub force_gpu_stretch_flag: bool,
    pub restore_native_on_exit: bool,
    pub always_on_top: bool,
    pub confirm_resolution_change: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            favorites: vec![
                (1440, 1080),
                (1280, 960),
                (1280, 1024),
                (1350, 1080),
                (1280, 1080),
                (1152, 864),
                (1024, 768),
                (1680, 1050),
                (1920, 1080),
            ],
            custom_presets: Vec::new(),
            last_stretch_res: (1440, 1080),
            display_apply_mode: DisplayApplyMode::FastVirtual,
            force_gpu_stretch_flag: true,
            restore_native_on_exit: false,
            always_on_top: false,
            confirm_resolution_change: false,
        }
    }
}

impl AppConfig {
    /// Resuelve (una sola vez) la ruta del JSON dentro de `%LOCALAPPDATA%\AspectShift` para no ensuciar el Escritorio.
    pub fn config_path() -> &'static Path {
        static PATH: OnceLock<PathBuf> = OnceLock::new();
        PATH.get_or_init(|| {
            let dir = ["LOCALAPPDATA", "APPDATA"]
                .iter()
                .find_map(std::env::var_os)
                .map(|base| PathBuf::from(base).join("AspectShift"))
                .unwrap_or_else(std::env::temp_dir);
            let _ = fs::create_dir_all(&dir);
            dir.join("aspectshift_config.json")
        })
    }

    /// Carga la configuración desde disco o devuelve los valores predeterminados.
    pub fn load() -> Self {
        Self::load_from(Self::config_path())
    }

    /// Carga desde una ruta concreta; si el JSON está dañado conserva una copia `.bak` antes de reiniciarlo.
    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => match serde_json::from_str::<AppConfig>(&raw) {
                Ok(cfg) => cfg.sanitized(),
                Err(_) => {
                    let _ = fs::copy(path, path.with_extension("json.bak"));
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        }
    }

    /// Guarda el estado actual de forma legible en disco.
    pub fn save(&self) {
        let _ = self.save_to(Self::config_path());
    }

    /// Escritura atómica: primero a un `.tmp` y luego se reemplaza, evitando JSON truncados si se corta la luz.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, path).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }

    /// Descarta valores fuera de rango o duplicados que pudieran venir de un JSON editado a mano.
    fn sanitized(mut self) -> Self {
        let mut seen = Vec::with_capacity(self.favorites.len());
        self.favorites.retain(|&(w, h)| {
            let keep = is_valid_resolution(w, h) && !seen.contains(&(w, h));
            seen.push((w, h));
            keep
        });

        let mut seen_custom: Vec<(u32, u32)> = Vec::new();
        self.custom_presets.retain(|p| {
            let key = (p.width, p.height);
            let keep = is_valid_resolution(p.width, p.height) && !seen_custom.contains(&key);
            seen_custom.push(key);
            keep
        });
        for p in &mut self.custom_presets {
            if p.label.trim().is_empty() {
                p.label = "Personalizada".to_string();
            }
        }

        let (w, h) = self.last_stretch_res;
        if !is_valid_resolution(w, h) {
            self.last_stretch_res = Self::default().last_stretch_res;
        }
        self
    }

    pub fn is_favorite(&self, width: u32, height: u32) -> bool {
        self.favorites.contains(&(width, height))
    }

    /// Alterna una resolución en Destacadas; devuelve `true` si quedó añadida. No guarda en disco.
    pub fn toggle_favorite(&mut self, width: u32, height: u32) -> bool {
        if let Some(pos) = self.favorites.iter().position(|&x| x == (width, height)) {
            self.favorites.remove(pos);
            false
        } else {
            self.favorites.push((width, height));
            true
        }
    }

    /// Añade o renombra una resolución personalizada y la marca como destacada. No guarda en disco.
    pub fn add_custom_preset(&mut self, width: u32, height: u32, label: Option<String>) {
        let tag = label
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Personalizada".to_string());

        if let Some(existing) = self
            .custom_presets
            .iter_mut()
            .find(|p| p.width == width && p.height == height)
        {
            existing.label = tag;
        } else {
            self.custom_presets.push(CustomPresetEntry {
                width,
                height,
                label: tag,
            });
        }

        if !self.is_favorite(width, height) {
            self.favorites.push((width, height));
        }
    }

    /// Elimina una resolución personalizada (y su marca de destacada). No guarda en disco.
    pub fn remove_custom_preset(&mut self, width: u32, height: u32) {
        self.custom_presets
            .retain(|p| !(p.width == width && p.height == height));
        self.favorites.retain(|&f| f != (width, height));
    }

    pub fn custom_as_presets(&self) -> Vec<ResolutionPreset> {
        self.custom_presets
            .iter()
            .map(|c| ResolutionPreset {
                width: c.width,
                height: c.height,
                tag: c.label.clone(),
                category: PresetCategory::Custom,
                is_custom: true,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aspectshift_test_{}_{}",
            name,
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir.join("aspectshift_config.json")
    }

    #[test]
    fn config_deserializes_legacy_json_with_default_apply_mode() {
        let legacy = r#"{"last_stretch_res":[1440,1080],"force_gpu_stretch_flag":true}"#;
        let cfg: AppConfig =
            serde_json::from_str(legacy).expect("Un JSON previo debe cargarse sin fallos");
        assert_eq!(cfg.display_apply_mode, DisplayApplyMode::FastVirtual);
        assert_eq!(cfg.last_stretch_res, (1440, 1080));
        assert!(cfg.force_gpu_stretch_flag);
    }

    #[test]
    fn toggle_and_custom_presets_keep_favorites_consistent() {
        let mut cfg = AppConfig {
            favorites: Vec::new(),
            ..AppConfig::default()
        };
        assert!(cfg.toggle_favorite(1280, 960));
        assert!(cfg.is_favorite(1280, 960));
        assert!(!cfg.toggle_favorite(1280, 960));
        assert!(!cfg.is_favorite(1280, 960));

        cfg.add_custom_preset(1500, 1000, Some("  ".into()));
        assert_eq!(cfg.custom_presets[0].label, "Personalizada");
        assert!(cfg.is_favorite(1500, 1000));
        cfg.add_custom_preset(1500, 1000, Some("Mía".into()));
        assert_eq!(cfg.custom_presets.len(), 1);
        assert_eq!(cfg.custom_presets[0].label, "Mía");

        cfg.remove_custom_preset(1500, 1000);
        assert!(cfg.custom_presets.is_empty());
        assert!(!cfg.is_favorite(1500, 1000));
    }

    #[test]
    fn save_and_load_roundtrip_is_atomic() {
        let path = temp_config_path("roundtrip");
        let mut cfg = AppConfig::default();
        cfg.last_stretch_res = (1280, 1024);
        cfg.always_on_top = true;
        cfg.save_to(&path).expect("debe guardarse");
        assert!(!path.with_extension("json.tmp").exists());

        let loaded = AppConfig::load_from(&path);
        assert_eq!(loaded.last_stretch_res, (1280, 1024));
        assert!(loaded.always_on_top);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn corrupt_json_is_backed_up_and_defaults_are_used() {
        let path = temp_config_path("corrupt");
        fs::write(&path, "{ esto no es json").unwrap();
        let loaded = AppConfig::load_from(&path);
        assert_eq!(loaded.last_stretch_res, AppConfig::default().last_stretch_res);
        assert!(path.with_extension("json.bak").exists());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn sanitize_drops_invalid_and_duplicate_entries() {
        let raw = r#"{
            "favorites": [[1440,1080],[1440,1080],[0,0],[99999,1080]],
            "custom_presets": [{"width":10,"height":10,"label":"x"},{"width":1500,"height":1000,"label":""}],
            "last_stretch_res": [0, 0]
        }"#;
        let cfg = serde_json::from_str::<AppConfig>(raw).unwrap().sanitized();
        assert_eq!(cfg.favorites, vec![(1440, 1080)]);
        assert_eq!(cfg.custom_presets.len(), 1);
        assert_eq!(cfg.custom_presets[0].label, "Personalizada");
        assert_eq!(cfg.last_stretch_res, (1440, 1080));
    }
}
