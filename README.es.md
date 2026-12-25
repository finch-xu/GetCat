<div align="right">
<a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.fr.md">Français</a> · <a href="README.de.md">Deutsch</a> · <b>Español</b>
</div>

<div align="center">

<img src="crates/getcat-app/assets/logo/getcat.png" width="128" alt="GetCat">

# GetCat

**Un cliente de API HTTP nativo y multiplataforma creado con Rust + [GPUI](https://gpui.rs)**

No Postman, Just GetCat!

Renderizado por GPU · Ligero en recursos · Sin cuenta · Tus datos permanecen en local · No Electron, No Tauri, No WebView

[![License](https://img.shields.io/badge/License-Apache%202.0-007EC6?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.100%2B-CE422B?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org)
[![GPUI](https://img.shields.io/badge/UI-GPUI-8B5CF6?style=flat-square)](https://gpui.rs)
[![macOS](https://img.shields.io/badge/macOS-000000?style=flat-square&logo=apple&logoColor=white)](https://github.com/finch-xu/GetCat/releases)
[![Linux](https://img.shields.io/badge/Linux-FCC624?style=flat-square&logo=linux&logoColor=black)](https://github.com/finch-xu/GetCat/releases)
[![Windows](https://img.shields.io/badge/Windows-0078D6?style=flat-square&logo=windows&logoColor=white)](https://github.com/finch-xu/GetCat/releases)

[Documentación](https://getcat.io/es/docs) · [Sitio oficial](https://getcat.io/es/) · [Benchmark](https://getcat.io/es/benchmark) · [![Ask DeepWiki](https://img.shields.io/badge/DeepWiki-Ask%20AI-0EA5E9?style=flat-square)](https://deepwiki.com/finch-xu/GetCat)

<img src="assets/screenshot.webp" width="900" alt="Ventana principal de GetCat: constructor de solicitudes a la izquierda, visor de respuestas a la derecha">

</div>

## Aspectos destacados

- **Rendimiento nativo con mínimo uso de memoria y CPU**: ventana nativa en Rust + GPUI renderizada por GPU — sin Electron, Tauri ni WebView. Arranque en frío en `0.76 s`, `0%` de CPU en reposo y `~73 MB` de RAM estable, con **17.9× menos pico de memoria** ante una respuesta JSON de 50 MB frente a clientes Electron convencionales gracias al streaming sin copias y al renderizado en tres niveles.
- **Depuración todo en uno de 13 protocolos**: mucho más allá de REST — soporte integrado para **HTTP/1.1 · HTTP/2 · HTTP/3 (QUIC)**, **gRPC** (`.proto` y Server Reflection, llamadas unarias y streaming completo), **GraphQL** (introspección de esquema, autocompletado y suscripciones WebSocket), **SSE**, **WebSocket**, **Socket.IO**, **MQTT** (3.1.1 / 5.0), **MCP** (consola de 3 paneles para Streamable HTTP, SSE y Stdio local), **S3** (explorador para AWS S3 / Cloudflare R2 / Aliyun OSS / Tencent COS / MinIO, desglose SigV4 y URLs prefirmadas), **WebDAV** (explorador `PROPFIND` / `207 Multi-Status` y HTTP Wire Trace), **STUN / TURN**, **WebRTC** sin interfaz y **Diagnóstico de red (`DIAG`)** integral (DNS, traceroute sin privilegios, auditoría TLS y cadena X.509).
- **Fijación de HTTP/3, TLS/DNS personalizados y autenticación moderna**: fija explícitamente **HTTP/3 (QUIC)**, `HTTP/2` o `HTTP/1.1` por solicitud, configura tiempos de espera, redirecciones y sockets de dominio Unix por solicitud, bloquea **TLS 1.2 / 1.3**, alterna la reutilización de conexiones y el **intercambio híbrido poscuántico de claves (`X25519MLKEM768`)**, añade **CA raíz PEM** y **anulaciones DNS** (con paridad de proxy, CA personalizada y mTLS en WebSocket, GraphQL, gRPC y MQTT), inspecciona en vivo la cascada DNS / TCP / TLS / TTFB / descarga y autentica con **JWT Bearer**, **OAuth 2.0** (PKCE, Client Credentials, Contraseña, Código de dispositivo), AWS SigV4, Digest o claves API.
- **Diseñado para agentes de IA (servidor MCP local), streaming LLM y comparación de modelos**: expón tus espacios de trabajo por Stdio mediante el **servidor MCP local `getcat-cli mcp`** incluido para **Claude Code, Cursor, Windsurf, VS Code y Codex** (solo lectura por defecto con censura automática de secretos y `Prod Guard`, más `--allow-write` opcional para edición); renderiza flujos SSE y NDJSON como Markdown en tiempo real analizando **OpenAI, Anthropic, Google Gemini (`generateContent` y API Interactions), DeepSeek / Qwen y Ollama** con **TTFT, tokens de razonamiento, latencia de primera respuesta y velocidad (`tok/s`)**; compara de 2 a 4 modelos en paralelo e importa/exporta configuraciones de clientes MCP.
- **100 % local en JSON, Control de código Git visual y sincronización sin nube impuesta**: sin cuenta, sin telemetría y sin nube obligatoria. Todos los datos son archivos JSON locales legibles con **Control de código Git visual** integrado (cápsula de rama/sincronización en la barra de título, comparativas API semánticas con ocultación de secretos, grafo de commits con curvas Bézier, gestión de ramas y resolución de conflictos en rebase/merge, `CATALOG.md` determinista), sincronización autoalojada por **S3 / OSS / WebDAV**, cuatro modos de cifrado (incluido `ML-KEM-768` poscuántico) y la CLI incluida `getcat-cli`.
- **Scripts, pruebas de carga, Mock / Captura locales y ecosistema abierto**: scripts JS previos/posteriores en sandbox (con capa de compatibilidad `pm.*` de Postman) y aserciones visuales JSON Schema / XPath / Regex; autocompletado en vivo de `{{variable}}`, herencia de entornos, filtros `$faker`, encadenamiento `$response` y 1Password `{{$op.*}}` opcional; **Tareas programadas (`Cron`)**, **Pruebas de carga** concurrentes con informes HTML autónomos y **servidor Mock + proxy de captura HTTP/HTTPS** locales; importa **cURL, Postman, Bruno, Insomnia, OpenAPI y HAR**, exporta **OpenAPI 3.1** o **documentación API HTML5 / Markdown** sin conexión y genera código para **11 destinos**.
- **Interfaz unificada en 3 plataformas y 7 idiomas**: experiencia nativa uniforme en **macOS, Linux y Windows** (incluido `.exe` portable en un solo archivo), con visores de respuesta enriquecidos (vista previa de imágenes por GPU, **Hex** binario, **XML** y **Tabla JSON** virtualizada), 10 esquemas de color (incluido Alto contraste WCAG AAA), atajos personalizables y 7 idiomas integrados: **English** · **简体中文** · **繁體中文** · **日本語** · **Français** · **Deutsch** · **Español**.

## Rendimiento

Medido lado a lado en Apple M5 (24 GB de RAM, macOS) frente a **Product X** (un cliente API de escritorio convencional basado en Electron) contra un servidor de pruebas 100 % local, sumando la memoria (`phys_footprint`) y CPU de todo el árbol de procesos:

- **17.9× menos pico de memoria con una respuesta JSON de 50 MB** (`199 MB` frente a `3,549 MB`, pico de CPU de `34.6%` frente a `495.5%`) y **8.9× menos memoria tras cerrar la pestaña** (`96 MB` frente a `851 MB`).
- **Paquete de la app 8.9× más ligero** (`53.6 MB` frente a `478.4 MB`), **arranque en frío hasta estar listo 5.2× más rápido** (`0.76 s` frente a `4.01 s`) y **5.1× menos memoria en estado estable tras abrir y cerrar 20 solicitudes** (`106 MB` / `0.00%` CPU frente a `545 MB`).

<p align="center">
  <a href="https://getcat.io/es/benchmark">
    <img src="assets/benchmark-overview.webp" width="900" alt="Resumen de rendimiento de GetCat frente a Product X">
  </a>
</p>

<p align="center">
  <a href="https://getcat.io/es/benchmark">
    <img src="assets/benchmark-stress.webp" width="900" alt="Curva de estrés con JSON de 50 MB y streaming SSE de GetCat frente a Product X">
  </a>
</p>

👉 **[Ver el informe interactivo completo (macOS, Windows 11 y v1.5 → v1.6) →](https://getcat.io/es/benchmark)**

## Instalación

Descarga el paquete para tu plataforma en [GitHub Releases](https://github.com/finch-xu/GetCat/releases)

<table>
  <thead>
    <tr><th>Plataforma</th><th>Archivo</th><th>Descarga</th><th>Notas</th></tr>
  </thead>
  <tbody>
    <tr><td>macOS (Apple Silicon)</td><td><code>GetCat-macos-arm64.dmg</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-macos-arm64.dmg">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-macos-arm64.dmg">Espejo de China</a></td><td rowspan="2">Firmada y notarizada — arrástrala a Aplicaciones</td></tr>
    <tr><td>macOS (Intel)</td><td><code>GetCat-macos-x64.dmg</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-macos-x64.dmg">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-macos-x64.dmg">Espejo de China</a></td></tr>
    <tr><td>Linux (x64)</td><td><code>GetCat-linux-x64.tar.gz</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-linux-x64.tar.gz">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-linux-x64.tar.gz">Espejo de China</a></td><td rowspan="2">Se descomprime en <code>getcat</code> — consulta los requisitos del sistema abajo</td></tr>
    <tr><td>Linux (arm64)</td><td><code>GetCat-linux-arm64.tar.gz</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-linux-arm64.tar.gz">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-linux-arm64.tar.gz">Espejo de China</a></td></tr>
    <tr><td>Windows (portátil, x64) <strong>Recomendado</strong></td><td><code>GetCat-windows-x64.exe</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-x64.exe">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-x64.exe">Espejo de China</a></td><td rowspan="2">Un solo archivo, funciona desde cualquier lugar — consulta los requisitos del sistema abajo</td></tr>
    <tr><td>Windows (portátil, arm64) <strong>Recomendado</strong></td><td><code>GetCat-windows-arm64.exe</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-arm64.exe">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-arm64.exe">Espejo de China</a></td></tr>
    <tr><td>Windows (instalador, x64)</td><td><code>GetCat-windows-x64.msi</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-x64.msi">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-x64.msi">Espejo de China</a></td><td rowspan="2">Se instala por usuario sin permisos de administrador; se inicia desde el menú Inicio</td></tr>
    <tr><td>Windows (instalador, arm64)</td><td><code>GetCat-windows-arm64.msi</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-arm64.msi">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-arm64.msi">Espejo de China</a></td></tr>
  </tbody>
</table>

<details>
<summary>Distribuciones de Linux compatibles</summary>

Funciona en las principales distribuciones de escritorio desde 2022 en adelante: **Ubuntu 22.04+**, **Debian 12+**, **Fedora 36+**, **Linux Mint 21+**, **openSUSE Leap 15.6+** y distribuciones continuas como Arch y openSUSE Tumbleweed. Los controladores gráficos funcionan de fábrica — no hay que instalar nada adicional.

Las versiones anteriores no pueden ejecutarlo: Ubuntu 20.04, Debian 11 y RHEL / Rocky / AlmaLinux 9 están por debajo del mínimo de glibc 2.35.

Descomprímelo y ejecuta `./getcat`. Para que aparezca en la cuadrícula de aplicaciones («Mostrar aplicaciones» en Ubuntu) y en el dock, activa **Ajustes → General → Añadir al menú de aplicaciones**: GetCat crea un lanzador y un icono en `~/.local/share`, tras lo cual la tecla Super lo encuentra y un clic derecho permite elegir «Añadir a favoritos» para fijarlo. Desactiva el interruptor para eliminarlos. En Wayland, el icono de la ventana y del dock también proviene de este lanzador, así que sin él la barra de tareas muestra un icono genérico.

El lanzador apunta al ejecutable actual, así que coloca `getcat` en una ubicación permanente antes de activarlo, por ejemplo:

```bash
tar -xzf GetCat-linux-x64.tar.gz
install -Dm755 getcat ~/.local/bin/getcat
~/.local/bin/getcat
```

Si mueves el archivo más adelante, desactiva y vuelve a activar el interruptor para actualizar la ruta.

</details>

<details>
<summary>Ventana en blanco en Linux o error de Vulkan / sin GPU encontrada</summary>

La interfaz se renderiza con la GPU mediante Vulkan. Las distribuciones de escritorio suelen traer el controlador incluido, así que compruébalo primero:

```bash
vulkaninfo --summary
```

Si no imprime nada o informa que no hay dispositivos, instala el controlador para tu GPU:

| Entorno | Comando |
|---|---|
| Ubuntu / Debian con gráficos Intel o AMD | `sudo apt install mesa-vulkan-drivers` |
| Fedora con gráficos Intel o AMD | `sudo dnf install mesa-vulkan-drivers` |
| Arch con gráficos Intel o AMD | `sudo pacman -S vulkan-intel` o `vulkan-radeon` |
| Gráficos NVIDIA | Instala el controlador propietario (p. ej. `nvidia-driver-550`); el controlador libre nouveau no incluye Vulkan |
| Máquina virtual / sin GPU dedicada | Instala `mesa-vulkan-drivers` para recurrir al renderizado por software con lavapipe — usable pero lento |

</details>

<details>
<summary>Versiones de Windows compatibles</summary>

Requiere **Windows 10 1803 (actualización de abril de 2018) o posterior**, o Windows 11. La interfaz se renderiza mediante Direct3D 11, por lo que basta con hardware gráfico de alrededor de 2010 en adelante (nivel de características 10.1 o superior) — no se necesita DirectX 12.

Ambas compilaciones funcionan; se recomienda la versión portátil (en dispositivos ARM como portátiles con Snapdragon, descarga el paquete `-arm64`):

- **`GetCat-windows-<arch>.exe` (portátil, recomendado)**: un único archivo — guárdalo en una memoria USB o en cualquier carpeta y haz doble clic; no escribe nada en el registro.
- **`GetCat-windows-<arch>.msi` (instalador)**: se instala en `%LOCALAPPDATA%\Programs\GetCat`, no requiere permisos de administrador, añade un acceso en el menú Inicio y se desinstala desde Aplicaciones y características.

Las actualizaciones integradas funcionan en ambos casos: una instalación MSI descarga el nuevo MSI y se actualiza en silencio, mientras que la versión portátil reemplaza su propio exe.

Ninguno de los dos cuenta aún con firma de código, por lo que SmartScreen lo detendrá la primera vez. Para el exe portátil, haz clic en **Más información** → **Ejecutar de todas formas**; al ser un instalador, el MSI muestra una advertencia más visible, pero se desbloquea del mismo modo.

</details>

## Uso

1. Elige un método, escribe una URL y pulsa **⌘ Enter** (Ctrl Enter en Windows / Linux) para enviar.
2. Completa los parámetros en las pestañas Params / Headers / Body; cualquier `{name}` en la URL aparece automáticamente en la tabla de parámetros de ruta.
3. El panel de respuesta muestra estado / tiempo / tamaño, alterna entre **Pretty, Raw, Markdown, Tabla JSON, XML, Imagen y Hex**, busca con **⌘ F** y guarda en un archivo.
4. **⌘ S** guarda la solicitud en la barra lateral — haz clic más tarde para volver a cargarla. Elige una carpeta al guardar; haz clic derecho en una carpeta para abrir su configuración, ejecutarla o exportarla.
5. **⌘ K** abre la paleta de comandos: salta a cualquier comando, solicitud guardada, carpeta, entorno o entrada del historial.
6. La barra izquierda alterna entre **Guardadas**, **Actividad** (tareas en ejecución, programaciones e historial de 13 protocolos), **37 Plantillas**, **Control de código Git** y **Servidor MCP (Agentes de IA)**. El panel derecho agrupa **generación de código en 11 destinos**, **importación de cURL / Postman / Bruno / Insomnia / OpenAPI / HAR**, variables, cookies, **ejecutor de colecciones y pruebas de carga**, **tareas programadas**, **Mock y Captura** y **comparación de modelos**. El menú a la izquierda de la URL selecciona el tipo de solicitud: un método HTTP, **GraphQL**, **gRPC**, **SSE**, **WebSocket**, **Socket.IO**, **MQTT**, **MCP**, **S3**, **WebDAV**, **STUN / TURN**, **WebRTC** o **Diagnósticos de red (`DIAG`)**.

| Acción | macOS | Windows / Linux |
|---|---|---|
| Enviar | ⌘ Enter | Ctrl Enter |
| Nueva pestaña / cerrar pestaña | ⌘ T / ⌘ W | Ctrl T / Ctrl W |
| Contraer barra lateral | ⌘ B | Ctrl B |
| Guardar solicitud | ⌘ S | Ctrl S |
| Buscar en la respuesta | ⌘ F | Ctrl F |
| Paleta de comandos | ⌘ K | Ctrl K |
| Ajustes | ⌘ , | Ctrl , |

Los ajustes cubren el idioma de la interfaz (sistema / English / chino simplificado / chino tradicional / japonés / francés / alemán / español), esquemas de color y Alto contraste, fuentes de interfaz y editor, atajos de teclado personalizables, tiempo de espera de solicitudes, redirecciones, verificación TLS, CA raíz personalizadas y anulaciones DNS, proxy, certificados de cliente, cookies, retención del historial, notificaciones de escritorio y si se deben buscar actualizaciones al iniciar.

### Línea de comandos

`getcat-cli` viene incluido en los paquetes de escritorio (macOS `.app`, Linux `.tar.gz` / `.deb`, Windows `.msi`) y también se publica como archivo independiente `getcat-cli-<os>-<arch>` en GitHub Releases. Lee el mismo directorio de datos (o `--data-dir`) estrictamente en solo lectura por defecto, por lo que es seguro usarlo en CI o en un espacio versionado con Git:

```bash
getcat-cli run "API/Users" --env Staging --data rows.csv --reporter junit --out report.xml
getcat-cli run "API/Users" --concurrency 32 --duration 30 --reporter html --out load.html
getcat-cli mcp                           # servidor MCP local de solo lectura por stdio (--allow-write para editar)
getcat-cli mock "API/Users" --port 4010  # servidor HTTP mock local de solo lectura
```

También incluye las sondas `getcat-cli stun` y `getcat-cli webrtc`. `getcat-cli run` sale con código 0 cuando todo pasa, 1 cuando falla una solicitud o una aserción y 2 por errores de uso o de datos. Compílalo desde el código fuente con `cargo build --release -p getcat-cli`; `getcat-cli --help` muestra todos los subcomandos y opciones.

### Espacios de trabajo y cifrado

Al crear un espacio de trabajo, GetCat separa los **Espacios de trabajo locales** (predeterminado, un solo dispositivo, sin cifrado por defecto y con cifrado solo local opcional) de los **Espacios de trabajo compartidos** (colaboración mediante carpetas Git o sincronización remota con OSS / S3 / WebDAV). Hay cuatro modos de cifrado por espacio de trabajo:

- **Cifrado poscuántico de equipo**: `ML-KEM-768 + X25519` + `ChaCha20-Poly1305` con política firmada por el administrador mediante `ML-DSA-65` — autorización y revocación de claves por miembro y para CI en equipos con Git y OSS.
- **Frase de contraseña compartida del equipo**: `PBKDF2-HMAC-SHA256` + `ChaCha20-Poly1305` — desbloquea secretos compartidos entre compañeros o dispositivos con una sola frase de contraseña, sin intercambio de claves públicas.
- **Cifrado de secretos solo local**: los archivos compartidos solo guardan marcadores de posición; los valores reales permanecen cifrados localmente en `secrets.enc` (protegido por el llavero del sistema o el almacén local de claves).
- **Sin cifrado (texto plano)**: opción predeterminada para espacios de trabajo locales personales; guarda los valores de variables en JSON sin cifrar y sin configuración de claves.

Guías detalladas: [Espacios de trabajo (Local vs Compartido)](https://getcat.io/es/docs/workspaces) · [Modos de cifrado explicados](https://getcat.io/es/docs/encryption) · [Git y sincronización remota](https://getcat.io/es/docs/sync)

### Directorio de datos

Usa **Ajustes → Datos** para elegir un directorio de datos o restaurar el predeterminado. Los cambios surten efecto **tras reiniciar GetCat**. Un directorio vacío inicia un espacio de trabajo limpio; los datos de GetCat existentes en un directorio seleccionado se cargan al reiniciar. El directorio anterior no se mueve ni se elimina automáticamente.

La tabla muestra los **directorios predeterminados del sistema**, que son siempre el origen de “Migrar desde el directorio predeterminado del sistema”. La migración copia hacia un destino sin datos de GetCat, conserva el origen y nunca sobrescribe ni combina datos existentes. Úsala después de seleccionar otro directorio y antes de reiniciar.

Un **exe portátil de Windows** nuevo utiliza `GetCatData` junto al ejecutable. Los datos existentes junto al ejecutable tienen prioridad; si no los hay pero el directorio del sistema contiene datos anteriores, GetCat sigue usando ese directorio. Restaurar el valor predeterminado selecciona `GetCatData` junto al ejecutable en Windows portátil, o el directorio del sistema indicado abajo en Windows instalado y otras plataformas.

La selección de directorio se guarda por separado: `getcat-storage.json` junto al exe portátil de Windows, o `storage-location.json` en el directorio predeterminado del sistema en otras versiones. La ubicación portátil predeterminada usa una ruta relativa para poder mover toda la carpeta; las ubicaciones personalizadas usan rutas absolutas.

La migración copia una instantánea tomada al iniciarse; las ediciones posteriores permanecen en el directorio actual. Un destino de migración interrumpida se rechaza al iniciar: conserva sus archivos y elige otro directorio.

| Plataforma | Directorio |
|---|---|
| macOS | `~/Library/Application Support/GetCat/` |
| Linux | `$XDG_DATA_HOME/getcat/` (por defecto `~/.local/share/getcat/`) |
| Windows | `%APPDATA%\GetCat\data\` |

```
workspace.json          # orden de pestañas, barra lateral, dirección de división, preferencia de tema
settings.json           # ajustes de la aplicación
collections.json        # árbol de carpetas y configuración de carpetas
variables.json          # variables globales / de carpeta / de entorno
history.json            # historial de solicitudes (history/<id>.body guarda las respuestas, si está activado)
cookies.json            # almacén de cookies, uno por entorno
oauth_tokens.json       # tokens OAuth 2.0 en caché
schedules.json          # tareas programadas (Una vez / Intervalo / Diario / Cron)
requests/<ulid>.json    # un archivo por solicitud guardada
drafts/<tab-id>.json    # un borrador por pestaña
```

Las escrituras son atómicas (archivo temporal → renombrado), por lo que un cierre inesperado nunca deja archivos a medio escribir; cualquier archivo que no pueda analizarse se renombra a `.corrupt-<marca-de-tiempo>` y se omite. Encabezados como `Authorization` se guardan en texto plano (igual que en los almacenes locales de Postman e Insomnia), con permisos de archivo 0600 en Unix.

## Desarrollo

### Arquitectura

```
crates/
├─ getcat-core   # núcleo sin interfaz: modelo de solicitudes, envío multiprotocolo (HTTP/1–3, gRPC, GraphQL, SSE, WS, Socket.IO, MQTT, MCP, S3, WebDAV, STUN/WebRTC, DIAG),
│                #   niveles de respuestas grandes, variables, scripts QuickJS, importación/exportación, ejecutor y pruebas de carga, servidor Mock y MCP local, almacenamiento Git y JSON
├─ getcat-app    # interfaz GPUI: estado de Workspace / RequestTab, paneles y diálogos, i18n, actualizaciones integradas
├─ getcat-cli    # ejecutor CLI, pruebas de carga, servidor MCP / Mock local y sondas de red (binario getcat-cli), solo lectura por defecto
└─ gpui-tokio    # puente tokio ⇄ gpui (portado desde Zed)
```

- La interfaz está construida sobre [gpui](https://github.com/zed-industries/zed/tree/main/crates/gpui) de Zed y [GPUI Kit](https://github.com/longbridge/gpui-kit) (la biblioteca gpui-component). La aplicación depende únicamente del crate `gpui-kit` (`1.1`) de crates.io, que fija la versión correspondiente de `gpui` (`0.3`).
- La red se ejecuta en el runtime de tokio y devuelve los resultados al hilo principal de GPUI mediante un canal; el trabajo en segundo plano (formateo, indexación) está envuelto en `catch_unwind`, de modo que un pánico solo aparece como un «error de procesamiento en segundo plano».
- No hay base de datos: `getcat-core/src/store` gestiona las lecturas y escrituras, con escrituras agrupadas cada 500 ms en un hilo dedicado.

### Compilación y depuración

- Rust ≥ 1.100 (edición 2024). macOS no requiere ninguna cadena de herramientas adicional; Linux necesita Vulkan y los encabezados de Wayland / X11 / fontconfig (la lista completa está en `.github/workflows/ci.yml`); Windows requiere la cadena de herramientas MSVC, y Direct3D 11 viene incluido en el Windows SDK.
- Logotipo de la aplicación: `crates/getcat-app/assets/logo/getcat-art.svg` (completo) y `getcat-art-mini.svg` (simplificado, para ≤ 32 px) son los originales, y `scripts/gen-logo.py` los combina en salidas con esquema de colores claro y oscuro — los `getcat.png` y `getcat-mini.png` integrados (claros, cada uno con su variante `-dark`; la aplicación cambia según el tema), la fuente del icono de macOS `resources/macos/getcat-1024.png` y el icono del exe de Windows `resources/windows/getcat.ico`. Tras modificar el logotipo, vuelve a ejecutar el script a mano y haz commit del resultado (la CI no lo genera; requiere `pip install pillow numpy`, y `tools/svg-raster` rasteriza los SVG).
- El icono y la información de versión del exe de Windows se incrustan mediante `crates/getcat-app/build.rs`, y solo al compilar de forma nativa en Windows (un exe compilado de forma cruzada desde macOS no tiene icono). El instalador está definido en `crates/getcat-app/resources/windows/GetCat.wxs` y necesita WiX v6: `dotnet tool install --global wix --version 6.*`.

```bash
cargo run -p getcat-app                         # ejecutar
cargo test --workspace                          # pruebas unitarias + wiremock + gpui TestAppContext
RUST_LOG=debug cargo run -p getcat-app          # cambiar el nivel de registro
cargo run -p getcat-app --features inspector    # inspector de elementos: ⌘⌥I / Ctrl+Shift+I para ver ids y roles
GETCAT_UPDATE_CHECK=1 cargo run -p getcat-app   # hace que las compilaciones de desarrollo también busquen actualizaciones al iniciar (solo comprobación, sin instalación)
```

Endpoints locales de prueba: `tools/testserver/server.py` es un servidor sin dependencias (solo biblioteca estándar de Python) que se comporta mal a propósito — respuestas lentas, cuerpos enormes (1 / 5 / 10 / 20 / 50 MB), goteo en fragmentos (chunked), flujos SSE de LLM (formatos de eventos de OpenAI y Anthropic, con uso incluido), un endpoint MCP mínimo, códigos de estado arbitrarios, desconexiones a mitad de transferencia y avalanchas de encabezados de respuesta sobredimensionados. Úsalo para probar manualmente los niveles de respuestas grandes, el progreso de streaming y la cancelación. Su página principal lista cada endpoint con sus parámetros y cada ejemplo copia una URL completa directamente en GetCat.

```bash
python3 tools/testserver/server.py                             # 127.0.0.1:8765, página principal = lista de endpoints
python3 tools/testserver/server.py --port 9000 --host 0.0.0.0  # otro puerto / accesible desde otros dispositivos
```

Antes de hacer commit: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`. La CI se ejecuta bajo demanda (`gh workflow run ci.yml`), compila y prueba en las tres plataformas y usa cargo-deny para bloquear dependencias copyleft.

## Licencia

[Apache-2.0](LICENSE). La lista de dependencias de terceros está en [THIRD-PARTY.md](THIRD-PARTY.md).
