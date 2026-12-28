//! 视觉治理装配（item 186 期C1，feature `vision`）：adk-vision
//! `ImagePrivacyGuardrail` 出站审计接入——每个出站模型请求的图像 part 过
//! EgressGate（六步 gate：destination→minimise→redact→decide→record→release 的
//! 框架化实现），默认规则 **allow 只记审计**（与镜像默认一致——「先只记审计不
//! 拦截」的 C1 定稿），`vision.egress.*` 审计行落 audit_logs 表（AuditTrail 挂点）。
//!
//! 接口反转（agent::vision::VisionGuardFactory）：agent 层只认框架
//! BeforeModelCallback，本模块是 L3 的具体构造——按 (model_key, destination_host)
//! 缓存 guardrail 实例（跨 run 的已放行 digest release 状态由同一 EgressGate
//! 内存记录承载；节点重启状态归零——release 锚同时落在请求 annotations
//! adkVision.release，跨节点语义为「重启后同图重审计一次」，登记 deviations）。
//!
//! 零本地推理（owner 2026-12-28）：本模块只做出站门与审计，不做任何本地感知
//! 推理；C2 的描述后端走远程视觉模型（cloud 面）；onnx/ocr/sam 永不引入。
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use agent::VisionGuardFactory;

/// 出站防线工厂（L3 实现）：`[vision].enabled` 且 feature `vision` 在场时由
/// native_setup 注入 `ResolverModelProvider.vision_guard`。
pub struct VisionGuardRailFactory {
    /// 出站门（EgressGate：policy + config + recorder——跨 guardrail 实例共享，
    /// 已放行 digest 状态承载于此）。
    gate: Arc<adk_vision::EgressGate>,
    /// 审计挂点（AgentDeps.audit 同一 AuditTrail——`vision.egress.*` 行落
    /// audit_logs 表；None = 审计旁路，gate 仍生效但无落库）。
    audit: Option<adk_core::audit_log::AuditTrail>,
    /// (model_key, host) → guardrail 缓存（构造含锁与内存 recorder 绑定，跨 run
    /// 复用一份；锁内纯内存操作）。
    cache: Mutex<HashMap<(String, String), Arc<adk_vision::ImagePrivacyGuardrail>>>,
}

impl VisionGuardRailFactory {
    /// 默认 allow 规则装配（C1 定稿：先只记审计不拦截——`allow_private_networks`
    /// 与镜像默认一致；收紧到 deny/ask/redact 规则由后续配置面演进，登记远景）。
    pub fn new(audit: Option<adk_core::audit_log::AuditTrail>) -> Self {
        let gate = Arc::new(adk_vision::EgressGate::new(
            adk_core::egress::EgressPolicy::allow_private_networks(),
            adk_vision::EgressConfig::default(),
            Arc::new(adk_vision::InMemoryEgressRecorder::new()),
        ));
        Self {
            gate,
            audit,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// (model, host) → guardrail（缓存命中复用；新键构造 `ImagePrivacyGuardrail`
    /// ——destination=Remote{host}，data_class=model_context）。
    fn guardrail_for(&self, model_key: &str, host: &str) -> Arc<adk_vision::ImagePrivacyGuardrail> {
        let key = (model_key.to_string(), host.to_string());
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(g) = cache.get(&key) {
            return Arc::clone(g);
        }
        let mut guardrail =
            adk_vision::ImagePrivacyGuardrail::new(Arc::clone(&self.gate), model_key, [host]);
        if let Some(trail) = &self.audit {
            guardrail = guardrail.with_audit(trail.clone());
        }
        let arc = Arc::new(guardrail);
        cache.insert(key, Arc::clone(&arc));
        arc
    }
}

impl VisionGuardFactory for VisionGuardRailFactory {
    fn build_guard(
        &self,
        model_key: &str,
        destination_host: &str,
    ) -> Option<adk_core::callbacks::BeforeModelCallback> {
        Some(
            self.guardrail_for(model_key, destination_host)
                .before_model_callback(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 同 (model, host) 复用同一 guardrail 实例（release 状态连续性）；异键隔离。
    #[test]
    fn guardrail_cache_is_keyed_by_model_and_host() {
        let factory = VisionGuardRailFactory::new(None);
        let a = factory.guardrail_for("glm-5.3-flash", "open.bigmodel.cn");
        let b = factory.guardrail_for("glm-5.3-flash", "open.bigmodel.cn");
        let c = factory.guardrail_for("glm-5.3-flash", "api.other.cn");
        assert!(Arc::ptr_eq(&a, &b), "同键复用");
        assert!(!Arc::ptr_eq(&a, &c), "异键隔离");
        // build_guard 产出非 None callback（框架类型面）
        let cb =
            agent::VisionGuardFactory::build_guard(&factory, "glm-5.3-flash", "open.bigmodel.cn");
        assert!(cb.is_some(), "出站防线 callback 应构造成功");
    }
}
