const CACHE_NAME = "studio-audio-caster-shell-v6";
const SHELL_ASSETS = [
  "/",
  "/player.js",
  "/audio-worklet.js",
  "/analysis.js",
  "/logo.svg",
  "/favicon.svg",
  "/manifest.webmanifest"
];

self.addEventListener("install", event => {
  event.waitUntil(caches.open(CACHE_NAME).then(cache => cache.addAll(SHELL_ASSETS)));
  self.skipWaiting();
});

self.addEventListener("activate", event => {
  event.waitUntil(
    caches.keys()
      .then(keys => Promise.all(
        keys.filter(key => key !== CACHE_NAME).map(key => caches.delete(key))
      ))
      .then(() => self.clients.claim())
  );
});

self.addEventListener("fetch", event => {
  const url = new URL(event.request.url);
  if (
    event.request.method !== "GET" ||
    url.pathname === "/info" ||
    url.pathname === "/ws" ||
    url.pathname.startsWith("/stream.")
  ) {
    return;
  }

  if (SHELL_ASSETS.includes(url.pathname)) {
    event.respondWith(
      fetch(event.request)
        .then(response => {
          const copy = response.clone();
          caches.open(CACHE_NAME).then(cache => cache.put(event.request, copy));
          return response;
        })
        .catch(() => caches.match(event.request))
    );
  }
});
