// 表单字段组件（批5-1 收敛后余量）：Field 是十管理页弹窗表单的 label+hint 容器。
// 批5-2 随 Form 迁移退役（Field → Form.Item）。
// 已退役：Modal/ErrorBanner（页面直用 antd Modal/Alert）、ListPlaceholder/InfoTip
// （零消费删除）。
import type { ReactNode } from 'react';

/** 表单字段：label + 控件 + 可选说明。 */
export function Field(props: { label: string; htmlFor?: string; hint?: string; children: ReactNode }) {
  return (
    <div className="space-y-1.5">
      <label className="field-label" htmlFor={props.htmlFor}>
        {props.label}
      </label>
      {props.children}
      {props.hint ? <p className="text-sm leading-normal text-[var(--muted)]">{props.hint}</p> : null}
    </div>
  );
}
