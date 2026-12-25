<div align="right">
<a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.fr.md">Français</a> · <b>Deutsch</b> · <a href="README.es.md">Español</a>
</div>

<div align="center">

<img src="crates/getcat-app/assets/logo/getcat.png" width="128" alt="GetCat">

# GetCat

**Ein nativer, plattformübergreifender HTTP-API-Client, entwickelt mit Rust + [GPUI](https://gpui.rs)**

No Postman, Just GetCat!

GPU-gerendert · Ressourcenschonend · Kein Konto · Ihre Daten bleiben lokal · No Electron, No Tauri, No WebView

[![License](https://img.shields.io/badge/License-Apache%202.0-007EC6?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.100%2B-CE422B?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org)
[![GPUI](https://img.shields.io/badge/UI-GPUI-8B5CF6?style=flat-square)](https://gpui.rs)
[![macOS](https://img.shields.io/badge/macOS-000000?style=flat-square&logo=apple&logoColor=white)](https://github.com/finch-xu/GetCat/releases)
[![Linux](https://img.shields.io/badge/Linux-FCC624?style=flat-square&logo=linux&logoColor=black)](https://github.com/finch-xu/GetCat/releases)
[![Windows](https://img.shields.io/badge/Windows-0078D6?style=flat-square&logo=windows&logoColor=white)](https://github.com/finch-xu/GetCat/releases)

[Dokumentation](https://getcat.io/de/docs) · [Offizielle Website](https://getcat.io/de/) · [Benchmark](https://getcat.io/de/benchmark) · [![Ask DeepWiki](https://img.shields.io/badge/DeepWiki-Ask%20AI-0EA5E9?style=flat-square)](https://deepwiki.com/finch-xu/GetCat)

<img src="assets/screenshot.webp" width="900" alt="GetCat-Hauptfenster: Anfrage-Editor links, Antwortansicht rechts">

</div>

## Highlights

- **Native Performance bei minimalem RAM- und CPU-Bedarf**: GPU-gerendertes natives Rust + GPUI-Fenster — kein Electron, Tauri oder WebView. Kaltstart in `0,76 s`, `0 %` CPU im Leerlauf und `~73 MB` Ruhe-RAM sowie **17,9× weniger Spitzenspeicher** bei einer 50-MB-JSON-Antwort gegenüber gängigen Electron-Clients dank Zero-Copy-Streaming und dreistufigem Rendering.
- **All-in-One-Debugging für 13 Protokolle**: weit mehr als REST — integriertes **HTTP/1.1 · HTTP/2 · HTTP/3 (QUIC)**, **gRPC** (`.proto` & Server Reflection, Unary und volles Streaming), **GraphQL** (Schema-Introspektion, Autovervollständigung & WebSocket-Subscriptions), **SSE**, **WebSocket**, **Socket.IO**, **MQTT** (3.1.1 / 5.0), **MCP** (3-Spalten-Konsole für Streamable HTTP, SSE & lokales Stdio), **S3** (Explorer für AWS S3 / Cloudflare R2 / Aliyun OSS / Tencent COS / MinIO, SigV4-Aufschlüsselung & präsignierte URLs), **WebDAV** (`PROPFIND`- / `207 Multi-Status`-Explorer & HTTP Wire Trace), **STUN / TURN**, Headless-**WebRTC** und ganzheitliche **Netzwerkdiagnose (`DIAG`)** (DNS, unprivilegierter Traceroute, TLS- & X.509-Kettenprüfung).
- **HTTP/3 gezielt erzwingen, eigenes TLS/DNS & moderne Auth**: legen Sie pro Anfrage explizit **HTTP/3 (QUIC)**, `HTTP/2` oder `HTTP/1.1` fest, konfigurieren Sie Timeouts, Weiterleitungen und Unix-Domain-Sockets pro Anfrage, fixieren Sie **TLS 1.2 / 1.3**, schalten Sie Verbindungs-Wiederverwendung sowie **Post-Quantum-Hybrid-Schlüsselaustausch (`X25519MLKEM768`)** um, nutzen Sie eigene **Root-CA-PEMs** und **DNS-Auflösungs-Overrides** (mit Proxy-, Custom-CA- & mTLS-Parität über WebSocket, GraphQL, gRPC und MQTT), prüfen Sie Live-Wasserfalldiagramme (DNS / TCP / TLS / TTFB / Download) und authentifizieren Sie sich mit **JWT Bearer**, **OAuth 2.0** (PKCE, Client Credentials, Passwort, Gerätecode), AWS SigV4, Digest oder API-Keys.
- **Gemacht für KI-Agenten (lokaler MCP-Server), LLM-Streaming & Modellvergleiche**: stellen Sie Arbeitsbereiche per mitgeliefertem **`getcat-cli mcp`-Server** über Stdio für **Claude Code, Cursor, Windsurf, VS Code und Codex** bereit (standardmäßig strikt schreibgeschützt mit Geheimnisschwärzung & `Prod Guard`, optionales `--allow-write` zum Bearbeiten); rendern Sie SSE- und NDJSON-Streams live als Markdown mit automatischer Auswertung von **OpenAI, Anthropic, Google Gemini (`generateContent` & Interactions API), DeepSeek / Qwen und Ollama** inklusive **TTFT, Reasoning-/Thinking-Tokens, First-Answer-Latenz und `tok/s`**; vergleichen Sie 2–4 Modelle parallel und importieren/exportieren Sie MCP-Client-Konfigurationen.
- **Local-First-JSON, visuelle Git-Quellcodeverwaltung & Sync ohne Cloud-Zwang**: kein Konto, keine Telemetrie, keine erzwungene Cloud. Alle Daten liegen als lesbare JSON-Dateien lokal vor — mit integrierter **visueller Git-Quellcodeverwaltung** (Branch-/Sync-Kapsel in der Titelleiste, geheimnismaskierten semantischen API-Diffs, Bézier-Commit-Graph, Branch-Verwaltung & Rebase-/Merge-Konfliktlösung, deterministischer `CATALOG.md`), selbst gehosteter **S3- / OSS- / WebDAV**-Synchronisierung, vier Verschlüsselungsmodi (inkl. Post-Quantum-Teamverschlüsselung `ML-KEM-768`) und der mitgelieferten CLI `getcat-cli`.
- **Skripting, Lasttests, lokaler Mock/Capture & offenes Ökosystem**: Sandbox-JS-Pre-/Post-Skripte (mit Postman-`pm.*`-Kompatibilität) und visuelle JSON-Schema- / XPath- / Regex-Assertions; Live-Autovervollständigung für `{{Variablen}}`, Umgebungsvererbung, `$faker`-Pipes, deklarative `$response`-Verkettung & optionales 1Password `{{$op.*}}`; **Geplante Aufgaben (`Cron`)**, parallele **Lasttests** mit eigenständigen HTML-Berichten sowie lokaler **Mock-Server & HTTP/HTTPS-Capture-Proxy**; Import von **cURL, Postman, Bruno, Insomnia, OpenAPI & HAR**, Export nach **OpenAPI 3.1** oder Offline-**HTML5- / Markdown-API-Doku** und Codegenerierung für **11 Ziele**.
- **Einheitliche Oberfläche auf 3 Plattformen in 7 Sprachen**: konsistentes natives Erlebnis unter **macOS, Linux und Windows** (inkl. portabler Einzeldatei-`.exe`) mit erweiterten Antwortansichten (GPU-Bildvorschau, binärem **Hex**-Viewer, **XML** und virtualisierter **JSON-Tabelle**), 10 Farbschemata (inkl. WCAG-AAA-Hoher-Kontrast), anpassbaren Kurzbefehlen und 7 integrierten Sprachen: **English** · **简体中文** · **繁體中文** · **日本語** · **Français** · **Deutsch** · **Español**.

## Performance

Im Direktvergleich auf einem Apple M5 (24 GB RAM, macOS) gegen **Produkt X** (einen gängigen Desktop-API-Client auf Basis von Electron) über einen zu 100 % lokalen Testserver gemessen, aggregiert über Speicher (`phys_footprint`) und CPU des gesamten Prozessbaums:

- **17,9× weniger Spitzenspeicher bei einer 50-MB-JSON-Antwort** (`199 MB` vs. `3.549 MB`, CPU-Spitze `34,6 %` vs. `495,5 %`) und **8,9× weniger Speicher nach dem Schließen des Tabs** (`96 MB` vs. `851 MB`).
- **8,9× kleineres App-Paket** (`53,6 MB` vs. `478,4 MB`), **5,2× schnellerer Kaltstart bis bereit** (`0,76 s` vs. `4,01 s`) und **5,1× weniger Ruhe-RAM nach dem Öffnen und Schließen von 20 Anfragen** (`106 MB` / `0,00 %` CPU vs. `545 MB`).

<p align="center">
  <a href="https://getcat.io/de/benchmark">
    <img src="assets/benchmark-overview.webp" width="900" alt="Performance-Überblick: GetCat vs. Produkt X">
  </a>
</p>

<p align="center">
  <a href="https://getcat.io/de/benchmark">
    <img src="assets/benchmark-stress.webp" width="900" alt="50-MB-JSON- und SSE-Streaming-Belastungskurve: GetCat vs. Produkt X">
  </a>
</p>

👉 **[Vollständigen interaktiven Benchmark-Bericht (macOS, Windows 11 & v1.5 → v1.6) ansehen →](https://getcat.io/de/benchmark)**

## Installation

Laden Sie das Paket für Ihre Plattform von [GitHub Releases](https://github.com/finch-xu/GetCat/releases) herunter

<table>
  <thead>
    <tr><th>Plattform</th><th>Datei</th><th>Download</th><th>Hinweise</th></tr>
  </thead>
  <tbody>
    <tr><td>macOS (Apple Silicon)</td><td><code>GetCat-macos-arm64.dmg</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-macos-arm64.dmg">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-macos-arm64.dmg">China-Mirror</a></td><td rowspan="2">Signiert und notarisiert — einfach in den Programme-Ordner ziehen</td></tr>
    <tr><td>macOS (Intel)</td><td><code>GetCat-macos-x64.dmg</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-macos-x64.dmg">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-macos-x64.dmg">China-Mirror</a></td></tr>
    <tr><td>Linux (x64)</td><td><code>GetCat-linux-x64.tar.gz</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-linux-x64.tar.gz">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-linux-x64.tar.gz">China-Mirror</a></td><td rowspan="2">Wird zu <code>getcat</code> entpackt — siehe Systemanforderungen unten</td></tr>
    <tr><td>Linux (arm64)</td><td><code>GetCat-linux-arm64.tar.gz</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-linux-arm64.tar.gz">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-linux-arm64.tar.gz">China-Mirror</a></td></tr>
    <tr><td>Windows (portabel, x64) <strong>Empfohlen</strong></td><td><code>GetCat-windows-x64.exe</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-x64.exe">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-x64.exe">China-Mirror</a></td><td rowspan="2">Einzelne Datei, von überall ausführbar — siehe Systemanforderungen unten</td></tr>
    <tr><td>Windows (portabel, arm64) <strong>Empfohlen</strong></td><td><code>GetCat-windows-arm64.exe</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-arm64.exe">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-arm64.exe">China-Mirror</a></td></tr>
    <tr><td>Windows (Installer, x64)</td><td><code>GetCat-windows-x64.msi</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-x64.msi">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-x64.msi">China-Mirror</a></td><td rowspan="2">Installiert pro Benutzer ohne Administratorrechte; startet über das Startmenü</td></tr>
    <tr><td>Windows (Installer, arm64)</td><td><code>GetCat-windows-arm64.msi</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-arm64.msi">Global</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-arm64.msi">China-Mirror</a></td></tr>
  </tbody>
</table>

<details>
<summary>Unterstützte Linux-Distributionen</summary>

Läuft auf gängigen Desktop-Distributionen ab 2022: **Ubuntu 22.04+**, **Debian 12+**, **Fedora 36+**, **Linux Mint 21+**, **openSUSE Leap 15.6+** sowie Rolling Releases wie Arch und openSUSE Tumbleweed. Die Grafiktreiber funktionieren dort sofort — es muss nichts zusätzlich installiert werden.

Auf älteren Releases läuft es nicht: Ubuntu 20.04, Debian 11 sowie RHEL / Rocky / AlmaLinux 9 liegen alle unter der Mindestvoraussetzung glibc 2.35.

Entpacken Sie das Archiv und starten Sie `./getcat`. Damit GetCat im App-Raster („Anwendungen anzeigen“ unter Ubuntu) und im Dock erscheint, aktivieren Sie **Einstellungen → Allgemein → Zum Anwendungsmenü hinzufügen**: GetCat legt einen Starter und ein Symbol unter `~/.local/share` an, sodass die Super-Taste die App findet und sie per Rechtsklick über „Zu Favoriten hinzufügen“ angeheftet werden kann. Deaktivieren Sie den Schalter, um beides wieder zu entfernen. Unter Wayland stammen Fenster- und Dock-Symbol ebenfalls aus diesem Starter; ohne ihn zeigt die Taskleiste nur ein generisches Symbol.

Der Starter verweist auf die aktuelle ausführbare Datei — legen Sie `getcat` daher vor dem Aktivieren an einem festen Ort ab, zum Beispiel:

```bash
tar -xzf GetCat-linux-x64.tar.gz
install -Dm755 getcat ~/.local/bin/getcat
~/.local/bin/getcat
```

Wenn Sie die Datei später verschieben, schalten Sie die Option einmal aus und wieder ein, um den Pfad zu aktualisieren.

</details>

<details>
<summary>Schwarzes Fenster unter Linux oder Vulkan- / Kein-GPU-Fehler</summary>

Die Oberfläche wird über Vulkan von der GPU gerendert. Desktop-Distributionen liefern den Treiber normalerweise bereits mit — prüfen Sie zuerst:

```bash
vulkaninfo --summary
```

Wenn das nichts ausgibt oder keine Geräte findet, installieren Sie den Treiber für Ihre GPU:

| Umgebung | Befehl |
|---|---|
| Ubuntu / Debian mit Intel- oder AMD-Grafik | `sudo apt install mesa-vulkan-drivers` |
| Fedora mit Intel- oder AMD-Grafik | `sudo dnf install mesa-vulkan-drivers` |
| Arch mit Intel- oder AMD-Grafik | `sudo pacman -S vulkan-intel` oder `vulkan-radeon` |
| NVIDIA-Grafik | Proprietären Treiber installieren (z. B. `nvidia-driver-550`); der Open-Source-Treiber nouveau unterstützt kein Vulkan |
| Virtuelle Maschine / keine dedizierte GPU | `mesa-vulkan-drivers` installieren, um auf lavapipe-Software-Rendering zurückzufallen — nutzbar, aber langsam |

</details>

<details>
<summary>Unterstützte Windows-Versionen</summary>

Erfordert **Windows 10 1803 (April 2018 Update) oder neuer** bzw. Windows 11. Die Oberfläche rendert über Direct3D 11, sodass Grafikhardware ab etwa 2010 ausreicht (Feature Level 10.1 und höher) — DirectX 12 ist nicht erforderlich.

Beide Builds funktionieren; empfohlen wird die portable Version (auf ARM-Geräten wie Snapdragon-Laptops wählen Sie das `-arm64`-Paket):

- **`GetCat-windows-<arch>.exe` (portabel, empfohlen)**: eine einzige Datei — legen Sie sie auf einen USB-Stick oder an einen beliebigen Ort und starten Sie sie per Doppelklick; in die Registry wird nichts geschrieben.
- **`GetCat-windows-<arch>.msi` (Installer)**: installiert nach `%LOCALAPPDATA%\Programs\GetCat`, benötigt keine Administratorrechte, erstellt einen Startmenü-Eintrag und lässt sich über „Apps & Features“ deinstallieren.

In-App-Updates funktionieren bei beiden Varianten: Eine MSI-Installation lädt die neue MSI herunter und aktualisiert im Hintergrund, während die portable Version ihre eigene EXE ersetzt.

Beide sind noch nicht code-signiert, weshalb SmartScreen den ersten Start blockiert. Klicken Sie bei der portablen EXE auf **Weitere Informationen** → **Trotzdem ausführen**; bei der MSI ist die Warnung als Installer deutlicher, lässt sich aber auf demselben Weg umgehen.

</details>

## Verwendung

1. Wählen Sie eine Methode, geben Sie eine URL ein und drücken Sie **⌘ Enter** (Strg Enter unter Windows / Linux) zum Senden.
2. Tragen Sie Parameter in den Tabs Params / Headers / Body ein; jedes `{name}` in der URL erscheint automatisch in der Pfadparameter-Tabelle.
3. Der Antwortbereich zeigt Status / Dauer / Größe, wechselt zwischen **Pretty, Raw, Markdown, JSON-Tabelle, XML, Bild und Hex**, sucht mit **⌘ F** und speichert Antworten als Datei.
4. **⌘ S** speichert die Anfrage in der Seitenleiste — ein Klick darauf lädt sie später wieder. Wählen Sie beim Speichern einen Ordner; per Rechtsklick auf einen Ordner öffnen Sie dessen Einstellungen, führen ihn aus oder exportieren ihn.
5. **⌘ K** öffnet die Befehlspalette: springen Sie direkt zu jedem Befehl, gespeicherten Request, Ordner, jeder Umgebung oder jedem Verlaufseintrag.
6. Die linke Leiste wechselt zwischen **Gespeichert**, **Aktivität** (laufende Vorgänge, Zeitpläne & Verlauf aller 13 Protokolle), **37 Vorlagen**, **Git-Quellcodeverwaltung** und **MCP-Server (KI-Agenten)**. Die rechte Werkzeugleiste bietet **Codegenerierung für 11 Ziele**, **cURL- / Postman- / Bruno- / Insomnia- / OpenAPI- / HAR-Import**, Variablen, Cookies, **Collection-Runner & Lasttests**, **Geplante Aufgaben**, **Mock & Capture** sowie **Modellvergleich**. Das Menü links neben der URL wählt den Anfragetyp: HTTP-Methode, **GraphQL**, **gRPC**, **SSE**, **WebSocket**, **Socket.IO**, **MQTT**, **MCP**, **S3**, **WebDAV**, **STUN / TURN**, **WebRTC** oder **Netzwerkdiagnose (`DIAG`)**.

| Aktion | macOS | Windows / Linux |
|---|---|---|
| Senden | ⌘ Enter | Strg Enter |
| Neuer Tab / Tab schließen | ⌘ T / ⌘ W | Strg T / Strg W |
| Seitenleiste ein-/ausblenden | ⌘ B | Strg B |
| Anfrage speichern | ⌘ S | Strg S |
| In Antwort suchen | ⌘ F | Strg F |
| Befehlspalette | ⌘ K | Strg K |
| Einstellungen | ⌘ , | Strg , |

Die Einstellungen umfassen die Sprache der Oberfläche (Systemsprache / English / Vereinfachtes Chinesisch / Traditionelles Chinesisch / Japanisch / Französisch / Deutsch / Spanisch), Farbschemata & Hoher Kontrast, UI- und Editor-Schriftarten, anpassbare Tastenkürzel, Anfrage-Timeout, Weiterleitungen, TLS-Überprüfung, eigene Root-CAs & DNS-Overrides, Proxy, Client-Zertifikate, Cookies, Verlaufsaufbewahrung, Desktop-Benachrichtigungen sowie die Update-Prüfung beim Start.

### Befehlszeile

`getcat-cli` wird direkt in den Desktop-Paketen (macOS `.app`, Linux `.tar.gz` / `.deb`, Windows `.msi`) mitgeliefert und zudem als eigenständiges Archiv `getcat-cli-<os>-<arch>` über GitHub Releases bereitgestellt. Es greift standardmäßig strikt schreibgeschützt auf dasselbe Datenverzeichnis (oder `--data-dir`) zu und eignet sich sicher für CI oder Git-verwaltete Arbeitsbereiche:

```bash
getcat-cli run "API/Users" --env Staging --data rows.csv --reporter junit --out report.xml
getcat-cli run "API/Users" --concurrency 32 --duration 30 --reporter html --out load.html
getcat-cli mcp                           # lokaler schreibgeschützter Stdio-MCP-Server (--allow-write zum Bearbeiten)
getcat-cli mock "API/Users" --port 4010  # lokaler schreibgeschützter HTTP-Mock-Server
```

Zusätzlich stehen die Probes `getcat-cli stun` und `getcat-cli webrtc` bereit. `getcat-cli run` beendet sich mit 0, wenn alles erfolgreich ist, mit 1 bei fehlgeschlagener Anfrage oder Assertion und mit 2 bei Aufruf- oder Datenfehlern. Aus dem Quellcode bauen Sie es mit `cargo build --release -p getcat-cli`; `getcat-cli --help` listet alle Unterbefehle und Optionen auf.

### Arbeitsbereiche & Verschlüsselung

Beim Erstellen eines Arbeitsbereichs unterscheidet GetCat zwischen **Lokalen Arbeitsbereichen** (Standard, einzelnes Gerät, standardmäßig unverschlüsselt mit optionaler rein lokaler Verschlüsselung) und **Geteilten Arbeitsbereichen** (Zusammenarbeit über Git-Ordner oder Remote-Sync via OSS / S3 / WebDAV). Pro Arbeitsbereich stehen vier Verschlüsselungsmodi zur Wahl:

- **Post-Quanten-Team-Verschlüsselung**: `ML-KEM-768 + X25519` + `ChaCha20-Poly1305` mit `ML-DSA-65`-Admin-signierter Richtlinie — Autorisierung und Widerruf pro Mitglied und CI-Schlüssel für Git- und OSS-Teams.
- **Gemeinsame Team-Passphrase**: `PBKDF2-HMAC-SHA256` + `ChaCha20-Poly1305` — entsperrt geteilte Secrets im Team oder geräteübergreifend mit einer einzigen Passphrase, ganz ohne Austausch öffentlicher Schlüssel.
- **Nur lokale Secret-Verschlüsselung**: geteilte Dateien speichern nur Platzhalter; die eigentlichen Secret-Werte bleiben lokal verschlüsselt in `secrets.enc` (geschützt durch OS-Schlüsselbund oder lokalen Schlüsselspeicher).
- **Keine Verschlüsselung (Klartext)**: Standard für persönliche lokale Arbeitsbereiche; schreibt Variablenwerte als Klartext-JSON ohne Schlüsseleinrichtung.

Ausführliche Anleitungen: [Arbeitsbereiche (Lokal vs. Geteilt)](https://getcat.io/de/docs/workspaces) · [Verschlüsselungsmodi im Detail](https://getcat.io/de/docs/encryption) · [Git & Remote-Sync](https://getcat.io/de/docs/sync)

### Datenverzeichnis

Wählen Sie unter **Einstellungen → Daten** ein Datenverzeichnis aus oder stellen Sie das Standardverzeichnis wieder her. Änderungen werden **nach einem Neustart von GetCat** wirksam. Ein leeres Verzeichnis startet einen frischen Arbeitsbereich; vorhandene GetCat-Daten im ausgewählten Verzeichnis werden beim Neustart geladen. Das bisherige Verzeichnis wird weder automatisch verschoben noch gelöscht.

Die Tabelle listet die **System-Standardverzeichnisse** auf, die stets die Quelle für „Aus System-Standardverzeichnis migrieren“ sind. Die Migration kopiert in ein Ziel ohne GetCat-Daten, behält die Quelle bei und überschreibt oder mischt niemals vorhandene Daten. Nutzen Sie sie nach der Auswahl eines anderen Verzeichnisses und vor dem Neustart.

Eine neue **portable Windows-EXE** verwendet `GetCatData` neben der ausführbaren Datei. Vorhandene Daten daneben haben Vorrang; gibt es dort keine, enthält das Systemverzeichnis aber ältere Daten, nutzt GetCat dieses Verzeichnis weiter. Das Wiederherstellen des Standards wählt `GetCatData` neben der EXE für die portable Windows-Version bzw. das unten stehende Systemverzeichnis für die installierte Windows-Version und andere Plattformen.

Die Verzeichniswahl wird separat gespeichert: `getcat-storage.json` neben der portablen Windows-EXE oder `storage-location.json` im System-Standardverzeichnis bei allen anderen Versionen. Der portable Standard nutzt einen relativen Pfad, sodass der gesamte Ordner verschoben werden kann; benutzerdefinierte Pfade werden absolut gespeichert.

Die Migration kopiert einen Snapshot vom Startzeitpunkt; spätere Änderungen verbleiben im aktuellen Verzeichnis. Ein Ziel einer abgebrochenen Migration wird beim Start abgelehnt: behalten Sie dessen Dateien und wählen Sie ein anderes Verzeichnis.

| Plattform | Verzeichnis |
|---|---|
| macOS | `~/Library/Application Support/GetCat/` |
| Linux | `$XDG_DATA_HOME/getcat/` (Standard: `~/.local/share/getcat/`) |
| Windows | `%APPDATA%\GetCat\data\` |

```
workspace.json          # Tab-Reihenfolge, Seitenleiste, Teilungsrichtung, Design-Präferenz
settings.json           # Anwendungseinstellungen
collections.json        # Ordnerbaum und Ordnereinstellungen
variables.json          # globale / Ordner- / Umgebungsvariablen
history.json            # Anfrageverlauf (history/<id>.body speichert Antworten, sofern aktiviert)
cookies.json            # Cookie-Jar, eines pro Umgebung
oauth_tokens.json       # zwischengespeicherte OAuth-2.0-Tokens
schedules.json          # geplante Aufgaben (Einmalig / Intervall / Täglich / Cron)
requests/<ulid>.json    # eine Datei pro gespeicherter Anfrage
drafts/<tab-id>.json    # ein Entwurf pro Tab
```

Schreibvorgänge sind atomar (temporäre Datei → Umbenennen), sodass ein Absturz niemals halb geschriebene Dateien hinterlässt; Dateien, die nicht geparst werden können, werden in `.corrupt-<Zeitstempel>` umbenannt und übersprungen. Header wie `Authorization` werden im Klartext gespeichert (genauso wie in den lokalen Speichern von Postman und Insomnia), unter Unix mit Dateiberechtigung 0600.

## Entwicklung

### Architektur

```
crates/
├─ getcat-core   # UI-freier Kern: Anfrage-Modell, Multiprotokoll-Versand (HTTP/1–3, gRPC, GraphQL, SSE, WS, Socket.IO, MQTT, MCP, S3, WebDAV, STUN/WebRTC, DIAG),
│                #   Stufenmodell großer Antworten, Variablen, QuickJS-Skripte, Import/Export, Runner & Lasttests, lokaler Mock- & MCP-Server, Git- & JSON-Speicher
├─ getcat-app    # GPUI-Oberfläche: Workspace- / RequestTab-Zustand, Drawer und Dialoge, i18n, In-App-Updates
├─ getcat-cli    # CLI-Runner, Lasttester, lokaler MCP- / Mock-Server & Netzwerk-Probes (Binary getcat-cli), standardmäßig schreibgeschützt
└─ gpui-tokio    # tokio ⇄ gpui-Brücke (portiert aus Zed)
```

- Die UI basiert auf Zeds [gpui](https://github.com/zed-industries/zed/tree/main/crates/gpui) sowie [GPUI Kit](https://github.com/longbridge/gpui-kit) (der gpui-component-Bibliothek). Die App hängt ausschließlich von der crates.io-Crate `gpui-kit` (`1.1`) ab, die das passende `gpui`-Release (`0.3`) festpinnt.
- Die Netzwerkkommunikation läuft auf der tokio-Runtime und sendet Ergebnisse über einen Channel zurück an den GPUI-Hauptthread; Hintergrundarbeit (Formatierung, Indexierung) ist in `catch_unwind` gekapselt, sodass eine Panic lediglich als „Fehler bei der Hintergrundverarbeitung“ erscheint.
- Es gibt keine Datenbank: `getcat-core/src/store` übernimmt Lese- und Schreibvorgänge, wobei Schreibzugriffe in einem dedizierten Thread über 500 ms zusammengefasst werden.

### Kompilieren und Debuggen

- Rust ≥ 1.100 (Edition 2024). macOS benötigt keine zusätzliche Toolchain; Linux benötigt Vulkan sowie Wayland- / X11- / fontconfig-Header (die vollständige Liste steht in `.github/workflows/ci.yml`); Windows benötigt die MSVC-Toolchain, Direct3D 11 ist im Windows SDK enthalten.
- App-Logo: `crates/getcat-app/assets/logo/getcat-art.svg` (vollständig) und `getcat-art-mini.svg` (vereinfacht, für ≤ 32 px) sind die Originale, und `scripts/gen-logo.py` setzt sie zu Ausgaben für ein helles und ein dunkles Farbschema zusammen — den eingebetteten `getcat.png` und `getcat-mini.png` (hell, jeweils mit `-dark`-Gegenstück; die App wechselt passend zum Design), der macOS-Symbolquelle `resources/macos/getcat-1024.png` und dem Windows-EXE-Symbol `resources/windows/getcat.ico`. Nach Änderungen am Logo das Skript manuell erneut ausführen und die Ausgaben committen (die CI erzeugt sie nicht; erfordert `pip install pillow numpy`, und `tools/svg-raster` rastert die SVGs).
- Symbol und Versionsinformationen der Windows-EXE werden von `crates/getcat-app/build.rs` eingebettet, jedoch nur bei nativer Kompilierung unter Windows (eine unter macOS cross-kompilierte EXE hat kein Symbol). Der Installer ist in `crates/getcat-app/resources/windows/GetCat.wxs` definiert und erfordert WiX v6: `dotnet tool install --global wix --version 6.*`.

```bash
cargo run -p getcat-app                         # starten
cargo test --workspace                          # Unit- + wiremock- + gpui-TestAppContext-Tests
RUST_LOG=debug cargo run -p getcat-app          # Log-Level ändern
cargo run -p getcat-app --features inspector    # Element-Inspektor: ⌘⌥I / Ctrl+Shift+I zeigt IDs und Rollen
GETCAT_UPDATE_CHECK=1 cargo run -p getcat-app   # auch Dev-Builds prüfen beim Start auf Updates (nur Prüfung, keine Installation)
```

Lokale Test-Endpunkte: `tools/testserver/server.py` ist ein abhängigkeitsfreier Server (nur Python-Standardbibliothek), der sich absichtlich widerspenstig verhält — langsame Antworten, riesige Bodies (1 / 5 / 10 / 20 / 50 MB), tröpfelndes Chunked-Streaming, LLM-SSE-Streams (sowohl im OpenAI- als auch im Anthropic-Ereignisformat, inkl. Usage), ein minimaler MCP-Endpunkt, beliebige Statuscodes, Verbindungsabbrüche mitten in der Übertragung und Fluten übergroßer Antwort-Header. Nutzen Sie ihn, um das Stufenmodell für große Antworten, Streaming-Fortschritt und Abbruch manuell zu testen. Die Startseite listet jeden Endpunkt samt Parametern auf, und jedes Beispiel kopiert eine vollständige URL direkt in GetCat.

```bash
python3 tools/testserver/server.py                             # 127.0.0.1:8765, Startseite = Endpunktliste
python3 tools/testserver/server.py --port 9000 --host 0.0.0.0  # anderer Port / von anderen Geräten erreichbar
```

Vor jedem Commit: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`. Die CI läuft auf Abruf (`gh workflow run ci.yml`), baut und testet auf allen drei Plattformen und blockiert Copyleft-Abhängigkeiten mit cargo-deny.

## Lizenz

[Apache-2.0](LICENSE). Die Liste der Drittanbieter-Abhängigkeiten befindet sich in [THIRD-PARTY.md](THIRD-PARTY.md).
