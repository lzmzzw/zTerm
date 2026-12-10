// Author: Liz
use crate::error::AppResult;

#[cfg(windows)]
pub use windows_guard::ProxyProcessGuard;

#[cfg(not(windows))]
pub struct ProxyProcessGuard;

#[cfg(not(windows))]
impl ProxyProcessGuard {
    pub fn attach(_: &tokio::process::Child) -> AppResult<Self> {
        Ok(Self)
    }
}

#[cfg(windows)]
mod windows_guard {
    use super::*;
    use crate::{error::AppError, services::pty_process_guard::attach_kill_on_close_job};
    use std::os::windows::io::OwnedHandle;

    /// An unnamed, non-inheritable Job handle. Its final close kills assigned
    /// processes and descendants created after assignment, even after parent exit.
    pub struct ProxyProcessGuard {
        _job: OwnedHandle,
    }

    impl ProxyProcessGuard {
        pub fn attach(child: &tokio::process::Child) -> AppResult<Self> {
            let process = child
                .raw_handle()
                .ok_or_else(|| AppError::ssh("SSH 代理进程已退出，无法建立进程清理组"))?;
            let job = attach_kill_on_close_job(process)
                .map_err(|error| AppError::ssh(format!("绑定 SSH 代理进程清理组失败: {error}")))?;
            Ok(Self { _job: job })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{
            os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
            process::Stdio,
            time::Duration,
        };
        use tokio::{io::AsyncWriteExt, process::Command};
        use windows::Win32::{
            Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
        };

        #[test]
        fn proxy_process_guard_is_send_and_sync() {
            fn send_sync<T: Send + Sync>() {}
            send_sync::<ProxyProcessGuard>();
        }

        #[tokio::test]
        async fn closing_job_terminates_local_root_and_spawned_descendant() {
            struct PidFile(std::path::PathBuf);
            impl Drop for PidFile {
                fn drop(&mut self) {
                    let _ = std::fs::remove_file(&self.0);
                }
            }
            let path = PidFile(
                std::env::temp_dir()
                    .join(format!("zterm-proxy-job-test-{}.pid", uuid::Uuid::new_v4())),
            );
            let script = "[Console]::ReadLine() | Out-Null; $p=Start-Process powershell.exe -ArgumentList '-NoProfile','-NonInteractive','-Command','Start-Sleep -Seconds 120' -WindowStyle Hidden -PassThru; [IO.File]::WriteAllText($env:ZTERM_TEST_CHILD_PID_PATH,[string]$p.Id); Start-Sleep -Seconds 120";
            let mut root = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", script])
                .env("ZTERM_TEST_CHILD_PID_PATH", &path.0)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(0x08000000)
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let guard = ProxyProcessGuard::attach(&root).unwrap();
            root.stdin
                .as_mut()
                .unwrap()
                .write_all(b"go\n")
                .await
                .unwrap();
            let pid = tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    if let Ok(text) = std::fs::read_to_string(&path.0) {
                        if let Ok(pid) = text.trim().parse::<u32>() {
                            break pid;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("local descendant must start");
            let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.unwrap();
            let descendant = unsafe { OwnedHandle::from_raw_handle(raw.0) };
            assert_eq!(
                unsafe { WaitForSingleObject(HANDLE(descendant.as_raw_handle()), 0) },
                WAIT_TIMEOUT
            );
            drop(guard);
            tokio::time::timeout(Duration::from_secs(5), root.wait())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                unsafe { WaitForSingleObject(HANDLE(descendant.as_raw_handle()), 5000) },
                WAIT_OBJECT_0,
                "closing Job must stop descendant too"
            );
        }
    }
}
