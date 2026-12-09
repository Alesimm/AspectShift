<div align="center">
  <img src="assets/logo.png" alt="Logo de AspectShift" width="92" height="92" />
  <h1>AspectShift</h1>
  <p>
    Utilidad nativa, minimalista y portable para cambiar entre resoluciones y relaciones de aspecto en Windows (4:3, 5:4, 16:10 y 16:9).
  </p>
  <p>
    <a href="https://github.com/Alesimm/AspectShift/releases/latest">Descargar ejecutable (.exe)</a> •
    <a href="#sobre-este-proyecto">Sobre el proyecto</a> •
    <a href="#características">Características</a> •
    <a href="#atajos-de-teclado">Atajos</a> •
    <a href="#compilar-desde-el-código-fuente">Compilar</a>
  </p>
</div>

---

## Sobre este proyecto

**AspectShift** es un proyecto personal de código abierto que desarrollé para seguir aprendiendo sobre programación de escritorio nativa en **Rust** e interacción directa con la API de Windows (`Win32`), apoyándome en herramientas de **inteligencia artificial** como asistencia durante el desarrollo y refinamiento de la arquitectura.

La idea nació de querer contar con una herramienta ligera, rápida y portable para alternar entre la resolución panorámica nativa de un monitor y resoluciones con otra relación de aspecto (`4:3`, `5:4`, `16:10`), manteniendo el código limpio y compartible en mi portafolio de GitHub.

---

## Características

- **Cambio directo por monitor sin parpadeos innecesarios**: Utiliza la API moderna CCD (`QueryDisplayConfig` / `SetDisplayConfig` y modos virtuales `DESKTOP_IMAGE_INFO`) congelando la señal física del monitor y el resto de pantallas (con respaldo `ChangeDisplaySettingsExW`), evitando reinicios bruscos en otros monitores.
- **Interfaz minimalista y adaptable**: Cuadrícula responsive desde ventanas compactas (`340×340`) hasta escritorios amplios, con tipografía nativa del sistema, transiciones suaves y una página dedicada de **Opciones / Configuración** organizada por secciones para mantener la vista principal despejada.
- **Motor configurable en Opciones**: Permite elegir entre **Rápido (Sin parpadeo)** (escalado virtual CCD de Windows sin pantalla negra, ideal para escritorio y ventanas sin bordes) y **Compatible (Driver)** (modos registrados en el controlador para pantalla completa exclusiva), junto con `Escalado GPU` y `Confirmar cambio`.
- **100% portable**: Un único archivo ejecutable (`AspectShift.exe`, ~1.9 MB) sin instaladores ni dependencias externas. Guarda tus resoluciones favoritas y personalizadas en `%LOCALAPPDATA%\AspectShift\aspectshift_config.json` para mantener limpio el Escritorio.
- **Soporte multipantalla y tasas de refresco (`Hz`)**: Detecta pantallas conectadas, resolución nativa y frecuencias registradas por el controlador gráfico.
- **Creación directa de resoluciones personalizadas (NVIDIA) y acceso rápido a Panel GPU**: Si usas NVIDIA, permite registrar resoluciones directamente desde la app vía `nvapi64.dll`; en AMD o Intel muestra acceso directo al panel gráfico correspondiente cuando falta un modo.
- **Confirmación de seguridad opcional y ventana siempre visible**: Desde **Opciones** puedes activar *Confirmar cambio* (revierte automáticamente tras 12 segundos si no confirmas) o mantener la ventana *Siempre visible* sobre otras aplicaciones.
- **Aviso flotante en pantalla adaptado a DPI**: Muestra brevemente la resolución aplicada en la parte superior del monitor correspondiente sin robar foco ni bloquear clics.
- **Ajuste opcional de ventana sin bordes (reversible)**: Desde **Opciones** puedes elegir manualmente una ventana específica (o usar `Ctrl+Alt+B` sobre la ventana enfocada) para quitarle bordes y adaptarla a su propio monitor actual; vuelve a pulsar el botón o el atajo para restaurar sus bordes y posición originales.
- **Atajos globales**: Hilo nativo de bajo consumo mediante `RegisterHotKey` con detección de conflictos.
- **Actualizaciones integradas desde GitHub Releases**: Comprueba al iniciar y periódicamente cada 30 minutos en segundo plano (0% CPU en reposo) si existe una versión más nueva, permitiendo renovarse con un clic vía `WinHTTP` nativo. La descarga se verifica con **SHA-256** y el ejecutable se reemplaza sin scripts intermedios (compatible con rutas con acentos, `ñ` o símbolos), restaurando la versión anterior si algo falla.

---

## Atajos de teclado

| Combinación | Acción |
| :--- | :--- |
| `Ctrl + Alt + S` | Aplica la última resolución no nativa utilizada en el monitor de la ventana enfocada |
| `Ctrl + Alt + N` | Restaura la resolución nativa del monitor de la ventana enfocada |
| `Ctrl + Alt + B` | Quita (o restaura) los bordes de la ventana enfocada dentro de su propio monitor |

---

## Uso rápido

1. Descarga `AspectShift.exe` desde la sección [**Releases**](https://github.com/Alesimm/AspectShift/releases/latest).
2. Ejecútalo directamente desde cualquier carpeta o desde el escritorio (no requiere instalación).
3. Haz clic sobre cualquier tarjeta para cambiar la resolución al instante o abre **Opciones** para:
   - Elegir monitor y frecuencia (`Hz`).
   - Ingresar y guardar resoluciones personalizadas (`Ancho × Alto`).
   - Abrir **Motor de cambio y seguridad** para elegir entre **Rápido (Sin parpadeo)** o **Compatible (Driver)**, o activar `Escalado GPU` y `Confirmar cambio`.
   - Adaptar manualmente una ventana específica a modo sin bordes o activar `Restaurar al salir`.

> **Nota sobre escalado a pantalla completa:** Para evitar franjas negras al usar resoluciones `4:3` o `5:4`, asegúrate de habilitar el escalado a pantalla completa por GPU en el panel de tu tarjeta gráfica (NVIDIA / AMD). Si una resolución personalizada no aparece registrada de fábrica en el controlador, agrégala una sola vez en dicho panel.

---

## Estructura del código fuente

```text
AspectShift/
├── assets/                  # Icono multi-resolución (.ico), logo PNG y búfer RGBA
├── scripts/
│   └── generate_assets.py   # Generador del icono geométrico en Python (Pillow)
├── src/
│   ├── main.rs              # Punto de entrada Win32, barra oscura DWM y ventana principal
│   ├── app.rs               # Interfaz adaptable, tipografía, paleta y animaciones
│   ├── display.rs           # Motor híbrido CCD (SetDisplayConfig) y respaldo Win32 GDI
│   ├── custom_res.rs        # Creación directa en NVIDIA (nvapi64.dll) y acceso a Panel GPU
│   ├── window_stretch.rs    # Utilidad opcional de ajuste sin bordes por ventana
│   ├── toast.rs             # Notificación flotante minimalista en pantalla
│   ├── updater.rs           # Comprobación y renovación automática vía WinHTTP
│   ├── integration.rs       # Registro de acceso directo como aplicación en Menú Inicio
│   ├── hotkeys.rs           # Escucha de atajos globales en segundo plano
│   ├── presets.rs           # Catálogo de resoluciones y cálculo de proporción
│   └── config.rs            # Persistencia en %LOCALAPPDATA%\AspectShift\aspectshift_config.json
├── build.rs                 # Incrustación del icono y metadatos en el binario
├── Cargo.toml               # Manifiesto y dependencias de Rust
└── LICENSE                  # Licencia MIT
```

---

## Compilar desde el código fuente

Requisitos en Windows:
- [Rust](https://rustup.rs/) (`stable-x86_64-pc-windows-gnu` o `stable-x86_64-pc-windows-msvc`)

```powershell
git clone https://github.com/Alesimm/AspectShift.git
cd AspectShift
cargo build --release
```

El ejecutable final se genera en `target\release\AspectShift.exe`.

---

## Licencia

Proyecto publicado bajo licencia **MIT**. Consulta el archivo [LICENSE](LICENSE) para más detalles.
