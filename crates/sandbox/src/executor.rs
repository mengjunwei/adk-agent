//! ShellExecutor 执行桥（P0 best-practices 附录 B 决议）：[`builtin_tools::ShellExecutor`]
//! 的执行层委托 adk-sandbox——Unix 经 [`adk_sandbox::ProcessBackend`]（`Language::Command`
//! 与 `with_sandbox`，Seatbelt/bubblewrap 按 target 自动选型）；Windows 经
//! [`adk_sandbox::sandbox::windows::WindowsEnforcer::spawn_contained`]（restricted-token
//! 与 Low 完整性、Job Object 树收束）。restricted token 只能在进程创建时施加
//! （CreateProcessAsUserW），进不了 `with_sandbox` 的通用包裹路径，Windows 走 enforcer
//! 自持 spawn 的特殊形态（adk-sandbox lib.rs feature 表注记的 run_confined 家族）。
//! 策略层（`has_shell_metachar`/`can_sandbox` 白名单三层裁决）保留在本 crate——那是
//! "哪些命令可进沙箱"的准入判定，adk-sandbox 不管准入。
//! 依赖方向 L3→L2（实现方依赖 trait 定义方，接口反转同 audit/审批例外）。
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use builtin_tools::{ShellExecutor, ShellOutput};
use util::{AppError, AppResult};

/// 管道读侧上限（字节）：执行输出超限截断——内存放大面收口（工具层 governor 在此
/// 之上再做字符串级截断；与 adk-sandbox ProcessBackend 默认 1MB 输出上限同量级）。
const PIPE_READ_CAP: u64 = 1024 * 1024;

/// 平台沙箱执行器：执行层委托 adk-sandbox，探测/直判复用 [`crate::SandboxExecutor`]。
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

    /// 后端在当前机器是否可用（真沙箱探测：Windows restricted-token probe_confined /
    /// Unix get_enforcer probe）——探测即真沙箱性，不存在"降级直执"形态。
    pub fn available(&self) -> bool {
        self.backend.available()
    }

    /// 白名单直判透传（复合命令先验 + 白名单命中 + 真沙箱探测三重判定），server-core
    /// SandboxGateBridge 消费同款语义。
    pub fn allows_direct(&self, cmd: &str) -> bool {
        self.backend.allows_direct(cmd)
    }
}

impl Default for SandboxShellExecutor {
    fn default() -> Self {
        Self::new()
    }
}

/// cwd 规范化：路径必须存在且为目录（canonicalize 解析真实位置——enforcer 按解析后
/// 路径授权，符号链接/相对路径在此收口）。失败即 Err（fail-closed，不落模糊目录）。
fn resolve_cwd(cwd: &str) -> AppResult<PathBuf> {
    let dir = Path::new(cwd);
    if !dir.is_dir() {
        return Err(AppError::Invalid(format!("cwd 不存在或不是目录：{cwd}")));
    }
    dir.canonicalize()
        .map_err(|e| AppError::Invalid(format!("cwd 解析失败：{cwd}（{e}）")))
}

/// 最小子环境：adk-sandbox 清空继承环境（env isolation），白名单工具命令
/// （git/cargo/rustc…）至少需要 PATH 与平台运行时变量。相比既有"继承全部环境"
/// 直执形态，此处收口了密钥类环境变量泄入子进程的面（PATH 仅为目录列表，不含密钥）。
/// Windows：SystemRoot 由 WindowsEnforcer 自动补（DLL 加载必需），TEMP/TMP/USERPROFILE
/// 供编译器临时文件与 cargo HOME；Unix：HOME（cargo HOME）+ TMPDIR。
/// PATH 缺失（异常宿主）时子进程解析不到可执行文件即失败——fail 方向安全。
fn minimal_env() -> HashMap<String, String> {
    #[cfg(target_os = "windows")]
    const KEYS: &[&str] = &["PATH", "TEMP", "TMP", "USERPROFILE"];
    #[cfg(not(target_os = "windows"))]
    const KEYS: &[&str] = &["PATH", "HOME", "TMPDIR"];
    KEYS.iter()
        .filter_map(|key| {
            std::env::var_os(key)
                .map(|value| ((*key).to_string(), value.to_string_lossy().into_owned()))
        })
        .collect()
}

#[cfg(target_os = "windows")]
mod windows_exec {
    use std::ffi::OsString;
    use std::io::Read as _;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use adk_sandbox::process_tree::JobObject;
    use adk_sandbox::sandbox::SandboxPolicyBuilder;
    use adk_sandbox::sandbox::windows::WindowsEnforcer;
    use builtin_tools::ShellOutput;
    use util::{AppError, AppResult};

    use super::{PIPE_READ_CAP, minimal_env};

    /// System32 下的 cmd.exe 绝对路径：CreateProcessAsUserW 对 bare name 的搜索顺序
    /// 含本进程与工作目录（劫持面），受限令牌路径必须用绝对路径；缺失即 fail-closed。
    fn cmd_exe() -> AppResult<PathBuf> {
        let root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .ok_or_else(|| AppError::Sandbox("SystemRoot 缺失，无法定位 cmd.exe".into()))?;
        let cmd = root.join("System32").join("cmd.exe");
        if !cmd.is_file() {
            return Err(AppError::Sandbox(format!(
                "cmd.exe 不存在：{}",
                cmd.display()
            )));
        }
        Ok(cmd)
    }

    /// 管道收集（同步 File → blocking 线程）：读侧上限截断，EOF 或上限即返回。
    fn read_capped(file: Option<std::fs::File>) -> String {
        let Some(mut file) = file else {
            return String::new();
        };
        let mut buf = Vec::new();
        let _ = file.by_ref().take(PIPE_READ_CAP).read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    }

    /// restricted-token 受限执行：`cmd /D /C <command>`（/D 忽略 AutoRun 注册表注入面）
    /// 经 [`WindowsEnforcer::spawn_contained`] 启动——受限令牌 + Low 完整性写保护 +
    /// 授权路径 RESTRICTED ACL + Job Object 从生到死收束整棵进程树。
    pub(super) async fn exec_confined(
        command: &str,
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> AppResult<ShellOutput> {
        let program = cmd_exe()?;
        // cwd 缺席落系统临时目录（spawn_contained 的 cwd 必传；与授权过的受控目录
        // 同口径，不落宿主进程目录）
        let work_dir = cwd.map_or_else(std::env::temp_dir, Path::to_path_buf);
        // 策略：cwd/系统临时目录读写授权（构建类白名单命令写 target/ 与编译器临时
        // 文件）；网络 Open——restricted-token 无网络过滤器，restrictive 模式会被
        // Unenforceable 拒绝，Open 与既有直执继承宿主网络同口径；spawn 放开（cmd /C
        // 链式启动 git 等子进程）；最小子环境（SystemRoot 由 enforcer 自动补）
        let temp = std::env::temp_dir();
        // 命令原文经环境变量原样传递（真机流程测试根治修复）：框架 quote_arg 按
        // CRT 规则对含空格/引号的整条命令重引号（\" 转义），而 cmd.exe 不认反斜杠
        // 转义——命令行双重解析把引号打碎，`node -e "code"` 实收代码支离破碎
        // （实测 exit 0 空 stdout）。环境块传值零解析，命令行仅写展开占位符，
        // cmd 展开后按原生 shell 语义执行——引号行为与真实终端一致
        const CMD_ENV_KEY: &str = "ADK_AGENT_SHELL_CMD";
        let mut builder = SandboxPolicyBuilder::new()
            .allow_read_write(&work_dir)
            .allow_read_write(&temp)
            .allow_network()
            .allow_process_spawn()
            .env(CMD_ENV_KEY, command);
        for (key, value) in minimal_env() {
            builder = builder.env(key, value);
        }
        let policy = builder.build();

        let enforcer = WindowsEnforcer::new();
        let args = [
            OsString::from("/D"),
            OsString::from("/C"),
            OsString::from(format!("%{CMD_ENV_KEY}%")),
        ];
        let mut child = enforcer
            .spawn_contained(&policy, program.as_os_str(), &args, &work_dir)
            .map_err(|e| AppError::Sandbox(format!("受限令牌进程启动失败：{e}")))?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // EOF：白名单命令不消费输入（对齐既有 Stdio::null 形态）
        drop(child.stdin.take());

        // 输出收集后台化（同步管道 → blocking 线程；Job 收树后写端全关 → EOF 收尾）
        let out_f = tokio::task::spawn_blocking(move || read_capped(stdout));
        let err_f = tokio::task::spawn_blocking(move || read_capped(stderr));

        let outcome = tokio::time::timeout(timeout, child.process.wait()).await;
        // 正常退出与超时都收树（对齐 adk-sandbox run_confined 的 end_tree 语义）：
        // 后台子孙持管道写端会拖住 EOF，terminate_and_wait 等全树退出后再收输出；
        // 超时时 Job Object 终止整棵树（替代既有 taskkill /T /F 手工杀树）
        let _ = child
            .job
            .terminate_and_wait_async(JobObject::TERMINATION_WAIT)
            .await;
        let stdout = out_f.await.unwrap_or_default();
        let stderr = err_f.await.unwrap_or_default();
        match outcome {
            Ok(Ok(code)) => Ok(ShellOutput {
                stdout,
                stderr,
                exit_code: code,
                timed_out: false,
            }),
            Ok(Err(e)) => Err(AppError::Sandbox(format!("受限进程等待失败：{e}"))),
            Err(_elapsed) => Ok(ShellOutput {
                stdout,
                stderr,
                exit_code: -1,
                timed_out: true,
            }),
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod unix_exec {
    use std::path::Path;
    use std::time::Duration;

    use adk_sandbox::{ExecRequest, Language, ProcessBackend, ProcessConfig};
    // SandboxBackend trait import（返工对照：WSL 集成测试发现 #1 Linux 编译断裂——
    // ProcessBackend::with_sandbox 产物调用 .execute 走 SandboxBackend trait 方法，
    // 缺 import 落 E0599；Windows 面不编译本模块故三绿不可见。解锁补丁同款处方）
    use adk_sandbox::{SandboxBackend, SandboxError, SandboxPolicyBuilder};
    use builtin_tools::ShellOutput;
    use util::{AppError, AppResult};

    use super::minimal_env;

    /// shell 单引号转义：cd 前缀是本层拼接的受控值，但 cwd 来自工具参数（外部输入），
    /// 单引号内的闭合序列 `'` 转义为 `'\''`，阻断经 cwd 注入第二段命令。
    fn shell_quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
    }

    /// enforcer 包裹执行：`ProcessBackend::with_sandbox` + `Language::Command`（sh -c
    /// 形态），Seatbelt/bubblewrap 由 `get_enforcer()` 按 target 自动选型并 probe。
    pub(super) async fn exec_enforced(
        command: &str,
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> AppResult<ShellOutput> {
        let enforcer = adk_sandbox::get_enforcer()
            .map_err(|e| AppError::Sandbox(format!("沙箱 enforcer 不可用：{e}")))?;
        // 策略：系统临时目录 + cwd 读写授权（编译器临时文件与 target 写；enforcer 对
        // 未授权路径 deny-by-default）；spawn 放开（sh -c fork 多命令）；网络默认
        // Denied——对齐既有 bwrap --unshare-net / seatbelt (deny network*) 口径
        let temp = std::env::temp_dir();
        let mut builder = SandboxPolicyBuilder::new()
            .allow_read_write(&temp)
            .allow_process_spawn();
        // ExecRequest 无 cwd 字段：工作目录经受控 cd 前缀表达（code 由本层拼接，
        // cwd 段经单引号转义收口），路径本体经 allow_read_write 授权进 enforcer 白名单
        let code = match cwd {
            Some(dir) => {
                builder = builder.allow_read_write(dir);
                format!("cd {} && {}", shell_quote(dir), command)
            }
            None => command.to_string(),
        };
        let backend =
            ProcessBackend::with_sandbox(ProcessConfig::default(), enforcer, builder.build());
        let request = ExecRequest {
            language: Language::Command,
            code,
            stdin: None,
            timeout,
            memory_limit_mb: None,
            env: minimal_env(),
        };
        match backend.execute(request).await {
            Ok(result) => Ok(ShellOutput {
                stdout: result.stdout,
                stderr: result.stderr,
                exit_code: result.exit_code,
                timed_out: false,
            }),
            // 超时：进程组已被 adk-sandbox 收整树；Timeout 错误不携带部分输出
            // （deviations 登记），映射为 timed_out 输出保持消费面契约
            Err(SandboxError::Timeout { .. }) => Ok(ShellOutput {
                stdout: String::new(),
                stderr: String::new(),
                exit_code: -1,
                timed_out: true,
            }),
            Err(e) => Err(AppError::Sandbox(format!("沙箱执行失败：{e}"))),
        }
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
        if command.trim().is_empty() {
            return Err(AppError::Invalid("shell 命令为空".into()));
        }
        // fail-closed：enforcer 缺席（受限令牌 probe 失败 / bwrap 缺席 / seatbelt 禁用）
        // 不得降级为无沙箱直执——拒绝执行交上层
        if !self.backend.available() {
            return Err(AppError::Sandbox(format!(
                "沙箱后端不可用：{}",
                self.backend.backend_name()
            )));
        }
        let dir = match cwd {
            Some(c) => Some(resolve_cwd(c)?),
            None => None,
        };
        #[cfg(target_os = "windows")]
        {
            windows_exec::exec_confined(command, dir.as_deref(), timeout).await
        }
        #[cfg(not(target_os = "windows"))]
        {
            unix_exec::exec_enforced(command, dir.as_deref(), timeout).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PIPE_READ_CAP, SandboxShellExecutor, minimal_env, resolve_cwd};
    use builtin_tools::ShellExecutor as _;
    use std::time::Duration;
    use util::AppError;

    /// 引号参数完整性（真机流程测试根治回归锁）：命令经环境变量原样传递——
    /// `node -e "带空格/引号的代码"` 必须完整到达解释器（此前命令行 CRT 重引号 ×
    /// cmd 双重解析把引号打碎，node 实收代码残缺、exit 0 空 stdout）。
    #[tokio::test]
    async fn exec_confined_preserves_quoted_interpreter_args() {
        let exec = SandboxShellExecutor::new();
        let out = exec
            .exec(
                "node -e \"console.log('QUOTED-ARG-OK', 1 + 2, 'a b c')\"",
                None,
                Duration::from_secs(30),
            )
            .await
            .unwrap_or_else(|e| panic!("沙箱执行失败: {e}"));
        assert!(
            out.stdout.contains("QUOTED-ARG-OK 3 a b c"),
            "引号参数必须完整到达解释器，实收 stdout: {:?} stderr: {:?} exit: {}",
            out.stdout,
            out.stderr,
            out.exit_code
        );
    }

    #[test]
    fn resolve_cwd_rejects_missing_path() {
        let missing = std::env::temp_dir().join("adk-sandbox-missing-dir-xyz");
        assert!(matches!(
            resolve_cwd(missing.to_string_lossy().as_ref()),
            Err(AppError::Invalid(_))
        ));
    }

    #[test]
    fn resolve_cwd_canonicalizes_existing_directory() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("临时目录创建失败: {e}"));
        let resolved = resolve_cwd(dir.path().to_string_lossy().as_ref())
            .unwrap_or_else(|e| panic!("存在的目录必须解析成功: {e}"));
        assert_eq!(
            resolved,
            dir.path()
                .canonicalize()
                .unwrap_or_else(|e| panic!("canonicalize 失败: {e}"))
        );
    }

    #[test]
    fn minimal_env_is_platform_allowlist() {
        let env = minimal_env();
        // PATH 是跨平台必需；其余键存在与否取决于宿主（env 缺失时跳过而非报错）
        if std::env::var_os("PATH").is_some() {
            assert!(
                env.contains_key("PATH"),
                "宿主有 PATH 时最小子环境必须带 PATH"
            );
        }
        assert!(
            env.len() <= 4,
            "最小子环境不得超过白名单键集: {:?}",
            env.keys()
        );
        let _ = PIPE_READ_CAP; // 常量在执行路径消费，此处仅保证模块引用完整
    }

    #[test]
    fn empty_command_is_rejected() {
        // 空命令在 exec 入口拒绝（与旧 split_command 空判定同语义）
        let ex = SandboxShellExecutor::new();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap_or_else(|e| panic!("测试 runtime 构建失败: {e}"));
        let err = rt
            .block_on(ex.exec("   ", None, Duration::from_secs(1)))
            .err()
            .unwrap_or_else(|| panic!("空命令必须拒绝"));
        assert!(
            matches!(err, AppError::Invalid(_)),
            "空命令归 Invalid: {err:?}"
        );
    }
}
