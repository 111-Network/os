// The size gate (spec section 2, D21): the Layer 6 views are lazy chunks and each must stay at or under 64 KB gzip. This drives
// scripts/check-budget.mjs against small throwaway dist folders, so the cap that guards /messages/net and /settings/l6 is itself guarded,
// as is the exempt map bucket (Layer 8 spec §10 (2)).
import { spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { afterEach, describe, expect, it } from "vitest";

const SCRIPT = resolve(__dirname, "..", "scripts", "check-budget.mjs");
const dirs: string[] = [];
afterEach(() => {
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
});

/** A dist with an eager entry and one lazy chunk of `lazyBytes` of incompressible data (so its gzip size is about its raw size). */
function dist(lazyBytes: number): string {
  const d = mkdtempSync(join(tmpdir(), "budget-"));
  dirs.push(d);
  mkdirSync(join(d, "assets"));
  writeFileSync(join(d, "index.html"), '<!doctype html><script type="module" src="./assets/entry.js"></script>');
  writeFileSync(join(d, "assets", "entry.js"), "export const a = 1;\n// __reactFiber$\n");
  writeFileSync(join(d, "assets", "net.js"), randomBytes(lazyBytes));
  return d;
}

const run = (d: string) => spawnSync(process.execPath, [SCRIPT, "--dist", d], { encoding: "utf8" });

describe("scripts/check-budget.mjs", () => {
  it("passes a lazy chunk under 64 KB gzip", () => {
    const r = run(dist(40_000));
    expect(r.status, r.stdout + r.stderr).toBe(0);
    expect(r.stdout).toContain("PASS");
  });

  it("fails a lazy chunk over 64 KB gzip and names it", () => {
    const r = run(dist(70_000));
    expect(r.status).toBe(1);
    expect(r.stderr).toContain("lazy chunk assets/net.js");
    expect(r.stderr).toContain("per-chunk cap");
  });
});

describe("the plain texts a page fetches", () => {
  it("stand on their own line, outside the lazy budget", () => {
    const d = dist(40_000);
    writeFileSync(join(d, "assets", "NOTICES.md"), randomBytes(50_000));
    const r = run(d);
    expect(r.status, r.stdout + r.stderr).toBe(0);
    expect(r.stdout).toMatch(/^text +50\.\d +limit 64\.0 KB/m);
    expect(r.stdout).toMatch(/^lazy +40\.\d /m);
  });

  it("fail over their own cap", () => {
    const d = dist(1_000);
    for (const n of ["a.md", "b.txt"]) writeFileSync(join(d, "assets", n), randomBytes(40_000));
    const r = run(d);
    expect(r.status).toBe(1);
    expect(r.stderr).toContain("plain texts gzip 80");
  });
});

// What the built map libraries hold (the signatures of check-budget.mjs).
const LEAFLET = 'o._leaflet_id;"leaflet-tile-loaded";';
const PMTILES = '"Wrong magic number for PMTiles archive";"PMTiles spec version 1";';
const LEAFLET_CSS = ".leaflet-pane{}.leaflet-tile-loaded{}";

/** `bytes` of incompressible data that also holds `marks`. */
const holding = (marks: string, bytes: number) => Buffer.concat([Buffer.from(marks), randomBytes(bytes)]);

/** `dist` with more files under assets/, and index.html's tags replaced when given. */
function withFiles(files: Record<string, Buffer>, head?: string): string {
  const d = dist(1_000);
  for (const [name, body] of Object.entries(files)) writeFileSync(join(d, "assets", name), body);
  if (head) writeFileSync(join(d, "index.html"), `<!doctype html>${head}`);
  return d;
}

/** The printed KB of one bucket, and the bucket a file was put in. */
const total = (out: string, bucket: string) => Number(new RegExp(`^${bucket} +([0-9.]+) +limit`, "m").exec(out)?.[1]);
const bucketOf = (out: string, file: string) => new RegExp(`^assets/${file} +(\\w+)`, "m").exec(out)?.[1];

describe("scripts/check-budget.mjs, the map bucket", () => {
  it("keeps the map libraries out of the lazy total and the per-chunk cap", () => {
    const without = run(withFiles({}));
    const r = run(withFiles({ "x.js": holding(LEAFLET, 80_000), "x.css": holding(LEAFLET_CSS, 3_000) }));
    expect(r.status, r.stdout + r.stderr).toBe(0);
    expect(bucketOf(r.stdout, "x.js")).toBe("map");
    expect(bucketOf(r.stdout, "x.css")).toBe("map");
    expect(total(r.stdout, "lazy")).toBe(total(without.stdout, "lazy"));
    expect(total(r.stdout, "eager")).toBe(total(without.stdout, "eager"));
    expect(total(r.stdout, "map")).toBeGreaterThan(83);
  });

  it("knows the PMTiles reader in a chunk of its own", () => {
    const r = run(withFiles({ "x.js": holding(PMTILES, 70_000) }));
    expect(r.status, r.stdout + r.stderr).toBe(0);
    expect(bucketOf(r.stdout, "x.js")).toBe("map");
  });

  it("fails above 90 KB across all the map files", () => {
    const r = run(withFiles({ "x.js": holding(LEAFLET, 60_000), "y.js": holding(PMTILES, 35_000) }));
    expect(r.status).toBe(1);
    expect(r.stderr).toContain("90.0 KB map bucket");
  });

  it("is not entered by a file's name, or by one of a library's strings", () => {
    const r = run(withFiles({ "map-Ab1.js": randomBytes(70_000), "leaflet.js": holding("_leaflet_id", 1_000), "map.css": Buffer.from(".leaflet-pane{}") }));
    expect(r.status).toBe(1);
    expect(r.stderr).toContain("lazy chunk assets/map-Ab1.js");
    expect(bucketOf(r.stdout, "leaflet.js")).toBe("lazy");
    expect(bucketOf(r.stdout, "map.css")).toBe("css");
    expect(total(r.stdout, "map")).toBe(0);
  });

  it("never exempts a chunk index.html modulepreloads", () => {
    const head = '<script type="module" src="./assets/entry.js"></script><link rel="modulepreload" crossorigin href="./assets/x.js">';
    const r = run(withFiles({ "x.js": holding(LEAFLET, 1_000) }, head));
    expect(bucketOf(r.stdout, "x.js")).toBe("app");
    expect(total(r.stdout, "map")).toBe(0);
  });

  it("never exempts a file index.html loads", () => {
    const head = '<script type="module" src="./assets/x.js"></script><link rel="stylesheet" crossorigin href="./assets/x.css">';
    const r = run(withFiles({ "x.js": holding(LEAFLET, 1_000), "x.css": holding(LEAFLET_CSS, 1_000) }, head));
    expect(bucketOf(r.stdout, "x.js")).toBe("app");
    expect(bucketOf(r.stdout, "x.css")).toBe("css");
    expect(total(r.stdout, "map")).toBe(0);
  });
});

// Leaflet ships no declarations. The annotation makes `pnpm typecheck` fail when its types are not a direct dependency.
describe("the map packages", () => {
  it("are pinned exactly, with Leaflet's types", () => {
    const version: (typeof import("leaflet"))["version"] = "1.9.4";
    const pkg = JSON.parse(readFileSync(resolve(__dirname, "..", "package.json"), "utf8"));
    expect(pkg.dependencies).toMatchObject({ leaflet: version, "protomaps-leaflet": "5.1.0" });
    expect(pkg.devDependencies["@types/leaflet"]).toBe("1.9.23");
  });
});
