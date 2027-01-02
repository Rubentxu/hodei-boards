// Real-browser probe for HDB-373 (local-first web client budgets).
//
// Extends the HDB-363 probe seam (scripts/hdb363_browser_probe.mjs):
// opens the board route of a running hodei-boards server in headless
// Chromium through Playwright and records, per viewport, the initial
// JavaScript bytes, LCP, an INP approximation from event-timing
// entries around a real click, and any bare /api/tasks or /api/search
// requests (no query string). It then registers the service worker
// checks, cuts the network with context.setOffline(true), reloads,
// and reports whether the cached shell boots and whether the
// IndexedDB replica (hodei-boards-replica) holds task rows.
//
// Usage:
//   node scripts/hdb373_browser_probe.mjs --url http://127.0.0.1:6420/board --out probe.json
// Optional: --mobile (390x844 touch) --timeout-ms 60000
// Playwright resolution: PLAYWRIGHT_MODULE env (module dir), else a
// plain require("playwright") with NODE_PATH set by the caller.
//
// Budgets (declared by HDB-373 AC#3 before measuring): initial
// JavaScript <= 2 MiB per route, LCP <= 2.5 s, INP <= 200 ms. The
// verdicts below are measurements, not pass claims. Since HDB-437
// the bundle is split per route: `jsInitial*` is snapshotted BEFORE
// the probe's own click (the interaction may lazy-load the task
// panel chunk, which is not initial JS), and `jsAfterInteraction`
// reports the post-click total separately. INP here is the max
// event-timing duration observed for the probe's own click, an
// approximation of the lab INP metric. The observers must use
// `durationThreshold: 0`: Chrome's default 104 ms threshold filters
// out every interaction this fast probe performs, which is what
// made INP come back null in HDB-373 — not the headless build:
// both the full Chromium and the headless shell deliver entries
// once the threshold is 0 (verified in HDB-437). A null INP with
// `inpEventCount: 0` means no event was captured, not a measurement.

import { createRequire } from "node:module";
import { writeFileSync } from "node:fs";
import { parseArgs } from "node:util";

const { values } = parseArgs({
	options: {
		url: { type: "string" },
		out: { type: "string" },
		mobile: { type: "boolean", default: false },
		"timeout-ms": { type: "string", default: "60000" },
	},
});
if (!values.url || !values.out) {
	console.error("usage: hdb373_browser_probe.mjs --url <url> --out <json> [--mobile]");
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
const BUDGETS = { jsInitialBytesMax: 2 * 1024 * 1024, lcpMsMax: 2500, inpMsMax: 200 };

const requests = [];
const startedAt = Date.now();
let browser;

async function probePage(page, context) {
	const navStart = Date.now();
	await page.goto(values.url, { waitUntil: "load", timeout });
	await page.waitForSelector('[data-testid="board-paged-scroll"], [data-task-id]', { timeout });
	await page.waitForLoadState("networkidle", { timeout }).catch(() => {});
	await page.waitForTimeout(500);

	// HDB-437: snapshot resources BEFORE our own click. With the
	// split bundle the click can lazy-load the task panel chunk;
	// that is interaction JS, not initial JS for this route.
	const snapshotResources = () =>
		page.evaluate(() => {
			return performance.getEntriesByType("resource").map((entry) => {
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
				};
			});
		});
	const scriptSums = (resources) => ({
		transfer: resources
			.filter((r) => r.initiatorType === "script")
			.reduce((sum, r) => sum + (r.transferSize || r.decodedBodySize || 0), 0),
		decoded: resources
			.filter((r) => r.initiatorType === "script")
			.reduce((sum, r) => sum + (r.decodedBodySize || 0), 0),
	});
	const preClickResources = await snapshotResources().catch(() => []);
	const preClick = scriptSums(preClickResources);

	// INP approximation: one real click on the first card (or board).
	let inpMs = null;
	let inpEventCount = 0;
	try {
		await page.evaluate(() => {
			window.__hdb373EventTiming = [];
			try {
				const observer = new PerformanceObserver((list) => {
					for (const entry of list.getEntries()) window.__hdb373EventTiming.push(entry.duration);
				});
				observer.observe({ type: "event", buffered: true, durationThreshold: 0 });
			} catch {}
		});
		const card = await page.locator("[data-task-id]").first();
		if ((await card.count()) > 0) {
			await card.click({ timeout: 5000, force: true }).catch(() => {});
		} else {
			await page.locator('[data-testid="board-paged-scroll"]').click({ timeout: 5000, force: true }).catch(() => {});
		}
		await page.waitForTimeout(1200);
		const inpSample = await page.evaluate(() => {
			const durations = window.__hdb373EventTiming ?? [];
			return {
				maxMs: durations.length ? Math.max(...durations) : null,
				count: durations.length,
			};
		});
		inpMs = inpSample.maxMs;
		inpEventCount = inpSample.count;
	} catch {}

	const metrics = await page.evaluate(() => {
		const lcpEntries = performance.getEntriesByType("largest-contentful-paint");
		const entryLcp = lcpEntries.length ? lcpEntries[lcpEntries.length - 1].startTime : null;
		const lcp = window.__hdb373LcpMs ?? entryLcp;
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
			};
		});
		return { lcpMs: lcp, resources, taskCards: document.querySelectorAll("[data-task-id]").length };
	});

	// Initial JS is the pre-click snapshot (HDB-437); the post-click
	// resource list is reported separately as interaction JS.
	const jsInitialBytes = preClick.transfer;
	const jsDecodedBytes = preClick.decoded;
	const jsAfterInteractionDecodedBytes = scriptSums(metrics.resources).decoded;

	// Service worker + caches after first load (registration is async).
	await page.waitForTimeout(1500);
	const swState = await page.evaluate(async () => {
		const registrations = await navigator.serviceWorker.getRegistrations().catch(() => []);
		return {
			registrations: registrations.length,
			active: registrations.filter((r) => r.active).length,
			caches: await caches.keys().catch(() => []),
		};
	});

	// Offline reload through the service worker + replica sizes.
	await context.setOffline(true);
	let offline = { reloadOk: false, bodyTextLength: 0, dbNames: [], replicaTaskRows: null };
	try {
		await page.reload({ waitUntil: "load", timeout });
		await page.waitForTimeout(2500);
		offline = await page.evaluate(async () => {
			let dbNames = [];
			try {
				dbNames = (await indexedDB.databases()).map((db) => db.name);
			} catch {}
			let replicaTaskRows = null;
			if (dbNames.includes("hodei-boards-replica")) {
				replicaTaskRows = await new Promise((resolve) => {
					const open = indexedDB.open("hodei-boards-replica");
					open.onerror = () => resolve(null);
					open.onsuccess = () => {
						const db = open.result;
						try {
							const tx = db.transaction("kv", "readonly");
							let count = 0;
							const cursorReq = tx.objectStore("kv").openCursor();
							cursorReq.onsuccess = () => {
								const cursor = cursorReq.result;
								if (cursor) {
									if (String(cursor.key).startsWith("task:")) count += 1;
									cursor.continue();
								} else resolve(count);
							};
							cursorReq.onerror = () => resolve(null);
						} catch {
							resolve(null);
						}
					};
				});
			}
			return {
				reloadOk: true,
				bodyTextLength: document.body ? document.body.innerText.length : 0,
				dbNames,
				replicaTaskRows,
			};
		});
	} catch (error) {
		offline.error = String(error).slice(0, 500);
	}
	await context.setOffline(false);

	const bareApiRequests = requests.filter((r) => r.path === "/api/tasks" || r.path === "/api/search");
	return {
		viewport: values.mobile ? "mobile-390x844" : "desktop",
		wallMs: Date.now() - navStart,
		taskCards: metrics.taskCards,
		jsInitialTransferBytes: jsInitialBytes,
		jsInitialDecodedBytes: jsDecodedBytes,
		jsAfterInteractionDecodedBytes,
		lcpMs: metrics.lcpMs,
		inpApproxMs: inpMs,
		inpEventCount,
		bareApiRequests,
		serviceWorker: swState,
		offline,
		budgets: {
			jsInitialDecodedBytesMax: BUDGETS.jsInitialBytesMax,
			jsWithinBudget: jsDecodedBytes <= BUDGETS.jsInitialBytesMax,
			lcpMsMax: BUDGETS.lcpMsMax,
			lcpWithinBudget: metrics.lcpMs === null ? null : metrics.lcpMs <= BUDGETS.lcpMsMax,
			inpMsMax: BUDGETS.inpMsMax,
			inpWithinBudget: inpMs === null ? null : inpMs <= BUDGETS.inpMsMax,
		},
		resources: metrics.resources,
	};
}

try {
	browser = await chromium.launch({
		headless: true,
		// PLAYWRIGHT_CHROMIUM_PATH pins a cached browser build when the
		// resolved Playwright expects a revision that is not installed.
		...(process.env.PLAYWRIGHT_CHROMIUM_PATH ? { executablePath: process.env.PLAYWRIGHT_CHROMIUM_PATH } : {}),
		args: ["--no-sandbox", "--enable-precise-memory-info", "--js-flags=--expose-gc"],
	});
	const context = await browser.newContext(
		values.mobile
			? { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true }
			: { viewport: { width: 1440, height: 900 } },
	);
	const page = await context.newPage();
	// Install LCP/event-timing observers before any page script runs so
	// buffered entries survive navigation.
	await page.addInitScript(() => {
		window.__hdb373LcpMs = null;
		window.__hdb373EventTiming = [];
		try {
			new PerformanceObserver((list) => {
				for (const entry of list.getEntries()) window.__hdb373LcpMs = entry.startTime;
			}).observe({ type: "largest-contentful-paint", buffered: true });
		} catch {}
		try {
			new PerformanceObserver((list) => {
				for (const entry of list.getEntries()) window.__hdb373EventTiming.push(entry.duration);
			}).observe({ type: "event", buffered: true, durationThreshold: 0 });
		} catch {}
	});
	page.on("request", (request) => {
		let path = request.url();
		try {
			const u = new URL(request.url());
			path = u.pathname + u.search;
		} catch {}
		requests.push({ path, method: request.method(), resourceType: request.resourceType() });
	});
	const probe = await probePage(page, context);
	const result = {
		probe: "hdb373",
		url: values.url,
		browser: browser.version(),
		// HDB-437: which Chromium build ran (`chrome` full build or
		// `headless_shell`); with durationThreshold 0 both deliver
		// event-timing entries, so this is provenance, not a verdict.
		chromiumExecutable: process.env.PLAYWRIGHT_CHROMIUM_PATH
			? process.env.PLAYWRIGHT_CHROMIUM_PATH.split("/").pop()
			: "playwright-default",
		budgets: BUDGETS,
		...probe,
		requests,
		wallMs: Date.now() - startedAt,
		ok: true,
	};
	writeFileSync(values.out, JSON.stringify(result, null, 2) + "\n");
	console.log(
		JSON.stringify({
			ok: true,
			out: values.out,
			jsDecodedBytes: probe.jsInitialDecodedBytes,
			lcpMs: probe.lcpMs,
			inpApproxMs: probe.inpApproxMs,
			inpEventCount: probe.inpEventCount,
			offlineReloadOk: probe.offline.reloadOk,
			replicaTaskRows: probe.offline.replicaTaskRows,
		}),
	);
} catch (error) {
	const failure = {
		probe: "hdb373",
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
