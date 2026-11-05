// 用 CDP 给浏览器 mock 截图（真实时间、真实布局，不用 --virtual-time-budget）。
// 背景：CLI 的 --screenshot + --virtual-time-budget 会让主题 effect 与
// ResizeObserver 的量测来不及提交（浅色图实际是深色、图表停在初始高度）。
// 用法：node scripts/shot-cdp.mjs <url> <out.png> [宽] [高]
// 由 scripts/shot.sh 调用，一般不用直接跑。
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const [, , url, out, wStr = "1160", hStr = "760"] = process.argv;
const width = Number(wStr);
const height = Number(hStr);
const CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const port = 9350 + Math.floor(Math.random() * 60);
const profile = mkdtempSync(join(tmpdir(), "chrome-cdp-"));
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const chrome = spawn(
  CHROME,
  [
    "--headless=new",
    "--disable-gpu",
    "--hide-scrollbars",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-extensions",
    "--force-color-profile=srgb",
    `--remote-debugging-port=${port}`,
    `--user-data-dir=${profile}`,
    "about:blank",
  ],
  { stdio: "ignore" },
);

const cleanup = () => {
  try {
    chrome.kill();
  } catch {
    /* 已经退出 */
  }
  try {
    rmSync(profile, { recursive: true, force: true });
  } catch {
    /* 临时目录可能被系统清理 */
  }
};

let ws;
try {
  // 等 DevTools 端口就绪
  let page = null;
  for (let i = 0; i < 80 && !page; i += 1) {
    await sleep(150);
    try {
      const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
      page = targets.find((t) => t.type === "page") ?? null;
    } catch {
      /* 端口还没起来 */
    }
  }
  if (!page) throw new Error("CDP: 没找到 page target");

  ws = new WebSocket(page.webSocketDebuggerUrl);
  let id = 0;
  const pending = new Map();
  ws.onmessage = (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.id && pending.has(msg.id)) {
      pending.get(msg.id)(msg);
      pending.delete(msg.id);
    }
  };
  await new Promise((resolve, reject) => {
    ws.onopen = resolve;
    ws.onerror = reject;
  });
  const send = (method, params) =>
    new Promise((resolve) => {
      const mid = ++id;
      pending.set(mid, resolve);
      ws.send(JSON.stringify({ id: mid, method, params }));
    });

  await send("Page.enable", {});
  await send("Emulation.setDeviceMetricsOverride", {
    width,
    height,
    deviceScaleFactor: 2,
    mobile: false,
  });
  await send("Page.navigate", { url });

  // 等 load + 字体 + 两帧渲染；mock 数据是同步生成的，剩下只是 React effect 落地
  for (let i = 0; i < 60; i += 1) {
    await sleep(100);
    const res = await send("Runtime.evaluate", {
      expression: "document.readyState",
      returnByValue: true,
    });
    if (res.result?.result?.value === "complete") break;
  }
  await send("Runtime.evaluate", {
    expression: "document.fonts.ready.then(() => true)",
    awaitPromise: true,
    returnByValue: true,
  });
  await sleep(1200);

  const shot = await send("Page.captureScreenshot", { format: "png" });
  if (!shot.result?.data) throw new Error("CDP: 截图失败");
  writeFileSync(out, Buffer.from(shot.result.data, "base64"));
  console.log(out, `${width}x${height}@2x`);
} catch (error) {
  console.error(String(error?.message ?? error));
  process.exitCode = 1;
} finally {
  try {
    ws?.close();
  } catch {
    /* 连接已经断开 */
  }
  cleanup();
}
