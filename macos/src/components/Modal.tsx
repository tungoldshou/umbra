// 模态：用于节点详情、规则添加、助手安装等确认/表单场景。
// 渲染到 body（避免被 .page 的滚动裁剪），Esc 关闭，背景点击关闭。
// 焦点契约（review3 A 2.1.1 / 2.4.3）：打开时记下原焦点并移到第一个可交互元素，
// Tab/Shift+Tab 在面板内循环，关闭后焦点还给打开它的元素；标题用 useId 绑定 aria-labelledby。
import { useEffect, useId, useRef } from "react";
import { createPortal } from "react-dom";
import { AnimatePresence, motion } from "framer-motion";
import { X } from "lucide-react";
import { useMotionReduced } from "@/lib/hooks";

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

interface ModalProps {
  open: boolean;
  onClose: () => void;
  title: React.ReactNode;
  subtitle?: React.ReactNode;
  children: React.ReactNode;
  footer?: React.ReactNode;
  /** 内容区宽度，默认 480 */
  width?: number;
}

export function Modal({ open, onClose, title, subtitle, children, footer, width = 480 }: ModalProps) {
  const reduced = useMotionReduced();
  const titleId = useId();
  const panelRef = useRef<HTMLDivElement | null>(null);
  const restoreRef = useRef<HTMLElement | null>(null);
  // 父组件通常传内联箭头函数，onClose 每次渲染都是新引用；
  // 放进 ref 才能让下面的焦点管理只在 open 变化时跑一次。
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useEffect(() => {
    if (!open) return;
    const focusables = () => Array.from(panelRef.current?.querySelectorAll<HTMLElement>(FOCUSABLE) ?? []);
    const restore = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    restoreRef.current = restore;

    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        onCloseRef.current();
        return;
      }
      if (event.key !== "Tab") return;
      const items = focusables();
      const panel = panelRef.current;
      if (!panel) return;
      if (items.length === 0) {
        event.preventDefault();
        panel.focus();
        return;
      }
      const first = items[0];
      const last = items[items.length - 1];
      const active = document.activeElement;
      const inside = active instanceof Node && panel.contains(active);
      if (event.shiftKey) {
        if (!inside || active === first || active === panel) {
          event.preventDefault();
          last.focus();
        }
      } else if (!inside || active === last) {
        event.preventDefault();
        first.focus();
      }
    };

    document.addEventListener("keydown", onKey);
    // 首焦点：面板里第一个可交互元素（通常就是关闭按钮或首个输入框）。
    const timer = window.setTimeout(() => {
      (focusables()[0] ?? panelRef.current)?.focus();
    }, 0);
    return () => {
      document.removeEventListener("keydown", onKey);
      window.clearTimeout(timer);
      restore?.focus();
    };
  }, [open]);

  return createPortal(
    <AnimatePresence>
      {open && (
        <motion.div
          className="modal-backdrop"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: reduced ? 0 : 0.16 }}
          onMouseDown={(event) => {
            if (event.target === event.currentTarget) onClose();
          }}
        >
          <motion.div
            ref={panelRef}
            className="modal"
            style={{ width }}
            role="dialog"
            aria-modal="true"
            aria-labelledby={titleId}
            tabIndex={-1}
            initial={{ opacity: 0, y: reduced ? 0 : 10, scale: reduced ? 1 : 0.985 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: reduced ? 0 : 6, scale: reduced ? 1 : 0.99 }}
            transition={{ duration: reduced ? 0 : 0.18, ease: [0.22, 0.8, 0.24, 1] }}
          >
            <div className="modal-hd">
              <div className="modal-hd-main">
                <div className="modal-title" id={titleId}>
                  {title}
                </div>
                {subtitle != null && <div className="modal-sub">{subtitle}</div>}
              </div>
              <button type="button" className="btn btn-icon btn-ghost" aria-label="关闭" onClick={onClose}>
                <X aria-hidden="true" />
              </button>
            </div>
            {/* 可滚动区域必须可聚焦，否则键盘用户没法滚动内容（review3 M1） */}
            <div className="modal-body scroll" tabIndex={0} role="region" aria-label="内容">
              {children}
            </div>
            {footer != null && <div className="modal-foot">{footer}</div>}
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>,
    document.body,
  );
}
