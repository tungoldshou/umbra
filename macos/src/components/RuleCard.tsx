// 分流规则卡：一个域名一行，左侧标明去向（代理/直连），右侧可移除。
import { Globe2, Trash2 } from "lucide-react";
import { cx } from "@/lib/format";

interface RuleCardProps {
  domain: string;
  kind: "proxy" | "direct";
  onRemove?: () => void;
  busy?: boolean;
}

export function RuleCard({ domain, kind, onRemove, busy }: RuleCardProps) {
  return (
    <div className="rule-card">
      <span className={cx("chip", kind === "proxy" && "chip-accent")}>{kind === "proxy" ? "PROXY" : "DIRECT"}</span>
      <Globe2 aria-hidden="true" className="rule-icon" />
      <span className="rule-domain" title={domain}>
        {domain}
      </span>
      {onRemove && (
        <button
          type="button"
          className="btn btn-icon btn-ghost rule-remove"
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
