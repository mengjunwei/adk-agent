// 回放行双形态解析纯函数测试（codec RowMeta / 业务行窄 meta 逐函数覆盖）。
import { describe, expect, it } from 'vitest';
import {
  businessCallIdOf,
  codecCallsOf,
  codecPartsOf,
  codecResultsOf,
  codecThinkingOf,
  deriveResultSummary,
  deriveToolLabel,
  inlineImageOf,
  isCodecRowMeta,
  isErrorResponse,
  isPlaceholderConfirmation,
  modelSwitchOf,
  stripAttachmentNoteLines,
  userAttachmentRefsOf,
} from '@/utils/replayRows';

/** codec RowMeta 最小夹具（actions 对象键是识别锚，parts 承载 FunctionCall/Response）。 */
function rowMeta(parts: unknown[]): Record<string, unknown> {
  return {
    id: 's:1',
    timestamp: '2026-01-01T00:00:00Z',
    invocation_id: 'inv-1',
    branch: '',
    author: 'model',
    actions: {},
    parts,
    usage: null,
    finish_reason: null,
    partial: false,
    turn_complete: true,
    llm_request: null,
    long_running_tool_ids: [],
    provider_metadata: {},
  };
}

describe('isCodecRowMeta 形态识别', () => {
  it('有 actions 对象键=codec 行（真机证据口径）；业务行/标量/null=否', () => {
    expect(isCodecRowMeta(rowMeta([]))).toBe(true);
    // 无 parts 但有 actions 的 RowMeta 残缺行仍按 codec 口径分流
    expect(isCodecRowMeta({ actions: {} })).toBe(true);
    expect(isCodecRowMeta({ callId: 'c-1', args: {} })).toBe(false);
    expect(isCodecRowMeta({ runId: 'r' })).toBe(false);
    expect(isCodecRowMeta(null)).toBe(false);
    expect(isCodecRowMeta('str')).toBe(false);
    expect(isCodecRowMeta({ parts: 'not-array' })).toBe(false);
  });
});

describe('codecCallsOf FunctionCall 提取', () => {
  it('平铺 {name,args,id} 拆出调用；id 缺失回退工具名（translate.rs 口径）', () => {
    const calls = codecCallsOf(
      rowMeta([
        { name: 'shell', args: { command: 'ls' }, id: 'fc-1' },
        { name: 'read_file', args: { path: 'a.rs' } },
      ]),
    );
    expect(calls).toHaveLength(2);
    expect(calls[0]).toEqual({ callId: 'fc-1', name: 'shell', argsText: '{"command":"ls"}' });
    expect(calls[1]?.callId).toBe('read_file');
    expect(calls[1]?.name).toBe('read_file');
  });
  it('Thinking/Text part 不误收；非对象 meta 空', () => {
    expect(codecCallsOf(rowMeta([{ thinking: 'x' }, { text: 'y' }]))).toEqual([]);
    expect(codecCallsOf(null)).toEqual([]);
    expect(codecCallsOf({ callId: 'c' })).toEqual([]);
  });
});

describe('codecResultsOf FunctionResponse 提取', () => {
  it('camelCase functionResponse 包裹拆出结果', () => {
    const results = codecResultsOf(
      rowMeta([
        { functionResponse: { name: 'shell', response: { error: 'boom' } }, id: 'fc-1' },
        { functionResponse: { name: 'read_file', response: { text: 'ok' } } },
      ]),
    );
    expect(results).toHaveLength(2);
    expect(results[0]?.callId).toBe('fc-1');
    expect(results[0]?.response).toEqual({ error: 'boom' });
    expect(results[1]?.callId).toBe('read_file');
    // 无 inline_data：uiResponse 缺省
    expect('uiResponse' in (results[0] ?? {})).toBe(false);
  });
});

// ---- item 282 C-1：codec functionResponse.inline_data → UI 视图 ----

/** 真实落库形态（adk-core InlineData{}：snake_case mime_type + Vec<u8> 数字数组）。 */
function frWithInline(
  inline: unknown,
  response: unknown = { width: 8, height: 8 },
): Record<string, unknown> {
  return { functionResponse: { name: 'screenshot', response, inline_data: inline }, id: 'fc-1' };
}

describe('inlineImageOf inline_data 首图解析（item 282 C-1，C-3 双读 number[]/base64 字符串）', () => {
  it('snake_case 首图：number[] 字节 → base64（PNG 魔数字节正确）', () => {
    const png = [137, 80, 78, 71];
    expect(inlineImageOf({ inline_data: [{ mime_type: 'image/png', data: png }] })).toEqual({
      mimeType: 'image/png',
      base64: 'iVBORw==',
    });
  });

  it('C-3 新行：data 为 base64 字符串直接使用；与同字节 number[] 形态结果一致', () => {
    // PNG 魔数 8 字节的 STANDARD base64（padding '=' 合法）
    const pngB64 = 'iVBORw0KGgo=';
    expect(inlineImageOf({ inline_data: [{ mime_type: 'image/png', data: pngB64 }] })).toEqual({
      mimeType: 'image/png',
      base64: pngB64,
    });
    // 双读等价：存量 number[] 路径编码结果 == 新行 base64 直读结果
    const pngBytes = [137, 80, 78, 71, 13, 10, 26, 10];
    expect(inlineImageOf({ inline_data: [{ mime_type: 'image/png', data: pngBytes }] })).toEqual(
      inlineImageOf({ inline_data: [{ mime_type: 'image/png', data: pngB64 }] }),
    );
    // camelCase 形态 + 跳过前置非图项同样适用字符串 data
    expect(
      inlineImageOf({
        inlineData: [
          { mimeType: 'application/pdf', data: 'JVBERi0=' },
          { mimeType: 'image/jpeg', data: 'AQI=' },
        ],
      }),
    ).toEqual({ mimeType: 'image/jpeg', base64: 'AQI=' });
  });

  it('C-3 大 base64 字符串直用（不再重编码/分块），输出与输入逐字一致', () => {
    const big = btoa('A'.repeat(40_000));
    expect(big.length).toBeGreaterThan(0x8000);
    const img = inlineImageOf({ inline_data: [{ mime_type: 'image/png', data: big }] });
    expect(img).toEqual({ mimeType: 'image/png', base64: big });
    // 与 number[] 大数组分块路径产物一致（双读同源）
    const bytes = Array.from({ length: 40_000 }, () => 65);
    expect(inlineImageOf({ inline_data: [{ mime_type: 'image/png', data: bytes }] })).toEqual(img);
  });

  it('C-3 字符串异常形态防御：空串/非法 base64/错位 padding/空白/错位长度一律 null', () => {
    const badStrings = [
      '', // 空串（对应空数组语义）
      'abc', // 长度非 4 对齐（既有 malformed 用例延续）
      'QQ', // 未 padding（后端 STANDARD 恒带 padding）
      'not base64!', // 非法字符
      '====', // 纯 padding
      'AB=C', // padding 内嵌
      'A===', // 超长 padding
      'iVBORw==\n', // 尾部换行
      ' iVBORw==', // 前导空白
      'iVBORw== ', // 尾部空白
    ];
    for (const data of badStrings) {
      expect(
        inlineImageOf({ inline_data: [{ mime_type: 'image/png', data }] }),
        `data=${JSON.stringify(data)}`,
      ).toBeNull();
    }
    // 非 string / 非数组 data（number/object/null）同样 malformed
    for (const data of [42, {}, { length: 4 }, null, true]) {
      expect(inlineImageOf({ inline_data: [{ mime_type: 'image/png', data }] })).toBeNull();
    }
    // 首个字符串 malformed 时继续看后续合法项（字符串/数组混合形态）
    expect(
      inlineImageOf({
        inline_data: [
          { mime_type: 'image/png', data: 'abc' },
          { mime_type: 'image/png', data: [65] },
        ],
      }),
    ).toEqual({ mimeType: 'image/png', base64: 'QQ==' });
    expect(
      inlineImageOf({
        inline_data: [
          { mime_type: 'image/png', data: [1, 'x'] },
          { mime_type: 'image/png', data: 'QQ==' },
        ],
      }),
    ).toEqual({ mimeType: 'image/png', base64: 'QQ==' });
  });

  it('跳过非图项取首个 image/* 项；camelCase inlineData / mimeType 兼容', () => {
    expect(
      inlineImageOf({
        inlineData: [
          { mimeType: 'application/pdf', data: [1, 2] },
          { mimeType: 'image/jpeg', data: [255, 216] },
          { mimeType: 'image/png', data: [137] },
        ],
      }),
    ).toEqual({ mimeType: 'image/jpeg', base64: btoa(String.fromCharCode(255, 216)) });
  });

  it('空数组 / 无 inline_data / 非数组 / 非图 / 空字节 / malformed 一律 null', () => {
    expect(inlineImageOf({})).toBeNull();
    expect(inlineImageOf({ inline_data: [] })).toBeNull();
    expect(inlineImageOf({ inline_data: 'not-array' })).toBeNull();
    expect(inlineImageOf({ inline_data: [{ mime_type: 'text/plain', data: [65] }] })).toBeNull();
    expect(inlineImageOf({ inline_data: [{ mime_type: 'image/png', data: [] }] })).toBeNull();
    expect(inlineImageOf({ inline_data: [{ mime_type: 'image/png' }] })).toBeNull();
    expect(inlineImageOf({ inline_data: [{ mime_type: 'image/png', data: 'abc' }] })).toBeNull();
    // 非数值元素 → malformed 跳过该元素
    expect(
      inlineImageOf({ inline_data: [{ mime_type: 'image/png', data: [1, 'x', 3] }] }),
    ).toBeNull();
    expect(inlineImageOf({ inline_data: [null, 'str', 42] })).toBeNull();
    // 首图 malformed 时继续看后续合法图
    expect(
      inlineImageOf({
        inline_data: [
          { mime_type: 'image/png', data: [1, 'x'] },
          { mime_type: 'image/png', data: [65] },
        ],
      }),
    ).toEqual({ mimeType: 'image/png', base64: 'QQ==' });
  });

  it('大数组分块编码（>0x8000 字节）字节正确、不栈溢出', () => {
    const data = Array.from({ length: 40_000 }, () => 65); // 'A' × 40000
    const img = inlineImageOf({ inline_data: [{ mime_type: 'image/png', data }] });
    expect(img?.base64).toBe(btoa('A'.repeat(40_000)));
    expect(img?.base64.length).toBe(Math.ceil(40_000 / 3) * 4);
  });
});

describe('codecPartsOf / codecResultsOf 内联图 UI 视图（item 282 C-1）', () => {
  const IMG = [{ mime_type: 'image/png', data: [137, 80, 78, 71] }];

  it('有图：uiResponse = 轻量 response 全部字段 + {base64, mimeType}；原始 response 不被污染', () => {
    const meta = rowMeta([frWithInline(IMG, { width: 8, height: 8, path: 'a.png' })]);
    const parts = codecPartsOf(meta);
    const part = parts[0];
    expect(part?.type).toBe('result');
    if (part?.type === 'result') {
      // 原始 response 保持轻量（摘要/错误判定/模型上下文口径）
      expect(part.response).toEqual({ width: 8, height: 8, path: 'a.png' });
      expect(part.uiResponse).toEqual({
        width: 8,
        height: 8,
        path: 'a.png',
        base64: 'iVBORw==',
        mimeType: 'image/png',
      });
    }
    const results = codecResultsOf(meta);
    expect(results[0]?.uiResponse).toMatchObject({ base64: 'iVBORw==', mimeType: 'image/png' });
    expect(results[0]?.response).toEqual({ width: 8, height: 8, path: 'a.png' });
  });

  it('C-3 字符串 data 形态：uiResponse 同形注入 {base64, mimeType}，原始 response 不污染', () => {
    const meta = rowMeta([
      frWithInline([{ mime_type: 'image/png', data: 'iVBORw==' }], { width: 8, height: 8 }),
    ]);
    const part = codecPartsOf(meta)[0];
    expect(part?.type).toBe('result');
    if (part?.type === 'result') {
      expect(part.response).toEqual({ width: 8, height: 8 });
      expect(part.uiResponse).toEqual({
        width: 8,
        height: 8,
        base64: 'iVBORw==',
        mimeType: 'image/png',
      });
    }
    const results = codecResultsOf(meta);
    expect(results[0]?.uiResponse).toMatchObject({ base64: 'iVBORw==', mimeType: 'image/png' });
  });

  it('response 非对象（字符串/null）：uiResponse 只含 {base64, mimeType}', () => {
    const results = codecResultsOf(rowMeta([frWithInline(IMG, 'ok')]));
    expect(results[0]?.response).toBe('ok');
    expect(results[0]?.uiResponse).toEqual({ base64: 'iVBORw==', mimeType: 'image/png' });
  });

  it('无图 / 非图 inline_data：不产生 uiResponse 键', () => {
    const none = codecResultsOf(rowMeta([frWithInline(undefined)]));
    expect('uiResponse' in (none[0] ?? {})).toBe(false);
    const nonImage = codecResultsOf(
      rowMeta([frWithInline([{ mime_type: 'application/pdf', data: [1, 2] }])]),
    );
    expect('uiResponse' in (nonImage[0] ?? {})).toBe(false);
  });
});

describe('codecThinkingOf thinking 文本提取', () => {
  it('多 thinking part 拼接，其他 part 忽略', () => {
    expect(codecThinkingOf(rowMeta([{ thinking: 'a' }, { text: 'x' }, { thinking: 'b' }]))).toBe(
      'a\nb',
    );
    expect(codecThinkingOf({ callId: 'c' })).toBe('');
  });
});

describe('businessCallIdOf 业务行识别', () => {
  it('callId 字符串键返回，缺失/null 返回 null', () => {
    expect(businessCallIdOf({ callId: 'c-9', args: {} })).toBe('c-9');
    expect(businessCallIdOf({ callId: '' })).toBeNull();
    expect(businessCallIdOf(rowMeta([]))).toBeNull();
    expect(businessCallIdOf(null)).toBeNull();
  });
});

describe('deriveToolLabel 空名派生', () => {
  it('command → shell 标签；path → 文件操作；pattern → 搜索；全空 → unknown', () => {
    expect(deriveToolLabel('', '{"command":"cargo test"}')).toBe('shell · cargo test');
    expect(deriveToolLabel('', '{"path":"src/lib.rs"}')).toBe('文件操作 · src/lib.rs');
    expect(deriveToolLabel('', '{"file_path":"a/b.txt"}')).toBe('文件操作 · a/b.txt');
    expect(deriveToolLabel('', '{"pattern":"TODO"}')).toBe('搜索 · TODO');
    expect(deriveToolLabel('', '')).toBe('unknown');
    expect(deriveToolLabel('', '{"unknown_key":1}')).toBe('unknown');
    expect(deriveToolLabel('shell', '')).toBe('shell');
  });
});

describe('deriveResultSummary / isErrorResponse', () => {
  it('error 文本优先；对象 pretty JSON 截断；标量 String；空内容空串', () => {
    // 真实输出提取（真机 01a24dcf：response {"matches":[]} 可见）
    expect(deriveResultSummary({ error: '磁盘已满' })).toBe('磁盘已满');
    expect(deriveResultSummary({ matches: [] })).toBe('{\n  "matches": []\n}');
    expect(deriveResultSummary({ output: 'x' })).toBe('{\n  "output": "x"\n}');
    expect(deriveResultSummary(null)).toBe('');
    expect(deriveResultSummary(undefined)).toBe('');
    expect(deriveResultSummary('纯文本输出')).toBe('纯文本输出');
    expect(deriveResultSummary(42)).toBe('42');
  });
  it('isErrorResponse 对齐 translate.rs：带 error 键即失败', () => {
    expect(isErrorResponse({ error: 'x' })).toBe(true);
    expect(isErrorResponse({ error: null })).toBe(false);
    expect(isErrorResponse({ ok: true })).toBe(false);
    expect(isErrorResponse(null)).toBe(false);
  });
});

// extractAskQuestion 用例随双解析收敛移除（askCard.test.ts parseAskQuestions
// 全量覆盖同形态——ask 双键解析单点收敛，评审登记项）

describe('isPlaceholderConfirmation 占位句判定', () => {
  it('"Tool confirmation required" 开头命中，业务行不误伤', () => {
    expect(
      isPlaceholderConfirmation("Tool confirmation required for 'ask_user'. Provide approve/deny."),
    ).toBe(true);
    expect(isPlaceholderConfirmation('Tool confirmation required')).toBe(true);
    expect(isPlaceholderConfirmation('Tool confirmation')).toBe(false);
    expect(isPlaceholderConfirmation('ask_user')).toBe(false);
    expect(isPlaceholderConfirmation('')).toBe(false);
    expect(isPlaceholderConfirmation(null)).toBe(false);
  });
});

describe('modelSwitchOf from/to 解析', () => {
  it('meta {from,to} 优先；text "A -> B" 兜底；均无返回 null', () => {
    expect(modelSwitchOf({ from: 'a', to: 'b' }, null)).toEqual({ from: 'a', to: 'b' });
    expect(modelSwitchOf(null, 'gpt-x -> claude-y')).toEqual({ from: 'gpt-x', to: 'claude-y' });
    expect(modelSwitchOf(null, 'gpt-x → claude-y')).toEqual({ from: 'gpt-x', to: 'claude-y' });
    expect(modelSwitchOf(null, '')).toBeNull();
    expect(modelSwitchOf({}, null)).toBeNull();
    // 单侧信息给 ? 补位
    expect(modelSwitchOf({ from: 'a' }, null)).toEqual({ from: 'a', to: '?' });
  });
});

describe('userAttachmentRefsOf 附件轻引用（item 272 G2 泛化：不再限 image/*）', () => {
  it('图片锚：kind=1，size 取 annotations.size', () => {
    const refs = userAttachmentRefsOf(
      rowMeta([
        {
          mime_type: 'image/png',
          data: [137, 80, 78, 71],
          uri: 'adk-attachment://01800000-0000-7000-8000-000000000001',
          annotations: {
            fileId: '01800000-0000-7000-8000-000000000001',
            mime: 'image/png',
            size: 4,
          },
        },
      ]),
    );
    expect(refs).toEqual([
      {
        fileId: '01800000-0000-7000-8000-000000000001',
        mime: 'image/png',
        size: 4,
        kind: 1,
      },
    ]);
  });

  it('非图锚（二进制直通形态）：kind=3 同收——G2 回放下载的数据源', () => {
    const refs = userAttachmentRefsOf(
      rowMeta([
        {
          mime_type: 'application/pdf',
          data: [1, 2, 3],
          uri: 'adk-attachment://01800000-0000-7000-8000-00000000000a',
          annotations: {
            fileId: '01800000-0000-7000-8000-00000000000a',
            mime: 'application/pdf',
            size: 3,
          },
        },
      ]),
    );
    expect(refs).toEqual([
      {
        fileId: '01800000-0000-7000-8000-00000000000a',
        mime: 'application/pdf',
        size: 3,
        kind: 3,
      },
    ]);
  });

  it('annotations.size 缺失回退 data.length；大写 mime 判图', () => {
    const refs = userAttachmentRefsOf(
      rowMeta([
        {
          mime_type: 'IMAGE/JPEG',
          data: [1, 2],
          annotations: { fileId: 'f-1' },
        },
        {
          mime_type: 'application/zip',
          data: [9, 9, 9, 9, 9],
          annotations: { fileId: 'f-2' },
        },
      ]),
    );
    expect(refs).toHaveLength(2);
    expect(refs[0]).toMatchObject({ fileId: 'f-1', size: 2, kind: 1 });
    expect(refs[1]).toMatchObject({ fileId: 'f-2', size: 5, kind: 3 });
  });

  it('C-3 双读：data 为 base64 字符串时 size 回退=解码字节数（与同字节 number[] 一致）', () => {
    const refs = userAttachmentRefsOf(
      rowMeta([
        {
          mime_type: 'image/png',
          data: 'iVBORw==', // 8 字符 / 2 padding → 4 字节
          annotations: { fileId: 'f-str-1' },
        },
        {
          mime_type: 'image/png',
          data: 'iVBORw0KGgo=', // 12 字符 / 1 padding → 8 字节
          annotations: { fileId: 'f-str-2' },
        },
        {
          mime_type: 'application/pdf',
          data: 'QUFB', // 4 字符 / 0 padding → 3 字节
          annotations: { fileId: 'f-str-3' },
        },
        {
          mime_type: 'image/png',
          data: [137, 80, 78, 71, 13, 10, 26, 10], // number[] 存量：原 data.length
          annotations: { fileId: 'f-arr' },
        },
      ]),
    );
    expect(refs).toHaveLength(4);
    expect(refs[0]).toMatchObject({ fileId: 'f-str-1', size: 4, kind: 1 });
    expect(refs[1]).toMatchObject({ fileId: 'f-str-2', size: 8, kind: 1 });
    expect(refs[2]).toMatchObject({ fileId: 'f-str-3', size: 3, kind: 3 });
    expect(refs[3]).toMatchObject({ fileId: 'f-arr', size: 8, kind: 1 });
    // 字符串与同字节 number[] 双读 size 等价
    const strRef = userAttachmentRefsOf(
      rowMeta([{ mime_type: 'image/png', data: 'iVBORw==', annotations: { fileId: 'same' } }]),
    );
    const arrRef = userAttachmentRefsOf(
      rowMeta([
        {
          mime_type: 'image/png',
          data: [137, 80, 78, 71],
          annotations: { fileId: 'same' },
        },
      ]),
    );
    expect(strRef[0]?.size).toBe(arrRef[0]?.size);
  });

  it('C-3 双读：大 base64 字符串（40000 字节）size=解码长度；异常字符串回退 0', () => {
    const big = btoa('A'.repeat(40_000));
    const refs = userAttachmentRefsOf(
      rowMeta([{ mime_type: 'image/png', data: big, annotations: { fileId: 'f-big' } }]),
    );
    expect(refs[0]?.size).toBe(40_000);
    // 与 number[] 大数组路径一致
    const bigArr = userAttachmentRefsOf(
      rowMeta([
        {
          mime_type: 'image/png',
          data: Array.from({ length: 40_000 }, () => 65),
          annotations: { fileId: 'f-big' },
        },
      ]),
    );
    expect(bigArr[0]?.size).toBe(refs[0]?.size);

    // 异常字符串（空串/非 4 对齐/非法字符/异常 padding）回退 0（既有非数组 data 容错语义）
    const bad = ['', 'abc', 'not base64!', '====', 'AB=C', 'A===', 'QQ', 'iVBORw==\n'];
    const badRefs = userAttachmentRefsOf(
      rowMeta(
        bad.map((data, i) => ({
          mime_type: 'image/png',
          data,
          annotations: { fileId: `f-bad-${i}` },
        })),
      ),
    );
    expect(badRefs.map((r) => r.size)).toEqual(bad.map(() => 0));

    // annotations.size 显式存在时恒优先（不受字符串形态/合法性影响）
    const explicit = userAttachmentRefsOf(
      rowMeta([
        { mime_type: 'image/png', data: 'iVBORw==', annotations: { fileId: 'f-a', size: 99 } },
        { mime_type: 'image/png', data: 'bad', annotations: { fileId: 'f-b', size: 7 } },
      ]),
    );
    expect(explicit.map((r) => r.size)).toEqual([99, 7]);
    // 其余非 string/array 形态仍回退 0
    const other = userAttachmentRefsOf(
      rowMeta([
        { mime_type: 'image/png', data: 42, annotations: { fileId: 'f-n' } },
        { mime_type: 'image/png', annotations: { fileId: 'f-u' } },
      ]),
    );
    expect(other.map((r) => r.size)).toEqual([0, 0]);
  });

  it('无 fileId 锚的 part 跳过（存量行口径）；非 InlineData part 不误收', () => {
    expect(
      userAttachmentRefsOf(
        rowMeta([{ mime_type: 'application/pdf', data: [1] }, { text: '正文' }, { thinking: 'x' }]),
      ),
    ).toEqual([]);
  });

  it('非 codec meta / 空 parts 返回空', () => {
    expect(userAttachmentRefsOf(null)).toEqual([]);
    expect(userAttachmentRefsOf({ callId: 'c' })).toEqual([]);
    expect(userAttachmentRefsOf(rowMeta([]))).toEqual([]);
  });
});

describe('stripAttachmentNoteLines 标记行剥离（item 272 G3 渲染面防御）', () => {
  const UUID = '01800000-0000-7000-8000-000000000001';
  const MARKER = `[附件 file ${UUID}: image/png]`;

  it('整行精确匹配的标记行剥离：正文保留、多标记全剥', () => {
    expect(stripAttachmentNoteLines(`看这张图\n${MARKER}`)).toBe('看这张图');
    expect(stripAttachmentNoteLines(`${MARKER}\n[附件 file ${UUID}: application/pdf]`)).toBe('');
    expect(stripAttachmentNoteLines(`正文 A\n${MARKER}\n正文 B`)).toBe('正文 A\n正文 B');
  });

  it('防误剥：行中句式 / 非 uuid / 带前后缀 / 空 mime 一律保留', () => {
    expect(stripAttachmentNoteLines(`日志里有 ${MARKER} 一行`)).toBe(`日志里有 ${MARKER} 一行`);
    expect(stripAttachmentNoteLines('[附件 file abc: image/png]')).toBe(
      '[附件 file abc: image/png]',
    );
    expect(stripAttachmentNoteLines(`前缀 ${MARKER}`)).toBe(`前缀 ${MARKER}`);
    expect(stripAttachmentNoteLines(`[附件 file ${UUID}: ]`)).toBe(`[附件 file ${UUID}: ]`);
    // 用户仿写机器句式（多余空格）不剥
    expect(stripAttachmentNoteLines(`[附件 file  ${UUID}: image/png]`)).toBe(
      `[附件 file  ${UUID}: image/png]`,
    );
  });

  it('无标记行快路径：原样返回', () => {
    const text = '普通多行\n用户输入';
    expect(stripAttachmentNoteLines(text)).toBe(text);
    expect(stripAttachmentNoteLines('')).toBe('');
  });

  it('CRLF 行尾同样剥（codec 落库恒 LF——防御历史脏行）', () => {
    expect(stripAttachmentNoteLines(`看这张图\r\n${MARKER}`)).toBe('看这张图');
  });
});
