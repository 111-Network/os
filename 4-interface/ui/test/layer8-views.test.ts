// The Storage page (os/8-storage/README.md §4, §13.7, §15.4; task U1): the sections from the mock, Delete and "Start an empty store" off
// the node itself, "Import an export" beside a damaged store, the chat view's notice, the Transit suggestion, `keep.effective`, the consent
// round trips and the `l8` chunk.
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { createElement as h, type ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";
import { createMockAdapter, type MockAdapter } from "../src/lib/api/mock";
import { createStorageMock, type StorageRoutes } from "../src/lib/api/mock/storage";
import type { StorageAdapter } from "../src/lib/api/storage";
import { apiStore } from "../src/lib/api/store";
import type { ConsentRequired, StorageStatus } from "../src/lib/api/types";
import AgentView from "../src/views/agent";
import { historyNotice } from "../src/views/agent/banners";
import { chatSession as session } from "../src/views/agent/instance";
import { runConsent } from "../src/views/messages/net/consent";
import { StorageSettings } from "../src/views/settings/l8";
import { DiskSection } from "../src/views/settings/l8/disk";
import { ExportSection } from "../src/views/settings/l8/export";
import { capPlan, parseMb, runStorageWrite, type CallState, type WriteDeps } from "../src/views/settings/l8/model";
import { CapForm, SpaceSection } from "../src/views/settings/l8/space";
import { watchStorage } from "../src/views/settings/l8/watch";
import { flush, FakeClock } from "./helpers/fakes";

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
      .filter((f) => /\.tsx?$/.test(f) && !f.startsWith("views/settings/l8/"))
      .filter((f) => /^import (?!type )[^;]*?["'][^"']*(settings\/|\.\/)l8(\/(index|disk|space|export))?["'];/m.test(readFileSync(join(root, f), "utf8")));
    expect(statics).toEqual([]);
  });
});
