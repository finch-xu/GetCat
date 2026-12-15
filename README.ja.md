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

- **ネイティブで軽快**：GPU でレンダリングするネイティブウィンドウで、Electron / Tauri / WebView ではありません。macOS・Linux・Windows で同じ UI が動きます。
- **大きなレスポンスでも固まらない**：ストリーミング受信、リアルタイムの進捗表示、いつでもキャンセル可能。5 MB まではハイライト付きエディタ、64 MB までは行単位で仮想化（ドラッグ選択も ⌘C でのコピーもできます）、それより大きいものはディスクに退避してプレビュー＋ワンクリック保存。数百 MB のレスポンスでも UI は止まりません。レスポンスボディもヘッダーもワンクリックでコピーできます。
- **リクエストを隅々まで組み立てられる**：GET / POST / PUT / PATCH / DELETE / HEAD / OPTIONS、Path パラメータ（URL 内の `{name}`）、Query、Headers。Body は form-data（テキスト / ファイルフィールド、ファイルは長さを確定させたストリーミングアップロード）、x-www-form-urlencoded、raw JSON / Text / XML、バイナリファイル丸ごとのアップロードに対応。
- **LLM のストリーミングデバッグ**：SSE（text/event-stream）のレスポンスは届いた端から表示され、ストリームの終了を待つ必要がありません。OpenAI Chat Completions / Responses と Anthropic Messages のストリーム形式を自動で判別し、イベント一覧 / 結合済みテキスト / 生データの 3 つのビューに加えて、TTFT・イベント数・トークン使用量・生成速度の統計を表示します。サイドバーには 3 種類の API のリクエストテンプレート（プレーンテキスト / 画像付き / ストリーミング）と、MCP の新旧 2 世代のプロトコル用テンプレートが入っています。
- **コマンドを出し入れできる**：右側のレールで現在のリクエストを cURL / Python のコードに変換でき、逆に curl コマンドを貼り付けてインポートすることもできます。ブラウザの「cURL としてコピー」の出力はそのまま使え、取り込めなかったオプションは正直に一覧表示されます。
- **階層フォルダのコレクション**：保存したリクエストを好きな深さのフォルダに入れ、ドラッグで移動できます。フォルダごとに base URL・認証・ヘッダー・変数・前後処理を設定でき、中のリクエストはそれを継承します。
- **認証とネットワーク**：Bearer、Basic、API キー、Digest、AWS Signature V4、OAuth 2.0（クライアントクレデンシャル、認可コード + PKCE、トークンのキャッシュと自動更新）。クライアント証明書（mTLS）、システム / 手動 / なしのプロキシ、環境ごとの Cookie ジャー。
- **インポートとエクスポート**：Postman Collection v2.0 / v2.1、OpenAPI 3.0 / 3.1、Swagger 2.0（JSON または YAML）を取り込み前にプレビュー。OpenAPI 仕様からフォルダを再同期でき、フォルダを Postman 形式で書き出せます。
- **役に立つ履歴**：URL・メソッド・ステータス・期間で検索できるリクエスト履歴、任意で保存したレスポンスの行単位の差分、JSON レスポンスの JSONPath フィルタ、⌘K コマンドパレット。
- **コレクションランナーと CLI**：フォルダを順番に実行し、反復回数・間隔・失敗時停止・CSV / JSON データファイルに対応、JSON / JUnit レポートを出力できます。`getcat-cli` で同じコレクションをターミナルや CI から実行できます。
- **REST の先へ**：GraphQL ボディ（introspection でスキーマ取得、フィールド補完）、WebSocket 接続（送受信タイムライン、メッセージテンプレート）、MCP クライアント（tools / resources / prompts の一覧、フォームからツールを呼び出し）、複数モデルの並列比較（TTFT、トークン使用量、スループット、コスト見積もり）。
- **変数・前後処理・スクリプト**：グローバル / フォルダ / 環境の三層変数、`{{var}}` と `{{$timestamp}}` の展開に対応します。送信前の変数設定やレスポンスの抽出・検証はスクリプトなしで行えるほか、サンドボックス化された JavaScript 前後スクリプト（`request`、`response`、`test` / `expect`、`crypto`）も書けます。JSON ボディ内の `//`・`#`・`/* */` コメント（JSONC）は送信前に自動除去されます。Postman environment のインポート / エクスポートや秘密変数のマスク表示も備えています。
- **データはあなたのもの**：アカウント不要で、どこにもアップロードしません。保存したリクエスト・フォルダ・変数・履歴・設定は、手で編集でき Git で管理できる整形済み JSON ファイルです。履歴にレスポンス本文を保存するのはオプトインです。
- **テーマと言語はシステムに追従**。ライト / ダーク、English / 簡体字中国語 / 繁体字中国語 / 日本語 / フランス語 / ドイツ語 / スペイン語に固定することもできます。タイトルバーは自前で描画しているので、3 つのプラットフォームで見た目が揃います。
- **アクセシビリティ**：すべてのコントロールにアクセシブルな名前が付いており、スクリーンリーダーで操作できます。

## パフォーマンス実測

Apple M5（24 GB RAM / macOS）の同一ローカル環境にて、GetCat（ネイティブ Rust + GPUI）と **「製品 X」**（Electron 技術で構築された主流デスクトップ API クライアント）のプロセスツリー全体（`phys_footprint` / CPU）を比較しました：

- **50 MB JSON レスポンスのピークメモリが 18.3 倍省メモリ**（`196 MB` vs. `3,596 MB`、CPU ピーク `29.8%` vs. `356.6%`）、タブ閉鎖 20 秒後の回復メモリも **9.8 倍省メモリ**（`99 MB` vs. `964 MB`）。
- **アプリ容量 11.3 倍軽量**（`42.2 MB` vs. `476.6 MB`）、**コールドスタート 5.5 倍高速**（`0.75 s` vs. `4.12 s`）、**20 リクエスト開閉後の定常メモリ 5.6 倍省メモリ**（`100 MB` / `0.00%` CPU vs. `559 MB`）。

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

👉 **[macOS・Windows 11・v1.3 → v1.5 のインタラクティブ計測レポートを見る →](https://getcat.io/ja/benchmark)**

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
3. レスポンス欄でステータス / 所要時間 / サイズを確認し、Pretty / Raw を切り替え、**⌘ F** でレスポンス内を検索したり、ファイルに保存したりできます。
4. **⌘ S** でリクエストをサイドバーに保存すると、あとからクリックして呼び出せます。保存時にフォルダを選び、フォルダを右クリックするとフォルダ設定・実行・エクスポートができます。
5. **⌘ K** でコマンドパレットを開き、コマンド・保存したリクエスト・フォルダ・環境・履歴にすばやく移動できます。
6. 右側のレールにはツールが並んでいます：コード生成、cURL とコレクションのインポート、変数、Cookies、コレクションランナー、モデル比較。URL 左側のメニューでリクエストの種類を選べます：HTTP メソッド、WebSocket、SSE プリセット、MCP（MCP サーバーのツール・リソース・プロンプトを扱うコンソール）。

| 操作 | macOS | Windows / Linux |
|---|---|---|
| 送信 | ⌘ Enter | Ctrl Enter |
| 新しいタブ / タブを閉じる | ⌘ T / ⌘ W | Ctrl T / Ctrl W |
| サイドバーを折りたたむ | ⌘ B | Ctrl B |
| リクエストを保存 | ⌘ S | Ctrl S |
| レスポンス内を検索 | ⌘ F | Ctrl F |
| コマンドパレット | ⌘ K | Ctrl K |
| 設定 | ⌘ , | Ctrl , |

設定では、UI の言語（システムに追従 / English / 簡体字中国語 / 繁体字中国語 / 日本語 / フランス語 / ドイツ語 / スペイン語）、リクエストのタイムアウト、リダイレクト、TLS 検証、プロキシ、クライアント証明書、Cookie、履歴の保持、エディタのフォントサイズ、起動時にアップデートを確認するかどうかを変更できます。

### コマンドライン

`getcat-cli` はアプリの外でフォルダ内の保存済みリクエストを実行します。同じデータディレクトリ（または `--data-dir` で指定したもの）を読み取り専用で使うので、Git で管理しているディレクトリを指定しても安全です：

```bash
getcat-cli run "API/Users" --env Staging --data rows.csv --reporter junit --out report.xml
```

すべて成功すれば終了コード 0、リクエストやアサーションが失敗すれば 1、引数やデータのエラーは 2 です。`cargo build --release -p getcat-cli` でビルドでき、`getcat-cli run --help` で全オプションを確認できます。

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
requests/<ulid>.json    # 保存したリクエスト 1 件につき 1 ファイル
drafts/<tab-id>.json    # タブ 1 つにつき下書き 1 ファイル
```

書き込みはアトミック（一時ファイル → 置き換え）なので、クラッシュしても中途半端なファイルは残りません。パースに失敗したファイルは `.corrupt-<タイムスタンプ>` にリネームしてスキップします。`Authorization` などのヘッダーは平文で保存され（Postman や Insomnia のローカルストアと同じです）、Unix ではファイルのパーミッションは 0600 です。

## 開発

### アーキテクチャ

```
crates/
├─ getcat-core   # UI に依存しないコア：リクエストモデル、送信（reqwest + tokio）、大きなレスポンスの段階分けとディスクへの退避、
│                #   変数と前後処理、インポート / エクスポート、コレクションランナー、GraphQL、WebSocket、MCP、JSON ファイルストレージ
├─ getcat-app    # GPUI の UI：Workspace / RequestTab の状態、各ドロワーとダイアログ、アプリ内アップデート
└─ getcat-cli    # コマンドラインのコレクションランナー（バイナリ getcat-cli）、データディレクトリは読み取り専用
```

- UI は Zed の [gpui](https://github.com/zed-industries/zed/tree/main/crates/gpui) と [GPUI Kit](https://github.com/longbridge/gpui-kit)（gpui-component のコンポーネントライブラリ）で作られています。Kit 0.6 の公式な形に従い、アプリが依存するのは crates.io の `gpui-kit` 1 つだけで、対応する gpui のバージョンはそこで固定されます。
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
