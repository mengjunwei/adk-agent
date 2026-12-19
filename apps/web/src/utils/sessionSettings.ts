// 会话设置常量（设置页退役批：词表/标签/空值底稿从 SessionSettingsPage 迁出——
// 页面组件随「会话设置」入口摘除批退役，常量由 composer 会话配置菜单与 ChatPage
// 保存语义继续消费，单一来源防双份漂移）
import type { SessionSettings } from '@/api/types';

export const THINKING_LEVELS = ['off', 'low', 'medium', 'high'] as const;
export const APPROVAL_POLICIES = ['always', 'ask_when_needed', 'auto'] as const;
export const THINKING_LABELS: Record<string, string> = { off: '关闭', low: '低', medium: '中', high: '高' };
export const APPROVAL_LABELS: Record<string, string> = { always: '总是确认', ask_when_needed: '按需确认', if_needed: '按需确认', auto: '自动批准' };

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
