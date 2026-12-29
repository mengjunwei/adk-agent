//! 会话级大工具结果落盘保真 + 统一包装层（对齐 cortex 83cce45/c44fe6c 原则）。
//!
//! - **落点**：`{workspace_root}/.tool-results/{session_id}/`——`workspace_root` 即运行时
//!   `data/workspace`（`ADK_DATA_DIR` 下，整体 gitignore，绝不落仓库源码树）；落在工作区
//!   根内部保证 `read_file`（工作区相对路径、拒绝绝对/..）与沙箱内 shell（授权根=工作区根）
//!   都能直接读回补读。按 session 隔离子目录，跨 run/轮保留（第 N 轮结果第 N+1 轮可读）。
//! - **阈值与上限**（与仓库现网断点/描述对齐）：
//!   - 行内截断阈值默认 `65_536` 字符（= server-core `OutputGovernor::new(64 * 1024)` 现网
//!     预算与 `read_file` 描述 "capped at ~64,000 characters" 同口径，不额外压缩模型上下文）。
//!   - 单文件保存上限默认 16 MiB（cortex `MAX_PERSIST_BYTES` 同值；shell 管道读上限本身
//!     1 MiB，16 MiB 覆盖大 MCP JSON/DOM 快照且防极端输出打满磁盘）。
//!   - 每会话目录保留上限 200 文件 / 64 MiB（cortex 同值，按 mtime 淘汰最旧；跳过在途
//!     `.adktmp` 临时文件，顺带清理 >10 分钟的崩溃孤儿临时文件）。
//! - **原子写与失败回退**：唯一随机后缀临时文件 + `MoveFileEx`/`rename` 原子替换；落盘
//!   失败、超保存上限、超目录保留淘汰失败一律静默回退纯截断（不改变工具主链正确性）。
//! - **回执**：超阈值且落盘成功 → 行内保留头部预览 + 指路提示，JSON 携带
//!   `truncated: true` / `saved_path`（工作区相对路径）/ `saved_bytes`（落盘字节数）。
//! - **统一包装面**：shell 在工具出口经 `ToolResultStore::govern_text`（截断前取全文）；
//!   MCP 等其余工具经 `ToolResultsToolset` 包装（跳过 `shell` 与已治理回执，幂等不二次截断）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use adk_core::{BatchGroup, ReadonlyContext, Tool, ToolContext, ToolEffect, Toolset};
use serde_json::{Value, json};

use crate::atomic_write::{atomic_write_async, is_tmp_file};
use crate::govern::OutputGovernor;

/// 默认行内截断阈值（字符）：64 KiB，与 server-core 工具 governor 预算一致。
pub const DEFAULT_MAX_INLINE_CHARS: usize = 64 * 1024;
/// 单文件保存上限：16 MiB。
pub const DEFAULT_MAX_SAVE_BYTES: usize = 16 * 1024 * 1024;
/// 会话目录文件数上限。
pub const DEFAULT_MAX_FILES: usize = 200;
/// 会话目录总字节上限：64 MiB。
pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
/// 截断尾标（与 OutputGovernor 同串）。
const TRUNCATED_SUFFIX: &str = "\n...[truncated]";

struct StoreInner {
    base_dir: PathBuf,
    workspace_root: PathBuf,
    governor: Arc<OutputGovernor>,
    /// 会话锚表提供器（item229 P2·路径虚拟化·评审 O-C 修）：Some 时大结果治理的
    /// 行内与落盘文本经该会话锚表出口改写（宿主真值→锚形态）——MCP 大结果面
    /// （不经 shell 执行器出口的唯一大结果通道）由此覆盖；shell 面执行器出口
    /// 已改写，二次改写幂等无害。
    anchor_tables: Option<crate::path_anchor::SessionAnchorTables>,
    max_inline_chars: usize,
    max_save_bytes: usize,
    max_files: usize,
    max_total_bytes: u64,
}

/// 会话级工具结果存储（Arc 内共享，Clone 廉价，可跨工具装配共享同一实例）。
#[derive(Clone)]
pub struct ToolResultStore {
    inner: Arc<StoreInner>,
}

/// 一次成功落盘的元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedToolResult {
    pub abs_path: PathBuf,
    /// 模型可见路径（工作区相对、统一 `/` 分隔——read_file / shell grep 直接可用）
    pub rel_path: String,
    /// 落盘文件实际字节数
    pub bytes: usize,
}

/// 文本治理结果（行内文本 + 截断/落盘回执指针）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GovernedText {
    pub text: String,
    pub truncated: bool,
    pub saved_path: Option<String>,
    pub saved_bytes: Option<usize>,
}

fn sanitize_part(raw: &str, max_len: usize) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(max_len)
        .collect();
    if s.is_empty() { "anon".into() } else { s }
}

fn rand_hex12() -> String {
    uuid::Uuid::now_v7()
        .simple()
        .to_string()
        .chars()
        .skip(16)
        .take(12)
        .collect()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let head: String = s.chars().take(max_chars).collect();
    format!("{head}{TRUNCATED_SUFFIX}")
}

/// 人类可读大小（对齐 cortex/CC "Result (12.3 KB)"）。
pub fn fmt_size(bytes: usize) -> String {
    let kb = 1024.0_f64;
    let mb = 1024.0_f64 * kb;
    let b = bytes as f64;
    if b >= mb {
        format!("{:.1} MB", b / mb)
    } else if b >= kb {
        format!("{:.1} KB", b / kb)
    } else {
        format!("{bytes} B")
    }
}

fn saved_hint(total_bytes: usize, kept_chars: usize, rel_path: &str, content: &str) -> String {
    let single_line = !content.contains('\n');
    let how = if single_line {
        format!(
            "The file is a single line: use `jq` on it or slice characters via python (`python -c \"print(open(r'{rel_path}', encoding='utf-8').read()[0:2000])\"`) — read_file on one long line hits its 64K cap."
        )
    } else {
        format!(
            "Use read_file(path=\"{rel_path}\", start_line=..., end_line=...) or shell grep/head to page through it."
        )
    };
    format!(
        "[Full result ({size}, {bytes} bytes) saved to `{rel_path}` (workspace-relative path inside the session workspace; {kept_chars} chars previewed inline). {how} Use that file directly — never retype its contents.]",
        size = fmt_size(total_bytes),
        bytes = total_bytes,
    )
}

impl ToolResultStore {
    /// 默认落点 `{workspace_root}/.tool-results`（workspace_root = `{data}/workspace`）。
    pub fn new(workspace_root: PathBuf, governor: Arc<OutputGovernor>) -> Self {
        let ws = workspace_root.canonicalize().unwrap_or(workspace_root);
        let base = ws.join(".tool-results");
        Self::new_at(base, ws, governor)
    }

    /// 指定落盘基目录与工作区根（自定义布局 / 测试失败回退面用）。
    pub fn new_at(
        base_dir: PathBuf,
        workspace_root: PathBuf,
        governor: Arc<OutputGovernor>,
    ) -> Self {
        Self {
            inner: Arc::new(StoreInner {
                base_dir,
                workspace_root,
                governor,
                anchor_tables: None,
                max_inline_chars: DEFAULT_MAX_INLINE_CHARS,
                max_save_bytes: DEFAULT_MAX_SAVE_BYTES,
                max_files: DEFAULT_MAX_FILES,
                max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            }),
        }
    }

    /// 覆盖治理上限（默认 64Ki 字符 / 16 MiB / 200 文件 / 64 MiB；测试用小值）。
    pub fn with_limits(
        self,
        max_inline_chars: usize,
        max_save_bytes: usize,
        max_files: usize,
        max_total_bytes: u64,
    ) -> Self {
        Self {
            inner: Arc::new(StoreInner {
                base_dir: self.inner.base_dir.clone(),
                workspace_root: self.inner.workspace_root.clone(),
                governor: self.inner.governor.clone(),
                anchor_tables: self.inner.anchor_tables.clone(),
                max_inline_chars: max_inline_chars.max(1),
                max_save_bytes,
                max_files: max_files.max(1),
                max_total_bytes,
            }),
        }
    }

    pub fn max_inline_chars(&self) -> usize {
        self.inner.max_inline_chars
    }

    pub fn base_dir(&self) -> &Path {
        &self.inner.base_dir
    }

    pub fn workspace_root(&self) -> &Path {
        &self.inner.workspace_root
    }

    /// 会话锚表提供器（item229 P2·评审 O-C 修）：Some 时大结果治理行内与落盘
    /// 文本按会话锚表出口改写（MCP 大结果面覆盖；宿主真值零出面）。仅 Arc 独占
    /// 时可设（构造后立即调用——共享前装配惯例）。
    pub fn with_anchor_tables(mut self, tables: crate::path_anchor::SessionAnchorTables) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.anchor_tables = Some(tables);
        }
        self
    }

    pub fn session_dir(&self, session_id: &str) -> PathBuf {
        self.inner.base_dir.join(sanitize_part(session_id, 64))
    }

    /// 工作区相对回执路径（item229 P2 定点3 落实设计 §五.3④ 原文：strip_prefix
    /// 失败 = skip——绝不回退宿主绝对形态；实参恒 base_dir 子孙，失败分支为
    /// 防御性不可达面）。
    fn relative_path(&self, abs: &Path) -> Option<String> {
        abs.strip_prefix(&self.inner.workspace_root)
            .ok()
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
    }

    /// 落盘完整文本（原子写 + 保留上限淘汰）；空内容 / 超单文件上限 / IO 失败返回 None。
    pub async fn save_text(
        &self,
        session_id: &str,
        stem: &str,
        ext: &str,
        content: &str,
    ) -> Option<SavedToolResult> {
        if content.is_empty() || content.len() > self.inner.max_save_bytes {
            tracing::warn!(
                bytes = content.len(),
                max = self.inner.max_save_bytes,
                "[tool-results] 结果为空或超单文件保存上限，回退纯截断"
            );
            return None;
        }
        let dir = self.session_dir(session_id);
        if let Err(e) = tokio::fs::create_dir_all(&dir).await {
            tracing::warn!(dir = %dir.display(), error = %e, "[tool-results] 建会话目录失败，回退纯截断");
            return None;
        }
        let ext_clean = match ext {
            "json" => "json",
            _ => "txt",
        };
        let filename = format!("{}-{}.{}", sanitize_part(stem, 48), rand_hex12(), ext_clean);
        let abs = dir.join(filename);
        if let Err(e) = atomic_write_async(&abs, content.as_bytes()).await {
            tracing::warn!(path = %abs.display(), error = %e, "[tool-results] 原子落盘失败，回退纯截断");
            return None;
        }
        enforce_retention(&dir, self.inner.max_files, self.inner.max_total_bytes);
        let rel_path = self.relative_path(&abs)?;
        Some(SavedToolResult {
            rel_path,
            abs_path: abs,
            bytes: content.len(),
        })
    }

    /// 大文本治理：≤ 阈值走 `governor`（压缩空行→脱敏，不截断）；> 阈值先落盘完整
    /// 脱敏文本，行内保留 `max_inline_chars` 头部预览并追加补读提示；保存失败回退纯截断。
    pub async fn govern_text(
        &self,
        session_id: &str,
        stem: &str,
        raw: &str,
        ext: &str,
    ) -> GovernedText {
        // 出口改写（item229 P2·评审 O-C 修）：MCP 大结果面（不经 shell 执行器
        // 出口的通道）行内与落盘文本按会话锚表改写——宿主真值零出面（C6 增量）
        let raw = match self
            .inner
            .anchor_tables
            .as_ref()
            .and_then(|f| f(session_id))
        {
            Some(table) => crate::path_anchor::rewrite_host_paths(raw, &table),
            None => raw.to_string(),
        };
        let cleaned = self.inner.governor.clean(&raw);
        if cleaned.chars().count() <= self.max_inline_chars() {
            return GovernedText {
                text: cleaned,
                truncated: false,
                saved_path: None,
                saved_bytes: None,
            };
        }
        match self.save_text(session_id, stem, ext, &cleaned).await {
            Some(saved) => {
                let preview = truncate_chars(&cleaned, self.max_inline_chars());
                let note = saved_hint(
                    saved.bytes,
                    preview.chars().count(),
                    &saved.rel_path,
                    &cleaned,
                );
                GovernedText {
                    text: format!("{preview}\n\n{note}"),
                    truncated: true,
                    saved_path: Some(saved.rel_path),
                    saved_bytes: Some(saved.bytes),
                }
            }
            None => GovernedText {
                text: truncate_chars(&cleaned, self.max_inline_chars()),
                truncated: true,
                saved_path: None,
                saved_bytes: None,
            },
        }
    }

    /// 通用 JSON 工具结果治理（MCP `{"output": ...}` / `{"text": [...]}` / 大字符串字段 /
    /// 大结构化 JSON）：先在原结构上截断超大字符串并回填顶层 `truncated`/`saved_path`/
    /// `saved_bytes`，仍超预算（结构化巨对象等）则整包 JSON 落盘并返回统一回执对象。
    pub async fn govern_value(&self, session_id: &str, tool_name: &str, value: Value) -> Value {
        if tool_name == "shell" || value.get("truncated").is_some() {
            // shell 已由 ToolResultStore 治理并带原始终态/退出码；幂等跳过防二次截断
            return value;
        }
        match value {
            Value::String(s) => {
                if s.chars().count() <= self.max_inline_chars() {
                    return Value::String(s);
                }
                let g = self.govern_text(session_id, tool_name, &s, "txt").await;
                match (g.saved_path, g.saved_bytes) {
                    (Some(p), Some(b)) => json!({
                        "truncated": g.truncated,
                        "saved_path": p,
                        "saved_bytes": b,
                        "text": g.text,
                    }),
                    _ => Value::String(g.text),
                }
            }
            Value::Object(mut map) => {
                const KEYS: &[&str] = &[
                    "output", "text", "content", "stdout", "stderr", "result", "error",
                ];
                let mut primary: Option<(String, usize)> = None;
                let mut any_truncated = false;
                for k in KEYS {
                    if let Some(Value::String(s)) = map.get(*k)
                        && s.chars().count() > self.max_inline_chars()
                    {
                        let g = self
                            .govern_text(session_id, &format!("{tool_name}-{k}"), s, "txt")
                            .await;
                        if g.truncated {
                            any_truncated = true;
                        }
                        if primary.is_none()
                            && let (Some(p), Some(b)) = (&g.saved_path, g.saved_bytes)
                        {
                            primary = Some((p.clone(), b));
                        }
                        map.insert((*k).to_string(), Value::String(g.text));
                    }
                }
                // MCP text 数组形态：多段 text 拼接后超预算 → 拼接全文落盘、行内留预览
                if let Some(Value::Array(parts)) = map.get("text")
                    && parts.iter().all(|p| p.is_string())
                {
                    let joined = parts
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n");
                    if joined.chars().count() > self.max_inline_chars() {
                        let g = self
                            .govern_text(session_id, &format!("{tool_name}-text"), &joined, "txt")
                            .await;
                        if g.truncated {
                            any_truncated = true;
                        }
                        if primary.is_none()
                            && let (Some(p), Some(b)) = (&g.saved_path, g.saved_bytes)
                        {
                            primary = Some((p.clone(), b));
                        }
                        map.insert("text".into(), json!([g.text]));
                    }
                }
                // 若结构化 `output`（非字符串）或叠加后整包序列化仍超预算 → 整包 JSON 落盘保真
                let serialized = serde_json::to_string(&map).unwrap_or_default();
                if !any_truncated && serialized.chars().count() > self.max_inline_chars() {
                    return self
                        .persist_whole_json(session_id, tool_name, &serialized)
                        .await;
                }
                if any_truncated {
                    map.insert("truncated".into(), json!(true));
                }
                if let Some((p, b)) = primary {
                    map.insert("saved_path".into(), json!(p));
                    map.insert("saved_bytes".into(), json!(b));
                }
                Value::Object(map)
            }
            other => {
                let serialized = serde_json::to_string(&other).unwrap_or_default();
                if serialized.chars().count() <= self.max_inline_chars() {
                    other
                } else {
                    self.persist_whole_json(session_id, tool_name, &serialized)
                        .await
                }
            }
        }
    }

    async fn persist_whole_json(
        &self,
        session_id: &str,
        tool_name: &str,
        compact_json: &str,
    ) -> Value {
        let pretty = serde_json::to_string_pretty(
            &serde_json::from_str::<Value>(compact_json)
                .unwrap_or(Value::String(compact_json.to_string())),
        )
        .unwrap_or_else(|_| compact_json.to_string());
        let redacted = self.inner.governor.redact_only(&pretty);
        if let Some(saved) = self
            .save_text(session_id, &format!("{tool_name}-json"), "json", &redacted)
            .await
        {
            let preview = truncate_chars(&redacted, self.max_inline_chars());
            let note = saved_hint(
                saved.bytes,
                preview.chars().count(),
                &saved.rel_path,
                &redacted,
            );
            return json!({
                "truncated": true,
                "saved_path": saved.rel_path,
                "saved_bytes": saved.bytes,
                "preview": format!("{preview}\n\n{note}"),
            });
        }
        // 失败回退纯截断
        Value::String(truncate_chars(
            &self.inner.governor.redact_only(compact_json),
            self.max_inline_chars(),
        ))
    }
}

/// 保留上限：按 mtime 升序淘汰最旧结果文件直到 数量 ≤ max_files 且 字节 ≤ max_total_bytes；
/// 跳过 `.adktmp` 在途临时文件（误删会让并发写者 rename 目标丢失），另清理 >10 分钟的
/// 孤儿临时文件（进程崩溃残留）。best-effort，删除失败忽略。
fn enforce_retention(dir: &Path, max_files: usize, max_total_bytes: u64) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut entries: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if is_tmp_file(&path) {
            if now.duration_since(mtime).unwrap_or(Duration::ZERO) > Duration::from_secs(600) {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        entries.push((path, mtime, meta.len()));
    }
    let mut count = entries.len();
    let mut bytes: u64 = entries.iter().map(|e| e.2).sum();
    if count <= max_files && bytes <= max_total_bytes {
        return;
    }
    entries.sort_by_key(|e| e.1);
    for (path, _, size) in entries {
        if count <= max_files && bytes <= max_total_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            count -= 1;
            bytes = bytes.saturating_sub(size);
        }
    }
}

/// 统一包装层 Toolset：把内层每个工具包成 [`ToolResultsTool`]（shell 跳过包装内二次
/// 处理——其全文落盘已在工具出口用同一 `ToolResultStore` 完成）。
pub struct ToolResultsToolset {
    inner: Arc<dyn Toolset>,
    store: ToolResultStore,
}

impl ToolResultsToolset {
    pub fn new(inner: Arc<dyn Toolset>, store: ToolResultStore) -> Self {
        Self { inner, store }
    }
}

#[async_trait::async_trait]
impl Toolset for ToolResultsToolset {
    fn name(&self) -> &str {
        self.inner.name()
    }

    async fn tools(&self, ctx: Arc<dyn ReadonlyContext>) -> adk_core::Result<Vec<Arc<dyn Tool>>> {
        let tools = self.inner.tools(ctx).await?;
        Ok(tools
            .into_iter()
            .map(|t| {
                Arc::new(ToolResultsTool {
                    inner: t,
                    store: self.store.clone(),
                }) as Arc<dyn Tool>
            })
            .collect())
    }
}

pub struct ToolResultsTool {
    inner: Arc<dyn Tool>,
    store: ToolResultStore,
}

#[async_trait::async_trait]
impl Tool for ToolResultsTool {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn description(&self) -> &str {
        self.inner.description()
    }
    fn declaration(&self) -> Value {
        self.inner.declaration()
    }
    fn enhanced_description(&self) -> String {
        self.inner.enhanced_description()
    }
    fn is_long_running(&self) -> bool {
        self.inner.is_long_running()
    }
    fn is_builtin(&self) -> bool {
        self.inner.is_builtin()
    }
    fn parameters_schema(&self) -> Option<Value> {
        self.inner.parameters_schema()
    }
    fn response_schema(&self) -> Option<Value> {
        self.inner.response_schema()
    }
    fn annotations(&self) -> Option<&Value> {
        self.inner.annotations()
    }
    fn origin(&self) -> &str {
        self.inner.origin()
    }
    fn required_scopes(&self) -> &[&str] {
        self.inner.required_scopes()
    }
    fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }
    fn effect(&self) -> ToolEffect {
        self.inner.effect()
    }
    fn timeout_override(&self) -> Option<Option<Duration>> {
        self.inner.timeout_override()
    }
    fn is_concurrency_safe(&self) -> bool {
        self.inner.is_concurrency_safe()
    }
    fn batch_group(&self) -> Option<BatchGroup> {
        self.inner.batch_group()
    }
    fn is_agent_delegation(&self) -> bool {
        self.inner.is_agent_delegation()
    }
    fn egress(&self, args: &Value) -> adk_core::egress::ToolEgress {
        self.inner.egress(args)
    }
    fn approval_evidence(&self, args: &Value) -> Vec<adk_core::Evidence> {
        self.inner.approval_evidence(args)
    }

    async fn execute(&self, ctx: Arc<dyn ToolContext>, args: Value) -> adk_core::Result<Value> {
        let out = self.inner.execute(ctx.clone(), args).await?;
        if self.inner.name() == "shell" || out.get("truncated").is_some() {
            return Ok(out);
        }
        let session_id = ctx.session_id().to_string();
        Ok(self
            .store
            .govern_value(&session_id, self.inner.name(), out)
            .await)
    }
}
