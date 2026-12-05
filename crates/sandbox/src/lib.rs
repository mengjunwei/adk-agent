//! 执行沙箱：策略接口 + cfg(target_os) 薄路由。平台差异全部下沉到 sandbox-linux /
//! sandbox-windows / sandbox-macos 三个后端 crate（V1 各自最小可用实现），本 crate 只做
//! 统一入口与白名单判定——approval 第三层（沙箱调度）与工具执行层消费。
//!
//! 依赖方向说明：后端 crate 只依赖 util（避免 sandbox ↔ 后端循环依赖），
//! [`PlatformSandbox`] 契约由本 crate 尾部的 cfg 适配模块为各后端固有 API 落地，
//! 公开 API（`sandbox::PlatformSandbox` / `sandbox::WrappedCommand`）不受影响。
use util::{AppError, AppResult};

/// 可入箱命令白名单（第三层沙箱调度的准入判定）。
pub fn can_sandbox(cmd: &str) -> bool {
    let head = cmd.split_whitespace().next().unwrap_or_default();
    let rest = cmd.trim_start_matches(head).trim_start();
    match head {
        "git" => matches!(
            rest.split_whitespace().next().unwrap_or_default(),
            "status" | "log" | "diff" | "show" | "blame"
        ),
        "ls" | "cat" | "head" | "tail" | "rg" | "grep" | "find" | "wc" => true,
        "cargo" => matches!(
            rest.split_whitespace().next().unwrap_or_default(),
            "test" | "check" | "build" | "clippy" | "fmt"
        ),
        "rustc" | "node" | "python" => true,
        _ => false,
    }
}

/// 平台后端统一契约（三平台 crate 经本 crate 的 cfg 适配模块实现）。
pub trait PlatformSandbox: Send + Sync {
    fn name(&self) -> &'static str;
    /// 后端在当前机器是否可用（如 bwrap 未安装、seatbelt 被禁用时 false）。
    fn available(&self) -> bool;
    /// 把目标命令包裹为沙箱执行形态（参数包或进程内限制标记）。
    fn wrap(&self, cmd: &str, args: &[String]) -> AppResult<WrappedCommand>;
}

#[derive(Debug, Clone)]
pub struct WrappedCommand {
    pub program: String,
    pub args: Vec<String>,
    /// false=后端降级直执（V1 占位实现允许，执行层记录审计标记）
    pub sandboxed: bool,
}

pub struct SandboxExecutor {
    backend: Box<dyn PlatformSandbox>,
}

impl SandboxExecutor {
    /// cfg(target_os) 薄路由：按编译目标选择平台后端。
    pub fn current() -> Self {
        #[cfg(target_os = "linux")]
        let backend: Box<dyn PlatformSandbox> = Box::new(sandbox_linux::LinuxSandbox::new());
        #[cfg(target_os = "windows")]
        let backend: Box<dyn PlatformSandbox> = Box::new(sandbox_windows::WindowsSandbox::new());
        #[cfg(target_os = "macos")]
        let backend: Box<dyn PlatformSandbox> = Box::new(sandbox_macos::MacOsSandbox::new());
        #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
        compile_error!("adk-agent V1 仅支持 linux/windows/macos 三平台沙箱后端");
        Self { backend }
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.name()
    }

    pub fn wrap_command(&self, cmd: &str, args: &[String]) -> AppResult<WrappedCommand> {
        if cmd.is_empty() {
            return Err(AppError::Invalid("沙箱目标命令为空".into()));
        }
        if !self.backend.available() {
            // 后端不可用归沙箱域故障（错误码 9101 SANDBOX_FAILURE），非 9001 兜底
            return Err(AppError::Sandbox(format!(
                "沙箱后端不可用：{}",
                self.backend.name()
            )));
        }
        self.backend.wrap(cmd, args)
    }
}

#[cfg(target_os = "linux")]
mod backend_linux {
    use super::{PlatformSandbox, WrappedCommand};
    use util::AppResult;

    impl PlatformSandbox for sandbox_linux::LinuxSandbox {
        fn name(&self) -> &'static str {
            sandbox_linux::LinuxSandbox::name(self)
        }

        fn available(&self) -> bool {
            sandbox_linux::LinuxSandbox::available(self)
        }

        fn wrap(&self, cmd: &str, args: &[String]) -> AppResult<WrappedCommand> {
            let w = sandbox_linux::LinuxSandbox::wrap(self, cmd, args)?;
            Ok(WrappedCommand {
                program: w.program,
                args: w.args,
                sandboxed: w.sandboxed,
            })
        }
    }
}

#[cfg(target_os = "windows")]
mod backend_windows {
    use super::{PlatformSandbox, WrappedCommand};
    use util::AppResult;

    impl PlatformSandbox for sandbox_windows::WindowsSandbox {
        fn name(&self) -> &'static str {
            sandbox_windows::WindowsSandbox::name(self)
        }

        fn available(&self) -> bool {
            sandbox_windows::WindowsSandbox::available(self)
        }

        fn wrap(&self, cmd: &str, args: &[String]) -> AppResult<WrappedCommand> {
            let w = sandbox_windows::WindowsSandbox::wrap(self, cmd, args)?;
            Ok(WrappedCommand {
                program: w.program,
                args: w.args,
                sandboxed: w.sandboxed,
            })
        }
    }
}

#[cfg(target_os = "macos")]
mod backend_macos {
    use super::{PlatformSandbox, WrappedCommand};
    use util::AppResult;

    impl PlatformSandbox for sandbox_macos::MacOsSandbox {
        fn name(&self) -> &'static str {
            sandbox_macos::MacOsSandbox::name(self)
        }

        fn available(&self) -> bool {
            sandbox_macos::MacOsSandbox::available(self)
        }

        fn wrap(&self, cmd: &str, args: &[String]) -> AppResult<WrappedCommand> {
            let w = sandbox_macos::MacOsSandbox::wrap(self, cmd, args)?;
            Ok(WrappedCommand {
                program: w.program,
                args: w.args,
                sandboxed: w.sandboxed,
            })
        }
    }
}
