//! Linux 沙箱后端：bwrap（bubblewrap）优先，缺席时 landlock 文件访问域。
//! V1 最小可用：bwrap 构造参数包；landlock 模式无参数包裹（进程内 LSMDOMAIN 由执行层启用）。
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

pub struct LinuxSandbox {
    pub(crate) bwrap_path: Option<std::path::PathBuf>,
}

impl LinuxSandbox {
    pub fn new() -> Self {
        // 探测顺序：PATH 上的 bwrap → /usr/bin/bwrap → None（landlock 兜底）
        let bwrap_path = std::env::var_os("PATH")
            .as_deref()
            .map(std::env::split_paths)
            .map(|paths| paths.map(|p| p.join("bwrap")).find(|p| p.is_file()))
            .unwrap_or(None)
            .or_else(|| Some(std::path::PathBuf::from("/usr/bin/bwrap")).filter(|p| p.is_file()));
        Self { bwrap_path }
    }

    pub fn name(&self) -> &'static str {
        if self.bwrap_path.is_some() {
            "bwrap"
        } else {
            "landlock"
        }
    }

    /// landlock 需内核 >=5.13，V1 视为恒可用由内核拒绝时降级。
    pub fn available(&self) -> bool {
        self.bwrap_path.is_some() || cfg!(target_os = "linux")
    }

    pub fn wrap(&self, cmd: &str, args: &[String]) -> AppResult<PlatformWrap> {
        if let Some(bwrap) = &self.bwrap_path {
            let mut wrap_args = vec![
                "--ro-bind".to_string(),
                "/".to_string(),
                "--proc".to_string(),
                "/proc".to_string(),
                "--dev".to_string(),
                "/dev".to_string(),
                "--unshare-net".to_string(),
                "--die-with-parent".to_string(),
                "--".to_string(),
            ];
            wrap_args.push(cmd.to_string());
            wrap_args.extend(args.iter().cloned());
            Ok(PlatformWrap {
                program: bwrap.display().to_string(),
                args: wrap_args,
                sandboxed: true,
            })
        } else {
            // landlock 模式：参数不包裹，进程内文件访问域由执行层经 landlock crate 启用
            Ok(PlatformWrap {
                program: cmd.to_string(),
                args: args.to_vec(),
                sandboxed: true,
            })
        }
    }
}

impl Default for LinuxSandbox {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::LinuxSandbox;

    #[test]
    fn bwrap_args_contain_isolation_flags() {
        // 无 bwrap 的环境走 landlock 分支；有 bwrap 时断言隔离参数齐备
        let s = LinuxSandbox::new();
        if s.bwrap_path.is_some() {
            let Ok(w) = LinuxSandbox::wrap(&s, "ls", &["-la".to_string()]) else {
                panic!("bwrap 在场时 wrap 必须成功");
            };
            assert!(w.args.contains(&"--unshare-net".to_string()));
            assert!(w.args.contains(&"--die-with-parent".to_string()));
            assert_eq!(w.args.last(), Some(&"-la".to_string()));
        }
    }

    #[test]
    fn landlock_fallback_preserves_command_verbatim() {
        // 无 bwrap 的环境（含 Windows/macOS 交叉构建）：landlock 分支参数不包裹，
        // 目标命令与参数原样保留且标记已沙箱（进程内域由执行层启用）
        let s = LinuxSandbox::new();
        if s.bwrap_path.is_none() {
            let Ok(w) = LinuxSandbox::wrap(&s, "ls", &["-la".to_string()]) else {
                panic!("landlock 分支 wrap 必须成功");
            };
            assert_eq!(w.program, "ls");
            assert_eq!(w.args, vec!["-la".to_string()]);
            assert!(w.sandboxed);
        }
    }

    #[test]
    fn name_reflects_probe_result() {
        let s = LinuxSandbox::new();
        let expected = if s.bwrap_path.is_some() {
            "bwrap"
        } else {
            "landlock"
        };
        assert_eq!(LinuxSandbox::name(&s), expected);
    }
}
