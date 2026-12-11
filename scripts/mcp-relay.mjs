#!/usr/bin/env node
/**
 * Web MCP Streamable HTTP <-> Browser Tab WebSocket Relay + Built-in OAuth 2.1 AS.
 *
 * Allows any MCP client (Cursor, ChatGPT Web,
 * MCP Inspector) to drive an open Rustudio Web browser tab
 * (desktop browser or iPhone Safari) over standard HTTPS Streamable HTTP.
 *
 * Architecture:
 *   - Browser tab dials OUT via WebSocket to `ws(s)://<host>/__mcp_ws`
 *     and sends a JSON `register` frame with `{ session, token, info }`.
 *   - AI client sends MCP JSON-RPC 2.0 requests to `POST /__mcp/<session>`
 *     (or `/__mcp/<session>/mcp`) with either:
 *       1) `Authorization: Bearer <token>` (direct static token), OR
 *       2) an OAuth 2.1 access token minted via `/__mcp_oauth/*` (for
 *          browser-based OAuth 2.1 MCP clients).
 *   - Slow tool calls (> 1.5s) automatically upgrade to `text/event-stream`
 *     (when client sends `Accept: text/event-stream`) and emit `: keepalive`
 *     comments every 8s so reverse proxies and cloud MCP clients never time out.
 *
 * Zero external npm dependencies (uses only Node.js built-ins).
 */
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";

const WS_MAGIC = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_WS_PAYLOAD = 32 * 1024 * 1024; // 32 MiB (screenshots / large places)
const MAX_HTTP_BODY = 32 * 1024 * 1024;
const CALL_TIMEOUT_MS = 10 * 60 * 1000; // 10 min max per call
const SSE_UPGRADE_AFTER_MS = 1500;
const SSE_KEEPALIVE_MS = 8000;
const WS_PING_INTERVAL_MS = 20_000;
const RECONNECT_GRACE_MS = 2500;
const AUTH_CODE_TTL_MS = 5 * 60 * 1000;
const ACCESS_TOKEN_TTL_SEC = 3600;
const REFRESH_TOKEN_TTL_MS = 30 * 24 * 60 * 60 * 1000;
const SESSION_ID_RE = /^[a-zA-Z0-9_-]{8,64}$/;
const SESSION_IDLE_EVICT_MS = 15 * 60 * 1000;
const MAX_SESSIONS_DEFAULT = 2000;
const MAX_WS_PER_IP_DEFAULT = 16;
const MAX_OAUTH_CLIENTS = 1000;
const RATE_WINDOW_MS = 60_000;
const AUTH_FAIL_LIMIT_DEFAULT = 30;
const DCR_LIMIT_DEFAULT = 20;
const STATE_SAVE_DEBOUNCE_MS = 500;

function isLoopbackAddr(addr) {
  return addr === "127.0.0.1" || addr === "::1" || addr === "::ffff:127.0.0.1";
}

function getClientIp(req) {
  const remote = req.socket?.remoteAddress || "unknown";
  const cfIp = req.headers["cf-connecting-ip"];
  if (typeof cfIp === "string" && cfIp.trim() && isLoopbackAddr(remote)) {
    return cfIp.split(",")[0].trim();
  }
  const xff = req.headers["x-forwarded-for"];
  if (typeof xff === "string" && xff.trim() && isLoopbackAddr(remote)) {
    return xff.split(",")[0].trim();
  }
  return remote;
}

function parseAllowedOrigins(raw) {
  if (!raw) return null;
  const list = Array.isArray(raw)
    ? raw.map((s) => String(s).trim()).filter(Boolean)
    : String(raw)
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
  return list.length > 0 ? new Set(list) : null;
}

function makeRateLimiter(limit, windowMs = RATE_WINDOW_MS) {
  const hits = new Map();
  return {
    check(ip) {
      const now = Date.now();
      const rec = hits.get(ip);
      if (!rec || now - rec.t > windowMs) return true;
      return rec.n < limit;
    },
    hit(ip) {
      const now = Date.now();
      let rec = hits.get(ip);
      if (!rec || now - rec.t > windowMs) {
        rec = { t: now, n: 0 };
        hits.set(ip, rec);
        if (hits.size > 4096) {
          for (const [k, v] of hits) {
            if (now - v.t > windowMs) hits.delete(k);
          }
        }
      }
      rec.n += 1;
      return rec.n <= limit;
    },
  };
}

function randomHex(bytes = 24) {
  return crypto.randomBytes(bytes).toString("hex");
}

function base64url(buf) {
  return Buffer.from(buf)
    .toString("base64")
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/g, "");
}

function timingSafeEqualStr(a, b) {
  if (typeof a !== "string" || typeof b !== "string") return false;
  const ba = Buffer.from(a);
  const bb = Buffer.from(b);
  if (ba.length !== bb.length) return false;
  return crypto.timingSafeEqual(ba, bb);
}

function escapeHtml(s) {
  return String(s ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

/** Derive public origin (respecting reverse proxy X-Forwarded-Proto/Host). */
function requestOrigin(req, opts = {}) {
  if (opts.publicOrigin) return String(opts.publicOrigin).replace(/\/+$/, "");
  const protoHeader = String(req.headers["x-forwarded-proto"] || "").split(",")[0].trim();
  const proto = protoHeader === "https" || protoHeader === "http" ? protoHeader : req.socket?.encrypted ? "https" : "http";
  const host = String(req.headers["x-forwarded-host"] || req.headers.host || "127.0.0.1").split(",")[0].trim();
  return `${proto}://${host}`;
}

function corsHeaders(req) {
  const origin = req.headers.origin;
  const h = {
    "Access-Control-Allow-Origin": origin || "*",
    "Access-Control-Allow-Methods": "GET, HEAD, POST, DELETE, OPTIONS",
    "Access-Control-Allow-Headers": "Authorization, Content-Type, Accept, Mcp-Session-Id, Mcp-Protocol-Version",
    "Access-Control-Expose-Headers": "Mcp-Session-Id, Mcp-Protocol-Version, WWW-Authenticate",
    "Access-Control-Max-Age": "86400",
    "Access-Control-Allow-Private-Network": "true",
    Vary: "Origin",
  };
  return h;
}

function sendJson(req, res, status, obj, extraHeaders = {}) {
  const body = Buffer.from(JSON.stringify(obj));
  res.writeHead(status, {
    "Content-Type": "application/json; charset=utf-8",
    "Content-Length": body.length,
    "Cache-Control": "no-store",
    ...corsHeaders(req),
    ...extraHeaders,
  });
  res.end(req.method === "HEAD" ? undefined : body);
}

function parseBasicAuth(req) {
  const h = req.headers.authorization;
  if (typeof h !== "string" || !/^Basic\s+/i.test(h)) return null;
  const decoded = Buffer.from(h.replace(/^Basic\s+/i, "").trim(), "base64").toString("utf8");
  const idx = decoded.indexOf(":");
  if (idx < 0) return null;
  const decodePart = (s) => {
    try {
      return decodeURIComponent(s.replace(/\+/g, "%20"));
    } catch {
      return s;
    }
  };
  return {
    clientId: decodePart(decoded.slice(0, idx)),
    clientSecret: decodePart(decoded.slice(idx + 1)),
  };
}

function sendHtml(req, res, status, html, extraHeaders = {}) {
  const body = Buffer.from(html, "utf8");
  res.writeHead(status, {
    "Content-Type": "text/html; charset=utf-8",
    "Content-Length": body.length,
    "Cache-Control": "no-store",
    ...extraHeaders,
  });
  res.end(body);
}

async function readBody(req, maxBytes = MAX_HTTP_BODY) {
  const chunks = [];
  let total = 0;
  for await (const chunk of req) {
    total += chunk.length;
    if (total > maxBytes) {
      throw Object.assign(new Error("Payload too large"), { status: 413 });
    }
    chunks.push(chunk);
  }
  return Buffer.concat(chunks);
}

// ---------------------------------------------------------------------------
// Minimal RFC 6455 WebSocket server connection (text + control + fragmentation)
// ---------------------------------------------------------------------------

function encodeWsFrame(opcode, payloadBuf) {
  const payload = Buffer.isBuffer(payloadBuf) ? payloadBuf : Buffer.from(payloadBuf);
  const len = payload.length;
  let header;
  if (len < 126) {
    header = Buffer.alloc(2);
    header[0] = 0x80 | (opcode & 0x0f);
    header[1] = len;
  } else if (len <= 0xffff) {
    header = Buffer.alloc(4);
    header[0] = 0x80 | (opcode & 0x0f);
    header[1] = 126;
    header.writeUInt16BE(len, 2);
  } else {
    header = Buffer.alloc(10);
    header[0] = 0x80 | (opcode & 0x0f);
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(len), 2);
  }
  return Buffer.concat([header, payload]);
}

function rejectUpgrade(socket, status, reasonText, body = reasonText) {
  socket.end(
    `HTTP/1.1 ${status} ${reasonText}\r\nConnection: close\r\nContent-Type: text/plain\r\nContent-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`,
  );
}

class WsConn {
  constructor(socket, head, handlers) {
    this.socket = socket;
    this.handlers = handlers;
    this.closed = false;
    this.buf = head && head.length > 0 ? Buffer.from(head) : Buffer.alloc(0);
    this.fragOpcode = 0;
    this.fragChunks = [];
    this.fragBytes = 0;

    socket.setNoDelay(true);
    socket.on("data", (chunk) => this._onData(chunk));
    socket.on("close", () => this._onClose());
    socket.on("error", () => this._onClose());
    if (this.buf.length > 0) {
      this._drainFrames();
    }
  }

  sendJson(obj) {
    if (this.closed || this.socket.destroyed) return false;
    try {
      const payload = Buffer.from(JSON.stringify(obj), "utf8");
      this.socket.write(encodeWsFrame(0x1, payload));
      return true;
    } catch {
      return false;
    }
  }

  ping() {
    if (this.closed || this.socket.destroyed) return;
    try {
      this.socket.write(encodeWsFrame(0x9, Buffer.alloc(0)));
    } catch {}
  }

  close(code = 1000, reason = "") {
    if (this.closed) return;
    this.closed = true;
    try {
      const rbuf = Buffer.from(reason, "utf8");
      const payload = Buffer.alloc(2 + rbuf.length);
      payload.writeUInt16BE(code, 0);
      rbuf.copy(payload, 2);
      this.socket.end(encodeWsFrame(0x8, payload));
    } catch {
      try {
        this.socket.destroy();
      } catch {}
    }
    this.handlers.onClose?.();
  }

  _onClose() {
    if (this.closed) return;
    this.closed = true;
    this.handlers.onClose?.();
  }

  _onData(chunk) {
    if (this.closed) return;
    this.buf = this.buf.length === 0 ? chunk : Buffer.concat([this.buf, chunk]);
    this._drainFrames();
  }

  _drainFrames() {
    while (this.buf.length >= 2 && !this.closed) {
      const b0 = this.buf[0];
      const b1 = this.buf[1];
      const fin = (b0 & 0x80) !== 0;
      const opcode = b0 & 0x0f;
      const masked = (b1 & 0x80) !== 0;
      let len = b1 & 0x7f;
      let off = 2;

      if (len === 126) {
        if (this.buf.length < 4) return;
        len = this.buf.readUInt16BE(2);
        off = 4;
      } else if (len === 127) {
        if (this.buf.length < 10) return;
        const big = this.buf.readBigUInt64BE(2);
        if (big > BigInt(MAX_WS_PAYLOAD)) {
          this.close(1009, "Message too big");
          return;
        }
        len = Number(big);
        off = 10;
      }

      if (len > MAX_WS_PAYLOAD) {
        this.close(1009, "Message too big");
        return;
      }
      if (!masked) {
        this.close(1002, "Client frames must be masked");
        return;
      }
      const need = off + 4 + len;
      if (this.buf.length < need) return;

      const mask = this.buf.subarray(off, off + 4);
      const raw = Buffer.from(this.buf.subarray(off + 4, need));
      this.buf = this.buf.subarray(need);

      for (let i = 0; i < raw.length; i++) {
        raw[i] ^= mask[i & 3];
      }

      if (opcode === 0x8) {
        this.close(1000);
        return;
      }
      if (opcode === 0x9) {
        // Ping -> Pong
        try {
          this.socket.write(encodeWsFrame(0xa, raw));
        } catch {}
        continue;
      }
      if (opcode === 0xa) {
        // Pong
        this.handlers.onPong?.();
        continue;
      }

      if (opcode === 0x0) {
        // Continuation frame
        if (this.fragOpcode === 0) {
          this.close(1002, "Unexpected continuation");
          return;
        }
        this.fragBytes += raw.length;
        if (this.fragBytes > MAX_WS_PAYLOAD) {
          this.close(1009, "Message too big");
          return;
        }
        this.fragChunks.push(raw);
        if (fin) {
          const full = Buffer.concat(this.fragChunks);
          const op = this.fragOpcode;
          this.fragOpcode = 0;
          this.fragChunks = [];
          this.fragBytes = 0;
          if (op === 0x1) this._emitText(full);
        }
      } else if (opcode === 0x1 || opcode === 0x2) {
        if (fin) {
          if (opcode === 0x1) this._emitText(raw);
        } else {
          this.fragOpcode = opcode;
          this.fragChunks = [raw];
          this.fragBytes = raw.length;
        }
      }
    }
  }

  _emitText(buf) {
    let msg;
    try {
      msg = JSON.parse(buf.toString("utf8"));
    } catch {
      return;
    }
    this.handlers.onMessage?.(msg);
  }
}

// ---------------------------------------------------------------------------
// Relay state + HTTP/OAuth/MCP router
// ---------------------------------------------------------------------------

export function createMcpRelay(opts = {}) {
  const allowedWsOrigins = parseAllowedOrigins(opts.allowedOrigins ?? process.env.MCP_ALLOWED_ORIGINS);
  const maxSessions = Math.max(1, Number(opts.maxSessions ?? process.env.MCP_MAX_SESSIONS ?? MAX_SESSIONS_DEFAULT) || MAX_SESSIONS_DEFAULT);
  const maxWsPerIp = Math.max(1, Number(opts.maxWsPerIp ?? process.env.MCP_MAX_WS_PER_IP ?? MAX_WS_PER_IP_DEFAULT) || MAX_WS_PER_IP_DEFAULT);
  const authFailLimiter = makeRateLimiter(
    Math.max(1, Number(opts.authFailLimit ?? AUTH_FAIL_LIMIT_DEFAULT) || AUTH_FAIL_LIMIT_DEFAULT),
  );
  const dcrLimiter = makeRateLimiter(
    Math.max(1, Number(opts.dcrLimit ?? DCR_LIMIT_DEFAULT) || DCR_LIMIT_DEFAULT),
  );
  const wsConnsByIp = new Map();

  const rawStateFile = opts.stateFile !== undefined ? opts.stateFile : process.env.MCP_STATE_FILE;
  const stateFile = typeof rawStateFile === "string" && rawStateFile.trim() ? rawStateFile.trim() : null;
  const logRelay = (msg) => console.log(`[mcp-relay ${new Date().toISOString()}] ${msg}`);
  const sidShort = (sid) => String(sid || "").slice(0, 6);
  const redactPath = (p) => String(p || "").replace(/(\/__mcp\/)([a-zA-Z0-9_-]{8,64})/g, (_, pre, sid) => `${pre}${sidShort(sid)}…`);
  const shortUa = (req) => String(req.headers["user-agent"] || "-").replace(/[\r\n]+/g, " ").slice(0, 60);

  /** @type {Map<string, any>} sessionId -> TabSession */
  const sessions = new Map();
  /** @type {Map<string, any>} clientId -> { client_id, client_name, redirect_uris, created_at } */
  const oauthClients = new Map();
  /** @type {Map<string, any>} authId -> pending browser consent */
  const pendingAuths = new Map();
  /** @type {Map<string, any>} code -> { sessionId, clientId, clientName, redirectUri, codeChallenge, expiresAt } */
  const authCodes = new Map();
  /** @type {Map<string, any>} accessToken -> { sessionId, clientId, clientName, expiresAt } */
  const accessTokens = new Map();
  /** @type {Map<string, any>} refreshToken -> { sessionId, clientId, clientName, expiresAt } */
  const refreshTokens = new Map();

  let relayClosed = false;
  let saveTimer = null;
  let saveDirty = false;
  let saveInFlight = false;
  let saveQueued = false;

  function serializeState() {
    const now = Date.now();
    const serSessions = [];
    for (const [sid, s] of sessions) {
      if (!s.ws && s.disconnectedAt !== null && now - s.disconnectedAt > SESSION_IDLE_EVICT_MS) {
        continue;
      }
      const mcpClients = [];
      for (const [cid, c] of s.mcpClients) {
        if (now - c.lastSeen < 10 * 60 * 1000) {
          mcpClients.push([cid, { name: c.name, lastSeen: c.lastSeen }]);
        }
      }
      serSessions.push([
        sid,
        {
          token: s.token,
          ownerToken: s.ownerToken,
          requireToken: s.requireToken,
          info: s.info,
          lastSeen: s.lastSeen,
          // Live tabs get `null` so reload grants a full reconnect grace window.
          disconnectedAt: s.ws ? null : s.disconnectedAt,
          mcpClients,
        },
      ]);
    }
    const serAuthCodes = [];
    for (const [k, v] of authCodes) if (v.expiresAt > now) serAuthCodes.push([k, v]);
    const serAccessTokens = [];
    for (const [k, v] of accessTokens) if (v.expiresAt > now) serAccessTokens.push([k, v]);
    const serRefreshTokens = [];
    for (const [k, v] of refreshTokens) if (v.expiresAt > now) serRefreshTokens.push([k, v]);
    return JSON.stringify({
      version: 1,
      savedAt: now,
      sessions: serSessions,
      oauthClients: [...oauthClients.entries()],
      authCodes: serAuthCodes,
      accessTokens: serAccessTokens,
      refreshTokens: serRefreshTokens,
    });
  }

  function clearSaveTimer() {
    if (saveTimer) {
      clearTimeout(saveTimer);
      saveTimer = null;
    }
  }

  function flushStateSync() {
    if (!stateFile) return;
    clearSaveTimer();
    saveDirty = false;
    saveQueued = false;
    const tmp = `${stateFile}.tmp.${process.pid}`;
    try {
      fs.mkdirSync(path.dirname(stateFile), { recursive: true, mode: 0o700 });
      fs.writeFileSync(tmp, serializeState(), { encoding: "utf8", mode: 0o600 });
      fs.renameSync(tmp, stateFile);
    } catch (err) {
      try {
        fs.unlinkSync(tmp);
      } catch {}
      logRelay(`state save failed (${stateFile}): ${err?.message || err}`);
    }
  }

  async function writeStateAsync() {
    if (!stateFile || relayClosed) return;
    if (saveInFlight) {
      saveQueued = true;
      return;
    }
    saveInFlight = true;
    saveDirty = false;
    const payload = serializeState();
    const tmp = `${stateFile}.tmp.${process.pid}.${Date.now()}`;
    try {
      await fs.promises.mkdir(path.dirname(stateFile), { recursive: true, mode: 0o700 });
      await fs.promises.writeFile(tmp, payload, { encoding: "utf8", mode: 0o600 });
      if (relayClosed) {
        try {
          await fs.promises.unlink(tmp);
        } catch {}
        return;
      }
      await fs.promises.rename(tmp, stateFile);
    } catch (err) {
      try {
        await fs.promises.unlink(tmp);
      } catch {}
      logRelay(`state save failed (${stateFile}): ${err?.message || err}`);
    } finally {
      saveInFlight = false;
      if (!relayClosed && (saveQueued || saveDirty)) {
        saveQueued = false;
        scheduleSave();
      }
    }
  }

  function scheduleSave() {
    if (!stateFile || relayClosed) return;
    saveDirty = true;
    if (saveTimer) return;
    saveTimer = setTimeout(() => {
      saveTimer = null;
      if (saveDirty && !relayClosed) {
        void writeStateAsync();
      }
    }, STATE_SAVE_DEBOUNCE_MS);
    if (typeof saveTimer.unref === "function") saveTimer.unref();
  }

  function loadStateSync() {
    if (!stateFile) return;
    let raw;
    try {
      raw = fs.readFileSync(stateFile, "utf8");
    } catch (err) {
      if (err?.code !== "ENOENT") {
        logRelay(`state load failed (${stateFile}): ${err?.message || err}`);
      }
      return;
    }
    let data;
    try {
      data = JSON.parse(raw);
    } catch (err) {
      logRelay(`state parse failed (${stateFile}): ${err?.message || err}`);
      return;
    }
    if (!data || data.version !== 1) return;

    const now = Date.now();
    if (Array.isArray(data.oauthClients)) {
      for (const entry of data.oauthClients) {
        if (oauthClients.size >= MAX_OAUTH_CLIENTS) break;
        if (!Array.isArray(entry) || entry.length < 2) continue;
        const [cid, rec] = entry;
        if (typeof cid !== "string" || !cid || !rec || typeof rec !== "object") continue;
        oauthClients.set(cid, rec);
      }
    }
    if (Array.isArray(data.sessions)) {
      for (const entry of data.sessions) {
        if (sessions.size >= maxSessions) break;
        if (!Array.isArray(entry) || entry.length < 2) continue;
        const [sid, rec] = entry;
        if (typeof sid !== "string" || !SESSION_ID_RE.test(sid) || !rec || typeof rec !== "object") continue;
        const discAt = typeof rec.disconnectedAt === "number" ? rec.disconnectedAt : now;
        if (now - discAt > SESSION_IDLE_EVICT_MS) continue;
        const mcpClients = new Map();
        if (Array.isArray(rec.mcpClients)) {
          for (const c of rec.mcpClients) {
            if (!Array.isArray(c) || c.length < 2) continue;
            const [mcid, mc] = c;
            if (typeof mcid === "string" && mc && typeof mc.name === "string" && typeof mc.lastSeen === "number") {
              if (now - mc.lastSeen < 10 * 60 * 1000) {
                mcpClients.set(mcid, { name: mc.name, lastSeen: mc.lastSeen });
              }
            }
          }
        }
        sessions.set(sid, {
          id: sid,
          token: typeof rec.token === "string" ? rec.token : "",
          ownerToken: typeof rec.ownerToken === "string" ? rec.ownerToken : "",
          requireToken: rec.requireToken !== false,
          ws: null,
          visible: true,
          info: rec.info && typeof rec.info === "object" ? rec.info : {},
          lastSeen: typeof rec.lastSeen === "number" ? rec.lastSeen : now,
          disconnectedAt: discAt,
          pendingCalls: new Map(),
          mcpClients,
          reconnectWaiters: [],
        });
      }
    }
    if (Array.isArray(data.authCodes)) {
      for (const entry of data.authCodes) {
        if (!Array.isArray(entry) || entry.length < 2) continue;
        const [code, rec] = entry;
        if (
          typeof code === "string" &&
          rec &&
          typeof rec.expiresAt === "number" &&
          rec.expiresAt > now &&
          sessions.has(rec.sessionId)
        ) {
          authCodes.set(code, rec);
        }
      }
    }
    if (Array.isArray(data.accessTokens)) {
      for (const entry of data.accessTokens) {
        if (!Array.isArray(entry) || entry.length < 2) continue;
        const [tok, rec] = entry;
        if (
          typeof tok === "string" &&
          rec &&
          typeof rec.expiresAt === "number" &&
          rec.expiresAt > now &&
          sessions.has(rec.sessionId)
        ) {
          accessTokens.set(tok, rec);
        }
      }
    }
    if (Array.isArray(data.refreshTokens)) {
      for (const entry of data.refreshTokens) {
        if (!Array.isArray(entry) || entry.length < 2) continue;
        const [tok, rec] = entry;
        if (
          typeof tok === "string" &&
          rec &&
          typeof rec.expiresAt === "number" &&
          rec.expiresAt > now &&
          sessions.has(rec.sessionId)
        ) {
          refreshTokens.set(tok, rec);
        }
      }
    }
    logRelay(
      `state loaded (${stateFile}): sessions=${sessions.size} oauthClients=${oauthClients.size} accessTokens=${accessTokens.size} refreshTokens=${refreshTokens.size}`,
    );
  }

  loadStateSync();

  function getOrCreateSession(sessionId) {
    let s = sessions.get(sessionId);
    if (!s) {
      s = {
        id: sessionId,
        token: "",
        /** Secret proving ownership of this session_id across reconnects. */
        ownerToken: "",
        requireToken: true,
        ws: null,
        visible: true,
        info: {},
        lastSeen: Date.now(),
        disconnectedAt: null,
        /** @type {Map<string, { resolve, reject, timer }>} */
        pendingCalls: new Map(),
        /** @type {Map<string, { name: string, lastSeen: number }>} */
        mcpClients: new Map(),
        /** Waiters notified when tab reconnects. */
        reconnectWaiters: [],
      };
      sessions.set(sessionId, s);
    }
    return s;
  }

  function notifyTabClients(session) {
    if (!session.ws) return;
    const now = Date.now();
    const list = [];
    for (const [id, c] of session.mcpClients) {
      if (now - c.lastSeen < 10 * 60 * 1000) {
        list.push({ id, name: c.name, last_seen_ms: now - c.lastSeen });
      }
    }
    const oauthList = [];
    const seen = new Set();
    for (const t of accessTokens.values()) {
      if (t.sessionId === session.id && t.expiresAt > now && !seen.has(t.clientId)) {
        seen.add(t.clientId);
        oauthList.push({ client_id: t.clientId, name: t.clientName });
      }
    }
    session.ws.sendJson({ type: "clients", clients: list, oauth_clients: oauthList });
  }

  function revokeSessionTokens(sessionId, clientId = null) {
    for (const [k, v] of accessTokens) {
      if (v.sessionId === sessionId && (!clientId || v.clientId === clientId)) {
        accessTokens.delete(k);
      }
    }
    for (const [k, v] of refreshTokens) {
      if (v.sessionId === sessionId && (!clientId || v.clientId === clientId)) {
        refreshTokens.delete(k);
      }
    }
  }

  function verifyAuth(session, authHeader) {
    if (!session.requireToken) {
      return { ok: true, clientName: null };
    }
    if (!authHeader || typeof authHeader !== "string") {
      return { ok: false };
    }
    const given = authHeader.replace(/^Bearer\s+/i, "").trim();
    if (!given) return { ok: false };

    // 1. Static session token
    if (session.token && timingSafeEqualStr(given, session.token)) {
      return { ok: true, clientName: null };
    }
    // 2. OAuth 2.1 access token bound to this session
    const tok = accessTokens.get(given);
    if (tok && tok.sessionId === session.id && tok.expiresAt > Date.now()) {
      return { ok: true, clientName: tok.clientName || tok.clientId };
    }
    return { ok: false };
  }

  function waitForReconnect(session, ms) {
    if (session.ws) return Promise.resolve(true);
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        const idx = session.reconnectWaiters.indexOf(entry);
        if (idx >= 0) session.reconnectWaiters.splice(idx, 1);
        resolve(Boolean(session.ws));
      }, ms);
      const entry = {
        resolve: (ok) => {
          clearTimeout(timer);
          resolve(ok);
        },
      };
      session.reconnectWaiters.push(entry);
    });
  }

  function dispatchToTab(session, rpcMsg, clientName) {
    return new Promise(async (resolve, reject) => {
      if (!session.ws) {
        const back = await waitForReconnect(session, RECONNECT_GRACE_MS);
        if (!back || !session.ws) {
          logRelay(`dispatch offline sid=${sidShort(session.id)} client=${clientName} method=${rpcMsg?.method || ""}`);
          const hint =
            session.disconnectedAt !== null
              ? "The Rustudio Web browser tab is disconnected or backgrounded. If you are on iPhone Safari, switch back to the Rustudio tab and retry."
              : "No Rustudio Web tab is currently connected for this MCP URL. Open Rustudio Web and enable MCP.";
          reject(Object.assign(new Error(hint), { code: "TAB_OFFLINE" }));
          return;
        }
      }
      const reqId = randomHex(12);
      const timer = setTimeout(() => {
        session.pendingCalls.delete(reqId);
        logRelay(`dispatch timeout sid=${sidShort(session.id)} client=${clientName} method=${rpcMsg?.method || ""}`);
        reject(new Error("Rustudio Web tab did not respond in time (it may be backgrounded or frozen)."));
      }, CALL_TIMEOUT_MS);
      session.pendingCalls.set(reqId, { resolve, reject, timer });
      const sent = session.ws.sendJson({
        type: "request",
        id: reqId,
        client: clientName,
        message: rpcMsg,
      });
      if (!sent) {
        clearTimeout(timer);
        session.pendingCalls.delete(reqId);
        logRelay(`dispatch send-failed sid=${sidShort(session.id)} client=${clientName} method=${rpcMsg?.method || ""}`);
        reject(new Error("Could not deliver request to Rustudio Web tab (WebSocket closed)."));
      }
    });
  }

  // Periodic keepalive ping + idle session & expired token eviction
  const pingInterval = setInterval(() => {
    const now = Date.now();
    let changed = false;
    for (const [sid, s] of sessions) {
      if (s.ws) {
        s.ws.ping();
      } else if (s.disconnectedAt !== null && now - s.disconnectedAt > SESSION_IDLE_EVICT_MS) {
        revokeSessionTokens(sid);
        sessions.delete(sid);
        changed = true;
      }
    }
    for (const [k, v] of authCodes) {
      if (v.expiresAt < now) {
        authCodes.delete(k);
        changed = true;
      }
    }
    for (const [k, v] of accessTokens) {
      if (v.expiresAt < now) {
        accessTokens.delete(k);
        changed = true;
      }
    }
    for (const [k, v] of refreshTokens) {
      if (v.expiresAt < now) {
        refreshTokens.delete(k);
        changed = true;
      }
    }
    for (const [k, v] of pendingAuths) if (v.expiresAt < now) pendingAuths.delete(k);
    if (changed) scheduleSave();
  }, WS_PING_INTERVAL_MS);
  if (typeof pingInterval.unref === "function") pingInterval.unref();

  // -------------------------------------------------------------------------
  // WebSocket upgrade handler (`/__mcp_ws`)
  // -------------------------------------------------------------------------

  function isWsOriginAllowed(req) {
    const origin = req.headers.origin;
    if (!origin) return true; // non-browser clients (tests / CLI)
    const reqOrigin = requestOrigin(req, opts);
    if (origin === reqOrigin) return true;
    if (allowedWsOrigins && allowedWsOrigins.has(origin)) return true;
    return false;
  }

  function handleUpgrade(req, socket, head) {
    const url = new URL(req.url || "/", "http://localhost");
    if (url.pathname !== "/__mcp_ws") {
      return false;
    }
    const upgrade = String(req.headers.upgrade || "").toLowerCase();
    const key = req.headers["sec-websocket-key"];
    if (upgrade !== "websocket" || !key) {
      rejectUpgrade(socket, 400, "Bad Request", "Expected WebSocket upgrade");
      return true;
    }
    if (!isWsOriginAllowed(req)) {
      rejectUpgrade(socket, 403, "Forbidden", "Disallowed WebSocket origin");
      return true;
    }

    const clientIp = getClientIp(req);
    const curIpConns = wsConnsByIp.get(clientIp) || 0;
    if (curIpConns >= maxWsPerIp) {
      rejectUpgrade(socket, 429, "Too Many Requests", "Too many concurrent MCP connections from this IP");
      return true;
    }
    wsConnsByIp.set(clientIp, curIpConns + 1);
    let ipReleased = false;
    const releaseIp = () => {
      if (ipReleased) return;
      ipReleased = true;
      const n = (wsConnsByIp.get(clientIp) || 1) - 1;
      if (n <= 0) wsConnsByIp.delete(clientIp);
      else wsConnsByIp.set(clientIp, n);
    };

    const accept = crypto.createHash("sha1").update(String(key).trim() + WS_MAGIC).digest("base64");
    socket.write(
      `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`,
    );

    let boundSession = null;
    const conn = new WsConn(socket, head, {
      onMessage(msg) {
        if (!msg || typeof msg !== "object") return;
        const type = msg.type;
        if (type === "register") {
          const sid = String(msg.session || "").trim();
          const token = typeof msg.token === "string" ? msg.token : "";
          if (!SESSION_ID_RE.test(sid)) {
            conn.sendJson({ type: "error", message: "Invalid session id" });
            conn.close(1008, "Invalid session id");
            return;
          }
          const existing = sessions.get(sid);
          if (existing) {
            // Prevent session takeover: any active or recently-owned session requires
            // presenting the existing owner token to re-attach or replace the socket.
            const stillOwned =
              Boolean(existing.ws) ||
              (existing.disconnectedAt !== null && Date.now() - existing.disconnectedAt <= SESSION_IDLE_EVICT_MS);
            if (stillOwned && existing.ownerToken && !timingSafeEqualStr(token, existing.ownerToken)) {
              conn.sendJson({ type: "error", message: "Session id is already in use" });
              conn.close(1008, "Session id owned by another connection");
              return;
            }
          } else if (sessions.size >= maxSessions) {
            // Evict oldest disconnected session if possible, otherwise reject
            let evicted = false;
            for (const [oldSid, oldS] of sessions) {
              if (!oldS.ws) {
                revokeSessionTokens(oldSid);
                sessions.delete(oldSid);
                evicted = true;
                break;
              }
            }
            if (!evicted) {
              conn.sendJson({ type: "error", message: "MCP relay at capacity" });
              conn.close(1013, "Try again later");
              return;
            }
          }

          const s = getOrCreateSession(sid);
          // Replace any stale socket for this session (owner verified above).
          if (s.ws && s.ws !== conn) {
            try {
              s.ws.close(1000, "Replaced by newer connection");
            } catch {}
          }
          s.ws = conn;
          s.token = token;
          if (token) s.ownerToken = token;
          s.requireToken = msg.require_token !== false;
          s.info = msg.info && typeof msg.info === "object" ? msg.info : {};
          s.visible = msg.visible !== false;
          s.lastSeen = Date.now();
          s.disconnectedAt = null;
          boundSession = s;

          const origin = requestOrigin(req, opts);
          conn.sendJson({
            type: "registered",
            session: sid,
            mcp_url: `${origin}/__mcp/${sid}`,
          });
          logRelay(`register sid=${sidShort(sid)} ip=${clientIp} active=${[...sessions.values()].filter((x) => x.ws).length}`);
          // Wake any calls waiting briefly for reconnect (e.g. iOS Safari tab resume)
          for (const w of s.reconnectWaiters.splice(0)) {
            w.resolve(true);
          }
          notifyTabClients(s);
          scheduleSave();
          return;
        }

        if (!boundSession) {
          conn.sendJson({ type: "error", message: "Must register first" });
          return;
        }
        boundSession.lastSeen = Date.now();

        if (type === "ping") {
          conn.sendJson({ type: "pong" });
        } else if (type === "settings") {
          if (typeof msg.token === "string") {
            boundSession.token = msg.token;
            if (msg.token) boundSession.ownerToken = msg.token;
          }
          if (typeof msg.require_token === "boolean") boundSession.requireToken = msg.require_token;
          if (msg.info && typeof msg.info === "object") boundSession.info = msg.info;
          scheduleSave();
        } else if (type === "visibility") {
          boundSession.visible = Boolean(msg.visible);
        } else if (type === "response") {
          const id = String(msg.id || "");
          const pending = boundSession.pendingCalls.get(id);
          if (pending) {
            clearTimeout(pending.timer);
            boundSession.pendingCalls.delete(id);
            pending.resolve({
              response: msg.response ?? null,
              initialized: msg.initialized ?? null,
            });
          }
        } else if (type === "auth_decision") {
          const authId = String(msg.auth_id || "");
          const pa = pendingAuths.get(authId);
          if (pa && pa.sessionId === boundSession.id) {
            pa.decision = msg.approved ? "approved" : "denied";
            logRelay(`oauth ${pa.decision} sid=${sidShort(boundSession.id)} client=${pa.clientName || pa.clientId || "?"}`);
          }
        } else if (type === "revoke_all") {
          revokeSessionTokens(boundSession.id);
          notifyTabClients(boundSession);
          scheduleSave();
        } else if (type === "revoke_client") {
          const cid = String(msg.client_id || "");
          if (cid) revokeSessionTokens(boundSession.id, cid);
          notifyTabClients(boundSession);
          scheduleSave();
        }
      },
      onClose() {
        releaseIp();
        if (boundSession && boundSession.ws === conn) {
          const aborted = boundSession.pendingCalls.size;
          boundSession.ws = null;
          boundSession.disconnectedAt = Date.now();
          logRelay(`close sid=${sidShort(boundSession.id)} abortedCalls=${aborted} active=${[...sessions.values()].filter((x) => x.ws).length}`);
          for (const [id, pending] of boundSession.pendingCalls) {
            clearTimeout(pending.timer);
            pending.reject(
              new Error(
                "Rustudio Web tab disconnected mid-call (on iPhone Safari, switching apps pauses the tab).",
              ),
            );
            boundSession.pendingCalls.delete(id);
          }
          scheduleSave();
        }
      },
    });

    return true;
  }

  // -------------------------------------------------------------------------
  // OAuth 2.1 Authorization Server endpoints
  // -------------------------------------------------------------------------

  async function resolveClientInfo(clientId, redirectUri) {
    // 1. Registered via DCR
    const reg = oauthClients.get(clientId);
    if (reg) {
      if (reg.redirect_uris.length > 0 && !reg.redirect_uris.includes(redirectUri)) {
        return { error: "redirect_uri does not match registered client" };
      }
      return { clientName: reg.client_name || clientId, redirectUri };
    }
    // 2. CIMD (MCP 2025-11-25): client_id is an HTTPS URL hosting metadata JSON
    if (typeof clientId === "string" && clientId.startsWith("https://")) {
      try {
        const res = await fetch(clientId, { headers: { Accept: "application/json" } });
        if (res.ok) {
          const doc = await res.json();
          const uris = Array.isArray(doc.redirect_uris) ? doc.redirect_uris : [];
          if (uris.length > 0 && !uris.includes(redirectUri)) {
            return { error: "redirect_uri not listed in client metadata document" };
          }
          return { clientName: String(doc.client_name || new URL(clientId).hostname), redirectUri };
        }
      } catch {
        // Fall through to allow HTTPS redirect_uri on user-consented flow
      }
      try {
        const u = new URL(redirectUri);
        if (u.protocol === "https:" || u.hostname === "localhost" || u.hostname === "127.0.0.1") {
          return { clientName: new URL(clientId).hostname, redirectUri };
        }
      } catch {}
    }
    // 3. Fallback for pre-configured or well-known redirect URIs (still requires user approval/token!)
    try {
      const u = new URL(redirectUri);
      if (u.protocol === "https:" || u.hostname === "localhost" || u.hostname === "127.0.0.1") {
        return { clientName: clientId || u.hostname, redirectUri };
      }
    } catch {}
    return { error: "Invalid redirect_uri" };
  }

  function parseSessionFromResource(resource, urlObj) {
    const explicit = urlObj.searchParams.get("session");
    if (explicit && SESSION_ID_RE.test(explicit)) return explicit;
    if (typeof resource === "string") {
      const m = /\/__mcp\/([a-zA-Z0-9_-]{8,64})(?:\/mcp)?\/?$/.exec(resource);
      if (m) return m[1];
    }
    return null;
  }

  function mintAuthCodeRedirect(pa, origin) {
    const code = randomHex(24);
    authCodes.set(code, {
      sessionId: pa.sessionId,
      clientId: pa.clientId,
      clientName: pa.clientName,
      redirectUri: pa.redirectUri,
      codeChallenge: pa.codeChallenge,
      expiresAt: Date.now() + AUTH_CODE_TTL_MS,
    });
    scheduleSave();
    const redir = new URL(pa.redirectUri);
    redir.searchParams.set("code", code);
    if (pa.state) redir.searchParams.set("state", pa.state);
    if (origin) redir.searchParams.set("iss", origin);
    return redir.toString();
  }

  async function handleOAuth(req, res, url) {
    const origin = requestOrigin(req, opts);
    const pathname = url.pathname;
    const isRead = req.method === "GET" || req.method === "HEAD";

    if (req.method === "OPTIONS") {
      res.writeHead(204, corsHeaders(req));
      res.end();
      return true;
    }

    // RFC 9728 Protected Resource Metadata (root, path-inserted, and path-appended)
    const appendedPrm = /^(\/__mcp\/[a-zA-Z0-9_-]{8,64}(?:\/mcp)?)\/\.well-known\/oauth-protected-resource\/?$/.exec(pathname);
    if (
      isRead &&
      (pathname === "/.well-known/oauth-protected-resource" ||
        pathname.startsWith("/.well-known/oauth-protected-resource/__mcp/") ||
        appendedPrm)
    ) {
      let resource;
      if (appendedPrm) {
        resource = `${origin}${appendedPrm[1]}`;
      } else {
        const suffix = pathname.slice("/.well-known/oauth-protected-resource".length);
        resource = suffix ? `${origin}${suffix}` : `${origin}/__mcp`;
      }
      logRelay(`oauth-meta ${req.method} ${redactPath(pathname)} -> 200 ua=${shortUa(req)}`);
      sendJson(req, res, 200, {
        resource,
        authorization_servers: [origin],
        bearer_methods_supported: ["header"],
        scopes_supported: ["mcp:tools"],
      });
      return true;
    }

    // RFC 8414 Authorization Server Metadata (also OIDC alias)
    if (
      isRead &&
      (pathname === "/.well-known/oauth-authorization-server" ||
        pathname === "/.well-known/openid-configuration")
    ) {
      logRelay(`oauth-meta ${req.method} ${redactPath(pathname)} -> 200 ua=${shortUa(req)}`);
      sendJson(req, res, 200, {
        issuer: origin,
        authorization_endpoint: `${origin}/__mcp_oauth/authorize`,
        token_endpoint: `${origin}/__mcp_oauth/token`,
        registration_endpoint: `${origin}/__mcp_oauth/register`,
        response_types_supported: ["code"],
        grant_types_supported: ["authorization_code", "refresh_token"],
        token_endpoint_auth_methods_supported: ["none", "client_secret_post", "client_secret_basic"],
        code_challenge_methods_supported: ["S256"],
        scopes_supported: ["mcp:tools"],
        authorization_response_iss_parameter_supported: true,
        client_id_metadata_document_supported: true,
      });
      return true;
    }

    // Path-scoped AS metadata probes (e.g. `/.well-known/oauth-authorization-server/__mcp/<id>`
    // or `/__mcp/<id>/.well-known/openid-configuration`): return 404 immediately with CORS headers
    // so RFC 8414 / MCP clients cleanly fall back to root `/.well-known/oauth-authorization-server`.
    if (
      isRead &&
      (pathname.startsWith("/.well-known/oauth-authorization-server/") ||
        pathname.startsWith("/.well-known/openid-configuration/") ||
        /^\/__mcp\/[a-zA-Z0-9_-]{8,64}(?:\/mcp)?\/\.well-known\/(?:oauth-authorization-server|openid-configuration)\/?$/.test(
          pathname,
        ))
    ) {
      logRelay(`oauth-meta ${req.method} ${redactPath(pathname)} -> 404 ua=${shortUa(req)}`);
      sendJson(req, res, 404, { error: "not_found" });
      return true;
    }

    // RFC 7591 Dynamic Client Registration
    if (req.method === "POST" && pathname === "/__mcp_oauth/register") {
      const clientIp = getClientIp(req);
      if (!dcrLimiter.hit(clientIp)) {
        logRelay(`oauth-dcr -> 429 ip=${clientIp} ua=${shortUa(req)}`);
        sendJson(req, res, 429, { error: "too_many_requests" }, { "Retry-After": "60" });
        return true;
      }
      let body;
      try {
        body = JSON.parse((await readBody(req, 64 * 1024)).toString("utf8"));
      } catch {
        logRelay(`oauth-dcr -> 400 invalid_json ua=${shortUa(req)}`);
        sendJson(req, res, 400, { error: "invalid_client_metadata" });
        return true;
      }
      const redirectUris = Array.isArray(body.redirect_uris)
        ? body.redirect_uris.filter((u) => typeof u === "string" && u.length < 2048)
        : [];
      const clientId = `rsw_${randomHex(12)}`;
      const clientName = String(body.client_name || "MCP Web Client").slice(0, 120);
      const requestedAuthMethod =
        body.token_endpoint_auth_method === "client_secret_post" ||
        body.token_endpoint_auth_method === "client_secret_basic"
          ? body.token_endpoint_auth_method
          : "none";
      const record = {
        client_id: clientId,
        client_name: clientName,
        redirect_uris: redirectUris,
        grant_types: ["authorization_code", "refresh_token"],
        response_types: ["code"],
        token_endpoint_auth_method: requestedAuthMethod,
        client_id_issued_at: Math.floor(Date.now() / 1000),
      };
      if (requestedAuthMethod !== "none") {
        record.client_secret = `rsw_cs_${randomHex(24)}`;
        record.client_secret_expires_at = 0;
      }
      if (oauthClients.size >= MAX_OAUTH_CLIENTS) {
        const oldest = oauthClients.keys().next().value;
        if (oldest) oauthClients.delete(oldest);
      }
      oauthClients.set(clientId, record);
      scheduleSave();
      logRelay(
        `oauth-dcr -> 201 client=${JSON.stringify(clientName)} auth=${requestedAuthMethod} reqAuth=${body.token_endpoint_auth_method || "-"} uris=${redirectUris.length} ua=${shortUa(req)}`,
      );
      sendJson(req, res, 201, record);
      return true;
    }

    // Authorization endpoint: poll status for in-tab approval
    if (req.method === "GET" && pathname === "/__mcp_oauth/status") {
      const authId = url.searchParams.get("auth_id") || "";
      const pa = pendingAuths.get(authId);
      if (!pa || pa.expiresAt < Date.now()) {
        sendJson(req, res, 404, { status: "expired" });
        return true;
      }
      if (pa.decision === "approved") {
        pendingAuths.delete(authId);
        sendJson(req, res, 200, { status: "approved", redirect: mintAuthCodeRedirect(pa, origin) });
        return true;
      }
      if (pa.decision === "denied") {
        pendingAuths.delete(authId);
        const redir = new URL(pa.redirectUri);
        redir.searchParams.set("error", "access_denied");
        if (pa.state) redir.searchParams.set("state", pa.state);
        redir.searchParams.set("iss", origin);
        sendJson(req, res, 200, { status: "denied", redirect: redir.toString() });
        return true;
      }
      sendJson(req, res, 200, { status: "pending" });
      return true;
    }

    // OAuth 2.1 Authorization page (GET)
    if (req.method === "GET" && pathname === "/__mcp_oauth/authorize") {
      const clientId = url.searchParams.get("client_id") || "";
      const redirectUri = url.searchParams.get("redirect_uri") || "";
      const responseType = url.searchParams.get("response_type") || "";
      const state = url.searchParams.get("state") || "";
      const codeChallenge = url.searchParams.get("code_challenge") || "";
      const codeChallengeMethod = url.searchParams.get("code_challenge_method") || "";
      const resource = url.searchParams.get("resource") || "";

      const regClient = oauthClients.get(clientId);
      const isConfidential = Boolean(regClient?.client_secret);
      const pkceValid = codeChallenge
        ? codeChallengeMethod === "S256"
        : isConfidential;

      if (responseType !== "code" || !redirectUri || !pkceValid) {
        logRelay(
          `oauth-authz -> 400 invalid_request rt=${responseType || "-"} pkce=${codeChallenge ? codeChallengeMethod || "-" : "none"} ua=${shortUa(req)}`,
        );
        sendHtml(req, res, 400, "<h1>Invalid OAuth request</h1><p>Requires response_type=code and PKCE S256.</p>");
        return true;
      }
      const clientInfo = await resolveClientInfo(clientId, redirectUri);
      if (clientInfo.error) {
        logRelay(`oauth-authz -> 400 invalid_client reason=${JSON.stringify(clientInfo.error)} ua=${shortUa(req)}`);
        sendHtml(req, res, 400, `<h1>Invalid client</h1><p>${escapeHtml(clientInfo.error)}</p>`);
        return true;
      }

      const sessionId = parseSessionFromResource(resource, url) || "";
      logRelay(
        `oauth-authz -> 200 client=${JSON.stringify(clientInfo.clientName)} sid=${sidShort(sessionId) || "none"} hasRes=${resource ? 1 : 0} pkce=${codeChallenge ? codeChallengeMethod : "none"} ua=${shortUa(req)}`,
      );
      const authId = randomHex(16);
      const pa = {
        authId,
        sessionId,
        clientId,
        clientName: clientInfo.clientName,
        redirectUri: clientInfo.redirectUri,
        state,
        codeChallenge,
        decision: null,
        expiresAt: Date.now() + AUTH_CODE_TTL_MS,
      };
      pendingAuths.set(authId, pa);

      const liveSession = sessionId ? sessions.get(sessionId) : null;
      const tabConnected = Boolean(liveSession?.ws);
      if (tabConnected) {
        liveSession.ws.sendJson({
          type: "auth_request",
          auth_id: authId,
          client_name: clientInfo.clientName,
          client_id: clientId,
        });
      }

      const html = `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Connect to Rustudio Web MCP</title>
<style>
  body{font-family:system-ui,-apple-system,sans-serif;background:#111318;color:#e8ecf1;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;padding:16px;box-sizing:border-box}
  .card{background:#1a1e26;border:1px solid #2c3340;border-radius:12px;max-width:440px;width:100%;padding:24px;box-shadow:0 12px 32px rgba(0,0,0,.4)}
  h1{font-size:1.2rem;margin:0 0 8px}
  p{color:#a8b3c2;font-size:.92rem;line-height:1.45;margin:8px 0}
  label{display:block;font-size:.82rem;color:#c7d0dc;margin:12px 0 4px}
  input{width:100%;box-sizing:border-box;padding:10px 12px;border-radius:8px;border:1px solid #353e4e;background:#101319;color:#fff;font-family:ui-monospace,monospace;font-size:.9rem}
  .row{display:flex;gap:10px;margin-top:16px}
  button{flex:1;padding:10px 14px;border-radius:8px;border:none;font-weight:600;cursor:pointer;font-size:.95rem}
  .allow{background:#3b82f6;color:#fff}
  .deny{background:#2b313d;color:#d1d9e6}
  .badge{display:inline-block;background:#1f3b2c;color:#6ee7b7;padding:4px 8px;border-radius:6px;font-size:.8rem;margin:6px 0}
</style></head><body><div class="card">
  <h1>Connect ${escapeHtml(clientInfo.clientName)} to Rustudio Web</h1>
  <p>This grants the AI client permission to call enabled MCP tools in your open Rustudio Web tab.</p>
  ${tabConnected ? `<div class="badge" id="status">Waiting for approval in your Rustudio Web tab…</div>` : ""}
  <form method="POST" action="/__mcp_oauth/authorize">
    <input type="hidden" name="auth_id" value="${escapeHtml(authId)}">
    ${sessionId ? `<input type="hidden" name="session_id" value="${escapeHtml(sessionId)}">` : `<label>Session ID (from Rustudio Web MCP panel)</label><input name="session_id" required placeholder="e.g. a1b2c3d4e5f67890">`}
    <label>MCP Token (shown in Rustudio Web → MCP → Settings)</label>
    <input name="token" type="password" autocomplete="off" placeholder="Paste token to approve from here">
    <div class="row">
      <button class="allow" type="submit" name="action" value="allow">Authorize</button>
      <button class="deny" type="submit" name="action" value="deny">Cancel</button>
    </div>
  </form>
</div>
${tabConnected ? `<script>
setInterval(async()=>{try{const r=await fetch('/__mcp_oauth/status?auth_id=${encodeURIComponent(authId)}');const j=await r.json();if(j.redirect){location.href=j.redirect;}}catch{}},1000);
</script>` : ""}
</body></html>`;
      sendHtml(req, res, 200, html);
      return true;
    }

    // OAuth 2.1 Authorization submission (POST)
    if (req.method === "POST" && pathname === "/__mcp_oauth/authorize") {
      const raw = (await readBody(req, 32 * 1024)).toString("utf8");
      const form = new URLSearchParams(raw);
      const authId = form.get("auth_id") || "";
      const action = form.get("action") || "deny";
      const token = (form.get("token") || "").trim();
      const formSession = (form.get("session_id") || "").trim();

      const pa = pendingAuths.get(authId);
      if (!pa || pa.expiresAt < Date.now()) {
        sendHtml(req, res, 400, "<h1>Authorization expired</h1><p>Please restart the connection.</p>");
        return true;
      }
      if (action !== "allow") {
        pendingAuths.delete(authId);
        const redir = new URL(pa.redirectUri);
        redir.searchParams.set("error", "access_denied");
        if (pa.state) redir.searchParams.set("state", pa.state);
        redir.searchParams.set("iss", origin);
        res.writeHead(302, { Location: redir.toString() });
        res.end();
        return true;
      }

      const sid = pa.sessionId || formSession;
      const session = sid ? sessions.get(sid) : null;
      if (!session) {
        sendHtml(req, res, 404, "<h1>Session not found</h1><p>Make sure Rustudio Web is open with MCP enabled.</p>");
        return true;
      }
      if (session.requireToken && !timingSafeEqualStr(token, session.token)) {
        sendHtml(req, res, 403, "<h1>Wrong MCP token</h1><p>Copy the token from Rustudio Web → MCP → Settings and try again.</p>");
        return true;
      }

      pa.sessionId = sid;
      pendingAuths.delete(authId);
      const location = mintAuthCodeRedirect(pa, origin);
      res.writeHead(302, { Location: location });
      res.end();
      return true;
    }

    // OAuth 2.1 Token endpoint (POST)
    if (req.method === "POST" && pathname === "/__mcp_oauth/token") {
      const raw = (await readBody(req, 32 * 1024)).toString("utf8");
      const ct = String(req.headers["content-type"] || "");
      let params;
      if (ct.includes("application/json")) {
        try {
          const j = JSON.parse(raw);
          params = new URLSearchParams(Object.entries(j).map(([k, v]) => [k, String(v ?? "")]));
        } catch {
          sendJson(req, res, 400, { error: "invalid_request" });
          return true;
        }
      } else {
        params = new URLSearchParams(raw);
      }

      const basic = parseBasicAuth(req);
      const reqClientId = basic?.clientId || params.get("client_id") || "";
      const reqClientSecret = basic?.clientSecret || params.get("client_secret") || "";
      const verifyClientCredentials = (expectedClientId) => {
        if (expectedClientId && reqClientId && reqClientId !== expectedClientId) {
          return false;
        }
        const reg = expectedClientId ? oauthClients.get(expectedClientId) : null;
        if (reg?.client_secret) {
          if (!reqClientSecret || !timingSafeEqualStr(reqClientSecret, reg.client_secret)) {
            return false;
          }
        }
        return true;
      };

      const grantType = params.get("grant_type") || "";
      const authMode = basic ? "basic" : reqClientSecret ? "post" : "none";
      if (grantType === "authorization_code") {
        const code = params.get("code") || "";
        const verifier = params.get("code_verifier") || "";
        const redirectUri = params.get("redirect_uri") || "";
        const rec = authCodes.get(code);
        authCodes.delete(code); // single-use
        if (!rec || rec.expiresAt < Date.now()) {
          logRelay(`oauth-token grant=authorization_code -> 400 invalid_grant auth=${authMode} ua=${shortUa(req)}`);
          sendJson(req, res, 400, { error: "invalid_grant", error_description: "Authorization code expired or invalid" });
          return true;
        }
        if (!verifyClientCredentials(rec.clientId)) {
          logRelay(`oauth-token grant=authorization_code -> 401 invalid_client auth=${authMode} ua=${shortUa(req)}`);
          sendJson(req, res, 401, { error: "invalid_client", error_description: "Client authentication failed" });
          return true;
        }
        if (redirectUri && redirectUri !== rec.redirectUri) {
          logRelay(`oauth-token grant=authorization_code -> 400 redirect_uri_mismatch auth=${authMode} ua=${shortUa(req)}`);
          sendJson(req, res, 400, { error: "invalid_grant", error_description: "redirect_uri mismatch" });
          return true;
        }
        if (rec.codeChallenge) {
          const computed = base64url(crypto.createHash("sha256").update(verifier).digest());
          if (!timingSafeEqualStr(computed, rec.codeChallenge)) {
            logRelay(`oauth-token grant=authorization_code -> 400 pkce_failed auth=${authMode} ua=${shortUa(req)}`);
            sendJson(req, res, 400, { error: "invalid_grant", error_description: "PKCE verification failed" });
            return true;
          }
        }
        const access = `rsw_at_${randomHex(24)}`;
        const refresh = `rsw_rt_${randomHex(24)}`;
        accessTokens.set(access, {
          sessionId: rec.sessionId,
          clientId: rec.clientId,
          clientName: rec.clientName,
          expiresAt: Date.now() + ACCESS_TOKEN_TTL_SEC * 1000,
        });
        refreshTokens.set(refresh, {
          sessionId: rec.sessionId,
          clientId: rec.clientId,
          clientName: rec.clientName,
          expiresAt: Date.now() + REFRESH_TOKEN_TTL_MS,
        });
        const s = sessions.get(rec.sessionId);
        if (s) notifyTabClients(s);
        scheduleSave();
        logRelay(`oauth-token grant=authorization_code -> 200 sid=${sidShort(rec.sessionId)} auth=${authMode} ua=${shortUa(req)}`);
        sendJson(req, res, 200, {
          access_token: access,
          token_type: "Bearer",
          expires_in: ACCESS_TOKEN_TTL_SEC,
          refresh_token: refresh,
          scope: "mcp:tools",
        });
        return true;
      }

      if (grantType === "refresh_token") {
        const rt = params.get("refresh_token") || "";
        const rec = refreshTokens.get(rt);
        if (!rec || rec.expiresAt < Date.now()) {
          if (refreshTokens.delete(rt)) scheduleSave();
          logRelay(`oauth-token grant=refresh_token -> 400 invalid_grant auth=${authMode} ua=${shortUa(req)}`);
          sendJson(req, res, 400, { error: "invalid_grant", error_description: "Refresh token expired or revoked" });
          return true;
        }
        if (!verifyClientCredentials(rec.clientId)) {
          logRelay(`oauth-token grant=refresh_token -> 401 invalid_client auth=${authMode} ua=${shortUa(req)}`);
          sendJson(req, res, 401, { error: "invalid_client", error_description: "Client authentication failed" });
          return true;
        }
        const access = `rsw_at_${randomHex(24)}`;
        accessTokens.set(access, {
          sessionId: rec.sessionId,
          clientId: rec.clientId,
          clientName: rec.clientName,
          expiresAt: Date.now() + ACCESS_TOKEN_TTL_SEC * 1000,
        });
        scheduleSave();
        logRelay(`oauth-token grant=refresh_token -> 200 sid=${sidShort(rec.sessionId)} auth=${authMode} ua=${shortUa(req)}`);
        sendJson(req, res, 200, {
          access_token: access,
          token_type: "Bearer",
          expires_in: ACCESS_TOKEN_TTL_SEC,
          refresh_token: rt,
          scope: "mcp:tools",
        });
        return true;
      }

      logRelay(`oauth-token grant=${grantType || "-"} -> 400 unsupported_grant_type ua=${shortUa(req)}`);
      sendJson(req, res, 400, { error: "unsupported_grant_type" });
      return true;
    }

    logRelay(`oauth-unhandled ${req.method} ${redactPath(pathname)} ua=${shortUa(req)}`);
    return false;
  }

  // -------------------------------------------------------------------------
  // Streamable HTTP MCP Endpoint (`/__mcp/<sessionId>` or `/__mcp/<sessionId>/mcp`)
  // -------------------------------------------------------------------------

  async function handleHttp(req, res) {
    const url = new URL(req.url || "/", "http://localhost");
    const pathname = url.pathname;

    // OAuth discovery & endpoints
    if (
      pathname.startsWith("/.well-known/oauth-") ||
      pathname === "/.well-known/openid-configuration" ||
      pathname.startsWith("/.well-known/openid-configuration/") ||
      pathname.startsWith("/__mcp_oauth/") ||
      /^\/__mcp\/[a-zA-Z0-9_-]{8,64}(?:\/mcp)?\/\.well-known\/(?:oauth-protected-resource|oauth-authorization-server|openid-configuration)\/?$/.test(
        pathname,
      )
    ) {
      return await handleOAuth(req, res, url);
    }

    // Health / status check
    if ((req.method === "GET" || req.method === "HEAD") && pathname === "/__mcp_health") {
      sendJson(req, res, 200, { ok: true, active_tabs: [...sessions.values()].filter((s) => Boolean(s.ws)).length });
      return true;
    }

    const match = /^\/__mcp\/([a-zA-Z0-9_-]{8,64})(?:\/mcp)?\/?$/.exec(pathname);
    if (!match) {
      if (pathname === "/__mcp" || pathname.startsWith("/__mcp/")) {
        logRelay(`mcp-unhandled ${req.method} ${redactPath(pathname)} ua=${shortUa(req)}`);
      }
      return false;
    }

    const sessionId = match[1];
    if (req.method === "OPTIONS") {
      res.writeHead(204, corsHeaders(req));
      res.end();
      return true;
    }

    const origin = requestOrigin(req, opts);
    const clientIp = getClientIp(req);
    if (!authFailLimiter.check(clientIp)) {
      sendJson(
        req,
        res,
        429,
        { error: "rustudio web MCP: too many failed authentication attempts; try again in a minute" },
        { "Retry-After": "60" },
      );
      return true;
    }

    const session = sessions.get(sessionId);
    const auth = session ? verifyAuth(session, req.headers.authorization) : { ok: false };
    if (!session || !auth.ok) {
      // Return identical 401 whether the session exists or not (prevents session ID enumeration).
      authFailLimiter.hit(clientIp);
      logRelay(
        `mcp-401 ${req.method} ${redactPath(pathname)} hasAuth=${req.headers.authorization ? 1 : 0} live=${session?.ws ? 1 : 0} ua=${shortUa(req)}`,
      );
      const prm = `${origin}/.well-known/oauth-protected-resource${pathname}`;
      sendJson(
        req,
        res,
        401,
        { error: "rustudio web MCP: missing or wrong token (Authorization: Bearer <token> or OAuth 2.1)" },
        { "WWW-Authenticate": `Bearer resource_metadata="${prm}"` },
      );
      return true;
    }

    if (req.method === "HEAD") {
      res.writeHead(200, { ...corsHeaders(req), "Cache-Control": "no-store" });
      res.end();
      return true;
    }

    if (req.method === "GET") {
      res.writeHead(405, { Allow: "POST, DELETE, OPTIONS, HEAD", ...corsHeaders(req) });
      res.end();
      return true;
    }

    if (req.method === "DELETE") {
      const mcpSid = req.headers["mcp-session-id"];
      if (typeof mcpSid === "string" && mcpSid) {
        if (session.mcpClients.delete(mcpSid)) scheduleSave();
        notifyTabClients(session);
      }
      res.writeHead(200, { ...corsHeaders(req) });
      res.end();
      return true;
    }

    if (req.method !== "POST") {
      res.writeHead(405, { Allow: "POST, DELETE, OPTIONS, HEAD", ...corsHeaders(req) });
      res.end();
      return true;
    }

    let msg;
    try {
      const raw = await readBody(req);
      msg = JSON.parse(raw.toString("utf8"));
    } catch (e) {
      const status = e?.status === 413 ? 413 : 400;
      sendJson(req, res, status, {
        jsonrpc: "2.0",
        id: null,
        error: { code: -32700, message: `Parse error: ${e?.message || e}` },
      });
      return true;
    }

    const mcpSid = typeof req.headers["mcp-session-id"] === "string" ? req.headers["mcp-session-id"] : null;
    let clientName = auth.clientName || "client";
    if (mcpSid && session.mcpClients.has(mcpSid)) {
      const c = session.mcpClients.get(mcpSid);
      c.lastSeen = Date.now();
      clientName = c.name;
    }

    // Notifications (no id): return 202 immediately as Streamable HTTP requires
    if (msg.id === undefined || msg.id === null) {
      res.writeHead(202, { ...corsHeaders(req) });
      res.end();
      return true;
    }

    const acceptsSse = String(req.headers.accept || "").includes("text/event-stream");
    let sseStarted = false;
    let sseUpgradeTimer = null;
    let sseKeepaliveTimer = null;

    const cleanupSse = () => {
      if (sseUpgradeTimer) clearTimeout(sseUpgradeTimer);
      if (sseKeepaliveTimer) clearInterval(sseKeepaliveTimer);
      sseUpgradeTimer = null;
      sseKeepaliveTimer = null;
    };

    if (acceptsSse && msg.method === "tools/call") {
      sseUpgradeTimer = setTimeout(() => {
        if (res.writableEnded || res.headersSent) return;
        sseStarted = true;
        res.writeHead(200, {
          "Content-Type": "text/event-stream; charset=utf-8",
          "Cache-Control": "no-store",
          Connection: "keep-alive",
          ...corsHeaders(req),
        });
        res.write(": keepalive\n\n");
        sseKeepaliveTimer = setInterval(() => {
          if (!res.writableEnded) res.write(": keepalive\n\n");
        }, SSE_KEEPALIVE_MS);
      }, SSE_UPGRADE_AFTER_MS);
    }

    res.on("close", cleanupSse);

    try {
      const reply = await dispatchToTab(session, msg, clientName);
      cleanupSse();
      if (res.writableEnded) return true;

      const extraHeaders = {};
      if (reply.initialized) {
        const newSid = randomHex(16);
        session.mcpClients.set(newSid, { name: String(reply.initialized), lastSeen: Date.now() });
        extraHeaders["Mcp-Session-Id"] = newSid;
        if (typeof reply.response?.result?.protocolVersion === "string") {
          extraHeaders["Mcp-Protocol-Version"] = reply.response.result.protocolVersion;
        }
        notifyTabClients(session);
        scheduleSave();
      }

      if (sseStarted) {
        if (reply.response !== null && reply.response !== undefined) {
          res.write(`event: message\ndata: ${JSON.stringify(reply.response)}\n\n`);
        }
        res.end();
      } else if (reply.response !== null && reply.response !== undefined) {
        sendJson(req, res, 200, reply.response, extraHeaders);
      } else {
        res.writeHead(202, { ...corsHeaders(req), ...extraHeaders });
        res.end();
      }
    } catch (err) {
      cleanupSse();
      if (res.writableEnded) return true;
      const errResp =
        msg.method === "tools/call"
          ? {
              jsonrpc: "2.0",
              id: msg.id,
              result: {
                content: [{ type: "text", text: err?.message || String(err) }],
                isError: true,
              },
            }
          : {
              jsonrpc: "2.0",
              id: msg.id,
              error: { code: -32000, message: err?.message || String(err) },
            };
      if (sseStarted) {
        res.write(`event: message\ndata: ${JSON.stringify(errResp)}\n\n`);
        res.end();
      } else {
        sendJson(req, res, 200, errResp);
      }
    }
    return true;
  }

  function close() {
    relayClosed = true;
    clearInterval(pingInterval);
    flushStateSync();
    for (const s of sessions.values()) {
      if (s.ws) s.ws.close(1001, "Server shutting down");
    }
    sessions.clear();
  }

  return { handleHttp, handleUpgrade, close, flushStateSync, _sessions: sessions };
}

/**
 * Attach the MCP WebSocket + Streamable HTTP + OAuth 2.1 relay to a Node HTTP server.
 * Returns `{ handleHttp, close }` so the server's request handler can delegate MCP routes.
 */
export function attachMcpRelay(server, opts = {}) {
  const relay = createMcpRelay(opts);
  server.on("upgrade", (req, socket, head) => {
    relay.handleUpgrade(req, socket, head);
  });
  return relay;
}
