//! macOS 沙箱后端：seatbelt（sandbox-exec）V1 占位——profile 构造与参数包完整，
//! profile 精细化（按 workdir 写白名单）二期接入；占位语义同 windows 后端。
//! 本 crate 只依赖 util——[`sandbox::PlatformSandbox`] 契约的落地在 sandbox crate 的
//! cfg 适配模块（打破 sandbox ↔ 后端 crate 循环依赖），此处暴露同名固有 API。
use util::AppResult;

/// 最小 seatbelt profile：全局只读 + 目标临时目录写白名单。
pub fn minimal_profile(workdir: &str) -> String {
    format!(
        "(version 1)(allow file-read*)(allow file-write* (subpath \"{workdir}\"))(deny network*)"
    )
}

/// 后端 wrap 结果（sandbox 适配层转为 `sandbox::WrappedCommand`）。
pub struct PlatformWrap {
    pub program: String,
    pub args: Vec<String>,
    /// false=后端降级直执（V1 占位实现允许，执行层记录审计标记）
    pub sandboxed: bool,
}

pub struct MacOsSandbox;

impl MacOsSandbox {
    pub fn new() -> Self {
        Self
    }

    pub fn name(&self) -> &'static str {
        "macos-seatbelt"
    }

    pub fn available(&self) -> bool {
        cfg!(target_os = "macos")
    }

    pub fn wrap(&self, cmd: &str, args: &[String]) -> AppResult<PlatformWrap> {
        let profile = minimal_profile("/tmp");
        let mut wrap_args = vec!["-p".to_string(), profile, "--".to_string(), cmd.to_string()];
        wrap_args.extend(args.iter().cloned());
        Ok(PlatformWrap {
            program: "/usr/bin/sandbox-exec".to_string(),
            args: wrap_args,
            sandboxed: true,
        })
    }
}

impl Default for MacOsSandbox {
    fn default() -> Self {
        Self
    }
}

#[cfg(test)]
mod tests {
    use super::{MacOsSandbox, minimal_profile};

    #[test]
    fn profile_is_minimal_readonly_with_write_subpath() {
        let p = minimal_profile("/tmp/adk");
        assert!(p.contains("(allow file-read*)"));
        assert!(p.contains("(deny network*)"));
        assert!(p.contains("/tmp/adk"));
    }

    #[test]
    fn wrap_prefixes_sandbox_exec_with_profile() {
        let s = MacOsSandbox::new();
        let Ok(w) = MacOsSandbox::wrap(&s, "ls", &["-la".to_string()]) else {
            panic!("seatbelt wrap 恒成功");
        };
        assert_eq!(w.program, "/usr/bin/sandbox-exec");
        assert_eq!(w.args.first(), Some(&"-p".to_string()));
        assert_eq!(w.args.last(), Some(&"-la".to_string()));
        assert!(w.sandboxed);
    }
}
