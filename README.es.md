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

- **Nativo y rápido**: una ventana nativa renderizada por GPU — sin Electron, Tauri ni WebView. Una sola interfaz en macOS, Linux y Windows.
- **Respuestas grandes siempre fluidas**: recepción en streaming, progreso en tiempo real y cancelación en cualquier momento. Hasta 5 MB se abre en el editor con resaltado de sintaxis; hasta 64 MB se virtualiza línea a línea (sigue siendo seleccionable y copiable con ⌘C); y todo lo que supere ese tamaño se vuelca a disco con vista previa y guardado en un clic — varios cientos de MB no bloquean la interfaz. Tanto el cuerpo como los encabezados se copian en un clic.
- **Construcción completa de solicitudes**: GET / POST / PUT / PATCH / DELETE / HEAD / OPTIONS; parámetros de ruta (`{name}` en la URL), query y encabezados; cuerpos en form-data (campos de texto y archivo, con subida en streaming de longitud conocida), x-www-form-urlencoded, raw JSON / Text / XML o un archivo binario completo.
- **Depuración de streaming de LLM**: las respuestas SSE (`text/event-stream`) se muestran a medida que llegan, sin esperar a que termine el flujo. Los formatos de flujo de OpenAI Chat Completions / Responses y Anthropic Messages se reconocen automáticamente, con tres vistas (lista de eventos / texto ensamblado / sin procesar) además de estadísticas de TTFT, recuento de eventos, uso de tokens y velocidad de generación. La barra lateral incluye plantillas de solicitud para las tres API (texto plano / con imagen / streaming) y para ambas generaciones del protocolo MCP.
- **Comandos de ida y vuelta**: el panel derecho convierte la solicitud actual en un fragmento de cURL / Python y también hace lo contrario — pega un comando curl (la opción «Copiar como cURL» del navegador funciona tal cual) y se convierte en una nueva pestaña, listando explícitamente todo aquello que no se haya podido trasladar.
- **Colecciones en carpetas**: organiza las solicitudes guardadas en carpetas tan anidadas como quieras, arrástralas para moverlas y asigna a cada carpeta una URL base, autenticación, encabezados, variables y operaciones previas/posteriores que hereda todo su contenido.
- **Autenticación y red**: Bearer, Basic, API key, Digest, AWS Signature V4 y OAuth 2.0 (credenciales de cliente, código de autorización + PKCE, con caché y renovación de tokens); certificados de cliente (mTLS); proxy del sistema / manual / sin proxy; un almacén de cookies por entorno.
- **Importación y exportación**: Postman Collection v2.0 / v2.1, OpenAPI 3.0 / 3.1 y Swagger 2.0 (JSON o YAML) con vista previa antes de importar; resincronización de una carpeta desde su especificación OpenAPI; exportación de carpetas de vuelta a Postman.
- **Historial realmente útil**: historial de solicitudes con búsqueda (URL, método, estado, ventana temporal), guardado opcional de respuestas con comparación línea a línea, filtrado JSONPath en respuestas JSON y paleta de comandos ⌘K.
- **Ejecutor de colecciones y CLI**: ejecuta una carpeta en orden con iteraciones, pausas, detención ante fallos y archivos de datos CSV / JSON; exporta informes en JSON o JUnit. `getcat-cli` ejecuta las mismas colecciones desde una terminal o un entorno de CI.
- **Más allá de REST**: cuerpos GraphQL con introspección de esquemas y autocompletado de campos; conexiones WebSocket con línea de tiempo de mensajes y plantillas guardadas; un cliente MCP que lista tools / resources / prompts e invoca herramientas mediante formularios generados; comparación de modelos lado a lado con TTFT, uso de tokens, rendimiento y estimación de costes.
- **Variables, operaciones previas/posteriores y scripts**: ámbitos global / de carpeta / de entorno con `{{var}}` y `{{$timestamp}}`; define variables antes de enviar, extrae campos de la respuesta y valida aserciones sin escribir código, o redacta scripts JavaScript en entorno aislado (`request`, `response`, `test` / `expect`, `crypto`); los comentarios JSONC (`//`, `#`, `/* */`) en cuerpos JSON se eliminan automáticamente antes de enviar; importación/exportación de entornos de Postman; las variables secretas se ocultan en la interfaz.
- **Tus datos son tuyos**: sin cuenta y sin subir nada a ningún sitio. Las solicitudes guardadas, carpetas, variables, historial y ajustes son archivos JSON formateados que puedes editar a mano y gestionar con Git; guardar los cuerpos de respuesta en el historial es opcional.
- **El tema y el idioma siguen al sistema**, o puedes fijarlos en claro / oscuro y en English / chino simplificado / chino tradicional / japonés / francés / alemán / español. La barra de título se dibuja de forma personalizada, por lo que las tres plataformas tienen el mismo aspecto.
- **Accesible**: cada control tiene un nombre accesible y funciona con lectores de pantalla.

## Rendimiento

Medido lado a lado en Apple M5 (24 GB de RAM, macOS) frente a **Product X** (un cliente API de escritorio convencional basado en Electron) contra un servidor de pruebas 100 % local, sumando la memoria (`phys_footprint`) y CPU de todo el árbol de procesos:

- **18.3× menos pico de memoria con una respuesta JSON de 50 MB** (`196 MB` frente a `3,596 MB`, pico de CPU de `29.8%` frente a `356.6%`) y **9.8× menos memoria tras cerrar la pestaña** (`99 MB` frente a `964 MB`).
- **Paquete de la app 11.3× más ligero** (`42.2 MB` frente a `476.6 MB`), **arranque en frío hasta estar listo 5.5× más rápido** (`0.75 s` frente a `4.12 s`) y **5.6× menos memoria en estado estable tras abrir y cerrar 20 solicitudes** (`100 MB` / `0.00%` CPU frente a `559 MB`).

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

👉 **[Ver el informe interactivo completo (macOS, Windows 11 y v1.3 → v1.5) →](https://getcat.io/es/benchmark)**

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
3. El panel de respuesta muestra estado / tiempo / tamaño, alterna entre Pretty y Raw, busca con **⌘ F** y guarda en un archivo.
4. **⌘ S** guarda la solicitud en la barra lateral — haz clic más tarde para volver a cargarla. Elige una carpeta al guardar; haz clic derecho en una carpeta para abrir su configuración, ejecutarla o exportarla.
5. **⌘ K** abre la paleta de comandos: salta a cualquier comando, solicitud guardada, carpeta, entorno o entrada del historial.
6. El panel derecho agrupa las herramientas: generación de código, importación de cURL y colecciones, variables, cookies, el ejecutor de colecciones y la comparación de modelos. El menú a la izquierda de la URL selecciona el tipo de solicitud: un método HTTP, WebSocket, un ajuste preestablecido de SSE o MCP (una consola para las herramientas, recursos y prompts de un servidor MCP).

| Acción | macOS | Windows / Linux |
|---|---|---|
| Enviar | ⌘ Enter | Ctrl Enter |
| Nueva pestaña / cerrar pestaña | ⌘ T / ⌘ W | Ctrl T / Ctrl W |
| Contraer barra lateral | ⌘ B | Ctrl B |
| Guardar solicitud | ⌘ S | Ctrl S |
| Buscar en la respuesta | ⌘ F | Ctrl F |
| Paleta de comandos | ⌘ K | Ctrl K |
| Ajustes | ⌘ , | Ctrl , |

Los ajustes cubren el idioma de la interfaz (sistema / English / chino simplificado / chino tradicional / japonés / francés / alemán / español), tiempo de espera de solicitudes, redirecciones, verificación TLS, proxy, certificados de cliente, cookies, retención del historial, tamaño de fuente del editor y si se deben buscar actualizaciones al iniciar.

### Línea de comandos

`getcat-cli` ejecuta una carpeta de solicitudes guardadas fuera de la aplicación — en el mismo directorio de datos (o `--data-dir`), en modo de solo lectura, por lo que es seguro apuntarlo a un directorio versionado con Git:

```bash
getcat-cli run "API/Users" --env Staging --data rows.csv --reporter junit --out report.xml
```

Sale con código 0 cuando todo pasa, 1 cuando falla una solicitud o una aserción y 2 por errores de uso o de datos. Compílalo con `cargo build --release -p getcat-cli`; `getcat-cli run --help` muestra todas las opciones.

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
requests/<ulid>.json    # un archivo por solicitud guardada
drafts/<tab-id>.json    # un borrador por pestaña
```

Las escrituras son atómicas (archivo temporal → renombrado), por lo que un cierre inesperado nunca deja archivos a medio escribir; cualquier archivo que no pueda analizarse se renombra a `.corrupt-<marca-de-tiempo>` y se omite. Encabezados como `Authorization` se guardan en texto plano (igual que en los almacenes locales de Postman e Insomnia), con permisos de archivo 0600 en Unix.

## Desarrollo

### Arquitectura

```
crates/
├─ getcat-core   # núcleo sin interfaz: modelo de solicitudes, envío (reqwest + tokio), niveles de respuestas grandes y volcado a disco,
│                #   variables y operaciones previas/posteriores, importación/exportación, ejecutor de colecciones, GraphQL, WebSocket, MCP, almacenamiento JSON
├─ getcat-app    # interfaz GPUI: estado de Workspace / RequestTab, paneles y diálogos, actualizaciones integradas
└─ getcat-cli    # ejecutor de colecciones por línea de comandos (binario getcat-cli), solo lectura sobre el directorio de datos
```

- La interfaz está construida sobre [gpui](https://github.com/zed-industries/zed/tree/main/crates/gpui) de Zed y [GPUI Kit](https://github.com/longbridge/gpui-kit) (la biblioteca gpui-component). Siguiendo la convención de Kit 0.6, la aplicación depende únicamente del crate `gpui-kit` de crates.io, que fija la versión correspondiente de gpui.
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
