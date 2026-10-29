// 模态：用于节点详情、规则添加、助手安装等确认/表单场景。
// 渲染到 body（避免被 .page 的滚动裁剪），Esc 关闭，背景点击关闭。
import { useEffect, useRef } from "react";
import { createPortal } from "react-dom";
import { AnimatePresence, motion } from "framer-motion";
import { X } from "lucide-react";
import { useMotionReduced } from "@/lib/hooks";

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
  const panelRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    };
    document.addEventListener("keydown", onKey);
    const timer = window.setTimeout(() => panelRef.current?.focus(), 0);
    return () => {
      document.removeEventListener("keydown", onKey);
      window.clearTimeout(timer);
    };
  }, [open, onClose]);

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
            tabIndex={-1}
            initial={{ opacity: 0, y: reduced ? 0 : 10, scale: reduced ? 1 : 0.985 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: reduced ? 0 : 6, scale: reduced ? 1 : 0.99 }}
            transition={{ duration: reduced ? 0 : 0.18, ease: [0.22, 0.8, 0.24, 1] }}
          >
            <div className="modal-hd">
              <div className="modal-hd-main">
                <div className="modal-title">{title}</div>
                {subtitle != null && <div className="modal-sub">{subtitle}</div>}
              </div>
              <button type="button" className="btn btn-icon btn-ghost" aria-label="关闭" onClick={onClose}>
                <X aria-hidden="true" />
              </button>
            </div>
            <div className="modal-body scroll">{children}</div>
            {footer != null && <div className="modal-foot">{footer}</div>}
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>,
    document.body,
  );
}
