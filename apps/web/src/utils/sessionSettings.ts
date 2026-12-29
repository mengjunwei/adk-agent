// 会话设置常量（设置页退役批：词表/标签/空值底稿从 SessionSettingsPage 迁出——
// 页面组件随「会话设置」入口摘除批退役，常量由 composer 会话配置菜单与 ChatPage
// 保存语义继续消费，单一来源防双份漂移）
import type { SessionSettings } from '@/api/types';

export const THINKING_LEVELS = ['off', 'low', 'medium', 'high'] as const;
export const THINKING_LABELS: Record<string, string> = { off: '关闭', low: '低', medium: '中', high: '高' };
// 审批策略标签（四档快切的四档外存量值回显兜底——键与 wire::APPROVAL_POLICY_VALUES
// 白名单同域；四档内标签以 APPROVAL_QUICK_TIERS 为准，不在此重复）
export const APPROVAL_LABELS: Record<string, string> = {
  ask_when_needed: '按需确认',
  auto_approve: '自动批准',
  always_confirm: '总是确认',
};

// ---- 审批策略四档快切词表（对齐 Claude Code 四档下拉——owner 裁定 composer 右簇
// 模型选择旁独立快切；会话配置气泡审批段随之退役：快切=审批策略唯一 UI 面，气泡
// 只留思考等级等细设置不与之重复）----
// **四档枚举值映射集中本表单点维护**：Backend 已定案交付（分支
// mengjunwei1/feat-approval-four-tiers tip eb29061，写侧白名单=auto_approve /
// ask_when_needed / always_confirm / accept_edits / full_access）——请求批准=
// ask_when_needed / 接受编辑=accept_edits / 替我批准=auto_approve / 完全访问=
// full_access（定案与草拟一致，唯完全访问档由草拟 bypass_all 定名 full_access，
// 本表单点更名）。点选走 PATCH settings 全字段替换；服务端拒绝未知值（400 等）
// 时 ChatPage onControlChange 错误 toast 透出、不 reload，快切受控回显原值即天然
// 回退不炸 UI（定案后 UI 已无法产生白名单外值，该路径保留为通用保存失败鲁棒性
// 语义——网络失败/5xx 同落点）。
// icon 键经 Composer APPROVAL_TIER_ICONS 映射到现有 feIcons 集合（ICON_HAND 在集
// 即用；缺档从现有集合挑近似——禁新增图标依赖）。
export interface ApprovalQuickTier {
  /** 写入 settings.approvalPolicy 的枚举值（Backend 已定案，与写侧白名单同域） */
  value: string;
  /** 档名（触发器回显与菜单项标题） */
  label: string;
  /** 菜单项次级说明 */
  desc: string;
  /** icon 键（Composer APPROVAL_TIER_ICONS 映射键） */
  icon: 'hand' | 'edit' | 'check' | 'terminal';
}
export const APPROVAL_QUICK_TIERS: readonly ApprovalQuickTier[] = [
  { value: 'ask_when_needed', label: '请求批准', desc: '由模型判断何时请求批准', icon: 'hand' },
  { value: 'accept_edits', label: '接受编辑', desc: '文件编辑自动接受，其余操作仍确认', icon: 'edit' },
  { value: 'auto_approve', label: '替我批准', desc: '全部操作自动批准（沙箱内执行）', icon: 'check' },
  { value: 'full_access', label: '完全访问', desc: '免确认且解除沙箱限制', icon: 'terminal' },
];

// 任务类型（批4a 受控五值；general = 不路由走供应商默认锚——UI 已移除暴露，
// 服务端缺省 general 静默维持，词表保留供存量值显示兜底）
export const TASK_TYPES = ['general', 'complex', 'vision', 'compaction', 'simple'] as const;
export const TASK_TYPE_LABELS: Record<string, string> = {
  general: '通用（走默认模型）',
  complex: '复杂任务',
  vision: '视觉任务',
  compaction: '压缩摘要',
  simple: '简单任务',
};

// wire SessionSettings 全字段（v8：providerId 必填、taskType 路由信号新增）；
// 会话 settings 字段为 null（从未配置过）时以此空值形态作为编辑底稿。
export const EMPTY_SETTINGS: SessionSettings = {
  modelId: null,
  providerId: '',
  taskType: null,
  thinkingLevel: null,
  approvalPolicy: null,
  sandboxMode: null,
};
