import { afterEach, describe, expect, it, vi } from 'vitest';
import { copyText } from '@/utils/clipboard';

const ORIGINAL_CLIPBOARD = Object.getOwnPropertyDescriptor(navigator, 'clipboard');
const ORIGINAL_EXEC = document.execCommand;

function setClipboard(value: unknown): void {
  Object.defineProperty(navigator, 'clipboard', {
    configurable: true,
    value,
  });
}

afterEach(() => {
  if (ORIGINAL_CLIPBOARD) {
    Object.defineProperty(navigator, 'clipboard', ORIGINAL_CLIPBOARD);
  } else {
    delete (navigator as { clipboard?: unknown }).clipboard;
  }
  if (ORIGINAL_EXEC) document.execCommand = ORIGINAL_EXEC;
  else delete (document as { execCommand?: unknown }).execCommand;
  vi.restoreAllMocks();
});

describe('copyText 剪贴板统一降级', () => {
  it('clipboard API 可用且写成功：优先走 clipboard，不触发 execCommand，返回 true', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    setClipboard({ writeText });
    const execCommand = vi.fn().mockReturnValue(true);
    document.execCommand = execCommand;
    expect(await copyText('hello')).toBe(true);
    expect(writeText).toHaveBeenCalledWith('hello');
    expect(execCommand).not.toHaveBeenCalled();
  });

  it('clipboard 为 undefined：走降级不抛异常，execCommand 成功返回 true 且清理临时 textarea', async () => {
    setClipboard(undefined);
    const execCommand = vi.fn((cmd: string) => {
      expect(cmd).toBe('copy');
      // 调用瞬间临时节点在场且内容正确
      const ta = document.querySelector('textarea');
      expect(ta?.value).toBe('fallback-text');
      return true;
    });
    document.execCommand = execCommand;
    expect(await copyText('fallback-text')).toBe(true);
    expect(execCommand).toHaveBeenCalledTimes(1);
    expect(document.querySelector('textarea')).toBeNull();
  });

  it('clipboard.writeText 同步抛 TypeError（非安全上下文）：捕获并降级成功', async () => {
    setClipboard({
      writeText: () => {
        throw new TypeError("Cannot read properties of undefined (reading 'writeText')");
      },
    });
    const execCommand = vi.fn().mockReturnValue(true);
    document.execCommand = execCommand;
    expect(await copyText('sync-throw')).toBe(true);
    expect(execCommand).toHaveBeenCalledWith('copy');
    expect(document.querySelector('textarea')).toBeNull();
  });

  it('clipboard 写 reject → 降级成功（execCommand 返回 true）：返回 true', async () => {
    setClipboard({
      writeText: vi.fn().mockRejectedValue(new DOMException('denied', 'NotAllowedError')),
    });
    const execCommand = vi.fn().mockReturnValue(true);
    document.execCommand = execCommand;
    expect(await copyText('reject-then-ok')).toBe(true);
    expect(execCommand).toHaveBeenCalledWith('copy');
    expect(document.querySelector('textarea')).toBeNull();
  });

  it('clipboard 写 reject → 降级失败（execCommand 返回 false）：返回 false 且清理节点', async () => {
    setClipboard({ writeText: vi.fn().mockRejectedValue(new Error('denied')) });
    const execCommand = vi.fn().mockReturnValue(false);
    document.execCommand = execCommand;
    expect(await copyText('reject-then-fail')).toBe(false);
    expect(execCommand).toHaveBeenCalledWith('copy');
    expect(document.querySelector('textarea')).toBeNull();
  });

  it('clipboard undefined 且降级失败（execCommand 抛错或缺失）：不抛异常返回 false', async () => {
    setClipboard(undefined);
    document.execCommand = vi.fn(() => {
      throw new Error('execCommand unavailable');
    });
    await expect(copyText('boom')).resolves.toBe(false);
    expect(document.querySelector('textarea')).toBeNull();

    delete (document as { execCommand?: unknown }).execCommand;
    await expect(copyText('no-exec')).resolves.toBe(false);
  });

  it('⑤剪贴板 Low：降级 focus 传 preventScroll 且完成后恢复原焦点与原 Selection ranges（成功/失败同恢复）', async () => {
    setClipboard(undefined);
    const prevBtn = document.createElement('button');
    prevBtn.textContent = '原焦点按钮';
    const textNodeHost = document.createElement('p');
    textNodeHost.textContent = '原始选区文本';
    document.body.appendChild(prevBtn);
    document.body.appendChild(textNodeHost);
    prevBtn.focus();

    const range = document.createRange();
    range.selectNodeContents(textNodeHost);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);

    const focusSpy = vi.spyOn(HTMLTextAreaElement.prototype, 'focus');
    try {
      for (const execResult of [true, false]) {
        prevBtn.focus();
        sel.removeAllRanges();
        sel.addRange(range.cloneRange());
        document.execCommand = vi.fn().mockReturnValue(execResult);
        focusSpy.mockClear();

        await expect(copyText('copy-with-restore')).resolves.toBe(execResult);

        expect(focusSpy).toHaveBeenCalledWith({ preventScroll: true });
        expect(document.activeElement).toBe(prevBtn);
        expect(sel.rangeCount).toBe(1);
        expect(sel.getRangeAt(0).toString()).toBe('原始选区文本');
        expect(document.querySelector('textarea')).toBeNull();
      }
    } finally {
      focusSpy.mockRestore();
      prevBtn.remove();
      textNodeHost.remove();
    }
  });
});
