// Real DOM Luau Script Editor overlay for Rustudio Web.
// Mounted over the egui Script Editor's `code_rect` on wasm32 so users get 100%
// native browser/OS text behavior: direct long-press Paste/Copy/Cut/Select All,
// iOS/Android teardrop selection handles & magnifying loupe, 3-finger undo/paste,
// spacebar trackpad cursor, native browser undo stack, and smooth inertial scroll.
(() => {
  if (typeof window === "undefined" || typeof document === "undefined") return;
  try {
    const params = new URLSearchParams(window.location.search || "");
    if (params.get("dom_editor") === "0") {
      window.__rswScriptDomDisabled = true;
      return;
    }
  } catch {}

  const KEYWORDS = new Set([
    "and", "break", "continue", "do", "else", "elseif", "end", "export",
    "false", "for", "function", "if", "in", "local", "nil", "not", "or",
    "repeat", "return", "then", "true", "type", "typeof", "until", "while",
    "const",
  ]);

  const BUILTINS = new Set([
    "game", "workspace", "script", "plugin", "shared", "_G", "_VERSION",
    "Instance", "Vector3", "Vector2", "Vector3int16", "Vector2int16",
    "CFrame", "Color3", "BrickColor", "UDim", "UDim2", "Rect", "Ray",
    "Region3", "Region3int16", "NumberRange", "NumberSequence",
    "NumberSequenceKeypoint", "ColorSequence", "ColorSequenceKeypoint",
    "TweenInfo", "PhysicalProperties", "Faces", "Axes", "Font", "DateTime",
    "Random", "OverlapParams", "RaycastParams", "Enum", "Content",
    "SharedTable", "DockWidgetPluginGuiInfo", "SecurityCapabilities",
    "task", "math", "string", "table", "buffer", "bit32", "coroutine",
    "os", "utf8", "debug", "vector", "print", "warn", "error", "assert",
    "pcall", "xpcall", "require", "pairs", "ipairs", "next", "tonumber",
    "tostring", "select", "unpack", "setmetatable", "getmetatable",
    "rawget", "rawset", "rawequal", "rawlen", "newproxy", "tick", "time",
    "elapsedTime", "wait", "spawn", "delay", "settings", "UserSettings",
  ]);

  const TYPES = new Set([
    "any", "boolean", "buffer", "never", "nil", "number", "string",
    "thread", "unknown", "userdata",
  ]);

  const BLOCK_OPEN_RE = /\b(then|do|else|repeat)\s*$|\bfunction\b[^)]*\)\s*$|[\{\(]\s*$/;
  const STYLE_ID = "rsw-script-overlay-style";

  // The canvas is below the editor. Cut a hole for its dialog without
  // replacing the scrolled textarea or changing the zoom wrapper's layout.
  function syncColorDialog(root, dialog, width, height) {
    if (!dialog) {
      if (root.inert) {
        root.inert = false;
        root.style.clipPath = "";
        root.style.removeProperty("--rsw-dialog-scrim");
      }
      return;
    }
    const { left, top, right, bottom, radius: r } = dialog;
    const outer = `M0 0 H${width} V${height} H0 Z`;
    const hole = [
      `M${left+r} ${top} H${right-r} Q${right} ${top} ${right} ${top+r}`,
      `V${bottom-r} Q${right} ${bottom} ${right-r} ${bottom}`,
      `H${left+r} Q${left} ${bottom} ${left} ${bottom-r}`,
      `V${top+r} Q${left} ${top} ${left+r} ${top} Z`,
    ].join(" ");
    if (!root.inert) {
      if (root.contains(document.activeElement)) document.activeElement.blur();
      root.inert = true;
    }
    root.style.clipPath = `path(evenodd, "${outer} ${hole}")`;
    root.style.setProperty("--rsw-dialog-scrim", dialog.scrim || "transparent");
  }

  function injectStyles() {
    if (document.getElementById(STYLE_ID)) return;
    const style = document.createElement("style");
    style.id = STYLE_ID;
    style.textContent = `
#rsw-script-overlay {
  position: fixed;
  z-index: 20;
  display: none;
  box-sizing: border-box;
  overflow: hidden;
  user-select: text !important;
  -webkit-user-select: text !important;
  -webkit-touch-callout: default !important;
  -webkit-text-size-adjust: 100% !important;
  text-size-adjust: 100% !important;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", monospace;
  touch-action: auto;
  contain: layout style;
}
#rsw-script-overlay * {
  box-sizing: border-box;
  -webkit-text-size-adjust: 100% !important;
  text-size-adjust: 100% !important;
}
#rsw-script-overlay.rsw-visible {
  display: block;
}
#rsw-script-overlay.rsw-occluded {
  opacity: 0 !important;
  pointer-events: none !important;
}
#rsw-script-overlay[inert] {
  pointer-events: none !important;
}
#rsw-script-overlay[inert]::after {
  content: "";
  position: absolute;
  inset: 0;
  z-index: 100;
  background: var(--rsw-dialog-scrim, transparent);
}
.rsw-se-zoom-wrap {
  display: flex;
  width: 100%;
  height: 100%;
  transform-origin: 0 0;
}
.rsw-se-gutter {
  flex: 0 0 auto;
  overflow: hidden;
  user-select: none;
  -webkit-user-select: none;
  text-align: right;
  padding: 6px 8px 32px 6px;
  border-right: 1px solid var(--rsw-border, rgba(255,255,255,0.08));
  background: var(--rsw-gutter-bg, #1c1d22);
  color: var(--rsw-gutter-fg, #6e7681);
  pointer-events: none;
  position: relative;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", monospace;
}
.rsw-se-gutter-inner {
  will-change: transform;
}
.rsw-se-gl {
  position: relative;
  padding-right: 4px;
  white-space: pre;
}
.rsw-se-gl.rsw-active {
  color: var(--rsw-text, #e6edf3);
}
.rsw-se-gl.rsw-err::before,
.rsw-se-gl.rsw-warn::before {
  content: "";
  position: absolute;
  left: 0;
  top: 50%;
  width: 6px;
  height: 6px;
  border-radius: 50%;
  transform: translateY(-50%);
}
.rsw-se-gl.rsw-err::before { background: var(--rsw-err, #f85149); }
.rsw-se-gl.rsw-warn::before { background: var(--rsw-warn, #d29922); }
.rsw-se-stage {
  position: relative;
  flex: 1 1 auto;
  min-width: 0;
  height: 100%;
  overflow: hidden;
  background: var(--rsw-bg, #1e1f24);
}
.rsw-se-active-line {
  position: absolute;
  left: 0;
  right: 0;
  pointer-events: none;
  background: var(--rsw-active-line, rgba(255,255,255,0.04));
  z-index: 0;
}
.rsw-se-backdrop {
  position: absolute;
  inset: 0;
  margin: 0;
  padding: 6px 80px 80px 10px;
  overflow: hidden;
  pointer-events: none;
  white-space: pre;
  word-wrap: normal;
  word-break: normal;
  overflow-wrap: normal;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", monospace;
  font-size: var(--rsw-font-px, 16px);
  line-height: var(--rsw-line-px, 23px);
  font-weight: 400;
  font-style: normal;
  letter-spacing: 0;
  font-variant-ligatures: none;
  tab-size: var(--rsw-tab, 4);
  -moz-tab-size: var(--rsw-tab, 4);
  color: var(--rsw-text, #d4d4d4);
  z-index: 1;
}
.rsw-se-textarea {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  margin: 0;
  padding: 6px 24px 32px 10px;
  border: 0;
  border-radius: 0;
  outline: none;
  resize: none;
  -webkit-appearance: none;
  appearance: none;
  overflow: auto;
  -webkit-overflow-scrolling: touch;
  overscroll-behavior: contain;
  user-select: text !important;
  -webkit-user-select: text !important;
  -webkit-touch-callout: default !important;
  touch-action: auto;
  background: transparent;
  color: transparent;
  caret-color: var(--rsw-caret, #ffffff);
  white-space: pre;
  word-wrap: normal;
  word-break: normal;
  overflow-wrap: normal;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", monospace;
  font-size: var(--rsw-font-px, 16px);
  line-height: var(--rsw-line-px, 23px);
  font-weight: 400;
  font-style: normal;
  letter-spacing: 0;
  font-variant-ligatures: none;
  tab-size: var(--rsw-tab, 4);
  -moz-tab-size: var(--rsw-tab, 4);
  z-index: 2;
}
.rsw-se-textarea::selection {
  background: var(--rsw-sel, rgba(59, 130, 246, 0.45));
  color: transparent;
}
.rsw-se-tok-kw { color: var(--rsw-kw, #f97583); }
.rsw-se-tok-bi { color: var(--rsw-bi, #79c0ff); }
.rsw-se-tok-ty { color: var(--rsw-ty, #7ee787); }
.rsw-se-tok-str { color: var(--rsw-str, #a5d6ff); }
.rsw-se-tok-num { color: var(--rsw-num, #f2cc60); }
.rsw-se-tok-com { color: var(--rsw-com, #8b949e); }
.rsw-se-tok-fn { color: var(--rsw-fn, #d2a8ff); }
.rsw-se-tok-prop { color: var(--rsw-prop, #79c0ff); }
.rsw-se-tok-op { color: var(--rsw-op, #c9d1d9); }
.rsw-se-diag-err {
  text-decoration: underline wavy var(--rsw-err, #f85149);
  text-decoration-skip-ink: none;
}
.rsw-se-diag-warn {
  text-decoration: underline wavy var(--rsw-warn, #d29922);
  text-decoration-skip-ink: none;
}
.rsw-se-find {
  position: absolute;
  top: 6px;
  right: 10px;
  z-index: 6;
  display: none;
  flex-direction: column;
  gap: 4px;
  padding: 6px 8px;
  border-radius: 6px;
  background: var(--rsw-popup-bg, #25272e);
  border: 1px solid var(--rsw-border, rgba(255,255,255,0.14));
  box-shadow: 0 6px 20px rgba(0,0,0,0.45);
  color: var(--rsw-text, #e6edf3);
  font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  font-size: 12px;
  max-width: calc(100% - 20px);
}
.rsw-se-find.rsw-open { display: flex; }
.rsw-se-find-row {
  display: flex;
  align-items: center;
  gap: 4px;
}
.rsw-se-find input {
  width: 150px;
  min-width: 80px;
  padding: 3px 6px;
  border-radius: 4px;
  border: 1px solid rgba(255,255,255,0.16);
  background: rgba(0,0,0,0.28);
  color: inherit;
  font: inherit;
  outline: none;
}
.rsw-se-find input:focus { border-color: #4f8ff7; }
.rsw-se-find button {
  padding: 3px 6px;
  border-radius: 4px;
  border: 1px solid rgba(255,255,255,0.12);
  background: rgba(255,255,255,0.06);
  color: inherit;
  font: inherit;
  cursor: pointer;
}
.rsw-se-find button:hover { background: rgba(255,255,255,0.14); }
.rsw-se-find button.rsw-on { background: #3b6fd8; border-color: #5b8ff8; }
.rsw-se-find-count {
  min-width: 44px;
  text-align: center;
  opacity: 0.78;
  font-size: 11px;
}
.rsw-se-ac {
  position: absolute;
  z-index: 7;
  display: none;
  flex-direction: column;
  min-width: 200px;
  max-width: 340px;
  max-height: 210px;
  overflow-y: auto;
  border-radius: 6px;
  background: var(--rsw-popup-bg, #25272e);
  border: 1px solid var(--rsw-border, rgba(255,255,255,0.16));
  box-shadow: 0 8px 24px rgba(0,0,0,0.5);
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 12px;
  color: var(--rsw-text, #e6edf3);
  padding: 3px;
}
.rsw-se-ac.rsw-open { display: flex; }
.rsw-se-ac-item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px 7px;
  border-radius: 4px;
  cursor: pointer;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.rsw-se-ac-item.rsw-sel {
  background: rgba(79, 143, 247, 0.34);
}
.rsw-se-ac-kind {
  flex: 0 0 auto;
  width: 16px;
  text-align: center;
  font-size: 10px;
  font-weight: 700;
  opacity: 0.8;
  border-radius: 3px;
  background: rgba(255,255,255,0.08);
  padding: 1px 0;
}
.rsw-se-ac-label {
  flex: 1 1 auto;
  overflow: hidden;
  text-overflow: ellipsis;
}
.rsw-se-ac-detail {
  flex: 0 1 auto;
  opacity: 0.62;
  font-size: 11px;
  overflow: hidden;
  text-overflow: ellipsis;
  max-width: 130px;
}
`;
    document.head.appendChild(style);
  }

  function escapeHtml(s) {
    return s
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;");
  }

  // Convert UTF-16 code unit index (textarea.selectionStart) <-> Unicode char index (Rust).
  function utf16ToChar(str, u16) {
    const end = Math.max(0, Math.min(str.length, u16 | 0));
    let chars = 0;
    for (let i = 0; i < end; ) {
      const cp = str.codePointAt(i);
      i += cp > 0xffff ? 2 : 1;
      chars++;
    }
    return chars;
  }

  function charToUtf16(str, charIdx) {
    const target = Math.max(0, charIdx | 0);
    let chars = 0;
    let i = 0;
    while (i < str.length && chars < target) {
      const cp = str.codePointAt(i);
      i += cp > 0xffff ? 2 : 1;
      chars++;
    }
    return i;
  }

  function countLongBracketLevel(src, pos) {
    if (src.charCodeAt(pos) !== 91) return -1; // '['
    let i = pos + 1;
    while (i < src.length && src.charCodeAt(i) === 61) i++; // '='
    if (i < src.length && src.charCodeAt(i) === 91) return i - pos - 1;
    return -1;
  }

  function findLongBracketEnd(src, start, level) {
    const close = "]" + "=".repeat(level) + "]";
    const idx = src.indexOf(close, start);
    return idx === -1 ? src.length : idx + close.length;
  }

  function isIdentStart(c) {
    return (c >= 65 && c <= 90) || (c >= 97 && c <= 122) || c === 95;
  }

  function isIdentCont(c) {
    return isIdentStart(c) || (c >= 48 && c <= 57);
  }

  function isDigit(c) {
    return c >= 48 && c <= 57;
  }

  function tokenizeLuauToHtml(src, diagMap) {
    const n = src.length;
    const out = [];
    let i = 0;
    let line = 1;
    let lineOpened = false;
    let prevSigChar = "";

    const openLineIfNeeded = () => {
      if (lineOpened) return;
      const sev = diagMap && diagMap.get(line);
      if (sev === "error") {
        out.push('<span class="rsw-se-diag-err">');
        lineOpened = true;
      } else if (sev === "warning") {
        out.push('<span class="rsw-se-diag-warn">');
        lineOpened = true;
      }
    };

    const closeLineIfOpen = () => {
      if (lineOpened) {
        out.push("</span>");
        lineOpened = false;
      }
    };

    const emitMultiline = (cls, text) => {
      let start = 0;
      while (start <= text.length) {
        const nl = text.indexOf("\n", start);
        const seg = nl === -1 ? text.slice(start) : text.slice(start, nl);
        if (seg.length > 0) {
          openLineIfNeeded();
          if (cls) out.push('<span class="', cls, '">', escapeHtml(seg), "</span>");
          else out.push(escapeHtml(seg));
        }
        if (nl === -1) break;
        closeLineIfOpen();
        out.push("\n");
        line++;
        start = nl + 1;
      }
    };

    while (i < n) {
      const c = src.charCodeAt(i);

      // Newline
      if (c === 10) {
        closeLineIfOpen();
        out.push("\n");
        line++;
        i++;
        continue;
      }

      // Whitespace
      if (c === 32 || c === 9 || c === 13) {
        let j = i + 1;
        while (j < n) {
          const d = src.charCodeAt(j);
          if (d !== 32 && d !== 9 && d !== 13) break;
          j++;
        }
        openLineIfNeeded();
        out.push(src.slice(i, j));
        i = j;
        continue;
      }

      // Comments: -- and --[=[ ... ]=]
      if (c === 45 && i + 1 < n && src.charCodeAt(i + 1) === 45) {
        const lvl = countLongBracketLevel(src, i + 2);
        if (lvl >= 0) {
          const end = findLongBracketEnd(src, i + 4 + lvl, lvl);
          emitMultiline("rsw-se-tok-com", src.slice(i, end));
          i = end;
        } else {
          let nl = src.indexOf("\n", i + 2);
          if (nl === -1) nl = n;
          openLineIfNeeded();
          out.push('<span class="rsw-se-tok-com">', escapeHtml(src.slice(i, nl)), "</span>");
          i = nl;
        }
        continue;
      }

      // Long strings [[ ... ]] or [=[ ... ]=]
      if (c === 91) {
        const lvl = countLongBracketLevel(src, i);
        if (lvl >= 0) {
          const end = findLongBracketEnd(src, i + 2 + lvl, lvl);
          emitMultiline("rsw-se-tok-str", src.slice(i, end));
          prevSigChar = "]";
          i = end;
          continue;
        }
      }

      // Quoted strings "...", '...', `...`
      if (c === 34 || c === 39 || c === 96) {
        const quote = c;
        let j = i + 1;
        while (j < n) {
          const d = src.charCodeAt(j);
          if (d === 92) {
            j += 2;
            continue;
          }
          if (d === quote) {
            j++;
            break;
          }
          if (d === 10 && quote !== 96) break;
          j++;
        }
        emitMultiline("rsw-se-tok-str", src.slice(i, j));
        prevSigChar = '"';
        i = j;
        continue;
      }

      // Numbers (decimal, hex 0x, binary 0b, float, scientific, underscores)
      if (isDigit(c) || (c === 46 && i + 1 < n && isDigit(src.charCodeAt(i + 1)))) {
        let j = i;
        if (c === 48 && j + 1 < n && (src.charCodeAt(j + 1) === 120 || src.charCodeAt(j + 1) === 88 || src.charCodeAt(j + 1) === 98 || src.charCodeAt(j + 1) === 66)) {
          j += 2;
          while (j < n && (isIdentCont(src.charCodeAt(j)))) j++;
        } else {
          while (j < n && (isDigit(src.charCodeAt(j)) || src.charCodeAt(j) === 95)) j++;
          if (j < n && src.charCodeAt(j) === 46 && src.charCodeAt(j + 1) !== 46) {
            j++;
            while (j < n && (isDigit(src.charCodeAt(j)) || src.charCodeAt(j) === 95)) j++;
          }
          if (j < n && (src.charCodeAt(j) === 101 || src.charCodeAt(j) === 69)) {
            j++;
            if (j < n && (src.charCodeAt(j) === 43 || src.charCodeAt(j) === 45)) j++;
            while (j < n && (isDigit(src.charCodeAt(j)) || src.charCodeAt(j) === 95)) j++;
          }
        }
        openLineIfNeeded();
        out.push('<span class="rsw-se-tok-num">', src.slice(i, j), "</span>");
        prevSigChar = "0";
        i = j;
        continue;
      }

      // Identifiers / Keywords / Builtins / Functions / Properties
      if (isIdentStart(c)) {
        let j = i + 1;
        while (j < n && isIdentCont(src.charCodeAt(j))) j++;
        const word = src.slice(i, j);
        let k = j;
        while (k < n && (src.charCodeAt(k) === 32 || src.charCodeAt(k) === 9)) k++;
        const nextCh = k < n ? src.charCodeAt(k) : 0;
        let cls = "";
        if (KEYWORDS.has(word)) {
          cls = "rsw-se-tok-kw";
        } else if (prevSigChar === "." || prevSigChar === ":") {
          cls = nextCh === 40 ? "rsw-se-tok-fn" : "rsw-se-tok-prop";
        } else if (BUILTINS.has(word)) {
          cls = "rsw-se-tok-bi";
        } else if (TYPES.has(word) && (prevSigChar === ":" || prevSigChar === ">")) {
          cls = "rsw-se-tok-ty";
        } else if (nextCh === 40) {
          cls = "rsw-se-tok-fn";
        }
        openLineIfNeeded();
        if (cls) out.push('<span class="', cls, '">', word, "</span>");
        else out.push(word);
        prevSigChar = "a";
        i = j;
        continue;
      }

      // Punctuation / operators
      const ch = src[i];
      openLineIfNeeded();
      if ("+-*/%^#=<>~.:".indexOf(ch) !== -1) {
        out.push('<span class="rsw-se-tok-op">', escapeHtml(ch), "</span>");
      } else {
        out.push(escapeHtml(ch));
      }
      prevSigChar = ch;
      i++;
    }

    closeLineIfOpen();
    // Trailing newline keeps <pre> scrollHeight identical to <textarea> when ending with \n.
    if (n === 0 || src.charCodeAt(n - 1) === 10) {
      out.push("\n");
    }
    return out.join("");
  }

  function createDomEditor() {
    injectStyles();

    const root = document.createElement("div");
    root.id = "rsw-script-overlay";

    const gutter = document.createElement("div");
    gutter.className = "rsw-se-gutter";
    const gutterInner = document.createElement("div");
    gutterInner.className = "rsw-se-gutter-inner";
    gutter.appendChild(gutterInner);

    const stage = document.createElement("div");
    stage.className = "rsw-se-stage";

    const activeLine = document.createElement("div");
    activeLine.className = "rsw-se-active-line";

    const backdrop = document.createElement("pre");
    backdrop.className = "rsw-se-backdrop";
    backdrop.setAttribute("aria-hidden", "true");

    const ta = document.createElement("textarea");
    ta.className = "rsw-se-textarea";
    ta.setAttribute("wrap", "off");
    ta.setAttribute("spellcheck", "false");
    ta.setAttribute("autocorrect", "off");
    ta.setAttribute("autocapitalize", "off");
    ta.setAttribute("autocomplete", "off");
    ta.setAttribute("data-gramm", "false");

    // Built-in Find & Replace bar (lives inside overlay so never hidden behind it).
    const findBar = document.createElement("div");
    findBar.className = "rsw-se-find";
    findBar.innerHTML = `
      <div class="rsw-se-find-row">
        <input type="text" class="rsw-se-find-q" placeholder="Find" spellcheck="false" autocomplete="off" />
        <span class="rsw-se-find-count">0/0</span>
        <button type="button" class="rsw-se-find-case" title="Match case">Aa</button>
        <button type="button" class="rsw-se-find-prev" title="Previous">▲</button>
        <button type="button" class="rsw-se-find-next" title="Next">▼</button>
        <button type="button" class="rsw-se-find-close" title="Close">✕</button>
      </div>
      <div class="rsw-se-find-row rsw-se-replace-row" style="display:none">
        <input type="text" class="rsw-se-find-r" placeholder="Replace" spellcheck="false" autocomplete="off" />
        <button type="button" class="rsw-se-rep-one">Replace</button>
        <button type="button" class="rsw-se-rep-all">All</button>
      </div>
    `;

    // Floating Autocomplete popup (rendered inside overlay, driven by Rustudio's Luau engine).
    const acPopup = document.createElement("div");
    acPopup.className = "rsw-se-ac";

    const zoomWrap = document.createElement("div");
    zoomWrap.className = "rsw-se-zoom-wrap";

    stage.appendChild(activeLine);
    stage.appendChild(backdrop);
    stage.appendChild(ta);
    stage.appendChild(findBar);
    stage.appendChild(acPopup);

    zoomWrap.appendChild(gutter);
    zoomWrap.appendChild(stage);
    root.appendChild(zoomWrap);
    document.body.appendChild(root);

    const isTouchDevice = ("ontouchstart" in window) || (navigator.maxTouchPoints > 0);
    if (isTouchDevice) {
      findBar.querySelectorAll("input").forEach((inp) => {
        inp.style.fontSize = "16px";
      });
    }

    const findInput = findBar.querySelector(".rsw-se-find-q");
    const repInput = findBar.querySelector(".rsw-se-find-r");
    const repRow = findBar.querySelector(".rsw-se-replace-row");
    const findCount = findBar.querySelector(".rsw-se-find-count");
    const findCaseBtn = findBar.querySelector(".rsw-se-find-case");

    let scriptId = "";
    let lastExternalVersion = -1;
    let lastHighlightedText = null;
    let lastDiagSig = "";
    let lastGutterLines = -1;
    let lastActiveLineNum = -1;
    let lastAcSig = "";
    let lastThemeSig = "";
    let lastRectSig = "";
    let fontSizePx = 14;
    let lineHeightPx = 20;
    let tabSize = 4;
    let diagMap = new Map();
    let acItems = [];
    let acSelected = 0;
    let acOpen = false;
    let findCaseSensitive = false;
    let findMatches = [];
    let findMatchIdx = -1;
    let isVisible = false;
    let isOccluded = false;
    let isFocused = false;
    let wakeupFn = null;
    let events = [];

    const pushEvent = (ev) => {
      events.push(ev);
      if (typeof wakeupFn === "function") {
        try { wakeupFn(); } catch {}
      }
    };

    const currentLineCol = () => {
      const val = ta.value;
      const pos = ta.selectionStart || 0;
      let line = 1;
      let lastNl = -1;
      for (let i = 0; i < pos; i++) {
        if (val.charCodeAt(i) === 10) {
          line++;
          lastNl = i;
        }
      }
      const col = utf16ToChar(val.slice(lastNl + 1, pos), pos - lastNl - 1) + 1;
      return { line, col, pos };
    };

    const updateActiveLine = () => {
      const { line } = currentLineCol();
      const top = 6 + (line - 1) * lineHeightPx - ta.scrollTop;
      activeLine.style.top = `${top}px`;
      activeLine.style.height = `${lineHeightPx}px`;
      if (line !== lastActiveLineNum) {
        const prev = gutterInner.children[lastActiveLineNum - 1];
        if (prev) prev.classList.remove("rsw-active");
        const cur = gutterInner.children[line - 1];
        if (cur) cur.classList.add("rsw-active");
        lastActiveLineNum = line;
      }
    };

    let suppressScrollEmit = false;
    let lastEmittedTopLine = -1;
    const emitScroll = () => {
      if (suppressScrollEmit || !scriptId) return;
      const topLine = ta.scrollTop / Math.max(1, lineHeightPx);
      if (Math.abs(topLine - lastEmittedTopLine) < 0.05) return;
      lastEmittedTopLine = topLine;
      // Coalesce pending scroll events so rapid scrolling doesn't queue duplicates.
      for (let i = events.length - 1; i >= 0; i--) {
        if (events[i].kind === "scroll" && events[i].scriptId === scriptId) {
          events[i].topLine = topLine;
          if (typeof wakeupFn === "function") {
            try { wakeupFn(); } catch {}
          }
          return;
        }
      }
      pushEvent({ kind: "scroll", scriptId, topLine });
    };

    const syncScroll = () => {
      backdrop.scrollTop = ta.scrollTop;
      backdrop.scrollLeft = ta.scrollLeft;
      gutterInner.style.transform = `translateY(${-ta.scrollTop}px)`;
      updateActiveLine();
      if (acOpen) positionAutocomplete();
      emitScroll();
    };

    const renderGutter = (lineCount) => {
      const digits = Math.max(2, String(lineCount).length);
      gutter.style.minWidth = `${Math.max(36, digits * fontSizePx * 0.68 + 18)}px`;
      const parts = [];
      for (let ln = 1; ln <= lineCount; ln++) {
        const sev = diagMap.get(ln);
        let cls = "rsw-se-gl";
        if (ln === lastActiveLineNum) cls += " rsw-active";
        if (sev === "error") cls += " rsw-err";
        else if (sev === "warning") cls += " rsw-warn";
        parts.push(`<div class="${cls}" style="height:${lineHeightPx}px;line-height:${lineHeightPx}px">${ln}</div>`);
      }
      gutterInner.innerHTML = parts.join("");
      lastGutterLines = lineCount;
    };

    const renderHighlight = (force) => {
      const val = ta.value;
      if (!force && val === lastHighlightedText) {
        updateActiveLine();
        return;
      }
      lastHighlightedText = val;
      backdrop.innerHTML = tokenizeLuauToHtml(val, diagMap);
      let lines = 1;
      for (let i = 0; i < val.length; i++) {
        if (val.charCodeAt(i) === 10) lines++;
      }
      if (force || lines !== lastGutterLines) {
        renderGutter(lines);
      }
      syncScroll();
    };

    // Insert text through execCommand so native browser Ctrl+Z / iOS 3-finger undo works.
    const insertTextPreservingUndo = (text, selStart, selEnd) => {
      if (typeof selStart === "number") {
        ta.selectionStart = selStart;
        ta.selectionEnd = typeof selEnd === "number" ? selEnd : selStart;
      }
      let ok = false;
      try {
        ok = document.execCommand("insertText", false, text);
      } catch {}
      if (!ok) {
        const s = ta.selectionStart;
        const e = ta.selectionEnd;
        ta.value = ta.value.slice(0, s) + text + ta.value.slice(e);
        ta.selectionStart = ta.selectionEnd = s + text.length;
        onUserInput();
      }
    };

    const emitCursor = () => {
      if (!scriptId) return;
      const val = ta.value;
      const s = utf16ToChar(val, ta.selectionStart || 0);
      const e = utf16ToChar(val, ta.selectionEnd || 0);
      pushEvent({
        kind: "cursor",
        scriptId,
        selStart: s,
        selEnd: e,
      });
    };

    const onUserInput = () => {
      renderHighlight(false);
      if (findBar.classList.contains("rsw-open")) refreshFindMatches(false);
      if (!scriptId) return;
      const val = ta.value;
      const s = utf16ToChar(val, ta.selectionStart || 0);
      const e = utf16ToChar(val, ta.selectionEnd || 0);
      pushEvent({
        kind: "edit",
        scriptId,
        text: val,
        selStart: s,
        selEnd: e,
      });
    };

    // Measure caret pixel coordinates inside `stage` for positioning the autocomplete popup.
    const measureCaretStagePos = () => {
      const { line, col } = currentLineCol();
      // Approximate monospace glyph advance accurately using canvas 2d measureText.
      if (!measureCaretStagePos._ctx) {
        measureCaretStagePos._ctx = document.createElement("canvas").getContext("2d");
      }
      const mctx = measureCaretStagePos._ctx;
      const cs = getComputedStyle(ta);
      mctx.font = `${fontSizePx}px ${cs.fontFamily}`;
      const val = ta.value;
      const pos = ta.selectionStart || 0;
      const lineStart = val.lastIndexOf("\n", Math.max(0, pos - 1)) + 1;
      const before = val.slice(lineStart, pos).replace(/\t/g, " ".repeat(tabSize));
      const x = 10 + mctx.measureText(before).width - ta.scrollLeft;
      const y = 6 + (line - 1) * lineHeightPx - ta.scrollTop;
      return { x, y };
    };

    const positionAutocomplete = () => {
      if (!acOpen || acItems.length === 0) return;
      const { x, y } = measureCaretStagePos();
      const sw = stage.clientWidth || 300;
      const sh = stage.clientHeight || 200;
      const pw = Math.min(340, Math.max(200, acPopup.offsetWidth || 240));
      const ph = Math.min(210, acPopup.offsetHeight || Math.min(acItems.length, 8) * 24 + 8);
      const left = Math.max(4, Math.min(sw - pw - 4, x));
      let top = y + lineHeightPx + 2;
      if (top + ph > sh - 4 && y - ph - 2 >= 4) {
        top = y - ph - 2;
      }
      top = Math.max(4, Math.min(sh - ph - 4, top));
      acPopup.style.left = `${Math.round(left)}px`;
      acPopup.style.top = `${Math.round(top)}px`;
    };

    const renderAutocomplete = () => {
      if (!acOpen || acItems.length === 0) {
        acPopup.classList.remove("rsw-open");
        return;
      }
      const frag = document.createDocumentFragment();
      for (let idx = 0; idx < acItems.length; idx++) {
        const it = acItems[idx];
        const row = document.createElement("div");
        row.className = "rsw-se-ac-item" + (idx === acSelected ? " rsw-sel" : "");
        row.dataset.idx = String(idx);
        const kind = document.createElement("span");
        kind.className = "rsw-se-ac-kind";
        kind.textContent = it.kind || "·";
        const label = document.createElement("span");
        label.className = "rsw-se-ac-label";
        label.textContent = it.label || "";
        row.appendChild(kind);
        row.appendChild(label);
        if (it.detail) {
          const det = document.createElement("span");
          det.className = "rsw-se-ac-detail";
          det.textContent = it.detail;
          row.appendChild(det);
        }
        row.addEventListener("pointerdown", (e) => {
          e.preventDefault();
          e.stopPropagation();
          pushEvent({ kind: "accept_ac", scriptId, index: idx });
        });
        frag.appendChild(row);
      }
      acPopup.innerHTML = "";
      acPopup.appendChild(frag);
      acPopup.classList.add("rsw-open");
      positionAutocomplete();
      const selEl = acPopup.children[acSelected];
      if (selEl && selEl.scrollIntoView) {
        try { selEl.scrollIntoView({ block: "nearest" }); } catch {}
      }
    };

    // Find & Replace helpers
    const refreshFindMatches = (jump) => {
      const q = findInput.value;
      findMatches = [];
      if (!q) {
        findMatchIdx = -1;
        findCount.textContent = "0/0";
        return;
      }
      const hay = findCaseSensitive ? ta.value : ta.value.toLowerCase();
      const needle = findCaseSensitive ? q : q.toLowerCase();
      let pos = 0;
      while (pos <= hay.length) {
        const idx = hay.indexOf(needle, pos);
        if (idx === -1) break;
        findMatches.push([idx, idx + needle.length]);
        pos = idx + Math.max(1, needle.length);
      }
      if (findMatches.length === 0) {
        findMatchIdx = -1;
        findCount.textContent = "0/0";
        return;
      }
      if (jump) {
        const cur = ta.selectionStart || 0;
        let next = findMatches.findIndex(([s]) => s >= cur);
        if (next === -1) next = 0;
        selectFindMatch(next);
      } else {
        if (findMatchIdx >= findMatches.length) findMatchIdx = 0;
        findCount.textContent = `${Math.max(0, findMatchIdx + 1)}/${findMatches.length}`;
      }
    };

    const scrollToUtf16 = (pos) => {
      const val = ta.value;
      let ln = 1;
      for (let i = 0; i < pos && i < val.length; i++) {
        if (val.charCodeAt(i) === 10) ln++;
      }
      const targetY = Math.max(0, (ln - 1) * lineHeightPx - (stage.clientHeight || 200) * 0.4);
      ta.scrollTop = targetY;
      syncScroll();
    };

    const selectFindMatch = (idx) => {
      if (findMatches.length === 0) return;
      findMatchIdx = ((idx % findMatches.length) + findMatches.length) % findMatches.length;
      const [s, e] = findMatches[findMatchIdx];
      findCount.textContent = `${findMatchIdx + 1}/${findMatches.length}`;
      ta.focus({ preventScroll: true });
      ta.selectionStart = s;
      ta.selectionEnd = e;
      scrollToUtf16(s);
      emitCursor();
    };

    const openFind = (showReplace) => {
      findBar.classList.add("rsw-open");
      repRow.style.display = showReplace ? "flex" : "none";
      const s = ta.selectionStart || 0;
      const e = ta.selectionEnd || 0;
      if (e > s && e - s < 120) {
        const sel = ta.value.slice(s, e);
        if (!sel.includes("\n")) findInput.value = sel;
      }
      refreshFindMatches(false);
      findInput.focus();
      findInput.select();
    };

    const closeFind = () => {
      findBar.classList.remove("rsw-open");
      ta.focus({ preventScroll: true });
    };

    findInput.addEventListener("input", () => refreshFindMatches(false));
    findInput.addEventListener("keydown", (e) => {
      e.stopPropagation();
      if (e.key === "Enter") {
        e.preventDefault();
        if (findMatches.length === 0) refreshFindMatches(true);
        else selectFindMatch(findMatchIdx + (e.shiftKey ? -1 : 1));
      } else if (e.key === "Escape") {
        e.preventDefault();
        closeFind();
      }
    });
    repInput.addEventListener("keydown", (e) => {
      e.stopPropagation();
      if (e.key === "Escape") {
        e.preventDefault();
        closeFind();
      }
    });
    findCaseBtn.addEventListener("click", () => {
      findCaseSensitive = !findCaseSensitive;
      findCaseBtn.classList.toggle("rsw-on", findCaseSensitive);
      refreshFindMatches(false);
    });
    findBar.querySelector(".rsw-se-find-prev").addEventListener("click", () => selectFindMatch(findMatchIdx - 1));
    findBar.querySelector(".rsw-se-find-next").addEventListener("click", () => selectFindMatch(findMatchIdx + 1));
    findBar.querySelector(".rsw-se-find-close").addEventListener("click", closeFind);
    findBar.querySelector(".rsw-se-rep-one").addEventListener("click", () => {
      if (findMatchIdx < 0 || findMatchIdx >= findMatches.length) {
        refreshFindMatches(true);
        return;
      }
      const [s, e] = findMatches[findMatchIdx];
      ta.focus({ preventScroll: true });
      insertTextPreservingUndo(repInput.value, s, e);
      refreshFindMatches(true);
    });
    findBar.querySelector(".rsw-se-rep-all").addEventListener("click", () => {
      const q = findInput.value;
      if (!q) return;
      refreshFindMatches(false);
      if (findMatches.length === 0) return;
      const rep = repInput.value;
      const val = ta.value;
      let out = "";
      let prev = 0;
      for (const [s, e] of findMatches) {
        out += val.slice(prev, s) + rep;
        prev = e;
      }
      out += val.slice(prev);
      ta.focus({ preventScroll: true });
      insertTextPreservingUndo(out, 0, val.length);
      refreshFindMatches(false);
    });

    // Prevent events inside the DOM Script Editor from leaking to eframe's window listeners.
    const stopBubble = (e) => {
      e.stopPropagation();
    };
    for (const evName of [
      "pointerdown", "pointermove", "pointerup",
      "mousedown", "mousemove", "mouseup",
      "touchstart", "touchmove", "touchend",
      "paste", "copy", "cut", "input", "beforeinput",
      "compositionstart", "compositionupdate", "compositionend",
      "keyup", "keypress",
    ]) {
      root.addEventListener(evName, stopBubble);
    }

    // If a pointer drag starts inside the DOM Script Editor (e.g. drag-selecting
    // a line of code) and finishes slightly outside the overlay over the eframe
    // canvas, `pointerup` would otherwise bubble to `document`, where eframe's
    // `install_pointerup` calls `canvas.focus()` and steals keyboard focus from
    // `<textarea>` (causing the subsequent Ctrl+C to copy the selected 3D object
    // as "rustudio: N object(s) copied" instead of the highlighted script line).
    const activeDomPointers = new Set();
    let domMouseDrag = false;
    let dragGuardsAttached = false;
    const targetInsideRoot = (t) => t instanceof Node && root.contains(t);
    const guardOpts = { capture: true, passive: true };
    const onOutsidePointerMove = (e) => {
      if (activeDomPointers.has(e.pointerId) && !targetInsideRoot(e.target)) {
        e.stopImmediatePropagation();
      }
    };
    const onOutsideMouseMove = (e) => {
      if ((domMouseDrag || activeDomPointers.size > 0) && !targetInsideRoot(e.target)) {
        e.stopImmediatePropagation();
      }
    };
    const detachDragGuards = () => {
      if (!dragGuardsAttached) return;
      dragGuardsAttached = false;
      window.removeEventListener("pointermove", onOutsidePointerMove, guardOpts);
      window.removeEventListener("mousemove", onOutsideMouseMove, guardOpts);
      window.removeEventListener("pointerup", onOutsidePointerEnd, guardOpts);
      window.removeEventListener("pointercancel", onOutsidePointerEnd, guardOpts);
      window.removeEventListener("mouseup", onOutsideMouseUp, guardOpts);
      window.removeEventListener("blur", onWindowBlur);
    };
    const attachDragGuards = () => {
      if (dragGuardsAttached) return;
      dragGuardsAttached = true;
      window.addEventListener("pointermove", onOutsidePointerMove, guardOpts);
      window.addEventListener("mousemove", onOutsideMouseMove, guardOpts);
      window.addEventListener("pointerup", onOutsidePointerEnd, guardOpts);
      window.addEventListener("pointercancel", onOutsidePointerEnd, guardOpts);
      window.addEventListener("mouseup", onOutsideMouseUp, guardOpts);
      window.addEventListener("blur", onWindowBlur);
    };
    const onOutsidePointerEnd = (e) => {
      if (!activeDomPointers.has(e.pointerId)) return;
      activeDomPointers.delete(e.pointerId);
      if (activeDomPointers.size === 0) {
        domMouseDrag = false;
        detachDragGuards();
      }
      if (!targetInsideRoot(e.target)) {
        // Stop propagation to eframe's document `pointerup` without calling
        // `preventDefault()`, so the browser finishes native textarea drag
        // selection while keeping focus on `<textarea>`.
        e.stopImmediatePropagation();
        if (document.activeElement === ta) {
          updateActiveLine();
          emitCursor();
        }
      }
    };
    const onOutsideMouseUp = (e) => {
      if (!domMouseDrag) return;
      domMouseDrag = false;
      if (activeDomPointers.size === 0) detachDragGuards();
      if (!targetInsideRoot(e.target)) {
        e.stopImmediatePropagation();
      }
    };
    const onWindowBlur = () => {
      activeDomPointers.clear();
      domMouseDrag = false;
      detachDragGuards();
    };
    root.addEventListener("pointerdown", (e) => {
      activeDomPointers.add(e.pointerId);
      attachDragGuards();
    }, guardOpts);
    root.addEventListener("mousedown", () => {
      domMouseDrag = true;
      attachDragGuards();
    }, guardOpts);

    // Studio / VS Code parity: Ctrl+C / Ctrl+X with an empty selection copies or
    // cuts the current line instead of being a no-op that leaves stale clipboard
    // contents (such as an earlier 3D object copy) untouched.
    const currentLineRange = () => {
      const val = ta.value;
      const pos = ta.selectionStart || 0;
      const lineStart = pos === 0 ? 0 : val.lastIndexOf("\n", pos - 1) + 1;
      const nl = val.indexOf("\n", pos);
      const hasTrailingNl = nl !== -1;
      const lineEnd = hasTrailingNl ? nl + 1 : val.length;
      return { val, lineStart, lineEnd, hasTrailingNl };
    };
    ta.addEventListener("copy", (e) => {
      if (ta.selectionStart !== ta.selectionEnd || !e.clipboardData) return;
      const { val, lineStart, lineEnd, hasTrailingNl } = currentLineRange();
      const raw = val.slice(lineStart, lineEnd);
      const text = hasTrailingNl ? raw : raw + "\n";
      e.clipboardData.setData("text/plain", text);
      e.preventDefault();
    });
    ta.addEventListener("cut", (e) => {
      if (ta.selectionStart !== ta.selectionEnd || ta.readOnly || !e.clipboardData) return;
      const { val, lineStart, lineEnd, hasTrailingNl } = currentLineRange();
      const raw = val.slice(lineStart, lineEnd);
      const text = hasTrailingNl ? raw : raw + "\n";
      e.clipboardData.setData("text/plain", text);
      e.preventDefault();
      const cutStart = (!hasTrailingNl && lineStart > 0) ? lineStart - 1 : lineStart;
      insertTextPreservingUndo("", cutStart, lineEnd);
    });

    root.addEventListener("wheel", (e) => {
      e.stopPropagation();
      if (e.ctrlKey || e.metaKey) {
        e.preventDefault();
        const delta = e.deltaY < 0 ? 1 : -1;
        pushEvent({ kind: "zoom", delta });
      }
    }, { passive: false });

    ta.addEventListener("input", onUserInput);
    ta.addEventListener("scroll", syncScroll, { passive: true });
    ta.addEventListener("focus", () => {
      isFocused = true;
      pushEvent({ kind: "focus", focused: true });
      updateActiveLine();
    });
    ta.addEventListener("blur", () => {
      isFocused = false;
      pushEvent({ kind: "focus", focused: false });
    });
    for (const ev of ["mouseup", "touchend", "keyup", "select"]) {
      ta.addEventListener(ev, () => {
        updateActiveLine();
        emitCursor();
      });
    }
    document.addEventListener("selectionchange", () => {
      if (isVisible && !isOccluded && document.activeElement === ta) {
        updateActiveLine();
        emitCursor();
      }
    });

    ta.addEventListener("keydown", (e) => {
      const hasCtrl = !!(e.ctrlKey || e.metaKey);
      const k = (e.key || "").toLowerCase();

      // Forward F5 (Play) and Ctrl+S (Save) and Ctrl+Shift+F (Global Find) to Rustudio.
      if (e.key === "F5") {
        e.preventDefault();
        e.stopPropagation();
        pushEvent({ kind: "shortcut", action: "play" });
        return;
      }
      if (hasCtrl && !e.altKey && !e.shiftKey && k === "s") {
        e.preventDefault();
        e.stopPropagation();
        pushEvent({ kind: "shortcut", action: "save" });
        return;
      }
      if (hasCtrl && e.shiftKey && k === "f") {
        e.preventDefault();
        e.stopPropagation();
        pushEvent({ kind: "shortcut", action: "global_find" });
        return;
      }

      // Stop bubbling to eframe so typing never triggers 3D viewport hotkeys / Delete part.
      e.stopPropagation();

      // Font zoom shortcuts
      if (hasCtrl && !e.altKey && (k === "=" || k === "+")) {
        e.preventDefault();
        pushEvent({ kind: "zoom", delta: 1 });
        return;
      }
      if (hasCtrl && !e.altKey && k === "-") {
        e.preventDefault();
        pushEvent({ kind: "zoom", delta: -1 });
        return;
      }
      if (hasCtrl && !e.altKey && k === "0") {
        e.preventDefault();
        pushEvent({ kind: "zoom_reset" });
        return;
      }

      // Built-in Find / Replace
      if (hasCtrl && !e.altKey && !e.shiftKey && k === "f") {
        e.preventDefault();
        openFind(false);
        return;
      }
      if (hasCtrl && !e.altKey && !e.shiftKey && k === "h") {
        e.preventDefault();
        openFind(true);
        return;
      }

      // Ctrl+Space manual autocomplete
      if (e.ctrlKey && !e.altKey && e.code === "Space") {
        e.preventDefault();
        const pos = utf16ToChar(ta.value, ta.selectionStart || 0);
        pushEvent({ kind: "trigger_ac", scriptId, cursorChar: pos });
        return;
      }

      // Toggle line comment (Ctrl+/)
      if (hasCtrl && !e.altKey && !e.shiftKey && k === "/") {
        e.preventDefault();
        const val = ta.value;
        const s = ta.selectionStart || 0;
        const end = ta.selectionEnd || 0;
        const lineStart = val.lastIndexOf("\n", Math.max(0, s - 1)) + 1;
        let lineEnd = val.indexOf("\n", end);
        if (lineEnd === -1) lineEnd = val.length;
        const block = val.slice(lineStart, lineEnd);
        const lines = block.split("\n");
        const allCommented = lines.every((l) => l.trim() === "" || /^\s*--/.test(l));
        const nextLines = lines.map((l) => {
          if (l.trim() === "") return l;
          if (allCommented) return l.replace(/^(\s*)-- ?/, "$1");
          return l.replace(/^(\s*)/, "$1-- ");
        });
        insertTextPreservingUndo(nextLines.join("\n"), lineStart, lineEnd);
        return;
      }

      // Autocomplete keyboard navigation
      if (acOpen && acItems.length > 0) {
        if (e.key === "ArrowDown") {
          e.preventDefault();
          acSelected = (acSelected + 1) % acItems.length;
          renderAutocomplete();
          pushEvent({ kind: "select_ac", scriptId, index: acSelected });
          return;
        }
        if (e.key === "ArrowUp") {
          e.preventDefault();
          acSelected = (acSelected - 1 + acItems.length) % acItems.length;
          renderAutocomplete();
          pushEvent({ kind: "select_ac", scriptId, index: acSelected });
          return;
        }
        if (e.key === "Escape") {
          e.preventDefault();
          acOpen = false;
          renderAutocomplete();
          pushEvent({ kind: "dismiss_ac", scriptId });
          return;
        }
        if ((e.key === "Tab" || e.key === "Enter") && !hasCtrl && !e.altKey) {
          e.preventDefault();
          pushEvent({ kind: "accept_ac", scriptId, index: acSelected });
          return;
        }
      }

      // Escape closes Find bar if open
      if (e.key === "Escape" && findBar.classList.contains("rsw-open")) {
        e.preventDefault();
        closeFind();
        return;
      }

      // Tab / Shift+Tab indentation
      if (e.key === "Tab" && !hasCtrl && !e.altKey) {
        e.preventDefault();
        const indent = " ".repeat(tabSize);
        const val = ta.value;
        const s = ta.selectionStart || 0;
        const end = ta.selectionEnd || 0;
        if (s === end && !e.shiftKey) {
          insertTextPreservingUndo(indent);
        } else {
          const lineStart = val.lastIndexOf("\n", Math.max(0, s - 1)) + 1;
          let lineEnd = val.indexOf("\n", end);
          if (lineEnd === -1) lineEnd = val.length;
          const block = val.slice(lineStart, lineEnd);
          const lines = block.split("\n");
          const outLines = lines.map((l) => {
            if (e.shiftKey) {
              if (l.startsWith("\t")) return l.slice(1);
              let rm = 0;
              while (rm < tabSize && rm < l.length && l[rm] === " ") rm++;
              return l.slice(rm);
            }
            return indent + l;
          });
          const replaced = outLines.join("\n");
          insertTextPreservingUndo(replaced, lineStart, lineEnd);
          ta.selectionStart = lineStart;
          ta.selectionEnd = lineStart + replaced.length;
        }
        return;
      }

      // Smart Enter auto-indent
      if (e.key === "Enter" && !hasCtrl && !e.altKey && !e.shiftKey) {
        e.preventDefault();
        const val = ta.value;
        const s = ta.selectionStart || 0;
        const lineStart = val.lastIndexOf("\n", Math.max(0, s - 1)) + 1;
        const beforeCursor = val.slice(lineStart, s);
        const m = beforeCursor.match(/^([ \t]*)/);
        let indent = m ? m[1] : "";
        if (BLOCK_OPEN_RE.test(beforeCursor.trimEnd())) {
          indent += " ".repeat(tabSize);
        }
        insertTextPreservingUndo("\n" + indent);
        return;
      }
    });

    return {
      isInside(target) {
        return !!(target && target.closest && target.closest("#rsw-script-overlay"));
      },
      isFocused() {
        return isVisible && (document.activeElement === ta || root.contains(document.activeElement));
      },
      setWakeup(fn) {
        wakeupFn = fn;
      },
      takeEvents() {
        if (events.length === 0) return [];
        const out = events;
        events = [];
        return out;
      },
      hide() {
        if (isVisible) {
          isVisible = false;
          root.classList.remove("rsw-visible");
          root.classList.remove("rsw-occluded");
          if (root.contains(document.activeElement)) {
            try { document.activeElement.blur(); } catch {}
          }
        }
      },
      setOccluded(occluded) {
        const next = !!occluded;
        if (isOccluded !== next) {
          isOccluded = next;
          root.classList.toggle("rsw-occluded", next);
        }
      },
      execCommand(cmd, arg) {
        if (!isVisible) return;
        if (cmd === "focus") {
          ta.focus({ preventScroll: true });
        } else if (cmd === "blur") {
          ta.blur();
        } else if (cmd === "open_find") {
          openFind(false);
        } else if (cmd === "open_replace") {
          openFind(true);
        } else if (cmd === "select_all") {
          ta.focus({ preventScroll: true });
          ta.select();
          try { ta.setSelectionRange(0, ta.value.length); } catch {}
          emitCursor();
        } else if (cmd === "undo") {
          ta.focus({ preventScroll: true });
          try { document.execCommand("undo"); } catch {}
        } else if (cmd === "redo") {
          ta.focus({ preventScroll: true });
          try { document.execCommand("redo"); } catch {}
        } else if (cmd === "insert" && typeof arg === "string") {
          ta.focus({ preventScroll: true });
          insertTextPreservingUndo(arg);
        }
      },
      sync(cfg) {
        if (!cfg || !cfg.visible) {
          this.hide();
          return;
        }
        const cv = document.getElementById("rustudio_canvas");
        const cr = cv ? cv.getBoundingClientRect() : { left: 0, top: 0 };
        const left = cr.left + (cfg.x || 0);
        const top = cr.top + (cfg.y || 0);
        const width = Math.max(0, cfg.w || 0);
        const height = Math.max(0, cfg.h || 0);

        syncColorDialog(root, cfg.colorDialog, width, height);

        const desiredFont = Math.max(8, Math.min(48, cfg.fontPx || 14));
        // On iOS Safari, focusing a <textarea> with computed font-size < 16px
        // triggers automatic page zoom (desyncing the fixed overlay from the canvas).
        // Keep the layout font >= 16px on touch devices and CSS-scale the wrapper
        // down so visual size matches Rustudio exactly with ZERO Safari zoom.
        const renderScale = (isTouchDevice && desiredFont < 16) ? (desiredFont / 16) : 1;
        const nextFont = isTouchDevice && desiredFont < 16 ? 16 : desiredFont;
        const nextLine = Math.max(12, Math.round(nextFont * 1.42));
        const nextTab = Math.max(1, Math.min(8, cfg.tabSize || 4));

        const rectSig = `${Math.round(left)},${Math.round(top)},${Math.round(width)},${Math.round(height)},${renderScale.toFixed(4)}`;
        if (rectSig !== lastRectSig) {
          root.style.left = `${left}px`;
          root.style.top = `${top}px`;
          root.style.width = `${width}px`;
          root.style.height = `${height}px`;
          if (renderScale < 0.999) {
            zoomWrap.style.width = `${width / renderScale}px`;
            zoomWrap.style.height = `${height / renderScale}px`;
            zoomWrap.style.transform = `scale(${renderScale})`;
          } else {
            zoomWrap.style.width = "100%";
            zoomWrap.style.height = "100%";
            zoomWrap.style.transform = "none";
          }
          lastRectSig = rectSig;
        }

        const themeSig = `${nextFont}|${nextLine}|${nextTab}|${cfg.themeSig || ""}`;
        if (themeSig !== lastThemeSig) {
          fontSizePx = nextFont;
          lineHeightPx = nextLine;
          tabSize = nextTab;
          root.style.fontSize = `${fontSizePx}px`;
          root.style.lineHeight = `${lineHeightPx}px`;
          gutter.style.fontSize = `${fontSizePx}px`;
          gutter.style.lineHeight = `${lineHeightPx}px`;
          root.style.setProperty("--rsw-font-px", `${fontSizePx}px`);
          root.style.setProperty("--rsw-line-px", `${lineHeightPx}px`);
          root.style.setProperty("--rsw-tab", String(tabSize));
          if (cfg.colors) {
            for (const [k, v] of Object.entries(cfg.colors)) {
              root.style.setProperty(`--rsw-${k}`, v);
            }
          }
          lastThemeSig = themeSig;
          renderGutter(Math.max(1, lastGutterLines));
          updateActiveLine();
        }

        ta.readOnly = !!cfg.readOnly;

        const switched = cfg.scriptId !== scriptId;
        scriptId = cfg.scriptId || "";

        // Update diagnostics map if changed.
        const nextDiagSig = cfg.diagSig || "";
        let diagsChanged = false;
        if (nextDiagSig !== lastDiagSig) {
          lastDiagSig = nextDiagSig;
          diagMap = new Map();
          if (Array.isArray(cfg.diags)) {
            for (const d of cfg.diags) {
              const ln = d.line | 0;
              const prev = diagMap.get(ln);
              if (!prev || d.severity === "error") {
                diagMap.set(ln, d.severity);
              }
            }
          }
          diagsChanged = true;
        }

        // Apply external text updates (tab switch, undo/redo, format, autocomplete accept,
        // mobile toolbar insert, Team Create edit) without clobbering active typing.
        const extVer = typeof cfg.textVersion === "number" ? cfg.textVersion : 0;
        if (switched || extVer !== lastExternalVersion) {
          lastExternalVersion = extVer;
          const nextText = typeof cfg.text === "string" ? cfg.text : "";
          if (ta.value !== nextText) {
            const prevScrollTop = ta.scrollTop;
            const prevScrollLeft = ta.scrollLeft;
            ta.value = nextText;
            if (!switched) {
              ta.scrollTop = prevScrollTop;
              ta.scrollLeft = prevScrollLeft;
            } else {
              ta.scrollTop = 0;
              ta.scrollLeft = 0;
            }
          }
          renderHighlight(true);
        } else if (diagsChanged) {
          renderHighlight(true);
        }

        if (Array.isArray(cfg.setCursor) && cfg.setCursor.length === 2) {
          const s = charToUtf16(ta.value, cfg.setCursor[0]);
          const e = charToUtf16(ta.value, cfg.setCursor[1]);
          ta.selectionStart = s;
          ta.selectionEnd = e;
          updateActiveLine();
        }

        if (typeof cfg.scrollTopLine === "number" && Number.isFinite(cfg.scrollTopLine)) {
          suppressScrollEmit = true;
          const maxScroll = Math.max(0, ta.scrollHeight - ta.clientHeight);
          ta.scrollTop = Math.max(0, Math.min(maxScroll, cfg.scrollTopLine * lineHeightPx));
          lastEmittedTopLine = ta.scrollTop / Math.max(1, lineHeightPx);
          syncScroll();
          suppressScrollEmit = false;
        }

        if (typeof cfg.gotoLine === "number" && cfg.gotoLine >= 1) {
          const val = ta.value;
          let ln = 1;
          let idx = 0;
          while (ln < cfg.gotoLine && idx < val.length) {
            const nl = val.indexOf("\n", idx);
            if (nl === -1) { idx = val.length; break; }
            idx = nl + 1;
            ln++;
          }
          ta.selectionStart = idx;
          ta.selectionEnd = idx;
          scrollToUtf16(idx);
          ta.focus({ preventScroll: true });
        }

        if (cfg.openFind) {
          openFind(false);
        }
        if (cfg.requestFocus && !cfg.occluded) {
          ta.focus({ preventScroll: true });
        }

        // Sync autocomplete popup state.
        const nextAcSig = cfg.acSig || "";
        if (nextAcSig !== lastAcSig) {
          lastAcSig = nextAcSig;
          acOpen = !!cfg.acOpen;
          acSelected = cfg.acSelected | 0;
          acItems = Array.isArray(cfg.acItems) ? cfg.acItems : [];
          renderAutocomplete();
        }

        if (!isVisible) {
          isVisible = true;
          root.classList.add("rsw-visible");
          renderHighlight(true);
        }
        this.setOccluded(!!cfg.occluded);
      },
    };
  }

  const init = () => {
    if (!window.__rswScriptDom) {
      window.__rswScriptDom = createDomEditor();
    }
  };
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init, { once: true });
  } else {
    init();
  }
})();
