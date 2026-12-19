import { useEffect, useRef, useState, type ReactNode } from 'react';
import { Icon, ICON_CHECK } from '@/components/icons';

/** composer 富菜单项（zcode 形态：每项=图标+标题+次级说明+当前项勾选）。
 * icon 可选（模型菜单传品牌图标位）；selected=true 的项右侧渲染 ✓。
 * group 非空 = 该条目为分组头（非交互小节标题，如「任务类型」「审批策略」——
 * 会话配置菜单三组共用一个浮层；其余字段缺省）。 */
export interface ComposerMenuItem {
  value: string;
  title: string;
  desc?: string;
  icon?: ReactNode;
  selected?: boolean;
  group?: string;
}

/** composer 富菜单基座（composer 控件 zcode 化批）：自定义 popover 菜单——触发器
 * pill + 向上弹浮层（composer 贴页底，浮层盖输入区上方，同 zcode 截图形态）。
 * 作为 composer 内所有菜单的可复用基座（模型快切首用；后续控制模式等菜单直接
 * 套用——基座不关心菜单语义，items/onSelect 全部上抛）。交互：点击触发器开关、
 * 点外/Esc 关闭、选中即关并回调。样式全在 .composer-menu*（index.css），深浅
 * 主题走 var(--*) token 自适应。 */
export function ComposerMenu(props: {
  /** 触发器内容（pill 内文本/图标由调用方组装——基座只包按钮壳） */
  trigger: ReactNode;
  triggerTitle?: string;
  items: ComposerMenuItem[];
  onSelect(value: string): void;
  /** 浮层对齐边（贴左/贴右——右簇控件用 right） */
  align?: 'left' | 'right';
  /** 触发器/菜单 testid 锚（测试与 E2E 定位） */
  testid?: string;
  ariaLabel?: string;
}) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement | null>(null);

  // 点外关闭：mousedown 在根外 → 收起（浮层与触发器同根，根内交互不误关）；
  // Esc 任意处收起（popover 通用语义）
  useEffect(() => {
    if (!open) return;
    const onDocDown = (e: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(e.target as Node)) setOpen(false);
    };
    const onDocKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setOpen(false);
    };
    document.addEventListener('mousedown', onDocDown);
    document.addEventListener('keydown', onDocKeyDown);
    return () => {
      document.removeEventListener('mousedown', onDocDown);
      document.removeEventListener('keydown', onDocKeyDown);
    };
  }, [open]);

  return (
    <div className="composer-menu-root" ref={rootRef}>
      <button
        type="button"
        className="composer-menu-trigger"
        data-testid={props.testid ? `${props.testid}-trigger` : undefined}
        title={props.triggerTitle}
        aria-label={props.ariaLabel}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        {props.trigger}
      </button>
      {open ? (
        <div
          className={`composer-menu-pop composer-menu-${props.align === 'right' ? 'right' : 'left'}`}
          role="menu"
          data-testid={props.testid ? `${props.testid}-pop` : undefined}
        >
          {props.items.map((item, idx) =>
            item.group ? (
              <div
                key={`g-${idx}`}
                className="composer-menu-group"
                data-testid={props.testid ? `${props.testid}-group-${item.group}` : undefined}
              >
                {item.group}
              </div>
            ) : (
              <button
                key={item.value}
                type="button"
                role="menuitem"
                aria-checked={item.selected === true}
                className={`composer-menu-item${item.selected ? ' is-selected' : ''}`}
                data-testid={props.testid ? `${props.testid}-item-${item.value || 'default'}` : undefined}
                onClick={() => {
                  setOpen(false);
                  props.onSelect(item.value);
                }}
              >
                <span className="composer-menu-item-icon">{item.icon}</span>
                <span className="composer-menu-item-body">
                  <span className="composer-menu-item-title">{item.title}</span>
                  {item.desc ? <span className="composer-menu-item-desc">{item.desc}</span> : null}
                </span>
                <span className="composer-menu-item-check">
                  {item.selected ? <Icon size={14}>{ICON_CHECK}</Icon> : null}
                </span>
              </button>
            ),
          )}
        </div>
      ) : null}
    </div>
  );
}
