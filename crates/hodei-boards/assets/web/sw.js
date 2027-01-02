// Hodei Boards shell service worker (HDB-373, versioned in 0173).
//
// Runtime caching only: nothing is precached by hashed bundle name.
// The served entry chunk keeps one constant name (/chunk-sv6qq5ky.js)
// while its content changes on every rebuild, and since HDB-437 the
// bundle is split into many chunks, so the cache name below is
// versioned at serve time with a revision of ALL embedded chunks
// (web_assets.rs replaces __HODEI_REV__): a rebuild ships different
// SW bytes, the new worker activates and deletes the previous caches.
// Scripts, styles and the manifest are network-first with a cached
// fallback as a second belt: online browsers never run stale JS, and
// an offline reload still boots from the last cached shell (the task
// replica/outbox in IndexedDB — src/web/lib/local-replica.ts — owns
// the data). API calls are never cached: the server stays the
// authority and a failed API read falls back to the scoped replica,
// not to stale HTTP cache.
"use strict";

const CACHE_NAME = "hodei-boards-shell-__HODEI_REV__";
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
			fetch(request)
				.then((response) => {
					const copy = response.clone();
					caches.open(CACHE_NAME).then((cache) => cache.put(request, copy));
					return response;
				})
				.catch(async () => {
					const cached = await caches.match(request);
					if (cached) return cached;
					throw new Error("offline without a cached asset");
				}),
		);
	}
});
