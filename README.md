# mozu

**mozu** は、[speech.cpp](https://github.com/nyosegawa/speech.cpp) を使って Windows 上で音声入力とテキスト読み上げをローカル完結で行う常駐アプリ（`mozu-tray`）および CLI ツール（`mozu`）です。

`Ctrl+Win` を押しながら話すとカーソル位置へ文字を入力し、テキストを選択して `Ctrl+Win+Alt` を押すとその場で読み上げます。チャット、エディタ、ブラウザなど、普段使っているどのアプリからでも同じ操作で使えます。

## 主な特徴

- **どこでも使えるホットキー**: `Ctrl+Win` でプッシュ・トゥ・トーク音声入力、`Ctrl+Win+Alt` で選択テキストの読み上げ／停止。
- **完全ローカル・プライバシー重視**: 音声認識・音声合成ともにローカルの `speech.cpp` で処理します。録音ファイルや認識・読み上げテキストは既定では保存しません。
- **快適なストリーミング読み上げ**: 長い文章も最初の文が合成できた時点で再生を開始します。Markdown 記号・URL・コードブロックは自動で除外し、英単語は辞書（`readings.toml`）でカタカナ化して読み上げます。
- **音声入力の後処理と自動学習（任意）**: 辞書による即時置換と、OpenAI 互換 LLM（`llama-server` / LM Studio など）による誤認識・固有名詞の校正に対応。貼り付け直後の手直しを自動検出して辞書を育てることもできます。
- **オンデマンド起動と VRAM 自動解放**: `speech.cpp` の管理を mozu に任せると、利用時に自動起動し、既定 30 分の未使用で自動停止して VRAM を解放します。
- **スクリプト連携できる CLI**: 読み上げ・WAV 書き出し・ファイル文字起こし・マイク入力などを `mozu` コマンドから呼び出せます。

```text
音声入力  マイク → mozu-tray → speech.cpp (→ 辞書 / LLM 校正) → アクティブなアプリ
読み上げ  選択テキスト → mozu-tray (Markdown 整形・辞書変換) → speech.cpp → スピーカー
CLI       mozu（say / transcribe / listen / postprocess） → speech.cpp
```

## 動作要件

- Windows 10 / 11 (x64)
- PowerShell 7 (`pwsh`)
- [speech.cpp](https://github.com/nyosegawa/speech.cpp)（付属スクリプトで導入可能）
- FFmpeg（WAV 以外の音声ファイルを文字起こしする場合のみ。例: `winget install Gyan.FFmpeg`）

## インストール

PowerShell 7 で以下を実行します。

```powershell
irm https://github.com/endo-ly/mozu/releases/latest/download/install.ps1 | iex
```

最新リリースのバイナリを取得・SHA256 検証して `%LOCALAPPDATA%\Programs\mozu` へ配置し、ユーザー `PATH` に追加したうえで `mozu-tray` を起動します。`speech.cpp` が未導入の場合は、そのままエンジン導入とモデル選択へ進めます。

`mozu` コマンドは、新しく開いたターミナルから利用できます。

### speech.cpp とモデルのセットアップ

すでに Windows サービスなどで `speech.cpp` を動かしている場合は、既定の接続先（`http://127.0.0.1:8012`）にそのまま接続します。接続先は `mozu config` で変更できます。

後から `speech.cpp` を導入したりモデルを選び直したりする場合は、付属スクリプトを実行します。

```powershell
pwsh "$env:LOCALAPPDATA\Programs\mozu\scripts\setup-speech.ps1" -EnableManaged
```

`speech.cpp`（Windows x64 Vulkan 版）は `%APPDATA%\mozu\speech` に配置されます。音声認識・音声合成・発話検出の各モデルは対話形式で選択でき、使わない機能は `0: 使わない` を選べます。変更前の設定は `config.toml.bak` にバックアップされます。

| オプション | 説明 |
| --- | --- |
| `-EnableManaged` | `speech.cpp` の起動・停止を mozu に任せる（省略時は外部で起動しておく前提） |
| `-UseExisting` | 導入済みの `speech.exe` を使い、モデル選択と設定保存だけ行う |
| `-Models <name,...>` | 取得するモデルを対話なしで指定する |
| `-NoModels` | モデル本体は取得せず、選んだ設定だけ保存する |
| `-Version <tag>` | 導入する `speech.cpp` のバージョンを指定する（既定は `latest`） |
| `-Force` | 既存の `speech.cpp` を再インストールする |

### 動作確認

`mozu doctor` で設定、`speech.cpp`、モデル、入出力デバイス、FFmpeg の状態を一括チェックできます。

```powershell
mozu doctor
```

常駐させたい場合は、タスクトレイのアイコンを右クリックして **「ログオン時に起動」** を有効にしてください。

## 使い方

### ホットキー（`mozu-tray`）

| ホットキー | 動作 |
| --- | --- |
| `Ctrl+Win`（長押し） | 押している間だけ録音し、離すと認識結果をカーソル位置へ貼り付ける |
| `Ctrl+Win+Alt` | 選択中のテキストを読み上げる（読み上げ中にもう一度押すと停止） |

- 音声入力の結果は、話し始めた時点でアクティブだった入力欄に貼り付けられます。
- 選択テキストがない状態で読み上げを実行するとエラー音が鳴ります。
- Windows の権限仕様により、管理者権限で実行中のアプリには文字の貼り付けや選択テキストの取得を行えません。

### タスクトレイ

トレイの鳥アイコンと右下のバッジで現在の状態を確認できます。

| アイコン表示 | 状態 |
| --- | --- |
| バッジなし | 待機中 |
| 赤丸 | 録音中 |
| 黄丸 | 認識中 |
| 青丸 | 読み上げ中 |
| 灰色のアイコン | `speech.cpp` 未接続（停止中・スリープ中を含む） |

右クリックメニューから以下の操作を行えます。

| メニュー | 説明 |
| --- | --- |
| 状態表示 | 現在の動作状態と `speech.cpp` の接続状態（LLM 校正が有効なら LLM サーバーの接続状態も表示） |
| エンジンを止める／起動する | mozu が管理する `speech.cpp` と `llama-server` を停止・起動する（どちらかが `managed = true` の場合のみ表示） |
| ログオン時に起動 | Windows ログオン時の自動起動を切り替え |
| 設定ファイルを開く | `config.toml` をメモ帳で開く |
| 読み方の辞書を開く | `readings.toml` をメモ帳で開く |
| 音声入力の辞書を開く | `vocabulary.toml` をメモ帳で開く |
| ログのフォルダを開く | `logs\` をエクスプローラーで開く |
| 終了 | `mozu-tray` を終了する（`speech.cpp` は停止しない） |

## 読み上げのカスタマイズ

### テキスト整形と読み方辞書（`readings.toml`）

読み上げ前にテキストを音声合成向けへ整形します。Markdown の見出し・箇条書き・引用記号・強調記号・URL・コードブロックは自動で除外し、改行は文の区切りとして残します。

また、Irodori-TTS は英単語の読みが崩れやすいため、`readings.toml` を使って英単語をカタカナに変換してから合成します。GPU のような短い大文字略語は辞書になくても 1 文字ずつ読みます。

```toml
zebra = "ゼブラ"
"pull request" = "プルリクエスト"
```

- 大文字・小文字は区別しません。複数語の見出しはダブルクォートで囲みます。
- 辞書は読み上げのたびに再読み込みされるため、保存後すぐに反映されます（初回は [readings.example.toml](readings.example.toml) から生成されます）。
- 変換結果や辞書未登録の英単語は `mozu say --show "テキスト"` で事前に確認できます。

### 声の追加と話し方の指定

- **声の追加**: `voices\` フォルダに参照音声（`.wav`）または声ファイル（`.voice.gguf`）を置き、`mozu server restart` を実行します（`managed = true` の場合）。拡張子を除いたファイル名が声の名前になり、`config.toml` の `speech.voice` や `mozu say --voice` で指定できます。
- **話し方の調整**: `config.toml` の `speech.instructions`（例: `"落ち着いた自然な話し方"`）や CLI の `--instructions` / `--add-instructions` で話し方を指定できます。Irodori-TTS v5 は `speed > 1.0` にすると語尾が切れやすいため、話速の調整にも `instructions` の利用を推奨しています。

## 音声入力の後処理と自動学習

`config.toml` の `[dictation.postprocess]` で `enabled = true` にすると、音声認識の直後に 2 段階の後処理を行えます（既定は無効）。

1. **決定的置換（`vocabulary.toml` の `[replace]`）**: 決まった誤認識を LLM なしで即座に置換します。
2. **LLM 校正（OpenAI 互換 API）**: ローカルの `llama-server` や LM Studio などの `/v1/chat/completions` へ送り、`vocabulary.toml` の `terms` をヒントに同音異義語や固有名詞を補正します。

LLM 校正は **Fail-Open** 設計です。サーバー未起動・タイムアウト・出力の極端な膨張や欠落が起きた場合は、音声入力を止めずに元のテキスト（辞書置換後）をそのまま採用します。`url = ""` にすると LLM を呼ばず `[replace]` だけを使えます。

```toml
# vocabulary.toml の例（初回は vocabulary.example.toml から生成）
terms = [
  "mozu",
  "speech.cpp",
  "VRAM",
]

[replace]
"ブイラム" = "VRAM"
```

`llama-server` は mozu に起動させることもできます。`llama-server.exe` とモデル（`.gguf`）を用意し、`config.toml` に場所を指定します。`exe` は PATH にあれば省略できます。

```toml
[dictation.postprocess.server]
managed = true
exe = 'C:\llama.cpp\llama-server.exe'
model_path = 'C:\models\model.gguf'
```

自動停止と手動停止は `speech.cpp` と同じです（[speech.cpp の管理モード](#speechcpp-の管理モード)）。

### 手直しからの自動学習（`auto_learn`）

`[dictation.postprocess]` が有効かつ `auto_learn = true`（既定）のとき、`mozu-tray` は貼り付け直後の入力欄を Windows UI Automation で短時間見守り、ユーザーが手で直した誤認識の差分を `corrections.jsonl` に記録します。

- 同じ修正が 2 回以上記録されると、安全な語だけを `learned.toml` へ自動で昇格させます。
- 手書きの `vocabulary.toml` が常に `learned.toml` より優先されます。
- UI Automation 非対応のアプリや取得失敗時は何もせず終了します。

## CLI リファレンス

`mozu` コマンドは `mozu-tray` と同じ設定と `speech.cpp` を共有します。`managed = true` の場合は必要に応じて `speech.cpp` を自動起動するため、`mozu-tray` が起動していなくても単体で使えます。

| コマンド | 用途 |
| --- | --- |
| `mozu say "文章"` | 文章を読み上げる（`--voice` / `--speed` / `--seed` / `--instructions` / `--add-instructions`） |
| `mozu say -o out.wav "文章"` | 合成結果を WAV ファイルに保存する |
| `Get-Content memo.md \| mozu say` | 標準入力から読み上げる |
| `mozu say --show "文章"` | 合成せずに整形結果と辞書未登録の英単語を表示する |
| `mozu transcribe <file>` | 音声ファイルを文字起こしする（`--language` / `--prompt` / `--no-postprocess`） |
| `mozu listen` | マイクで録音し、無音が続いたら文字起こしして出力する（`--silence-ms` / `--max-secs` / `--no-postprocess`） |
| `mozu postprocess "文章"` | テキストに対して後処理（辞書置換・LLM 校正）を試す |
| `mozu voices` | 利用可能な声の一覧を表示する |
| `mozu devices` | 入力・出力オーディオデバイスの一覧を表示する |
| `mozu health` | `speech.cpp` への接続を確認する |
| `mozu server start \| stop \| restart` | `speech.cpp` と `llama-server` を起動・停止・再起動する（`managed = true` のもの。末尾に `speech` か `llm` を付けると片方だけ） |
| `mozu doctor` | 動作環境と設定を診断する |
| `mozu update` | 最新リリースに更新する（`--check` で確認のみ、`--force` で入れ直し） |
| `mozu config` / `mozu config --path` | 設定ファイルを開く／パスを表示する |

文字起こし結果や `--show` の結果は標準出力、ログは標準エラーに出力されるため、リダイレクトやパイプと組み合わせられます。

```powershell
mozu transcribe recording.m4a > transcript.txt
```

## speech.cpp の管理モード

| モード | 設定 | 動作 |
| --- | --- | --- |
| 外部管理（既定） | `managed = false` | ユーザーが起動済みの `speech.cpp` へ接続する。応答がなければエラーを返す |
| 自動管理 | `managed = true` | `mozu-tray` の起動時や各コマンドの実行時に未起動なら起動する |

`managed = true` の場合、`speech.cpp` は専用の管理プロセス（`mozu server run`）が保持するため、`mozu-tray` を終了してもサーバーは止まりません。

- **アイドル自動停止**: 既定で 30 分（`idle_timeout_secs = 1800`）使われないと自動停止し、次の利用時に再開します。`0` を指定すると自動停止しません。
- **手動停止**: VRAM を空けたいときはトレイメニューまたは `mozu server stop` で停止できます。手動停止中は自動起動せず、メニューの「エンジンを起動する」または `mozu server start` で再開します。

## 設定とデータ

設定や辞書などのデータは、既定では `%APPDATA%\mozu` に保存されます。

| パス | 内容 |
| --- | --- |
| `config.toml` | 声・話速・デバイス・認識言語・サーバー・後処理などの設定（各項目にコメントあり） |
| `readings.toml` | 読み上げ用の英単語カタカナ辞書 |
| `vocabulary.toml` | 音声入力の後処理辞書（`terms` と `[replace]`） |
| `learned.toml` | 手直し履歴から自動生成される学習辞書 |
| `corrections.jsonl` | 手直し差分の記録（1 行 1 JSON） |
| `voices\` | 追加の声ファイル（`.wav` / `.voice.gguf`） |
| `speech\` | `setup-speech.ps1` で導入した `speech.cpp` とモデル |
| `logs\` | `mozu-tray`・管理プロセス・`speech.cpp`・`llama-server` のログ |
| `dictation-last.wav` | `keep_last_wav = true` のときだけ残る直前の録音 |

- `config.toml` の変更は `mozu-tray` の再起動で反映されます（`[server]` と `[dictation.postprocess.server]` は `mozu server restart` も必要）。
- データの保存先は、環境変数 `MOZU_HOME`（絶対パス）で上書きできます。また、ソースからビルドした実行ファイルの隣に `data\` フォルダがある場合はそちらを優先します。現在のパスは `mozu config --path` で確認できます。

## ソースからのビルド

Rust ツールチェーン（`rust-toolchain.toml` に記載のバージョン）と PowerShell 7 があれば、リポジトリ直下から検証・ビルド・`bin\` への導入まで一括で行えます。

```powershell
pwsh -NoProfile -File scripts\install.ps1 -FromSource
```

## 更新とアンインストール

- **更新**: `mozu update` を実行します。確認だけなら `mozu update --check`、同じバージョンも入れ直すなら `mozu update --force`。
- **speech.cpp の更新**: `pwsh "$env:LOCALAPPDATA\Programs\mozu\scripts\setup-speech.ps1" -EnableManaged -Force` を実行し、エンジンを入れ直します。
- **アンインストール**: 導入先の `scripts\install.ps1 -Uninstall` を実行します。バイナリ、`PATH`、ログオン時起動の登録が削除されます。設定・辞書・モデル・ログも不要な場合は `%APPDATA%\mozu`（または `MOZU_HOME`）を手動で削除してください。導入先を変更していた場合は同じ `-Dir` を指定します。

## ライセンス

mozu は [MIT](LICENSE-MIT) または [Apache-2.0](LICENSE-APACHE) のデュアルライセンスです。

`speech.cpp` および各モデルの利用条件は mozu とは異なります。[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) と利用するモデルのモデルカードを確認してください。音声クローン機能を使用する場合は、話者本人の同意を得てください。
