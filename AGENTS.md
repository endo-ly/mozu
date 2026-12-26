# mozu — 声の基盤

音声認識と音声合成を使うアプリをまとめるリポジトリ。名前は百舌（モズ。「百の舌」を持ち、ほかの鳥の声をまねる鳥）から。

## 構成

```
mozu/
├─ apps/
│  ├─ tray/              # mozu-tray.exe — 常駐（音声入力・読み上げ）
│  └─ cli/               # mozu.exe — コマンド
├─ crates/
│  ├─ speechcpp-client/  # speech.cpp の HTTP API
│  ├─ config/            # mozu-config — 設定と、データの置き場（tray と cli で共有）
│  ├─ audio/             # mozu-audio — 録音・再生（cpal）、WAV の書き出し
│  ├─ speak/             # mozu-speak — 読み上げ。下ごしらえ（Markdown の除去・カタカナ化）→ 合成 → 届いた分から再生
│  ├─ transcribe/        # mozu-transcribe — 文字起こし後処理（vocabulary.toml の決定的置換 → OpenAI 互換 LLM 校正）
│  └─ server/            # mozu-server — speech.cpp の探索・起動・停止と、その管理役（managed のときだけ）
├─ scripts/
│  ├─ install.ps1        # リリースを取得して導入。-FromSource のときは検証・ビルドして bin\ に導入
│  ├─ setup-speech.ps1   # speech.cpp（Windows 用 Vulkan 版）の導入・チェックサム確認・モデル選択
│  └─ package.ps1        # 検証・ビルド・依存ライセンスの収録 → exe・文書と SHA256SUMS
├─ bin/                  # インストール先（Git に入れない。ユーザーの PATH に入っている）
└─ data/                 # 開発機の置き場（Git に入れない。bin\ の隣にあれば自動で使われる。設定・声・speech.cpp・モデル・ログ）
```

## 決まり

- **エンジンは speech.cpp。** 既定の接続先は `127.0.0.1:8012`。アプリは `speechcpp-client` で直接呼び、中継サーバーは置かない
- **mozu は、既定ではサーバーを起動・停止しない。** 応答がなければエラーとして知らせるだけ。`[server] managed = true` のときだけ起動・管理する。mozu が起動したものは既定 30 分未使用で止め、次の利用で再開する。待ち時間は `[server] idle_timeout_secs`（0 は無効）。録音から再生終了までと CLI の処理中は利用中として保護する
- **speech.cpp の管理は、どのアプリにも属さない。** 持つのは `mozu-server` の管理役（`mozu server run`。画面のないプロセスで、`host.lock` により 1 つだけ）。管理役が終わると speech.cpp も止まる（ジョブオブジェクト）。tray・CLI・今後のアプリはどれも利用者で、`UsageSession` の `begin` → `wait_ready` を呼べば、止まっていても起動する。アプリを終了しても speech.cpp は止めない
- **データの置き場は `mozu_config::data_dir()` だけで決める。** 環境変数 `MOZU_HOME`（上書き用）→ `bin\`・`target\` の隣の `data\`（あるときだけ）→ `%APPDATA%\mozu` の順。この開発機は `data\` を使い、`MOZU_HOME` は設定しない。スクリプトからは `mozu config --path` で聞く。声の実体・設定・モデルは置き場に置き、リポジトリには入れない。`git clean -x` は `data/` の声とモデルも消すので使わない
- **手動の停止は、置き場の `usage\…\paused` を印にする**（`mozu server stop`）。`start` するまで、どのアプリも、ログオンし直しても起動しない。Windows サービスなど別のセッションからも届くよう、`Local\` の名前付きイベントは使わない
- **外部で管理しているサーバーは起動・停止しない。** エージェントは利用者の `managed` を変更しない。本物の speech.exe で確かめるときは、サービスと別のポート・小さなモデル・CPU にする（`cargo test -p mozu-server -- --ignored`）
- **利用者向けの常駐は mozu-tray 1 つ。** 新しい機能は、別の常駐アプリを作らず、ホットキーを足して tray に入れる。Windows サービスにはできない（セッション 0 ではフック・SendInput・クリップボード・トレイが使えない）
- 共通の処理は、2 つ目の使い道ができた時点で `crates/` に移す
- 利用者のファイル（`config.toml`・`readings.toml`・`vocabulary.toml`）は、なければ作り、あれば通常起動や更新では書き換えない（足りない項目は既定値）。セットアップで利用者が選んだモデルだけは、バックアップを作って明示的に更新する。`config.toml` のひな形と `Config::default()` はテストで一致を確かめている
- 録音は保存しない（`keep_last_wav = true` のときだけ直前の 1 回を残す）。認識した文字列や読み上げた文は、`RUST_LOG=debug` のときだけログに出す
- `mozu` コマンドは、ログを標準エラー、結果（文字起こし・`--show`）を標準出力に出す

## 開発

```powershell
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
powershell -NoProfile -File scripts\install.ps1 -FromSource   # 検証 → ビルド → bin\ に置く → 起動
cargo test -- --ignored    # speechcpp サービス・マイク・スピーカーを使うテスト
```

- 変更を入れたら上記の整形確認・clippy・テストを通す。lint はルートの `Cargo.toml` の `[workspace.lints]`、依存のバージョンは `[workspace.dependencies]` にまとめる
- キー入力・貼り付け・トレイは自動テストにできないので、動作に関わる変更のあとは `install.ps1 -FromSource` で入れ替えて手で確かめる
- speech.cpp の既定バージョン（`setup-speech.ps1`）と合成モデル（`mozu-config`）は、mozu のリリース時に開発機に合わせる
- Rust 2024 edition。コメント・ログ・エラーメッセージは日本語

## 読み上げ（mozu-speak）

- **英単語はすべてカタカナにしてから合成する**（Irodori-TTS は英語の読みが崩れる）。辞書は利用者の `readings.toml`（配布用の例は `readings.example.toml`）。読めない語は英語のまま残し、ログと `mozu say --show` で「辞書にない語」として出す
- Markdown の記号・URL・コードの塊は読まない。行の区切りは残す（speech.cpp が改行を文の切れ目として扱う）
- **文の区切り・間・種は speech.cpp に任せる。** 下ごしらえした文章を丸ごと 1 回で送ると、speech.cpp がモデルの仕様に合わせて分割・継続合成してつなぐ。mozu で足すのは、speech.cpp にできないこと（Markdown の除去・タグ誤爆防止・カタカナ化・再生と停止）だけ
- 音声は `response_format: "pcm"` で、合成した文から順に受け取って鳴らす。止めるときは接続を切る（speech.cpp は残りの合成をやめる）
- `speed` の既定は 1.0（Irodori-TTS v5 は `speed > 1.0` で出力枠を短く切ると語尾が切れやすい。話速の調整は `instructions` を使う）

## mozu-tray

| モジュール | 役割 |
|---|---|
| `main.rs` | 起動（二重起動の防止・ログ・設定・各スレッド）。失敗したらダイアログで知らせる |
| `server_watch.rs` | speech.cpp の状態を確かめてアイコンに出す。managed のときは、起動時に管理役を起動し、メニューの停止・起動を伝える |
| `ui.rs` | メインスレッドの見えないウィンドウとメッセージループ。フック・トレイ・タイマー・通知はここで動き、ほかのスレッドは `UiHandle` で知らせる |
| `tray.rs` | トレイのアイコンとメニュー |
| `hotkey.rs` | `WH_KEYBOARD_LL` で Ctrl+Win と Ctrl+Win+Alt を検出する（キーは横取りしない） |
| `app.rs` | 音声入力の状態（`Idle → Recording → Busy → Idle`） |
| `reader.rs` | 選択中の文の読み上げ。辞書は読み上げのたびに読み直す |
| `insert.rs` | 前面のアプリとの文字のやりとり（Ctrl+V での貼り付け、Ctrl+C での選択中の文の取得） |
| `sound.rs` | 効果音 |
| `autostart.rs` | ログオン時の起動（`HKCU\…\Run` の `mozu-tray`） |

- `install.ps1` との取り決め: 終了の合図は名前付きイベント `Local\mozu-tray-quit`、二重起動の防止は名前付きミューテックス `Local\mozu-tray`
