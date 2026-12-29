use wire::dto::*;

#[test]
fn envelope_wraps_data_in_camel_case() {
    let env = Envelope::ok(42i32);
    let json = serde_json::to_value(&env).unwrap_or_default();
    assert_eq!(json["code"], 0);
    assert!(json.get("message").is_some());
    assert_eq!(json["data"], 42);
    // 错误信封复用 util::ErrorEnvelope 结构
    let err = wire::sse::SseEvent::RunError {
        run_id: "r-1".into(),
        envelope: util::ErrorEnvelope {
            code: 6002,
            message: "上游异常".into(),
            detail: None,
            trace_id: "t-1".into(),
        },
    };
    let j = serde_json::to_value(&err).unwrap_or_default();
    assert_eq!(j["type"], "run_error");
    assert_eq!(j["envelope"]["traceId"], "t-1");
}

#[test]
fn session_dto_roundtrips_camel_case() {
    let dto = SessionDto {
        id: "s-1".into(),
        title: "会话一".into(),
        model_id: Some("m-1".into()),
        effective_thinking_level: "medium".into(),
        effective_approval_policy: "ask_when_needed".into(),
        settings: Some(SessionSettings {
            model_id: Some("m-2".into()),
            provider_id: "p-1".into(),
            task_type: Some("general".into()),
            thinking_level: Some("high".into()),
            approval_policy: None,
            sandbox_mode: None,
        }),
        source: 1,
        fork_session_id: None,
        fork_ordinal: None,
        last_active_at: "2026-11-22T00:00:00Z".into(),
        created_at: "2026-11-22T00:00:00Z".into(),
        team_id: "team-1".into(),
        visibility: 1,
        owner_user_id: "u-1".into(),
        my_relation: "owner".into(),
        project_id: String::new(),
    };
    let json = serde_json::to_value(&dto).unwrap_or_default();
    assert_eq!(json["modelId"], "m-1");
    assert_eq!(
        json["settings"]["modelId"], "m-2",
        "settings 为结构化 SessionSettings 而非裸 JSON"
    );
    assert_eq!(json["settings"]["thinkingLevel"], "high");
    assert_eq!(json["lastActiveAt"], "2026-11-22T00:00:00Z");
    // brief 原文为 unwrap_or_default，但 SessionDto 未派生 Default；改用等价断言形态
    let back: SessionDto =
        serde_json::from_value(json).unwrap_or_else(|_| panic!("SessionDto 反序列化失败"));
    assert_eq!(back.id, "s-1");
    assert_eq!(
        back.settings.and_then(|s| s.thinking_level).as_deref(),
        Some("high")
    );
}

#[test]
fn run_request_parses_messages_attachments_and_override() {
    let raw = serde_json::json!({
        "messages": [{ "role": "user", "text": "你好" }],
        "attachments": ["u-1", "u-2"],
        "modelOverride": "m-9"
    });
    let req: RunRequest = serde_json::from_value(raw).unwrap_or_default();
    assert_eq!(req.messages.len(), 1);
    assert_eq!(req.messages[0].text, "你好");
    assert_eq!(req.attachments.len(), 2);
    assert_eq!(req.model_override.as_deref(), Some("m-9"));
}

#[test]
fn auth_model_mcp_upload_dtos_shape() {
    let login = LoginRequest {
        username: "alice".into(),
        password: "pw".into(),
    };
    assert_eq!(
        serde_json::to_value(&login).unwrap_or_default()["username"],
        "alice"
    );
    let pair = TokenPair {
        access_token: "a".into(),
        refresh_token: "r".into(),
        token_type: "Bearer".into(),
        expires_in: 900,
    };
    assert_eq!(
        serde_json::to_value(&pair).unwrap_or_default()["accessToken"],
        "a"
    );
    let model = ModelDto {
        id: "m-1".into(),
        provider_id: "p-1".into(),
        model_key: "gpt-test".into(),
        display_name: "测试模型".into(),
        capabilities: ModelCapabilities {
            context_window: 128000,
            thinking: true,
            vision: false,
            max_output: 8192,
            tags: Vec::new(),
        },
        is_default: true,
    };
    let j = serde_json::to_value(&model).unwrap_or_default();
    assert_eq!(j["capabilities"]["contextWindow"], 128000);
    let mcp = McpServerDto {
        id: "x-1".into(),
        team_id: "t-1".into(),
        slug: "fs".into(),
        display_name: "文件系统".into(),
        transport: 1,
        command: Some("npx".into()),
        args: vec!["-y".into()],
        env_mask: vec!["TOKEN=***".into()],
        base_url: None,
        headers_mask: vec![],
        enabled: true,
    };
    assert_eq!(
        serde_json::to_value(&mcp).unwrap_or_default()["envMask"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    let ack = UploadAck {
        id: "u-1".into(),
        kind: 1,
        mime: "image/png".into(),
        size: 2048,
        digest: "d".into(),
    };
    assert_eq!(ack.kind, 1);
    let health = CapabilityReport {
        status: "ok".into(),
        version: "0.1.0".into(),
        capabilities: vec!["agent".into(), "auth".into()],
    };
    assert_eq!(
        serde_json::to_value(&health).unwrap_or_default()["capabilities"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
}

// ---------------------------------------------------------------------------
// 组织与权限域 DTO（Task 4.2）：serde camelCase 键 + ts 导出清单含全部新类型
// ---------------------------------------------------------------------------

#[test]
fn me_dto_serializes_camel_case() {
    let me = MeDto {
        user: MeUser {
            id: "u-1".into(),
            username: "alice".into(),
            display_name: "Alice".into(),
        },
        is_platform_admin: true,
        tenants: vec![MeTenant {
            id: "t-1".into(),
            name: "租户一".into(),
            role_code: "tenant_admin".into(),
            role_name: "租户管理员".into(),
            perms: vec!["team:manage".into(), "menu:teams".into()],
        }],
        teams: vec![MeTeam {
            id: "team-1".into(),
            tenant_id: "t-1".into(),
            tenant_name: "租户一".into(),
            name: "默认团队".into(),
            role_code: "team_admin".into(),
            role_name: "团队管理员".into(),
            perms: vec!["provider:use".into()],
        }],
    };
    let json = serde_json::to_value(&me).unwrap_or_default();
    assert_eq!(json["user"]["displayName"], "Alice");
    assert_eq!(json["isPlatformAdmin"], true);
    assert_eq!(json["tenants"][0]["roleCode"], "tenant_admin");
    assert_eq!(json["teams"][0]["tenantId"], "t-1");
    assert_eq!(json["teams"][0]["roleName"], "团队管理员");
}

#[test]
fn org_management_dtos_serialize_camel_case() {
    let tenant = TenantDto {
        id: "t-1".into(),
        name: "租户一".into(),
        created_at: "2026-12-12T00:00:00Z".into(),
        status: 1,
    };
    let j = serde_json::to_value(&tenant).unwrap_or_default();
    assert_eq!(j["createdAt"], "2026-12-12T00:00:00Z");
    assert_eq!(j["status"], 1);

    let team = TeamDto {
        id: "team-1".into(),
        tenant_id: "t-1".into(),
        name: "默认团队".into(),
        created_at: "2026-12-12T00:00:00Z".into(),
        archived_at: None,
    };
    let j = serde_json::to_value(&team).unwrap_or_default();
    assert_eq!(j["tenantId"], "t-1");
    assert_eq!(j["archivedAt"], serde_json::Value::Null);

    let member = MemberDto {
        user_id: "u-1".into(),
        username: Some("alice".into()),
        display_name: "Alice".into(),
        role_id: "r-1".into(),
        role_code: "tenant_admin".into(),
        role_name: "租户管理员".into(),
        joined_at: "2026-12-12T00:00:00Z".into(),
    };
    let j = serde_json::to_value(&member).unwrap_or_default();
    assert_eq!(j["userId"], "u-1");
    assert_eq!(j["roleCode"], "tenant_admin");
    assert_eq!(j["joinedAt"], "2026-12-12T00:00:00Z");

    let role = RoleDto {
        id: "r-1".into(),
        code: "ops".into(),
        name: "运维".into(),
        scope: 2,
        team_id: Some("t-9".into()),
        builtin: false,
        menu_perms: vec!["menu:team".into()],
        resource_perms: vec!["provider:use".into()],
    };
    let j = serde_json::to_value(&role).unwrap_or_default();
    assert_eq!(j["menuPerms"][0], "menu:team");
    assert_eq!(j["resourcePerms"][0], "provider:use");
    // E 件归属标注 ③：teamId 团队锚投影（None → null）
    assert_eq!(j["teamId"], "t-9");
    let tenant_wide = RoleDto {
        team_id: None,
        ..role
    };
    let j = serde_json::to_value(&tenant_wide).unwrap_or_default();
    assert_eq!(j["teamId"], serde_json::Value::Null, "租户全域锚 → null");

    let perm = PermItemDto {
        code: "team:manage".into(),
        parent_id: None,
        kind: 2,
        scope: Some("tenant".into()),
    };
    let j = serde_json::to_value(&perm).unwrap_or_default();
    assert_eq!(j["kind"], 2);
    assert_eq!(j["scope"], "tenant");
    assert_eq!(j["parentId"], serde_json::Value::Null);

    let account = AccountDto {
        id: "u-1".into(),
        username: Some("alice".into()),
        display_name: "Alice".into(),
        is_platform_admin: true,
        disabled: false,
        created_at: "2026-12-12T00:00:00Z".into(),
        tenants: vec![AccountTenantRef {
            id: "t-1".into(),
            name: "示例租户".into(),
        }],
    };
    let j = serde_json::to_value(&account).unwrap_or_default();
    assert_eq!(j["isPlatformAdmin"], true);
    assert_eq!(j["disabled"], false);
    // E 件归属标注 ⑤：tenants 摘要（id+name 数组；camelCase 无变换）
    assert_eq!(j["tenants"][0]["id"], "t-1");
    assert_eq!(j["tenants"][0]["name"], "示例租户");

    let grant = GrantDto {
        user_id: "u-2".into(),
        username: Some("bob".into()),
        display_name: "Bob".into(),
        relation: "editor".into(),
    };
    let j = serde_json::to_value(&grant).unwrap_or_default();
    assert_eq!(j["userId"], "u-2");
    assert_eq!(j["relation"], "editor");

    let body = ResourceGrantBody {
        grants: vec![GrantEntry {
            user_id: "u-2".into(),
            relation: "viewer".into(),
        }],
    };
    let j = serde_json::to_value(&body).unwrap_or_default();
    assert_eq!(j["grants"][0]["relation"], "viewer");

    let vis = VisibilityBody { visibility: 2 };
    let j = serde_json::to_value(&vis).unwrap_or_default();
    assert_eq!(j["visibility"], 2);
}

#[test]
fn session_dto_carries_org_fields() {
    let dto = SessionDto {
        id: "s-1".into(),
        title: "会话一".into(),
        model_id: Some("m-1".into()),
        effective_thinking_level: "medium".into(),
        effective_approval_policy: "ask_when_needed".into(),
        settings: None,
        source: 1,
        fork_session_id: None,
        fork_ordinal: None,
        last_active_at: "2026-12-12T00:00:00Z".into(),
        created_at: "2026-12-12T00:00:00Z".into(),
        team_id: "team-1".into(),
        visibility: 1,
        owner_user_id: "u-1".into(),
        my_relation: "owner".into(),
        project_id: String::new(),
    };
    let json = serde_json::to_value(&dto).unwrap_or_default();
    assert_eq!(json["teamId"], "team-1");
    assert_eq!(json["visibility"], 1);
    assert_eq!(json["ownerUserId"], "u-1");
    assert_eq!(json["myRelation"], "owner");
}

// ---- 四档审批策略扩展（Composer 对齐 Claude Code）----

#[test]
fn approval_policy_enum_has_five_values_with_new_tiers() {
    // 枚举白名单面锁：既有三值不动 + 新增 accept_edits / full_access（规范字符串
    // 唯一源；顺序不承载语义，值集锁死防手滑改名破坏存量会话回显）
    assert_eq!(
        APPROVAL_POLICY_VALUES,
        [
            "auto_approve",
            "ask_when_needed",
            "always_confirm",
            "accept_edits",
            "full_access"
        ]
    );
    for v in APPROVAL_POLICY_VALUES {
        assert!(is_valid_approval_policy(v), "{v} 必须合法");
        assert_eq!(
            resolve_approval_policy(&serde_json::json!({ "approvalPolicy": v })),
            v,
            "显式值原样解析：{v}"
        );
    }
    // 非法值仍回默认（扩档不放宽校验面）
    assert_eq!(
        resolve_approval_policy(&serde_json::json!({ "approvalPolicy": "bypass" })),
        DEFAULT_APPROVAL_POLICY
    );
    assert!(!is_valid_approval_policy("bypass_all"));
}

#[test]
fn policy_tier_predicates_diverge_per_domain() {
    // 全域自动放行谓词：替我批准 / 完全访问；其余档一律 false
    assert!(policy_auto_all("auto_approve"));
    assert!(policy_auto_all("full_access"));
    for p in ["ask_when_needed", "always_confirm", "accept_edits", "bogus"] {
        assert!(!policy_auto_all(p), "{p} 不得全域自动放行");
    }
    // 文件写域谓词：接受编辑也放开（且仅此域），遗留档与非法值不放开
    assert!(policy_auto_file_writes("accept_edits"));
    assert!(policy_auto_file_writes("auto_approve"));
    assert!(policy_auto_file_writes("full_access"));
    for p in ["ask_when_needed", "always_confirm", "bogus"] {
        assert!(!policy_auto_file_writes(p), "{p} 不得放行文件写域");
    }
}

#[test]
fn capability_constant_locks_full_access_marker() {
    // 完全访问档能力位面锁（消费者=前端红色高危标识；纯 REST 字符串面不 bump 协议版本）
    assert_eq!(
        wire::CAPABILITY_APPROVAL_FULL_ACCESS,
        "approval_full_access"
    );
}
