# mozu

mozu は、Windows で音声入力と読み上げを日常的に使うための常駐アプリです。キーボードから手を離さずに文章を入力し、画面の文を耳で確かめられます。

`Ctrl+Win` を押したまま話すと、話した内容がその場の入力欄に文字として入ります。文を選択して `Ctrl+Win+Alt` を押すと、選んだ部分を声で読み上げます。チャット、エディタ、ブラウザなど、どのアプリでもそのまま使えます。

音声認識と音声合成は [speech.cpp](https://github.com/nyosegawa/speech.cpp) が担当します。音声は PC の外に出ず、録音も保存しません。読み上げ用の辞書を育てれば、英単語や専門用語の読みを自分好みにできます。

既定では、音声と文字は次のように手元の speech.cpp を通ります。

```text
音声入力  マイク → mozu-tray → speech.cpp → 前面のアプリ
読み上げ  選択した文 → mozu-tray → speech.cpp → スピーカー
コマンド  mozu（読み上げ・文字起こし） → speech.cpp
```

## インストール

Windows 10 / 11 の x64 版と PowerShell 7 が必要です。PowerShell 7 で、次の一行を実行します。

```powershell
irm https://github.com/endo-ly/mozu/releases/latest/download/install.ps1 | iex
```

最新リリースを取得・検証して `%LOCALAPPDATA%\Programs\mozu` に入れ、PATH に追加して mozu-tray を起動します。speech.cpp がなければ、続けて導入とモデル選択に進めます。`mozu` コマンドは、新しく開いたターミナルから使えます。

### speech.cpp とモデル

speech.cpp が Windows サービスなどですでに動いている場合は、それを使います。既定の接続先は `http://127.0.0.1:8012` で、`mozu config` で変更できます。

後から導入したりモデルを選び直したりする場合は、次を実行します。導入先を変えた場合は、そのフォルダの `scripts\setup-speech.ps1` を使ってください。

```powershell
pwsh "$env:LOCALAPPDATA\Programs\mozu\scripts\setup-speech.ps1" -EnableManaged
```

speech.cpp は `%APPDATA%\mozu\speech` に入ります。モデルは音声認識・音声合成・発話検出からそれぞれ対話で選び、使わないものは「0: 使わない」にできます。終わると mozu-tray が起動し直し、設定が反映されます。元の設定は `config.toml.bak` に残ります。

| オプション | 内容 |
|---|---|
| `-EnableManaged` | speech.cpp の起動と停止を mozu に任せる。付けない場合は自分で動かしておく |
| `-Version` | speech.cpp のバージョンを指定する（`latest` で最新） |
| `-Force` | speech.cpp を入れ直す |

### 最初の確認

`mozu doctor` を実行すると、speech.cpp、モデル、マイク、スピーカー、FFmpeg の状態を確認できます。トレイの状態が「speech.cpp 接続中」になってから実行すると確実です。常に使う場合は、トレイの鳥のアイコンを右クリックし、「ログオン時に起動」を有効にします。

WAV 以外の音声を文字起こしする場合だけ、FFmpeg を PATH に入れてください（`winget install Gyan.FFmpeg`）。

## 使い方

mozu-tray が動いている間は、どのアプリでも同じホットキーが使えます。

| ホットキー | 動作 |
|---|---|
| `Ctrl+Win` を押している間 | 話した内容を録音し、離すと入力欄に文字を入れる |
| `Ctrl+Win+Alt` | 選択した文を読み上げる。読み上げ中にもう一度押すと止まる |

文字は、話し始めたときの入力欄に入ります。長い文章の読み上げは、最初の文ができたところから順に鳴ります。文を選択せずに読み上げようとすると、エラー音が鳴ります。

管理者として動いているアプリには、Windows の仕組み上、文字を送ることも選択中の文を取ることもできません。

### トレイ

鳥のアイコンの右下の丸で、今の状態が分かります。タスクトレイに隠れている場合は、「^」を開くと見つかります。

| 表示 | 状態 |
|---|---|
| 丸なし | 待機中 |
| 赤 | 録音中 |
| 黄 | 認識中 |
| 青 | 読み上げ中 |
| 灰色の鳥（待機中） | speech.cpp に接続していない（停止中や未使用の停止を含む） |

右クリックのメニューから、次の操作ができます。

| メニュー | 内容 |
|---|---|
| 状態 | 今の状態と speech.cpp の接続 |
| speech.cpp を止める／起動する | 起動を mozu に任せている場合だけ |
| ログオン時に起動 | Windows へのログオン時に mozu-tray を起動する |
| 設定ファイルを開く | `config.toml` をメモ帳で開く |
| 読み方の辞書を開く | `readings.toml` をメモ帳で開く |
| ログのフォルダを開く | `logs\` を開く |
| 終了 | mozu-tray を終了する（speech.cpp は止めない） |

## 読み上げの文章

読み上げる前に、原文を声にしやすい形へ整えます。Markdown の見出しや箇条書きの記号、URL、コードブロックは読みません。段落の切れ目には間が入ります。

英単語は、Irodori-TTS が英語の読みを苦手とするため、辞書 `readings.toml` を使ってカタカナに直します。辞書にない語は英語のまま読み、`mozu say --show` で確認できます。GPU のような短い大文字の語は、辞書になくても 1 文字ずつ読みます。

辞書は `英単語 = "カタカナ"` の形で書きます。大文字と小文字は区別せず、複数語の見出しはダブルクォートで囲みます。変更は次の読み上げから反映されます。

```toml
zebra = "ゼブラ"
"pull request" = "プルリクエスト"
```

初回は [readings.example.toml](readings.example.toml) の内容が入ります。

## コマンド

トレイと同じ設定と speech.cpp を使います。起動を mozu に任せている場合は、speech.cpp が止まっていれば自動で起動するので、トレイを動かしておく必要はありません。

| コマンド | 用途 |
|---|---|
| `mozu say "文章"` | 文章を読み上げる（`--voice` / `--speed` で声と速さを変える） |
| `mozu say -o out.wav "文章"` | 音声を WAV に保存する |
| `Get-Content memo.md \| mozu say` | ファイルを読み上げる |
| `mozu say --show "文章"` | 読み方と辞書にない語を表示する |
| `mozu transcribe 音声ファイル` | 音声を文字にする（WAV 以外は FFmpeg で変換する） |
| `mozu listen` | マイクで聞き、無音が続いたら文字を出力する |
| `mozu voices` | 使える声を確認する |
| `mozu devices` | 入出力デバイスを確認する |
| `mozu health` | speech.cpp に接続できるか確認する |
| `mozu server start` / `stop` / `restart` | speech.cpp を起動する・止める・起動し直す（起動を mozu に任せている場合） |
| `mozu doctor` | 必要なものと設定を診断する |
| `mozu config` | 設定ファイルを開く |

文字起こしの結果は標準出力に出るので、`mozu transcribe 録音.m4a > 文字起こし.txt` のようにファイルに保存できます。

## 設定とデータ

設定とデータは `%APPDATA%\mozu` にあります。

| パス | 内容 |
|---|---|
| `config.toml` | 声、速さ、入出力デバイス、認識言語、speech.cpp の接続など。項目の説明はファイル内にある |
| `readings.toml` | 読み方の辞書 |
| `voices\` | 声のファイル。起動を mozu に任せている場合に読み込む |
| `speech\` | セットアップで入れた speech.cpp とモデル |
| `logs\` | mozu と speech.cpp のログ |
| `dictation-last.wav` | 直前の録音を残す設定にしたときだけできるファイル |

設定の変更は、mozu-tray を起動し直すと反映されます。`[server]` の項目は `mozu server restart` で反映されます。認識した文字や読み上げた文は、既定ではログに残しません。

声を足すときは、`voices\` に参照音声（`.wav`）か声のファイル（`.voice.gguf`）を置いて `mozu server restart` を実行し、設定ファイルの声の名前を変えます。声の名前は、拡張子を除いたファイル名です。

リポジトリからビルドして使う場合は、リポジトリの直下に `data\` フォルダを作ると、`%APPDATA%\mozu` の代わりに使われます。ほかの場所にしたいときは、環境変数 `MOZU_HOME` に絶対パスを設定します。既存のファイルは自動では移りません。今の置き場は `mozu config --path` で確認できます。

## speech.cpp の起動

| 動かし方 | 動き |
|---|---|
| 自分で動かす（既定） | Windows サービスなどで先に起動しておき、mozu はそこへ接続する。応答がなければエラーになる |
| mozu に任せる | mozu-tray の起動時と、使うときに応答がなければ、mozu が起動する |

mozu に任せた場合、speech.cpp は裏で動く管理用の mozu プロセスが受け持ち、トレイを終了しても止まりません。30 分使わないと止め、次に使ったときに再開します。待ち時間は設定ファイルで変えられ、0 にすると止まりません。

VRAM を空けたいときは、トレイのメニューか `mozu server stop` で止めます。この場合は使っても自動では起動せず、メニューの「speech.cpp を起動する」か `mozu server start` で再開します。

## 更新と削除

更新は、インストールと同じ一行を実行します。

削除は、導入先の `scripts\install.ps1` に `-Uninstall` を付けて実行します。アプリ、PATH、自動起動の登録が消えます。設定・辞書・モデル・ログも消す場合は、`%APPDATA%\mozu`（置き場を変えた場合はそのフォルダ）を削除してください。導入先を変えた場合は、導入時と同じ `-Dir` を指定します。

## ライセンス

mozu は [MIT](LICENSE-MIT) または [Apache-2.0](LICENSE-APACHE) のどちらかを選んで使えます。

speech.cpp とモデルの利用条件は mozu とは異なります。[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) と、選んだモデルのモデルカードを確認してください。声を複製して使うときは、本人の同意を得てください。
