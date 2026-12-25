<div align="right">
<a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <b>日本語</b> · <a href="README.fr.md">Français</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a>
</div>

<div align="center">

<img src="crates/getcat-app/assets/logo/getcat.png" width="128" alt="GetCat">

# GetCat

**Rust + [GPUI](https://gpui.rs) 製のネイティブ・クロスプラットフォーム HTTP API クライアント**

No Postman, Just GetCat!

GPU レンダリング · 低リソース · アカウント不要 · データは完全ローカル · No Electron, No Tauri, No WebView

[![License](https://img.shields.io/badge/License-Apache%202.0-007EC6?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.100%2B-CE422B?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org)
[![GPUI](https://img.shields.io/badge/UI-GPUI-8B5CF6?style=flat-square)](https://gpui.rs)
[![macOS](https://img.shields.io/badge/macOS-000000?style=flat-square&logo=apple&logoColor=white)](https://github.com/finch-xu/GetCat/releases)
[![Linux](https://img.shields.io/badge/Linux-FCC624?style=flat-square&logo=linux&logoColor=black)](https://github.com/finch-xu/GetCat/releases)
[![Windows](https://img.shields.io/badge/Windows-0078D6?style=flat-square&logo=windows&logoColor=white)](https://github.com/finch-xu/GetCat/releases)

[ドキュメント](https://getcat.io/ja/docs) · [公式サイト](https://getcat.io/ja/) · [ベンチマーク](https://getcat.io/ja/benchmark) · [![Ask DeepWiki](https://img.shields.io/badge/DeepWiki-Ask%20AI-0EA5E9?style=flat-square)](https://deepwiki.com/finch-xu/GetCat)

<img src="assets/screenshot-ja.webp" width="900" alt="GetCat のメインウィンドウ：左がリクエストビルダー、右がレスポンスビューア">

</div>

## ハイライト

- **ネイティブの高速性と圧倒的な省メモリ・低 CPU 負荷**：Rust + GPUI による GPU レンダリングのネイティブウィンドウ（Electron / Tauri / WebView 不使用）。コールドスタート約 `0.76 s`、アイドル時 CPU `0%`・定常メモリ約 `73 MB` で動作し、ゼロコピー・ストリーミングと 3 段階レンダリングにより 50 MB JSON のピークメモリは主流の Electron 製クライアント比で **17.9 倍省メモリ**、数百 MB のレスポンスでも UI が固まりません。
- **全 13 プロトコルを 1 つに集約**：HTTP REST だけでなく、**HTTP/1.1 · HTTP/2 · HTTP/3 (QUIC)**、**gRPC**（`.proto` と Server Reflection、Unary・双方向ストリーミング）、**GraphQL**（スキーマ introspection・補完・WebSocket サブスクリプション）、**SSE**、**WebSocket**、**Socket.IO**、**MQTT**（3.1.1 / 5.0）、**MCP**（Streamable HTTP / SSE / ローカル Stdio 対応 3 ペインコンソール）、**S3**（AWS S3・Cloudflare R2・Aliyun OSS・Tencent COS・MinIO ブラウズ、SigV4 分解、署名付き URL）、**WebDAV**（`PROPFIND`・`207 Multi-Status` ブラウズ＆HTTP Wire Trace）、**STUN / TURN**、ヘッドレス **WebRTC**、ワンストップの**ネットワーク診断（`DIAG`）**（DNS・特権不要 traceroute・TLS / 証明書チェーン監査）まで標準搭載。
- **HTTP/3 指定・カスタム TLS/DNS・モダン認証**：リクエスト単位で **HTTP/3 (QUIC)**・`HTTP/2`・`HTTP/1.1` を明示指定し、個別タイムアウト・リダイレクト・Unix ドメインソケットを設定可能。**TLS 1.2 / 1.3** の固定、接続再利用や**ポスト量子ハイブリッド鍵交換（`X25519MLKEM768`）**、カスタム**ルート CA（PEM）**・**DNS 解決上書き**（WebSocket / GraphQL / gRPC / MQTT を横断するプロキシ・カスタム CA・mTLS 対応）、DNS / TCP / TLS / TTFB / ダウンロードのウォーターフォール、および **JWT Bearer**・**OAuth 2.0**（PKCE / Client Credentials / Password / Device Code）・AWS SigV4・Digest・API Key 認証を備えています。
- **AI エージェント連携（内蔵ローカル MCP サーバー）・LLM ストリーミング・モデル比較**：同梱の **`getcat-cli mcp` ローカル MCP サーバー**で **Claude Code・Cursor・Windsurf・VS Code・Codex** からワークスペースを Stdio 経由で利用可能（既定で厳格な読み取り専用、シークレット自動マスク＋`Prod Guard`、オプトインの `--allow-write` 編集対応）。SSE / NDJSON をライブ Markdown 描画しつつ **OpenAI・Anthropic・Google Gemini（`generateContent` / Interactions API）・DeepSeek / Qwen・Ollama** の **TTFT・推論トークン・初回回答レイテンシ・生成速度（`tok/s`）**を計測し、2〜4 モデルの並列比較や MCP クライアント設定の入出力に対応します。
- **ローカルファースト JSON・ビジュアル Git ソース管理・ゼロクラウド同期**：アカウント不要・テレメトリなし・クラウド強制なし。データはすべて人間が読めるローカル JSON で、内蔵の**ビジュアル Git ソース管理**（タイトルバーのブランチ / 同期カプセル、シークレットマスク付きセマンティック差分、ベジェ曲線のコミットツリー、ブランチ管理・rebase / merge コンフリクト解消、`CATALOG.md` 自動維持）、**S3 / OSS / WebDAV** セルフホスト同期、4 種類のワークスペース暗号化（ポスト量子チーム暗号化 `ML-KEM-768` 含む）、同梱 CLI `getcat-cli` を備えています。
- **スクリプト・負荷テスト・ローカルモック＆キャプチャ・オープンエコシステム**：サンドボックス JS 前後スクリプト（Postman `pm.*` 互換シム付き）とビジュアル JSON Schema / XPath / Regex アサーション、`{{変数}}` リアルタイム補完・環境継承・`$faker` パイプ・宣言的 `$response` チェーン・任意の 1Password `{{$op.*}}`、**スケジュールタスク（`Cron`）**・並列**負荷テスト**＆単一 HTML レポート・ローカル**モックサーバー＆HTTP / HTTPS キャプチャプロキシ**、さらに **cURL・Postman・Bruno・Insomnia・OpenAPI・HAR** のインポート、**OpenAPI 3.1** やオフライン **HTML5 / Markdown API ドキュメント**出力、**11 言語コード生成**に対応。
- **3 OS 共通の UI と 7 言語対応**：**macOS・Linux・Windows**（単一ファイルのポータブル版あり）で統一されたネイティブ操作感を提供。リッチレスポンスビューアー（GPU 画像プレビュー・バイナリ **Hex**・**XML**・仮想化 **JSON テーブル**）、10 種のカラーテーマ（WCAG AAA ハイコントラスト含む）、カスタムショートカット、**English** · **简体中文** · **繁體中文** · **日本語** · **Français** · **Deutsch** · **Español** の 7 言語を標準内蔵しています。

## パフォーマンス実測

Apple M5（24 GB RAM / macOS）の同一ローカル環境にて、GetCat（ネイティブ Rust + GPUI）と **「製品 X」**（Electron 技術で構築された主流デスクトップ API クライアント）のプロセスツリー全体（`phys_footprint` / CPU）を比較しました：

- **50 MB JSON レスポンスのピークメモリが 17.9 倍省メモリ**（`199 MB` vs. `3,549 MB`、CPU ピーク `34.6%` vs. `495.5%`）、タブ閉鎖 20 秒後の回復メモリも **8.9 倍省メモリ**（`96 MB` vs. `851 MB`）。
- **アプリ容量 8.9 倍軽量**（`53.6 MB` vs. `478.4 MB`）、**コールドスタート 5.2 倍高速**（`0.76 s` vs. `4.01 s`）、**20 リクエスト開閉後の定常メモリ 5.1 倍省メモリ**（`106 MB` / `0.00%` CPU vs. `545 MB`）。

<p align="center">
  <a href="https://getcat.io/ja/benchmark">
    <img src="assets/benchmark-overview.webp" width="900" alt="GetCat と製品 X のパフォーマンス概要">
  </a>
</p>

<p align="center">
  <a href="https://getcat.io/ja/benchmark">
    <img src="assets/benchmark-stress.webp" width="900" alt="GetCat と製品 X の 50 MB JSON・SSE 負荷曲線">
  </a>
</p>

👉 **[macOS・Windows 11・v1.5 → v1.6 のインタラクティブ計測レポートを見る →](https://getcat.io/ja/benchmark)**

## インストール

お使いのプラットフォーム向けのパッケージをダウンロードしてください [GitHub Releases](https://github.com/finch-xu/GetCat/releases)

<table>
  <thead>
    <tr><th>プラットフォーム</th><th>ファイル</th><th>ダウンロード</th><th>備考</th></tr>
  </thead>
  <tbody>
    <tr><td>macOS（Apple Silicon）</td><td><code>GetCat-macos-arm64.dmg</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-macos-arm64.dmg">グローバル</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-macos-arm64.dmg">中国ミラー</a></td><td rowspan="2">署名・公証済み。「アプリケーション」にドラッグするだけ</td></tr>
    <tr><td>macOS（Intel）</td><td><code>GetCat-macos-x64.dmg</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-macos-x64.dmg">グローバル</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-macos-x64.dmg">中国ミラー</a></td></tr>
    <tr><td>Linux（x64）</td><td><code>GetCat-linux-x64.tar.gz</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-linux-x64.tar.gz">グローバル</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-linux-x64.tar.gz">中国ミラー</a></td><td rowspan="2">展開すると <code>getcat</code> が出てきます。動作要件は下記</td></tr>
    <tr><td>Linux（arm64）</td><td><code>GetCat-linux-arm64.tar.gz</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-linux-arm64.tar.gz">グローバル</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-linux-arm64.tar.gz">中国ミラー</a></td></tr>
    <tr><td>Windows（ポータブル版、x64） <strong>推奨</strong></td><td><code>GetCat-windows-x64.exe</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-x64.exe">グローバル</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-x64.exe">中国ミラー</a></td><td rowspan="2">単一ファイル。どこに置いても動きます。動作要件は下記</td></tr>
    <tr><td>Windows（ポータブル版、arm64） <strong>推奨</strong></td><td><code>GetCat-windows-arm64.exe</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-arm64.exe">グローバル</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-arm64.exe">中国ミラー</a></td></tr>
    <tr><td>Windows（インストーラー版、x64）</td><td><code>GetCat-windows-x64.msi</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-x64.msi">グローバル</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-x64.msi">中国ミラー</a></td><td rowspan="2">ユーザー単位にインストール、管理者権限は不要。スタートメニューから起動できます</td></tr>
    <tr><td>Windows（インストーラー版、arm64）</td><td><code>GetCat-windows-arm64.msi</code></td><td><a href="https://github.com/finch-xu/GetCat/releases/latest/download/GetCat-windows-arm64.msi">グローバル</a> · <a href="https://d.mirror.catonthe.top/GetCat/GetCat-windows-arm64.msi">中国ミラー</a></td></tr>
  </tbody>
</table>

<details>
<summary>対応する Linux ディストリビューション</summary>

2022 年以降の主要なデスクトップディストリビューションで動きます：**Ubuntu 22.04+**、**Debian 12+**、**Fedora 36+**、**Linux Mint 21+**、**openSUSE Leap 15.6+**、および Arch や openSUSE Tumbleweed などのローリングリリース。これらのグラフィックスドライバーは最初から動くので、追加でインストールするものはありません。

これより古いリリースでは動きません：Ubuntu 20.04、Debian 11、RHEL / Rocky / AlmaLinux 9 はいずれも glibc 2.35 という下限を下回っています。

展開して `./getcat` を実行するだけで動きます。アプリ一覧（Ubuntu の「アプリケーションを表示」）や Dock に出したい場合は、**設定 → 一般 → アプリケーションメニューに追加** をオンにしてください。GetCat がランチャーとアイコンを `~/.local/share` 以下に書き込み、以後は Super キーで検索して起動でき、右クリックの「お気に入りに追加」で Dock に固定できます。オフにすると削除されます。Wayland ではウィンドウと Dock のアイコンもこのランチャーから取られるため、オンにしていないと汎用アイコンが表示されます。

ランチャーは現在の実行ファイルを指すので、先に `getcat` を固定の場所へ置いてからオンにしてください。例：

```bash
tar -xzf GetCat-linux-x64.tar.gz
install -Dm755 getcat ~/.local/bin/getcat
~/.local/bin/getcat
```

あとでファイルを移動した場合は、スイッチを一度オフにしてからオンにし直すとパスが更新されます。

</details>

<details>
<summary>Linux で起動後に画面が真っ黒になる、または Vulkan / GPU が見つからないエラーが出る</summary>

UI は Vulkan 経由で GPU がレンダリングしています。デスクトップ向けディストリビューションには通常ドライバーが入っているので、まず確認してください：

```bash
vulkaninfo --summary
```

何も出力されない、またはデバイスが見つからないと表示される場合は、GPU に合わせてドライバーをインストールします：

| 環境 | コマンド |
|---|---|
| Ubuntu / Debian ＋ Intel・AMD の GPU | `sudo apt install mesa-vulkan-drivers` |
| Fedora ＋ Intel・AMD の GPU | `sudo dnf install mesa-vulkan-drivers` |
| Arch ＋ Intel・AMD の GPU | `sudo pacman -S vulkan-intel` または `vulkan-radeon` |
| NVIDIA の GPU | プロプライエタリドライバー（例：`nvidia-driver-550`）を入れてください。オープンソースの nouveau は Vulkan に対応していません |
| 仮想マシン / GPU なし | `mesa-vulkan-drivers` を入れると lavapipe のソフトウェアレンダリングにフォールバックします。動きますが遅いです |

</details>

<details>
<summary>対応する Windows のバージョン</summary>

**Windows 10 1803（2018 年 4 月更新）以降**、または Windows 11 が必要です。UI は Direct3D 11 でレンダリングするため、2010 年前後のグラフィックスハードウェアがあれば十分で（feature level 10.1 以上）、DirectX 12 は必要ありません。

どちらのビルドでも使えますが、ポータブル版をおすすめします（Snapdragon 搭載ノートなどの ARM デバイスでは `-arm64` のパッケージを選んでください）：

- **`GetCat-windows-<arch>.exe`（ポータブル版、推奨）**：単一ファイル。USB メモリでも任意のディレクトリでも、置いてダブルクリックするだけです。レジストリには何も書きません。
- **`GetCat-windows-<arch>.msi`（インストーラー版）**：`%LOCALAPPDATA%\Programs\GetCat` にインストールします。管理者権限は不要で、スタートメニューに GetCat が追加され、「アプリと機能」からアンインストールできます。

アプリ内アップデートはどちらにも対応しています。MSI でインストールした場合は新しい MSI を取得してサイレントにアップグレードし、ポータブル版は自分の exe を置き換えます。

どちらもまだコード署名をしていないため、初回起動時に SmartScreen に止められます。ポータブル版の exe は「詳細情報」→「実行」、MSI はインストーラーなので警告がより目立ちますが、同じ手順で先に進めます。

</details>

## 使い方

1. メソッドを選び、URL を入力して **⌘ Enter**（Windows / Linux は Ctrl Enter）で送信します。
2. Params / Headers / Body タブでパラメータを入力します。URL 内の `{name}` は Path パラメータの表に自動で現れます。
3. レスポンス欄でステータス / 所要時間 / サイズを確認し、**Pretty・Raw・Markdown・JSON テーブル・XML・画像・Hex** ビューを切り替え、**⌘ F** でレスポンス内を検索したり、ファイルに保存したりできます。
4. **⌘ S** でリクエストをサイドバーに保存すると、あとからクリックして呼び出せます。保存時にフォルダを選び、フォルダを右クリックするとフォルダ設定・実行・エクスポートができます。
5. **⌘ K** でコマンドパレットを開き、コマンド・保存したリクエスト・フォルダ・環境・履歴にすばやく移動できます。
6. 左側のレールでは**保存済み**コレクション、**アクティビティ**（実行中タスク・スケジュール・全 13 プロトコル履歴）、**37 件のテンプレート**、**Git ソース管理**、**MCP サーバー（AI エージェント）**を切り替えられます。右側のレールには **11 言語コード生成**、**cURL / Postman / Bruno / Insomnia / OpenAPI / HAR インポート**、変数、Cookies、**コレクションランナー＆負荷テスト**、**スケジュールタスク**、**モック＆キャプチャ**、**モデル比較**が並びます。URL 左側のメニューでリクエスト種別を選択できます：HTTP メソッド、**GraphQL**、**gRPC**、**SSE**、**WebSocket**、**Socket.IO**、**MQTT**、**MCP**、**S3**、**WebDAV**、**STUN / TURN**、**WebRTC**、**ネットワーク診断（`DIAG`）**。

| 操作 | macOS | Windows / Linux |
|---|---|---|
| 送信 | ⌘ Enter | Ctrl Enter |
| 新しいタブ / タブを閉じる | ⌘ T / ⌘ W | Ctrl T / Ctrl W |
| サイドバーを折りたたむ | ⌘ B | Ctrl B |
| リクエストを保存 | ⌘ S | Ctrl S |
| レスポンス内を検索 | ⌘ F | Ctrl F |
| コマンドパレット | ⌘ K | Ctrl K |
| 設定 | ⌘ , | Ctrl , |

設定では、UI の言語（システムに追従 / English / 簡体字中国語 / 繁体字中国語 / 日本語 / フランス語 / ドイツ語 / スペイン語）、カラーテーマとハイコントラスト、UI / エディタフォント、ショートカットのカスタマイズ、リクエストのタイムアウト、リダイレクト、TLS 検証、カスタムルート CA と DNS 上書き、プロキシ、クライアント証明書、Cookie、履歴の保持、デスクトップ通知、起動時にアップデートを確認するかどうかを変更できます。

### コマンドライン

`getcat-cli` はデスクトップ向けパッケージ（macOS `.app`・Linux `.tar.gz` / `.deb`・Windows `.msi`）に同梱されているほか、GitHub Releases で単体アーカイブ `getcat-cli-<os>-<arch>` も配布しています。同じデータディレクトリ（または `--data-dir`）を既定で厳格な読み取り専用として扱うため、CI や Git 管理のワークスペースでも安全に利用できます：

```bash
getcat-cli run "API/Users" --env Staging --data rows.csv --reporter junit --out report.xml
getcat-cli run "API/Users" --concurrency 32 --duration 30 --reporter html --out load.html
getcat-cli mcp                           # ローカル読み取り専用 Stdio MCP サーバー（--allow-write で編集有効化）
getcat-cli mock "API/Users" --port 4010  # ローカル読み取り専用 HTTP モックサーバー
```

`getcat-cli stun` や `getcat-cli webrtc` のプローブも備えます。`getcat-cli run` はすべて成功すれば終了コード 0、リクエストやアサーションが失敗すれば 1、引数やデータのエラーは 2 です。ソースからのビルドは `cargo build --release -p getcat-cli`、全サブコマンドとオプションは `getcat-cli --help` で確認できます。

### ワークスペースと暗号化方式

ワークスペース作成時、GetCat では**ローカルワークスペース**（既定、単一端末の個人利用向け、初期状態は暗号化なしで必要に応じてローカル暗号化を選択可）と**共有ワークスペース**（Git フォルダや OSS / S3 / WebDAV リモート同期向け）を切り替えて作成できます。4 つの暗号化方式を選択できます：

- **耐量子チーム暗号化**：`ML-KEM-768 + X25519` + `ChaCha20-Poly1305` と `ML-DSA-65` 管理者署名により、Git / OSS チームでメンバーや CI 単位の認可・剥奪を行えます。
- **共有パスフレーズ暗号化**：`PBKDF2-HMAC-SHA256` + `ChaCha20-Poly1305` を用い、公開鍵の交換なしで共通パスフレーズのみでチームシークレットを復号します。
- **ローカル鍵のみ暗号化**：共有ファイルにはプレースホルダのみを保存し、実際のシークレット値は各端末の `secrets.enc`（OS キーチェーンまたはローカル鍵ストアで保護）に暗号化保存します。
- **暗号化なし（平文）**：ローカルワークスペースの既定設定で、鍵設定不要のまま平文 JSON で保存します。

詳細ガイド：[ワークスペース（ローカル vs 共有）](https://getcat.io/ja/docs/workspaces) · [暗号化方式の比較と手順](https://getcat.io/ja/docs/encryption) · [Git・リモート同期](https://getcat.io/ja/docs/sync)

### データディレクトリ

**設定 → データ** で保存先を選択したり、既定の場所に戻したりできます。変更は **GetCat の再起動後** に反映されます。空の場所は新しいワークスペースになり、既存の GetCat データがある場所では再起動後にそのデータを読み込みます。元のデータは自動的に移動・削除されません。

下表は **システム既定のディレクトリ** です。「システム既定の場所からデータを移行」のコピー元は常にこの場所です。別の保存先を選択して再起動する前に実行してください。GetCat データのない場所にのみコピーし、元のデータは保持します。上書きやマージは行いません。

新規の **Windows ポータブル exe** は exe と同じ場所の `GetCatData` を使用します。既存の同階層データが優先され、そこにデータがなくシステムの場所に旧データがある場合は、旧保存先を引き続き使用します。既定に戻すと、ポータブル版は `GetCatData`、インストール版と他のプラットフォームは下表の場所になります。

保存先の指定は、ポータブル Windows では exe と同じ場所の `getcat-storage.json`、他のバージョンではシステムの場所の `storage-location.json` に保存されます。ポータブルの既定位置は相対指定なのでフォルダー全体を移動できます。カスタム位置は絶対パスです。

移行開始時のデータをコピーします。その後の変更は現在の保存先に残ります。移行が中断された保存先は起動時に拒否されます。ファイルを保持して別の場所を選択してください。

| プラットフォーム | ディレクトリ |
|---|---|
| macOS | `~/Library/Application Support/GetCat/` |
| Linux | `$XDG_DATA_HOME/getcat/`（既定は `~/.local/share/getcat/`） |
| Windows | `%APPDATA%\GetCat\data\` |

```
workspace.json          # タブの順序、サイドバー、分割方向、テーマの設定
settings.json           # アプリケーションの設定
collections.json        # フォルダツリーとフォルダ設定
variables.json          # グローバル / フォルダ / 環境の変数
history.json            # リクエスト履歴（「レスポンスを保存」が有効なら本文は history/<id>.body）
cookies.json            # Cookie ジャー（環境ごとに 1 つ）
oauth_tokens.json       # OAuth 2.0 トークンのキャッシュ
schedules.json          # スケジュールタスク（1 回限り / 間隔 / 毎日 / Cron）
requests/<ulid>.json    # 保存したリクエスト 1 件につき 1 ファイル
drafts/<tab-id>.json    # タブ 1 つにつき下書き 1 ファイル
```

書き込みはアトミック（一時ファイル → 置き換え）なので、クラッシュしても中途半端なファイルは残りません。パースに失敗したファイルは `.corrupt-<タイムスタンプ>` にリネームしてスキップします。`Authorization` などのヘッダーは平文で保存され（Postman や Insomnia のローカルストアと同じです）、Unix ではファイルのパーミッションは 0600 です。

## 開発

### アーキテクチャ

```
crates/
├─ getcat-core   # UI 非依存コア：リクエストモデル、多プロトコル送信（HTTP/1–3・gRPC・GraphQL・SSE・WS・Socket.IO・MQTT・MCP・S3・WebDAV・STUN/WebRTC・DIAG）、
│                #   大きなレスポンスの段階分けとディスク退避、変数と QuickJS スクリプト、入出力、ランナー＆負荷テスト、ローカルモック＆MCP サーバー、Git・JSON ストレージ
├─ getcat-app    # GPUI の UI：Workspace / RequestTab の状態、各ドロワーとダイアログ、多言語対応、アプリ内アップデート
├─ getcat-cli    # CLI ランナー・負荷テスト・ローカル MCP / モックサーバー・ネットワークプローブ（バイナリ getcat-cli）、既定で読み取り専用
└─ gpui-tokio    # tokio ⇄ gpui ブリッジ（Zed より移植）
```

- UI は Zed の [gpui](https://github.com/zed-industries/zed/tree/main/crates/gpui) と [GPUI Kit](https://github.com/longbridge/gpui-kit)（gpui-component のコンポーネントライブラリ）で作られています。アプリが依存するのは crates.io の `gpui-kit`（`1.1`）1 つだけで、対応する `gpui`（`0.3`）のバージョンはそこで固定されます。
- 通信は tokio ランタイム上で動き、結果はチャネル経由で GPUI のメインスレッドへ戻ります。バックグラウンド処理（整形・インデックス作成）は `catch_unwind` で包んであるため、panic は「バックグラウンド処理エラー」として表示されるだけです。
- データベースはありません。`getcat-core/src/store` が読み書きを担当し、書き込みは専用スレッドで 500 ms 分をまとめて行います。

### ビルドとデバッグ

- Rust ≥ 1.100（edition 2024）。macOS では追加のツールチェーンは不要です。Linux では Vulkan と Wayland / X11 / fontconfig のヘッダーが必要です（一覧は `.github/workflows/ci.yml`）。Windows では MSVC ツールチェーンが必要で、Direct3D 11 は Windows SDK に含まれています。
- アプリのロゴ：`crates/getcat-app/assets/logo/getcat-art.svg`（完全版）と `getcat-art-mini.svg`（32 px 以下用の簡略版）が元画像で、`scripts/gen-logo.py` がそこからライト / ダーク 2 種類の配色で成果物 —— アプリに埋め込む `getcat.png` と `getcat-mini.png`（ライト版。それぞれ `-dark` のダーク版があり、アプリはテーマに合わせて切り替えます）、macOS のアイコン元画像 `resources/macos/getcat-1024.png`、Windows の exe アイコン `resources/windows/getcat.ico` —— を生成します。ロゴを変更したら手動でスクリプトを再実行し、成果物をコミットしてください（CI では生成しません。`pip install pillow numpy` が必要で、SVG のラスタライズは `tools/svg-raster` が行います）。
- Windows の exe アイコンとバージョン情報は `crates/getcat-app/build.rs` が埋め込みますが、有効なのは Windows 上でネイティブにコンパイルしたときだけです（macOS からクロスコンパイルした exe にアイコンは付きません）。インストーラーは `crates/getcat-app/resources/windows/GetCat.wxs` で定義されており、WiX v6 が必要です：`dotnet tool install --global wix --version 6.*`。

```bash
cargo run -p getcat-app                         # 実行
cargo test --workspace                          # ユニット + wiremock + gpui TestAppContext のテスト
RUST_LOG=debug cargo run -p getcat-app          # ログレベルの変更
cargo run -p getcat-app --features inspector    # 要素インスペクタ：⌘⌥I / Ctrl+Shift+I で id / role を確認
GETCAT_UPDATE_CHECK=1 cargo run -p getcat-app   # 開発ビルドでも起動時にアップデートを確認（確認のみ、インストールはしない）
```

ローカルのテスト用エンドポイント：`tools/testserver/server.py` は依存ゼロ（Python 標準ライブラリのみ）の小さなサーバーで、わざと扱いにくいエンドポイントを揃えています —— 遅いレスポンス、巨大なボディ（1 / 5 / 10 / 20 / 50 MB）、chunked の細切れ送信、LLM の SSE ストリーム（OpenAI と Anthropic 両方のイベント形式、usage 付き）、最小限の MCP エンドポイント、任意のステータスコード、転送途中の切断、大量で長すぎるレスポンスヘッダー。大きなレスポンスの段階分け、ストリーミングの進捗、キャンセルを手で確認するのに使います。起動してトップページを開けば、パラメータの説明付きのエンドポイント一覧が表示され、各サンプルから完全な URL をワンクリックでコピーして GetCat に貼り付けられます。

```bash
python3 tools/testserver/server.py                             # 127.0.0.1:8765、トップページがエンドポイント一覧
python3 tools/testserver/server.py --port 9000 --host 0.0.0.0  # ポートの変更 / 同じネットワークの他端末からもアクセス可能に
```

コミット前に：`cargo fmt --all`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`。CI は必要なときに手動で起動し（`gh workflow run ci.yml`）、3 つのプラットフォームでビルドとテストを実行して、cargo-deny で copyleft な依存関係をブロックします。

## ライセンス

[Apache-2.0](LICENSE)。サードパーティ依存関係の一覧は [THIRD-PARTY.md](THIRD-PARTY.md) にあります。
