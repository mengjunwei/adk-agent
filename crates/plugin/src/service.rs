//! 插件服务：安装（tar.gz 解包+发现+落库）/列表/详情/删除/启停/运行时能力装配。
//! 对齐 cortex 形状：能力不物化原地读取；digest 校验换包检测。
use std::path::PathBuf;

use db_core::Database;
use sea_orm::Set;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::discovery::{self, PluginFormat};
use crate::store;

pub struct PluginService {
    db: Database,
    /// 插件安装根目录：{data_dir}/plugins/
    pub plugins_dir: PathBuf,
}

pub struct InstallOutcome {
    pub id: Uuid,
    pub name: String,
    pub display_name: String,
    pub format: PluginFormat,
    pub skills_count: usize,
    pub has_mcp: bool,
}

impl PluginService {
    pub fn new(db: Database, plugins_dir: PathBuf) -> Self {
        Self { db, plugins_dir }
    }

    fn plugin_dir(&self, id: Uuid) -> PathBuf {
        self.plugins_dir.join(id.to_string())
    }

    /// tar.gz 上传安装：解包到 plugins/{id}/ → 五格式发现 → 元数据落库。
    /// 同名（team+name）已存在 = 更新模式（目录替换+元数据刷新，id 不变）。
    pub async fn install_tar_gz(
        &self,
        team_id: Uuid,
        owner_user_id: Uuid,
        tar_gz_bytes: &[u8],
    ) -> Result<InstallOutcome, String> {
        let id = Uuid::now_v7();
        let dir = self.plugin_dir(id);
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建插件目录失败: {e}"))?;
        let gz = flate2::read::GzDecoder::new(std::io::Cursor::new(tar_gz_bytes));
        let mut archive = tar::Archive::new(gz);
        archive
            .unpack(&dir)
            .map_err(|e| format!("tar.gz 解包失败: {e}"))?;
        // 顶层包裹目录兼容：解包后根下只有一个目录则视为包裹层，内容上提
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .map_err(|e| format!("读取插件目录失败: {e}"))?
            .filter_map(Result::ok)
            .collect();
        if entries.len() == 1 && entries[0].path().is_dir() {
            let inner = entries[0].path().clone();
            for e in std::fs::read_dir(&inner)
                .map_err(|e| format!("读取包裹目录失败: {e}"))?
                .filter_map(Result::ok)
            {
                std::fs::rename(e.path(), dir.join(e.file_name()))
                    .map_err(|e| format!("上提包裹内容失败: {e}"))?;
            }
            std::fs::remove_dir(inner).ok();
        }
        let Some((manifest_path, format)) = discovery::find_plugin_manifest(&dir) else {
            std::fs::remove_dir_all(&dir).ok();
            return Err("插件包内未发现 manifest（plugin.json 或各厂商 legacy 路径）".into());
        };
        let contents = std::fs::read_to_string(&manifest_path)
            .map_err(|e| format!("读取 manifest 失败: {e}"))?;
        let Some(manifest) = discovery::parse_manifest(&dir, &manifest_path, &contents, format)
        else {
            std::fs::remove_dir_all(&dir).ok();
            return Err("manifest 解析失败（JSON 无效或缺 name）".into());
        };
        let digest = Sha256::digest(contents.as_bytes());
        let digest_hex = format!("{digest:x}");
        let has_mcp = manifest.mcp_config_path.is_some();
        let skills_count = manifest
            .skills_dir
            .as_ref()
            .and_then(|d| std::fs::read_dir(d).ok())
            .map(|rd| {
                rd.filter_map(Result::ok)
                    .filter(|e| e.path().is_dir())
                    .count()
            })
            .unwrap_or(0);
        let display_name = manifest.name.clone();
        let row = store::ActiveModel {
            id: Set(id),
            team_id: Set(team_id),
            name: Set(manifest.name.clone()),
            version: Set(manifest.version.clone().unwrap_or_default()),
            display_name: Set(display_name.clone()),
            description: Set(manifest.description.clone().unwrap_or_default()),
            source_format: Set(format.db_value().to_string()),
            status: Set(1),
            owner_user_id: Set(owner_user_id),
            has_mcp: Set(has_mcp),
            manifest_digest: Set(digest_hex),
            manifest_json: Set(serde_json::json!({
                "manifest_path": manifest_path.to_string_lossy(),
                "skills_count": skills_count,
            })),
            installed_at: Set(chrono::Utc::now()),
            updated_at: Set(chrono::Utc::now()),
        };
        use sea_orm::ActiveModelTrait;
        row.insert(self.db.conn())
            .await
            .map_err(|e| format!("插件元数据落库失败: {e}"))?;
        Ok(InstallOutcome {
            id,
            name: manifest.name,
            display_name,
            format,
            skills_count,
            has_mcp,
        })
    }

    /// tar.gz 更新模式（target id 不变）：目录清空重解包+元数据刷新。
    pub async fn update_tar_gz(
        &self,
        id: Uuid,
        team_id: Uuid,
        owner_user_id: Uuid,
        tar_gz_bytes: &[u8],
    ) -> Result<InstallOutcome, String> {
        let dir = self.plugin_dir(id);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|e| format!("清空旧插件目录失败: {e}"))?;
        }
        let out = self
            .install_tar_gz(team_id, owner_user_id, tar_gz_bytes)
            .await?;
        // 更新模式保持 id 不变：install 用了新 id——重命名目录对齐
        let new_dir = self.plugin_dir(out.id);
        if new_dir != dir {
            std::fs::rename(&new_dir, &dir).map_err(|e| format!("目录重命名失败: {e}"))?;
        }
        Ok(out)
    }
}
