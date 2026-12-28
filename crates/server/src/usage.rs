//! 利用中・手動停止中などの印を、全アプリと管理役（`host`）で共有する。音声や文章は保存しない。
//! 排他的に開いたファイルを保持し、異常終了でも OS が利用中の印を解放する。

use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail, ensure};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, CreateMutexW, CreateProcessW, PROCESS_INFORMATION,
    ReleaseMutex, STARTUPINFOW, WaitForSingleObject,
};
use windows::core::{HSTRING, PWSTR};

use crate::Engine;

/// ほかのプロセスが排他的に開いている（ERROR_SHARING_VIOLATION）。
const SHARING_VIOLATION: i32 = 32;
/// 管理役を起動し直してみる間隔。
const LAUNCH_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub struct UsageSession {
    engine: Engine,
    directory: PathBuf,
    mutex: HSTRING,
    ready_timeout: Duration,
}

pub struct UsageGuard {
    _file: File,
}

/// 管理役が 1 つだけであることの印。持ち主が終わると（異常終了でも）外れる。
pub(crate) struct HostLock {
    _file: File,
}

impl UsageSession {
    pub fn new(engine: Engine, base_url: &str, ready_timeout: Duration) -> anyhow::Result<Self> {
        let root = mozu_config::data_dir()?.join("usage");
        // プロセス間で同じ名前になる固定のハッシュ。認証や秘密情報には使わない。
        let key = format!("{}:{base_url}", root.display())
            // 起動のしかたで exe のパスの大文字・小文字が変わっても、同じ印を使う
            .to_lowercase()
            .bytes()
            .fold(0xcbf29ce484222325u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
            });
        Self::at(
            engine,
            root.join(format!("{key:x}")),
            HSTRING::from(format!("Local\\mozu-use-{key:x}")),
            ready_timeout,
        )
    }

    fn at(
        engine: Engine,
        directory: PathBuf,
        mutex: HSTRING,
        ready_timeout: Duration,
    ) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&directory)?;
        Ok(Self {
            engine,
            directory,
            mutex,
            ready_timeout,
        })
    }

    pub fn engine(&self) -> Engine {
        self.engine
    }

    fn paused_message(&self) -> String {
        format!(
            "{} は手動停止中です。トレイか `mozu server start` で起動してください",
            self.engine.name()
        )
    }

    fn lock(&self) -> anyhow::Result<Lock> {
        let handle = unsafe { CreateMutexW(None, false, &self.mutex)? };
        let status = unsafe { WaitForSingleObject(handle, 5000) };
        if status != WAIT_OBJECT_0 && status != WAIT_ABANDONED {
            unsafe {
                let _ = CloseHandle(handle);
            }
            bail!(
                "{} の利用状態を確認できません（ロック待ち）",
                self.engine.name()
            );
        }
        Ok(Lock(handle))
    }

    pub fn begin(&self) -> anyhow::Result<UsageGuard> {
        let _lock = self.lock()?;
        ensure!(!self.paused(), "{}", self.paused_message());
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = self
            .directory
            .join(format!("{}-{time}-{serial}.use", std::process::id()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(path)?;
        Ok(UsageGuard { _file: file })
    }

    /// 確認と停止判断を同じロックの中で行い、新しい利用開始との競合を防ぐ。
    pub fn inspect<T>(&self, inspect: impl FnOnce(bool, bool) -> T) -> anyhow::Result<T> {
        let _lock = self.lock()?;
        let mut active = false;
        let mut completed = false;
        for item in std::fs::read_dir(&self.directory)? {
            let path = item?.path();
            if path.extension().is_none_or(|ext| ext != "use") {
                continue;
            }
            match OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&path)
            {
                Ok(file) => {
                    drop(file);
                    std::fs::remove_file(path)?;
                    completed = true;
                }
                Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION) => active = true,
                Err(e) => {
                    return Err(e)
                        .with_context(|| format!("{} の利用状態を読めません", self.engine.name()));
                }
            }
        }
        Ok(inspect(active, completed))
    }

    /// 手動停止中か。
    pub fn paused(&self) -> bool {
        self.directory.join("paused").exists()
    }

    /// 手動停止の印を付ける・外す。付いている間は、管理役がエンジンを止め、誰も起動しない。
    /// ファイルなので、別のセッション（Windows サービスなど）からの合図も届く。
    pub fn set_paused(&self, paused: bool) -> anyhow::Result<()> {
        let _lock = self.lock()?;
        let path = self.directory.join("paused");
        if paused {
            std::fs::write(path, [])?;
        } else if path.exists() {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }

    fn host_lock_path(&self) -> PathBuf {
        self.directory.join("host.lock")
    }

    /// 管理役が動いているか。
    pub fn host_running(&self) -> bool {
        OpenOptions::new()
            .read(true)
            .open(self.host_lock_path())
            .is_err_and(|e| e.raw_os_error() == Some(SHARING_VIOLATION))
    }

    /// 管理役になる。すでにいれば `None`。
    pub(crate) fn acquire_host(&self) -> anyhow::Result<Option<HostLock>> {
        // `host_running` が一瞬開いているだけのこともあるので、少し待ってから決める
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(self.host_lock_path())
            {
                Ok(file) => return Ok(Some(HostLock { _file: file })),
                Err(e) if e.raw_os_error() != Some(SHARING_VIOLATION) => {
                    return Err(e).with_context(|| {
                        format!("{} の管理役を始められません", self.engine.name())
                    });
                }
                Err(_) if Instant::now() >= deadline => return Ok(None),
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// 管理役がエンジンの起動をあきらめた理由。
    pub fn failure(&self) -> Option<String> {
        std::fs::read_to_string(self.directory.join("failed")).ok()
    }

    /// 使えないと分かっている理由（手動停止中か、起動に失敗した）。
    /// なくてもよいエンジンの利用者が、応答を待たずにあきらめるときに使う。
    pub fn unavailable(&self) -> Option<String> {
        if self.paused() {
            return Some(self.paused_message());
        }
        self.failure()
            .map(|reason| format!("{} を起動できません: {reason}", self.engine.name()))
    }

    pub(crate) fn record_failure(&self, reason: &str) -> anyhow::Result<()> {
        Ok(std::fs::write(self.directory.join("failed"), reason)?)
    }

    pub(crate) fn clear_failure(&self) {
        let _ = std::fs::remove_file(self.directory.join("failed"));
    }

    /// 管理役（`mozu server run`）がいなければ起動する。起動を待たずに戻る。
    pub fn launch(&self) -> anyhow::Result<()> {
        if self.paused() || self.host_running() {
            return Ok(());
        }
        self.clear_failure();
        // どのアプリも mozu.exe と同じ場所に入っている
        let exe = std::env::current_exe()?.with_file_name("mozu.exe");
        spawn_detached(&exe, self.engine.host_args())
            .with_context(|| format!("{} を起動できません", exe.display()))
    }

    /// 利用中の印を保持したまま、使えるようになるまで待つ。管理役がいなければ起動する。
    pub fn wait_ready(
        &self,
        stop: &AtomicBool,
        mut healthy: impl FnMut() -> bool,
    ) -> anyhow::Result<bool> {
        let started = Instant::now();
        let mut next_launch = started;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(false);
            }
            ensure!(!self.paused(), "{}", self.paused_message());
            if healthy() {
                return Ok(!stop.load(Ordering::Relaxed));
            }
            if self.host_running() {
                // 起動中。応答を待つ
            } else if Instant::now() >= next_launch {
                // 前回の失敗の記録が残っていても、使うときは改めて試す
                if next_launch > started
                    && let Some(reason) = self.failure()
                {
                    bail!("{} を起動できません: {reason}", self.engine.name());
                }
                next_launch = Instant::now() + LAUNCH_INTERVAL;
                self.launch()?;
            }
            ensure!(
                started.elapsed() < self.ready_timeout,
                "{} の起動を待ちきれません（初回はモデルの準備に時間がかかります）。`mozu doctor` で確かめてください",
                self.engine.name()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// 画面のないプロセスとして起動する。呼び出し元のハンドルは一切受け継がせない
/// （`std::process` は受け継ぐので、出力をパイプで読んでいる側が、管理役の終了まで待ってしまう）。
fn spawn_detached(exe: &Path, args: &str) -> windows::core::Result<()> {
    let command = format!("\"{}\" {args}", exe.display());
    // 呼び出し元の作業フォルダを受け継ぐと、動いている間そのフォルダを消せなくなる
    let directory = HSTRING::from(exe.parent().unwrap_or(exe).as_os_str());
    let spawn = |job| {
        let mut command: Vec<u16> = command.encode_utf16().chain([0]).collect();
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(
                &HSTRING::from(exe.as_os_str()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW | job,
                None,
                &directory,
                &startup,
                &mut process,
            )?;
            let _ = CloseHandle(process.hThread);
            let _ = CloseHandle(process.hProcess);
        }
        Ok(())
    };
    // 呼び出し元のターミナルやアプリと一緒に終わらないよう、ジョブから外す（許されなければそのまま）
    spawn(CREATE_BREAKAWAY_FROM_JOB).or_else(|_: windows::core::Error| spawn(Default::default()))
}

struct Lock(HANDLE);
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

pub(crate) struct IdleTimer {
    timeout: Duration,
    last_used: Instant,
}
impl IdleTimer {
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            last_used: Instant::now(),
        }
    }
    pub fn expired(&mut self, active: bool, completed: bool, now: Instant) -> bool {
        if active || completed {
            self.last_used = now;
        }
        !active
            && !self.timeout.is_zero()
            && now.saturating_duration_since(self.last_used) >= self.timeout
    }
}

#[cfg(test)]
impl UsageSession {
    pub(crate) fn for_test(name: &str) -> Self {
        let key = format!(
            "mozu-{name}-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        Self::at(
            Engine::Speech,
            std::env::temp_dir().join(&key),
            HSTRING::from(format!("Local\\{key}")),
            Duration::from_secs(1),
        )
        .unwrap()
    }

    pub(crate) fn remove_for_test(&self) {
        std::fs::remove_dir_all(&self.directory).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_work_and_completion_reset_idle_deadline() {
        let start = Instant::now();
        let mut timer = IdleTimer {
            timeout: Duration::from_secs(1800),
            last_used: start,
        };
        let later = start + Duration::from_secs(3600);
        assert!(!timer.expired(true, false, later));
        assert!(!timer.expired(false, true, later));
        assert!(!timer.expired(false, false, later + Duration::from_secs(1799)));
        assert!(timer.expired(false, false, later + Duration::from_secs(1800)));
        timer.timeout = Duration::ZERO;
        assert!(!timer.expired(false, false, later + Duration::from_secs(99999)));
    }

    #[test]
    fn leases_survive_overlap_and_release_on_close() {
        let session = UsageSession::for_test("leases");
        let first = session.begin().unwrap();
        let second = session.clone().begin().unwrap();
        assert_eq!(session.inspect(|a, c| (a, c)).unwrap(), (true, false));
        drop(first);
        assert_eq!(session.inspect(|a, c| (a, c)).unwrap(), (true, true));
        drop(second);
        assert_eq!(session.inspect(|a, c| (a, c)).unwrap(), (false, true));
        assert_eq!(session.inspect(|a, c| (a, c)).unwrap(), (false, false));
        session.set_paused(true).unwrap();
        assert!(session.paused());
        assert!(session.begin().is_err());
        assert!(session.unavailable().is_some());
        session.set_paused(false).unwrap();
        assert!(session.unavailable().is_none());
        session.record_failure("理由").unwrap();
        assert!(session.unavailable().unwrap().contains("理由"));
        session.remove_for_test();
    }
}
