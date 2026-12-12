//! speech.cpp (`speech serve`) の OpenAI 互換 HTTP API を呼ぶ同期クライアント。
//!
//! mozu のアプリはすべてこのクレートを通して speech.cpp を使う。
//! サーバーの起動・停止はしない（managed のときは `mozu-server` が行う）。

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// 接続できない、タイムアウトしたなど、HTTP の応答が得られなかった。
    #[error("speech.cpp に接続できません: {0}")]
    Transport(#[from] ureq::Error),
    /// サーバーがエラーを返した。
    #[error("speech.cpp がエラーを返しました (HTTP {status}): {message}")]
    Api { status: u16, message: String },
    /// 応答の形が想定と違う。
    #[error("speech.cpp の応答を読めません: {0}")]
    Decode(String),
    #[error("speech.cpp の通信に失敗しました: {0}")]
    Streaming(#[from] reqwest::Error),
    #[error("通信の実行環境を作れません: {0}")]
    Runtime(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// `POST /v1/audio/transcriptions` のオプション。空文字は `None` と同じ（送らない）。
#[derive(Debug, Clone, Default)]
pub struct TranscribeOptions {
    /// 例: `ja`。`None` ならサーバー側の自動判定。
    pub language: Option<String>,
    /// 固有名詞や表記のヒント。
    pub prompt: Option<String>,
}

/// `POST /v1/audio/speech` の要求。
///
/// 文章は丸ごと送ってよい。speech.cpp がモデルの仕様に合わせて分割・継続合成し、
/// できた分から順に返してくる。
#[derive(Debug, Clone, Serialize)]
pub struct SpeechRequest {
    pub input: String,
    pub voice: String,
    /// 話す速さ（Irodori-TTS v5 は 1.0 が基本）。
    pub speed: f32,
    /// `None` ならサーバーが選ぶ（選んだ値は `SpeechStream::seed`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// 話し方の指示（Irodori-TTS v5 などのスタイル指定）。空なら送らない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// 合成した分から順に届く音声（16bit・リトルエンディアン・モノラルの PCM）。
/// 落とすと接続が切れ、サーバーは残りの合成をやめる。
pub struct SpeechStream {
    pub sample_rate: u32,
    /// 合成に使った種。同じ種を送ると同じ読み方になる。
    pub seed: Option<u64>,
    reader: ureq::BodyReader<'static>,
    /// 前回の読み出しで余った 1 バイト（サンプルの途中で切れたとき）。
    odd: Option<u8>,
}

impl SpeechStream {
    /// 次に届いた分を -1.0〜1.0 のサンプルにして返す。終わりまで読んだら `None`。
    pub fn next_samples(&mut self) -> Result<Option<Vec<f32>>> {
        let mut buf = [0u8; 16 * 1024];
        loop {
            let n = self.reader.read(&mut buf).map_err(read_error)?;
            if n == 0 {
                return Ok(None);
            }
            let mut bytes = Vec::with_capacity(n + 1);
            bytes.extend(self.odd.take());
            bytes.extend_from_slice(&buf[..n]);
            if bytes.len() % 2 == 1 {
                self.odd = bytes.pop();
            }
            if !bytes.is_empty() {
                return Ok(Some(
                    bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&b| i16::from_le_bytes(b) as f32 / 32768.0)
                        .collect(),
                ));
            }
        }
    }
}

/// `GET /v1/models` の 1 項目。
#[derive(Debug, Clone)]
pub struct ModelInfo {
    pub id: String,
    /// サーバーが報告する speech.cpp のバージョン（例: `0.17.0`）。
    pub version: String,
    /// `synthesis`（合成）/ `recognition`（認識）/ `detection`（発話の検出）
    pub task: String,
    /// 合成モデルの声。`none`（参照音声なし）も含む。
    pub voices: Vec<VoiceInfo>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VoiceInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone)]
pub struct Client {
    base_url: String,
    agent: ureq::Agent,
    timeout: Duration,
}

impl Client {
    pub fn new(base_url: impl Into<String>, timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            agent,
            timeout,
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// 応答待ちと受信待ちを含めて中断できる合成。中断すると接続を閉じる。
    pub fn speech_cancellable(
        &self,
        request: &SpeechRequest,
        stop: &AtomicBool,
        mut on_samples: impl FnMut(&[f32], u32),
    ) -> Result<bool> {
        if stop.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let transfer = async {
                let client = reqwest::Client::builder()
                    .pool_max_idle_per_host(0)
                    .redirect(reqwest::redirect::Policy::none())
                    .connect_timeout(self.timeout)
                    .read_timeout(self.timeout)
                    .build()?;
                let mut body =
                    serde_json::to_value(request).map_err(|e| Error::Decode(e.to_string()))?;
                body["response_format"] = "pcm".into();
                let json = serde_json::to_vec(&body).map_err(|e| Error::Decode(e.to_string()))?;
                let mut response = client
                    .post(format!("{}/v1/audio/speech", self.base_url))
                    .header("Content-Type", "application/json")
                    .body(json)
                    .send()
                    .await?;
                if !response.status().is_success() {
                    let status = response.status().as_u16();
                    let message = response.text().await?;
                    return Err(Error::Api { status, message });
                }
                let rate = response
                    .headers()
                    .get("X-Sample-Rate")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u32>().ok())
                    .filter(|v| (8000..=192000).contains(v))
                    .ok_or_else(|| Error::Decode("X-Sample-Rate が不正です".into()))?;
                let mut odd = None;
                while let Some(chunk) = response.chunk().await? {
                    let mut bytes = Vec::with_capacity(chunk.len() + 1);
                    bytes.extend(odd.take());
                    bytes.extend_from_slice(&chunk);
                    if bytes.len() % 2 == 1 {
                        odd = bytes.pop();
                    }
                    let samples: Vec<f32> = bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&b| i16::from_le_bytes(b) as f32 / 32768.0)
                        .collect();
                    on_samples(&samples, rate);
                }
                if odd.is_some() {
                    return Err(Error::Decode("PCM がサンプルの途中で終わりました".into()));
                }
                Ok(true)
            };
            let cancelled = async {
                while !stop.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };
            tokio::select! {
                biased;
                _ = cancelled => Ok(false),
                result = transfer => result,
            }
        })
    }

    /// `GET /health` が 200 を返すか確かめる。
    pub fn health(&self) -> Result<()> {
        let mut res = self
            .agent
            .get(format!("{}/health", self.base_url))
            .config()
            .timeout_global(Some(self.timeout.min(Duration::from_secs(3))))
            .build()
            .call()?;
        check_status(&mut res)?;
        Ok(())
    }

    /// WAV ファイルの中身を丸ごと送り、認識した文字列を返す。
    pub fn transcribe(&self, wav: &[u8], options: &TranscribeOptions) -> Result<String> {
        let mut form = Multipart::new();
        form.file("file", "audio.wav", "audio/wav", wav);
        let fields = [("language", &options.language), ("prompt", &options.prompt)];
        for (name, value) in fields {
            if let Some(value) = value.as_deref().filter(|v| !v.is_empty()) {
                form.text(name, value);
            }
        }
        let (content_type, body) = form.finish();

        let mut res = self
            .agent
            .post(format!("{}/v1/audio/transcriptions", self.base_url))
            .header("Content-Type", &content_type)
            .send(&body[..])?;
        check_status(&mut res)?;

        #[derive(Deserialize)]
        struct Transcription {
            text: String,
        }
        let text = res.body_mut().read_to_string()?;
        let parsed: Transcription =
            serde_json::from_str(&text).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(parsed.text)
    }

    /// `GET /v1/models`。サーバーが載せているモデルと、合成モデルの声の一覧。
    pub fn models(&self) -> Result<Vec<ModelInfo>> {
        let mut res = self
            .agent
            .get(format!("{}/v1/models", self.base_url))
            .call()?;
        check_status(&mut res)?;

        #[derive(Deserialize)]
        struct List {
            data: Vec<Entry>,
        }
        #[derive(Deserialize)]
        struct Entry {
            id: String,
            #[serde(default)]
            version: String,
            #[serde(default)]
            speech: Option<Detail>,
        }
        #[derive(Deserialize)]
        struct Detail {
            #[serde(default)]
            task: String,
            #[serde(default)]
            voices: Vec<VoiceInfo>,
        }
        let text = res.body_mut().read_to_string()?;
        let list: List = serde_json::from_str(&text).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(list
            .data
            .into_iter()
            .map(|e| {
                let (task, voices) = e.speech.map(|d| (d.task, d.voices)).unwrap_or_default();
                ModelInfo {
                    id: e.id,
                    version: e.version,
                    task,
                    voices,
                }
            })
            .collect())
    }

    /// 文章を音声にし、合成した分から順に受け取る。
    ///
    /// 長い文章は合成し終えるまで時間がかかるので、待つ上限は応答が始まるまでにだけ掛ける。
    pub fn speech(&self, request: &SpeechRequest) -> Result<SpeechStream> {
        #[derive(Serialize)]
        struct Body<'a> {
            #[serde(flatten)]
            request: &'a SpeechRequest,
            response_format: &'static str,
        }
        let body = Body {
            request,
            response_format: "pcm",
        };
        let json = serde_json::to_vec(&body).map_err(|e| Error::Decode(e.to_string()))?;
        let mut res = self
            .agent
            .post(format!("{}/v1/audio/speech", self.base_url))
            .config()
            .timeout_global(None)
            .timeout_recv_response(Some(self.timeout))
            .timeout_recv_body(Some(self.timeout))
            .build()
            .header("Content-Type", "application/json")
            .send(&json[..])?;
        check_status(&mut res)?;
        let header = |name: &str| {
            res.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
        };
        let sample_rate = header("X-Sample-Rate")
            .and_then(|r| u32::try_from(r).ok())
            .filter(|r| (8000..=192000).contains(r))
            .ok_or_else(|| Error::Decode("X-Sample-Rate がありません".into()))?;
        let seed = header("X-Speech-Seed");
        Ok(SpeechStream {
            sample_rate,
            seed,
            reader: res.into_body().into_reader(),
            odd: None,
        })
    }
}

/// 本文を読む途中の失敗。
fn read_error(e: std::io::Error) -> Error {
    match e.downcast::<ureq::Error>() {
        Ok(e) => Error::Transport(e),
        Err(e) => Error::Transport(ureq::Error::Io(e)),
    }
}

/// 2xx 以外なら、OpenAI 形式のエラー本文からメッセージを取り出して返す。
fn check_status(res: &mut ureq::http::Response<ureq::Body>) -> Result<()> {
    let status = res.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(());
    }

    #[derive(Deserialize)]
    struct ErrorBody {
        error: ErrorDetail,
    }
    #[derive(Deserialize)]
    struct ErrorDetail {
        message: String,
    }
    let body = res.body_mut().read_to_string().unwrap_or_default();
    let message = serde_json::from_str::<ErrorBody>(&body)
        .map(|b| b.error.message)
        .unwrap_or(body);
    Err(Error::Api { status, message })
}

/// multipart/form-data の本文を組み立てる。
///
/// ureq 3 の multipart は semver の対象外（unversioned）なので、自前で組む。
struct Multipart {
    boundary: String,
    body: Vec<u8>,
}

impl Multipart {
    fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        Self {
            boundary: format!("mozu-boundary-{nanos:x}"),
            body: Vec::new(),
        }
    }

    fn text(&mut self, name: &str, value: &str) {
        self.header(&format!(
            "Content-Disposition: form-data; name=\"{name}\"\r\n"
        ));
        self.body.extend_from_slice(value.as_bytes());
        self.body.extend_from_slice(b"\r\n");
    }

    fn file(&mut self, name: &str, file_name: &str, mime: &str, data: &[u8]) {
        self.header(&format!(
            "Content-Disposition: form-data; name=\"{name}\"; filename=\"{file_name}\"\r\n\
             Content-Type: {mime}\r\n"
        ));
        self.body.extend_from_slice(data);
        self.body.extend_from_slice(b"\r\n");
    }

    fn header(&mut self, headers: &str) {
        self.body
            .extend_from_slice(format!("--{}\r\n{headers}\r\n", self.boundary).as_bytes());
    }

    /// `(Content-Type ヘッダーの値, 本文)` を返す。
    fn finish(mut self) -> (String, Vec<u8>) {
        self.body
            .extend_from_slice(format!("--{}--\r\n", self.boundary).as_bytes());
        (
            format!("multipart/form-data; boundary={}", self.boundary),
            self.body,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ヘッダー待ち・本文待ちの両方で、停止後に相手へ切断が届くことを確かめる。
    #[test]
    fn cancellation_closes_stalled_connection() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::sync::{Arc, mpsc};
        for headers in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let (ready_tx, ready_rx) = mpsc::channel();
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    socket.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let length: usize = String::from_utf8(request)
                    .unwrap()
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|s| s.trim().parse().unwrap())
                    })
                    .unwrap();
                socket.read_exact(&mut vec![0; length]).unwrap();
                if headers {
                    socket.write_all(b"HTTP/1.1 200 OK\r\nX-Sample-Rate: 24000\r\nContent-Length: 100000\r\n\r\n").unwrap();
                }
                ready_tx.send(()).unwrap();
                // 切断まで待つ。タイムアウトなら、停止で接続が閉じていない。
                let closed = socket.read(&mut [0]);
                assert!(
                    matches!(closed, Ok(0))
                        || closed.is_err_and(|e| matches!(
                            e.kind(),
                            std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionAborted
                        ))
                );
            });
            let stop = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&stop);
            let cancel = std::thread::spawn(move || {
                ready_rx.recv_timeout(Duration::from_secs(3)).unwrap();
                flag.store(true, Ordering::Relaxed);
            });
            let client = Client::new(format!("http://{address}"), Duration::from_secs(30));
            let request = SpeechRequest {
                input: "確認".into(),
                voice: "none".into(),
                speed: 1.0,
                seed: None,
                instructions: None,
            };
            assert!(
                !client
                    .speech_cancellable(&request, &stop, |_, _| {})
                    .unwrap()
            );
            cancel.join().unwrap();
            server.join().unwrap();
        }
    }

    #[test]
    fn multipart_layout() {
        let mut form = Multipart::new();
        form.text("language", "ja");
        form.file("file", "a.wav", "audio/wav", b"RIFF");
        let boundary = form.boundary.clone();
        let (content_type, body) = form.finish();
        assert_eq!(
            content_type,
            format!("multipart/form-data; boundary={boundary}")
        );
        let expected = format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\nja\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\
             Content-Type: audio/wav\r\n\r\nRIFF\r\n--{b}--\r\n",
            b = boundary
        );
        assert_eq!(String::from_utf8(body).unwrap(), expected);
    }

    /// 稼働中の speech.cpp サーバーに対して、合成した声をそのまま認識させる。
    /// `cargo test -p speechcpp-client -- --ignored` で実行する。
    #[test]
    #[ignore = "speech.cpp サーバーが必要"]
    fn roundtrip_against_service() {
        let url = std::env::var("MOZU_TEST_SERVER_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8012".into());
        let client = Client::new(url, Duration::from_secs(60));
        client.health().unwrap();
        let models = client.models().unwrap();
        let voice = models
            .iter()
            .filter(|m| m.task == "synthesis")
            .flat_map(|m| m.voices.iter())
            .find(|v| v.name != "none")
            .map(|v| v.name.clone())
            .unwrap_or_else(|| "none".into());
        let request = SpeechRequest {
            input: "今日はいい天気ですね。".into(),
            voice,
            speed: 1.0,
            seed: None,
            instructions: None,
        };
        let mut stream = client.speech(&request).unwrap();
        let mut samples = Vec::new();
        while let Some(chunk) = stream.next_samples().unwrap() {
            samples.extend(chunk);
        }
        let wav = wav_bytes(&samples, stream.sample_rate);
        let options = TranscribeOptions {
            language: Some("ja".into()),
            ..Default::default()
        };
        let text = client.transcribe(&wav, &options).unwrap();
        assert!(text.contains("天気"), "認識結果: {text}");
    }

    /// 16bit PCM モノラルの WAV（このクレートは WAV を扱わないので、テスト用に組む）。
    fn wav_bytes(samples: &[f32], rate: u32) -> Vec<u8> {
        let data = samples.len() as u32 * 2;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // モノラル
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data.to_le_bytes());
        for s in samples {
            out.extend_from_slice(&((s * 32767.0) as i16).to_le_bytes());
        }
        out
    }
}
