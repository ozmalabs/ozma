/* Browser-local synthetic L1 recorder and schema for the W6 read contract.
 *
 * Runs inside the page before site scripts. It wraps fetch only to observe
 * allowlisted request metadata and response fields; it never records raw
 * headers, cookies, storage, URLs with secrets, author names or message text.
 * The trace stays in page memory until the test asks for a sanitized dump.
 */
(function () {
  "use strict";

  const config = window.__OZMA_W6_CONTRACT_CONFIG__ || { tenant: "unknown", profile: "unknown" };
  const entries = [];
  const originalFetch = window.fetch.bind(window);
  const ALLOWED_ROUTES = ["/history", "/events"];
  const ALLOWED_QUERY = ["channel", "cursor", "after"];
  const SHA256_RE = /^[0-9a-f]{64}$/;
  const FORBIDDEN_KEYS = new Set([
    "headers", "cookies", "cookie", "storage", "localStorage", "sessionStorage",
    "author", "text", "url", "token", "secret", "content", "raw", "body",
  ]);

  const SCHEMA = {
    schema_version: 1,
    top_keys: ["schema_version", "binding", "entries"],
    binding_keys: ["tenant", "profile"],
    common_keys: ["kind", "tenant", "profile"],
    kinds: {
      gesture: ["action"],
      request: ["method", "route", "query_keys", "query", "status", "body_sanitized"],
      view: ["action", "channel", "aria_pressed", "rows", "status_kind", "status_text", "controls", "focus"],
    },
    row_keys: ["id", "revision", "author_sha256", "text_sha256", "text_length"],
    view_row_keys: ["id", "revision", "author_sha256", "text_sha256", "accessible_name_sha256", "text_length"],
    control_keys: ["a", "b", "events", "older"],
    allowed_routes: ALLOWED_ROUTES,
    allowed_query_keys: ALLOWED_QUERY,
    max_entries: 100,
    max_string: 256,
  };

  function isPlainObject(value) {
    return value !== null && typeof value === "object" && !Array.isArray(value);
  }

  function checkString(value, maxLen) {
    return typeof value === "string" && value.length <= (maxLen || SCHEMA.max_string) && !/[\r\n]/.test(value);
  }

  function checkNoForbidden(value) {
    if (Array.isArray(value)) return value.every(checkNoForbidden);
    if (!isPlainObject(value)) return true;
    for (const key of Object.keys(value)) {
      if (FORBIDDEN_KEYS.has(key)) return false;
      if (!checkNoForbidden(value[key])) return false;
    }
    return true;
  }

  function exactKeys(obj, keys, requiredKeys) {
    if (!isPlainObject(obj)) return false;
    const actual = Object.keys(obj).sort();
    const allowed = [...keys].sort();
    if (actual.some(k => !allowed.includes(k))) return false;
    const required = requiredKeys || keys;
    return required.every(k => Object.prototype.hasOwnProperty.call(obj, k));
  }

  function checkSha(value) {
    return typeof value === "string" && SHA256_RE.test(value);
  }

  function validateRow(row, keys) {
    if (!exactKeys(row, keys)) return false;
    return Number.isSafeInteger(row.id) && row.id > 0 &&
      Number.isSafeInteger(row.revision) && row.revision >= 0 &&
      checkSha(row.author_sha256) && checkSha(row.text_sha256) &&
      Number.isSafeInteger(row.text_length) && row.text_length >= 0 &&
      (!keys.includes("accessible_name_sha256") || checkSha(row.accessible_name_sha256));
  }

  function validateHistoryBody(body) {
    if (!exactKeys(body, ["tenant", "channel", "seq", "next", "rows"])) return false;
    return checkString(body.tenant, 32) && checkString(body.channel, 32) &&
      Number.isSafeInteger(body.seq) && body.seq >= 0 &&
      (body.next === null || checkString(body.next, 64)) &&
      Array.isArray(body.rows) && body.rows.length <= 256 &&
      body.rows.every(row => validateRow(row, SCHEMA.row_keys));
  }

  function validateEventsBody(body) {
    if (!exactKeys(body, ["tenant", "channel", "events"])) return false;
    if (!checkString(body.tenant, 32) || !checkString(body.channel, 32) ||
        !Array.isArray(body.events) || body.events.length > 256) return false;
    return body.events.every(event => {
      if (!isPlainObject(event)) return false;
      if (event.kind === "delete") {
        return exactKeys(event, ["kind", "seq", "id"]) &&
          checkString(event.kind, 16) && Number.isSafeInteger(event.seq) &&
          Number.isSafeInteger(event.id) && event.id > 0;
      }
      if (event.kind === "edit" || event.kind === "add") {
        return exactKeys(event, ["kind", "seq", "row"]) &&
          checkString(event.kind, 16) && Number.isSafeInteger(event.seq) &&
          validateRow(event.row, SCHEMA.row_keys);
      }
      return false;
    });
  }

  function validateRequestEntry(entry) {
    if (!exactKeys(entry, [...SCHEMA.common_keys, ...SCHEMA.kinds.request])) return false;
    if (entry.method !== "GET" && entry.method !== "POST" && entry.method !== "PUT" &&
        entry.method !== "PATCH" && entry.method !== "DELETE") return false;
    if (!SCHEMA.allowed_routes.includes(entry.route)) return false;
    if (!Array.isArray(entry.query_keys) || !entry.query_keys.every(k => SCHEMA.allowed_query_keys.includes(k))) return false;
    if (!exactKeys(entry.query, entry.query_keys)) return false;
    if (!entry.query_keys.every(k => checkString(entry.query[k], 64))) return false;
    if (!Number.isSafeInteger(entry.status) || entry.status < 0 || entry.status > 599) return false;
    const body = entry.body_sanitized;
    if (!isPlainObject(body)) return false;
    if (Object.prototype.hasOwnProperty.call(body, "error_code")) {
      return exactKeys(body, ["status", "error_code"]) &&
        Number.isSafeInteger(body.status) && checkString(body.error_code, 64);
    }
    if (entry.route === "/history") return validateHistoryBody(body);
    if (entry.route === "/events") return validateEventsBody(body);
    return false;
  }

  function validateViewEntry(entry) {
    if (!exactKeys(entry, [...SCHEMA.common_keys, ...SCHEMA.kinds.view])) return false;
    if (!checkString(entry.action, 32) || !checkString(entry.channel, 32) ||
        !checkString(entry.aria_pressed, 32) || !checkString(entry.status_kind, 32) ||
        !checkString(entry.status_text, 256) || !checkString(entry.focus, 32)) return false;
    if (!Array.isArray(entry.rows) || entry.rows.length > 256 ||
        !entry.rows.every(row => validateRow(row, SCHEMA.view_row_keys))) return false;
    if (!exactKeys(entry.controls, SCHEMA.control_keys)) return false;
    return SCHEMA.control_keys.every(key => entry.controls[key] === "enabled" || entry.controls[key] === "disabled");
  }

  function validateTrace(trace) {
    if (!exactKeys(trace, SCHEMA.top_keys) || trace.schema_version !== SCHEMA.schema_version) return false;
    if (!exactKeys(trace.binding, SCHEMA.binding_keys) ||
        !checkString(trace.binding.tenant, 64) || !checkString(trace.binding.profile, 128)) return false;
    if (!Array.isArray(trace.entries) || trace.entries.length > SCHEMA.max_entries) return false;
    if (!checkNoForbidden(trace)) return false;
    return trace.entries.every(entry => {
      if (!isPlainObject(entry) || entry.tenant !== trace.binding.tenant ||
          entry.profile !== trace.binding.profile) return false;
      if (entry.kind === "gesture") {
        return exactKeys(entry, [...SCHEMA.common_keys, ...SCHEMA.kinds.gesture]) &&
          checkString(entry.action, 32);
      }
      if (entry.kind === "request") return validateRequestEntry(entry);
      if (entry.kind === "view") return validateViewEntry(entry);
      return false;
    });
  }

  async function sha256(text) {
    const encoded = new TextEncoder().encode(String(text));
    const digest = await crypto.subtle.digest("SHA-256", encoded);
    return Array.from(new Uint8Array(digest)).map(b => b.toString(16).padStart(2, "0")).join("");
  }

  async function sanitizeRow(row) {
    const author = String(row.author);
    const text = String(row.text);
    return {
      id: row.id,
      revision: row.revision,
      author_sha256: await sha256(author),
      text_sha256: await sha256(text),
      text_length: text.length,
    };
  }

  function sanitizeQuery(url) {
    const query = {};
    for (const key of ALLOWED_QUERY) {
      if (url.searchParams.has(key)) {
        const value = url.searchParams.get(key);
        if (/^[A-Za-z0-9_-]{1,32}$/.test(value)) query[key] = value;
      }
    }
    return query;
  }

  function errorCode(message) {
    switch (message) {
      case "not a member": return "not_a_member";
      case "unknown channel": return "unknown_channel";
      case "unknown cursor": return "unknown_cursor";
      case "invalid after": return "invalid_after";
      default: return "error";
    }
  }

  async function sanitizeResponse(route, status, json) {
    if (status !== 200) {
      return {
        status,
        error_code: errorCode(isPlainObject(json) ? json.error : undefined),
      };
    }
    if (route === "/history") {
      if (!isPlainObject(json) || !Array.isArray(json.rows)) {
        return {status, error_code: "malformed"};
      }
      const rows = [];
      for (const row of json.rows) rows.push(await sanitizeRow(row));
      return {
        tenant: String(json.tenant),
        channel: String(json.channel),
        seq: json.seq,
        next: json.next == null ? null : String(json.next),
        rows,
      };
    }
    const events = [];
    for (const event of json.events) {
      const item = {kind: event.kind, seq: event.seq};
      if (event.kind === "delete") item.id = event.id;
      else item.row = await sanitizeRow(event.row);
      events.push(item);
    }
    return {
      tenant: String(json.tenant),
      channel: String(json.channel),
      events,
    };
  }

  function pushEntry(entry) {
    entries.push(entry);
    return entry;
  }

  window.fetch = async function recorderFetch(input, init) {
    const rawUrl = typeof input === "string"
      ? input
      : (input instanceof URL ? input.href : input.url);
    const url = new URL(rawUrl, location.href);
    if (!ALLOWED_ROUTES.includes(url.pathname)) {
      return originalFetch(input, init);
    }
    const method = String(
      (init && init.method) || (typeof input !== "string" && input.method) || "GET"
    ).toUpperCase();
    const query = sanitizeQuery(url);
    let response;
    try {
      response = await originalFetch(input, init);
    } catch (error) {
      pushEntry({
        kind: "request", tenant: config.tenant, profile: config.profile,
        method, route: url.pathname, query_keys: Object.keys(query).sort(),
        query, status: 0, body_sanitized: {status: 0, error_code: "network"},
      });
      throw error;
    }
    const clone = response.clone();
    let json = null;
    try {
      json = await clone.json();
    } catch (error) {
      json = null;
    }
    const body = await sanitizeResponse(url.pathname, response.status, json);
    pushEntry({
      kind: "request", tenant: config.tenant, profile: config.profile,
      method, route: url.pathname, query_keys: Object.keys(query).sort(),
      query, status: response.status, body_sanitized: body,
    });
    return response;
  };

  function gesture(action) {
    return pushEntry({
      kind: "gesture",
      tenant: config.tenant,
      profile: config.profile,
      action: String(action),
    });
  }

  function statusKind(text) {
    if (/^Channel .* — loaded 0 messages\.$/.test(text)) return "empty";
    if (/^Channel .* — loaded \d+ messages\.$/.test(text)) return "loaded";
    if (/^Channel .* — load failed:/.test(text)) return "load_failed";
    if (/^Channel .* — \d+ messages loaded\.$/.test(text)) return "older_loaded";
    if (/^Channel .* — applied \d+ events?, sequence \d+\.$/.test(text)) return "events_applied";
    if (/^Channel .* — \d+ messages, sequence \d+\.$/.test(text)) return "cached_return";
    if (/^Loading /.test(text)) return "loading";
    return "unknown";
  }

  async function captureView(action) {
    const rowsEl = document.getElementById("rows");
    const rowNodes = rowsEl ? [...rowsEl.querySelectorAll(":scope > [data-id]")] : [];
    const rows = [];
    for (const node of rowNodes) {
      const authorEl = node.querySelector(".author");
      const textEl = node.querySelector(".text");
      const author = authorEl ? authorEl.textContent.trim() : "";
      const text = textEl ? textEl.textContent.trim() : "";
      const accessibleName = `${author}: ${text}`;
      rows.push({
        id: Number(node.dataset.id),
        revision: Number(node.dataset.revision),
        author_sha256: await sha256(author),
        text_sha256: await sha256(text),
        accessible_name_sha256: await sha256(accessibleName),
        text_length: text.length,
      });
    }
    const statusEl = document.getElementById("status");
    const status_text = statusEl ? statusEl.textContent.trim() : "";
    const controls = {};
    for (const key of SCHEMA.control_keys) {
      const el = document.getElementById(key);
      controls[key] = el && !el.disabled ? "enabled" : "disabled";
    }
    const pressed = document.querySelector('nav button[aria-pressed="true"]');
    const channel = pressed ? pressed.id : "";
    const active = document.activeElement;
    const focus = active && active.id ? active.id : (active ? active.tagName : "BODY");
    return pushEntry({
      kind: "view",
      tenant: config.tenant,
      profile: config.profile,
      action: String(action),
      channel,
      aria_pressed: channel,
      rows,
      status_kind: statusKind(status_text),
      status_text,
      controls,
      focus,
    });
  }

  function dump() {
    const trace = {
      schema_version: SCHEMA.schema_version,
      binding: {tenant: config.tenant, profile: config.profile},
      entries: entries.slice(),
    };
    if (!validateTrace(trace)) {
      throw new Error("recorder trace failed local schema validation");
    }
    return JSON.parse(JSON.stringify(trace));
  }

  window.__ozmaW6ContractRecorder = {
    schema: SCHEMA,
    validateTrace,
    gesture,
    captureView,
    dump,
  };
})();
