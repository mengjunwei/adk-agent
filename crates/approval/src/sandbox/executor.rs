//! ShellExecutor 执行桥（P0 best-practices 附录 B 决议）：[`tools::builtin::ShellExecutor`]
//! 的执行层委托 adk-sandbox——Unix 经 [`adk_sandbox::ProcessBackend`]（`Language::Command`
//! 与 `with_sandbox`，Seatbelt/bubblewrap 按 target 自动选型）；Windows 经
//! [`adk_sandbox::sandbox::windows::WindowsEnforcer::spawn_contained`]（restricted-token
//! 与 Low 完整性、Job Object 树收束）。restricted token 只能在进程创建时施加
//! （CreateProcessAsUserW），进不了 `with_sandbox` 的通用包裹路径，Windows 走 enforcer
//! 自持 spawn 的特殊形态（adk-sandbox lib.rs feature 表注记的 run_confined 家族）。
//! 策略层（`has_shell_metachar`/`can_sandbox` 白名单三层裁决）保留在本 crate——那是
//! "哪些命令可进沙箱"的准入判定，adk-sandbox 不管准入。
//!
//! ============ 工作区根绑定（cwd 越权修复） ============
//!
//! 沙箱执行器必须绑定工作区根（[`SandboxShellExecutor::with_workspace_root`]）：
//! - `cwd=None` 缺省落**工作区根**（不再是系统临时目录或宿主进程目录——与 shell 工具
//!   自述 "Runs with cwd at the workspace root" 一致）；
//! - 显式 `cwd`（绝对路径或相对工作区根的路径）经 `canonicalize` 解析符号链接/ junction
//!   后，必须落在声明的可写根集合或只读根集合内，否则执行前以 `AppError::Invalid`
//!   拒绝（`..` 逃逸、根外绝对路径、指向根外的符号链接一律拦截）；
//! - Windows 与 Unix 策略均只对**绑定根集合**授予文件系统权限（不再对任意调用方 cwd
//!   目录 `allow_read_write`）；只读根内 cwd 仅获只读授权。
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tools::builtin::{ShellExecutor, ShellOutput};
use util::{AppError, AppResult};

/// 管道读侧上限（字节）：执行输出超限截断——内存放大面收口（工具层 governor 在此
/// 之上再做字符串级截断；与 adk-sandbox ProcessBackend 默认 1MB 输出上限同量级）。
const PIPE_READ_CAP: u64 = 1024 * 1024;

/// 规范化后的允许根集合（每次执行期解析一次，避免启动后目录重建导致 canonical 失配）。
#[derive(Debug, Clone)]
pub struct ResolvedRoots {
    /// 主工作区根（缺省 cwd，可写）
    pub workspace: PathBuf,
    /// 可写根集合（首位为 workspace）
    pub writable: Vec<PathBuf>,
    /// 只读根集合（已剔除落在可写根内的冗余条目）——cwd 校验面
    pub read_only: Vec<PathBuf>,
    /// 只读授权面（item229 D1 修复）：沙箱 ACL grant 实际下放的子树（消费子树
    /// ——如主仓 `.git`/legacy `.tool-results`），空 = 回落 `read_only` 整集合。
    /// 受限令牌授权经 SetNamedSecurityInfoW 写继承 ACE，每 exec 重写传播代价
    /// ∝ 子树规模（Windows 无 identical-skip）——授权面必须远小于校验面。
    pub read_grants: Vec<PathBuf>,
    /// 出口改写锚表（item229 P2·路径虚拟化）：`(宿主根, 锚)` 对——confined/
    /// unconfined 输出与错误原文的宿主真值在返回前改写为锚形态（item178 C3/C6）。
    pub path_anchors: Vec<(PathBuf, String)>,
}

fn canonical_existing_dirs(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter_map(|p| p.canonicalize().ok())
        .filter(|p| p.is_dir())
        .collect()
}

/// 平台沙箱执行器：执行层委托 adk-sandbox，探测/直判复用 [`super::SandboxExecutor`]。
pub struct SandboxShellExecutor {
    backend: super::SandboxExecutor,
    workspace_root: PathBuf,
    extra_writable_roots: Vec<PathBuf>,
    read_only_roots: Vec<PathBuf>,
    /// 会话工作区根解析器（item229 P1 worktree 基座·五注入点之二）：Some 时
    /// `exec_for`/cwd 校验按会话解析 ResolvedRoots（writable=会话 worktree，
    /// read_only=主仓+legacy）；None/未解析回落固定根集合。逐调用解析——
    /// 同进程多会话各写各的 worktree，互不越界。
    roots_resolver: Option<std::sync::Arc<dyn tools::SessionRootResolver>>,
    /// 沙箱临时目录（item229 D1 修复）： confined 子进程的 TMP/TEMP（Unix 加
    /// TMPDIR）与授权面用的小专用目录——替代整棵 `%TEMP%` 根的授权（受限令牌
    /// 授权经 SetNamedSecurityInfoW 写继承 ACE，代价 ∝ 授权子树规模且每 exec 重写
    /// 传播无 skip；`%TEMP%` 根在大临时树机器上是每 exec 秒级到分钟级的
    /// 楔死源）。缺省 = `%TEMP%/adk-sandbox-tmp`（小专用目录，随用随建）。
    sandbox_temp_dir: PathBuf,
    /// 完全访问档（full_access）执行面判定门（四档审批扩展，可选）：`Some` 时
    /// `exec_for` 逐调用现读会话审批策略（与包装层 `session_approval_policy`
    /// 同一单源函数），命中 `full_access` 走 [`Self::exec_unconfined`] 直执面；
    /// `None`（缺省）/策略非 full_access/会话 id 非法一律沙箱 `exec`——档位识别
    /// 失败方向恒为**收紧**（保留沙箱），绝不放大执行权限。
    full_access_gate: Option<std::sync::Arc<crate::ApprovalGateImpl>>,
}

impl SandboxShellExecutor {
    /// 缺省绑定宿主进程当前目录；服务端装配必须走 [`Self::with_workspace_root`]
    /// 显式绑定会话/项目工作区根。
    pub fn new() -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
        Self::with_workspace_root(cwd)
    }

    pub fn with_workspace_root(root: PathBuf) -> Self {
        Self {
            backend: super::SandboxExecutor::current(),
            workspace_root: root,
            extra_writable_roots: Vec::new(),
            read_only_roots: Vec::new(),
            roots_resolver: None,
            sandbox_temp_dir: default_sandbox_temp_dir(),
            full_access_gate: None,
        }
    }

    /// 注入会话工作区根解析器（item229 P1）：每调用按会话解析根集合（worktree
    /// 真根）；未解析回落固定根集合。服务端装配传 workspace glue 的 RootResolver
    /// 门面（tools::SessionRootResolver 实现）。
    pub fn with_root_resolver(
        mut self,
        resolver: std::sync::Arc<dyn tools::SessionRootResolver>,
    ) -> Self {
        self.roots_resolver = Some(resolver);
        self
    }

    /// 覆盖沙箱临时目录（item229 D1 修复面）： confined 子进程 TMP/TEMP（Unix
    /// 加 TMPDIR）与授权面用它（小专用目录——勿指向 `%TEMP%` 根等大树，见字段注）。
    pub fn with_sandbox_temp_dir(mut self, dir: PathBuf) -> Self {
        self.sandbox_temp_dir = dir;
        self
    }

    /// 注入完全访问档判定门（四档审批扩展）：服务端装配传审批门实现（同实例也
    /// 供 PolicyGate/裁决链），`exec_for` 据此按会话档位选执行形态。缺省 None =
    /// 恒沙箱（测试桩与无审批宿主形态）。
    pub fn with_full_access_gate(mut self, gate: std::sync::Arc<crate::ApprovalGateImpl>) -> Self {
        self.full_access_gate = Some(gate);
        self
    }

    /// 追加声明的可写根（在 workspace 根之外仍允许作为 cwd / 写授权目录）。
    pub fn with_writable_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.extra_writable_roots.extend(roots);
        self
    }

    /// 声明只读根：可作为 cwd 进入，但沙箱策略只授 `allow_read` 不授写。
    pub fn with_read_only_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.read_only_roots.extend(roots);
        self
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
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

    /// 带 cwd 的白名单直判：cwd 越界（非允许根内）一律 false（与执行层 exec 拒绝口径
    /// 完全一致，白名单直判链不为越界 cwd 直放 Allow）。cwd 为 None 时用默认工作区根。
    pub fn allows_direct_with_cwd(&self, cmd: &str, cwd: Option<&str>) -> bool {
        self.resolve_work_dir(cwd).is_ok() && self.allows_direct(cmd)
    }

    /// 会话感知 cwd 直判（item229 P1·五注入点之五 gate 桥承接）：`session_id`
    /// 在场且解析器命中时按会话 worktree 根集合校验 cwd（cwd=None 缺省落会话
    /// worktree 真根），未解析回落 [`Self::allows_direct_with_cwd`] 固定根语义。
    pub fn allows_direct_with_cwd_for(
        &self,
        cmd: &str,
        cwd: Option<&str>,
        session_id: Option<&str>,
    ) -> bool {
        let cwd_ok = match (self.roots_resolver.as_ref(), session_id) {
            (Some(resolver), Some(sid)) => resolver.roots_for(sid).and_then(|set| {
                self.canonical_roots(
                    &set.workspace,
                    &set.writable,
                    &set.read_only,
                    set.read_grant_roots.as_deref(),
                    set.anchor_table.as_deref(),
                )
                .ok()
                .and_then(|roots| resolve_in_roots(cwd, &roots).ok())
            }),
            _ => None,
        };
        match cwd_ok {
            Some(_) => self.allows_direct(cmd),
            // 未解析（无解析器/会话缺席/根不可用）回落固定根口径
            None => self.allows_direct_with_cwd(cmd, cwd),
        }
    }

    pub fn resolved_roots(&self) -> AppResult<ResolvedRoots> {
        self.canonical_roots(
            &self.workspace_root,
            &self.extra_writable_roots,
            &self.read_only_roots,
            None,
            None,
        )
    }

    /// 每调用根解析（item229 P1·五注入点之二）：`session_id` 在场且解析器命中 →
    /// 会话根集合（writable=会话 worktree，read_only=主仓+legacy）；否则固定根。
    pub fn resolved_roots_for(&self, session_id: Option<&str>) -> AppResult<ResolvedRoots> {
        if let (Some(resolver), Some(sid)) = (&self.roots_resolver, session_id)
            && let Some(set) = resolver.roots_for(sid)
        {
            // QA item 254 F-C：锚表 = 会话表 + 环境面 ambient 锚（沙箱临时目录/
            // 系统临时根→/tmp、用户主目录→/home——env 面（set/env）路径值虚拟化；
            // env 值保持真实（子进程执行依赖），出口改写仅模型可见文本）
            let mut anchors = set.anchor_table.clone().unwrap_or_default();
            anchors.extend(self.ambient_path_anchors());
            return self.canonical_roots(
                &set.workspace,
                &set.writable,
                &set.read_only,
                set.read_grant_roots.as_deref(),
                Some(&anchors),
            );
        }
        self.resolved_roots()
    }

    /// 环境面 ambient 锚（QA item 254 F-C）：机器级宿主路径 → 虚拟锚。
    fn ambient_path_anchors(&self) -> Vec<(PathBuf, String)> {
        let mut v = vec![
            (self.sandbox_temp_dir.clone(), "/tmp".to_string()),
            (std::env::temp_dir(), "/tmp".to_string()),
        ];
        #[cfg(target_os = "windows")]
        if let Ok(up) = std::env::var("USERPROFILE") {
            v.push((PathBuf::from(up), "/home".to_string()));
        }
        #[cfg(not(target_os = "windows"))]
        if let Ok(home) = std::env::var("HOME") {
            v.push((PathBuf::from(home), "/home".to_string()));
        }
        v
    }

    /// 根集合规范化（canonicalize + 可写去重 + 只读剔除可写内冗余）——固定根与
    /// 会话根两路共用同一判定链。
    fn canonical_roots(
        &self,
        workspace: &Path,
        extra_writable: &[PathBuf],
        read_only: &[PathBuf],
        read_grants: Option<&[PathBuf]>,
        anchors: Option<&[(PathBuf, String)]>,
    ) -> AppResult<ResolvedRoots> {
        let ws = workspace.canonicalize().map_err(|e| {
            AppError::Invalid(format!(
                "工作区根目录不存在或不可解析：{}（{e}）",
                workspace.display()
            ))
        })?;
        if !ws.is_dir() {
            return Err(AppError::Invalid(format!(
                "工作区根不是目录：{}",
                ws.display()
            )));
        }
        let mut writable = vec![ws.clone()];
        for extra in canonical_existing_dirs(extra_writable) {
            if !writable.contains(&extra) {
                writable.push(extra);
            }
        }
        let ro_cands = canonical_existing_dirs(read_only);
        let mut read_only = Vec::new();
        for ro in ro_cands {
            if !writable.iter().any(|w| ro.starts_with(w)) && !read_only.contains(&ro) {
                read_only.push(ro);
            }
        }
        let grant_cands = canonical_existing_dirs(read_grants.unwrap_or(&read_only));
        let mut read_grants = Vec::new();
        for rg in grant_cands {
            if !writable.iter().any(|w| rg.starts_with(w)) && !read_grants.contains(&rg) {
                read_grants.push(rg);
            }
        }
        Ok(ResolvedRoots {
            workspace: ws,
            writable,
            read_only,
            read_grants,
            // 锚表宿主根归一（剥 verbatim 前缀）——子进程回显恒 normalized 形态
            path_anchors: anchors
                .unwrap_or(&Vec::new())
                .iter()
                .map(|(root, anchor)| {
                    (
                        tools::path_anchor::strip_verbatim_prefix(root),
                        anchor.clone(),
                    )
                })
                .collect(),
        })
    }

    /// 解析并校验目标工作目录：`None`/空串落工作区根；相对路径相对工作区根解析；
    /// canonicalize 后必须位于允许可写根或只读根内，否则 `AppError::Invalid`。
    pub fn resolve_work_dir(&self, cwd: Option<&str>) -> AppResult<PathBuf> {
        let roots = self.resolved_roots()?;
        resolve_in_roots(cwd, &roots)
    }

    /// [`Self::resolve_work_dir`] 的会话感知形态（item229 P1）：解析器命中时按
    /// 会话根集合校验（cwd=None 缺省落会话 worktree 真根）。
    pub fn resolve_work_dir_for(
        &self,
        cwd: Option<&str>,
        session_id: Option<&str>,
    ) -> AppResult<PathBuf> {
        let roots = self.resolved_roots_for(session_id)?;
        resolve_in_roots(cwd, &roots)
    }

    /// 绑定根集合的策略白名单（仅授声明的可写根与只读根 + 系统临时目录，不再对任意
    /// cwd 子目录或根外目录下发 `allow_read_write`）。
    pub fn filesystem_policy(&self) -> AppResult<adk_sandbox::sandbox::SandboxPolicy> {
        let roots = self.resolved_roots()?;
        let sandbox_temp = ensure_sandbox_temp(&self.sandbox_temp_dir);
        Ok(build_fs_policy(&roots, &sandbox_temp).build())
    }

    /// 完全访问档（full_access）直执面（四档审批扩展，沙箱卸除）：不经沙箱
    /// enforcer，以服务进程常规权限 spawn 并**继承完整环境**。语义与安全理由见
    /// `wire::dto::APPROVAL_POLICY_VALUES` 档位表——保留的最小约束：
    /// ① cwd 仍必须解析在允许根集合内（与沙箱路径同一校验函数，越界执行前拒绝）；
    /// ② 输出上限 `PIPE_READ_CAP` 照旧；③ 超时收束照旧（timed_out 标记 + kill）。
    /// 不依赖沙箱后端可用性（enforcer 缺席宿主上本档是 shell 唯一可执行形态）。
    async fn exec_unconfined(
        &self,
        command: &str,
        cwd: Option<&str>,
        timeout: Duration,
        roots: &ResolvedRoots,
    ) -> AppResult<ShellOutput> {
        if command.trim().is_empty() {
            return Err(AppError::Invalid("shell 命令为空".into()));
        }
        // cwd 允许根校验恒在（档位只卸沙箱，不放开路径逃逸面）
        let work_dir = resolve_in_roots(cwd, roots)?;
        let child = spawn_unconfined(command, &work_dir).await?;
        wait_child_output_capped(child, timeout).await
    }
}

/// 完全访问档直执 spawn（平台分派）：Windows `cmd /D /C`（/D 忽略 AutoRun 注入面），
/// 其余 `sh -c`。环境继承父进程（完全访问语义——不施最小环境白名单）。
/// 敏感 env 键判定（QA item 254 F-B；M1 敏感词族同口径）：ADK 主密钥精确命中 +
/// password/token/secret/api_key/apikey/private_key/access_key/credential/
/// master_key 子串命中（大小写不敏感）。
pub(crate) fn is_sensitive_env_key(name: &str) -> bool {
    const FAMILY: &[&str] = &[
        "password",
        "passwd",
        "token",
        "secret",
        "api_key",
        "apikey",
        "private_key",
        "access_key",
        "credential",
        "master_key",
    ];
    let lower = name.to_lowercase();
    lower == "adk_master_key" || FAMILY.iter().any(|w| lower.contains(w))
}

/// full_access 直执面 env 清洗（F-B）：剥离子进程可见面内的敏感键（键删除，
/// 值零传递——值形态 M1 掩码不适用 env 面，删除即纵深防御零成本）。
pub(crate) fn scrub_sensitive_env(cmd: &mut tokio::process::Command) {
    for (key, _) in std::env::vars_os() {
        if is_sensitive_env_key(&key.to_string_lossy()) {
            cmd.env_remove(key);
        }
    }
}

async fn spawn_unconfined(command: &str, work_dir: &Path) -> AppResult<tokio::process::Child> {
    let mut cmd = tokio::process::Command::new(unconfined_shell_program()?);
    // 敏感 env 键剥离（QA item 254 F-B 纵深防御）：full_access 直执面继承服务
    // 进程环境——平台密钥不属于调用方可见面（档位语义=文件/网络全放行），ADK
    // 主密钥与敏感词族键一律剥离（capability/文档登记见 spawn 头注与档位描述）
    scrub_sensitive_env(&mut cmd);
    // Windows 命令经环境变量中继（与 confined 路径同技巧）：tokio 对含空格/引号的
    // 命令参数会整体加引号，`cmd /C` 的首尾引号剥离规则会撕裂内层重定向引号——
    // 命令走子进程 env、命令行只留 `%KEY%` 占位（无空格不加引号），由 cmd 展开
    #[cfg(target_os = "windows")]
    {
        const CMD_ENV_KEY: &str = "ADK_AGENT_UNCONFINED_CMD";
        cmd.env(CMD_ENV_KEY, command)
            .args(["/D", "/C", &format!("%{CMD_ENV_KEY}%")]);
    }
    #[cfg(not(target_os = "windows"))]
    {
        cmd.arg("-c").arg(command);
    }
    cmd.current_dir(work_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // 超时/-drop 双保险收束（直执无 Job Object/进程组收树——尽力而为语义，
        // 档位语义文档已声明）
        .kill_on_drop(true);
    cmd.spawn()
        .map_err(|e| util::AppError::Internal(format!("直执进程启动失败：{e}")))
}

/// 直执 shell 程序：Windows 取 System32 下 cmd.exe 绝对路径（免 PATH 劫持面），
/// 其余 `sh`（PATH 解析——完全访问档环境继承语义的一部分）。
fn unconfined_shell_program() -> AppResult<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let root = std::env::var_os("SystemRoot")
            .ok_or_else(|| util::AppError::Internal("SystemRoot 缺失，无法定位 cmd.exe".into()))?;
        let cmd = PathBuf::from(root).join("System32").join("cmd.exe");
        if !cmd.is_file() {
            return Err(util::AppError::Internal(format!(
                "cmd.exe 不存在：{}",
                cmd.display()
            )));
        }
        Ok(cmd)
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(PathBuf::from("sh"))
    }
}

/// 直执等待与收束：管道读侧上限截断（与沙箱路径同口径）、超时 timed_out 标记 +
/// 收树。P1 定点（评审③）：超时臂必须**先收树再 join 读侧**——原序先 join 后
/// kill，静默长命令输出未及 1MiB 上限时 `read_to_end` 等 EOF 而 kill 永不执行
/// → 无视 timeout 悬挂至子进程自然退出（回归测试红态锁定）。
async fn wait_child_output_capped(
    mut child: tokio::process::Child,
    timeout: Duration,
) -> AppResult<ShellOutput> {
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    drop(child.stdin.take());
    // tokio 管道为异步类型：独立任务并发收集（EOF=子进程退出 / 上限截断即返回）
    let out_t = tokio::spawn(read_capped_pipe(stdout));
    let err_t = tokio::spawn(read_capped_pipe(stderr));
    let outcome = tokio::time::timeout(timeout, child.wait()).await;
    // 超时（或 wait 自身失败、子进程态不明）→ 先收树关管道 EOF，读侧任务即刻
    // 收束，再 join——与 confined 面 timeout→terminate→join 正确序对齐
    if !matches!(outcome, Ok(Ok(_))) {
        close_unconfined_tree(&mut child).await;
    }
    let stdout = out_t.await.unwrap_or_default();
    let stderr = err_t.await.unwrap_or_default();
    match outcome {
        // ExitStatus code 缺席（信号终止等）按 -1 兜底，不误报成功
        Ok(Ok(status)) => Ok(ShellOutput {
            stdout,
            stderr,
            exit_code: status.code().unwrap_or(-1),
            timed_out: false,
        }),
        Ok(Err(e)) => Err(util::AppError::Internal(format!("直执进程等待失败：{e}"))),
        Err(_elapsed) => Ok(ShellOutput {
            stdout,
            stderr,
            exit_code: -1,
            timed_out: true,
        }),
    }
}

/// 直执面收树（超时收束原语）：Windows 无 Job Object，`cmd /D /C` 的命令孙进程
/// 持有管道写柄——单杀 cmd 不产生 EOF，必须 taskkill /T /F 收整棵树；其余平台
/// `sh -c` 单命令经 exec 优化使直子进程即整树，kill 直杀即 EOF。taskkill 失败
/// （pid 退出竞态等）回落 child.kill()，kill_on_drop 为最终兜底。
async fn close_unconfined_tree(child: &mut tokio::process::Child) {
    #[cfg(target_os = "windows")]
    {
        if let Some(pid) = child.id() {
            let _ = tokio::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .output()
                .await;
        }
    }
    let _ = child.kill().await;
}

/// 异步管道读侧上限收集（直执路径共用；与沙箱 windows_exec::read_capped 同语义）。
async fn read_capped_pipe<R>(pipe: Option<R>) -> String
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt as _;
    let Some(pipe) = pipe else {
        return String::new();
    };
    let mut buf = Vec::new();
    let _ = pipe.take(PIPE_READ_CAP).read_to_end(&mut buf).await;
    String::from_utf8_lossy(&buf).into_owned()
}

fn resolve_in_roots(cwd: Option<&str>, roots: &ResolvedRoots) -> AppResult<PathBuf> {
    let Some(raw) = cwd.filter(|s| !s.trim().is_empty()) else {
        return Ok(roots.workspace.clone());
    };
    let raw = raw.trim();
    let p = Path::new(raw);
    // 锚别名入口（item229 P2·路径虚拟化，item178 C3b 消）：`/workspace[/...]` →
    // 会话 worktree 真根（+ 相对余段）。confined/unconfined/gate 三面共用本校验
    // 链，别名一次实现三面同生效。展开后仍走既有 within-roots 校验（`..` 逃逸
    // 照拒）；`/workspace` 边界严格（`/workspacefoo` 非别名）。
    let candidate = if raw == tools::path_anchor::WORKSPACE_ANCHOR {
        roots.workspace.clone()
    } else if let Some(rest) =
        raw.strip_prefix(&format!("{}/", tools::path_anchor::WORKSPACE_ANCHOR))
    {
        roots.workspace.join(rest)
    } else if p.is_absolute() {
        p.to_path_buf()
    } else {
        // 相对 cwd 相对工作区根（而非宿主进程 cwd）解析
        roots.workspace.join(p)
    };
    // resolve_cwd 错误面处理（评审定点1 补面·比锚表改写更强）：候选为别名展开的
    // 宿主真值（verbatim join 消费 `..` 后可落**兄弟会话真路径**——在锚表外，
    // 改写恒 no-op，存在性/结构 oracle 面），payload 内候选整体替换为模型侧
    // 锚形态 raw（模型只见过锚，自回显零新增信息面）。
    let candidate_str = candidate.to_string_lossy().into_owned();
    let canon = match resolve_cwd(&candidate_str) {
        Ok(c) => c,
        Err(e) => {
            let payload = match &e {
                AppError::Invalid(m) | AppError::Internal(m) => m.clone(),
                other => other.to_string(),
            };
            let replaced = payload.replace(&candidate_str, raw);
            let replaced = tools::path_anchor::rewrite_host_paths(&replaced, &roots.path_anchors);
            return Err(AppError::Invalid(replaced));
        }
    };
    let in_writable = roots.writable.iter().any(|w| canon.starts_with(w));
    let in_read_only = roots.read_only.iter().any(|r| canon.starts_with(r));
    if !in_writable && !in_read_only {
        // 错误原文去宿主真值（item178 C3b；P2 评审定点1 修）：解析后路径按构造
        // 在锚表外（越界=锚表根外），「三值锚化」对其恒 no-op——**不放宿主形态**
        // （`/workspace/..` 探测与兄弟会话探测的 worktrees 真值泄露通道根除）；
        // raw 为模型侧输入（锚形态），工作区根重写为锚形态。
        let rewritten = format!(
            "cwd 越出允许的工作区根范围，拒绝执行：{}（解析后路径不在允许根内；工作区根 = {}）",
            tools::path_anchor::rewrite_host_paths(raw, &roots.path_anchors),
            tools::path_anchor::rewrite_host_paths(
                &roots.workspace.display().to_string(),
                &roots.path_anchors
            ),
        );
        return Err(AppError::Invalid(rewritten));
    }
    Ok(canon)
}

/// shell 输出/错误出口改写（item229 P2·路径虚拟化，item178 C3/C6 消）：宿主根
/// 真值（verbatim/反斜杠/正斜杠三形态）在返回调用方前改写为锚形态——回放
/// transcript meta 因此只落锚形态（持久化放大器 C6 消）。
fn sanitize_shell_output(out: ShellOutput, anchors: &[(PathBuf, String)]) -> ShellOutput {
    if anchors.is_empty() {
        return out;
    }
    ShellOutput {
        stdout: tools::path_anchor::rewrite_host_paths(&out.stdout, anchors),
        stderr: tools::path_anchor::rewrite_host_paths(&out.stderr, anchors),
        ..out
    }
}

/// 错误原文改写（仅裸载荷变体——Display 脱敏变体（Internal/Database 等）本就
/// 不透出细节，无需改写）。
fn sanitize_error(e: AppError, anchors: &[(PathBuf, String)]) -> AppError {
    if anchors.is_empty() {
        return e;
    }
    match e {
        AppError::Invalid(m) => {
            AppError::Invalid(tools::path_anchor::rewrite_host_paths(&m, anchors))
        }
        AppError::Validation(m) => {
            AppError::Validation(tools::path_anchor::rewrite_host_paths(&m, anchors))
        }
        AppError::Sandbox(m) => {
            AppError::Sandbox(tools::path_anchor::rewrite_host_paths(&m, anchors))
        }
        // 直执 spawn/wait 失败的 io 错误变体（评审 O-D）：payload 顺手改写
        // （io 文本一般无路径，残余极小；Display 面脱敏不与此冲突）
        AppError::Internal(m) => {
            AppError::Internal(tools::path_anchor::rewrite_host_paths(&m, anchors))
        }
        other => other,
    }
}

fn build_fs_policy(
    roots: &ResolvedRoots,
    sandbox_temp: &Path,
) -> adk_sandbox::sandbox::SandboxPolicyBuilder {
    let mut builder = adk_sandbox::sandbox::SandboxPolicyBuilder::new();
    for w in &roots.writable {
        builder = builder.allow_read_write(w);
    }
    // 只读授权面 = read_grants（消费子树收窄，item229 D1 修复）——**不授** read_only
    // 整集合：受限令牌授权经 SetNamedSecurityInfoW 写继承 ACE，每 exec 重写传播
    // 代价 ∝ 子树规模（Windows 无 identical-skip，实测 %TEMP% 根 32s/次），整仓
    // 授权会把每次 shell 执行拖进工具超时。cwd 校验仍按 read_only 全集合（可进
    // 可看目录列表；子树外文件读=受限令牌 access denied 快速失败，非楔死）。
    for r in &roots.read_grants {
        if !roots.writable.iter().any(|w| r.starts_with(w)) {
            builder = builder.allow_read(r);
        }
    }
    // 编译器临时文件走小专用沙箱临时目录（D1 修复：不授 `%TEMP%` 根——同机制
    // 下大树授权即楔死源）；子进程 TMP/TEMP/TMPDIR 由执行链覆写指向同一目录
    // （Unix 补 TMPDIR——见 temp_env_overrides）。
    let temp_canon =
        std::fs::canonicalize(sandbox_temp).unwrap_or_else(|_| sandbox_temp.to_path_buf());
    let temp_covered = roots.writable.iter().any(|w| temp_canon.starts_with(w));
    if !temp_covered {
        builder = builder.allow_read_write(&temp_canon);
    }
    builder
}

/// 沙箱临时目录缺省值（`%TEMP%/adk-sandbox-tmp` 小专用目录——随用随建）。
fn default_sandbox_temp_dir() -> PathBuf {
    std::env::temp_dir().join("adk-sandbox-tmp")
}

/// 确保沙箱临时目录在位（策略构建/执行前；失败仅回落原值——执行链逐调用报错）。
fn ensure_sandbox_temp(dir: &Path) -> PathBuf {
    let _ = std::fs::create_dir_all(dir);
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if canonical.is_dir() {
        canonical
    } else {
        dir.to_path_buf()
    }
}

/// confined 子进程 TMP/TEMP（Unix 加 TMPDIR）覆写（指向沙箱临时目录——与授权面
/// 同一小目录）。Unix 侧必须一并覆写 TMPDIR：mktemp/gcc/cargo 等工具优先读
/// TMPDIR 而非 TMP/TEMP，不覆写则继承宿主值（Linux 节点 env TMPDIR=
/// `<legacy>/.sandbox-tmp`，而 D1 收窄后授权面是其下小专用
/// `.sandbox-tmp/adk-sandbox-tmp`）→ 子进程按宿主 TMPDIR 写临时文件落在授权面
/// 外（沙箱内临时 root 丢弃/宿主不可见，受限挂载下即 access denied——D1 伴随
/// 回归，DF-3 同族）。Windows 侧临时目录键只认 TEMP/TMP（minimal_env 白名单
/// 同口径），不额外下发 TMPDIR。
fn temp_env_overrides(sandbox_temp: &Path) -> Vec<(String, String)> {
    let text = sandbox_temp.to_string_lossy().into_owned();
    #[cfg(target_os = "windows")]
    const KEYS: &[&str] = &["TEMP", "TMP"];
    #[cfg(not(target_os = "windows"))]
    const KEYS: &[&str] = &["TEMP", "TMP", "TMPDIR"];
    KEYS.iter()
        .map(|key| ((*key).to_string(), text.clone()))
        .collect()
}

/// Windows `label_low` 权限前置准备（盘根子目录路径敏感失败根因修复）。
///
/// `adk-sandbox` `WindowsEnforcer::grant_path` 对 `ReadWrite` 路径先写 DACL（`RESTRICTED`
/// ACE），随后调 `label_low`（`SetNamedSecurityInfoW(..., LABEL_SECURITY_INFORMATION)`）
/// 打 Low 完整性标签。修改强制完整性标签的访问检查需要目录上**显式 ACE 授出的
/// `WRITE_OWNER`**（对象属主只隐式获得 `READ_CONTROL | WRITE_DAC`，不含 `WRITE_OWNER`）：
/// - 用户目录树（`C:\\Users\\...`、`%TEMP%`）默认继承 `用户名:(OI)(CI)(F)` 显式 Full
///   Control（含 `WRITE_OWNER`）→ `label_low` 成功；
/// - 盘根直接子目录（`D:\\adk-gate-*` 等）只继承盘根默认 ACL（`Administrators F`（非提升令牌
///   中 Administrators 为 deny-only）、`Authenticated Users M`、`BUILTIN\\Users RX`）→
///   `WRITE_DAC` 靠属主隐式权成立（DACL 写入成功）但 `WRITE_OWNER` 缺失 → `label_low`
///   报 `SetNamedSecurityInfoW(label) failed (os error 5)`。
///
/// 修法：对可写工作区根用系统 `icacls` 给当前属主 SID 幂等补一条显式 Full Control ACE
/// （`Owner` 本就有隐式 `WRITE_DAC`，属主自行授予自己 Full Control 不构成任何提权；只加
/// 一条继承标志 ACE、不递归遍历子树，开销毫秒级，且每进程每规范根只做一次）。
/// best-effort：若极端宿主上 `icacls` 失败不提前短路，仍交由 `spawn_contained` 原样报完整内层错误。
#[cfg(target_os = "windows")]
mod windows_acl_prep {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::{Mutex, OnceLock};

    static PREPARED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    static PRINCIPAL_ARG: OnceLock<Option<String>> = OnceLock::new();

    fn system32_tool(exe: &str) -> PathBuf {
        if let Some(root) = std::env::var_os("SystemRoot") {
            let p = PathBuf::from(root).join("System32").join(exe);
            if p.is_file() {
                return p;
            }
        }
        PathBuf::from(exe)
    }

    /// icacls `/grant` 的授权对象参数：优先 `*SID`（免本地化名称查询），回落 `DOMAIN\\user`。
    fn principal_arg() -> Option<String> {
        PRINCIPAL_ARG
            .get_or_init(|| {
                if let Ok(out) = Command::new(system32_tool("whoami.exe"))
                    .args(["/user", "/fo", "csv", "/nh"])
                    .output()
                    && out.status.success()
                {
                    let text = String::from_utf8_lossy(&out.stdout).into_owned();
                    for tok in text.split('"') {
                        let sid = tok.trim();
                        if sid.starts_with("S-1-") && sid.len() > 10 {
                            return Some(format!("*{sid}:(OI)(CI)F"));
                        }
                    }
                }
                let name = std::env::var("USERNAME").ok()?;
                let full = match std::env::var("USERDOMAIN").ok() {
                    Some(dom) if !dom.is_empty() => format!("{dom}\\{name}"),
                    _ => name,
                };
                Some(format!("{full}:(OI)(CI)F"))
            })
            .clone()
    }

    /// 剥离 canonicalize 产生的 `\\?\\` 前缀（`icacls` 等 Win32 工具不接受扩展长度路径）。
    fn non_verbatim(p: &Path) -> PathBuf {
        let s = p.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            PathBuf::from(format!(r"\\{rest}"))
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            PathBuf::from(rest)
        } else {
            p.to_path_buf()
        }
    }

    pub(super) fn ensure_writable_roots_labelable(writable: &[PathBuf]) {
        let Some(arg) = principal_arg() else { return };
        for root in writable {
            let key = root.canonicalize().unwrap_or_else(|_| root.clone());
            {
                let guard = PREPARED
                    .get_or_init(|| Mutex::new(HashSet::new()))
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if guard.contains(&key) {
                    continue;
                }
            }
            // 不持锁跑子进程；并发重复幂等执行 icacls 无害，成功后入集去重
            let ok = Command::new(system32_tool("icacls.exe"))
                .arg(non_verbatim(&key))
                .arg("/grant")
                .arg(&arg)
                .arg("/Q")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if ok {
                PREPARED
                    .get_or_init(|| Mutex::new(HashSet::new()))
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(key);
            }
        }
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
    use adk_sandbox::sandbox::windows::WindowsEnforcer;
    use tools::builtin::ShellOutput;
    use util::{AppError, AppResult};

    use super::{PIPE_READ_CAP, ResolvedRoots, build_fs_policy, minimal_env, temp_env_overrides};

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
        work_dir: &Path,
        roots: &ResolvedRoots,
        sandbox_temp: &Path,
        sandbox_temp_raw: &Path,
        timeout: Duration,
    ) -> AppResult<ShellOutput> {
        let program = cmd_exe()?;
        // work_dir 已由 resolve_work_dir 校验在工作区允许根内（cwd=None 落工作区根，
        // 绝不回落系统临时目录）；文件系统策略只授绑定根集合（只读=消费子树授权
        // 面，item229 D1 修复），不再按任意 cwd 授权。
        // 网络 Open（restricted-token 无网络过滤器，restrictive 模式会被 Unenforceable
        // 拒绝）与 process_spawn（cmd /C 链式子进程）保持既有口径。
        const CMD_ENV_KEY: &str = "ADK_AGENT_SHELL_CMD";
        let mut builder = build_fs_policy(roots, sandbox_temp)
            .allow_network()
            .allow_process_spawn()
            .env(CMD_ENV_KEY, command);
        for (key, value) in minimal_env() {
            builder = builder.env(key, value);
        }
        // 子进程 TMP/TEMP 覆写（指向小专用沙箱临时目录——与授权面同目录，
        // 编译器临时文件落在已授权小树内，D1 修复面；原始形态免 verbatim 前缀）
        for (key, value) in temp_env_overrides(sandbox_temp_raw) {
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
            .spawn_contained(&policy, program.as_os_str(), &args, work_dir)
            .map_err(|e| AppError::Sandbox(format!("受限令牌进程启动失败：{e}")))?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        drop(child.stdin.take());

        let out_f = tokio::task::spawn_blocking(move || read_capped(stdout));
        let err_f = tokio::task::spawn_blocking(move || read_capped(stderr));

        let outcome = tokio::time::timeout(timeout, child.process.wait()).await;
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
    use adk_sandbox::{SandboxBackend, SandboxError};
    use tools::builtin::ShellOutput;
    use util::{AppError, AppResult};

    use super::{ResolvedRoots, build_fs_policy, minimal_env, temp_env_overrides};

    /// shell 单引号转义：cd 前缀是本层拼接的受控值，cwd 已经 canonicalize 但仍可能
    /// 含单引号字符——单引号内的闭合序列 `'` 转义为 `'\''`，阻断经 cwd 注入第二段命令。
    fn shell_quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
    }

    /// enforcer 包裹执行：`ProcessBackend::with_sandbox` + `Language::Command`（sh -c
    /// 形态），Seatbelt/bubblewrap 由 `get_enforcer()` 按 target 自动选型并 probe。
    pub(super) async fn exec_enforced(
        command: &str,
        work_dir: &Path,
        roots: &ResolvedRoots,
        sandbox_temp: &Path,
        sandbox_temp_raw: &Path,
        timeout: Duration,
    ) -> AppResult<ShellOutput> {
        let enforcer = adk_sandbox::get_enforcer()
            .map_err(|e| AppError::Sandbox(format!("沙箱 enforcer 不可用：{e}")))?;
        // 策略：绑定根集合读写/只读授权（只读=消费子树授权面，item229 D1 修复）+
        // 小专用沙箱临时目录 + spawn（sh -c fork 多命令）；网络默认 Denied。
        // ExecRequest 无 cwd 字段：恒经 `cd <work_dir> &&` 进入已校验工作目录
        // （cwd=None 亦 cd 到工作区根，绝不落宿主服务进程 cwd）。
        let mut env = minimal_env();
        for (key, value) in temp_env_overrides(sandbox_temp_raw) {
            env.insert(key, value);
        }
        let builder = build_fs_policy(roots, sandbox_temp).allow_process_spawn();
        let policy = builder.build();
        let code = format!("cd {} && {}", shell_quote(work_dir), command);
        let backend = ProcessBackend::with_sandbox(ProcessConfig::default(), enforcer, policy);
        let request = ExecRequest {
            language: Language::Command,
            code,
            stdin: None,
            timeout,
            memory_limit_mb: None,
            env,
        };
        match backend.execute(request).await {
            Ok(result) => Ok(ShellOutput {
                stdout: result.stdout,
                stderr: result.stderr,
                exit_code: result.exit_code,
                timed_out: false,
            }),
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
        let roots = self.resolved_roots()?;
        self.exec_in(command, cwd, timeout, &roots).await
    }

    /// 会话感知执行面（四档审批扩展 + item229 P1 worktree 基座）：判定门注入时
    /// 逐调用现读会话审批策略（与包装层/裁决链同一 `session_approval_policy`
    /// 单源，mid-run 改档下一调用即生效），命中 `full_access` 走
    /// [`Self::exec_unconfined`] 直执面；其余档与门/会话 id 缺席一律沙箱 `exec`
    /// （fail-safe 方向恒收紧）。根集合逐调用解析（worktree 基座·五注入点之二）
    /// ——解析器命中按会话 worktree 根集合（cwd=None 缺省落会话 worktree 真根），
    /// 未解析回落固定根集合。
    async fn exec_for(
        &self,
        session_id: Option<&str>,
        command: &str,
        cwd: Option<&str>,
        timeout: Duration,
    ) -> AppResult<ShellOutput> {
        let roots = self.resolved_roots_for(session_id)?;
        // 出口改写（item229 P2·路径虚拟化）：输出与错误原文的宿主真值在返回前
        // 改写为锚形态（直执/沙箱两面同出口）
        let result = if let (Some(gate), Some(sid)) = (&self.full_access_gate, session_id)
            && let Ok(session) = uuid::Uuid::parse_str(sid)
            // 逐调用现读（无缓存快照）——mid-run 变档语义的执行面支点
            && gate.session_approval_policy(session).await == "full_access"
        {
            self.exec_unconfined(command, cwd, timeout, &roots).await
        } else {
            self.exec_in(command, cwd, timeout, &roots).await
        };
        match result {
            Ok(out) => Ok(sanitize_shell_output(out, &roots.path_anchors)),
            Err(e) => Err(sanitize_error(e, &roots.path_anchors)),
        }
    }
}

impl SandboxShellExecutor {
    /// 执行主体（根集合由调用方解析传入——固定根与会话根两路共用同一执行链）。
    async fn exec_in(
        &self,
        command: &str,
        cwd: Option<&str>,
        timeout: Duration,
        roots: &ResolvedRoots,
    ) -> AppResult<ShellOutput> {
        if command.trim().is_empty() {
            return Err(AppError::Invalid("shell 命令为空".into()));
        }
        // 先校验 cwd 越界（越界恒在执行前以 InvalidInput/Invalid 拒绝，即便宿主沙箱
        // 不可用也不放行）；再查 enforcer 可用性——fail-closed 不降级无沙箱直执。
        let work_dir = resolve_in_roots(cwd, roots)?;
        if !self.backend.available() {
            return Err(AppError::Sandbox(format!(
                "沙箱后端不可用：{}",
                self.backend.backend_name()
            )));
        }
        // 沙箱临时目录就绪（D1 修复：小专用目录授权 + 子进程 TMP/TEMP 覆写）。
        // 授权面用 canonical 形态；env 覆写用原始形态（verbatim `\\?\` 前缀在
        // 环境变量里对部分子进程工具不友好）。
        let sandbox_temp = ensure_sandbox_temp(&self.sandbox_temp_dir);
        let sandbox_temp_raw = self.sandbox_temp_dir.clone();
        #[cfg(target_os = "windows")]
        {
            windows_acl_prep::ensure_writable_roots_labelable(&roots.writable);
            windows_exec::exec_confined(
                command,
                &work_dir,
                roots,
                &sandbox_temp,
                &sandbox_temp_raw,
                timeout,
            )
            .await
        }
        #[cfg(not(target_os = "windows"))]
        {
            unix_exec::exec_enforced(
                command,
                &work_dir,
                roots,
                &sandbox_temp,
                &sandbox_temp_raw,
                timeout,
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PIPE_READ_CAP, SandboxShellExecutor, minimal_env, resolve_cwd, temp_env_overrides,
    };
    use adk_sandbox::sandbox::AccessMode;
    use std::path::PathBuf;
    use std::time::Duration;
    use tools::builtin::ShellExecutor as _;
    use util::AppError;

    fn temp_root(tag: &str) -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap_or_else(|e| panic!("临时目录创建失败({tag}): {e}"));
        let canon = d
            .path()
            .canonicalize()
            .unwrap_or_else(|e| panic!("canonicalize 失败: {e}"));
        (d, canon)
    }

    fn make_exec(ws: &std::path::Path) -> SandboxShellExecutor {
        SandboxShellExecutor::with_workspace_root(ws.to_path_buf())
    }

    #[tokio::test]
    async fn exec_confined_preserves_quoted_interpreter_args() {
        let (_tmp, ws) = temp_root("quoted");
        let exec = make_exec(&ws);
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
        let (_tmp, ws) = temp_root("canon");
        let resolved = resolve_cwd(ws.to_string_lossy().as_ref())
            .unwrap_or_else(|e| panic!("存在的目录必须解析成功: {e}"));
        assert_eq!(resolved, ws);
    }

    #[test]
    fn minimal_env_is_platform_allowlist() {
        let env = minimal_env();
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
        let _ = PIPE_READ_CAP;
    }

    /// DF-3 同族回归锁：子进程临时目录环境变量必须全部指向已授权的小专用沙箱
    /// 临时目录——Unix 侧 TMPDIR 与 TEMP/TMP 同覆写（不覆写则继承宿主 TMPDIR，
    /// D1 窄化后节点 TMPDIR=<legacy>/.sandbox-tmp 落在授权面外，写入不落已授权
    /// 目录）；Windows 侧只认 TEMP/TMP（minimal_env 白名单同口径）。
    #[test]
    fn temp_env_overrides_points_temp_vars_at_sandbox_temp() {
        let probe = std::path::Path::new("/tmp/adk-sandbox-tmp-probe");
        let vars = temp_env_overrides(probe);
        let value_of = |key: &str| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        assert_eq!(value_of("TEMP"), Some("/tmp/adk-sandbox-tmp-probe"));
        assert_eq!(value_of("TMP"), Some("/tmp/adk-sandbox-tmp-probe"));
        #[cfg(not(target_os = "windows"))]
        assert_eq!(
            value_of("TMPDIR"),
            Some("/tmp/adk-sandbox-tmp-probe"),
            "Unix 子进程 TMPDIR 必须覆写指向已授权沙箱临时目录（禁止继承宿主 TMPDIR）"
        );
        #[cfg(target_os = "windows")]
        assert_eq!(
            value_of("TMPDIR"),
            None,
            "Windows 临时目录键只认 TEMP/TMP（minimal_env 白名单同口径）"
        );
    }

    #[test]
    fn empty_command_is_rejected() {
        let (_tmp, ws) = temp_root("empty-cmd");
        let ex = make_exec(&ws);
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

    /// ① `..` 逃逸、② 根外绝对路径、③ 根内子目录通过、④ 缺省 cwd = 工作区根、
    /// ⑤ 符号链接指根外拒绝、⑥ 白名单直判链 cwd 同步。
    #[tokio::test]
    async fn cwd_bounds_enforced_across_escape_subdir_default_symlink() {
        let (_ws_tmp, ws) = temp_root("ws");
        let (outside_tmp, outside_canon) = temp_root("outside");
        std::fs::create_dir_all(ws.join("sub/inner"))
            .unwrap_or_else(|e| panic!("建子目录失败: {e}"));
        let ex = make_exec(&ws);

        // ④ 缺省 cwd（None / 空白串）落 canonical 工作区根
        assert_eq!(
            ex.resolve_work_dir(None).unwrap_or_else(|e| panic!("{e}")),
            ws,
            "cwd=None 必须落工作区根而非临时目录/进程 cwd"
        );
        assert_eq!(
            ex.resolve_work_dir(Some("   "))
                .unwrap_or_else(|e| panic!("{e}")),
            ws
        );

        // ③ 根内子目录（相对 + 绝对）通过
        assert_eq!(
            ex.resolve_work_dir(Some("sub/inner"))
                .unwrap_or_else(|e| panic!("{e}")),
            ws.join("sub/inner")
        );
        assert_eq!(
            ex.resolve_work_dir(Some(ws.join("sub").to_string_lossy().as_ref()))
                .unwrap_or_else(|e| panic!("{e}")),
            ws.join("sub")
        );

        // ① `..` 逃逸拒绝（相对 .. 与夹带中段子目录再 .. 逃逸）
        for esc in ["..", "../outside", "sub/../../..", "sub/../../../etc"] {
            assert!(
                matches!(ex.resolve_work_dir(Some(esc)), Err(AppError::Invalid(_))),
                "`..` 逃逸必须 Invalid: {esc}"
            );
            // exec 在触碰 enforcer 前同样以 Invalid 拒绝（不依赖真沙箱探测即可锁）
            let err = ex
                .exec("echo should-not-run", Some(esc), Duration::from_secs(5))
                .await
                .err()
                .unwrap_or_else(|| panic!("越界 cwd exec 必须报错: {esc}"));
            assert!(
                matches!(err, AppError::Invalid(_)),
                "exec 越界须 Invalid: {err:?}"
            );
            assert!(
                !ex.allows_direct_with_cwd("git status", Some(esc)),
                "白名单直判链对越界 cwd 不得直放: {esc}"
            );
        }

        // ② 根外绝对路径拒绝
        let outside_s = outside_canon.to_string_lossy().into_owned();
        assert!(matches!(
            ex.resolve_work_dir(Some(&outside_s)),
            Err(AppError::Invalid(_))
        ));
        assert!(matches!(
            ex.exec("echo no", Some(&outside_s), Duration::from_secs(5))
                .await,
            Err(AppError::Invalid(_))
        ));

        // ⑤ symlink 指根外拒绝：canonicalize 后落在根外
        #[cfg(windows)]
        fn non_verbatim(p: &std::path::Path) -> String {
            let s = p.to_string_lossy();
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
        }
        let link_path = ws.join("escape_link");
        let created: bool = {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&outside_tmp, &link_path).is_ok()
            }
            #[cfg(windows)]
            {
                let mut ok =
                    std::os::windows::fs::symlink_dir(outside_tmp.path(), &link_path).is_ok();
                if !ok {
                    let st = std::process::Command::new("cmd")
                        .args(["/C", "mklink", "/J"])
                        .arg(non_verbatim(&link_path))
                        .arg(non_verbatim(outside_tmp.path()))
                        .output();
                    ok = st.map(|o| o.status.success()).unwrap_or(false);
                }
                ok
            }
            #[cfg(not(any(unix, windows)))]
            {
                false
            }
        };
        if created {
            assert!(
                matches!(
                    ex.resolve_work_dir(Some("escape_link")),
                    Err(AppError::Invalid(_))
                ),
                "指向根外的符号链接/junction 经 canonicalize 后必须拒绝"
            );
        } else {
            // 宿主无 symlink 权限且 junction 失败：条件跳过链接专项，改以同根下子目录
            // 链接对照锚验证链接解析函数不破坏正常子路径（并在任务回报说明）。
            assert!(
                link_path.symlink_metadata().is_err(),
                "未创建链接才允许跳过"
            );
            assert!(
                ex.resolve_work_dir(Some("sub")).is_ok(),
                "替代锚：根内子目录正常通过"
            );
        }

        // ⑤b 根内 symlink 指根内子目录 → 允许（若链接可创建）
        let inner_link = ws.join("sub_link");
        let inner_created = {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(ws.join("sub/inner"), &inner_link).is_ok()
            }
            #[cfg(windows)]
            {
                let mut ok =
                    std::os::windows::fs::symlink_dir(ws.join("sub/inner"), &inner_link).is_ok();
                if !ok {
                    let st = std::process::Command::new("cmd")
                        .args(["/C", "mklink", "/J"])
                        .arg(non_verbatim(&inner_link))
                        .arg(non_verbatim(&ws.join("sub/inner")))
                        .output();
                    ok = st.map(|o| o.status.success()).unwrap_or(false);
                }
                ok
            }
        };
        if inner_created {
            assert_eq!(
                ex.resolve_work_dir(Some("sub_link"))
                    .unwrap_or_else(|e| panic!("{e}")),
                ws.join("sub/inner")
                    .canonicalize()
                    .unwrap_or_else(|e| panic!("{e}"))
            );
        }
        drop(outside_tmp);
    }

    #[test]
    fn policy_grants_only_bound_roots_not_arbitrary_cwd_or_ro_writes() {
        let (_ws_tmp, ws) = temp_root("pol-ws");
        let (ro_tmp, ro_canon) = temp_root("pol-ro");
        let (extra_tmp, extra_canon) = temp_root("pol-extra");
        std::fs::create_dir_all(ws.join("deep/nested")).unwrap_or_else(|e| panic!("{e}"));
        let ex = make_exec(&ws)
            .with_read_only_roots(vec![ro_tmp.path().to_path_buf()])
            .with_writable_roots(vec![extra_tmp.path().to_path_buf()]);

        // 只读根内子目录可作为 cwd 进入
        let ro_sub = ro_canon.join("sub");
        std::fs::create_dir_all(&ro_sub).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            ex.resolve_work_dir(Some(&ro_sub.to_string_lossy()))
                .unwrap_or_else(|e| panic!("{e}")),
            ro_sub
        );

        let policy = ex
            .filesystem_policy()
            .unwrap_or_else(|e| panic!("policy: {e}"));
        let rw_paths: Vec<&PathBuf> = policy
            .allowed_paths
            .iter()
            .filter(|p| p.mode == AccessMode::ReadWrite)
            .map(|p| &p.path)
            .collect();
        assert!(rw_paths.iter().any(|p| **p == ws), "工作区根必须可写");
        assert!(
            rw_paths.iter().any(|p| **p == extra_canon),
            "声明额外可写根可写"
        );
        assert!(
            !rw_paths.iter().any(|p| p.starts_with(&ro_canon)),
            "只读根不得出现在可写授权中: {rw_paths:?}"
        );
        assert!(
            policy
                .allowed_paths
                .iter()
                .any(|p| p.mode == AccessMode::ReadOnly && p.path == ro_canon),
            "只读根必须获 ReadOnly 授权"
        );
        assert!(
            !rw_paths.iter().any(|p| p.starts_with(ws.join("deep"))),
            "不得对调用方 cwd 子目录单独下发整目录 allow_read_write: {rw_paths:?}"
        );
    }
}

#[cfg(test)]
mod env_scrub_tests {
    use super::is_sensitive_env_key;

    /// M1 敏感词族判定锁（QA item 254 F-B）：主密钥精确命中 + 词族子串命中
    /// （大小写不敏感）；非敏感键不误伤。
    #[test]
    fn sensitive_env_key_family() {
        for name in [
            "ADK_MASTER_KEY",
            "adk_master_key",
            "DB_PASSWORD",
            "my_passwd",
            "GITHUB_TOKEN",
            "client_secret",
            "OPENAI_API_KEY",
            "apikey_header",
            "RSA_PRIVATE_KEY",
            "AWS_ACCESS_KEY",
            "credentials_json",
            "signing_master_key",
        ] {
            assert!(is_sensitive_env_key(name), "应判敏感: {name}");
        }
        for name in [
            "PATH",
            "TEMP",
            "TMP",
            "USERPROFILE",
            "HOME",
            "COMSPEC",
            "P2_PROBE_CONTROL",
        ] {
            assert!(!is_sensitive_env_key(name), "不得误伤: {name}");
        }
    }
}
