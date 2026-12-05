//! ShellExecutor 执行桥（Task 13 ledger ⑥）：[`builtin_tools::ShellExecutor`] 的
//! `sandbox::PlatformSandbox` 实现方——拆分命令 → cfg(target_os) 薄路由包裹 →
//! spawn → 超时进程树 kill（Windows taskkill /T /F；bwrap --die-with-parent 收束）。
//! 依赖方向 L3→L2（实现方依赖 trait 定义方，接口反转同 audit/审批例外）。
use std::process::Stdio;
use std::time::Duration;

use builtin_tools::{ShellExecutor, ShellOutput};
use tokio::io::AsyncReadExt;
use util::{AppError, AppResult};

/// 管道读侧上限（字节）：执行输出超限截断——内存放大面收口（工具层 governor 在此
/// 之上再做字符串级截断）。
const PIPE_READ_CAP: u64 = 1024 * 1024;

/// 平台沙箱执行器：以 [`crate::SandboxExecutor::current`] 的后端包裹执行。
pub struct SandboxShellExecutor {
    backend: crate::SandboxExecutor,
}

impl SandboxShellExecutor {
    pub fn new() -> Self {
        Self {
            backend: crate::SandboxExecutor::current(),
        }
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.backend_name()
    }
}

impl Default for SandboxShellExecutor {
    fn default() -> Self {
        Self::new()
    }
}

/// 简单分词（whitespace；V1 不处理引号——含引号/复合的命令形态由审批层元字符防线
/// 降级 Ask 人工把关，登记 deviations）。
fn split_command(command: &str) -> AppResult<(String, Vec<String>)> {
    let mut parts = command.split_whitespace().map(str::to_string);
    let Some(head) = parts.next() else {
        return Err(AppError::Invalid("shell 命令为空".into()));
    };
    Ok((head, parts.collect()))
}

/// 超时进程树 kill：Windows 经 taskkill /T /F（Job Object 由子进程组语义等价承担；
/// V1 不引入 win32 依赖，taskkill 是 brief 钦定的等价手段）；其余平台 kill 主进程
/// ——bwrap `--die-with-parent` 随主进程收整棵树；landlock 分支已 fail-closed，
/// 不存在未包裹的进程树。
async fn kill_tree(child: &mut tokio::process::Child) {
    #[cfg(target_os = "windows")]
    {
        if let Some(pid) = child.id() {
            let _ = tokio::process::Command::new("taskkill")
                .args(["/T", "/F", "/PID", &pid.to_string()])
                // CREATE_NO_WINDOW：后台杀树不闪控制台
                .creation_flags(0x0800_0000)
                .output()
                .await;
        }
        let _ = child.kill().await;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = child.kill().await;
    }
}

#[async_trait::async_trait]
impl ShellExecutor for SandboxShellExecutor {
    async fn exec(
        &self,
        command: &str,
        cwd: Option<&str>,
        timeout: Duration,
    ) -> AppResult<ShellOutput> {
        let (head, args) = split_command(command)?;
        // 包裹失败即沙箱域故障（9101；landlock 域启用失败 fail-closed 在此透出），
        // 不降级直执
        let wrapped = self.backend.wrap_command(&head, &args)?;
        let mut cmd = tokio::process::Command::new(&wrapped.program);
        cmd.args(&wrapped.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        #[cfg(target_os = "windows")]
        {
            // CREATE_NO_WINDOW：后台执行不闪控制台
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| AppError::Sandbox(format!("沙箱进程启动失败：{e}")))?;
        let stdout_pipe = child
            .stdout
            .take()
            .ok_or_else(|| AppError::Sandbox("沙箱进程 stdout 不可读".into()))?;
        let stderr_pipe = child
            .stderr
            .take()
            .ok_or_else(|| AppError::Sandbox("沙箱进程 stderr 不可读".into()))?;
        // 管道读后台化：读上限 PIPE_READ_CAP 防无界输出撑爆内存
        let out_f = tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = stdout_pipe.take(PIPE_READ_CAP).read_to_end(&mut buf).await;
            buf
        });
        let err_f = tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = stderr_pipe.take(PIPE_READ_CAP).read_to_end(&mut buf).await;
            buf
        });
        let wait = child.wait();
        match tokio::time::timeout(timeout, wait).await {
            Ok(Ok(status)) => {
                let stdout = out_f
                    .await
                    .map(|v| String::from_utf8_lossy(&v).into_owned())
                    .unwrap_or_default();
                let stderr = err_f
                    .await
                    .map(|v| String::from_utf8_lossy(&v).into_owned())
                    .unwrap_or_default();
                Ok(ShellOutput {
                    stdout,
                    stderr,
                    exit_code: status.code().unwrap_or(-1),
                    timed_out: false,
                })
            }
            Ok(Err(e)) => Err(AppError::Sandbox(format!("沙箱进程等待失败：{e}"))),
            Err(_) => {
                // 超时：进程树 kill 后收残缺输出（已产出部分仍回传，timed_out 标记）
                kill_tree(&mut child).await;
                let stdout = out_f
                    .await
                    .map(|v| String::from_utf8_lossy(&v).into_owned())
                    .unwrap_or_default();
                let stderr = err_f
                    .await
                    .map(|v| String::from_utf8_lossy(&v).into_owned())
                    .unwrap_or_default();
                Ok(ShellOutput {
                    stdout,
                    stderr,
                    exit_code: -1,
                    timed_out: true,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SandboxShellExecutor, split_command};
    use builtin_tools::ShellExecutor;
    use std::time::Duration;
    use util::AppError;

    #[test]
    fn split_command_head_and_args() {
        let (head, args) = split_command("git status --short")
            .ok()
            .unwrap_or_else(|| panic!("分词必须成功"));
        assert_eq!(head, "git");
        assert_eq!(args, vec!["status".to_string(), "--short".to_string()]);
        assert!(matches!(split_command("   "), Err(AppError::Invalid(_))));
    }

    #[tokio::test]
    async fn exec_returns_output_for_trivial_command() {
        let ex = SandboxShellExecutor::new();
        let out = ex
            .exec("git --version", None, Duration::from_secs(30))
            .await
            .unwrap_or_else(|e| panic!("git --version 执行失败: {e}"));
        assert!(!out.timed_out, "正常命令不得超时");
        assert_eq!(out.exit_code, 0, "git --version 恒 0 退出");
        assert!(
            out.stdout.contains("git"),
            "stdout 含版本行: {}",
            out.stdout
        );
    }

    #[tokio::test]
    async fn exec_times_out_and_kills_process() {
        let ex = SandboxShellExecutor::new();
        // 平台长命令：Windows ping 计数、其余 sleep（跨平台长驻进程）
        #[cfg(target_os = "windows")]
        let long = "ping -n 60 127.0.0.1";
        #[cfg(not(target_os = "windows"))]
        let long = "sleep 60";
        let out = ex
            .exec(long, None, Duration::from_millis(800))
            .await
            .unwrap_or_else(|e| panic!("超时执行必须返回 timed_out 输出而非错误: {e}"));
        assert!(out.timed_out, "超时必须标记 timed_out（800ms << 60s）");
        assert_eq!(out.exit_code, -1, "超时 kill 无真实退出码");
    }
}
