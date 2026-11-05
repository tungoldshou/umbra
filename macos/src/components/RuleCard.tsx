// 分流规则条目：单行域名 + hover/聚焦时出现的删除按钮（列表标题已表明代理或直连）。
// 删除按钮不做 display:none，只用透明度隐藏，保证键盘仍能 Tab 到并在 focus 时显形。
import { Trash2 } from "lucide-react";

interface RuleCardProps {
  domain: string;
  onRemove?: () => void;
  busy?: boolean;
}

export function RuleCard({ domain, onRemove, busy }: RuleCardProps) {
  return (
    <div className="rule-item">
      <span className="rule-domain" title={domain}>
        {domain}
      </span>
      {onRemove && (
        <button
          type="button"
          className="btn btn-icon btn-sm btn-ghost rule-remove"
          aria-label={`移除 ${domain}`}
          title={`移除 ${domain}`}
          disabled={busy}
          onClick={onRemove}
        >
          <Trash2 aria-hidden="true" />
        </button>
      )}
    </div>
  );
}
