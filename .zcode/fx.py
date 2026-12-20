"""本地辅助：为测试夹具生成「租户 + 属主用户 + 默认团队」插入片段（不提交）。"""
import re

ROOT = 'D:/code/rust/adk-agent/'


def read(p):
    return open(ROOT + p, encoding='utf-8').read()


def write(p, s):
    open(ROOT + p, 'w', encoding='utf-8', newline='\n').write(s)


def sub1(s, old, new, count=1):
    assert s.count(old) == count, (s.count(old), old[:80])
    return s.replace(old, new)


def org_block(indent, db_expr, tenant='tenant', owner='owner', team='team', with_tenant=True, with_user=True):
    """夹具组织行。with_tenant / with_user 控制是否插入 tenants / users 行（已有时关掉）。"""
    i = indent
    out = []

    def ins(model, fields, what):
        out.append(f'{i}db_entities::{model}::ActiveModel {{')
        for f in fields:
            out.append(f'{i}    {f}')
        out.append(f'{i}}}')
        out.append(f'{i}.insert({db_expr}.conn())')
        out.append(f'{i}.await')
        out.append(f'{i}.unwrap_or_else(|e| panic!("夹具插入 {what} 失败: {{e}}"));')

    out.append(f'{i}// 夹具组织：租户 + 属主用户 + 团队（资源行的 team_id / owner_user_id 外键）')
    if with_tenant:
        ins('tenants', [
            f'id: sea_orm::Set({tenant}),',
            f'name: sea_orm::Set(format!("t-{{{tenant}}}")),',
            'brand_ref: sea_orm::Set(None),',
            'created_at: sea_orm::Set(chrono::Utc::now()),',
        ], 'tenants')
    if with_user:
        out.append(f'{i}let {owner} = Uuid::now_v7();')
        ins('users', [
            f'id: sea_orm::Set({owner}),',
            f'tenant_id: sea_orm::Set({tenant}),',
            f'username: sea_orm::Set(Some(format!("u-{{{owner}}}"))),',
            'deleted_username: sea_orm::Set(None),',
            'password_hash: sea_orm::Set("x".into()),',
            'display_name: sea_orm::Set("owner".into()),',
            'is_admin: sea_orm::Set(false),',
            'created_at: sea_orm::Set(chrono::Utc::now()),',
            'deleted_at: sea_orm::Set(None),',
        ], 'users')
    out.append(f'{i}let {team} = Uuid::now_v7();')
    ins('teams', [
        f'id: sea_orm::Set({team}),',
        f'tenant_id: sea_orm::Set({tenant}),',
        'name: sea_orm::Set("默认团队".into()),',
        f'created_by: sea_orm::Set({owner}),',
        'created_at: sea_orm::Set(chrono::Utc::now()),',
        'archived_at: sea_orm::Set(None),',
    ], 'teams')
    return ''.join(line + '\n' for line in out)


def ensure_import(s, line):
    """文件首个 `use ` 行前插入导入（已存在则跳过）。"""
    if line in s:
        return s
    lines = s.split('\n')
    idx = next(i for i, l in enumerate(lines) if l.startswith('use '))
    lines.insert(idx, line)
    return '\n'.join(lines)


DEV_LINE = 'db-entities = { workspace = true, features = ["test-support"] } # 集成测试夹具（db_entities::fixtures）'


def enable_fixtures(cargo_rel):
    """给 crate 的 [dev-dependencies] 打开 db-entities 的 test-support 特性。"""
    s = read(cargo_rel)
    lines = s.split('\n')
    start = lines.index('[dev-dependencies]')
    end = next((i for i in range(start + 1, len(lines)) if lines[i].startswith('[')), len(lines))
    for i in range(start + 1, end):
        if lines[i].startswith('db-entities.workspace = true'):
            lines[i] = DEV_LINE
            write(cargo_rel, '\n'.join(lines))
            return
        if lines[i].startswith('db-entities = {') and 'test-support' in lines[i]:
            return
    lines.insert(start + 1, DEV_LINE)
    write(cargo_rel, '\n'.join(lines))
