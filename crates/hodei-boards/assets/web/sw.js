// Hodei Boards shell service worker (HDB-373).
//
// Runtime caching only: the hashed bundle names change on every rebuild,
// so nothing hashed is precached by name. Navigations are network-first
// with a cached-shell fallback (offline reload keeps the app bootable;
// the task replica/outbox in IndexedDB — src/web/lib/local-replica.ts —
// owns the data). Scripts, styles and the shim are cache-first because
// their served names are content-stable for a given binary. API calls
// are never cached: the server stays the authority and a failed API
// read falls back to the scoped replica, not to stale HTTP cache.
"use strict";

const CACHE_NAME = "hodei-boards-shell-v1";
const CORE_URLS = ["/", "/manifest.webmanifest", "/favicon-nj6r3f8v.png"];

self.addEventListener("install", (event) => {
	event.waitUntil(
		caches
			.open(CACHE_NAME)
			.then((cache) => cache.addAll(CORE_URLS))
			.then(() => self.skipWaiting()),
	);
});

self.addEventListener("activate", (event) => {
	event.waitUntil(
		caches
			.keys()
			.then((names) => Promise.all(names.filter((name) => name !== CACHE_NAME).map((name) => caches.delete(name))))
			.then(() => self.clients.claim()),
	);
});

self.addEventListener("fetch", (event) => {
	const request = event.request;
	if (request.method !== "GET") return;
	let url;
	try {
		url = new URL(request.url);
	} catch {
		return;
	}
	if (url.origin !== self.location.origin) return;
	if (url.pathname.startsWith("/api/")) return;

	if (request.mode === "navigate") {
		event.respondWith(
			fetch(request)
				.then((response) => {
					const copy = response.clone();
					caches.open(CACHE_NAME).then((cache) => cache.put("/", copy));
					return response;
				})
				.catch(async () => {
					const cached = await caches.match("/");
					if (cached) return cached;
					throw new Error("offline without a cached shell");
				}),
		);
		return;
	}

	if (request.destination === "script" || request.destination === "style" || url.pathname.endsWith(".webmanifest")) {
		event.respondWith(
			caches.match(request).then(
				(cached) =>
					cached ??
					fetch(request).then((response) => {
						const copy = response.clone();
						caches.open(CACHE_NAME).then((cache) => cache.put(request, copy));
						return response;
					}),
			),
		);
	}
});
