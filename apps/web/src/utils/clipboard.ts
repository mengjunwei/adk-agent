/**
 * 剪贴板复制统一出口（http 非安全上下文降级）：
 * 1. 优先 Clipboard API（navigator.clipboard.writeText）——同步抛 TypeError
 *    （clipboard 缺失/非安全上下文）与异步 reject（权限拒绝）都捕获转降级；
 * 2. 降级路径：离屏隐藏 textarea + document.execCommand('copy')，finally 清理节点；
 * 3. 返回 boolean（不抛异常），供调用方给出成功/失败提示（不静默空跑）。
 */
export async function copyText(text: string): Promise<boolean> {
  const clipboard = typeof navigator !== 'undefined' ? navigator.clipboard : undefined;
  if (clipboard && typeof clipboard.writeText === 'function') {
    try {
      await clipboard.writeText(text);
      return true;
    } catch {
      // 非安全上下文 / 权限拒绝 → 走下方降级复制
    }
  }
  return execCommandCopyFallback(text);
}

function execCommandCopyFallback(text: string): boolean {
  try {
    if (typeof document === 'undefined' || typeof document.body !== 'object' || !document.body) {
      return false;
    }
    if (typeof document.execCommand !== 'function') return false;
    // 降级前保存焦点与原选区，finally 恢复（防键盘焦点掉到 body、选区被 textarea 覆盖）
    const prevActive = document.activeElement as HTMLElement | null;
    const selection = typeof window !== 'undefined' ? window.getSelection() : null;
    const prevRanges: Range[] = [];
    if (selection) {
      for (let i = 0; i < selection.rangeCount; i += 1) {
        prevRanges.push(selection.getRangeAt(i).cloneRange());
      }
    }
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.setAttribute('readonly', '');
    // 离屏而非 display:none（display:none 元素无法 focus/select）
    ta.style.position = 'fixed';
    ta.style.top = '0';
    ta.style.left = '-9999px';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    try {
      ta.focus({ preventScroll: true });
      ta.select();
      return Boolean(document.execCommand('copy'));
    } finally {
      if (ta.parentNode) ta.parentNode.removeChild(ta);
      try {
        if (prevActive && prevActive !== document.body && document.contains(prevActive)) {
          prevActive.focus({ preventScroll: true });
        }
        if (selection) {
          selection.removeAllRanges();
          for (const r of prevRanges) selection.addRange(r);
        }
      } catch {
        // 焦点/选区恢复尽力而为（如原节点在复制期间被卸载）
      }
    }
  } catch {
    return false;
  }
}
