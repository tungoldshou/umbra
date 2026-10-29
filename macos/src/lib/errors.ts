// 后端错误统一归一化 + toast 展示。Rust 侧返回 {code,message,hint}，
// mock / invoke 失败时可能只是字符串，这里一并兜住。
import { toast } from "sonner";
import type { AppError } from "./types";

export function toAppError(error: unknown): AppError {
  if (typeof error === "string") {
    return { code: "error", message: error.trim() || "操作失败", hint: null };
  }
  if (error && typeof error === "object") {
    const obj = error as Record<string, unknown>;
    const rawMessage = obj.message ?? obj.error ?? obj.msg;
    const message = typeof rawMessage === "string" && rawMessage.trim() ? rawMessage.trim() : "操作失败";
    return {
      code: typeof obj.code === "string" ? obj.code : "error",
      message,
      hint: typeof obj.hint === "string" && obj.hint.trim() ? obj.hint.trim() : null,
    };
  }
  return { code: "error", message: "操作失败", hint: null };
}

/** 统一错误 toast；返回归一化后的错误，方便调用方记录。 */
export function toastError(error: unknown, fallback?: string): AppError {
  const err = toAppError(error);
  const description = err.hint ?? fallback;
  toast.error(err.message, description ? { description } : undefined);
  return err;
}

export function toastOk(message: string, description?: string): void {
  toast.success(message, description ? { description } : undefined);
}

export function toastInfo(message: string, description?: string): void {
  toast(message, description ? { description } : undefined);
}

/** 特权助手缺失/被拒时给出安装引导。 */
export function looksLikeHelperError(message: string): boolean {
  return /helper|助手|forbidden|permission|socket|未安装|拒绝/i.test(message);
}
