#!/usr/bin/env node
// Size budget gate (spec section 2, amended by D21): gzip every .js and .css under dist/. Two budgets of
// 256 KB each: EAGER (what the first paint downloads: the entry module script, every modulepreload link,
// every .css) and LAZY (chunks index.html neither loads nor modulepreloads: dynamic imports such as views,
// jsQR, the notices page), plus a 64 KB cap on each lazy chunk so one on-demand dependency can never eat
// the lazy budget. Buckets printed: core = eager chunks that contain react-dom code, app = every other
// eager .js, css, lazy. Fonts are listed separately and never counted. 1 KB = 1000 bytes.
// A third, exempt bucket, map (Layer 8 spec §10 (2)): the on-demand files that hold the map libraries (Leaflet and
// protomaps-leaflet with pmtiles) share 90 KB gzip of their own, outside the lazy budget and the per-chunk cap. A file is
// put there by what it holds, never by its name, and a file index.html loads is never exempt.
// The plain texts a page fetches when it is opened (.md, .txt: the license and the third-party notices) are no script the
// browser parses: they stand on their own line, text, with a 64 KB gzip cap of their own.
import { readdirSync, readFileSync, statSync, existsSync } from "node:fs";
import { gzipSync } from "node:zlib";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const LIMIT_KB = 256;
const LAZY_CHUNK_KB = 64;
const MAP_KB = 90;
const TEXT_KB = 64;
const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const argValue = (flag) => {
  const i = args.indexOf(flag);
  return i >= 0 ? args[i + 1] : undefined;
};
const dist = resolve(argValue("--dist") ?? join(here, "..", "dist"));
const limitBytes = Number(argValue("--limit-kb") ?? LIMIT_KB) * 1000;
const lazyChunkBytes = Number(argValue("--lazy-chunk-kb") ?? LAZY_CHUNK_KB) * 1000;
const mapBytes = Number(argValue("--map-kb") ?? MAP_KB) * 1000;
const textBytes = TEXT_KB * 1000;

// Strings that only react-dom's production build contains.
const REACT_DOM_MARKERS = ["__reactFiber$", "__reactContainer$", "_reactListening"];
// Strings a map library's build keeps through minification. A file is a map file when it holds every string of one row:
// Leaflet's script, the PMTiles reader (inside protomaps-leaflet), Leaflet's stylesheet.
const MAP_SIGNATURES = {
  js: [
    ["_leaflet_id", "leaflet-tile-loaded"],
    ["Wrong magic number for PMTiles archive", "PMTiles spec version"],
  ],
  css: [[".leaflet-pane", ".leaflet-tile-loaded"]],
};

function walk(dir) {
  const out = [];
  for (const name of readdirSync(dir)) {
    const full = join(dir, name);
    if (statSync(full).isDirectory()) out.push(...walk(full));
    else out.push(full);
  }
  return out;
}

const kb = (n) => (n / 1000).toFixed(1).padStart(7);
const pad = (s, n) => (s.length >= n ? s : s + " ".repeat(n - s.length));

if (!existsSync(dist) || !statSync(dist).isDirectory()) {
  console.error(`check-budget: ${dist} does not exist. Run "pnpm build" first.`);
  process.exit(1);
}

// Eager = every script and stylesheet index.html loads or modulepreloads (basenames); the rest of the .js is lazy.
const eager = (() => {
  const index = join(dist, "index.html");
  if (!existsSync(index)) return null;
  const html = readFileSync(index, "utf8");
  const names = new Set();
  for (const m of html.matchAll(/<script[^>]*\ssrc="([^"]+)"[^>]*>/g)) names.add(m[1].split("/").pop());
  for (const m of html.matchAll(/<link[^>]*rel="modulepreload"[^>]*\shref="([^"]+)"[^>]*>/g)) names.add(m[1].split("/").pop());
  for (const m of html.matchAll(/<link[^>]*rel="stylesheet"[^>]*\shref="([^"]+)"[^>]*>/g)) names.add(m[1].split("/").pop());
  return names;
})();
if (eager === null) console.error("check-budget: no dist/index.html — every .js counts as eager.");

const files = walk(dist).sort();
const assets = [];
const fonts = [];
for (const file of files) {
  const rel = relative(dist, file);
  if (/\.(js|css)$/.test(file)) {
    const buf = readFileSync(file);
    const css = file.endsWith(".css");
    const text = buf.toString("utf8");
    const isEager = eager === null || eager.has(rel.split("/").pop());
    const isMap = !isEager && MAP_SIGNATURES[css ? "css" : "js"].some((row) => row.every((m) => text.includes(m)));
    const bucket = isMap
      ? "map"
      : css
        ? "css"
        : !isEager
          ? "lazy"
          : REACT_DOM_MARKERS.some((m) => text.includes(m))
            ? "core"
            : "app";
    assets.push({ rel, bucket, raw: buf.length, gz: gzipSync(buf, { level: 9 }).length });
  } else if (/\.(md|txt)$/i.test(file)) {
    const buf = readFileSync(file);
    assets.push({ rel, bucket: "text", raw: buf.length, gz: gzipSync(buf, { level: 9 }).length });
  } else if (/\.woff2?$/.test(file)) {
    fonts.push({ rel, raw: statSync(file).size });
  }
}

if (assets.length === 0) {
  console.error(`check-budget: no .js or .css files under ${dist}. Run "pnpm build" first.`);
  process.exit(1);
}

const preloaded = (() => {
  const index = join(dist, "index.html");
  if (!existsSync(index)) return [];
  const html = readFileSync(index, "utf8");
  return [...html.matchAll(/<link[^>]*rel="preload"[^>]*>/g)].map((m) => m[0]);
})();

const W = Math.max(24, ...assets.map((a) => a.rel.length), ...fonts.map((f) => f.rel.length));
console.log(`\nBundle budget  (dist: ${dist})\n`);
console.log(`${pad("file", W)}  ${pad("bucket", 6)}  ${"raw KB".padStart(8)}  ${"gzip KB".padStart(8)}`);
console.log(`${"-".repeat(W)}  ${"-".repeat(6)}  ${"-".repeat(8)}  ${"-".repeat(8)}`);
for (const a of assets) console.log(`${pad(a.rel, W)}  ${pad(a.bucket, 6)}  ${kb(a.raw)}  ${kb(a.gz)}`);

const buckets = { core: 0, app: 0, css: 0, lazy: 0, map: 0, text: 0 };
for (const a of assets) buckets[a.bucket] += a.gz;
const eagerTotal = buckets.core + buckets.app + buckets.css;
const total = eagerTotal + buckets.lazy + buckets.map + buckets.text;

console.log(`\n${pad("bucket", 10)}  ${"gzip KB".padStart(8)}`);
console.log(`${"-".repeat(10)}  ${"-".repeat(8)}`);
for (const name of ["core", "app", "css", "lazy"]) console.log(`${pad(name, 10)}  ${kb(buckets[name])}`);
console.log(`${pad("eager", 10)}  ${kb(eagerTotal)}   limit ${kb(limitBytes).trim()} KB  (first paint: core + app + css)`);
console.log(`${pad("lazy", 10)}  ${kb(buckets.lazy)}   limit ${kb(limitBytes).trim()} KB  (each chunk ≤ ${kb(lazyChunkBytes).trim()} KB)`);
console.log(`${pad("map", 10)}  ${kb(buckets.map)}   limit ${kb(mapBytes).trim()} KB  (exempt from the two budgets and the chunk cap)`);
console.log(`${pad("text", 10)}  ${kb(buckets.text)}   limit ${kb(textBytes).trim()} KB  (plain texts a page fetches when it is opened)`);
console.log(`${pad("TOTAL", 10)}  ${kb(total)}   (information only)`);

console.log(`\nFonts (listed only, not counted; woff2 is already compressed)\n`);
for (const f of fonts) {
  const isPreloaded = preloaded.some((l) => l.includes(f.rel.split("/").pop() ?? "\0"));
  console.log(`${pad(f.rel, W)}  ${kb(f.raw)} KB  ${isPreloaded ? "preloaded" : ""}`);
}
if (fonts.length === 0) console.log("(none found in dist)");

const fatLazy = assets.filter((a) => a.bucket === "lazy" && a.gz > lazyChunkBytes);
for (const a of fatLazy) {
  console.error(`\nFAIL: lazy chunk ${a.rel} is ${kb(a.gz).trim()} KB gzip, above the ${kb(lazyChunkBytes).trim()} KB per-chunk cap.`);
}
let failed = fatLazy.length > 0;
if (eagerTotal > limitBytes) {
  console.error(`\nFAIL: eager JS+CSS gzip ${kb(eagerTotal).trim()} KB exceeds the ${kb(limitBytes).trim()} KB first-paint budget.`);
  failed = true;
}
if (buckets.lazy > limitBytes) {
  console.error(`\nFAIL: lazy JS gzip ${kb(buckets.lazy).trim()} KB exceeds the ${kb(limitBytes).trim()} KB on-demand budget.`);
  failed = true;
}
if (buckets.map > mapBytes) {
  console.error(`\nFAIL: map files gzip ${kb(buckets.map).trim()} KB exceed the ${kb(mapBytes).trim()} KB map bucket.`);
  failed = true;
}
if (buckets.text > textBytes) {
  console.error(`\nFAIL: plain texts gzip ${kb(buckets.text).trim()} KB exceed their ${kb(textBytes).trim()} KB cap.`);
  failed = true;
}
if (failed) process.exit(1);
console.log(`\nPASS: eager ${kb(eagerTotal).trim()} KB and lazy ${kb(buckets.lazy).trim()} KB gzip are within the ${kb(limitBytes).trim()} KB budgets (lazy chunks ≤ ${kb(lazyChunkBytes).trim()} KB), map ${kb(buckets.map).trim()} KB within ${kb(mapBytes).trim()} KB, text ${kb(buckets.text).trim()} KB within ${kb(textBytes).trim()} KB.`);
