/**
 * Cloudflare Worker proxy for Rustudio Web (`/__rbx/<host>/<path>`).
 *
 * Mirrors `handleRbxProxy` in `scripts/serve-web.mjs` so browser sessions can
 * reach `*.roblox.com` and `*.rbxcdn.com` without CORS blocks while keeping
 * `.ROBLOSECURITY` cookies strictly ephemeral (never stored or logged).
 */

const RBX_HOST_RE = /^([a-z0-9-]+\.)+(roblox\.com|rbxcdn\.com)$/i;
const RBXCDN_HOST_RE = /^([a-z0-9-]+\.)+rbxcdn\.com$/i;
const REALTIME_HOST_RE = /^realtime[a-z0-9-]*\.roblox\.com$/i;
const DEFAULT_ALLOWED_ORIGINS = [
  "https://web.rustudio.org",
  "https://rustudio.org",
];

function parseAllowedOrigins(env) {
  const raw = typeof env?.ALLOWED_ORIGINS === "string" ? env.ALLOWED_ORIGINS : "";
  const list = raw
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
  return new Set(list.length > 0 ? list : DEFAULT_ALLOWED_ORIGINS);
}

function isOriginAllowed(origin, requestOrigin, allowedOrigins) {
  if (!origin) return true;
  return origin === requestOrigin || allowedOrigins.has(origin);
}

const EXTRA_REQ_HEADERS = [
  "robloxctx-authenticated-userid",
  "roblox-place-id",
  "roblox-universe-id",
  "requester",
  "playercount",
  "rbx-use-universe-rate-limiting",
  "content-md5",
  "if-match",
  "if-none-match",
];

function corsHeaders(origin, requestOrigin, allowedOrigins) {
  if (!origin || !isOriginAllowed(origin, requestOrigin, allowedOrigins)) {
    return {};
  }
  return {
    "Access-Control-Allow-Origin": origin,
    "Access-Control-Allow-Methods": "GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS",
    "Access-Control-Allow-Headers":
      "Content-Type, Accept, x-csrf-token, x-rbx-cookie, x-rbx-user-agent, robloxctx-authenticated-userid, roblox-place-id, roblox-universe-id, requester, playercount, rbx-use-universe-rate-limiting, content-md5, if-match, if-none-match, roblox-object-attributes, roblox-object-userids",
    "Access-Control-Expose-Headers":
      "x-csrf-token, x-rbx-set-cookie, rblx-challenge-id, etag, content-md5, retry-after, roblox-assetversionnumber, roblox-object-version-id, roblox-object-created-time, roblox-object-version-created-time, roblox-object-attributes, roblox-object-userids",
    "Access-Control-Max-Age": "86400",
    Vary: "Origin",
  };
}

function extractRoblosecurity(headers) {
  const setCookies =
    typeof headers.getSetCookie === "function"
      ? headers.getSetCookie()
      : (headers.get("set-cookie") || "").split(/,(?=[^;]+=)/);

  for (const cookie of setCookies) {
    const match = /^\s*\.ROBLOSECURITY=([^;]+)/.exec(cookie);
    if (match && match[1] && match[1].trim()) {
      return match[1].trim();
    }
  }
  return null;
}

function publicCacheTtl(host, upstreamPath, method, rbxCookie) {
  if (rbxCookie || (method !== "GET" && method !== "HEAD")) return 0;
  if (RBXCDN_HOST_RE.test(host) || host === "contentdelivery.roblox.com") return 86400;
  if (
    host === "assetdelivery.roblox.com" &&
    /^\/v2\/assetId\/\d+(?:\/version\/\d+)?$/i.test(upstreamPath)
  ) {
    return 300;
  }
  if (host === "develop.roblox.com" && upstreamPath === "/v1/gametemplates") return 3600;
  if (
    host === "economy.roblox.com" &&
    /^\/v2\/assets\/\d+\/details$/i.test(upstreamPath)
  ) {
    return 3600;
  }
  if (
    host === "apis.roblox.com" &&
    /^\/game-passes\/v1\/game-passes\/\d+\/product-info$/i.test(upstreamPath)
  ) {
    return 3600;
  }
  if (host === "thumbnails.roblox.com" && upstreamPath.startsWith("/v1/")) return 1800;
  return 0;
}

export async function handleRequest(request, env = {}, fetchImpl = fetch) {
  const url = new URL(request.url);
  const origin = request.headers.get("Origin");
  const allowedOrigins = parseAllowedOrigins(env);

  if (url.pathname === "/__rbx_health") {
    return new Response("ok\n", {
      status: 200,
      headers: {
        "Content-Type": "text/plain; charset=utf-8",
        "Cache-Control": "no-store",
        ...corsHeaders(origin, url.origin, allowedOrigins),
      },
    });
  }

  if (request.method === "POST" && url.pathname === "/__diag") {
    return new Response(null, { status: 204 });
  }

  if (url.pathname.startsWith("/__rbx_ws/")) {
    return handleRbxWsUpgrade(request, url, origin, allowedOrigins, env, fetchImpl);
  }

  if (!url.pathname.startsWith("/__rbx/")) {
    return new Response("Not found", { status: 404 });
  }

  // Handle CORS preflight when served on a separate origin (e.g. proxy.rustudio.org)
  if (request.method === "OPTIONS") {
    if (!isOriginAllowed(origin, url.origin, allowedOrigins)) {
      return new Response("Forbidden origin", { status: 403 });
    }
    return new Response(null, {
      status: 204,
      headers: corsHeaders(origin, url.origin, allowedOrigins),
    });
  }

  const secFetchSite = request.headers.get("Sec-Fetch-Site");
  if (
    !isOriginAllowed(origin, url.origin, allowedOrigins) ||
    (secFetchSite === "cross-site" && (!origin || !allowedOrigins.has(origin)))
  ) {
    return new Response("Forbidden origin", { status: 403 });
  }

  // Format: /__rbx/<host>/<path>?<query>
  const rest = url.pathname.slice("/__rbx/".length);
  const slash = rest.indexOf("/");
  const host = (slash === -1 ? rest : rest.slice(0, slash)).toLowerCase();
  const upstreamPath = slash === -1 ? "/" : rest.slice(slash);

  if (!RBX_HOST_RE.test(host)) {
    return new Response("Disallowed proxy host", {
      status: 403,
      headers: {
        "Content-Type": "text/plain; charset=utf-8",
        ...corsHeaders(origin, url.origin, allowedOrigins),
      },
    });
  }

  const rbxCookie = request.headers.get("x-rbx-cookie")?.replace(/[\r\n]/g, "").trim();

  // Quick Login (`auth-token-service` + `auth.roblox.com`) and authenticated
  // `.ROBLOSECURITY` requests require a consistent egress IP (Roblox binds
  // AuthToken, CSRF tokens, and Account Session Protection cookies to source IP).
  // When mounted on the same host as the origin server (e.g. web.rustudio.org),
  // pass those requests straight through to the static-IP origin while keeping
  // all unauthenticated / *.rbxcdn.com asset traffic on Cloudflare's edge.
  const passthroughHost = typeof env?.PASSTHROUGH_AUTH_HOST === "string" ? env.PASSTHROUGH_AUTH_HOST.trim().toLowerCase() : "";
  const isAuthFlow =
    host === "auth.roblox.com" ||
    (host === "apis.roblox.com" && upstreamPath.startsWith("/auth-token-service/"));
  if (passthroughHost && url.hostname.toLowerCase() === passthroughHost && (isAuthFlow || Boolean(rbxCookie))) {
    return fetchImpl(request);
  }

  const targetUrl = `https://${host}${upstreamPath}${url.search}`;
  const method = (request.method || "GET").toUpperCase();

  const reqUa = String(request.headers.get("x-rbx-user-agent") || "")
    .replace(/[\r\n]+/g, " ")
    .trim()
    .slice(0, 180);
  const allowedUa =
    reqUa.startsWith("RobloxStudio/WinInet") || reqUa.startsWith("Roblox/WinInet")
      ? reqUa
      : host === "gamejoin.roblox.com" || host === "gamepersistence.roblox.com"
        ? "RobloxStudio/WinInet"
        : "Roblox/WinInet";

  const upstreamHeaders = new Headers({
    "User-Agent": allowedUa,
    Accept: request.headers.get("Accept") || "*/*",
  });

  const contentType = request.headers.get("Content-Type");
  if (contentType) upstreamHeaders.set("Content-Type", contentType);

  const csrf = request.headers.get("x-csrf-token");
  if (csrf) upstreamHeaders.set("x-csrf-token", csrf);

  for (const name of EXTRA_REQ_HEADERS) {
    const val = request.headers.get(name);
    if (val != null) upstreamHeaders.set(name, val.replace(/[\r\n]+/g, " ").trim());
  }
  for (const [k, v] of request.headers.entries()) {
    const kl = k.toLowerCase();
    if (kl.startsWith("roblox-object-") && v != null) {
      upstreamHeaders.set(kl, v.replace(/[\r\n]+/g, " ").trim());
    }
  }

  if (rbxCookie) {
    upstreamHeaders.set("Cookie", `.ROBLOSECURITY=${rbxCookie}`);
  }

  const cacheTtl = publicCacheTtl(host, upstreamPath, method, rbxCookie);

  const init = {
    method,
    headers: upstreamHeaders,
    redirect: "follow",
  };

  if (method !== "GET" && method !== "HEAD") {
    init.body = request.body ?? (method === "POST" ? "" : undefined);
  }

  if (cacheTtl > 0) {
    init.cf = {
      cacheEverything: true,
      cacheTtl,
    };
  }

  let upstream;
  try {
    upstream = await fetchImpl(targetUrl, init);
  } catch (err) {
    return new Response(`Roblox proxy error: ${err?.message || err}`, {
      status: 502,
      headers: {
        "Content-Type": "text/plain; charset=utf-8",
        "Cache-Control": "no-store",
        ...corsHeaders(origin, url.origin, allowedOrigins),
      },
    });
  }

  const outHeaders = new Headers(corsHeaders(origin, url.origin, allowedOrigins));
  outHeaders.set(
    "Cache-Control",
    cacheTtl > 0 && upstream.ok ? `public, max-age=${cacheTtl}` : "no-store"
  );

  for (const name of ["content-type", "x-csrf-token", "rblx-challenge-id", "roblox-assetversionnumber"]) {
    const val = upstream.headers.get(name);
    if (val) outHeaders.set(name, val);
  }
  for (const [k, v] of upstream.headers.entries()) {
    const kl = k.toLowerCase();
    if (
      kl === "etag" ||
      kl === "content-md5" ||
      kl === "retry-after" ||
      kl.startsWith("roblox-object-")
    ) {
      outHeaders.set(kl, v);
    }
  }

  const setCookie = extractRoblosecurity(upstream.headers);
  if (setCookie) {
    outHeaders.set("x-rbx-set-cookie", setCookie);
  }

  return new Response(method === "HEAD" ? null : upstream.body, {
    status: upstream.status,
    headers: outHeaders,
  });
}

async function handleRbxWsUpgrade(request, url, origin, allowedOrigins, env, fetchImpl) {
  if (!isOriginAllowed(origin, url.origin, allowedOrigins)) {
    return new Response("Forbidden origin", { status: 403 });
  }
  if ((request.headers.get("Upgrade") || "").toLowerCase() !== "websocket") {
    return new Response("Expected WebSocket upgrade", { status: 426 });
  }

  const rest = url.pathname.slice("/__rbx_ws/".length);
  const slash = rest.indexOf("/");
  const host = (slash === -1 ? rest : rest.slice(0, slash)).toLowerCase();
  const upstreamPath = slash === -1 ? "/" : rest.slice(slash);
  if (!REALTIME_HOST_RE.test(host)) {
    return new Response("Disallowed WebSocket relay host", { status: 403 });
  }

  // Keep authenticated egress IP consistent with `/__rbx/` passthrough origin.
  const passthroughHost =
    typeof env?.PASSTHROUGH_AUTH_HOST === "string"
      ? env.PASSTHROUGH_AUTH_HOST.trim().toLowerCase()
      : "";
  if (passthroughHost && url.hostname.toLowerCase() === passthroughHost) {
    return fetchImpl(request);
  }

  if (typeof WebSocketPair === "undefined") {
    return new Response("WebSocketPair unavailable", { status: 501 });
  }

  const pair = new WebSocketPair();
  const [client, server] = Object.values(pair);
  server.accept();

  const targetUrl = `https://${host}${upstreamPath}${url.search}`;
  let upstreamWs = null;
  let authed = false;
  const queued = [];

  server.addEventListener("message", async (ev) => {
    if (!authed) {
      let msg;
      try {
        msg = JSON.parse(typeof ev.data === "string" ? ev.data : "");
      } catch {
        server.close(4002, "Invalid auth JSON");
        return;
      }
      if (!msg || msg.__rsw_auth !== true || typeof msg.cookie !== "string" || !msg.cookie.trim()) {
        server.close(4003, "Missing auth cookie");
        return;
      }
      authed = true;
      const reqUa = String(msg.userAgent || "")
        .replace(/[\r\n]+/g, " ")
        .trim()
        .slice(0, 180);
      const allowedUa =
        reqUa.startsWith("RobloxStudio/WinInet") || reqUa.startsWith("Roblox/WinInet")
          ? reqUa
          : "RobloxStudio/WinInet";
      const cleanCookie = msg.cookie.replace(/[\r\n]+/g, "").trim();
      try {
        const upResp = await fetchImpl(targetUrl, {
          headers: {
            Upgrade: "websocket",
            "User-Agent": allowedUa,
            Cookie: `.ROBLOSECURITY=${cleanCookie}`,
          },
        });
        const ws = upResp.webSocket;
        if (!ws) {
          server.close(1011, "Upstream did not upgrade");
          return;
        }
        ws.accept();
        upstreamWs = ws;
        ws.addEventListener("message", (uev) => {
          try {
            server.send(uev.data);
          } catch {}
        });
        ws.addEventListener("close", (cev) => {
          try {
            server.close(cev.code || 1000, cev.reason || "");
          } catch {}
        });
        ws.addEventListener("error", () => {
          try {
            server.close(1011, "Upstream error");
          } catch {}
        });
        server.send('{"__rsw_ready":true}');
        for (const q of queued.splice(0)) {
          ws.send(q);
        }
      } catch {
        server.close(1011, "Upstream connect failed");
      }
      return;
    }

    if (upstreamWs) {
      try {
        upstreamWs.send(ev.data);
      } catch {}
    } else if (queued.length < 32) {
      queued.push(ev.data);
    }
  });

  server.addEventListener("close", () => {
    if (upstreamWs) {
      try {
        upstreamWs.close();
      } catch {}
    }
  });

  return new Response(null, { status: 101, webSocket: client });
}

export default {
  fetch(request, env) {
    return handleRequest(request, env, fetch);
  },
};
