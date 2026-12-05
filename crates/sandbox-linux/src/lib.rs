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

    /// bwrap 在场恒可用；缺席时 landlock 兜底分支已改 fail-closed（V1 执行层未接线
    /// 进程内 landlock 域，声称 sandboxed=true 会是 fail-open——ledger ⑥），后端不可用。
    pub fn available(&self) -> bool {
        self.bwrap_path.is_some()
    }

    pub fn wrap(&self, cmd: &str, args: &[String]) -> AppResult<PlatformWrap> {
        let Some(bwrap) = &self.bwrap_path else {
            // landlock 域启用失败 fail-closed（ledger ⑥）：无 bwrap 时进程内 landlock
            // 域未接线（执行层无 landlock crate 依赖），放行=无隔离直执。拒绝包裹而非
            // 降级 sandboxed=false（与白名单直放同时放开）——白名单直判依赖
            // sandboxed=true，双保险不同时开。
            return Err(util::AppError::Sandbox(
                "沙箱后端不可用：bwrap 缺席且 landlock 域未接线（fail-closed，不降级直执）".into(),
            ));
        };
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
    fn landlock_fallback_is_fail_closed() {
        // 无 bwrap 环境（含交叉构建）：landlock 兜底改 fail-closed（ledger ⑥）——
        // wrap 报 Sandbox 错误而非声称 sandboxed=true 的未隔离执行
        let s = LinuxSandbox::new();
        if s.bwrap_path.is_none() {
            assert!(
                LinuxSandbox::wrap(&s, "ls", &["-la".to_string()]).is_err(),
                "landlock 域未接线时必须 fail-closed（不降级直执）"
            );
            assert!(
                !s.available(),
                "无 bwrap 时后端不可用（执行层拒绝启动进程）"
            );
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
