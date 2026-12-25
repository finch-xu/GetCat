## GetCat 1.8.0

### ✨ 主な新機能
- **内蔵ローカル MCP サーバー（AI エージェント連携）と CLI 同梱**：
  - `getcat-cli mcp` により、GetCat ワークスペースを JSON-RPC 2.0 Stdio 経由で Claude Code・Cursor・Windsurf・VS Code・Codex などの AI コーディングエージェントへ公開できます。既定で厳格な読み取り専用として動作し、シークレットおよび機密ヘッダーの自動マスクと保護環境（Prod Guard）での変更ブロックを備え、ワークスペース / 環境の検出、ファジー検索とサニタイズ済みリクエスト参照、全 11 言語のコード生成、保存済み HTTP・Unary gRPC・ネットワーク診断・STUN / TURN・WebRTC・S3・WebDAV リクエストおよびフォルダの実行に対応します。
  - オプトインの `--allow-write` モード（既定 OFF、読み取り専用ワークスペースでは無効）を有効にすると、Leak Guard 警告・シークレット変数保護・保護環境チェック付きの原子的な編集ツール（`upsert_request`・`create_folder`・`set_variable`・`import_collection`）が利用できます。
  - 左サイドバー下部に「**MCP サーバー（AI エージェント）**」ドロワーを追加（「設定 → データ」やコマンドパレットからも起動可能）。CLI 検出状態、ワークスペース範囲および `--allow-write` 切替、**AI プロンプト**・**MCP JSON**（`mcpServers`）・**CLI コマンド**のワンクリックコピーを備えます。
  - macOS `.app`、Linux `.tar.gz` / `.deb`、Windows `.msi` パッケージに `getcat-cli` を同梱し、CI やポータブル用途向けに独立した `getcat-cli-<os>-<arch>` アーカイブも配布します。
- **ビジュアル Git ソース管理ワークフロー**：
  - Git 連携ワークスペースにタイトルバーのブランチ / 同期カプセル（同期・ブランチ検索 / 切替 / 作成・クイックコミット用ポップオーバー付き）と左レールの「**Git ソース管理**」ドロワーを追加。「変更」、仮想化ベジェ曲線の「**コミットツリー**」、「ブランチ」の 3 タブに加え、ULID からエンドポイント名への変換、シークレットマスク付きのセマンティック / 生 JSON 差分、コミット詳細表示、単一ファイル破棄の確認、および rebase・merge・cherry-pick・revert・stash-pop 全体のローカル優先 / リモート採用コンフリクト解消に対応します（コミット対象はワークスペースディレクトリ内に厳格限定し、初回プッシュ時の上流ブランチ自動設定と `CATALOG.md` の決定論的更新を行います）。
  - ワークスペース作成 / 移行ウィザードで共有方式を「Git リポジトリ連携」「ローカル同期フォルダ」「リモートストレージ（S3 / WebDAV）」に整理し、5 状態の事前検査（既存コードリポジトリ向け `.getcat` サブディレクトリ案内）、埋め込みワンクリック `git init`（既定ブランチと任意の `origin`）、ワークスペース概要のローカルから Git への移行ショートカットを追加しました。
- **ネイティブ S3 / WebDAV ストレージブラウザ＆API デバッガー**：
  - リクエスト種別の Bento メニューに **S3** と **WebDAV**（`DAV`）を追加し、「**エクスプローラー**」と「**API デバッグ**」の 2 モードおよび折りたたみ式 **HTTP Wire Trace** ドロワーを提供します。
  - **S3**：AWS S3・Cloudflare R2（EU 管轄対応）・Aliyun OSS・Tencent COS・MinIO・カスタムエンドポイントのプリセットを搭載し、デリミタによる階層ブラウズ、上限付き `Range` プレビュー、単発および自動マルチパートアップロード（エラー時自動中断）、`HEAD` / `DELETE`、署名付き / 公開 URL 生成、AWS SigV4 正規リクエスト / 署名対象文字列の詳細分解、cURL 出力に対応します。
  - **WebDAV**：Nextcloud・ownCloud・Synology・Jianguoyun・Box・カスタムサーバーのプリセットに対応し、Basic / Bearer / Digest 認証、遅延 `Depth: 1` `PROPFIND`、再帰 `MKCOL`、アップロード / ダウンロード / 削除、`207 Multi-Status` テーブルと生 XML の切替表示を備えます。
- **スケジュールタスク・統合「アクティビティ」パネル・全プロトコル履歴とシステム連携**：
  - **スケジュールタスク**：保存済み HTTP リクエストやフォルダに対し、**1 回限り**・**間隔**・**毎日**（曜日マスク対応）・5 フィールド **Cron** トリガーを設定可能（`schedules.json` に保存しデータ移行対象に含む）。右側の「**スケジュールタスク**」ドロワーおよびコレクションの右クリックメニューから管理でき、OS スケジューラー設定（`getcat-cli`・`crontab`・`launchd`・`schtasks`）のエクスポートおよび `getcat-cli run --request` に対応します。
  - **「アクティビティ」サイドバーと全プロトコル履歴**：左側の「履歴」パネルを「**アクティビティ**」へ刷新し、実行中件数バッジ、`SCHED` カード（一時停止 / 元に戻す対応）、`scheduled` ソース絞り込みを追加。未展開の `{{変数}}` テンプレートを保持したまま全 **13 プロトコル**（HTTP・SSE・GraphQL / サブスクリプション・gRPC・WebSocket・Socket.IO・MQTT・MCP・ネットワーク診断・STUN / TURN・WebRTC・S3・WebDAV）の履歴記録・ステータスバッジ表示・検索・再オープンに統一対応しました。
  - **macOS システムアクセシビリティとデスクトップ通知**：macOS `NSWorkspace` とリアルタイム連動し、**視差効果を減らす**・自動**ハイコントラスト**テーマ切替（設定で無効化可能）・**カラー以外で区別**インジケーター・**透明度を下げる**に対応。さらにスケジュール失敗・コレクション実行完了・長時間リクエスト（5 秒以上）向けのオプトイン OS 通知を追加しました。
- **コレクション負荷テスト・フロー制御・ローカルモックサーバー＆キャプチャプロキシ**：
  - **負荷テスト・フロー制御・HTML レポート**：コレクションランナーおよび `getcat-cli run` に Tokio 並列の「**負荷テスト**」モード（`--concurrency` 1–256、実行時間または総リクエスト数終了条件、RPS・成功率・P50 / P90 / P95 / P99 / 平均レイテンシ・ステータス / エラー内訳）、スクリプトからの `runner.setNextRequest(target)` 分岐（500 ステップの無限ループ保護付き）、機能テストでの Unary **gRPC** 実行、およびライト / ダーク対応の単一ファイル **HTML レポート**出力（`--reporter html`）を追加しました。
  - **モック＆キャプチャ**：右ツールレールに「**モック＆キャプチャ**」ドロワー（および読み取り専用 `getcat-cli mock`）を追加。**モックサーバー**は保存済み HTTP リクエストとレスポンス例を `127.0.0.1` で配信し、フォルダ `base_url` とパステンプレート照合、`$request.path/query/header` 置換、`x-mock-example` / `x-mock-status` 選択、ヒット毎の `{{変数}}` / Faker 展開、CORS プリフライトに対応します。**キャプチャプロキシ**はローカル HTTP キャプチャと HTTPS `CONNECT` 透過トンネリングを行い、通信履歴をワンクリックでタブ表示またはコレクションへ保存できます。
- **変数補完・環境継承・マルチフォーマット入出力と API ドキュメント**：
  - **変数補完・ホバープレビュー・環境継承・パイプ・レスポンス参照**：リクエスト本体・GraphQL・スクリプト・WebSocket エディターで `{{変数}}` の自動補完とホバー確認（適用スコープバッジ・シークレットマスク・未定義警告）に対応。循環検出付きの「**継承元**」環境継承（最大 8 階層）、14 種の `$faker.*` 動的変数、インラインパイプ変換（`| base64`・`base64url`・`urlencode`・`urldecode`・`sha256`・`md5`・`upper`・`lower`・`trim`）、宣言的な `{{$response.<リクエスト>.(body.<jsonpath>|header.<名前>|status)}}` 自動チェーン、オプトインの 1Password `{{$op.<vault/item/field>}}` 参照を追加しました。
  - **インポート / エクスポート・Postman `pm.*` 互換・ドキュメント・Post-Ops 拡充・11 言語コード生成**：**Bruno**（`.bru` / JSON）・**Insomnia v4**（JSON / YAML）・**HAR 1.2** の自動判定インポートを追加。組み込み `pm.*` 互換シム（`environment`・`globals`・`variables`・`request`・`response`・`test`・Chai 風 `expect`）により Postman v2.1 の前後スクリプトを保持します。リクエスト / フォルダにライブプレビュー付き Markdown **ドキュメント**タブと**レスポンス例**の保存 / 比較機能を追加し、フォルダから **OpenAPI 3.1**（JSON / YAML）およびオフライン **Markdown / 単一 HTML5 API ドキュメント**を出力可能に。ビジュアル Post-Ops に `DurationMs`・`BodyText`・`Cookie`・`Regex`（キャプチャグループ）・`XPath` ソースおよび `NotContains`・`MatchesRegex`・数値比較・純 Rust **JSON Schema** 検証を追加し、HTTP コード生成を 3 種類から **11 種類**（HTTPie・JS `fetch`・Node.js `axios`・Go `net/http`・Rust `reqwest`・Java `HttpClient`・Swift `URLSession`・PowerShell を追加）へ拡充しました。
- **リッチレスポンスビューアー・認証 / ネットワーク拡充・AI 推論ストリーム解析とテンプレート拡充**：
  - **リッチレスポンスビューアー**：ネイティブ GPU 画像プレビュー（`PNG`・`JPEG`・`WebP`・`GIF`・`BMP`・`SVG`、最大 32 MiB、寸法表示付き）、仮想化バイナリ **Hex** ビューアー、ストリーミング **XML / HTML** 整形、およびオブジェクト配列向け仮想化 **JSON テーブル**表示（最大 10,000 行 × 64 列、固定ヘッダー）を追加しました。
  - **認証・リクエスト個別設定・プロトコル横断ネットワーク対応**：動的 **JWT Bearer** 署名（`HS256` / `HS384` / `HS512` / `RS256` / `ES256` / `EdDSA`）、OAuth 2.0 **パスワード（ROPC）** および **デバイスコード（RFC 8628）** グラント（`audience`・`client_auth_in_body`・OIDC `use_id_token`）、**Cookie** API Key を追加。リクエスト毎の「設定」タブ（タイムアウト・TLS 検証・リダイレクト制御・Cookie ジャー無効化・URL 自動エンコード・Unix ドメインソケット）、グローバル既定 HTTP バージョン、カスタム**ルート CA（PEM）**、ホスト **DNS 解決上書き**、および WebSocket・GraphQL サブスクリプション・gRPC・MQTT へのプロキシ（`HTTP CONNECT` / `SOCKS5`）・カスタム CA・mTLS 統一対応を実装しました。
  - **AI / LLM ストリーム解析とワークスペース生産性**：LLM メトリクスと SSE / NDJSON 解析が **Google Gemini**（`generateContent` および `/v1beta/interactions` Interactions API）、OpenAI / DeepSeek / Qwen / Anthropic / Gemini の推論（思考）ストリームと推論トークン / 初回回答レイテンシ計測、および **Ollama NDJSON** に対応。「テンプレート」ドロワーを 6 カテゴリ全 37 件（Gemini Interactions 3 件を含む）の検索可能なライブラリへ刷新し、保存済みツリーの検索・**リクエストを複製**・`⌘/Ctrl` クリック複数選択による一括移動 / 削除・**タブを固定**（`⌘/Ctrl+W` 保護）を追加しました。

### 🔄 変更点
- **テーマトークン準拠モーションとサイドバー刷新**：`gpui-kit` 1.1.0 の `MotionTokens` に合わせてドロワー開閉アニメーションと `MotionReveal` 折りたたみ表示を統一（通常モードは滑らかなイージング、品質優先モードは臨界減衰スプリング、視差効果を減らすに準拠）。サイドバー境界のリサイズハンドルを中央揃えにし、保存済み・アクティビティ・テンプレートのカードデザインを統一するとともに、ワークスペース概要の重複していたインライン Git 操作を「Git ソース管理」ドロワー起動カードへ集約しました。
- **Windows 起動 / メモリ最適化、`gpui-kit` 1.1.0 更新、リリース配布強化**：Windows で DirectWrite `IDWriteFont1::IsMonospacedFont` 事前フィルタリング、24 時間以内の起動時自動更新チェックを抑止する `last_update_check_at` 永続化、タブ終了 / 大容量レスポンス破棄後の `HeapCompact`、および `getcat-cli` 検出の遅延実行を導入。`gpui-kit` を 1.1.0、`tokio` を 1.55.0 へ更新し、Linux `--deb` パッケージ生成、Windows Authenticode 署名フック、リリース CI での Homebrew Cask / Winget / Scoop / Arch AUR マニフェスト自動生成を追加しました。

### 🔧 修正
- ポップアップメニューからツールドロワーを開いて閉じた後にウインドウのフォーカスが宙に浮く不具合を修正し、「グローバルヘッダーの管理」と「保存」を `RequestTab` のフォーカスハンドルから直接ディスパッチするように改善しました（#19）。
- 狭いウインドウで長い URL 由来のタブタイトルがタイトルバーをはみ出したり Windows / Linux のウインドウ制御ボタンを押し出したりする問題（中央 / 先頭省略と完全 URL ツールチップ表示）を修正し、テンプレートおよび実行中リストで右端のカードがスクロールバー付近で途切れる問題を解消しました。
- ワークスペース作成後に Git 初期化した外部フォルダ（`sync = none`）で Git UI が非表示になる問題を修正し、`git rebase` 競合解消時の Ours / Theirs 反転を解消、Git 操作前の保留書き込みフラッシュとファイル監視誤再読込の抑制、および `.getcat` サブディレクトリ内への厳格なコミットスコープ適用を行いました。
- `AuthConfig` と `ClientCertKind` の `Debug` 出力に含まれる機密フィールドを `<redacted>` へマスクし、カスタムルート CA やカスタム TLS 設定指定時の HTTP クライアント TLS フォールバックが証明書検証を無効化せずフェイルクローズするよう修正しました。

### ⚠️ ダウングレード時の注意
旧バージョン（`1.6.x`）でも `1.8.0` が書き出した通常のリクエスト・フォルダ・環境・履歴・ワークスペース状態および `settings.json` は引き続き読み込めます（環境の `parent_id`、リクエスト / フォルダの Markdown `description`、保存済み `examples`、固定タブ、リクエスト個別設定 / Unix ソケット、カスタムルート CA、DNS 解決上書き、デスクトップ通知、ハイコントラスト同期、非 HTTP / スケジュール履歴メタデータなどの新規任意フィールドは読み飛ばされ、`1.6.x` で編集・再保存すると失われます。また `schedules.json` は `1.6.x` では無視されます）。ただし、`1.8.0` で追加された列挙値——**`S3`** / **`WebDAV`** リクエスト種別、**`JWT Bearer`** 認証、**`OAuth 2.0` パスワード / デバイスコード**グラント、**`Cookie` 位置の API Key**、または新抽出ソース（`DurationMs`・`BodyText`・`Cookie`・`Regex`・`XPath`）や新アサーション演算子（`NotContains`・`MatchesRegex`・数値比較・`JsonSchema`）を含むビジュアル Post-Ops——を使用したリクエスト・下書き・履歴は `1.6.x` では解析できず、読み込み時に隔離またはスキップされる場合があります。ダウングレード前にデータディレクトリをバックアップしてください。
