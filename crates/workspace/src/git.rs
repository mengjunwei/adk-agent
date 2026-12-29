//! git 命令卫生层 —— cortex `crates/worktree/src/git.rs`（直移 codex
//! `codex-rs/worktree/src/git.rs`）的本仓移植面（item229 P1 基座）。
//!
//! 移植适配差异（设计 ADR-09，其余逐行保留）：
//! ① 错误出口 `util::AppError`（本仓唯一错误出口纪律——替代 cortex 的 anyhow）；
//! ② 凭证类 env 清单按本仓部署形态重列（ADK_MASTER_KEY/DATABASE_URL/PGPASSWORD…，
//!    机制位保留：服务进程启动上下文里的凭证不泄漏给 git 子进程）；
//! ③ commit 身份 `user.name=adk-agent` / `user.email=adk-agent@local`（设计 D2）。
//!
//! 安全语义全量保留：命令清除继承的仓库选择器与 per-command Git 配置、
//! 从传入 cwd 选仓库、关钩子/文件监控/属性注入/LFS/filter 进程，
//! `GIT_TERMINAL_PROMPT=0` 保证永不交互挂死。

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;

use util::AppError;
use util::AppResult;

/// `-c safe.bareRepository=explicit`（防 bare 仓库混淆攻击；该防护自 git 2.35 起完整，
/// 故启动自检要求 git ≥ 2.35，见 [`ensure_git_available`]）。
pub const SAFE_BARE_REPOSITORY_CONFIG: &str = "safe.bareRepository=explicit";

/// 收尾 commit 身份（服务机常无全局 git 身份，缺它 commit 直接失败——必踩坑）。
/// 设计 D2 定案：`adk-agent`（机制对齐 cortex `cortex@local` 同款）。
const COMMIT_IDENTITY: &[&str] = &["user.name=adk-agent", "user.email=adk-agent@local"];

/// 部署进程环境里的凭证类变量不泄漏给 git 子进程（机制位对齐 codex
/// `scrub_non_inheritable_env_vars`：清单按本仓部署形态重列——主密钥/数据库 DSN/
/// redis 与对象存储凭证等；机制保留，后续新增敏感环境变量在此登记）。
const NON_INHERITABLE_ENV_VARS: &[&str] = &[
    "ADK_MASTER_KEY",
    "DATABASE_URL",
    "PGPASSWORD",
    "MYSQL_PWD",
    "REDIS_PASSWORD",
    "REDIS_URL",
    "SMTP_PASSWORD",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AZURE_CLIENT_SECRET",
];

/// 从 `git --version` 输出解析版本（fail-closed：解析不出 = 不可用）。
fn parse_version(stdout: &str) -> Option<(u32, u32)> {
    // 输出形如 "git version 2.39.2" / "git version 2.52.0.windows.1"
    let num = stdout.trim().strip_prefix("git version")?.trim();
    let mut parts = num.split(|c: char| !c.is_ascii_digit());
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// 启动自检（fail-closed，恒启用无开关——设计 §8.1）：git CLI 必须存在、可执行且 ≥ 2.35。
pub fn ensure_git_available() -> AppResult<()> {
    let output = Command::new("git")
        .arg("--version")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| {
            AppError::Internal(format!(
                "git 工作区层启动自检失败：执行 `git --version` 出错（git CLI 缺失或不可执行）：{e}\
                 ——git 是必备部署依赖（要求 ≥ 2.35），请安装 git 后重启服务"
            ))
        })?;
    if !output.status.success() {
        return Err(AppError::Internal(
            "git 工作区层启动自检失败：`git --version` 返回非零状态——\
             git 是必备部署依赖（要求 ≥ 2.35），请检查 git 安装后重启服务"
                .into(),
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    match parse_version(&stdout) {
        Some((major, minor)) if major > 2 || (major == 2 && minor >= 35) => Ok(()),
        Some((major, minor)) => Err(AppError::Internal(format!(
            "git 工作区层启动自检失败：git 版本 {major}.{minor} 低于 2.35\
             （safe.bareRepository 防护不完整），请升级 git 后重启服务"
        ))),
        None => Err(AppError::Internal(format!(
            "git 工作区层启动自检失败：无法解析 `git --version` 输出: {stdout:?}"
        ))),
    }
}

#[derive(Clone, Copy)]
pub(crate) enum GitOperation {
    Metadata,
    WorkingTree,
}

pub(crate) fn git_output(
    cwd: &Path,
    operation: GitOperation,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> AppResult<Output> {
    let mut command = base_git_command(cwd);
    if matches!(operation, GitOperation::WorkingTree) {
        command.envs(git_config_override_env(
            configured_filters(cwd)?.into_iter().flat_map(|filter| {
                [
                    (format!("filter.{filter}.process"), String::new()),
                    (format!("filter.{filter}.clean"), String::new()),
                    (format!("filter.{filter}.smudge"), String::new()),
                    (format!("filter.{filter}.required"), "false".to_owned()),
                ]
            }),
        ));
    }
    let output = command
        .args(args)
        .output()
        .map_err(|e| AppError::Internal(format!("failed to start git: {e}")))?;
    ensure_git_success(&output)?;
    Ok(output)
}

pub(crate) fn git_stdout<I, S>(cwd: &Path, args: I) -> AppResult<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = git_output(cwd, GitOperation::WorkingTree, args)?;
    let stdout = String::from_utf8(output.stdout)
        .map_err(|_| AppError::Internal("git output is not valid UTF-8".into()))?;
    Ok(stdout.trim().to_owned())
}

pub(crate) fn git_stdout_metadata<I, S>(cwd: &Path, args: I) -> AppResult<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = git_output(cwd, GitOperation::Metadata, args)?;
    let stdout = String::from_utf8(output.stdout)
        .map_err(|_| AppError::Internal("git output is not valid UTF-8".into()))?;
    Ok(stdout.trim().to_owned())
}

pub(crate) fn git_path_from_bytes(bytes: &[u8]) -> AppResult<PathBuf> {
    if bytes.is_empty() {
        return Err(AppError::Internal("git returned an empty path".into()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())))
    }
    #[cfg(not(unix))]
    {
        Ok(PathBuf::from(std::str::from_utf8(bytes).map_err(|_| {
            AppError::Internal("git path is not valid UTF-8".into())
        })?))
    }
}

fn git_config_override_env<I, K, V>(overrides: I) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Into<String>,
{
    // 与 codex codex-git-utils 等价：per-command 配置注入走 GIT_CONFIG_COUNT 系
    // 环境变量，避免与命令行 -c 的转义/长度限制纠缠。
    let overrides: Vec<(String, String)> = overrides
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    let mut env = vec![("GIT_CONFIG_COUNT".to_owned(), overrides.len().to_string())];
    for (index, (key, value)) in overrides.into_iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{index}"), key));
        env.push((format!("GIT_CONFIG_VALUE_{index}"), value));
    }
    env
}

fn base_git_command(cwd: &Path) -> Command {
    let mut command = Command::new("git");
    // Git wrappers 会把仓库本地状态传给子进程：从这里显式清除，仅以 cwd 选仓库。
    for name in [
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CEILING_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_OBJECT_DIRECTORY",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_GRAFT_FILE",
        "GIT_INDEX_FILE",
        "GIT_NO_REPLACE_OBJECTS",
        "GIT_REPLACE_REF_BASE",
        "GIT_PREFIX",
        "GIT_SHALLOW_FILE",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(name);
    }
    // 动态覆盖须先清基座：wrapper 可能注入了 GIT_CONFIG_COUNT/KEY_n/VALUE_n，
    // 显式置 COUNT=0 中和（stray 键在 COUNT=0 下被 git 忽略）；filter 注入
    // （见 git_output）再以 envs() 覆盖为真实值。
    command.env("GIT_CONFIG_COUNT", "0");
    let hooks_path = if cfg!(windows) { "NUL" } else { "/dev/null" };
    command
        .current_dir(cwd)
        .arg("-c")
        .arg(SAFE_BARE_REPOSITORY_CONFIG)
        .arg("-c")
        .arg(format!("core.hooksPath={hooks_path}"))
        .arg("-c")
        .arg("core.fsmonitor=")
        .arg("-c")
        .arg("attr.tree=")
        .arg("-c")
        .arg("core.attributesFile=")
        // commit 身份恒可用（服务机常无全局配置，缺它收尾 commit 必失败）——D2
        .arg("-c")
        .arg(COMMIT_IDENTITY[0])
        .arg("-c")
        .arg(COMMIT_IDENTITY[1])
        // 基线分支名跨 git 版本恒定（老版本默认 master）
        .arg("-c")
        .arg("init.defaultBranch=main")
        // 行尾不转换：跨平台/跨节点文件恒字节一致，防 checkout 静默改文件
        .arg("-c")
        .arg("core.autocrlf=false")
        // Windows 深路径（>260 字符）支持；Linux 无害
        .arg("-c")
        .arg("core.longpaths=true")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    scrub_non_inheritable_env_vars(&mut command);
    command
}

/// 服务进程启动上下文里的凭证类变量不传给 git 子进程（机制位对齐 codex
/// `scrub_non_inheritable_env_vars`；清单见 [`NON_INHERITABLE_ENV_VARS`]）。
fn scrub_non_inheritable_env_vars(command: &mut Command) {
    let configured_names = command
        .get_envs()
        .map(|(name, _)| name.to_os_string())
        .collect::<Vec<_>>();
    for name in NON_INHERITABLE_ENV_VARS {
        command.env_remove(name);
    }
    for name in std::env::vars_os()
        .map(|(name, _)| name)
        .chain(configured_names)
    {
        if name
            .to_str()
            .is_some_and(|n| NON_INHERITABLE_ENV_VARS.contains(&n))
        {
            command.env_remove(name);
        }
    }
}

fn configured_filters(cwd: &Path) -> AppResult<BTreeSet<String>> {
    let output = base_git_command(cwd)
        .args([
            "config",
            "--null",
            "--name-only",
            "--get-regexp",
            "^filter\\.",
        ])
        .output()
        .map_err(|e| {
            AppError::Internal(format!("failed to inspect Git filter configuration: {e}"))
        })?;

    if !output.status.success() {
        if output.status.code() == Some(1) {
            return Ok(BTreeSet::new());
        }
        ensure_git_success(&output)?;
    }

    let mut filters = BTreeSet::new();
    let names = String::from_utf8(output.stdout)
        .map_err(|_| AppError::Internal("Git filter names are not valid UTF-8".into()))?;
    for name in names.split('\0') {
        if let Some((driver, attribute)) = name
            .strip_prefix("filter.")
            .and_then(|name| name.rsplit_once('.'))
            && !driver.is_empty()
            && matches!(attribute, "clean" | "smudge" | "process" | "required")
        {
            filters.insert(driver.to_owned());
        }
    }
    Ok(filters)
}

pub(crate) fn ensure_git_success(output: &Output) -> AppResult<()> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(AppError::Internal(format!(
        "git command failed: {}",
        stderr.trim()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parse() {
        assert_eq!(parse_version("git version 2.52.0\n"), Some((2, 52)));
        assert_eq!(
            parse_version("git version 2.43.0.windows.1\n"),
            Some((2, 43))
        );
        assert_eq!(parse_version("git version 1.8.3\n"), Some((1, 8)));
        assert_eq!(parse_version("junk"), None);
    }

    #[test]
    fn git_config_override_env_format() {
        let env = git_config_override_env([("filter.x.clean", ""), ("filter.x.required", "false")]);
        assert_eq!(env[0], ("GIT_CONFIG_COUNT".to_owned(), "2".to_owned()));
        assert!(env.iter().any(|(k, _)| k == "GIT_CONFIG_KEY_0"));
        assert!(env.iter().any(|(k, _)| k == "GIT_CONFIG_KEY_1"));
        assert!(env.iter().any(|(_, v)| v.is_empty()));
        assert!(env.iter().any(|(_, v)| v == "false"));
    }

    #[test]
    fn credential_env_list_covers_adk_master_key() {
        // 本仓适配面锁：主密钥与数据库凭证必在清除清单（git 子进程零泄漏）
        for key in ["ADK_MASTER_KEY", "DATABASE_URL", "PGPASSWORD", "MYSQL_PWD"] {
            assert!(
                NON_INHERITABLE_ENV_VARS.contains(&key),
                "凭证清除清单缺 {key}"
            );
        }
    }
}
