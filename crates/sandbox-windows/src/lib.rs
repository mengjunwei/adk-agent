//! Windows 沙箱后端：受限令牌（restricted token）V1 占位——探测与参数构造完整，
//! 令牌创建的完整实现（CreateRestrictedToken + LOW_INTEGRITY）二期接入；
//! 占位语义=代码完整可编译可测试、包裹结果标记 sandboxed=false（降级直执 + 审计标记）。
//! 本 crate 只依赖 util——[`sandbox::PlatformSandbox`] 契约的落地在 sandbox crate 的
//! cfg 适配模块（打破 sandbox ↔ 后端 crate 循环依赖），此处暴露同名固有 API。
use util::AppResult;

/// 后端 wrap 结果（sandbox 适配层转为 `sandbox::WrappedCommand`）。
pub struct PlatformWrap {
    pub program: String,
    pub args: Vec<String>,
    /// false=后端降级直执（V1 占位实现允许，执行层记录审计标记）
    pub sandboxed: bool,
}

pub struct WindowsSandbox;

impl WindowsSandbox {
    pub fn new() -> Self {
        Self
    }

    pub fn name(&self) -> &'static str {
        "windows-restricted"
    }

    pub fn available(&self) -> bool {
        cfg!(target_os = "windows")
    }

    pub fn wrap(&self, cmd: &str, args: &[String]) -> AppResult<PlatformWrap> {
        // V1 占位：受限令牌创建接线后此处改为经 LOW_INTEGRITY 进程重启目标命令；
        // 当前保持目标不变并标记未沙箱（执行层降级直执 + 审计记录）。
        Ok(PlatformWrap {
            program: cmd.to_string(),
            args: args.to_vec(),
            sandboxed: false,
        })
    }
}

impl Default for WindowsSandbox {
    fn default() -> Self {
        Self
    }
}

#[cfg(test)]
mod tests {
    use super::WindowsSandbox;

    #[test]
    fn wrap_marks_unsandboxed_placeholder() {
        let s = WindowsSandbox::new();
        let Ok(w) = WindowsSandbox::wrap(&s, "git", &["status".to_string()]) else {
            panic!("占位后端 wrap 恒成功");
        };
        assert_eq!(w.program, "git");
        assert_eq!(w.args, vec!["status".to_string()]);
        assert!(!w.sandboxed, "V1 占位：降级直执标记");
    }

    #[test]
    fn name_is_windows_restricted() {
        assert_eq!(WindowsSandbox::name(&WindowsSandbox), "windows-restricted");
    }
}
