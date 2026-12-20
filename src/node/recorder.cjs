// fast-anything call recorder, preloaded with "node --require". Not meant to be used by hand.
"use strict";
const fs = require("node:fs");
const { Buffer } = require("node:buffer");

const out = process.env.FAST_ANYTHING_RECORD_OUT;
const meta = process.env.FAST_ANYTHING_RECORD_META;
const limit = Number(process.env.FAST_ANYTHING_RECORD_LIMIT || 500);
// Big inputs (a numeric loop over a long array is the best port there is) must not sink the app: the kept
// calls are held as their JSON lines, at most BUDGET characters of them (random calls are dropped past that),
// and one call's arguments or result may have at most MAX_ITEMS values.
const BUDGET = 64e6;
const MAX_ITEMS = 8e6;
const kept = []; // JSON lines
let bytes = 0; // characters in kept
let cap = limit; // how many calls to keep: the limit, less once the budget is reached
let items = 0;
const unsupported = new Set();
let mutates = false;
let calls = 0;
let skipped = 0;
let seed = 0xfa57;
const rand = (n) => {
  seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
  return seed % n;
};

const typed = (v) => ArrayBuffer.isView(v) && !(v instanceof DataView);
const raw = (v) => Buffer.from(v.buffer, v.byteOffset, v.byteLength);

function enc(v) {
  if (v === null || typeof v === "string" || typeof v === "boolean") return v;
  if (typeof v === "number") return Number.isFinite(v) ? (Object.is(v, -0) ? { $float: "-0" } : v) : { $float: String(v) };
  if (v === undefined) return { $undefined: 0 };
  if (typeof v === "bigint") return { $bigint: v.toString() };
  if (Array.isArray(v)) {
    count(v.length);
    return v.map(enc);
  }
  if (typed(v)) {
    count(v.length);
    // NaN, Infinity and -0 are tagged like plain numbers: JSON would turn them into null and 0
    const element = (x) => (typeof x === "bigint" ? x.toString() : Number.isFinite(x) && !Object.is(x, -0) ? x : enc(x));
    return { $typed: [v.constructor.name, Array.from(v, element)] };
  }
  if (v instanceof Map) {
    count(v.size);
    return { $map: [...v].map(([k, x]) => [enc(k), enc(x)]) };
  }
  if (v instanceof Set) {
    count(v.size);
    return { $set: [...v].map(enc) };
  }
  if (typeof v === "object") {
    const proto = Object.getPrototypeOf(v);
    if (proto === Object.prototype || proto === null) {
      const entries = Object.entries(v);
      count(entries.length);
      return { $object: entries.map(([k, x]) => [k, enc(x)]) };
    }
  }
  throw new Error(typeof v === "object" ? (v.constructor?.name ?? "object") : typeof v);
}

/** Counts n more values in the call being encoded, before they are copied. */
function count(n) {
  if ((items += n) > MAX_ITEMS) throw new Error(`more than ${MAX_ITEMS / 1e6} million values in one call (too big to record)`);
}

/** Drops random calls other than the one at `keep` until the rest fit in the budget. */
function shed(keep) {
  while (bytes > BUDGET && kept.length > 1) {
    let j = rand(kept.length);
    if (j === keep) j = (j + 1) % kept.length;
    const last = kept.length - 1;
    bytes -= kept[j].length;
    kept[j] = kept[last];
    kept.pop();
    if (keep === last) keep = j;
  }
}

function store(slot, c) {
  let line;
  try {
    line = JSON.stringify(c);
    if (line.length > BUDGET) throw new Error(`a call with over ${BUDGET / 1e6} MB of data (too big to record)`);
  } catch (e) {
    skipped++;
    unsupported.add(e.message);
    return;
  }
  slot = Math.min(slot, kept.length); // calls inside this one may have dropped some
  bytes += line.length - (kept[slot]?.length ?? 0);
  kept[slot] = line;
  if (bytes > BUDGET) {
    shed(slot);
    cap = Math.min(cap, kept.length);
  }
}

globalThis.__fastAnythingWrap = (fn) =>
  function (...args) {
    calls++;
    const slot = kept.length < cap ? kept.length : rand(calls);
    let c = null;
    let copies = null; // typed-array arguments as they were, to see if the call changed them
    if (slot < cap) {
      try {
        items = 0;
        const encoded = args.map(enc);
        copies = args.map((a) => (typed(a) ? Buffer.from(raw(a)) : null));
        c = { args: encoded };
      } catch (e) {
        skipped++;
        unsupported.add(e.message);
      }
    }
    let result;
    try {
      result = fn.apply(this, args);
    } catch (e) {
      if (c) {
        c.raises = (e && e.name) || "Error";
        store(slot, c);
      }
      throw e;
    }
    if (c) {
      try {
        items = 0;
        if (args.some((a, i) => (copies[i] ? !raw(a).equals(copies[i]) : JSON.stringify(enc(a)) !== JSON.stringify(c.args[i])))) mutates = true;
      } catch {}
      try {
        items = 0;
        c.result = enc(result);
        store(slot, c);
      } catch (e) {
        skipped++;
        unsupported.add(e.message);
      }
    }
    return result;
  };

// Each worker thread loads this too (workers inherit --require): it writes its calls next to the main
// thread's files, and the main thread adds them in when the app exits.
const { isMainThread, threadId } = require("node:worker_threads");
const workerFile = (file, id) => `${file}.t${id}`;

/** The kept calls, a line each, then the summary (so a summary means the calls are all there). A failure here
 *  must not change how the app ends: it goes in the summary instead. */
function write(outFile, metaFile) {
  let written = 0;
  try {
    const fd = fs.openSync(outFile, "w");
    try {
      for (const line of kept) {
        fs.writeFileSync(fd, line + "\n");
        written++;
      }
    } finally {
      fs.closeSync(fd);
    }
  } catch (e) {
    unsupported.add("writing the recording failed: " + e.message);
  }
  fs.writeFileSync(metaFile, JSON.stringify({ calls, kept: written, skipped, unsupported: [...unsupported], mutates }));
}

function workerIds() {
  const dir = require("node:path").dirname(out);
  const prefix = require("node:path").basename(workerFile(out, ""));
  return fs.readdirSync(dir).filter((n) => n.startsWith(prefix)).map((n) => n.slice(prefix.length));
}

if (isMainThread) {
  for (const id of workerIds()) for (const f of [workerFile(out, id), workerFile(meta, id)]) fs.rmSync(f, { force: true });
}

process.on("exit", () => {
  if (!isMainThread) return write(workerFile(out, threadId), workerFile(meta, threadId));
  for (const id of workerIds()) {
    try {
      const m = JSON.parse(fs.readFileSync(workerFile(meta, id), "utf8"));
      const lines = fs.readFileSync(workerFile(out, id), "utf8").split("\n").filter(Boolean).slice(0, m.kept);
      calls += m.calls;
      skipped += m.skipped;
      for (const u of m.unsupported) unsupported.add(u);
      mutates = mutates || m.mutates;
      for (const line of lines) {
        kept.push(line);
        bytes += line.length;
      }
      shed(-1);
    } catch {} // a worker that was stopped before it finished writing
    for (const f of [workerFile(out, id), workerFile(meta, id)]) fs.rmSync(f, { force: true });
  }
  if (kept.length > limit) {
    // keep a sample of `limit` calls across all threads
    for (let i = 0; i < limit; i++) {
      const j = i + rand(kept.length - i);
      [kept[i], kept[j]] = [kept[j], kept[i]];
    }
    kept.length = limit;
    bytes = kept.reduce((total, line) => total + line.length, 0);
  }
  write(out, meta);
});
