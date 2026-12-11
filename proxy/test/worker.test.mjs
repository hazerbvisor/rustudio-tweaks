import assert from "node:assert/strict";
import test from "node:test";
import { handleRequest } from "../src/worker.js";

const ENV = {
  ALLOWED_ORIGINS: "https://web.rustudio.org,https://rustudio.org",
};

test("healthcheck returns 200 ok", async () => {
  const res = await handleRequest(new Request("https://web.rustudio.org/__rbx_health"), ENV);
  assert.equal(res.status, 200);
  assert.equal(await res.text(), "ok\n");
});

test("rejects disallowed target hosts", async () => {
  const res = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/evil.example.com/secret"),
    ENV
  );
  assert.equal(res.status, 403);
});

test("rejects bare apex or spoofed roblox hostnames", async () => {
  for (const bad of ["roblox.com", "notroblox.com", "roblox.com.evil.org"]) {
    const res = await handleRequest(
      new Request(`https://web.rustudio.org/__rbx/${bad}/test`),
      ENV
    );
    assert.equal(res.status, 403, `expected 403 for ${bad}`);
  }
});

test("rejects untrusted browser Origin", async () => {
  const res = await handleRequest(
    new Request("https://proxy.rustudio.org/__rbx/users.roblox.com/v1/users/1", {
      headers: { Origin: "https://evil.example" },
    }),
    ENV
  );
  assert.equal(res.status, 403);
});

test("allows CORS preflight for allowed origin", async () => {
  const res = await handleRequest(
    new Request("https://proxy.rustudio.org/__rbx/users.roblox.com/v1/users/1", {
      method: "OPTIONS",
      headers: { Origin: "https://web.rustudio.org" },
    }),
    ENV
  );
  assert.equal(res.status, 204);
  assert.equal(res.headers.get("Access-Control-Allow-Origin"), "https://web.rustudio.org");
  assert.match(res.headers.get("Access-Control-Expose-Headers") || "", /x-rbx-set-cookie/);
});

test("forwards cookie, csrf, query string, and extracts .ROBLOSECURITY", async () => {
  let seenUrl = null;
  let seenInit = null;

  const mockFetch = async (targetUrl, init) => {
    seenUrl = targetUrl;
    seenInit = init;
    const headers = new Headers({
      "content-type": "application/json",
      "x-csrf-token": "next-csrf",
      "rblx-challenge-id": "chal-123",
    });
    headers.append("set-cookie", ".ROBLOSECURITY=_|WARNING:secret-token; Path=/; HttpOnly");
    return new Response(JSON.stringify({ ok: true }), { status: 200, headers });
  };

  const req = new Request(
    "https://web.rustudio.org/__rbx/auth.roblox.com/v2/login?foo=bar",
    {
      method: "POST",
      headers: {
        Origin: "https://web.rustudio.org",
        "Content-Type": "application/json",
        "x-csrf-token": "old-csrf",
        "x-rbx-cookie": "  existing-cookie  ",
      },
      body: JSON.stringify({ hello: "world" }),
    }
  );

  const res = await handleRequest(req, ENV, mockFetch);

  assert.equal(seenUrl, "https://auth.roblox.com/v2/login?foo=bar");
  assert.equal(seenInit.method, "POST");
  assert.equal(seenInit.headers.get("User-Agent"), "Roblox/WinInet");
  assert.equal(seenInit.headers.get("Cookie"), ".ROBLOSECURITY=existing-cookie");
  assert.equal(seenInit.headers.get("x-csrf-token"), "old-csrf");
  assert.equal(seenInit.cf, undefined);

  assert.equal(res.status, 200);
  assert.equal(res.headers.get("Cache-Control"), "no-store");
  assert.equal(res.headers.get("x-csrf-token"), "next-csrf");
  assert.equal(res.headers.get("rblx-challenge-id"), "chal-123");
  assert.equal(res.headers.get("x-rbx-set-cookie"), "_|WARNING:secret-token");
  assert.deepEqual(await res.json(), { ok: true });
});

test("enables edge caching only for unauthenticated GETs to rbxcdn.com", async () => {
  let seenInit = null;
  const mockFetch = async (_url, init) => {
    seenInit = init;
    return new Response("mesh-bytes", {
      status: 200,
      headers: { "content-type": "application/octet-stream" },
    });
  };

  const req = new Request("https://web.rustudio.org/__rbx/c0.rbxcdn.com/abcdef123456");
  const res = await handleRequest(req, ENV, mockFetch);

  assert.equal(res.status, 200);
  assert.equal(seenInit.cf?.cacheEverything, true);
  assert.equal(res.headers.get("Cache-Control"), "public, max-age=86400");
});

test("caches public read-only Roblox API GETs but never authenticated ones", async () => {
  let seenInit = null;
  const mockFetch = async (_url, init) => {
    seenInit = init;
    return new Response("{}", {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  };

  const pubRes = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/develop.roblox.com/v1/gametemplates"),
    ENV,
    mockFetch
  );
  assert.equal(pubRes.status, 200);
  assert.equal(seenInit.cf?.cacheTtl, 3600);
  assert.equal(pubRes.headers.get("Cache-Control"), "public, max-age=3600");

  const authRes = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/develop.roblox.com/v1/gametemplates", {
      headers: { "x-rbx-cookie": "secret" },
    }),
    ENV,
    mockFetch
  );
  assert.equal(authRes.status, 200);
  assert.equal(seenInit.cf, undefined);
  assert.equal(authRes.headers.get("Cache-Control"), "no-store");

  const cdRes = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/contentdelivery.roblox.com/v1/content/abc?sig=1"),
    ENV,
    mockFetch
  );
  assert.equal(cdRes.status, 200);
  assert.equal(seenInit.cf?.cacheTtl, 86400);
  assert.equal(cdRes.headers.get("Cache-Control"), "public, max-age=86400");

  const adPubRes = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/assetdelivery.roblox.com/v2/assetId/1818"),
    ENV,
    mockFetch
  );
  assert.equal(adPubRes.status, 200);
  assert.equal(seenInit.cf?.cacheTtl, 300);
  assert.equal(adPubRes.headers.get("Cache-Control"), "public, max-age=300");

  const adAuthRes = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/assetdelivery.roblox.com/v2/assetId/1818", {
      headers: { "x-rbx-cookie": "secret" },
    }),
    ENV,
    mockFetch
  );
  assert.equal(adAuthRes.status, 200);
  assert.equal(seenInit.cf, undefined);
  assert.equal(adAuthRes.headers.get("Cache-Control"), "no-store");
});

test("forwards Studio UA and DataStore / Team Create headers", async () => {
  let seenInit = null;
  const mockFetch = async (_url, init) => {
    seenInit = init;
    return new Response("{}", {
      status: 200,
      headers: {
        "content-type": "application/json",
        etag: '"v1"',
        "roblox-object-version-id": "ver-42",
      },
    });
  };

  const req = new Request(
    "https://web.rustudio.org/__rbx/gamepersistence.roblox.com/v2/persistence/1/datastores",
    {
      method: "POST",
      headers: {
        Origin: "https://web.rustudio.org",
        "x-rbx-cookie": "cookie-123",
        "roblox-place-id": "12345",
        "roblox-universe-id": "67890",
        "roblox-object-attributes": "{}",
      },
      body: "{}",
    }
  );
  const res = await handleRequest(req, ENV, mockFetch);

  assert.equal(seenInit.headers.get("User-Agent"), "RobloxStudio/WinInet");
  assert.equal(seenInit.headers.get("roblox-place-id"), "12345");
  assert.equal(seenInit.headers.get("roblox-universe-id"), "67890");
  assert.equal(seenInit.headers.get("roblox-object-attributes"), "{}");
  assert.equal(res.headers.get("etag"), '"v1"');
  assert.equal(res.headers.get("roblox-object-version-id"), "ver-42");
});

test("passes auth-token-service, auth.roblox.com, and authenticated requests through to static-IP origin when configured", async () => {
  const seen = [];
  const mockFetch = async (arg, init) => {
    seen.push({ isRequest: arg instanceof Request, url: arg instanceof Request ? arg.url : arg, init });
    return new Response("origin-ok", { status: 200 });
  };
  const env = { ...ENV, PASSTHROUGH_AUTH_HOST: "web.rustudio.org" };

  // Quick Login create -> passed through directly as original Request
  await handleRequest(
    new Request("https://web.rustudio.org/__rbx/apis.roblox.com/auth-token-service/v1/login/create", {
      method: "POST",
      headers: { Origin: "https://web.rustudio.org" },
      body: "{}",
    }),
    env,
    mockFetch
  );
  // Authenticated API call -> passed through to origin
  await handleRequest(
    new Request("https://web.rustudio.org/__rbx/users.roblox.com/v1/users/authenticated", {
      headers: { Origin: "https://web.rustudio.org", "x-rbx-cookie": "secret" },
    }),
    env,
    mockFetch
  );
  // Unauthenticated CDN asset -> still handled by Worker with edge caching
  await handleRequest(
    new Request("https://web.rustudio.org/__rbx/c0.rbxcdn.com/abcdef"),
    env,
    mockFetch
  );

  assert.equal(seen[0].isRequest, true);
  assert.equal(seen[1].isRequest, true);
  assert.equal(seen[2].isRequest, false);
  assert.equal(seen[2].url, "https://c0.rbxcdn.com/abcdef");
  assert.equal(seen[2].init.cf?.cacheEverything, true);
});

test("rbx_ws rejects non-realtime hosts and missing Upgrade header", async () => {
  const badHost = await handleRequest(
    new Request("https://web.rustudio.org/__rbx_ws/apis.roblox.com/userhub", {
      headers: { Origin: "https://web.rustudio.org", Upgrade: "websocket" },
    }),
    ENV
  );
  assert.equal(badHost.status, 403);

  const noUpgrade = await handleRequest(
    new Request("https://web.rustudio.org/__rbx_ws/realtime-signalr.roblox.com/userhub", {
      headers: { Origin: "https://web.rustudio.org" },
    }),
    ENV
  );
  assert.equal(noUpgrade.status, 426);
});

test("rbx_ws passes realtime upgrade through when PASSTHROUGH_AUTH_HOST matches", async () => {
  const env = { ...ENV, PASSTHROUGH_AUTH_HOST: "web.rustudio.org" };
  let forwarded = false;
  const mockFetch = async (input) => {
    forwarded = input instanceof Request;
    return new Response("ok", { status: 200 });
  };
  await handleRequest(
    new Request("https://web.rustudio.org/__rbx_ws/realtime-signalr.roblox.com/userhub?id=abc", {
      headers: { Origin: "https://web.rustudio.org", Upgrade: "websocket" },
    }),
    env,
    mockFetch
  );
  assert.equal(forwarded, true);
});
