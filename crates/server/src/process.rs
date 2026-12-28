//! エンジンのプロセス。起動のしかた（`Spec`）と、起動したもの（`Managed`）。

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};

use anyhow::Context;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::core::PCWSTR;

use crate::{CREATE_NO_WINDOW, Engine};

/// 起動のしかた。エンジンごとの違いは、ここまでに吸収する。
/// `args` には `--host` と `--port` を含める（管理役がゲートウェイの裏の接続先に差し替える）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub engine: Engine,
    pub exe: PathBuf,
    pub args: Vec<OsString>,
    /// 追加の環境変数。
    pub envs: Vec<(&'static str, OsString)>,
    /// 標準出力・標準エラーの出力先。
    pub log: PathBuf,
}

impl Spec {
    /// 起動するコマンドの全体（ログと診断用）。
    pub fn command_line(&self) -> String {
        std::iter::once(self.exe.as_os_str())
            .chain(self.args.iter().map(OsString::as_os_str))
            .map(OsStr::to_string_lossy)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// ゲートウェイの裏（`127.0.0.1` の内部ポート）で起動するための複製を返す。
    /// ゲートウェイは `127.0.0.1` につなぐので、接続先が `localhost` や `[::1]` でも揃える。
    pub(crate) fn for_backend(&self, port: u16) -> Self {
        let mut cloned = self.clone();
        for (name, value) in [
            ("--host", "127.0.0.1".to_owned()),
            ("--port", port.to_string()),
        ] {
            if let Some(pos) = cloned.args.iter().position(|a| a == name)
                && let Some(slot) = cloned.args.get_mut(pos + 1)
            {
                *slot = value.into();
            }
        }
        cloned
    }
}

/// 起動したエンジン。捨てる（または管理役が終わる）と止まる。
pub struct Managed {
    engine: Engine,
    child: Child,
    _job: Job,
}

impl Managed {
    pub fn start(spec: &Spec) -> anyhow::Result<Self> {
        let log = File::create(&spec.log)
            .with_context(|| format!("{} を作れません", spec.log.display()))?;
        let mut command = Command::new(&spec.exe);
        command
            .args(&spec.args)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .creation_flags(CREATE_NO_WINDOW);
        // 相対パスの exe は親が空になるので、その場合は作業フォルダを変えない
        if let Some(dir) = spec.exe.parent().filter(|d| !d.as_os_str().is_empty()) {
            command.current_dir(dir);
        }
        command.envs(spec.envs.iter().map(|(k, v)| (k, v)));
        let mut child = command
            .spawn()
            .with_context(|| format!("{} を起動できません", spec.exe.display()))?;
        // 管理役が落ちても、エンジンだけが残らないようにする
        let job = match Job::new().and_then(|job| job.assign(&child).map(|()| job)) {
            Ok(job) => job,
            Err(e) => {
                let _ = child.kill();
                return Err(e.context(format!(
                    "{} を管理役に結び付けられません",
                    spec.engine.name()
                )));
            }
        };
        tracing::info!(
            "{} を起動しました: {}",
            spec.engine.name(),
            spec.command_line()
        );

        Ok(Self {
            engine: spec.engine,
            child,
            _job: job,
        })
    }

    #[cfg(test)]
    pub(crate) fn pid(&self) -> u32 {
        self.child.id()
    }

    /// 終わっていれば、その終わり方。
    pub fn exited(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }
}

impl Drop for Managed {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        tracing::info!("{} を止めました", self.engine.name());
    }
}

/// 持ち主が閉じると、中のプロセスをすべて終わらせるジョブオブジェクト。
struct Job(HANDLE);

// ハンドルは、閉じるまで持ち主のスレッドだけが使う
unsafe impl Send for Job {}

impl Job {
    fn new() -> anyhow::Result<Self> {
        unsafe {
            let handle = CreateJobObjectW(None, PCWSTR::null())?;
            let job = Self(handle);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )?;
            Ok(job)
        }
    }

    fn assign(&self, child: &Child) -> anyhow::Result<()> {
        unsafe { AssignProcessToJobObject(self.0, HANDLE(child.as_raw_handle()))? };
        Ok(())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 本物の speech.cpp ではなく ping で、起動して捨てると止まることを確かめる。
    #[test]
    fn managed_process_stops_on_drop() {
        let spec = Spec {
            engine: Engine::Speech,
            exe: PathBuf::from("ping.exe"),
            args: vec!["-t".into(), "127.0.0.1".into()],
            envs: Vec::new(),
            log: std::env::temp_dir().join(format!("mozu-server-test-{}.log", std::process::id())),
        };
        let mut managed = Managed::start(&spec).unwrap();
        let pid = managed.pid();
        assert!(managed.exited().is_none());
        assert!(is_running(pid));
        drop(managed);
        let _ = std::fs::remove_file(&spec.log);
        assert!(!is_running(pid));
    }

    pub(crate) fn is_running(pid: u32) -> bool {
        let output = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).contains(&pid.to_string())
    }
}
