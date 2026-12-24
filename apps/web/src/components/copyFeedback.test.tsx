import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { resetToolExpandMemo, ToolCard } from '@/components/ToolCard';
import { MessageBubble } from '@/components/MessageBubble';
import { MessageList } from '@/components/MessageList';
import { Markdown } from '@/components/markdown';
import { msg } from '@/feedback';
import type { MessageItem, ToolCallItem, UiItem } from '@/state/chat';

beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, value: 600 });
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, value: 800 });
});

const ORIGINAL_CLIPBOARD = Object.getOwnPropertyDescriptor(navigator, 'clipboard');
const ORIGINAL_EXEC = document.execCommand;

function setClipboard(value: unknown): void {
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value });
}

function renderToolCopy() {
  const item: ToolCallItem = {
    kind: 'tool',
    id: 't1',
    callId: 'c1',
    tool: 'shell',
    status: 'ok',
    summary: 'ok',
    args: '{"command":"echo hi"}',
  };
  render(<ToolCard item={item} />);
  fireEvent.click(screen.getByTestId('tool-card-head'));
  fireEvent.click(screen.getAllByTestId('copy-btn')[0] as HTMLElement);
}

function renderMsgCopy() {
  const item: MessageItem = { kind: 'message', id: 'm1', role: 'assistant', text: '答案正文' };
  render(<MessageBubble item={item} />);
  fireEvent.click(screen.getByTestId('msg-copy-btn'));
}

function renderErrCopy() {
  const items: UiItem[] = [
    {
      kind: 'run_error',
      id: 'e1',
      envelope: { code: 500, message: '模型调用失败', detail: null, traceId: '' },
    },
  ];
  render(<MessageList items={items} />);
  fireEvent.click(screen.getByTestId('error-copy-btn'));
}

function renderTableCopy() {
  render(<Markdown>{'| 名称 | 数量 |\n| --- | --- |\n| 甲 | 1 |\n'}</Markdown>);
  fireEvent.click(screen.getByRole('button', { name: '复制 Markdown' }));
}

const CALLERS = [
  { name: 'ToolCard 复制钮', trigger: renderToolCopy },
  { name: 'MessageBubble 复制钮', trigger: renderMsgCopy },
  { name: 'MessageList 错误条复制钮', trigger: renderErrCopy },
  { name: 'Markdown 表格复制 Markdown 钮', trigger: renderTableCopy },
];

describe('四处复制调用点反馈（降级成功/失败均提示，不静默空跑）', () => {
  beforeEach(() => {
    resetToolExpandMemo();
    setClipboard(undefined);
  });
  afterEach(() => {
    cleanup();
    if (ORIGINAL_CLIPBOARD) Object.defineProperty(navigator, 'clipboard', ORIGINAL_CLIPBOARD);
    if (ORIGINAL_EXEC) document.execCommand = ORIGINAL_EXEC;
    vi.restoreAllMocks();
  });

  for (const c of CALLERS) {
    it(`${c.name}：clipboard 为 undefined 时降级 execCommand 成功 → 成功 toast 提示`, async () => {
      const success = vi.spyOn(msg, 'success').mockImplementation(() => undefined);
      const error = vi.spyOn(msg, 'error').mockImplementation(() => undefined);
      document.execCommand = vi.fn().mockReturnValue(true);
      c.trigger();
      await waitFor(() => expect(success).toHaveBeenCalledWith('已复制'));
      expect(error).not.toHaveBeenCalled();
    });

    it(`${c.name}：clipboard reject 且降级失败 → 失败 toast 提示`, async () => {
      setClipboard({ writeText: vi.fn().mockRejectedValue(new Error('denied')) });
      document.execCommand = vi.fn().mockReturnValue(false);
      const success = vi.spyOn(msg, 'success').mockImplementation(() => undefined);
      const error = vi.spyOn(msg, 'error').mockImplementation(() => undefined);
      c.trigger();
      await waitFor(() => expect(error).toHaveBeenCalledWith('复制失败，请手动复制'));
      expect(success).not.toHaveBeenCalled();
    });
  }
});
