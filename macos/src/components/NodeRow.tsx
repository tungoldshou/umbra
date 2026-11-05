// 节点行（v0.4 表格形态）：状态点 / 名称 + 备注 / 类型 / 服务器 / 带宽 / 延迟 / 启用 / 详情。
// 整行点击展开详情（鼠标快捷），右侧展开按钮是键盘可达入口；开关与展开各自 stopPropagation，
// 避免点开关时连带收起/展开。展开行用 td colSpan 铺满，内容由页面通过 detail 传入。
import type { ReactNode } from "react";
import { Check, ChevronDown } from "lucide-react";
import type { Node } from "@/lib/types";
import { delayTone } from "@/lib/format";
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
  detail?: ReactNode;
}

export function NodeRow({
  node,
  active,
  delay,
  pending,
  busy,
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
    <>
      <tr
        className="nd-row"
        data-active={active ? "true" : undefined}
        data-disabled={disabled ? "true" : undefined}
        data-open={expanded ? "true" : undefined}
        onClick={onExpand}
      >
        <td className="nd-cell-dot">
          <span className="node-dot" data-tone={dotTone} aria-hidden="true" />
        </td>

        <td className="nd-cell-name">
          <span className="nd-name-wrap">
            {active && <Check className="nd-check" aria-hidden="true" />}
            <span className="nd-name" title={node.name}>
              {node.name}
            </span>
            {node.remark && (
              <span className="nd-remark" title={node.remark}>
                {node.remark}
              </span>
            )}
          </span>
        </td>

        <td className="nd-cell-type" title={node.type}>
          {node.type}
        </td>

        <td className="nd-cell-server" title={`${node.server}:${node.port}`}>
          <span className="mono">
            {node.server}:{node.port}
          </span>
        </td>

        <td className="nd-cell-bw right mono" title={node.down_mbps != null ? `下行带宽上限 ${node.down_mbps} Mbps` : "未声明带宽"}>
          {node.down_mbps != null ? `${Math.round(node.down_mbps)} Mbps` : "—"}
        </td>

        <td className="nd-cell-delay right">
          <DelayPill delay={delay} pending={pending} title={delay == null ? "还没有测速结果" : `完整握手 ${delay} ms`} />
        </td>

        <td className="nd-cell-switch">
          {onToggleEnabled && (
            <span className="nd-switch" onClick={(event) => event.stopPropagation()}>
              <Switch
                checked={!node.disabled}
                disabled={busy}
                label={`启用 ${node.name}`}
                onChange={(checked) => onToggleEnabled(checked)}
              />
            </span>
          )}
        </td>

        <td className="nd-cell-more">
          {onExpand && (
            <button
              type="button"
              className="btn btn-icon btn-ghost btn-sm nd-expand"
              aria-label={`${expanded ? "收起" : "展开"} ${node.name} 详情`}
              aria-expanded={expanded ? true : false}
              onClick={(event) => {
                event.stopPropagation();
                onExpand();
              }}
            >
              <ChevronDown aria-hidden="true" className="nd-chevron" data-open={expanded ? "true" : undefined} />
            </button>
          )}
        </td>
      </tr>

      {expanded && detail != null && (
        <tr className="nd-detail-row">
          <td className="nd-detail-cell" colSpan={8}>
            {detail}
          </td>
        </tr>
      )}
    </>
  );
}
