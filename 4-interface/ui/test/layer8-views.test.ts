// The Storage page (os/8-storage/README.md §4, §13.7, §15.4; task U1): the sections from the mock, Delete and "Start an empty store" off
// the node itself, "Import an export" beside a damaged store, the chat view's notice, the Transit suggestion, `keep.effective`, the consent
// round trips and the `l8` chunk. Task U3: Datasets and Credits (§5.4, §7.4-§7.9, §9.7, §12.4, §16.2).
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { gzipSync } from "node:zlib";
import { createElement as h, isValidElement, useState, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createMockAdapter, type MockAdapter } from "../src/lib/api/mock";
import { createStorageMock, MOCK_HOME_HUB, type CatalogueEntry, type StorageRoutes } from "../src/lib/api/mock/storage";
import type { StorageAdapter } from "../src/lib/api/storage";
import { getStorage } from "../src/lib/api";
import { apiStore } from "../src/lib/api/store";
import type { ConsentRequired, DatasetsListing, Job, NearbySource, StorageStatus, TileSet } from "../src/lib/api/types";
import { routeFragment } from "../src/app/location";
import NearbyView, { RadarAndMap, readTileSets } from "../src/views/nearby";
import AgentView from "../src/views/agent";
import { historyNotice } from "../src/views/agent/banners";
import { chatSession as session } from "../src/views/agent/instance";
import { runConsent } from "../src/views/messages/net/consent";
import { HubBoundary, StorageSettings } from "../src/views/settings/l8";
import { copying, copyRequest, EMPTY_COPY, publishQuestion, publishRequest, PublishingSection, PublishingView } from "../src/views/settings/l8-hub/publishing";
import { parseStreams, ServingSection, serving, switchPatch } from "../src/views/settings/l8-hub/serving";
import { Credits, ODBL_NOTICE } from "../src/views/settings/l8/credits";
import { accepting, DatasetsView, editing, fetching, refreshDue, refreshQuestion, removeReplaced, replaces, viewOpened, type Refresh } from "../src/views/settings/l8/datasets";
import { DiskSection } from "../src/views/settings/l8/disk";
import { ExportSection } from "../src/views/settings/l8/export";
import { capPlan, parseMb, runStorageWrite, type CallState, type WriteDeps } from "../src/views/settings/l8/model";
import { CapForm, SpaceSection } from "../src/views/settings/l8/space";
import { watchStorage } from "../src/views/settings/l8/watch";
import { flush, FakeClock } from "./helpers/fakes";

// How often the `l8-hub` chunk's entry was asked for: nothing here imports it, only the page's own `lazy()` does.
const hubChunk = vi.hoisted(() => ({ asked: 0 }));
vi.mock("../src/views/settings/l8-hub", async (original) => {
  hubChunk.asked++;
  return await original();
});

// How often the `map` chunk's entry was asked for.
const mapChunk = vi.hoisted(() => ({ asked: 0 }));
vi.mock("../src/views/nearby/map", async (original) => {
  mapChunk.asked++;
  return await original();
});

// A small hook runtime, off by default: server rendering runs no effect, so a test that turns it on holds the state and runs them itself.
const hooks = vi.hoisted(() => ({ on: false, i: 0, slots: [] as unknown[], effects: [] as (() => unknown)[] }));
vi.mock("react", async (original) => {
  const react = await original<typeof import("react")>();
  return {
    ...react,
    useState: (init?: unknown) => {
      if (!hooks.on) return react.useState(init);
      const i = hooks.i++;
      if (!(i in hooks.slots)) hooks.slots[i] = typeof init === "function" ? (init as () => unknown)() : init;
      return [hooks.slots[i], (v: unknown) => (hooks.slots[i] = typeof v === "function" ? (v as (old: unknown) => unknown)(hooks.slots[i]) : v)];
    },
    // A ref that starts null stands in for the element Leaflet is given.
    useRef: (init?: unknown) => (hooks.on ? (hooks.slots[hooks.i++] ??= { current: init ?? {} }) : react.useRef(init)),
    useEffect: (effect: () => unknown, deps?: unknown[]) => (hooks.on ? void hooks.effects.push(effect) : react.useEffect(effect as () => void, deps)),
  };
});

// The map libraries need a real document: stand-ins that record what the Map tab asks of them.
const leaf = vi.hoisted(() => ({
  header: (async () => ({})) as () => Promise<unknown>,
  /** Set to hand openMap the real pmtiles archive. */
  real: null as null | (new (url: string, cancel: boolean) => { p: object }),
  urls: [] as string[],
  layers: [] as object[],
  options: {} as object,
  zooms: [] as number[],
  rectangles: 0,
  removed: 0,
}));
vi.mock("leaflet", () => {
  const chain = { addTo: () => chain, clearLayers: () => {} };
  return {
    map: (_host: unknown, options: object) => {
      leaf.options = options;
      return { setMaxZoom: (z: number) => (leaf.zooms[1] = z), setMinZoom: (z: number) => (leaf.zooms[0] = z), fitBounds: () => {}, remove: () => leaf.removed++ };
    },
    layerGroup: () => chain,
    rectangle: () => (leaf.rectangles++, chain),
  };
});
vi.mock("protomaps-leaflet", () => ({
  PmtilesSource: class {
    p: object;
    constructor(url: string, cancel: boolean) {
      leaf.urls.push(url);
      this.p = leaf.real ? new leaf.real(url, cancel).p : { getHeader: () => leaf.header(), getZxy: async () => undefined, cache: {}, source: { getBytes: async () => ({}) } };
    }
  },
  leafletLayer: (options: object) => ({ addTo: () => leaf.layers.push(options) }),
}));

const made: MockAdapter[] = [];
afterEach(() => {
  apiStore.detach();
  apiStore.reset();
  for (const a of made.splice(0)) a.mock.dispose();
});

const mock = (): StorageRoutes => createStorageMock({ publish: () => 0, loopback: () => true });

/** Server markup as text: React's comment separators out, the few entities it writes back to characters. */
const html = (el: ReactElement): string =>
  renderToStaticMarkup(el)
    .replace(/<!-- -->/g, "")
    .replace(/&#x27;/g, "'")
    .replace(/&quot;/g, '"')
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&amp;/g, "&");
const space = (s: StorageStatus, loopback = true, hub = false): string => html(h(SpaceSection, { storage: s, loopback, hub }));
const button = (page: string, label: string): string => {
  const all = [...page.matchAll(/<button\b[^>]*>(?:(?!<\/button>).)*<\/button>/g)].map((m) => m[0]).filter((b) => b.replace(/<[^>]*>/g, "").startsWith(label));
  expect(all, label).toHaveLength(1);
  return all[0]!;
};
const isDisabled = (b: string): boolean => /\sdisabled=""/.test(b);

type Props = Record<string, unknown> & { children?: ReactNode };
/** Every element of an unrendered tree, so a handler can be called without a DOM. */
const elements = (node: ReactNode): ReactElement<Props>[] =>
  Array.isArray(node) ? node.flatMap(elements) : isValidElement<Props>(node) ? [node, ...elements(node.props.children)] : [];

function damaged(): StorageRoutes {
  const m = mock();
  m.control.damageStore("node_state", "state.db.damaged-1", 4096);
  return m;
}

describe("the sections, from the mock (§15.4)", () => {
  it("disk: the gauge, the reserve and §4.7's copy; low disk and a second gauge only when the node says so", () => {
    const m = mock();
    const s = m.status();
    const page = html(h(DiskSection, { disk: s.disk }));
    expect(page).toMatch(/Node disk: [\d.]+ GB free of [\d.]+ GB/);
    expect(page).toContain('role="meter"');
    expect(page).toContain("Reserve:");
    expect(page).toContain("Nothing here is deleted because of its age. When the space set aside is used up, copies that can be fetched again go first, oldest first; your own messages, contacts and anything waiting to be sent stay.");
    expect(page).not.toContain("Disk is low");
    expect(page).not.toContain("Dataset disk");
    const two = html(h(DiskSection, { disk: { ...s.disk, disk_low: true, origin: { free: 5e9, total: 1e12, floor: 1e10, disk_low: false } } }));
    expect(two).toContain("Disk is low");
    expect(two).toContain("Dataset disk: 5.0 GB free of 1000.0 GB");
  });

  it("space: the figure with its default and rule, the class table, the on-request walks, the statement on encryption", () => {
    const s = mock().status();
    s.classes.find((c) => c.id === "agent")!.beside = { spool: { bytes: 2000, at_least: false }, work: { bytes: 3_000_000, at_least: true }, legacy_v0: { bytes: 0, at_least: false } };
    s.classes.find((c) => c.id === "heal")!.full = true;
    s.node_state.file_bytes = 4_200_000;
    s.keep.rule = "linux";
    const page = space(s);
    expect(page).toMatch(/2\.1 GB set aside\. Default 2\.1 GB; rule: the smaller of 2 GiB and 15 % of free space\./);
    for (const label of ["Messages and mail", "Agent state", "Repair records", "Logs", "Datasets", "Updates", "Components cache", "Bridge accounts", "Knowledge base"]) expect(page).toContain(label);
    expect(page).toContain(">full<");
    expect(page).toContain("not budgeted");
    expect(page).toContain("Agent and repair store file: 4.2 MB");
    expect(page).toContain("agent/work/ (measured on request): at least 3.0 MB");
    expect(page).toContain("agent/legacy-v0/ (measured on request): 0 B");
    expect(page).toContain("stolen disk");
  });

  it("export: §13.2's command lines, stop first", () => {
    const page = html(h(ExportSection));
    for (const c of ["sudo systemctl stop 111node", "111 store export --out <file>", "111 store import --from <file>"]) expect(page).toContain(c);
  });

  it("G14 (2): the scaled Transit figure is shown as a suggestion (a quarter of the messages share)", () => {
    const s = mock().status();
    s.classes.find((c) => c.id === "fabric")!.cap = 2_000_000_000;
    expect(space(s)).toContain("Suggested Transit quota: 500.0 MB");
  });

  it("G14 (7): `keep.effective` shows when it differs from `keep.bytes` and not when equal", () => {
    const s = mock().status();
    s.keep.effective = s.keep.bytes;
    expect(space(s)).not.toContain("In force:");
    s.keep.effective = s.keep.bytes + 100_000_000;
    expect(space(s)).toContain("In force: 2.2 GB");
  });

  it("the hub's 25 % figure is a suggestion only on a hub whose figure was not computed as one", () => {
    const s = mock().status();
    s.keep.rule = "linux";
    s.disk.total = 100e9;
    s.disk.free = 80e9;
    expect(space(s, true, false)).not.toContain("As a hub");
    expect(space(s, true, true)).toContain("As a hub, ");
  });

  it("an export offer per unanswered or full class with §4.5's sentence; a store being checked; unreadable files", () => {
    const m = mock();
    m.control.setExportOfferNeeded("agent", true, true);
    m.control.setIntegrity("fabric", "checking");
    m.control.setUnreadableAgentFiles(2);
    const page = space(m.status());
    expect(page).toContain("Your oldest conversations will be removed to make room. You can export them first with `111 store export` (Settings → Storage → Export shows how), or let them go.");
    expect(page).not.toContain("Your oldest messages will");
    expect(page).toContain("Checking messages after an unclean shutdown.");
    expect(page).toContain("Unreadable agent files: 2.");
    expect(space(mock().status())).not.toContain("Unreadable agent files");
  });

  it("the page reads the store's slice, and says so while the node reported none", async () => {
    expect(html(h(StorageSettings))).toContain("Storage is not reported yet");
    const a = createMockAdapter({ scenario: "healthy", clock: new FakeClock(Date.parse("2026-11-11T09:00:00Z")), tokenDelayMs: 0 });
    made.push(a);
    apiStore.attach(a);
    apiStore.attachStorage(async () => a.mock.storage);
    await flush(30);
    await apiStore.refreshStorage();
    const page = html(h(StorageSettings));
    expect(page).toContain("space set aside");
    expect(page).toContain("Export");
  });
});

describe("off the node itself (§15.1 'Who writes them')", () => {
  it("Delete and Start an empty store are disabled, the caps read-only; on the node they are not", () => {
    const s = damaged().status();
    const paired = space(s, false);
    expect(isDisabled(button(paired, "Delete"))).toBe(true);
    expect(isDisabled(button(paired, "Start an empty store (the damaged file is kept)"))).toBe(true);
    expect(paired).toContain("available on the node itself");
    expect(paired).not.toContain("<input");
    const local = space(s, true);
    expect(isDisabled(button(local, "Delete"))).toBe(false);
    expect(isDisabled(button(local, "Start an empty store (the damaged file is kept)"))).toBe(false);
    expect(local).toContain("<input");
  });

  it("'Import an export' sits beside a damaged store with the stop step and the command; a replaced file has neither", () => {
    const page = space(damaged().status());
    expect(page).toContain("Import an export");
    expect(page).toContain("sudo systemctl stop 111node");
    expect(page).toContain("111 store import --from <file>");
    const s = mock().status();
    s.notices.push({ kind: "set_aside_store", file: "store.db.replaced-1", bytes: 10 });
    const replaced = space(s);
    expect(replaced).toContain("replaced by an import");
    expect(replaced).not.toContain("Import an export");
    expect(replaced).not.toContain("Start an empty store");
  });
});

describe("writes go through the adapter and the consent dialog", () => {
  const adapter = (m: StorageRoutes): StorageAdapter =>
    ({ startEmpty: async (...a: Parameters<StorageAdapter["startEmpty"]>) => m.startEmpty(...a), acceptUpdateWithoutCopy: async (...a: Parameters<StorageAdapter["acceptUpdateWithoutCopy"]>) => m.acceptUpdateWithoutCopy(...a) }) as StorageAdapter;
  const deps = (m: StorageRoutes, confirm: boolean, asked: ConsentRequired[], states: CallState[]): WriteDeps => ({
    attempt: (call) =>
      runConsent(call, async (c) => {
        asked.push(c);
        return confirm;
      }),
    storage: async () => adapter(m),
    set: (s) => states.push(s),
    refresh: () => undefined,
    unauthenticated: () => false,
    errorText: (e) => (e as Error).message,
  });

  it("Start an empty store asks with the node's text; cancel changes nothing, confirm empties", async () => {
    const m = damaged();
    const asked: ConsentRequired[] = [];
    const states: CallState[] = [];
    const run = (confirm: boolean) => runStorageWrite(deps(m, confirm, asked, states), (s, hash) => s.startEmpty("node_state", hash), "Done.");
    expect(await run(false)).toBe(false);
    expect(asked[0]!.action).toBe("store_start_empty");
    expect(states[states.length - 1]).toEqual({ pending: false, error: null, note: null });
    expect(await run(true)).toBe(true);
    expect(states[states.length - 1]!.note).toBe("Done.");
    expect(await run(true)).toBe(false); // the store is no longer closed: the node refuses, its words are shown
    expect(states[states.length - 1]!.error).toBeTruthy();
  });

  it("an update refused for space offers 'Update without a rollback copy', recorded only after the text", async () => {
    const m = mock();
    m.control.refuseUpdateForSpace("1.4.0", "fabric", 2_000_000_000);
    const page = space(m.status(), false);
    expect(page).toContain("Release 1.4.0 was refused");
    expect(isDisabled(button(page, "Update without a rollback copy"))).toBe(false); // a paired session may (§15.1)
    const asked: ConsentRequired[] = [];
    expect(await runStorageWrite(deps(m, true, asked, []), (s, hash) => s.acceptUpdateWithoutCopy("1.4.0", "fabric", hash), "ok")).toBe(true);
    expect(asked.map((c) => c.action)).toEqual(["update_without_copy"]);
  });

  it("a cap is typed in whole megabytes", () => {
    expect(parseMb(" 200 ")).toBe(200_000_000);
    for (const bad of ["", "0", "-1", "1.5", "2e3", "1000000000000"]) expect(parseMb(bad), bad).toBeNull();
  });
});

describe("the chat view's notice (§2.2 rule 8, G13 (16))", () => {
  const status = (mutate: (m: StorageRoutes) => void): StorageStatus => {
    const m = mock();
    mutate(m);
    return m.status();
  };
  it("names the reason while the store is unavailable, the full class while `agent` is full, and nothing otherwise", () => {
    expect(historyNotice(null)).toBeNull();
    expect(historyNotice(status(() => undefined))).toBeNull();
    expect(historyNotice(status((m) => m.control.setNodeState("unavailable", "written by a newer 111.")))).toBe("History is not being saved: written by a newer 111.");
    const bare = status(() => undefined);
    bare.node_state = { state: "unavailable", reason: null, file_bytes: null };
    expect(historyNotice(bare)).toBe("History is not being saved: the agent's store is not available.");
    expect(historyNotice(status((m) => m.control.setExportOfferNeeded("agent", true, true)))).toMatch(/^History is not being saved: the space set aside for the agent is full\./);
    expect(historyNotice(status((m) => m.control.setExportOfferNeeded("heal", true, true)))).toBeNull();
  });

  it("is in the view while the agent is ready, and still there while a message is queued", async () => {
    const a = createMockAdapter({ scenario: "healthy", clock: new FakeClock(Date.parse("2026-11-11T09:00:00Z")), tokenDelayMs: 0 });
    made.push(a);
    apiStore.attach(a);
    apiStore.attachStorage(async () => a.mock.storage);
    await flush(30);
    a.mock.storageControl.setNodeState("unavailable", "damaged");
    await apiStore.refreshStorage();
    expect(html(h(AgentView, null))).toContain("History is not being saved: damaged.");
    session.setServing(false, "The agent is not ready.");
    expect(session.send("kept waiting")).toBe("queued");
    const queued = html(h(AgentView, null));
    expect(queued).toContain("kept waiting");
    expect(queued).toContain("History is not being saved: damaged.");
  });
});

describe("a cap below the one in force (§4.2 item 3)", () => {
  const form = (draft: string): string => html(h(CapForm, { label: "Set aside, in total", value: 2_147_000_000, draft, busy: false, onDraft: () => undefined, onSave: () => undefined }));

  it("shows the unit and the parsed figure, and Save is a two-step there; a higher figure saves at once", () => {
    expect(form("")).toMatch(/>MB</);
    expect(form("4")).toContain("MB = 4.0 MB");
    expect(button(form("4"), "Save")).toContain('type="button"');
    expect(button(form("3000"), "Save")).toContain('type="submit"');
    expect(capPlan("4", 2_147_000_000).confirm).toContain("from 2.1 GB to 4.0 MB");
    expect(capPlan("3000", 2_147_000_000).confirm).toBeNull();
  });
});

describe("an answered offer on a class still full (§4.5)", () => {
  const answered = (): StorageStatus => {
    const s = mock().status();
    const agent = s.classes.find((c) => c.id === "agent")!;
    agent.full = true;
    agent.export_offer_needed = false;
    return s;
  };

  it("has no offer button on the page, and the chat notice asks for nothing", () => {
    const page = space(answered());
    expect(page).not.toContain("I have read this");
    expect(page).toContain("Agent state: the export offer is answered; room is made at the node's next pass.");
    expect(historyNotice(answered())).toBe("History is not being saved: the space set aside for the agent is full. Room is made at the node's next pass.");
  });
});

describe("when `GET /storage` is read (§16.6 (8))", () => {
  const attach = async (fail: { on: boolean }, reads: { n: number }) => {
    const a = createMockAdapter({ scenario: "healthy", clock: new FakeClock(Date.parse("2026-11-11T09:00:00Z")), tokenDelayMs: 0 });
    made.push(a);
    apiStore.attach(a);
    apiStore.attachStorage(async () => ({
      ...a.mock.storage,
      status: async () => {
        reads.n += 1;
        if (fail.on) throw new Error("503");
        return a.mock.storage.status();
      },
    }));
    await flush(30);
  };

  it("a remount of the notice reads nothing once loaded; the page always reads", async () => {
    const reads = { n: 0 };
    await attach({ on: false }, reads);
    watchStorage(apiStore, false)();
    await flush(30);
    watchStorage(apiStore, false)();
    await flush(30);
    expect(reads.n).toBe(1);
    watchStorage(apiStore, true)();
    await flush(30);
    expect(reads.n).toBe(2);
  });

  it("a first read that failed is repeated when the stream comes back, and not once loaded", async () => {
    const fail = { on: true };
    const reads = { n: 0 };
    await attach(fail, reads);
    const stop = watchStorage(apiStore, true);
    await flush(30);
    expect(apiStore.getState().storage).toBeNull();
    fail.on = false;
    apiStore.setConnection("closed");
    apiStore.setConnection("open");
    await flush(30);
    expect(apiStore.getState().storage).not.toBeNull();
    const after = reads.n;
    apiStore.setConnection("closed");
    apiStore.setConnection("open");
    await flush(30);
    expect(reads.n).toBe(after);
    stop();
  });

  it("the two views mount it, and the empty page can ask again", () => {
    const src = (p: string) => readFileSync(join(__dirname, "..", "src", p), "utf8");
    expect(src("views/agent/banners.tsx")).toContain("watchStorage(apiStore, false)");
    expect(src("views/settings/l8/index.tsx")).toContain("watchStorage(apiStore, true)");
    expect(button(html(h(StorageSettings)), "Try again")).toBeTruthy();
  });
});

describe("the page is its own lazy chunk `l8`", () => {
  // The build and its budgets are `pnpm check`'s; here only what keeps the page out of the other chunks.
  it("is loaded by a dynamic import and nothing imports it statically", () => {
    const root = join(__dirname, "..", "src");
    expect(readFileSync(join(root, "views", "settings", "index.tsx"), "utf8")).toContain('lazy(() => import("./l8"))');
    const statics = readdirSync(root, { recursive: true, encoding: "utf8" })
      .filter((f) => /\.tsx?$/.test(f) && !f.startsWith("views/settings/l8/") && !f.startsWith("views/settings/l8-hub/")) // `l8-hub` is reached through `l8` only
      .filter((f) => /^import (?!type )[^;]*?["'][^"']*(settings\/|\.\/)l8(\/(index|disk|space|export))?["'];/m.test(readFileSync(join(root, f), "utf8")));
    expect(statics).toEqual([]);
    expect(readFileSync(join(root, "views", "settings", "l8", "index.tsx"), "utf8")).toContain('lazy(() => import("../l8-hub"))');
    const hubStatics = readdirSync(root, { recursive: true, encoding: "utf8" })
      .filter((f) => /\.tsx?$/.test(f) && !f.startsWith("views/settings/l8-hub/"))
      .filter((f) => /^import (?!type )[^;]*?["'][^"']*\/l8-hub(\/[a-z]+)?["'];/m.test(readFileSync(join(root, f), "utf8")));
    expect(hubStatics).toEqual([]);
  });
});

describe("Datasets and Credits (§15.4, task U3)", () => {
  const view = (listing: DatasetsListing | null, loopback = true, m = mock()): string =>
    renderToStaticMarkup(h(DatasetsView, { listing, settings: m.status().settings, loopback, busy: false, onCheck: () => undefined, onFollow: () => undefined }));
  const wiki = (m: StorageRoutes) => m.datasets().publishers[0]!.entries.find((e) => e.id === "wikipedia-en-simple")!;
  const signed = (m: StorageRoutes, over: Partial<CatalogueEntry>): CatalogueEntry => {
    const { state: _s, location: _l, non_commercial: _n, ...e } = wiki(m);
    return { ...e, ...over };
  };
  const writes = (m: StorageRoutes, asked: ConsentRequired[]): WriteDeps => ({
    attempt: (call) =>
      runConsent(call, async (c) => {
        asked.push(c);
        return true;
      }),
    storage: async () =>
      ({
        checkDatasets: async () => m.checkDatasets(),
        fetchDataset: async (...a: Parameters<StorageAdapter["fetchDataset"]>) => m.fetchDataset(...a),
        resumeDatasetJob: async (...a: Parameters<StorageAdapter["resumeDatasetJob"]>) => m.resumeDatasetJob(...a),
      }) as StorageAdapter,
    set: () => undefined,
    refresh: () => undefined,
    unauthenticated: () => false,
    errorText: (e) => (e as Error).message,
  });

  it("sections: the catalogue with its seq and source, each entry's chips and buttons, the copy", () => {
    const page = view(mock().datasets());
    expect(page).toContain("your home hub");
    expect(page).toMatch(/Newest catalogue seen: seq 3 from /);
    expect(page).toContain("Simple English Wikipedia");
    expect(page).toContain(">encyclopedia</span>");
    expect(page).toContain("non-commercial");
    expect(button(page, "Remove")).toBeTruthy();
    expect([...page.matchAll(/>Get</g)]).toHaveLength(2);
    expect(page).toContain("FAT32 caps a file at 4 GiB");
    expect(page).toContain("uninstalling Termux removes the datasets");
    expect(page).toContain("Publisher NodeId to follow");
    expect(view(mock().datasets(), false)).not.toContain("<input");
  });

  it("skipped entries are counted, and with no catalogue the empty state offers Check now", () => {
    const m = mock();
    m.control.addCatalogue(MOCK_HOME_HUB, [], { skipped: 2 });
    expect(view(m.datasets())).toContain("2 entries need a newer 111");
    for (const listing of [null, { schema: 1, publishers: [], holdings: [], jobs: [] }]) {
      const page = view(listing);
      expect(page).toContain("No catalogue yet");
      expect(button(page, "Check now")).toBeTruthy();
    }
  });

  it("opening the view asks the sources once, however often the effect runs; Check now asks again", async () => {
    const m = mock();
    let posts = 0;
    const real = m.checkDatasets.bind(m);
    m.checkDatasets = () => {
      posts += 1;
      real();
    };
    const check = () => void runStorageWrite(writes(m, []), (s) => s.checkDatasets(), "");
    const sent = { current: false };
    viewOpened(sent, check);
    viewOpened(sent, check);
    await flush(30);
    expect(posts).toBe(1);
    check();
    await flush(30);
    expect(posts).toBe(2);
    const src = readFileSync(join(__dirname, "..", "src", "views", "settings", "l8", "datasets.tsx"), "utf8");
    expect([...src.matchAll(/viewOpened\(sent, \(\) =>/g)]).toHaveLength(1);
    expect([...src.matchAll(/checkDatasets\(\)/g)]).toHaveLength(1);
    expect(src).toContain("onCheck={check}");
  });

  it("publisher strings are text: no element, no link, no Markdown, no override character, bounded", () => {
    const m = mock();
    const evil = '<img src=x onerror=alert(1)> **bold** [x](http://evil.example)\u202e';
    m.control.addCatalogue(MOCK_HOME_HUB, [signed(m, { name: evil, attribution: evil + "a".repeat(3000), licence: evil, source_url: "javascript:alert(1)" })], { source: evil });
    const listing = m.datasets();
    for (const page of [view(listing), renderToStaticMarkup(h(Credits, { listing }))]) {
      expect(page).toContain("&lt;img src=x onerror=alert(1)&gt; **bold** [x](http://evil.example)");
      expect(page).not.toMatch(/<(img|a|strong)[\s>]/);
      expect(page).not.toContain("\u202e");
      expect(page).not.toContain("a".repeat(1100));
    }
  });

  it("Refresh: offered on the newer version only, asks with the bytes it frees, and removes the old once the new is held", async () => {
    const m = mock();
    const old = wiki(m);
    m.control.addCatalogue(MOCK_HOME_HUB, [signed(m, {}), signed(m, { version: "2026-12", seq: 9, size: 8_000_000_000, sha256: "a".repeat(64) })]);
    m.control.setFree(100e9);
    const listing = m.datasets();
    const home = listing.publishers[0]!;
    const next = home.entries.find((e) => e.version === "2026-12")!;
    const replaced = replaces(listing, home, next);
    expect(replaced.map((x) => x.version)).toEqual([old.version]);
    expect(replaces(listing, home, home.entries.find((e) => e.version === old.version)!)).toEqual([]);
    expect(button(view(listing), "Refresh")).toBeTruthy();
    expect(refreshQuestion(next, replaced)).toBe("Fetch 2026-12 (8.0 GB). Once it is held, remove 2026-10, freeing up to 7.4 GB");

    const ref = { publisher: MOCK_HOME_HUB, id: next.id, version: next.version };
    const asked: ConsentRequired[] = [];
    let job = null as Job | null;
    expect(
      await runStorageWrite(
        writes(m, asked),
        accepting(async (_, a) => {
          job = m.fetchDataset(ref, a);
        }),
        "",
      ),
    ).toBe(true);
    expect(asked.map((c) => c.action)).toEqual(["dataset_fetch"]);
    const pending = new Map<string, Refresh>([[job!.id, { next: ref, old: replaced.map(({ publisher, id, version }) => ({ publisher, id, version })) }]]);
    expect(refreshDue(m.datasets(), pending)).toEqual([]);
    expect(pending.size).toBe(1);
    m.control.advanceJob(job!.id, next.size);
    expect(refreshDue(m.datasets(), pending)).toEqual([{ publisher: MOCK_HOME_HUB, id: old.id, version: old.version }]);
    expect(pending.size).toBe(0);

    const gone = new Map<string, Refresh>([["job-x", { next: { ...ref, version: "none" }, old: [ref] }]]);
    expect(refreshDue({ ...m.datasets(), jobs: [{ ...job!, id: "job-x", state: "cancelled" }] }, gone)).toEqual([]);
    expect(gone.size).toBe(0); // the old version stays
  });

  it("Refresh: the accepted fetch is remembered and its own `done` removes the old version on the node; a job gone from the list removes nothing", async () => {
    const m = mock();
    const old = wiki(m);
    m.control.addCatalogue(MOCK_HOME_HUB, [signed(m, {}), signed(m, { version: "2026-12", seq: 9, size: 8_000_000_000, sha256: "a".repeat(64) })]);
    m.control.setFree(100e9);
    const listing = m.datasets();
    const home = listing.publishers[0]!;
    const next = home.entries.find((e) => e.version === "2026-12")!;
    const ref = { publisher: MOCK_HOME_HUB, id: next.id, version: next.version };
    const deps = writes(m, []);
    const storage = { ...(await deps.storage()), removeDataset: async (r: Parameters<StorageAdapter["removeDataset"]>[0]) => m.removeDataset(r) } as StorageAdapter;
    deps.storage = async () => storage;
    const pending = new Map<string, Refresh>();
    expect(await runStorageWrite(deps, fetching(ref, replaces(listing, home, next), pending), "")).toBe(true);
    const [job] = m.datasets().jobs.slice(-1) as [Job];
    expect([...pending.keys()]).toEqual([job.id]);
    expect(removeReplaced(m.datasets(), pending)).toBeNull();
    m.control.advanceJob(job.id, next.size);
    const held = () => m.datasets().holdings.map((x) => x.version);
    expect(held()).toContain(old.version);

    // The job has left the listing (only the last few ended stay) and the version came another way: nothing is removed.
    const stale = new Map(pending);
    expect(removeReplaced({ ...m.datasets(), jobs: [] }, stale)).toBeNull();

    expect(await runStorageWrite(deps, removeReplaced(m.datasets(), pending)!, "")).toBe(true);
    expect(held()).toEqual([next.version]);
    const src = readFileSync(join(__dirname, "..", "src", "views", "settings", "l8", "datasets.tsx"), "utf8");
    expect(src).toContain("call.run(fetching(ref, old, refreshes)");
    expect(src).toContain("removeReplaced(listing, refreshes)");
    expect(src).toContain("old.run(write,");
  });

  it("follow and sources replace the value: built on the settings read at the write, refused without them", async () => {
    const m = mock();
    const [a, b] = ["a".repeat(64), "b".repeat(64)];
    m.patchSettings({ follow: [a] });
    const storage = { status: async () => m.status(), patchSettings: async (...x: Parameters<StorageAdapter["patchSettings"]>) => m.patchSettings(...x) } as StorageAdapter;
    await editing((now) => ({ follow: [...now.follow, b] }))(storage, undefined);
    expect(m.status().settings!.follow).toEqual([a, b]);
    const unread = { ...storage, status: async () => ({ ...m.status(), settings: undefined }) } as StorageAdapter;
    await expect(editing(() => ({ follow: [b] }))(unread, undefined)).rejects.toThrow("nothing was changed");
    expect(m.status().settings!.follow).toEqual([a, b]);

    const without = renderToStaticMarkup(h(DatasetsView, { listing: m.datasets(), settings: undefined, loopback: true, busy: false, onCheck: () => undefined, onFollow: () => undefined }));
    expect(without).not.toContain("<input");
    expect(without).toContain("until the node&#x27;s settings have been read");
    const src = readFileSync(join(__dirname, "..", "src", "views", "settings", "l8", "datasets.tsx"), "utf8");
    expect([...src.matchAll(/editing\(\(now\)/g)]).toHaveLength(1);
    expect([...src.matchAll(/save\(\(now\)/g)]).toHaveLength(2);
    expect(src).not.toMatch(/settings\??\.(follow|sources)(?!\.includes)/);
  });

  it("jobs: progress, source and every state as a state; Resume on a pause, Cancel until it ended", () => {
    const m = mock();
    m.control.setMetered({ match: { iface: "wwan0" }, cap: 1_000_000_000 });
    const med = m.datasets().publishers[0]!.entries.find((e) => e.id === "field-medicine")!;
    const base = m.datasets();
    const job: Job = { id: "job-1", publisher: MOCK_HOME_HUB, entry: med.id, version: med.version, state: "running", done_bytes: 525_000_000, total_bytes: 2_100_000_000, source: "http://hub.example/", metered: { match: { iface: "wwan0" }, cap: 1_000_000_000, days: 3 }, override_bytes: 5_000_000 };
    for (const state of ["queued", "running", "paused (offline)", "paused (metered cap)", "paused (metered link)", "paused (disk low)", "paused (source busy)", "done", "failed (name mismatch)", "cancelled"] as const) {
      const page = view({ ...base, jobs: [{ ...job, state }] });
      expect(page).toContain(`${state} · 525.0 MB of 2.1 GB (25%)`);
      expect(page).toContain("From http://hub.example/");
      expect(page).toContain("Metered link wwan0, daily cap 1.0 GB, about 3 days");
      expect(page).toContain("5.0 MB fetched past the cap");
      expect(page).not.toContain('role="alert">Problem');
      const ended = state === "done" || state === "cancelled" || state.startsWith("failed");
      expect(page.includes(">Cancel job<"), state).toBe(!ended);
      expect(page.includes(">Resume<"), state).toBe(state.startsWith("paused"));
    }
  });

  it("Resume past a cap takes the override consent, with its facts, and keeps each hash under its name", async () => {
    const m = mock();
    m.control.setMetered({ match: { iface: "wwan0" }, cap: 1_000_000_000 });
    m.control.setFree(100e9);
    const med = m.datasets().publishers[0]!.entries.find((e) => e.id === "field-medicine")!;
    const ref = { publisher: MOCK_HOME_HUB, id: med.id, version: med.version };
    m.control.setMeteredCapReached(true);
    const asked: ConsentRequired[] = [];
    let id = "";
    await runStorageWrite(
      writes(m, asked),
      accepting(async (_, a) => {
        id = m.fetchDataset(ref, a).id;
      }),
      "",
    );
    expect(asked.map((c) => c.action)).toEqual(["dataset_fetch", "dataset_override"]);
    m.control.pauseJob(id, "metered cap");
    expect(await runStorageWrite(writes(m, asked), accepting(async (_, a) => m.resumeDatasetJob(id, a)), "")).toBe(true);
    expect(asked[2]!.action).toBe("dataset_override");
    expect(asked[2]!.facts?.remaining).toBe(med.size);
  });

  it("the override after a fetch's consent is a new question, not the first text changed", async () => {
    const m = mock();
    m.control.setMetered({ match: { iface: "wwan0" }, cap: 1_000_000_000 });
    m.control.setMeteredCapReached(true);
    m.control.setFree(100e9);
    const med = m.datasets().publishers[0]!.entries.find((e) => e.id === "field-medicine")!;
    const ref = { publisher: MOCK_HOME_HUB, id: med.id, version: med.version };
    const asked: [string, boolean][] = [];
    const deps = writes(m, []);
    deps.attempt = (call) =>
      runConsent(call, async (c, changed) => {
        asked.push([c.action, changed]);
        return true;
      });
    expect(await runStorageWrite(deps, fetching(ref, [], new Map()), "")).toBe(true);
    expect(asked).toEqual([
      ["dataset_fetch", false],
      ["dataset_override", false],
    ]);
    expect(m.datasets().jobs.some((j) => j.entry === med.id)).toBe(true);
  });

  it("credits: licence and attribution verbatim, the ODbL sentence for a map, no single licence for a ZIM, -NC- tagged", () => {
    const listing = mock().datasets();
    const map = listing.publishers[0]!.entries.find((e) => e.kind === "pmtiles")!;
    const med = listing.publishers[0]!.entries.find((e) => e.id === "field-medicine")!;
    const held = [map, med].map((e) => ({ publisher: MOCK_HOME_HUB, id: e.id, version: e.version, sha256: e.sha256, bytes: e.size, location: "origin" as const, state: "present" as const, used_by: e.used_by ?? [] }));
    const page = renderToStaticMarkup(h(Credits, { listing: { ...listing, holdings: held } }));
    expect(page).toContain("Licence: ODbL-1.0");
    expect(page).toContain("Handbook text, CC BY-NC 4.0.");
    expect(page.split(ODBL_NOTICE).length - 1).toBe(2); // the map's own attribution, and the notice the page adds
    expect(page).toContain("may carry other licences");
    expect([...page.matchAll(/>non-commercial</g)]).toHaveLength(1);
    expect(renderToStaticMarkup(h(Credits, { listing: { ...listing, holdings: [] } }))).toContain("No datasets are held.");
    const lost = renderToStaticMarkup(h(Credits, { listing: { ...listing, publishers: [], holdings: held } }));
    expect(lost).toContain("its licence is not shown here");
    expect(lost.split(ODBL_NOTICE).length - 1).toBe(1); // the held map still gets the notice
  });

  it("`#credits` is scrolled to again once the listing has arrived", () => {
    const src = readFileSync(join(__dirname, "..", "src", "views", "settings", "l8", "credits.tsx"), "utf8");
    expect(src).toContain("const loaded = listing !== null;");
    expect(src).toContain("}, [loaded]);");
  });

  it("the page carries both sections, Credits at its anchor", async () => {
    const a = createMockAdapter({ scenario: "healthy", clock: new FakeClock(Date.parse("2026-11-11T09:00:00Z")), tokenDelayMs: 0 });
    made.push(a);
    apiStore.attach(a);
    apiStore.attachStorage(async () => a.mock.storage);
    await flush(30);
    await apiStore.refreshStorage();
    await apiStore.refreshDatasets();
    const page = renderToStaticMarkup(h(StorageSettings));
    expect(page).toContain('id="credits"');
    expect(page.indexOf(">datasets<")).toBeLessThan(page.indexOf(">export<"));
    expect(page.indexOf(">export<")).toBeLessThan(page.indexOf('id="credits"'));
  });
});

describe("Publishing and Serving, the `l8-hub` chunk (§15.4)", () => {
  const page = async (scenario: "healthy" | "hub"): Promise<MockAdapter> => {
    const a = createMockAdapter({ scenario, clock: new FakeClock(Date.parse("2026-11-11T09:00:00Z")), tokenDelayMs: 0 });
    made.push(a);
    apiStore.attach(a);
    apiStore.attachStorage(async () => a.mock.storage);
    await flush(30);
    await apiStore.refreshStorage();
    return a;
  };

  it("is never fetched without `hub_role`, and is on a hub", async () => {
    await page("healthy");
    expect(apiStore.getState().fabric?.settings.hub_role).toBe(false);
    const member = renderToStaticMarkup(h(StorageSettings));
    await new Promise((r) => setTimeout(r, 50));
    expect(hubChunk.asked).toBe(0);
    expect(member).not.toContain(">publishing<");
    apiStore.detach();
    apiStore.reset();

    await page("hub");
    renderToStaticMarkup(h(StorageSettings)); // asks for the chunk
    await vi.waitFor(() => {
      const hub = renderToStaticMarkup(h(StorageSettings));
      expect(hub).toContain(">publishing<");
      expect(hub.indexOf(">serving<")).toBeLessThan(hub.indexOf(">export<"));
    });
    expect(hubChunk.asked).toBe(1);
  });

  it("serving: the switches and the cap; the Termux tick only when the build offers it or the node has it on", () => {
    const settings = mock().status().settings!;
    const own = html(h(ServingSection, { settings, loopback: true }));
    expect(isDisabled(button(own, "Serve dataset files"))).toBe(false);
    expect(isDisabled(button(own, "Serve program files"))).toBe(false);
    expect(own).toContain("Downloads at once");
    expect(own).not.toContain("Termux install files");
    expect(own).not.toContain("on the node itself");
    // Offered: a tick under program files, so off limits while those are off.
    expect(isDisabled(button(html(h(ServingSection, { settings, loopback: true, termuxOffered: true })), "Termux install files"))).toBe(true);
    const on = { ...settings, origin: { ...settings.origin, components: true, termux: true } };
    expect(button(html(h(ServingSection, { settings: on, loopback: true })), "Termux install files")).toContain('aria-pressed="true"');
    expect(html(h(ServingSection, { settings: undefined, loopback: true }))).toContain("cannot be shown or changed");
  });

  it("a Termux tick left on under a switched-off parent can still be turned off", () => {
    const settings = mock().status().settings!;
    const left = { ...settings, origin: { ...settings.origin, components: false, termux: true } };
    expect(isDisabled(button(html(h(ServingSection, { settings: left, loopback: true })), "Termux install files"))).toBe(false);
  });

  it("serving in a paired session is read-only and each control says why", () => {
    const settings = mock().status().settings!;
    const paired = html(h(ServingSection, { settings, loopback: false, termuxOffered: true }));
    for (const label of ["Serve dataset files", "Serve program files", "Termux install files"]) expect(isDisabled(button(paired, label)), label).toBe(true);
    expect(paired).not.toContain("<input");
    expect(paired.match(/Changing this is available on the node itself/g)).toHaveLength(4);
  });

  it("a switch goes on only after its consent text, and off without one", async () => {
    for (const [field, action] of [
      ["datasets", "datasets_serve"],
      ["components", "components_serve"],
    ] as const) {
      const m = mock();
      const asked: string[] = [];
      const storage = { patchSettings: (...a: Parameters<StorageRoutes["patchSettings"]>) => Promise.resolve().then(() => m.patchSettings(...a)) } as unknown as StorageAdapter;
      const run = (on: boolean) =>
        runConsent(
          (hash, consent) => serving(switchPatch(field, on))(storage, hash, consent),
          async (c) => asked.push(c.action) > 0,
        );
      expect((await run(true)).ok).toBe(true);
      expect(asked).toEqual([action]);
      expect(m.status().settings!.origin[field]).toBe(true);
      expect((await run(false)).ok).toBe(true);
      expect(asked).toEqual([action]);
      expect(m.status().settings!.origin[field]).toBe(false);
    }
  });

  it("the stream cap is a whole number from 1 to 16", () => {
    expect([" 1 ", "16", "4"].map(parseStreams)).toEqual([1, 16, 4]);
    expect(["0", "17", "1.5", "-1", "", "x", "100"].map(parseStreams)).toEqual([null, null, null, null, null, null, null]);
  });

  it("a first copy asks the `dataset_fetch` text, becomes a draft, and Publish lists it; a ticked entry is removed", async () => {
    const m = mock();
    const req = copyRequest({ ...EMPTY_COPY, url: " https://example.org/w.zim ", id: "wiktionary-en", name: "Wiktionary", version: "2026-11", licence: "CC-BY-SA-4.0", book: "wiktionary_en" });
    expect(req).toMatchObject({ url: "https://example.org/w.zim", requires: "kiwix", book: "wiktionary_en", used_by: ["encyclopedia"] });
    expect("sha256" in req).toBe(false);
    const map = copyRequest({ ...EMPTY_COPY, kind: "pmtiles", book: "left over", sha256: " AB " });
    expect("book" in map || "requires" in map).toBe(false);
    expect(map.sha256).toBe("ab");

    const asked: string[] = [];
    const storage = { createDatasetDraft: (r: Parameters<StorageRoutes["createDatasetDraft"]>[0]) => Promise.resolve().then(() => m.createDatasetDraft(r)) } as StorageAdapter;
    const out = await runConsent(
      (hash, consent) => copying(req)(storage, hash, consent),
      async (c) => asked.push(c.action) > 0,
    );
    expect(out.ok).toBe(true);
    expect(asked).toEqual(["dataset_fetch"]);
    const job = m.datasets().jobs[0]!;
    m.control.advanceJob(job.id, job.total_bytes);
    const drafts = m.datasetDrafts().drafts;
    expect(drafts.map((d) => d.draft)).toEqual(["wiktionary-en@2026-11"]);

    const first = publishRequest(drafts, [], new Set(["wiktionary-en@2026-11", "gone@1"]), new Set());
    expect(first).toEqual({ drafts: ["wiktionary-en@2026-11"], remove: [] });
    expect(publishQuestion(first)).toContain("Publish 1 new.");
    m.publishDatasets(first);
    expect(m.datasetDrafts().drafts).toEqual([]);
    const published = m.datasets().publishers.flatMap((p) => p.entries).filter((e) => e.id === "wiktionary-en");
    expect(published).toHaveLength(1);
    const second = publishRequest([], published, new Set(), new Set(["wiktionary-en@2026-11"]));
    expect(second).toEqual({ drafts: [], remove: [{ id: "wiktionary-en", version: "2026-11" }] });
    expect(publishQuestion(second)).toContain("remove 1 from the catalogue.");
    m.publishDatasets(second);
    expect(m.datasets().publishers.flatMap((p) => p.entries).some((e) => e.id === "wiktionary-en")).toBe(false);
  });

  it("a tick is for one Publish: the same entry listed again is not ticked", () => {
    const entry = mock().datasets().publishers[0]!.entries[0]!;
    const sent: unknown[] = [];
    const seen: boolean[][] = [];
    const Probe = () => {
      const [step, setStep] = useState(0);
      const all = elements(PublishingView({ drafts: [{ draft: "x@1", entry }], published: [entry], busy: false, onPublish: (r) => sent.push(r) }));
      const ticks = all.filter((e) => typeof e.props.onChange === "function");
      seen[step] = ticks.map((e) => e.props.checked as boolean);
      if (step === 0) for (const t of ticks) (t.props.onChange as (on: boolean) => void)(true);
      if (step === 1) (all.find((e) => typeof e.props.onClick === "function")!.props.onClick as () => void)();
      if (step < 2) setStep(step + 1);
      return null;
    };
    renderToStaticMarkup(h(Probe));
    expect(sent).toHaveLength(1);
    expect(seen.slice(1)).toEqual([
      [true, true],
      [false, false],
    ]);
  });

  it("the drafts can always be read again (`111 dataset add` may start no job)", () => {
    expect(isDisabled(button(html(h(PublishingSection)), "Read again"))).toBe(false);
  });

  it("a hub chunk that cannot be fetched says so and leaves the rest of the page", async () => {
    await page("hub");
    let wrapped = false;
    const Probe = () => {
      wrapped = elements(StorageSettings()).some((e) => e.type === HubBoundary && elements(e.props.children).length > 1);
      return null;
    };
    renderToStaticMarkup(h(Probe));
    expect(wrapped).toBe(true);
    const boundary = new HubBoundary({ children: "sections" });
    expect(boundary.render()).toBe("sections");
    boundary.state = HubBoundary.getDerivedStateFromError();
    expect(html(boundary.render() as ReactElement)).toContain("could not be loaded");
  });

  it("publishing shows the drafts as text and offers nothing to publish until one is ticked", () => {
    const entry = { ...mock().datasets().publishers[0]!.entries[0]!, name: "A <b>bold</b>\u202e name" };
    const view = renderToStaticMarkup(h(PublishingView, { drafts: [{ draft: "x@1", entry }], published: [], busy: false, onPublish: () => {} }));
    expect(view).toContain("&lt;b&gt;");
    expect(view).not.toContain("\u202e");
    expect(isDisabled(button(view, "Publish"))).toBe(true);
    expect(html(h(PublishingView, { drafts: [], published: [], busy: false, onPublish: () => {} }))).toContain("No drafts.");
  });
});

describe("the Map tab of Nearby (§10 (3), (5)-(8); G17)", () => {
  const sets = (): TileSet[] => [{ id: "world-overview", publisher: MOCK_HOME_HUB, version: "2026-09", name: "World overview map", bytes: 1, licence: "ODbL-1.0", attribution: "a", url: "/elsewhere" }];
  const mapModule = () => import("../src/views/nearby/map");
  const radar = h("p", null, "the radar");
  const tabs = (held: readonly TileSet[], tab: "radar" | "map") => html(h(RadarAndMap, { sets: held, tab, onTab: () => {}, sources: null, radar }));
  const meshtastic = (position: object | null, bits?: number): NearbySource[] => [
    { id: "board", kind: "meshtastic", nodes: [{ id: "!1", num: 1, long_name: "a", short_name: null, snr: null, rssi: null, hops_away: null, last_heard_hint: null, position, position_precision_bits: bits }] },
  ] as unknown as NearbySource[];

  it("[L4-L8:hub-content] the map chunk is never fetched when no set exists; the tab alone asks for it", async () => {
    expect(mapChunk.asked).toBe(0);
    for (const t of ["radar", "map"] as const) {
      const page = tabs([], t);
      expect(page).toContain("the radar");
      expect(page).not.toContain("nearby-tab-map");
    }
    expect(tabs(sets(), "radar")).toContain('data-testid="nearby-tab-map"');
    html(h(NearbyView));
    await flush();
    expect(mapChunk.asked).toBe(0);
    tabs(sets(), "map");
    await vi.waitFor(() => expect(mapChunk.asked).toBe(1));
  });

  it("the sets come from GET /tiles; a node that cannot answer has none", async () => {
    expect(mock().tiles().sets).toEqual([]);
    expect(await readTileSets(async () => ({ tiles: async () => ({ schema: 1, sets: sets() }) }) as unknown as StorageAdapter)).toHaveLength(1);
    expect(await readTileSets(async () => Promise.reject(new Error("404")))).toEqual([]);
  });

  it("[L4-L8:hub-content] the ODbL sentence is in the rendered map, with each set's attribution and a Credits link to #credits", async () => {
    const { default: MapTab, ODBL_NOTICE: MAP_ODBL } = await mapModule();
    const set = { ...sets()[0]!, name: "A <img src=x onerror=1>\u202e map", attribution: '<a href="http://evil.example/">mine</a>' };
    const raw = renderToStaticMarkup(h(MapTab, { sets: [set], sources: null }));
    expect(raw).not.toContain("<img");
    expect(raw).not.toContain('href="http://evil.example');
    expect(raw).not.toContain("\u202e");
    const page = html(h(MapTab, { sets: [set], sources: null }));
    expect(page).toContain(ODBL_NOTICE);
    expect(MAP_ODBL).toBe(ODBL_NOTICE);
    expect(page).toContain('<a href="http://evil.example/">mine</a>');
    expect(page).toMatch(/<a [^>]*href="#\/settings\/l8#credits"[^>]*>Credits<\/a>/);
    expect(routeFragment("#/settings/l8#credits")).toBe("credits");
    expect(page).not.toContain("<select");
    expect(html(h(MapTab, { sets: [set, { ...set, version: "2" }], sources: null }))).toContain("<select");
  });

  it("position cells are no finer than the node gave, and the reported point is not their middle", async () => {
    const { positionCells } = await mapModule();
    const position = { lat: 52.3731, lon: 4.8922 };
    const [[south, west], [north, east]] = positionCells(meshtastic(position))[0]!;
    expect(north - south).toBeCloseTo(2 ** 22 / 1e7, 9);
    expect(east - west).toBeCloseTo(2 ** 22 / 1e7, 9);
    expect(south).toBeLessThanOrEqual(position.lat);
    expect(north).toBeGreaterThan(position.lat);
    expect((south + north) / 2).not.toBeCloseTo(position.lat, 3);
    // Two nodes in one coarse square draw one cell; a moved point inside it draws the same.
    expect(positionCells(meshtastic({ lat: 52.38, lon: 4.9 }))).toEqual(positionCells(meshtastic(position)));
    const fine = positionCells(meshtastic(position, 16))[0]!;
    expect(fine[1][0] - fine[0][0]).toBeCloseTo(2 ** 16 / 1e7, 9);
    for (const bad of [null, { lat: 91, lon: 0 }, { lat: Number.NaN, lon: 0 }]) expect(positionCells(meshtastic(bad))).toEqual([]);
    expect(positionCells([{ ...meshtastic(position)[0]!, kind: "111" }])).toEqual([]);
  });

  it("a file that is not a readable vector map says so and gets no layer", async () => {
    const { headerBounds, NOT_VECTOR, openMap, UNREADABLE } = await mapModule();
    const run = async (header: () => Promise<unknown>) => {
      leaf.header = header;
      leaf.layers.length = 0;
      const said: string[] = [];
      const open = openMap({} as HTMLElement, "/api/v1/tiles/p/i/v", (t) => said.push(t));
      await flush();
      return { said, open };
    };
    expect((await run(async () => Promise.reject(new Error("Wrong magic number")))).said).toEqual([UNREADABLE]);
    expect((await run(async () => ({ specVersion: 3, tileType: 2 }))).said).toEqual([NOT_VECTOR]);
    expect((await run(async () => ({ specVersion: 2, tileType: 1 }))).said).toEqual([UNREADABLE]);
    expect(leaf.layers).toEqual([]);
    const good = await run(async () => ({ specVersion: 3, tileType: 1, tileCompression: 2, minZoom: 0, maxZoom: 2, minLat: 500, minLon: 0, maxLat: 0, maxLon: 0 }));
    expect(good.said).toEqual([]);
    expect(leaf.layers).toEqual([expect.objectContaining({ maxDataZoom: 2, attribution: "" })]);
    expect(leaf.options).toMatchObject({ attributionControl: false });
    good.open.destroy();
    expect(leaf.removed).toBeGreaterThan(0);
    expect(headerBounds({ minLat: 500, minLon: 0, maxLat: 0, maxLon: 0 })).toEqual([[-85, -180], [85, 180]]);
  });

  /** One render of a component with the hook runtime on: its tree, with its effects left in `hooks.effects`. */
  const render = <T,>(component: () => T): T => {
    let tree: T | undefined;
    Object.assign(hooks, { on: true, i: 0, effects: [] });
    renderToStaticMarkup(
      h(() => {
        tree = component();
        return null;
      }),
    );
    hooks.on = false;
    return tree!;
  };
  /** Runs what `render` collected; an effect that needs a window is not what these tests are about. */
  const runEffects = (): void => {
    for (const effect of hooks.effects) {
      try {
        effect();
      } catch (err) {
        if (!String(err).includes("window")) throw err;
      }
    }
  };

  it("Nearby reads the sets once it is mounted and hands them to the tabs", async () => {
    const storage = await getStorage();
    const tiles = vi.spyOn(storage, "tiles").mockResolvedValue({ schema: 1, sets: sets() });
    const held = (): unknown => elements(render(NearbyView)).find((e) => e.type === RadarAndMap)!.props.sets;
    hooks.slots = [];
    expect(held()).toEqual([]);
    runEffects();
    await flush();
    expect(tiles).toHaveBeenCalledTimes(1);
    expect(held()).toEqual(sets());
    tiles.mockRestore();
  });

  it("the Map tab opens the set by its parts, never the node's url string, and draws the cells", async () => {
    const { default: MapTab } = await mapModule();
    leaf.urls.length = 0;
    leaf.rectangles = 0;
    hooks.slots = [];
    render(() => MapTab({ sets: sets(), sources: meshtastic({ lat: 52.3731, lon: 4.8922 }) }));
    runEffects();
    await flush();
    expect(leaf.urls).toEqual([`/api/v1/tiles/${MOCK_HOME_HUB}/world-overview/2026-09`]);
    expect(leaf.rectangles).toBe(1);
  });

  it("the zoom range never leaves what the file holds behind", async () => {
    const { zoomRange } = await mapModule();
    expect(zoomRange({ minZoom: 0, maxZoom: 0 })).toEqual({ data: 1, min: 1, max: 1 });
    expect(zoomRange({ minZoom: 0, maxZoom: 2 })).toEqual({ data: 2, min: 1, max: 5 });
    expect(zoomRange({ minZoom: 23, maxZoom: 26 })).toEqual({ data: 22, min: 22, max: 22 });
  });

  /** A version 3 vector archive of one zoom-0 tile, with the real pmtiles reader over a stubbed fetch. */
  const archive = (o: { tile?: Uint8Array; length?: number; tileCompression?: number; internal?: number; status?: number }): Uint8Array => {
    const tile = o.tile ?? new Uint8Array(gzipSync(Buffer.from("tile")));
    const varint = (n: number): number[] => (n < 128 ? [n] : [(n % 128) | 128, ...varint(Math.floor(n / 128))]);
    const dir = [1, 0, 1, ...varint(o.length ?? tile.length), 1];
    const root = new Uint8Array(o.internal === undefined ? gzipSync(Buffer.from(dir)) : dir);
    const file = new Uint8Array(127 + root.length + tile.length);
    const view = new DataView(file.buffer);
    file.set(Buffer.from("PMTiles"));
    view.setUint8(7, 3);
    const u64 = (at: number, n: number) => view.setBigUint64(at, BigInt(n), true);
    u64(8, 127);
    u64(16, root.length);
    u64(56, 127 + root.length);
    u64(64, tile.length);
    file.set([o.internal ?? 2, o.tileCompression ?? 2, 1, 0, 0], 97);
    file.set(root, 127);
    file.set(tile, 127 + root.length);
    return file;
  };
  const open = async (file: Uint8Array, status = 206) => {
    const { openMap } = await mapModule();
    leaf.real = (await vi.importActual<{ PmtilesSource: NonNullable<typeof leaf.real> }>("protomaps-leaflet")).PmtilesSource;
    leaf.layers.length = 0;
    const ranges: number[] = [];
    vi.stubGlobal("fetch", async (_url: string, init: { headers: Headers }) => {
      const [, from, to] = /bytes=(\d+)-(\d+)/.exec(init.headers.get("range")!)!;
      ranges.push(Number(to) - Number(from) + 1);
      return new Response(file.slice(Number(from), Number(to) + 1), { status: from === "0" ? 206 : status });
    });
    const said: string[] = [];
    // A URL of its own each time: nothing is shared between two archives.
    openMap({} as HTMLElement, `/t/${Math.random()}`, (t) => said.push(t));
    await vi.waitFor(() => expect(said.length + leaf.layers.length).toBeGreaterThan(0));
    const layer = leaf.layers[0] as { url: { getZxy(z: number, x: number, y: number): Promise<{ data: ArrayBuffer } | undefined> } } | undefined;
    const tile = layer
      ? await layer.url.getZxy(0, 0, 0).then(
          (r) => new TextDecoder().decode(r!.data),
          () => null,
        )
      : null;
    vi.unstubAllGlobals();
    leaf.real = null;
    return { said, tile, ranges };
  };

  it("a sound archive is read through the guard", async () => {
    const good = await open(archive({}));
    expect([good.said, good.tile]).toEqual([[], "tile"]);
  });

  it("a compression this page cannot open says so and gets no layer", async () => {
    const { UNSUPPORTED } = await mapModule();
    for (const file of [archive({ tileCompression: 3 }), archive({ tileCompression: 4 }), archive({ internal: 3 })]) {
      expect((await open(file)).said).toEqual([UNSUPPORTED]);
      expect(leaf.layers).toEqual([]);
    }
  });

  it("a stranger's lengths are not asked for, a tile is not inflated without limit, and a tile that fails says so", async () => {
    const { MAX_INFLATED_BYTES, MAX_RANGE_BYTES, NOT_FETCHED, UNREADABLE } = await mapModule();
    const huge = await open(archive({ length: MAX_RANGE_BYTES + 1 }));
    expect([huge.said, huge.tile]).toEqual([[UNREADABLE], null]);
    expect(Math.max(...huge.ranges)).toBeLessThanOrEqual(16384);
    const bomb = await open(archive({ tile: new Uint8Array(gzipSync(Buffer.alloc(MAX_INFLATED_BYTES + 1))) }));
    expect([bomb.said, bomb.tile]).toEqual([[UNREADABLE], null]);
    const damaged = await open(archive({ tile: new Uint8Array([1, 2, 3]) }));
    expect([damaged.said, damaged.tile]).toEqual([[UNREADABLE], null]);
    const gone = await open(archive({}), 404);
    expect([gone.said, gone.tile]).toEqual([[NOT_FETCHED], null]);
  });
});
