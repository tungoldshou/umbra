// format 工具的单测：数值格式化直接决定界面观感，边界要锁住。
import { describe, expect, it } from "vitest";
import {
  clamp,
  cx,
  delayTone,
  formatBytes,
  formatClock,
  formatCount,
  formatDuration,
  formatRate,
  formatRateParts,
  formatRelative,
  formatTimeShort,
} from "./format";

describe("formatBytes", () => {
  it("处理零、负数与非有限值", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(-1)).toBe("0 B");
    expect(formatBytes(Number.NaN)).toBe("0 B");
    expect(formatBytes(Number.POSITIVE_INFINITY)).toBe("0 B");
  });

  it("按 1024 进制进位", () => {
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1024)).toBe("1.0 KB");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(1024 * 1024)).toBe("1.0 MB");
    expect(formatBytes(1024 ** 3)).toBe("1.0 GB");
    expect(formatBytes(1024 ** 4)).toBe("1.0 TB");
  });

  it("大数值自动减少小数位", () => {
    expect(formatBytes(15.5 * 1024)).toBe("15.5 KB");
    expect(formatBytes(150.4 * 1024 * 1024)).toBe("150 MB");
  });

  it("支持自定义小数位（仅小于 10 时生效）", () => {
    expect(formatBytes(1536, 2)).toBe("1.50 KB");
    expect(formatBytes(1536, 0)).toBe("2 KB");
  });
});

describe("formatRate / formatRateParts", () => {
  it("拼接每秒单位", () => {
    expect(formatRate(1024 * 1024)).toBe("1.0 MB/s");
    expect(formatRate(0)).toBe("0 B/s");
  });

  it("拆分数值与单位供大号排版", () => {
    expect(formatRateParts(1024 * 1024 * 2)).toEqual({ value: "2.0", unit: "MB" });
    expect(formatRateParts(512)).toEqual({ value: "512", unit: "B" });
    expect(formatRateParts(0)).toEqual({ value: "0", unit: "B" });
  });
});

describe("formatCount", () => {
  it("千分位与取整", () => {
    expect(formatCount(0)).toBe("0");
    expect(formatCount(8)).toBe("8");
    expect(formatCount(12345)).toBe("12,345");
    expect(formatCount(1234.6)).toBe("1,235");
    expect(formatCount(Number.NaN)).toBe("0");
  });
});

describe("formatDuration", () => {
  it("空值返回占位符", () => {
    expect(formatDuration(null)).toBe("—");
    expect(formatDuration(undefined)).toBe("—");
    expect(formatDuration(-5)).toBe("—");
    expect(formatDuration(Number.NaN)).toBe("—");
  });

  it("按天 / 小时 / 分 / 秒分级", () => {
    expect(formatDuration(0)).toBe("0 秒");
    expect(formatDuration(59)).toBe("59 秒");
    expect(formatDuration(60)).toBe("1 分");
    expect(formatDuration(3599)).toBe("59 分");
    expect(formatDuration(3600)).toBe("1 小时 0 分");
    expect(formatDuration(3661)).toBe("1 小时 1 分");
    expect(formatDuration(86400)).toBe("1 天 0 小时");
    expect(formatDuration(86400 * 2 + 3600 * 5)).toBe("2 天 5 小时");
  });
});

describe("时间格式化", () => {
  const local = new Date(2026, 0, 2, 3, 4, 5, 678);
  const iso = local.toISOString();

  it("formatClock 输出 HH:MM:SS", () => {
    expect(formatClock(iso)).toBe("03:04:05");
    expect(formatClock(null)).toBe("—");
    expect(formatClock("not-a-date")).toBe("—");
  });

  it("formatTimeShort 输出 HH:MM", () => {
    expect(formatTimeShort(iso)).toBe("03:04");
    expect(formatTimeShort(undefined)).toBe("—");
  });

  it("formatRelative 输出相对时间", () => {
    const now = local.getTime();
    expect(formatRelative(iso, now)).toBe("刚刚");
    expect(formatRelative(iso, now + 30_000)).toBe("刚刚");
    expect(formatRelative(iso, now + 5 * 60_000)).toBe("5 分钟前");
    expect(formatRelative(iso, now + 3 * 3_600_000)).toBe("3 小时前");
    expect(formatRelative(iso, now + 2 * 86_400_000)).toBe("2 天前");
    expect(formatRelative(null, now)).toBe("—");
  });
});

describe("delayTone", () => {
  it("按延迟分档（完整握手口径，≈3×RTT）", () => {
    expect(delayTone(0)).toBe("ok");
    expect(delayTone(249)).toBe("ok");
    expect(delayTone(250)).toBe("good");
    expect(delayTone(449)).toBe("good");
    expect(delayTone(450)).toBe("warn");
    expect(delayTone(799)).toBe("warn");
    expect(delayTone(800)).toBe("danger");
    expect(delayTone(1200)).toBe("danger");
  });

  it("洛杉矶线路 ~390ms 属于正常值，不判红", () => {
    expect(delayTone(392)).toBe("good");
    expect(delayTone(414)).toBe("good");
  });

  it("无延迟视为未测速", () => {
    expect(delayTone(null)).toBe("muted");
    expect(delayTone(undefined)).toBe("muted");
    expect(delayTone(Number.NaN)).toBe("muted");
  });
});

describe("clamp / cx", () => {
  it("clamp 收敛到区间内", () => {
    expect(clamp(5, 0, 10)).toBe(5);
    expect(clamp(-5, 0, 10)).toBe(0);
    expect(clamp(50, 0, 10)).toBe(10);
  });

  it("cx 过滤空值后拼接", () => {
    expect(cx("a", false, null, undefined, "b")).toBe("a b");
    expect(cx()).toBe("");
  });
});
