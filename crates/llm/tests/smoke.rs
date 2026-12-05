//! 骨架冒烟：crate 可编译、adk 依赖可解析、Llm 是对象安全的。
use adk_core::Llm;

#[test]
fn adk_core_llm_trait_is_object_safe() {
    // 证据：D:\code\rust\adk-rust-mirror\adk-core\src\model.rs:16（Llm: Send + Sync）
    fn assert_object_safe(_: &dyn adk_core::Llm) {}
    struct Stub;
    #[async_trait::async_trait]
    impl adk_core::Llm for Stub {
        fn name(&self) -> &str {
            "stub"
        }
        async fn generate_content(
            &self,
            _req: adk_core::LlmRequest,
            _stream: bool,
        ) -> adk_core::Result<adk_core::LlmResponseStream> {
            Ok(Box::pin(futures::stream::empty()))
        }
    }
    assert_object_safe(&Stub);
    assert_eq!(Stub.name(), "stub");
}
