// 流式 markdown 换行规整（port 自参照实现 utils/markdown.js normalizeStreamingNewlines
// ——审计 P2：模型在叙述阶段常在 token 之间夹带 \n，Streamdown 逐字断行
// 「值\n已\n设置」。连续普通正文行合并为一行，Markdown 结构保留）。

/** 判定一个字符是否为 CJK 字符（含中文标点、全角符号）。 */
function isCjkChar(ch: string | undefined): boolean {
  if (!ch) return false;
  const c = ch.codePointAt(0);
  return (
    c !== undefined &&
    ((c >= 0x4e00 && c <= 0x9fff) || // CJK 统一汉字
      (c >= 0x3400 && c <= 0x4dbf) || // CJK 扩展 A
      (c >= 0x3000 && c <= 0x303f) || // CJK 标点符号
      (c >= 0xff00 && c <= 0xffef)) // 全角字符
  );
}

/** 判定某行是否为 Markdown 结构行（标题 / 引用 / 列表 / 表格 / 代码栅栏 / 分隔线）。 */
function isMarkdownStructuralLine(line: string): boolean {
  const t = line.replace(/^\s+/, '');
  if (t.startsWith('```') || t.startsWith('~~~')) return true;
  if (/^#{1,6}\s/.test(t)) return true;
  if (/^>\s?/.test(t)) return true;
  if (/^[-*+]\s/.test(t)) return true;
  if (/^\d+[.)]\s/.test(t)) return true;
  if (t.includes('|')) return true;
  if (/^(-{3,}|\*{3,}|_{3,})\s*$/.test(t)) return true;
  return false;
}

/**
 * 规整流式文本里多余的换行：连续的「普通正文行」合并为一行（CJK 相邻直连、
 * 其余补空格），保留 Markdown 结构（空行=段落、标题/列表/表格/代码块）不被破坏。
 * 消息气泡助手正文统一过一道（流式与回放同口径——落库整轮文本含流式期夹带的
 * \n，历史渲染不规整会同款逐字断行；参照实现 renderMd 统一入口同款）。
 */
export function normalizeStreamingNewlines(text: string): string {
  const lines = String(text || '').split('\n');
  const out: string[] = [];
  let inCode = false;

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i] ?? '';
    const trimmedStart = line.replace(/^\s+/, '');

    // 代码栅栏开关
    if (trimmedStart.startsWith('```') || trimmedStart.startsWith('~~~')) {
      inCode = !inCode;
      out.push(line);
      continue;
    }
    // 代码块内部原样保留
    if (inCode) {
      out.push(line);
      continue;
    }
    // 空行 = 段落边界，保留
    if (line.trim() === '') {
      out.push(line);
      continue;
    }
    // Markdown 结构行保留
    if (isMarkdownStructuralLine(line)) {
      out.push(line);
      continue;
    }

    // 普通正文行：与后续连续的正文行合并
    let merged = line;
    while (i + 1 < lines.length) {
      const next = lines[i + 1] ?? '';
      const nextTrimStart = next.replace(/^\s+/, '');
      if (next.trim() === '') break;
      if (nextTrimStart.startsWith('```') || nextTrimStart.startsWith('~~~')) break;
      if (isMarkdownStructuralLine(next)) break;
      const lastChar = merged.slice(-1);
      const firstChar = nextTrimStart[0] ?? '';
      if (isCjkChar(lastChar) && isCjkChar(firstChar)) {
        merged += nextTrimStart;
      } else {
        merged += ' ' + nextTrimStart;
      }
      i++;
    }
    out.push(merged);
  }

  return out.join('\n');
}
