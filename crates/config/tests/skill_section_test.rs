//! SkillSection 装配参数测试：默认档（kill switch 默认关）/ TOML 覆盖生效
//! （figment 分层回归）/ validate 上限校验（subagent_section_test 同风格，
//! tag 防并发互踩）。
use config::AppConfig;

/// 内联 TOML 写临时文件后走 `load` 分层装载。
fn load_str(tag: &str, toml_text: &str) -> AppConfig {
    let path = std::env::temp_dir().join(format!("cfg-skill-test-{tag}.toml"));
    if let Err(e) = std::fs::write(&path, toml_text) {
        panic!("写临时配置失败：{e}");
    }
    match config::load(path.to_str()) {
        Ok(cfg) => cfg,
        Err(e) => panic!("装载临时配置失败：{e}"),
    }
}

/// 用例 1：未声明 [skill] 段 → 全默认（kill switch 默认关；物化目录 None →
/// 装配期按 {data}/skills 解析；上限档为管理面防配置死路的默认治理值）。
#[test]
fn skill_section_defaults() {
    let cfg = load_str("defaults", "");
    let s = &cfg.skill;
    assert!(
        !s.enabled,
        "未声明段时 enabled 必须为 false（kill switch 默认关）"
    );
    assert!(
        s.materialize_dir.is_none(),
        "物化目录默认 None（装配期解析为 data/skills）"
    );
    assert_eq!(
        s.max_content_bytes, 262_144,
        "单 skill 内容上限默认 256 KiB"
    );
    assert_eq!(s.max_per_tenant, 200, "每租户 skill 数默认 200");
    assert_eq!(
        s.max_active_skills, 8,
        "同时激活 skill 数默认 8（透传 SkillToolsetConfig）"
    );
    assert_eq!(
        s.max_instruction_chars, 40_000,
        "load_skill 指令字符上限默认 40_000（非框架 8_000）"
    );
    assert_eq!(
        s.max_resource_chars, 16_000,
        "load_skill_resource 字符上限默认 16_000"
    );
}

/// 用例 2：TOML 覆盖全部字段生效（figment 分层回归）。上限值取合法区间内
/// 任意档仅验证解析面——校验面见用例 3（解析/校验分层与既有语义一致）。
#[test]
fn skill_section_overrides_from_toml() {
    let cfg = load_str(
        "overrides",
        "[skill]\n\
         enabled = true\n\
         materialize_dir = \"/var/lib/adk/skills\"\n\
         max_content_bytes = 524288\n\
         max_per_tenant = 50\n\
         max_active_skills = 4\n\
         max_instruction_chars = 60000\n\
         max_resource_chars = 24000\n",
    );
    let s = &cfg.skill;
    assert!(s.enabled, "TOML enabled=true 应生效");
    assert_eq!(
        s.materialize_dir.as_deref(),
        Some("/var/lib/adk/skills"),
        "物化目录覆盖应生效"
    );
    assert_eq!(s.max_content_bytes, 524_288);
    assert_eq!(s.max_per_tenant, 50);
    assert_eq!(s.max_active_skills, 4);
    assert_eq!(s.max_instruction_chars, 60_000);
    assert_eq!(s.max_resource_chars, 24_000);
}

/// 用例 3：validate 启动校验——max_content_bytes < 1024（下限，配置死路：
/// 任何合法 skill 都装不进）与 > 4 MiB（上限，超大文本治理）均拒；
/// max_per_tenant < 1 拒；默认档通过。
#[test]
fn skill_section_rejects_bad_limits() {
    // 下限：< 1024 字节拒，错误消息点名 max_content_bytes
    let small = load_str("bad-small", "[skill]\nmax_content_bytes = 1023\n");
    let err = match small.validate() {
        Err(e) => e,
        Ok(_) => panic!("max_content_bytes=1023 应被 validate 拒绝（≥ 1024 下限）"),
    };
    assert!(
        err.to_string().contains("max_content_bytes"),
        "错误消息应点名 max_content_bytes，实际 {err}"
    );
    // 上限：> 4 MiB 拒
    let big = load_str("bad-big", "[skill]\nmax_content_bytes = 4194305\n");
    assert!(
        big.validate().is_err(),
        "max_content_bytes > 4 MiB 应被 validate 拒绝"
    );
    // 每租户上限：0 拒
    let zero = load_str("bad-zero", "[skill]\nmax_per_tenant = 0\n");
    assert!(
        zero.validate().is_err(),
        "max_per_tenant=0 应被 validate 拒绝（≥ 1 下限）"
    );
    // 边界合法档：1024 / 4 MiB / 1 均通过
    let edge = load_str(
        "edge-ok",
        "[skill]\n\
         max_content_bytes = 4194304\n\
         max_per_tenant = 1\n",
    );
    assert!(
        edge.validate().is_ok(),
        "边界合法档（1024 / 4 MiB / 1）应通过 validate"
    );
    let ok_default = load_str("ok-default", "");
    assert!(ok_default.validate().is_ok(), "默认档应通过 validate");

    for bad in [
        "[skill]\nmax_instruction_chars = 999\n",
        "[skill]\nmax_instruction_chars = 262145\n",
        "[skill]\nmax_resource_chars = 0\n",
        "[skill]\nmax_resource_chars = 999999\n",
    ] {
        let cfg = load_str("bad-chars", bad);
        assert!(cfg.validate().is_err(), "{bad} 应被 validate 拒绝");
    }
    let ok_bounds = load_str(
        "chars-edge-ok",
        "[skill]\nmax_instruction_chars = 1000\nmax_resource_chars = 262144\n",
    );
    assert!(ok_bounds.validate().is_ok(), "上下限边界值应通过 validate");
}
