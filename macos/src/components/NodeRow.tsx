// 节点行：状态点 + 名称/备注 + 类型地址 + 带宽 + 延迟 + 启停开关 + 当前标记。
// 整行可点击切换；开关与展开按钮各自 stopPropagation，避免误触。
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

  const handleKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      if (!disabled) onSwitch();
    }
  };

  return (
    <div className="node-item" data-active={active ? "true" : undefined} data-disabled={disabled ? "true" : undefined}>
      <div
        className={cx("row", "node-row")}
        data-active={active ? "true" : undefined}
        role="button"
        tabIndex={0}
        aria-disabled={disabled || busy}
        aria-label={`切换到 ${node.name}`}
        onClick={() => {
          if (!disabled && !busy) onSwitch();
        }}
        onKeyDown={handleKeyDown}
      >
        <span className="node-dot" data-tone={dotTone} />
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
            <span className="node-switch" onClick={(event) => event.stopPropagation()}>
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
