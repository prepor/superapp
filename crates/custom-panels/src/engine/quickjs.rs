//! Embedded non-JIT QuickJS-NG (`rquickjs 0.15`) implementation of the custom panel VM.
//!
//! Enforces strict per-instance bounds:
//! - 32 MiB heap limit, 512 KiB stack limit
//! - 500 ms synchronous interrupt deadline per VM entry (`init`, `render`, callback, promise resume)
//! - Explicit capability checks (`sql_read`, `kv`, `actions`, `net`, `exec`)
//! - Generation-scoped callbacks (old render closures retired on every re-render)

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::{CatchResultExt, Context, Ctx, Error, Function, Module, Object, Runtime, Value};
use superapp_core::{CustomPanelCapability, CustomViewport};

use crate::db::CustomPanelsDb;
use crate::host::{
    hash_json_value, parse_ai_ask_request, run_sql_query, run_sql_query_with_deps, run_sql_schema,
};
use crate::snapshot_decode::{DecodedSnapshot, decode_snapshot_json};

use super::{AsyncHostOp, NavDirective, ReactiveSqlMode, VmHostConfig, VmTurnOutput};

const MEMORY_LIMIT_BYTES: usize = 32 * 1024 * 1024;
const STACK_LIMIT_BYTES: usize = 512 * 1024;
const TURN_BUDGET_MS: u64 = 500;

const SUPERAPP_UI_MODULE_JS: &str = r#"
const __rt = globalThis.__superapp_rt;

function regCb(fn) {
  if (typeof fn !== "function") return null;
  return __rt.registerCallback(fn);
}

function cleanChildren(arr) {
  if (!Array.isArray(arr)) return [];
  const out = [];
  for (const item of arr) {
    if (item === null || item === undefined || item === false) continue;
    if (Array.isArray(item)) {
      for (const nested of cleanChildren(item)) out.push(nested);
    } else if (typeof item === "string" || typeof item === "number") {
      out.push({ $brick: "custom", node: "text", text: String(item), selectable: true, style: {}, children: [] });
    } else {
      out.push(item);
    }
  }
  return out;
}

export class View {
  init(_props, _cx) {}
  render(_cx) { return []; }
  actions(_cx) { return []; }
  context(_cx) { return {}; }
  close(_cx) {}
}

// --- Tier-1 Native Superapp Bricks ---
export function header(title, opts = {}) {
  return { $brick: "header", title: String(title ?? ""), stats: Array.isArray(opts.stats) ? opts.stats : [] };
}

export function listView(opts = {}) {
  return {
    $brick: "listView",
    id: String(opts.id ?? "list"),
    placeholder: String(opts.placeholder ?? "Filter…"),
    columns: Array.isArray(opts.columns) ? opts.columns.map(String) : [],
    tags: Array.isArray(opts.tags) ? opts.tags : [],
    rows: Array.isArray(opts.rows) ? opts.rows : [],
    onOpen: regCb(opts.onOpen),
    onSelect: regCb(opts.onSelect),
  };
}

export function meta(entries = []) {
  return { $brick: "meta", entries: Array.isArray(entries) ? entries : [] };
}

export function richDoc(markdown = "") {
  return { $brick: "richDoc", markdown: String(markdown ?? "") };
}

export function textBlock(runs = []) {
  return { $brick: "textBlock", runs: Array.isArray(runs) ? runs : [] };
}

export function feed(entries = []) {
  return { $brick: "feed", entries: Array.isArray(entries) ? entries : [] };
}

// --- Tier-2 Curated Monochrome Primitives ---
export function col(children = [], style = {}) {
  return { $brick: "custom", node: "col", style, children: cleanChildren(children) };
}

export function row(children = [], style = {}) {
  return { $brick: "custom", node: "row", style, children: cleanChildren(children) };
}

export function wrap(children = [], style = {}) {
  return { $brick: "custom", node: "wrap", style, children: cleanChildren(children) };
}

export function card(children = [], opts = {}) {
  const { onClick, ...style } = opts || {};
  return {
    $brick: "custom",
    node: "card",
    onClick: regCb(onClick),
    style: { surface: "inset", border: true, p: 12, radius: 4, ...style },
    children: cleanChildren(children),
  };
}

export function scroll(children = [], opts = {}) {
  const { maxHeightPx, ...style } = opts || {};
  return { $brick: "custom", node: "scroll", maxHeightPx, style, children: cleanChildren(children) };
}

export function divider() {
  return { $brick: "custom", node: "divider", style: {}, children: [] };
}

export function spacer(sizePx = 8) {
  return { $brick: "custom", node: "spacer", sizePx: Number(sizePx) || 8, style: {}, children: [] };
}

export function text(content = "", opts = {}) {
  const { selectable = true, ...style } = opts || {};
  return { $brick: "custom", node: "text", text: String(content ?? ""), selectable: Boolean(selectable), style, children: [] };
}

export function metric(opts = {}) {
  const { label, value, detail, tone = "neutral", style, ...rest } = opts || {};
  return {
    $brick: "custom",
    node: "metric",
    label: String(label ?? ""),
    value: String(value ?? ""),
    detail: detail != null ? String(detail) : null,
    tone,
    style: { ...rest, ...(style || {}) },
    children: [],
  };
}

export function badge(label = "", opts = {}) {
  const { tone = "neutral", style, ...rest } = opts || {};
  return {
    $brick: "custom",
    node: "badge",
    label: String(label ?? ""),
    tone,
    style: { ...rest, ...(style || {}) },
    children: [],
  };
}

export function progress(opts = {}) {
  const { value = 0, max = 100, label, tone = "neutral", style, ...rest } = opts || {};
  return {
    $brick: "custom",
    node: "progress",
    value: Number(value),
    max: Number(max),
    label: label != null ? String(label) : null,
    tone,
    style: { ...rest, ...(style || {}) },
    children: [],
  };
}

export function barChart(opts = {}) {
  const { items, max, style, ...rest } = opts || {};
  return {
    $brick: "custom",
    node: "barChart",
    items: Array.isArray(items) ? items : [],
    max: max != null ? Number(max) : null,
    style: { ...rest, ...(style || {}) },
    children: [],
  };
}

export function sparkline(opts = {}) {
  const { values, label, tone = "neutral", style, ...rest } = opts || {};
  return {
    $brick: "custom",
    node: "sparkline",
    values: Array.isArray(values) ? values : [],
    label: label != null ? String(label) : null,
    tone,
    style: { ...rest, ...(style || {}) },
    children: [],
  };
}

export function spinner(opts = {}) {
  const { label, style, ...rest } = opts || {};
  return {
    $brick: "custom",
    node: "spinner",
    label: label != null ? String(label) : null,
    style: { ...rest, ...(style || {}) },
    children: [],
  };
}

export function button(label = "Button", opts = {}) {
  const { tone = "neutral", disabled = false, onClick, style, ...rest } = opts || {};
  return {
    $brick: "custom",
    node: "button",
    label: String(label ?? ""),
    tone,
    disabled: Boolean(disabled),
    onClick: regCb(onClick),
    style: { ...rest, ...(style || {}) },
    children: [],
  };
}

export function toggle(opts = {}) {
  const { label, checked, disabled, onChange, style, ...rest } = opts || {};
  return {
    $brick: "custom",
    node: "toggle",
    label: String(label ?? ""),
    checked: Boolean(checked),
    disabled: Boolean(disabled),
    onChange: regCb(onChange),
    style: { ...rest, ...(style || {}) },
    children: [],
  };
}

export function tabs(opts = {}) {
  const { items, activeId, onSelect, style, ...rest } = opts || {};
  return {
    $brick: "custom",
    node: "tabs",
    items: Array.isArray(items) ? items : [],
    activeId: String(activeId ?? ""),
    onSelect: regCb(onSelect),
    style: { ...rest, ...(style || {}) },
    children: [],
  };
}

export function input(opts = {}) {
  const { id, value, placeholder, multiline, onChange, onSubmit, style, ...rest } = opts || {};
  return {
    $brick: "custom",
    node: "input",
    inputId: String(id ?? ""),
    value: String(value ?? ""),
    placeholder: String(placeholder ?? ""),
    multiline: Boolean(multiline),
    onChange: regCb(onChange),
    onSubmit: regCb(onSubmit),
    style: { ...rest, ...(style || {}) },
    children: [],
  };
}
"#;

const SUPERAPP_HOST_MODULE_JS: &str = r#"
const __h = globalThis.__superapp_host;
const __rt = globalThis.__superapp_rt;

function parseResult(raw) {
  const parsed = JSON.parse(raw);
  if (!parsed.ok) {
    const err = new Error(parsed.error || "host call failed");
    if (parsed.code) err.code = parsed.code;
    throw err;
  }
  return parsed.value;
}

export const sql = {
  query(querySql, params = []) {
    return parseResult(__h.sqlQuery(String(querySql ?? ""), JSON.stringify(Array.isArray(params) ? params : [])));
  },
  schema(tables) {
    return parseResult(__h.sqlSchema(tables ? JSON.stringify(tables) : ""));
  },
};

export const kv = {
  get(key) {
    const raw = parseResult(__h.kvGet(String(key ?? "")));
    return raw === null ? null : JSON.parse(raw);
  },
  set(key, value) {
    parseResult(__h.kvSet(String(key ?? ""), JSON.stringify(value === undefined ? null : value)));
  },
  delete(key) {
    return parseResult(__h.kvDelete(String(key ?? "")));
  },
  keys() {
    return parseResult(__h.kvKeys());
  },
};

export const actions = {
  call(name, input = {}) {
    return __rt.requestAsync("action", JSON.stringify({ name: String(name ?? ""), input: input ?? {} }));
  },
};

export const panel = {
  openChild(kind, arg = "", label = "") {
    __h.panelNav(String(kind ?? ""), String(arg ?? ""), String(label ?? ""), "child");
  },
  preview(kind, arg = "", label = "") {
    __h.panelNav(String(kind ?? ""), String(arg ?? ""), String(label ?? ""), "preview");
  },
  openInSidebar(kind, arg = "", label = "") {
    __h.panelNav(String(kind ?? ""), String(arg ?? ""), String(label ?? ""), "sidebar");
  },
  openInNewLocus(kind, arg = "", label = "") {
    __h.panelNav(String(kind ?? ""), String(arg ?? ""), String(label ?? ""), "new_locus");
  },
  closeSelf() {
    __h.panelNav("", "", "", "close_self");
  },
};

export function viewport() {
  return JSON.parse(__h.viewport());
}

export function checking() {
  return Boolean(__h.checking());
}

function execFn(program, args = [], opts = {}) {
  return __rt.requestAsync("exec", JSON.stringify({
    program: String(program ?? ""),
    args: Array.isArray(args) ? args.map(String) : [],
    ...(opts || {}),
  }));
}
Object.defineProperty(execFn, "available", {
  get() { return Boolean(__h.execAvailable()); },
  enumerable: true,
});
export const exec = execFn;

export function fetch(url, opts = {}) {
  return __rt.requestAsync("fetch", JSON.stringify({
    url: String(url ?? ""),
    ...(opts || {}),
  })).then((res) => ({
    ...res,
    json() { return JSON.parse(this.body); },
  }));
}

function aiAsk(promptOrOpts, maybeOpts) {
  let payload;
  if (typeof promptOrOpts === "string") {
    payload = { ...(maybeOpts && typeof maybeOpts === "object" ? maybeOpts : {}), prompt: promptOrOpts };
  } else if (promptOrOpts && typeof promptOrOpts === "object") {
    payload = { ...promptOrOpts };
  } else {
    payload = { prompt: "" };
  }
  return __rt.requestAsync("ai_ask", JSON.stringify(payload));
}
export const ai = {
  ask: aiAsk,
  get available() { return Boolean(__h.aiAvailable()); },
  get actionsAvailable() { return Boolean(__h.aiActionsAvailable()); },
};
"#;

const BOOTSTRAP_RUNTIME_JS: &str = r#"
(function() {
  const __h = globalThis.__superapp_host;
  let nextCbId = 1;
  let nextReqId = 1;
  let nextTimerId = 1;
  let nextSqlSubId = 1;
  const MAX_RETIRED_CALLBACKS = 4096;
  const MAX_HOT_CALLBACKS = 64;
  const MAX_SQL_SUBS = 16;
  let activeCallbacks = new Map();
  const retiredCallbacks = new Map();
  const hotCallbacks = new Map();
  const pendingPromises = new Map();
  const activeTimers = new Map();
  const activeSqlSubs = new Map();
  const renderUseSubs = new Map();
  let inRender = false;
  let seenRenderUseKeys = null;
  let addedRenderUseInPass = null;
  let viewInstance = null;

  function parseHostRes(raw) {
    const parsed = JSON.parse(raw);
    if (!parsed.ok) {
      const err = new Error(parsed.error || "host call failed");
      if (parsed.code) err.code = parsed.code;
      throw err;
    }
    return parsed.value;
  }

  function makeHostError(rawErr) {
    let msg = rawErr || "Async host error";
    let code = null;
    try {
      const parsed = JSON.parse(rawErr);
      if (parsed && typeof parsed === "object" && parsed.message) {
        msg = String(parsed.message);
        code = parsed.code ? String(parsed.code) : null;
      }
    } catch (_) {}
    const e = new Error(msg);
    if (code) e.code = code;
    return e;
  }

  function applySqlResultToHandle(handle, res) {
    handle.columns = Array.isArray(res.columns) ? res.columns : [];
    handle.rows = Array.isArray(res.rows) ? res.rows : [];
    handle.rowsReturned = Number(res.rowsReturned ?? res.rows_returned ?? handle.rows.length);
    handle.truncated = Boolean(res.truncated);
    handle.loading = false;
    handle.error = null;
    handle.revision = (handle.revision || 0) + 1;
  }

  function normalizeSqlParams(params) {
    return JSON.stringify(Array.isArray(params) ? params : []);
  }

  function normalizeDebounceMs(opts) {
    const raw = opts && typeof opts === "object" ? opts.debounceMs : undefined;
    if (raw === undefined || raw === null) return 150;
    const n = Number(raw);
    if (!Number.isFinite(n)) return 150;
    return Math.max(50, Math.min(10_000, Math.round(n)));
  }

  function makeLiveHandle(subId, entry, initial) {
    const handle = {
      columns: [],
      rows: [],
      rowsReturned: 0,
      truncated: false,
      loading: false,
      error: null,
      revision: 0,
      setParams(nextParams = []) {
        if (entry.closed) return;
        const pJson = normalizeSqlParams(nextParams);
        entry.paramsJson = pJson;
        const res = parseHostRes(__h.sqlLiveUpdate(subId, entry.sql, pJson));
        applySqlResultToHandle(handle, res);
        entry.lastResult = res;
        __h.notify();
      },
      setQuery(nextSql, nextParams = []) {
        if (entry.closed) return;
        const s = String(nextSql ?? "");
        const pJson = normalizeSqlParams(nextParams);
        entry.sql = s;
        entry.paramsJson = pJson;
        const res = parseHostRes(__h.sqlLiveUpdate(subId, s, pJson));
        applySqlResultToHandle(handle, res);
        entry.lastResult = res;
        __h.notify();
      },
      refresh() {
        if (entry.closed) return;
        const res = parseHostRes(__h.sqlLiveUpdate(subId, entry.sql, entry.paramsJson));
        applySqlResultToHandle(handle, res);
        entry.lastResult = res;
        __h.notify();
      },
      close() {
        if (entry.closed) return;
        entry.closed = true;
        activeSqlSubs.delete(subId);
        __h.sqlLiveClose(subId);
      },
    };
    applySqlResultToHandle(handle, initial);
    return handle;
  }

  function makeCx() {
    return {
      notify() { __h.notify(); },
      spawn(fn) {
        if (typeof fn !== "function") return;
        Promise.resolve().then(() => fn(makeCx())).catch((err) => {
          __h.recordWarning("Unhandled async error in cx.spawn: " + (err && err.stack ? err.stack : String(err)));
        });
      },
      sql: {
        live(querySql, params = [], opts = {}) {
          if (activeSqlSubs.size >= MAX_SQL_SUBS) {
            throw new Error("Max " + MAX_SQL_SUBS + " active reactive SQL queries per panel instance exceeded");
          }
          const subId = nextSqlSubId++;
          const sqlStr = String(querySql ?? "");
          const paramsJson = normalizeSqlParams(params);
          const debounceMs = normalizeDebounceMs(opts);
          const initial = parseHostRes(__h.sqlLiveRegister(subId, sqlStr, paramsJson, debounceMs, "live", false));
          const entry = {
            mode: "live",
            isUse: false,
            sql: sqlStr,
            paramsJson,
            lastResult: initial,
            handle: null,
            closed: false,
          };
          const handle = makeLiveHandle(subId, entry, initial);
          entry.handle = handle;
          activeSqlSubs.set(subId, entry);
          return handle;
        },
        use(querySql, params = [], opts = {}) {
          if (!inRender || !seenRenderUseKeys) {
            throw new Error("cx.sql.use() may only be called inside render(cx); use cx.sql.live() in init() or cx.sql.watch() for callbacks");
          }
          const sqlStr = String(querySql ?? "");
          const paramsJson = normalizeSqlParams(params);
          const key = sqlStr + "\0" + paramsJson;
          seenRenderUseKeys.add(key);
          const existing = renderUseSubs.get(key);
          if (existing) {
            return existing.snapshot;
          }
          // Allow temporary headroom during render() while retiring dropped keys at render end.
          if (activeSqlSubs.size >= MAX_SQL_SUBS * 2) {
            throw new Error("Max " + MAX_SQL_SUBS + " active reactive SQL queries per panel instance exceeded");
          }
          const subId = nextSqlSubId++;
          const debounceMs = normalizeDebounceMs(opts);
          const initial = parseHostRes(__h.sqlLiveRegister(subId, sqlStr, paramsJson, debounceMs, "live", false));
          const snapshot = {
            columns: Array.isArray(initial.columns) ? initial.columns : [],
            rows: Array.isArray(initial.rows) ? initial.rows : [],
            rowsReturned: Number(initial.rowsReturned ?? initial.rows_returned ?? 0),
            truncated: Boolean(initial.truncated),
            loading: false,
            error: null,
            revision: 1,
          };
          const entry = {
            mode: "live",
            isUse: true,
            useKey: key,
            sql: sqlStr,
            paramsJson,
            lastResult: initial,
            handle: snapshot,
            closed: false,
          };
          activeSqlSubs.set(subId, entry);
          renderUseSubs.set(key, { subId, snapshot });
          if (addedRenderUseInPass) addedRenderUseInPass.push([key, subId]);
          return snapshot;
        },
        watch(querySql, paramsOrCb, cbOrOpts, maybeOpts) {
          let params;
          let cb;
          let opts;
          if (typeof paramsOrCb === "function") {
            params = [];
            cb = paramsOrCb;
            opts = cbOrOpts || {};
          } else {
            params = Array.isArray(paramsOrCb) ? paramsOrCb : [];
            cb = cbOrOpts;
            opts = maybeOpts || {};
          }
          if (typeof cb !== "function") {
            throw new Error("cx.sql.watch() requires a callback function");
          }
          if (activeSqlSubs.size >= MAX_SQL_SUBS) {
            throw new Error("Max " + MAX_SQL_SUBS + " active reactive SQL queries per panel instance exceeded");
          }
          const subId = nextSqlSubId++;
          const sqlStr = String(querySql ?? "");
          const paramsJson = normalizeSqlParams(params);
          const debounceMs = normalizeDebounceMs(opts);
          const fireImmediately = Boolean(opts && opts.fireImmediately);
          const initial = parseHostRes(__h.sqlLiveRegister(subId, sqlStr, paramsJson, debounceMs, "watch", fireImmediately));
          const entry = {
            mode: "watch",
            isUse: false,
            sql: sqlStr,
            paramsJson,
            cb,
            lastResult: { ...initial, error: null },
            closed: false,
          };
          activeSqlSubs.set(subId, entry);
          return {
            setParams(nextParams = []) {
              if (entry.closed) return;
              const pJson = normalizeSqlParams(nextParams);
              entry.paramsJson = pJson;
              const res = parseHostRes(__h.sqlLiveUpdate(subId, entry.sql, pJson));
              entry.lastResult = { ...res, error: null };
            },
            setQuery(nextSql, nextParams = []) {
              if (entry.closed) return;
              const s = String(nextSql ?? "");
              const pJson = normalizeSqlParams(nextParams);
              entry.sql = s;
              entry.paramsJson = pJson;
              const res = parseHostRes(__h.sqlLiveUpdate(subId, s, pJson));
              entry.lastResult = { ...res, error: null };
            },
            refresh() {
              if (entry.closed) return;
              __h.sqlLiveRefresh(subId);
            },
            close() {
              if (entry.closed) return;
              entry.closed = true;
              activeSqlSubs.delete(subId);
              __h.sqlLiveClose(subId);
            },
          };
        },
      },
      timer: {
        after(ms, fn) {
          if (typeof fn !== "function") return 0;
          if (activeTimers.size >= 8) {
            __h.recordWarning("Max 8 active timers per panel instance exceeded");
            return 0;
          }
          const id = nextTimerId++;
          const delay = Math.max(50, Math.min(3_600_000, Number(ms) || 50));
          activeTimers.set(id, { fn, repeating: false });
          __h.scheduleTimer(id, delay, false);
          return id;
        },
        every(ms, fn) {
          if (typeof fn !== "function") return 0;
          if (activeTimers.size >= 8) {
            __h.recordWarning("Max 8 active timers per panel instance exceeded");
            return 0;
          }
          const id = nextTimerId++;
          let interval = Number(ms) || 500;
          if (interval < 500) {
            __h.recordWarning("Repeating timer clamped to 500ms minimum (use spinner() for animations)");
            interval = 500;
          }
          interval = Math.min(3_600_000, interval);
          activeTimers.set(id, { fn, repeating: true });
          __h.scheduleTimer(id, interval, true);
          return id;
        },
        cancel(id) {
          if (activeTimers.delete(id)) {
            __h.cancelTimer(id);
          }
        },
      },
    };
  }

  globalThis.__superapp_rt = {
    registerCallback(fn) {
      const id = nextCbId++;
      activeCallbacks.set(id, fn);
      return id;
    },
    requestAsync(kind, argsJson) {
      const reqId = nextReqId++;
      return new Promise((resolve, reject) => {
        pendingPromises.set(reqId, { resolve, reject });
        const err = __h.queueAsync(reqId, kind, argsJson);
        if (err) {
          pendingPromises.delete(reqId);
          reject(makeHostError(err));
        }
      });
    },
    mount(ViewCtor, propsJson) {
      if (typeof ViewCtor !== "function") {
        throw new Error("Panel module must export `default class ... extends View`");
      }
      const inst = new ViewCtor();
      if (typeof inst.render !== "function") {
        throw new Error("Default exported View must implement render(cx)");
      }
      viewInstance = inst;
      if (typeof inst.init === "function") {
        inst.init(JSON.parse(propsJson), makeCx());
      }
    },
    renderSnapshot() {
      if (!viewInstance) throw new Error("Panel view not mounted");
      const prevActive = activeCallbacks;
      activeCallbacks = new Map();
      let bricks;
      let actions;
      let context;
      inRender = true;
      seenRenderUseKeys = new Set();
      addedRenderUseInPass = [];
      try {
        const cx = makeCx();
        const rawBricks = viewInstance.render(cx);
        bricks = Array.isArray(rawBricks) ? rawBricks : (rawBricks ? [rawBricks] : []);
        const rawActions = typeof viewInstance.actions === "function" ? viewInstance.actions(cx) : [];
        actions = [];
        if (Array.isArray(rawActions)) {
          for (const a of rawActions) {
            if (!a || typeof a !== "object") continue;
            const cbId = typeof a.onRun === "function" ? this.registerCallback(a.onRun) : null;
            actions.push({
              id: a.id,
              label: a.label,
              shortcut: a.shortcut ?? null,
              tone: a.tone ?? "neutral",
              enabled: a.enabled !== false,
              description: a.description ?? "",
              callbackId: cbId,
            });
          }
        }
        context = typeof viewInstance.context === "function" ? (viewInstance.context(cx) || {}) : {};
      } catch (err) {
        activeCallbacks = prevActive;
        if (addedRenderUseInPass) {
          for (const [k, sid] of addedRenderUseInPass) {
            renderUseSubs.delete(k);
            activeSqlSubs.delete(sid);
          }
        }
        inRender = false;
        seenRenderUseKeys = null;
        addedRenderUseInPass = null;
        throw err;
      }
      inRender = false;
      const keptKeys = seenRenderUseKeys;
      const addedInPass = addedRenderUseInPass || [];
      seenRenderUseKeys = null;
      addedRenderUseInPass = null;
      // Retire any `cx.sql.use()` subscriptions not referenced in this render pass.
      for (const [key, info] of Array.from(renderUseSubs.entries())) {
        if (!keptKeys.has(key)) {
          renderUseSubs.delete(key);
          const sub = activeSqlSubs.get(info.subId);
          if (sub) {
            sub.closed = true;
            activeSqlSubs.delete(info.subId);
          }
          __h.sqlLiveClose(info.subId);
        }
      }
      // Enforce the exact 16-subscription cap consistently after retiring dropped keys:
      // close any newly added `use()` subscriptions past the limit and surface an error on them.
      if (activeSqlSubs.size > MAX_SQL_SUBS) {
        for (let idx = addedInPass.length - 1; idx >= 0 && activeSqlSubs.size > MAX_SQL_SUBS; idx--) {
          const [overKey, overSid] = addedInPass[idx];
          const info = renderUseSubs.get(overKey);
          if (info && info.subId === overSid) {
            info.snapshot.error = "Max " + MAX_SQL_SUBS + " active reactive SQL queries per panel instance exceeded";
            renderUseSubs.delete(overKey);
          }
          const sub = activeSqlSubs.get(overSid);
          if (sub) {
            sub.closed = true;
            activeSqlSubs.delete(overSid);
          }
          __h.sqlLiveClose(overSid);
        }
        __h.recordWarning("Panel exceeded max " + MAX_SQL_SUBS + " active reactive SQL queries; excess cx.sql.use() subscriptions were closed");
      }
      // Surface active reactive SQL queries in PanelContext when view.context() omits sqlQueries.
      if ((!Array.isArray(context.sqlQueries) || context.sqlQueries.length === 0) && activeSqlSubs.size > 0) {
        const autoQueries = [];
        let idx = 1;
        for (const sub of activeSqlSubs.values()) {
          if (autoQueries.length >= 8) break;
          autoQueries.push({
            name: (sub.mode === "watch" ? "watch_query_" : "live_query_") + (idx++),
            sql: sub.sql,
            rowsReturned: Number(sub.lastResult?.rowsReturned ?? sub.lastResult?.rows_returned ?? 0),
          });
        }
        context = { ...context, sqlQueries: autoQueries };
      }
      // Retire previous render's callbacks into a dedicated bounded LRU separate from the
      // current render's budget so valid large (>=512-callback) panels never evict displayed callbacks.
      for (const [oldId, oldFn] of prevActive) {
        retiredCallbacks.set(oldId, oldFn);
      }
      while (retiredCallbacks.size > MAX_RETIRED_CALLBACKS) {
        const oldest = retiredCallbacks.keys().next().value;
        retiredCallbacks.delete(oldest);
      }
      return JSON.stringify({ bricks, actions, context });
    },
    dispatchCallback(cbId, payloadJson) {
      const fn = activeCallbacks.get(cbId) || hotCallbacks.get(cbId) || retiredCallbacks.get(cbId);
      if (!fn) return false;
      // Pin actively-dispatched callbacks in a small hot LRU so rapid queued bursts against
      // the same displayed control survive unlimited intervening re-renders even on large panels.
      hotCallbacks.delete(cbId);
      hotCallbacks.set(cbId, fn);
      while (hotCallbacks.size > MAX_HOT_CALLBACKS) {
        const oldest = hotCallbacks.keys().next().value;
        hotCallbacks.delete(oldest);
      }
      const payload = payloadJson ? JSON.parse(payloadJson) : {};
      fn(makeCx(), payload);
      return true;
    },
    resolveAsync(reqId, ok, resultJson) {
      const entry = pendingPromises.get(reqId);
      if (!entry) return;
      pendingPromises.delete(reqId);
      if (ok) {
        entry.resolve(resultJson ? JSON.parse(resultJson) : null);
      } else {
        let msg = resultJson || "Async host error";
        let code = null;
        try {
          const parsed = JSON.parse(resultJson);
          if (parsed && typeof parsed === "object" && parsed.message) {
            msg = parsed.message;
            code = parsed.code || null;
          }
        } catch {}
        const err = new Error(msg);
        if (code) err.code = code;
        entry.reject(err);
      }
    },
    fireTimer(timerId) {
      const entry = activeTimers.get(timerId);
      if (!entry) return;
      if (!entry.repeating) activeTimers.delete(timerId);
      entry.fn(makeCx());
    },
    deliverSqlUpdate(subId, ok, payloadJson, isInitialFire) {
      const entry = activeSqlSubs.get(subId);
      if (!entry || entry.closed) return;
      if (entry.mode === "live") {
        if (ok) {
          const res = JSON.parse(payloadJson);
          applySqlResultToHandle(entry.handle, res);
          entry.lastResult = res;
        } else {
          entry.handle.loading = false;
          entry.handle.error = String(payloadJson || "Reactive SQL query failed");
          entry.handle.revision = (entry.handle.revision || 0) + 1;
        }
        __h.notify();
        return;
      }
      const prev = isInitialFire ? null : entry.lastResult;
      let next;
      if (ok) {
        next = { ...JSON.parse(payloadJson), error: null };
      } else {
        next = {
          columns: [],
          rows: [],
          rowsReturned: 0,
          truncated: false,
          error: String(payloadJson || "Reactive SQL query failed"),
        };
      }
      entry.lastResult = next;
      entry.cb(makeCx(), next, prev);
    },
    close() {
      activeTimers.clear();
      pendingPromises.clear();
      activeSqlSubs.clear();
      renderUseSubs.clear();
      if (viewInstance && typeof viewInstance.close === "function") {
        viewInstance.close(makeCx());
      }
      viewInstance = null;
    },
  };
})();
"#;

struct HostBridgeState {
    cfg: VmHostConfig,
    dirty: bool,
    async_ops: Vec<AsyncHostOp>,
    navs: Vec<NavDirective>,
    warnings: Vec<String>,
    kv_mutated: bool,
    /// Strictly Rust-owned user-gesture flag (`true` ONLY inside user UI callbacks and direct
    /// non-AI continuations; `false` inside `init`, `render`, timers, reactive SQL callbacks, and
    /// chained AI continuations). JS can never modify this flag.
    from_user_gesture: bool,
    /// True strictly while `render(cx)` is running (blocks `ai.ask()` during render).
    in_render: bool,
}

impl HostBridgeState {
    fn has_cap(&self, cap: CustomPanelCapability) -> bool {
        self.cfg.capabilities.contains(&cap)
    }

    fn take_turn_output(&mut self) -> VmTurnOutput {
        VmTurnOutput {
            dirty: std::mem::take(&mut self.dirty),
            async_ops: std::mem::take(&mut self.async_ops),
            navs: std::mem::take(&mut self.navs),
            warnings: std::mem::take(&mut self.warnings),
            kv_mutated: std::mem::take(&mut self.kv_mutated),
        }
    }
}

struct BuiltinResolver;

impl Resolver for BuiltinResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        _base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        match name {
            "superapp" | "superapp/ui" | "panel/main.js" => Ok(name.to_string()),
            other => Err(Error::new_resolving(
                _base,
                format!("unsupported import '{other}' (only 'superapp' and 'superapp/ui' are built-in)"),
            )),
        }
    }
}

struct BuiltinLoader {
    panel_source: String,
}

impl Loader for BuiltinLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, rquickjs::module::Declared>> {
        match name {
            "superapp/ui" => Module::declare(ctx.clone(), "superapp/ui", SUPERAPP_UI_MODULE_JS),
            "superapp" => Module::declare(ctx.clone(), "superapp", SUPERAPP_HOST_MODULE_JS),
            "panel/main.js" => Module::declare(ctx.clone(), "panel/main.js", self.panel_source.as_str()),
            other => Err(Error::new_loading(format!("unknown module '{other}'"))),
        }
    }
}

/// Isolated QuickJS-NG VM hosting one mounted custom panel instance.
pub struct QuickJsPanelVm {
    // Drop `ctx` before `_rt` so QuickJS frees context values before tearing down the runtime.
    ctx: Context,
    _rt: Runtime,
    bridge: Rc<RefCell<HostBridgeState>>,
    started_at: Instant,
    deadline_ms: Arc<AtomicU64>,
    generation: u64,
}

impl QuickJsPanelVm {
    pub fn mount(
        cfg: VmHostConfig,
        code_js: &str,
        generation: u64,
    ) -> Result<(Self, VmTurnOutput), String> {
        let rt = Runtime::new().map_err(|e| format!("init QuickJS runtime: {e}"))?;
        rt.set_memory_limit(MEMORY_LIMIT_BYTES);
        rt.set_max_stack_size(STACK_LIMIT_BYTES);

        let started_at = Instant::now();
        let deadline_ms = Arc::new(AtomicU64::new(0));
        let deadline_for_cb = Arc::clone(&deadline_ms);
        let shutdown_for_cb = Arc::clone(&cfg.shutdown_flag);
        rt.set_interrupt_handler(Some(Box::new(move || {
            if shutdown_for_cb.load(Ordering::Relaxed) {
                return true;
            }
            let lim = deadline_for_cb.load(Ordering::Relaxed);
            if lim == 0 {
                return false;
            }
            let elapsed = started_at.elapsed().as_millis() as u64;
            elapsed > lim
        })));

        rt.set_loader(
            BuiltinResolver,
            BuiltinLoader {
                panel_source: code_js.to_string(),
            },
        );

        let ctx = Context::full(&rt).map_err(|e| format!("init QuickJS context: {e}"))?;
        let bridge = Rc::new(RefCell::new(HostBridgeState {
            cfg,
            dirty: false,
            async_ops: Vec::new(),
            navs: Vec::new(),
            warnings: Vec::new(),
            kv_mutated: false,
            from_user_gesture: false,
            in_render: false,
        }));

        let vm = Self {
            ctx,
            _rt: rt,
            bridge,
            started_at,
            deadline_ms,
            generation,
        };

        vm.install_host_bindings()?;
        vm.eval_panel_and_init()?;
        vm.drain_pending_jobs()?;

        let turn = vm.bridge.borrow_mut().take_turn_output();
        Ok((vm, turn))
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn set_viewport(&self, vp: CustomViewport) -> bool {
        let mut b = self.bridge.borrow_mut();
        if b.cfg.viewport == vp {
            return false;
        }
        b.cfg.viewport = vp;
        true
    }

    pub fn render_snapshot(&self) -> Result<(DecodedSnapshot, VmTurnOutput), String> {
        let pre_render_ops_len = {
            let mut b = self.bridge.borrow_mut();
            b.from_user_gesture = false;
            b.in_render = true;
            b.async_ops.len()
        };
        let raw_json_res = self.with_deadline(|ctx| {
            let rt_obj: Object = ctx
                .globals()
                .get("__superapp_rt")
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            let render_fn: Function = rt_obj
                .get("renderSnapshot")
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            let json_str: String = render_fn
                .call((rquickjs::function::This(rt_obj),))
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            Ok(json_str)
        });
        self.bridge.borrow_mut().in_render = false;
        let raw_json = match raw_json_res {
            Ok(j) => j,
            Err(err) => {
                // Roll back any uncommitted async ops (e.g. `SqlSubscribe` queued by `cx.sql.use()`
                // before `render()` threw) so Rust never holds orphaned subscriptions JS rolled back.
                let mut b = self.bridge.borrow_mut();
                b.async_ops.truncate(pre_render_ops_len);
                b.dirty = false;
                return Err(err);
            }
        };
        self.drain_pending_jobs()?;

        let (cfg, turn) = {
            let mut b = self.bridge.borrow_mut();
            (b.cfg.clone(), b.take_turn_output())
        };
        let mut decoded = decode_snapshot_json(
            cfg.panel_id,
            &cfg.slug,
            &cfg.arg,
            self.generation,
            cfg.version,
            &cfg.title,
            cfg.default_width,
            &raw_json,
        )?;
        decoded.warnings.extend(turn.warnings.clone());
        Ok((decoded, turn))
    }

    pub fn dispatch_callback(&self, cb_id: u64, payload_json: &str) -> Result<VmTurnOutput, String> {
        {
            let mut b = self.bridge.borrow_mut();
            b.from_user_gesture = true;
            b.in_render = false;
        }
        let call_res = self.with_deadline(|ctx| {
            let rt_obj: Object = ctx
                .globals()
                .get("__superapp_rt")
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            let f: Function = rt_obj
                .get("dispatchCallback")
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            let _: bool = f
                .call((rquickjs::function::This(rt_obj), cb_id, payload_json))
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            Ok(())
        });
        let drain_res = if call_res.is_ok() {
            self.drain_pending_jobs()
        } else {
            Ok(())
        };
        let mut b = self.bridge.borrow_mut();
        b.from_user_gesture = false;
        call_res?;
        drain_res?;
        Ok(b.take_turn_output())
    }

    pub fn resolve_async(
        &self,
        req_id: u64,
        ok: bool,
        result_json: &str,
    ) -> Result<VmTurnOutput, String> {
        {
            let mut b = self.bridge.borrow_mut();
            // Async continuations (after awaiting fetch/exec/actions/ai) NEVER carry user-gesture
            // privilege; only synchronous invocations inside `dispatch_callback` have gesture=true.
            b.from_user_gesture = false;
            b.in_render = false;
        }
        let call_res = self.with_deadline(|ctx| {
            let rt_obj: Object = ctx
                .globals()
                .get("__superapp_rt")
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            let f: Function = rt_obj
                .get("resolveAsync")
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            let _: Value = f
                .call((rquickjs::function::This(rt_obj), req_id, ok, result_json))
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            Ok(())
        });
        let drain_res = if call_res.is_ok() {
            self.drain_pending_jobs()
        } else {
            Ok(())
        };
        let mut b = self.bridge.borrow_mut();
        b.from_user_gesture = false;
        call_res?;
        drain_res?;
        Ok(b.take_turn_output())
    }

    pub fn fire_timer(&self, timer_id: u64) -> Result<VmTurnOutput, String> {
        {
            let mut b = self.bridge.borrow_mut();
            b.from_user_gesture = false;
            b.in_render = false;
        }
        self.with_deadline(|ctx| {
            let rt_obj: Object = ctx
                .globals()
                .get("__superapp_rt")
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            let f: Function = rt_obj
                .get("fireTimer")
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            let _: Value = f
                .call((rquickjs::function::This(rt_obj), timer_id))
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            Ok(())
        })?;
        self.drain_pending_jobs()?;
        Ok(self.bridge.borrow_mut().take_turn_output())
    }

    /// Delivers a changed reactive SQL result to a `live`/`use` handle or `watch` callback.
    /// Always runs with `from_user_gesture = false` so untrusted DB rows can never silently
    /// auto-run mutating AI actions.
    pub fn deliver_sql_update(
        &self,
        sub_id: u64,
        ok: bool,
        payload_json: &str,
        is_initial_fire: bool,
    ) -> Result<VmTurnOutput, String> {
        {
            let mut b = self.bridge.borrow_mut();
            b.from_user_gesture = false;
            b.in_render = false;
        }
        self.with_deadline(|ctx| {
            let rt_obj: Object = ctx
                .globals()
                .get("__superapp_rt")
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            let f: Function = rt_obj
                .get("deliverSqlUpdate")
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            let _: Value = f
                .call((
                    rquickjs::function::This(rt_obj),
                    sub_id,
                    ok,
                    payload_json,
                    is_initial_fire,
                ))
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            Ok(())
        })?;
        self.drain_pending_jobs()?;
        Ok(self.bridge.borrow_mut().take_turn_output())
    }

    pub fn close(&self) {
        let _ = self.with_deadline(|ctx| {
            let rt_obj: Object = ctx
                .globals()
                .get("__superapp_rt")
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            let f: Function = rt_obj
                .get("close")
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            let _: Value = f
                .call((rquickjs::function::This(rt_obj),))
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            Ok(())
        });
    }

    fn with_deadline<T>(&self, f: impl FnOnce(Ctx<'_>) -> Result<T, String>) -> Result<T, String> {
        let now_ms = (self.started_at.elapsed().as_millis() as u64).max(1);
        self.deadline_ms
            .store(now_ms.saturating_add(TURN_BUDGET_MS), Ordering::Relaxed);
        let res = self.ctx.with(f);
        self.deadline_ms.store(0, Ordering::Relaxed);
        res
    }

    fn drain_pending_jobs(&self) -> Result<(), String> {
        self.with_deadline(|ctx| match ctx.drain_jobs() {
            Ok(()) => Ok(()),
            Err(err) => {
                let msg = match err.into_value(&ctx) {
                    Ok(v) => format_js_value(&ctx, v),
                    Err(e) => e.to_string(),
                };
                Err(format!("Promise rejection: {msg}"))
            }
        })
    }

    fn install_host_bindings(&self) -> Result<(), String> {
        let bridge = Rc::clone(&self.bridge);
        self.with_deadline(|ctx| {
            let host = Object::new(ctx.clone()).map_err(|e| e.to_string())?;

            // sqlQuery(sql, paramsJson)
            let b = Rc::clone(&bridge);
            let sql_query_fn = Function::new(ctx.clone(), move |sql: String, params_json: String| {
                let br = b.borrow();
                if !br.has_cap(CustomPanelCapability::SqlRead) {
                    return err_json("capability_denied", "Panel lacks 'sql_read' capability");
                }
                let params: Vec<serde_json::Value> =
                    serde_json::from_str(&params_json).unwrap_or_default();
                if let Err(e) = br.cfg.before_sql_hook.run() {
                    return err_json("sql_error", &format!("Pre-SQL flush failed: {e}"));
                }
                match run_sql_query(&br.cfg.db_path, &sql, &params) {
                    Ok(v) => ok_json(&v),
                    Err(e) => err_json("sql_error", &e),
                }
            })
            .map_err(|e| e.to_string())?;
            host.set("sqlQuery", sql_query_fn)
                .map_err(|e| e.to_string())?;

            // sqlSchema(tablesJson)
            let b = Rc::clone(&bridge);
            let sql_schema_fn = Function::new(ctx.clone(), move |tables_json: String| {
                let br = b.borrow();
                if !br.has_cap(CustomPanelCapability::SqlRead) {
                    return err_json("capability_denied", "Panel lacks 'sql_read' capability");
                }
                let tables: Option<Vec<String>> = if tables_json.is_empty() {
                    None
                } else {
                    serde_json::from_str(&tables_json).ok()
                };
                ok_json(&serde_json::Value::String(run_sql_schema(tables.as_deref())))
            })
            .map_err(|e| e.to_string())?;
            host.set("sqlSchema", sql_schema_fn)
                .map_err(|e| e.to_string())?;

            // sqlLiveRegister(subId, sql, paramsJson, debounceMs, modeStr, fireImmediately)
            let b = Rc::clone(&bridge);
            let sql_live_reg_fn = Function::new(
                ctx.clone(),
                move |sub_id: u64,
                      sql: String,
                      params_json: String,
                      debounce_ms: u64,
                      mode_str: String,
                      fire_immediately: bool| {
                    let mut br = b.borrow_mut();
                    if !br.has_cap(CustomPanelCapability::SqlRead) {
                        return err_json("capability_denied", "Panel lacks 'sql_read' capability");
                    }
                    let params: Vec<serde_json::Value> =
                        serde_json::from_str(&params_json).unwrap_or_default();
                    if let Err(e) = br.cfg.before_sql_hook.run() {
                        return err_json("sql_error", &format!("Pre-SQL flush failed: {e}"));
                    }
                    match run_sql_query_with_deps(&br.cfg.db_path, &sql, &params) {
                        Ok((val, tables)) => {
                            let initial_hash = Some(hash_json_value(&val));
                            if !br.cfg.checking {
                                let mode = if mode_str == "watch" {
                                    ReactiveSqlMode::WatchCallback
                                } else {
                                    ReactiveSqlMode::LiveUi
                                };
                                br.async_ops.push(AsyncHostOp::SqlSubscribe {
                                    sub_id,
                                    sql,
                                    params,
                                    tables,
                                    initial_hash,
                                    initial_error: None,
                                    debounce_ms: debounce_ms.clamp(50, 10_000),
                                    mode,
                                    fire_immediately,
                                });
                            }
                            ok_json(&val)
                        }
                        Err(e) => err_json("sql_error", &e),
                    }
                },
            )
            .map_err(|e| e.to_string())?;
            host.set("sqlLiveRegister", sql_live_reg_fn)
                .map_err(|e| e.to_string())?;

            // sqlLiveUpdate(subId, sql, paramsJson)
            let b = Rc::clone(&bridge);
            let sql_live_upd_fn = Function::new(
                ctx.clone(),
                move |sub_id: u64, sql: String, params_json: String| {
                    let mut br = b.borrow_mut();
                    if !br.has_cap(CustomPanelCapability::SqlRead) {
                        return err_json("capability_denied", "Panel lacks 'sql_read' capability");
                    }
                    let params: Vec<serde_json::Value> =
                        serde_json::from_str(&params_json).unwrap_or_default();
                    if let Err(e) = br.cfg.before_sql_hook.run() {
                        return err_json("sql_error", &format!("Pre-SQL flush failed: {e}"));
                    }
                    match run_sql_query_with_deps(&br.cfg.db_path, &sql, &params) {
                        Ok((val, tables)) => {
                            let initial_hash = Some(hash_json_value(&val));
                            if !br.cfg.checking {
                                br.async_ops.push(AsyncHostOp::SqlUpdateSubscription {
                                    sub_id,
                                    sql,
                                    params,
                                    tables,
                                    initial_hash,
                                    initial_error: None,
                                });
                            }
                            ok_json(&val)
                        }
                        Err(e) => err_json("sql_error", &e),
                    }
                },
            )
            .map_err(|e| e.to_string())?;
            host.set("sqlLiveUpdate", sql_live_upd_fn)
                .map_err(|e| e.to_string())?;

            // sqlLiveRefresh(subId)
            let b = Rc::clone(&bridge);
            let sql_live_ref_fn = Function::new(ctx.clone(), move |sub_id: u64| {
                let mut br = b.borrow_mut();
                if !br.cfg.checking {
                    br.async_ops.push(AsyncHostOp::SqlRefresh { sub_id });
                }
            })
            .map_err(|e| e.to_string())?;
            host.set("sqlLiveRefresh", sql_live_ref_fn)
                .map_err(|e| e.to_string())?;

            // sqlLiveClose(subId)
            let b = Rc::clone(&bridge);
            let sql_live_close_fn = Function::new(ctx.clone(), move |sub_id: u64| {
                let mut br = b.borrow_mut();
                if !br.cfg.checking {
                    br.async_ops.push(AsyncHostOp::SqlUnsubscribe { sub_id });
                }
            })
            .map_err(|e| e.to_string())?;
            host.set("sqlLiveClose", sql_live_close_fn)
                .map_err(|e| e.to_string())?;

            // kvGet(key)
            let b = Rc::clone(&bridge);
            let kv_get_fn = Function::new(ctx.clone(), move |key: String| {
                let br = b.borrow();
                if !br.has_cap(CustomPanelCapability::Kv) {
                    return err_json("capability_denied", "Panel lacks 'kv' capability");
                }
                if let Some(ref mem_kv) = br.cfg.transient_kv {
                    let v = mem_kv
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&key)
                        .cloned();
                    return ok_json(&serde_json::json!(v));
                }
                match CustomPanelsDb::open(&br.cfg.db_path).and_then(|db| db.kv_get(&br.cfg.slug, &key)) {
                    Ok(v) => ok_json(&serde_json::json!(v)),
                    Err(e) => err_json("kv_error", &e),
                }
            })
            .map_err(|e| e.to_string())?;
            host.set("kvGet", kv_get_fn).map_err(|e| e.to_string())?;

            // kvSet(key, valueJson)
            let b = Rc::clone(&bridge);
            let kv_set_fn = Function::new(ctx.clone(), move |key: String, value_json: String| {
                let mut br = b.borrow_mut();
                if !br.has_cap(CustomPanelCapability::Kv) {
                    return err_json("capability_denied", "Panel lacks 'kv' capability");
                }
                if br.cfg.checking {
                    br.warnings.push(format!("kv.set('{key}') skipped during check"));
                    return ok_json(&serde_json::Value::Bool(true));
                }
                if let Some(ref mem_kv) = br.cfg.transient_kv {
                    if key.is_empty() || key.len() > 256 {
                        return err_json("kv_error", "kv key must be 1..=256 bytes");
                    }
                    if value_json.len() > 64 * 1024 {
                        return err_json("kv_error", "kv value exceeds 64 KiB limit");
                    }
                    let mut map = mem_kv.lock().unwrap_or_else(|e| e.into_inner());
                    let existing_len = map.get(&key).map(String::len).unwrap_or(0);
                    let total: usize = map.values().map(String::len).sum();
                    if total.saturating_sub(existing_len).saturating_add(value_json.len())
                        > 1024 * 1024
                    {
                        return err_json("kv_error", "transient kv exceeds 1 MiB session quota");
                    }
                    map.insert(key, value_json);
                    return ok_json(&serde_json::Value::Bool(true));
                }
                match CustomPanelsDb::open(&br.cfg.db_path)
                    .and_then(|db| db.kv_set(&br.cfg.slug, &key, &value_json))
                {
                    Ok(()) => {
                        br.kv_mutated = true;
                        ok_json(&serde_json::Value::Bool(true))
                    }
                    Err(e) => err_json("kv_error", &e),
                }
            })
            .map_err(|e| e.to_string())?;
            host.set("kvSet", kv_set_fn).map_err(|e| e.to_string())?;

            // kvDelete(key)
            let b = Rc::clone(&bridge);
            let kv_del_fn = Function::new(ctx.clone(), move |key: String| {
                let mut br = b.borrow_mut();
                if !br.has_cap(CustomPanelCapability::Kv) {
                    return err_json("capability_denied", "Panel lacks 'kv' capability");
                }
                if br.cfg.checking {
                    br.warnings
                        .push(format!("kv.delete('{key}') skipped during check"));
                    return ok_json(&serde_json::Value::Bool(false));
                }
                if let Some(ref mem_kv) = br.cfg.transient_kv {
                    let deleted = mem_kv
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&key)
                        .is_some();
                    return ok_json(&serde_json::Value::Bool(deleted));
                }
                match CustomPanelsDb::open(&br.cfg.db_path)
                    .and_then(|db| db.kv_delete(&br.cfg.slug, &key))
                {
                    Ok(deleted) => {
                        if deleted {
                            br.kv_mutated = true;
                        }
                        ok_json(&serde_json::Value::Bool(deleted))
                    }
                    Err(e) => err_json("kv_error", &e),
                }
            })
            .map_err(|e| e.to_string())?;
            host.set("kvDelete", kv_del_fn).map_err(|e| e.to_string())?;

            // kvKeys()
            let b = Rc::clone(&bridge);
            let kv_keys_fn = Function::new(ctx.clone(), move || {
                let br = b.borrow();
                if !br.has_cap(CustomPanelCapability::Kv) {
                    return err_json("capability_denied", "Panel lacks 'kv' capability");
                }
                if let Some(ref mem_kv) = br.cfg.transient_kv {
                    let mut keys: Vec<String> = mem_kv
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .keys()
                        .cloned()
                        .collect();
                    keys.sort();
                    return ok_json(&serde_json::json!(keys));
                }
                match CustomPanelsDb::open(&br.cfg.db_path).and_then(|db| db.kv_keys(&br.cfg.slug)) {
                    Ok(keys) => ok_json(&serde_json::json!(keys)),
                    Err(e) => err_json("kv_error", &e),
                }
            })
            .map_err(|e| e.to_string())?;
            host.set("kvKeys", kv_keys_fn).map_err(|e| e.to_string())?;

            // panelNav(kind, arg, label, placement)
            let b = Rc::clone(&bridge);
            let nav_fn = Function::new(
                ctx.clone(),
                move |kind: String, arg: String, label: String, placement: String| {
                    let mut br = b.borrow_mut();
                    if br.cfg.checking {
                        br.warnings
                            .push(format!("panel.{placement}('{kind}') skipped during check"));
                        return;
                    }
                    br.navs.push(NavDirective {
                        kind,
                        arg,
                        label,
                        placement,
                    });
                },
            )
            .map_err(|e| e.to_string())?;
            host.set("panelNav", nav_fn).map_err(|e| e.to_string())?;

            // viewport()
            let b = Rc::clone(&bridge);
            let vp_fn = Function::new(ctx.clone(), move || {
                let vp = &b.borrow().cfg.viewport;
                serde_json::json!({
                    "platform": vp.platform,
                    "posture": vp.posture,
                    "widthUnits": vp.width_units,
                    "compact": vp.compact,
                })
                .to_string()
            })
            .map_err(|e| e.to_string())?;
            host.set("viewport", vp_fn).map_err(|e| e.to_string())?;

            // checking()
            let b = Rc::clone(&bridge);
            let checking_fn = Function::new(ctx.clone(), move || b.borrow().cfg.checking)
                .map_err(|e| e.to_string())?;
            host.set("checking", checking_fn)
                .map_err(|e| e.to_string())?;

            // execAvailable()
            let b = Rc::clone(&bridge);
            let exec_avail_fn = Function::new(ctx.clone(), move || {
                let br = b.borrow();
                br.cfg.allow_exec
                    && !cfg!(target_os = "android")
                    && br.has_cap(CustomPanelCapability::Exec)
            })
            .map_err(|e| e.to_string())?;
            host.set("execAvailable", exec_avail_fn)
                .map_err(|e| e.to_string())?;

            // aiAvailable() / aiActionsAvailable()
            let b = Rc::clone(&bridge);
            let ai_avail_fn = Function::new(ctx.clone(), move || {
                let br = b.borrow();
                br.has_cap(CustomPanelCapability::Ai) || br.has_cap(CustomPanelCapability::AiActions)
            })
            .map_err(|e| e.to_string())?;
            host.set("aiAvailable", ai_avail_fn)
                .map_err(|e| e.to_string())?;

            let b = Rc::clone(&bridge);
            let ai_actions_avail_fn = Function::new(ctx.clone(), move || {
                b.borrow().has_cap(CustomPanelCapability::AiActions)
            })
            .map_err(|e| e.to_string())?;
            host.set("aiActionsAvailable", ai_actions_avail_fn)
                .map_err(|e| e.to_string())?;

            // notify()
            let b = Rc::clone(&bridge);
            let notify_fn = Function::new(ctx.clone(), move || {
                b.borrow_mut().dirty = true;
            })
            .map_err(|e| e.to_string())?;
            host.set("notify", notify_fn).map_err(|e| e.to_string())?;

            // recordWarning(msg)
            let b = Rc::clone(&bridge);
            let warn_fn = Function::new(ctx.clone(), move |msg: String| {
                b.borrow_mut().warnings.push(msg);
            })
            .map_err(|e| e.to_string())?;
            host.set("recordWarning", warn_fn)
                .map_err(|e| e.to_string())?;

            // scheduleTimer(timerId, intervalMs, repeating)
            let b = Rc::clone(&bridge);
            let sched_fn = Function::new(
                ctx.clone(),
                move |timer_id: u64, interval_ms: u64, repeating: bool| {
                    let mut br = b.borrow_mut();
                    if br.cfg.checking {
                        return;
                    }
                    br.async_ops.push(AsyncHostOp::ScheduleTimer {
                        timer_id,
                        interval_ms,
                        repeating,
                    });
                },
            )
            .map_err(|e| e.to_string())?;
            host.set("scheduleTimer", sched_fn)
                .map_err(|e| e.to_string())?;

            // cancelTimer(timerId)
            let b = Rc::clone(&bridge);
            let cancel_fn = Function::new(ctx.clone(), move |timer_id: u64| {
                let mut br = b.borrow_mut();
                if br.cfg.checking {
                    return;
                }
                br.async_ops.push(AsyncHostOp::CancelTimer { timer_id });
            })
            .map_err(|e| e.to_string())?;
            host.set("cancelTimer", cancel_fn)
                .map_err(|e| e.to_string())?;

            // queueAsync(reqId, kind, argsJson) -> Option<error_string>
            let b = Rc::clone(&bridge);
            let async_fn = Function::new(
                ctx.clone(),
                move |req_id: u64, kind: String, args_json: String| -> String {
                    let mut br = b.borrow_mut();
                    let from_user_gesture = br.from_user_gesture;
                    match kind.as_str() {
                        "fetch" => {
                            if !br.has_cap(CustomPanelCapability::Net) {
                                return "Panel lacks 'net' capability for fetch()".into();
                            }
                            if br.cfg.checking {
                                br.warnings.push("fetch() blocked during custom_panels.check (guard with `if (!checking())`)".into());
                                return "fetch() is disabled during custom_panels.check".into();
                            }
                            br.async_ops.push(AsyncHostOp::Fetch {
                                req_id,
                                args_json,
                            });
                            String::new()
                        }
                        "exec" => {
                            if !br.has_cap(CustomPanelCapability::Exec) {
                                return "Panel lacks 'exec' capability for exec()".into();
                            }
                            if !br.cfg.allow_exec || cfg!(target_os = "android") {
                                return r#"{"code":"platform_unsupported","platform":"android","message":"exec is only available on macOS desktop"}"#.into();
                            }
                            if br.cfg.checking {
                                br.warnings.push("exec() blocked during custom_panels.check (guard with `if (!checking())`)".into());
                                return "exec() is disabled during custom_panels.check".into();
                            }
                            br.async_ops.push(AsyncHostOp::Exec {
                                req_id,
                                args_json,
                            });
                            String::new()
                        }
                        "action" => {
                            if !br.has_cap(CustomPanelCapability::Actions) {
                                return "Panel lacks 'actions' capability for actions.call()".into();
                            }
                            if br.cfg.checking {
                                br.warnings.push("actions.call() blocked during custom_panels.check (guard with `if (!checking())`)".into());
                                return "actions.call() is disabled during custom_panels.check".into();
                            }
                            let parsed: serde_json::Value =
                                serde_json::from_str(&args_json).unwrap_or_default();
                            let name = parsed
                                .get("name")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let input_json = parsed
                                .get("input")
                                .cloned()
                                .unwrap_or_else(|| serde_json::json!({}))
                                .to_string();
                            br.async_ops.push(AsyncHostOp::ActionCall {
                                req_id,
                                action_name: name,
                                input_json,
                            });
                            String::new()
                        }
                        "ai_ask" => {
                            if br.in_render {
                                return serde_json::json!({
                                    "code": "invalid_phase",
                                    "message": "ai.ask() cannot be called inside render(cx); invoke from an event handler, action, init, or cx.sql.watch()"
                                })
                                .to_string();
                            }
                            if br.cfg.checking {
                                br.warnings.push("ai.ask() blocked during custom_panels.check (guard with `if (!checking())`)".into());
                                return serde_json::json!({
                                    "code": "checking_blocked",
                                    "message": "ai.ask() is disabled during custom_panels.check"
                                })
                                .to_string();
                            }
                            match parse_ai_ask_request(&args_json, &br.cfg.capabilities) {
                                Ok(request) => {
                                    br.async_ops.push(AsyncHostOp::AiAsk {
                                        req_id,
                                        request,
                                        from_user_gesture,
                                    });
                                    String::new()
                                }
                                Err((code, message)) => {
                                    serde_json::json!({ "code": code, "message": message })
                                        .to_string()
                                }
                            }
                        }
                        other => format!("unknown async host op '{other}'"),
                    }
                },
            )
            .map_err(|e| e.to_string())?;
            host.set("queueAsync", async_fn)
                .map_err(|e| e.to_string())?;

            ctx.globals()
                .set("__superapp_host", host)
                .map_err(|e| e.to_string())?;

            let _: Value = ctx
                .eval(BOOTSTRAP_RUNTIME_JS)
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            Ok(())
        })
    }

    fn eval_panel_and_init(&self) -> Result<(), String> {
        let props_json = {
            let b = self.bridge.borrow();
            serde_json::json!({
                "slug": b.cfg.slug,
                "arg": b.cfg.arg,
                "panelId": b.cfg.panel_id,
            })
            .to_string()
        };

        self.with_deadline(|ctx| {
            // Preload built-in modules while `__superapp_host` is present so they capture private
            // closure references, then remove `__superapp_host` from `globalThis` BEFORE any user
            // panel code executes (preventing direct bypass of timer/async JS wrappers).
            let preload = Module::declare(
                ctx.clone(),
                "__preload__.js",
                "import 'superapp'; import 'superapp/ui';",
            )
            .catch(&ctx)
            .map_err(|e| format_caught(&e))?;
            let (_, preload_p) = preload.eval().catch(&ctx).map_err(|e| format_caught(&e))?;
            let _: Value = preload_p.finish().catch(&ctx).map_err(|e| format_caught(&e))?;
            let _ = ctx.globals().remove("__superapp_host");

            let entry_src = format!(
                "import PanelView from 'panel/main.js';\n\
                 globalThis.__superapp_rt.mount(PanelView, {});",
                serde_json::to_string(&props_json).unwrap_or_else(|_| "\"{}\"".into())
            );
            let declared = Module::declare(ctx.clone(), "__entry__.js", entry_src)
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            let (_, promise) = declared
                .eval()
                .catch(&ctx)
                .map_err(|e| format_caught(&e))?;
            // Resolve module eval promise synchronously (no top-level await allowed).
            let _: Value = promise.finish().catch(&ctx).map_err(|e| format_caught(&e))?;
            Ok(())
        })
    }
}

fn ok_json(v: &serde_json::Value) -> String {
    serde_json::json!({ "ok": true, "value": v }).to_string()
}

fn err_json(code: &str, msg: &str) -> String {
    serde_json::json!({ "ok": false, "code": code, "error": msg }).to_string()
}

fn format_caught(err: &rquickjs::CaughtError<'_>) -> String {
    match err {
        rquickjs::CaughtError::Exception(ex) => {
            let msg = ex.message().unwrap_or_else(|| "JavaScript exception".into());
            match ex.stack() {
                Some(stack) if !stack.trim().is_empty() => format!("{msg}\n{stack}"),
                _ => msg,
            }
        }
        rquickjs::CaughtError::Value(v) => format!("JavaScript threw: {v:?}"),
        rquickjs::CaughtError::Error(e) => {
            let s = e.to_string();
            if s.contains("Interrupted") {
                "Execution interrupted (exceeded 500ms synchronous turn budget)".into()
            } else {
                s
            }
        }
    }
}

fn format_js_value(ctx: &Ctx<'_>, val: Value<'_>) -> String {
    if let Some(ex) = val.as_exception() {
        let msg = ex.message().unwrap_or_else(|| "JavaScript error".into());
        if let Some(stack) = ex.stack()
            && !stack.trim().is_empty()
        {
            return format!("{msg}\n{stack}");
        }
        return msg;
    }
    if let Some(Ok(s)) = val.into_string().map(|s| s.to_string()) {
        return s;
    }
    let _ = ctx;
    "Unhandled promise rejection".into()
}
