// 节点行：状态点 + 名称/备注 + 类型地址 + 带宽 + 延迟 + 启停开关 + 当前标记。
// 整行可点击切换；开关与展开按钮各自独立，不嵌在行的按钮里。
// 结构（review3 M5）：行本身不是 button，行首铺一个绝对定位的透明按钮承接整行点击，
// 内容浮在它上面（pointer-events:none），开关/展开再单独恢复 pointer-events。
// 这样读屏读到的是行文本，Tab 顺序是「切换行 → 开关 → 展开」。
import { ChevronDown, Check } from "lucide-react";
import type { Node } from "@/lib/types";
import { cx, delayTone } from "@/lib/format";
import { DelayPill, Switch } from "./primitives";

interface NodeRowProps {
  node: Node;
  active: boolean;
  delay: number | null;
  /** 测速进行中 */
  pending?: boolean;
  /** 切换/启停请求进行中 */
  busy?: boolean;
  onSwitch: () => void;
  onToggleEnabled?: (enabled: boolean) => void;
  expanded?: boolean;
  onExpand?: () => void;
  detail?: React.ReactNode;
}

export function NodeRow({
  node,
  active,
  delay,
  pending,
  busy,
  onSwitch,
  onToggleEnabled,
  expanded,
  onExpand,
  detail,
}: NodeRowProps) {
  const tone = delayTone(delay);
  const disabled = node.disabled;
  // 状态点优先表达「是否可用」：停用=灰，当前出口=绿，已启用未测速=蓝，其余按延迟色阶。
  const dotTone = disabled ? "muted" : active ? "ok" : delay == null ? "good" : tone;

  return (
    <div className="node-item" data-active={active ? "true" : undefined} data-disabled={disabled ? "true" : undefined}>
      <div className={cx("row", "node-row")} data-active={active ? "true" : undefined}>
        <button
          type="button"
          className="node-row-hit"
          aria-label={`切换到 ${node.name}：${node.type} · ${node.server}:${node.port}`}
          aria-disabled={disabled || busy}
          aria-current={active ? "true" : undefined}
          onClick={() => {
            if (!disabled && !busy) onSwitch();
          }}
        />
        <span className="node-dot" data-tone={dotTone} aria-hidden="true" />
        <div className="row-main">
          <div className="row-title-line">
            <span className="row-title">{node.name}</span>
            {node.remark && <span className="node-remark">{node.remark}</span>}
          </div>
          <div className="row-sub">
            {node.type} · {node.server}:{node.port}
          </div>
        </div>

        <div className="row-trail">
          {node.down_mbps != null && (
            <span className="node-bw mono" title={`下行带宽上限 ${node.down_mbps} Mbps`}>
              {Math.round(node.down_mbps)} Mbps
            </span>
          )}
          {delay == null && !pending ? (
            <span className="node-delay-empty" title="还没有测速结果">未测速</span>
          ) : (
            <DelayPill delay={delay} pending={pending} />
          )}
          {onToggleEnabled && (
            <span className="node-switch">
              <Switch
                checked={!node.disabled}
                disabled={busy}
                label={`启用 ${node.name}`}
                onChange={(checked) => onToggleEnabled(checked)}
              />
            </span>
          )}
          {active ? (
            <span className="node-active" title="当前出口">
              <Check aria-hidden="true" />
              <span className="sr-only">当前出口</span>
            </span>
          ) : (
            onExpand && (
              <button
                type="button"
                className="btn btn-icon btn-ghost node-expand"
                aria-label={expanded ? "收起详情" : "展开详情"}
                aria-expanded={expanded}
                onClick={(event) => {
                  event.stopPropagation();
                  onExpand();
                }}
              >
                <ChevronDown aria-hidden="true" data-open={expanded ? "true" : undefined} />
              </button>
            )
          )}
        </div>
      </div>
      {expanded && detail != null && <div className="node-detail">{detail}</div>}
    </div>
  );
}
