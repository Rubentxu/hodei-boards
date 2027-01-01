// Real-browser probe for the HDB-363 (R11-G) scale measurement.
//
// Opens the board route of a running hodei-boards release server in
// headless Chromium through Playwright and records what the board
// page actually downloads and mounts: every request, resource
// transfer sizes, DOM node count and JS heap after an explicit GC.
//
// Usage:
//   node scripts/hdb363_browser_probe.mjs --url http://127.0.0.1:6420/board --out probe.json
// Optional: --width 1440 --height 900 --settle-ms 750 --timeout-ms 60000
// Playwright resolution: PLAYWRIGHT_MODULE env (module dir), else a plain
// require("playwright") with NODE_PATH set by the caller.

import { createRequire } from "node:module";
import { writeFileSync } from "node:fs";
import { parseArgs } from "node:util";

const { values } = parseArgs({
  options: {
    url: { type: "string" },
    out: { type: "string" },
    width: { type: "string", default: "1440" },
    height: { type: "string", default: "900" },
    "settle-ms": { type: "string", default: "750" },
    "timeout-ms": { type: "string", default: "60000" },
  },
});
if (!values.url || !values.out) {
  console.error("usage: hdb363_browser_probe.mjs --url <url> --out <json>");
  process.exit(2);
}

const require = createRequire(import.meta.url);
let playwright;
if (process.env.PLAYWRIGHT_MODULE) {
  playwright = require(process.env.PLAYWRIGHT_MODULE);
} else {
  playwright = require("playwright");
}
const { chromium } = playwright;

const timeout = Number(values["timeout-ms"]);
const settleMs = Number(values["settle-ms"]);
const width = Number(values.width);
const height = Number(values.height);

const requests = [];
const responses = [];
let browser;
const startedAt = Date.now();
let columnsMs = null;
let firstCardMs = null;

try {
  browser = await chromium.launch({
    headless: true,
    args: ["--no-sandbox", "--enable-precise-memory-info", "--js-flags=--expose-gc"],
  });
  const context = await browser.newContext({ viewport: { width, height } });
  const page = await context.newPage();
  page.on("request", (request) => {
    let path = request.url();
    try {
      const u = new URL(request.url());
      path = u.pathname + u.search;
    } catch {}
    requests.push({
      path,
      method: request.method(),
      resourceType: request.resourceType(),
    });
  });
  page.on("response", async (response) => {
    try {
      const headers = await response.allHeaders();
      const request = response.request();
      let path = response.url();
      try {
        const u = new URL(response.url());
        path = u.pathname + u.search;
      } catch {}
      responses.push({
        path,
        status: response.status(),
        resourceType: request.resourceType(),
        contentLength: headers["content-length"] ? Number(headers["content-length"]) : null,
      });
    } catch {}
  });

  const cdp = await context.newCDPSession(page);
  await cdp.send("Network.enable");
  await cdp.send("Network.setCacheDisabled", { cacheDisabled: true });
  await cdp.send("HeapProfiler.enable");

  const navStart = Date.now();
  await page.goto(values.url, { waitUntil: "load", timeout });
  await page.waitForSelector('[data-testid="board-paged-scroll"]', { timeout });
  columnsMs = Date.now() - navStart;
  try {
    await page.waitForSelector("[data-task-id]", { timeout: 15000 });
    firstCardMs = Date.now() - navStart;
  } catch {
    firstCardMs = null;
  }
  await page.waitForLoadState("networkidle", { timeout });
  await page.waitForTimeout(settleMs);

  // Explicit GC twice, then the live heap and DOM counters.
  await cdp.send("HeapProfiler.collectGarbage");
  await cdp.send("HeapProfiler.collectGarbage");
  const heap = await cdp.send("Runtime.getHeapUsage");
  const domCounters = await cdp.send("Memory.getDOMCounters");

  const dom = await page.evaluate(() => {
    const nav = performance.getEntriesByType("navigation")[0] || {};
    const resources = performance.getEntriesByType("resource").map((entry) => {
      let path = entry.name;
      try {
        const u = new URL(entry.name);
        path = u.pathname + u.search;
      } catch {}
      return {
        path,
        initiatorType: entry.initiatorType,
        transferSize: entry.transferSize,
        encodedBodySize: entry.encodedBodySize,
        decodedBodySize: entry.decodedBodySize,
        durationMs: entry.duration,
      };
    });
    return {
      domNodes: document.getElementsByTagName("*").length,
      taskCards: document.querySelectorAll("[data-task-id]").length,
      columns: document.querySelectorAll('[data-testid="board-paged-scroll"]').length,
      bodyTextLength: document.body ? document.body.innerText.length : 0,
      navigation: {
        transferSize: nav.transferSize || 0,
        encodedBodySize: nav.encodedBodySize || 0,
        decodedBodySize: nav.decodedBodySize || 0,
        domContentLoadedEventEndMs: nav.domContentLoadedEventEnd || 0,
        loadEventEndMs: nav.loadEventEnd || 0,
      },
      resources,
    };
  });

  const resourceTransfer = dom.resources.reduce((sum, r) => sum + (r.transferSize || 0), 0);
  const navTransfer = dom.navigation.transferSize || 0;
  const apiRequests = requests.filter((r) => r.path.startsWith("/api/"));
  const dataApiRequests = requests.filter((r) => /^\/api\/(tasks|search)(\?|$)/.test(r.path));

  const result = {
    url: values.url,
    viewport: { width, height },
    browser: browser.version(),
    timingMs: {
      gotoToColumns: columnsMs,
      gotoToFirstCard: firstCardMs,
      gotoToSettled: Date.now() - navStart,
    },
    requests,
    apiRequests,
    fullCorpusApiRequests: dataApiRequests,
    responses,
    transfer: {
      navigationBytes: navTransfer,
      resourceBytes: resourceTransfer,
      totalBytes: navTransfer + resourceTransfer,
      apiResponseBytes: responses
        .filter((r) => r.path.startsWith("/api/") && typeof r.contentLength === "number")
        .reduce((sum, r) => sum + r.contentLength, 0),
      apiTransferBytes: dom.resources
        .filter((r) => r.path.startsWith("/api/"))
        .reduce((sum, r) => sum + (r.transferSize || 0), 0),
      staticShellBytes:
        navTransfer +
        dom.resources
          .filter((r) => !r.path.startsWith("/api/"))
          .reduce((sum, r) => sum + (r.transferSize || 0), 0),
    },
    dom: {
      domNodes: dom.domNodes,
      taskCards: dom.taskCards,
      columns: dom.columns,
      bodyTextLength: dom.bodyTextLength,
      cdpCounters: {
        documents: domCounters.documents,
        nodes: domCounters.nodes,
        jsEventListeners: domCounters.jsEventListeners,
      },
    },
    jsHeap: {
      usedBytes: heap.usedSize,
      totalBytes: heap.totalSize,
      embedderConsumedBytes: heap.embedderHeapUsedSize ?? null,
    },
    resources: dom.resources,
    wallMs: Date.now() - startedAt,
    ok: true,
  };
  writeFileSync(values.out, JSON.stringify(result, null, 2) + "\n");
  console.log(JSON.stringify({ ok: true, out: values.out, totalBytes: result.transfer.totalBytes, domNodes: result.dom.domNodes, heapUsedBytes: result.jsHeap.usedBytes }));
} catch (error) {
  const failure = {
    url: values.url,
    ok: false,
    error: String(error && error.stack ? error.stack : error),
    requests,
    wallMs: Date.now() - startedAt,
  };
  writeFileSync(values.out, JSON.stringify(failure, null, 2) + "\n");
  console.error(JSON.stringify({ ok: false, error: failure.error }));
  process.exitCode = 1;
} finally {
  if (browser) await browser.close().catch(() => {});
}
