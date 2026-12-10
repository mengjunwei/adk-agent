import { useCallback, useSyncExternalStore } from 'react';

/**
 * 消息流偏好（对齐参照实现 settings.messageStreamShowReasoning）：「显示思考过程」
 * 开关——关闭时每轮只保留第一条思考行，其余滤除（参照 lze：开关开、或该行是
 * 本轮首条思考才显示）。默认开（参照 `messageStreamShowReasoning ?? !0`）。
 * 纯本地偏好：后端无对应设置项，落 localStorage 'adk.showReasoning'（'0' = 关，
 * 其余/缺席 = 开）。模块级 store + useSyncExternalStore——设置页拨动时打开中的
 * 会话页即时重算，不必刷新；跨标签页经 storage 事件同步。
 * 参照实现的「显示待办」（messageStreamShowTodos）不实现：Todo 工具卡开关，本
 * 项目前后端均无 Todo 工具，无物可显。
 */
const SHOW_REASONING_KEY = 'adk.showReasoning';

function readShowReasoning(): boolean {
  try {
    return localStorage.getItem(SHOW_REASONING_KEY) !== '0';
  } catch {
    // localStorage 不可用（隐私模式/配额）：按默认开
    return true;
  }
}

let showReasoning = readShowReasoning();
const listeners = new Set<() => void>();

function emit(): void {
  for (const listener of listeners) listener();
}

if (typeof window !== 'undefined') {
  window.addEventListener('storage', (e) => {
    if (e.key !== SHOW_REASONING_KEY && e.key !== null) return;
    const next = readShowReasoning();
    if (next === showReasoning) return;
    showReasoning = next;
    emit();
  });
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

function getSnapshot(): boolean {
  return showReasoning;
}

function setShowReasoning(next: boolean): void {
  if (next === showReasoning) return;
  showReasoning = next;
  try {
    localStorage.setItem(SHOW_REASONING_KEY, next ? '1' : '0');
  } catch {
    // 写不进存储：仅本次会话内生效
  }
  emit();
}

/** 当前「显示思考过程」取值（非响应式读数——纯函数管线入参用 useShowReasoning）。 */
export function showReasoningEnabled(): boolean {
  return showReasoning;
}

/** 「显示思考过程」开关（[取值, 设置]）——MessageList 派生入参 / 设置页开关。 */
export function useShowReasoning(): [boolean, (next: boolean) => void] {
  const value = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  const set = useCallback((next: boolean) => setShowReasoning(next), []);
  return [value, set];
}
