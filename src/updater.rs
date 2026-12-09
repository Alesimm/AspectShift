use std::ffi::c_void;
use std::fs;
use std::mem::zeroed;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};
use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

const GITHUB_LATEST_URL: &str = "https://api.github.com/repos/Alesimm/AspectShift/releases/latest";
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const AUTO_CHECK_INTERVAL: Duration = Duration::from_secs(1800);
/// Límite de seguridad para respuestas HTTP (el ejecutable pesa ~2 MB).
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub version_tag: String,
    pub download_url: String,
    pub expected_size: u64,
    pub sha256: Option<[u8; 32]>,
}

#[derive(Debug, Clone)]
pub enum UpdateEvent {
    CheckResult {
        manual: bool,
        result: Result<Option<ReleaseInfo>, String>,
    },
    DownloadFinished(Result<PathBuf, String>),
}

#[derive(Deserialize)]
struct GitHubReleaseApi {
    tag_name: String,
    assets: Vec<GitHubAssetApi>,
}

#[derive(Deserialize)]
struct GitHubAssetApi {
    name: String,
    size: u64,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn parse_semver(tag: &str) -> Option<(u32, u32, u32)> {
    let clean = tag.trim().trim_start_matches(['v', 'V']);
    let clean = clean.split(['-', '+']).next().unwrap_or(clean);
    let mut parts = clean.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((major, minor, patch))
}

fn is_newer_version(remote_tag: &str, current_version: &str) -> bool {
    match (parse_semver(remote_tag), parse_semver(current_version)) {
        (Some(r), Some(c)) => r > c,
        _ => false,
    }
}

/// Interpreta el campo `digest` de GitHub (`sha256:<64 hex>`).
fn parse_sha256_digest(digest: &str) -> Option<[u8; 32]> {
    let hex = digest.trim().strip_prefix("sha256:")?;
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// SHA-256 compacto (FIPS 180-4) para verificar la descarga sin dependencias externas.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for block in msg.chunks_exact(64) {
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(v);
        }
    }

    let mut out = [0u8; 32];
    for (chunk, v) in out.chunks_exact_mut(4).zip(h) {
        chunk.copy_from_slice(&v.to_be_bytes());
    }
    out
}

/// Cierra automáticamente un handle de WinHTTP al salir de alcance.
struct InternetHandle(*mut c_void);

impl Drop for InternetHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Realiza una petición HTTPS GET nativa mediante WinHTTP (usa TLS del sistema y sigue redirecciones).
fn winhttp_get(url: &str) -> Result<Vec<u8>, String> {
    let user_agent = to_wide_null(&format!("AspectShift/{}", CURRENT_VERSION));
    let url_wide: Vec<u16> = url.encode_utf16().collect();

    unsafe {
        let mut host_buf = [0u16; 256];
        let mut path_buf = [0u16; 2048];
        let mut comps: URL_COMPONENTS = zeroed();
        comps.dwStructSize = std::mem::size_of::<URL_COMPONENTS>() as u32;
        comps.lpszHostName = host_buf.as_mut_ptr();
        comps.dwHostNameLength = host_buf.len() as u32;
        comps.lpszUrlPath = path_buf.as_mut_ptr();
        comps.dwUrlPathLength = path_buf.len() as u32;

        if WinHttpCrackUrl(url_wide.as_ptr(), url_wide.len() as u32, 0, &mut comps) == 0 {
            return Err("URL de actualización inválida.".to_string());
        }

        let host_len = (comps.dwHostNameLength as usize).min(host_buf.len());
        let path_len = (comps.dwUrlPathLength as usize).min(path_buf.len());
        let mut host_w = host_buf[..host_len].to_vec();
        host_w.push(0);
        let mut path_w = path_buf[..path_len].to_vec();
        path_w.push(0);

        let session = InternetHandle(WinHttpOpen(
            user_agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            null(),
            null(),
            0,
        ));
        if session.0.is_null() {
            return Err("No se pudo iniciar la sesión de red.".to_string());
        }

        let _ = WinHttpSetTimeouts(session.0, 5000, 7000, 10000, 20000);
        let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS;
        let _ = WinHttpSetOption(
            session.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            &redirect_policy as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );

        let connect = InternetHandle(WinHttpConnect(session.0, host_w.as_ptr(), comps.nPort, 0));
        if connect.0.is_null() {
            return Err("No se pudo conectar con GitHub. Revisa tu conexión.".to_string());
        }

        let verb = to_wide_null("GET");
        let flags = if comps.nPort == 443 {
            WINHTTP_FLAG_SECURE
        } else {
            0
        };
        let request = InternetHandle(WinHttpOpenRequest(
            connect.0,
            verb.as_ptr(),
            path_w.as_ptr(),
            null(),
            null(),
            null_mut(),
            flags,
        ));
        if request.0.is_null() {
            return Err("No se pudo crear la solicitud HTTPS.".to_string());
        }

        let sent = WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0);
        if sent == 0 || WinHttpReceiveResponse(request.0, null_mut()) == 0 {
            return Err("Sin respuesta del servidor de GitHub. Revisa tu conexión.".to_string());
        }

        let mut status_code: u32 = 0;
        let mut status_size = std::mem::size_of::<u32>() as u32;
        let header_ok = WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            &mut status_code as *mut u32 as *mut _,
            &mut status_size,
            null_mut(),
        );
        if header_ok == 0 {
            return Err("Respuesta de GitHub no válida.".to_string());
        }
        match status_code {
            200 => {}
            403 | 429 => {
                return Err("GitHub limitó las consultas temporalmente. Inténtalo más tarde.".to_string())
            }
            404 => return Err("No se encontró el lanzamiento en GitHub.".to_string()),
            other => return Err(format!("GitHub devolvió código HTTP {}.", other)),
        }

        let mut body = Vec::new();
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(request.0, &mut avail) == 0 {
                return Err("La conexión se interrumpió durante la descarga.".to_string());
            }
            if avail == 0 {
                break;
            }
            if body.len() + avail as usize > MAX_BODY_BYTES {
                return Err("La respuesta del servidor es demasiado grande.".to_string());
            }
            let start = body.len();
            body.resize(start + avail as usize, 0);
            let mut downloaded: u32 = 0;
            if WinHttpReadData(
                request.0,
                body[start..].as_mut_ptr() as *mut _,
                avail,
                &mut downloaded,
            ) == 0
            {
                return Err("La conexión se interrumpió durante la descarga.".to_string());
            }
            body.truncate(start + downloaded as usize);
            if downloaded == 0 {
                break;
            }
        }

        Ok(body)
    }
}

/// Consulta la última versión en GitHub y devuelve `Some(ReleaseInfo)` solo si es más reciente.
fn fetch_latest_release() -> Result<Option<ReleaseInfo>, String> {
    let data = winhttp_get(GITHUB_LATEST_URL)?;
    let release: GitHubReleaseApi = serde_json::from_slice(&data)
        .map_err(|_| "No se pudo leer la respuesta de versión.".to_string())?;

    if !is_newer_version(&release.tag_name, CURRENT_VERSION) {
        return Ok(None);
    }

    let asset = release
        .assets
        .into_iter()
        .find(|a| a.name.eq_ignore_ascii_case("AspectShift.exe"))
        .ok_or_else(|| "El nuevo lanzamiento no incluye ejecutable.".to_string())?;

    Ok(Some(ReleaseInfo {
        version_tag: release.tag_name,
        download_url: asset.browser_download_url,
        expected_size: asset.size,
        sha256: asset.digest.as_deref().and_then(parse_sha256_digest),
    }))
}

/// Valida que los bytes descargados sean el ejecutable esperado (cabecera PE, tamaño y SHA-256).
fn validate_download(bytes: &[u8], info: &ReleaseInfo) -> Result<(), String> {
    if bytes.len() < 512_000 || !bytes.starts_with(b"MZ") {
        return Err("El archivo descargado no es un ejecutable válido.".to_string());
    }
    if info.expected_size > 0 && bytes.len() as u64 != info.expected_size {
        return Err("La descarga quedó incompleta.".to_string());
    }
    if let Some(expected) = info.sha256 {
        if sha256(bytes) != expected {
            return Err("La firma SHA-256 de la descarga no coincide; se descartó.".to_string());
        }
    }
    Ok(())
}

/// Gestiona comprobaciones y descargas en segundo plano sin bloquear la interfaz.
pub struct UpdateManager {
    tx: mpsc::Sender<UpdateEvent>,
    rx: Receiver<UpdateEvent>,
}

impl UpdateManager {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self { tx, rx }
    }

    pub fn poll(&self) -> Option<UpdateEvent> {
        self.rx.try_recv().ok()
    }

    /// Inicia una comprobación al abrir y repite cada 30 minutos con 0% de CPU en reposo.
    pub fn start_periodic_checks(&self, ctx: egui::Context) {
        let tx = self.tx.clone();
        thread::Builder::new()
            .name("aspectshift-update-poller".to_string())
            .spawn(move || {
                // Primera comprobación al iniciar la aplicación
                let initial = fetch_latest_release();
                let _ = tx.send(UpdateEvent::CheckResult {
                    manual: false,
                    result: initial,
                });
                ctx.request_repaint();

                loop {
                    thread::sleep(AUTO_CHECK_INTERVAL);
                    let res = fetch_latest_release();
                    if let Ok(Some(info)) = res {
                        if tx
                            .send(UpdateEvent::CheckResult {
                                manual: false,
                                result: Ok(Some(info)),
                            })
                            .is_err()
                        {
                            break;
                        }
                        // Solo despierta la interfaz si realmente apareció una nueva versión
                        ctx.request_repaint();
                    }
                }
            })
            .ok();
    }

    /// Consulta manualmente en segundo plano la última versión publicada en GitHub Releases.
    pub fn check_for_updates(&self, ctx: egui::Context, manual: bool) {
        let tx = self.tx.clone();
        thread::Builder::new()
            .name("aspectshift-update-check".to_string())
            .spawn(move || {
                let res = fetch_latest_release();
                let _ = tx.send(UpdateEvent::CheckResult {
                    manual,
                    result: res,
                });
                ctx.request_repaint();
            })
            .ok();
    }

    /// Descarga el nuevo ejecutable en `%TEMP%` y verifica tamaño, cabecera PE y SHA-256.
    pub fn download_release(&self, ctx: egui::Context, info: ReleaseInfo) {
        let tx = self.tx.clone();
        thread::Builder::new()
            .name("aspectshift-update-dl".to_string())
            .spawn(move || {
                let res = (|| -> Result<PathBuf, String> {
                    let bytes = winhttp_get(&info.download_url)?;
                    validate_download(&bytes, &info)?;

                    let temp_path = std::env::temp_dir()
                        .join(format!("AspectShift_update_{}.exe", std::process::id()));
                    fs::write(&temp_path, &bytes)
                        .map_err(|e| format!("No se pudo guardar la actualización: {}", e))?;
                    Ok(temp_path)
                })();

                let _ = tx.send(UpdateEvent::DownloadFinished(res));
                ctx.request_repaint();
            })
            .ok();
    }
}

/// Ruta de respaldo junto al ejecutable actual (`<nombre>.old.exe`).
fn backup_path_for(exe: &Path) -> PathBuf {
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "AspectShift".to_string());
    exe.with_file_name(format!("{}.old.exe", stem))
}

fn permission_hint(err: &std::io::Error) -> String {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        "Sin permisos para reemplazar el ejecutable en esta carpeta. Muévelo a una carpeta de usuario o descarga la versión manualmente.".to_string()
    } else {
        format!("No se pudo reemplazar el ejecutable: {}", err)
    }
}

/// Sustituye el `.exe` en uso sin scripts: lo renombra a `.old.exe`, copia la versión nueva y la abre.
/// Si algo falla, restaura el ejecutable original para no dejar la aplicación rota.
pub fn apply_downloaded_update(temp_exe: &Path) -> Result<(), String> {
    let current_exe = std::env::current_exe()
        .map_err(|_| "No se pudo determinar la ruta del ejecutable actual.".to_string())?;
    let backup = backup_path_for(&current_exe);

    let _ = fs::remove_file(&backup);
    // Windows permite renombrar un ejecutable en uso dentro del mismo volumen
    fs::rename(&current_exe, &backup).map_err(|e| permission_hint(&e))?;

    if let Err(e) = fs::copy(temp_exe, &current_exe) {
        let _ = fs::remove_file(&current_exe);
        let _ = fs::rename(&backup, &current_exe);
        return Err(permission_hint(&e));
    }

    let spawned = Command::new(&current_exe)
        .args(["--updated", "--wait-pid", &std::process::id().to_string()])
        .spawn();
    if let Err(e) = spawned {
        let _ = fs::remove_file(&current_exe);
        let _ = fs::rename(&backup, &current_exe);
        return Err(format!("No se pudo iniciar la nueva versión: {}", e));
    }

    let _ = fs::remove_file(temp_exe);
    Ok(())
}

/// Espera (con límite) a que termine el proceso anterior para liberar atajos y archivos.
pub fn wait_for_process_exit(pid: u32, timeout: Duration) {
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !handle.is_null() {
            let _ = WaitForSingleObject(handle, timeout.as_millis().min(u32::MAX as u128) as u32);
            CloseHandle(handle);
        }
    }
}

/// Elimina el ejecutable de respaldo que dejó una actualización previa (si existe).
pub fn cleanup_previous_update() {
    let Ok(current_exe) = std::env::current_exe() else {
        return;
    };
    let backup = backup_path_for(&current_exe);
    for _ in 0..5 {
        if !backup.exists() || fs::remove_file(&backup).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// Abre la página del último lanzamiento en GitHub usando el navegador predeterminado.
pub fn open_github_releases() {
    let _ = Command::new("cmd")
        .args([
            "/C",
            "start",
            "",
            "https://github.com/Alesimm/AspectShift/releases/latest",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{:02x}", b)).collect()
    }

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_version("v1.2.1", "1.2.0"));
        assert!(is_newer_version("v2.0.0", "1.2.0"));
        assert!(!is_newer_version("v1.2.0", "1.2.0"));
        assert!(!is_newer_version("v1.1.0", "1.2.0"));
    }

    #[test]
    fn semver_handles_suffixes_and_short_tags() {
        assert_eq!(parse_semver("v2"), Some((2, 0, 0)));
        assert_eq!(parse_semver("V1.6"), Some((1, 6, 0)));
        assert_eq!(parse_semver("v1.6.0-beta.1"), Some((1, 6, 0)));
        assert_eq!(parse_semver("1.6.0+build5"), Some((1, 6, 0)));
        assert_eq!(parse_semver("version"), None);
        assert!(!is_newer_version("basura", "1.0.0"));
    }

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Mensaje de 56 bytes: fuerza un segundo bloque de relleno
        assert_eq!(
            hex(&sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn digest_parsing_accepts_only_sha256_hex() {
        let d = parse_sha256_digest(
            "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        )
        .expect("digest válido");
        assert_eq!(d, sha256(b""));
        assert!(parse_sha256_digest("sha1:abcd").is_none());
        assert!(parse_sha256_digest("sha256:zz").is_none());
    }

    #[test]
    fn validate_download_rejects_mismatched_hash_and_size() {
        let mut bytes = vec![0u8; 600_000];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        let mut info = ReleaseInfo {
            version_tag: "v9.9.9".into(),
            download_url: String::new(),
            expected_size: bytes.len() as u64,
            sha256: Some(sha256(&bytes)),
        };
        assert!(validate_download(&bytes, &info).is_ok());
        info.sha256 = Some([0u8; 32]);
        assert!(validate_download(&bytes, &info).is_err());
        info.sha256 = None;
        info.expected_size = 1;
        assert!(validate_download(&bytes, &info).is_err());
        assert!(validate_download(b"MZ", &info).is_err());
    }

    #[test]
    fn backup_path_keeps_folder_and_special_characters() {
        let exe = PathBuf::from(r"C:\Users\José Ñandú\100% Utilidades & más\AspectShift.exe");
        assert_eq!(
            backup_path_for(&exe),
            PathBuf::from(r"C:\Users\José Ñandú\100% Utilidades & más\AspectShift.old.exe")
        );
    }

    #[test]
    #[ignore = "requiere conexión a internet"]
    fn winhttp_fetches_github_latest_release() {
        let data = winhttp_get(GITHUB_LATEST_URL).expect("WinHTTP GET should succeed");
        let parsed: GitHubReleaseApi =
            serde_json::from_slice(&data).expect("GitHub API JSON should parse");
        assert!(!parsed.tag_name.is_empty());
        assert!(parsed
            .assets
            .iter()
            .any(|a| a.name.eq_ignore_ascii_case("AspectShift.exe")));
    }
}
