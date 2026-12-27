// The Repairs page (os/9-evolution/README.md §14.1, §14.2, §14.5; task U2): the verdict, Needs you, the Timeline and the Changes from the
// mock, the store line, "needs a hub", the repair card, the consent text byte for byte, the thirteen display phases, the acts and when the page
// reads; and (task U3) the Fixes, the review screen, the send screen and a draft's download screen; and (task U4) the consent block, the
// drafts in Fixes, Playbooks and Audit. The mock's `GET /repairs` holds no waiting item, so the items are written here over the mock's incidents and attempts.
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { createElement as h, type ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { buildFix } from "../src/lib/api/mock/fixtures";
import { CONSENT_HASHES, createRepairsMock, HUB_ID, RESTORE_HASH } from "../src/lib/api/mock/repairs";
import { ApiError } from "../src/lib/api/problem";
import type { RepairsAdapter } from "../src/lib/api/repairs";
import type { Attempt, ConsentRequired, Contact, Fix, Incident, NeedsYouItem, Proposal, RepairsStatus } from "../src/lib/api/types";
import { decideProposal, ProposalCards } from "../src/views/agent/proposals";
import { ConsentPanel, runConsent } from "../src/views/messages/net/consent";
import { RepairsView, type RepairsViewProps } from "../src/views/settings/l9";
import { AuditView, listAllAudit, PlaybooksView } from "../src/views/settings/l9/advanced";
import { changeSetting, consentsController, ConsentsView, ROWS, settingsProblem, type ConsentsState, type ConsentsViewProps } from "../src/views/settings/l9/consents";
import { DraftPanel, draftRow, DraftScreen, draftFetcher, draftsReader, DraftsView, EXPORT_WARNING, INCLUDE_ID_TEXT, listAllDrafts, mboxName, visible } from "../src/views/settings/l9/drafts";
import { FixesSection, FixRow, fixesReader, fixShownText, listAllFixes, TOO_LARGE, vouchText } from "../src/views/settings/l9/fixes";
import { acceptLabel, blockedText, NOT_HELD, NOT_READ, ReviewView, reviewTarget, THEIR_TEST, vouchSentence } from "../src/views/settings/l9/review";
import { recipients, SEND_OFF, SEND_SETTING_HREF, sendFix, SendView } from "../src/views/settings/l9/send";
import {
  actionWords,
  actorText,
  ASK_HUB_HREF,
  askAbout,
  askMark,
  confirmWords,
  listAllChanges,
  needsHub,
  PHASES,
  phaseOf,
  repairProblem,
  repairsReader,
  proposalsFor,
  restore,
  reviewHref,
  seenText,
  stillRunning,
  storeLine,
  undoReasonText,
  verdictText,
  watchRepairs,
  type Attempter,
  type PhaseContext,
  type RepairsSource,
} from "../src/views/settings/l9/model";

afterEach(() => {
  vi.restoreAllMocks();
});

const mock = () => createRepairsMock({ publish: () => 0, loopback: () => true });
const text = (markup: string): string =>
  markup
    .replace(/<!-- -->/g, "")
    .replace(/&#x27;/g, "'")
    .replace(/&quot;/g, '"')
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&amp;/g, "&");
const html = (el: ReactElement): string => text(renderToStaticMarkup(el));

const attempt = (over: Partial<Attempt> = {}): Attempt => ({
  id: "att-000000000001",
  proposal_id: "p1",
  incident_id: "inc-000000000001",
  action: "rns.posture.set",
  target: "rns",
  state: "kept",
  probe: { name: "rnsd answers", result: "pass" },
  confirm_by: null,
  ...over,
});

const proposal = (over: Partial<Proposal> & { body?: string } = {}): Proposal => ({
  schema: 1,
  id: "p1",
  node_id: null,
  task_id: null,
  kind: "repair",
  title: "Restart the agent",
  body: JSON.stringify({ why: "The agent exited.", incident: "inc-000000000001", playbook: "repair-agent-child-exit", cause: "model_missing", actions: [] }),
  created_at: "2026-12-25T09:00:00Z",
  decision: null,
  ...over,
});

const item = (kind: NeedsYouItem["kind"], id: string, title = "A change"): NeedsYouItem => ({ kind, id, title, incident_id: "inc-000000000001" });

/** A page over the mock: its status, its incidents and its changes. */
function view(over: Partial<RepairsViewProps> = {}, m = mock()): string {
  const base: RepairsViewProps = {
    status: m.status(),
    incidents: m.incidents().incidents,
    proposals: [],
    changes: m.changes().changes,
    changesFailed: false,
    askHub: false,
    onDone: () => undefined,
  };
  return html(h(RepairsView, { ...base, ...over }));
}

describe("the sections, from the mock (§14.1)", () => {
  it("verdict, nothing waiting, one row per incident and the kept change with its Undo", () => {
    const m = mock();
    m.control.open();
    m.control.keep();
    const page = view({}, m);
    expect(page).toContain("Nothing needs repair.");
    expect(page).toContain("1 problem is open.");
    expect(page).toContain("Nothing is waiting for you.");
    expect(page).toContain("agent: child exit");
    expect(page).toContain("(layer 3)");
    expect(page).toContain("model file not found");
    expect(page).toContain("exit_is: true");
    expect(page).toContain("rns.posture.set on rns");
    expect(page).toMatch(/<button[^>]*>Undo/);
    expect(page).toContain("By itself the node only puts a change back");
  });

  it("the verdict's three sentences", () => {
    const two = [item("proposal", "a"), item("proposal", "b")];
    expect(verdictText({ verdict: "clear", needs_you: [] })).toBe("Nothing needs repair.");
    expect(verdictText({ verdict: "waiting", needs_you: two })).toBe("2 repairs are waiting for you.");
    expect(verdictText({ verdict: "waiting", needs_you: two.slice(1) })).toBe("1 repair is waiting for you.");
    expect(verdictText({ verdict: "confirm", needs_you: two })).toBe("A change is waiting for your confirmation");
  });

  it("the store line: full links to the Storage page's offer, unavailable names its reason, journal waits, open says nothing", () => {
    const m = mock();
    expect(storeLine(m.status().store)).toBeNull();
    expect(view({}, m)).not.toContain("repairs-store");
    m.control.setStore("full");
    expect(view({}, m)).toMatch(/repairs store is full[^]*href="#\/settings\/l8"/);
    m.control.setStore("unavailable", "key_mismatch");
    const gone = view({}, m);
    expect(gone).toContain("unavailable: key_mismatch");
    expect(gone).not.toContain('href="#/settings/l8"');
    m.control.setStore("journal");
    expect(view({}, m)).toContain("Repairs wait for the store.");
  });

  it("needs a hub: an open undiagnosed incident with `heal.ask_hub` off links to the switch; with it on, or unread, it does not", () => {
    const m = mock();
    m.control.open();
    const off = view({ askHub: false }, m);
    expect(off).toContain("it needs a hub");
    expect(off).toContain('href="#/settings/l9#heal.ask_hub"');
    expect(view({ askHub: true }, m)).not.toContain("needs a hub");
    expect(view({ askHub: undefined }, m)).not.toContain("needs a hub");
    const i = m.incidents().incidents[0]!;
    expect(needsHub({ ...i, diagnosis: { cause_id: "x", by: "t0", confidence: { checks_satisfied: 1000, agreement: "rule_only" } } }, false)).toBe(false);
    expect(needsHub({ ...i, state: "closed" }, false)).toBe(false);
  });
});

describe("Needs you (§14.1)", () => {
  const withItems = (items: NeedsYouItem[], m = mock(), over: Partial<RepairsViewProps> = {}): string =>
    view({ status: { ...m.status(), verdict: "waiting", needs_you: items }, ...over }, m);

  it("a repair card: cause, each action with its probe and its Not undone column, as text", () => {
    const body = JSON.stringify({
      why: "[click](http://evil.example) ‮reversed",
      incident: "inc-000000000001",
      playbook: "x",
      cause: "stack_down",
      actions: [{ action: "service.restart", service_id: "transport" }, { action: "rns.posture.set", enable_transport: true }],
    });
    const page = withItems([item("proposal", "p1")], mock(), { proposals: [proposal({ body })] });
    expect(page).toContain("Cause: ");
    expect(page).toContain("stack_down");
    expect(page).toContain("service_id: transport");
    expect(page).toContain("enable_transport: true");
    const notUndone = [...page.matchAll(/data-testid="not-undone">([^<]*)</g)].map((x) => x[1]);
    expect(notUndone).toEqual(["the restart and what the service held in memory. A restart cannot be undone", "the Reticulum restart and the links it dropped"]);
    expect(page.replace(/<[^>]*>/g, "")).toContain("Probe: the service is out of error");
    expect(page).toContain("[click](http://evil.example) reversed");
    expect(page).not.toContain('href="http');
    expect(page).not.toContain("‮");
    expect(page).toContain("Accept, with automatic undo");
    expect(actionWords({ action: "bridge.edge.set" }).notUndone).toBe("copies already relayed");
    expect(actionWords({ action: "settings.set", key: "fabric.quota.transit" }).notUndone).toContain("removes");
    expect(actionWords({ action: "component.enable" }).notUndone).toContain("acceptance");
  });

  it("a peer's fix has no accept on its row", () => {
    const page = withItems([item("proposal", "p1")], mock(), { proposals: [proposal({ kind: "fix" })] });
    expect(page).toContain("only on its full review screen");
    expect(page).toContain("their words, not checked");
    expect(page).toContain("Dismiss");
    expect(page).not.toContain("Accept, with");
  });

  it("confirm, revert_failed, revert_blocked and refused each have their controls", () => {
    const m = mock();
    m.control.open({
      attempts: [attempt({ state: "awaiting_confirm", confirm_by: "session", action: "settings.set", target: "fabric.listen_lan" })],
    });
    const confirm = withItems([item("confirm", "att-000000000001")], m);
    expect(confirm).toContain("I looked again, keep it");
    expect(confirm).toContain("It does not prove that members can still reach this hub.");
    expect(confirm).toContain("same browser session");
    expect(confirm).toContain("probe rnsd answers: pass");
    expect(confirm).not.toContain("Leave as is");
    expect(confirmWords({ target: "rns", confirm_by: "peer" }).join(" ")).not.toContain("members");
    const failed = withItems([item("revert_failed", "att-000000000001")], m);
    expect(failed).toContain("Leave as is");
    expect(failed).not.toContain(">Restore");
    const blocked = withItems([item("revert_blocked", "att-000000000001")], m);
    expect(blocked).toContain(">Restore");
    expect(blocked).toContain("Leave as is");
    const refused = withItems([item("refused", "a".repeat(64), "A fix does not apply here")], m);
    expect(refused).toContain("A fix does not apply here");
    expect(refused).not.toContain("Accept");
  });
});

describe("the consent dialog shows the node's text byte for byte (§14.1, §17.2)", () => {
  const shown = (consent: ConsentRequired): string => {
    const markup = renderToStaticMarkup(h(ConsentPanel, { consent, onConfirm: () => undefined, onCancel: () => undefined }));
    return text(/data-testid="consent-text">([^]*?)<\/pre>/.exec(markup)![1]!);
  };

  it("restore of a blocked revert, from the mock", async () => {
    const m = mock();
    m.control.setAttempt("att-000000000001", "revert_blocked");
    const asked: ConsentRequired[] = [];
    let mockText = "";
    const ask: Attempter = (call) =>
      runConsent(call, async (c) => {
        asked.push(c);
        return true;
      });
    const adapter: Pick<RepairsAdapter, "restoreAttempt"> = {
      restoreAttempt: async (id, hash) => {
        try {
          m.restoreAttempt(id, hash);
        } catch (e) {
          if (e instanceof ApiError && e.problem.consent) mockText = e.problem.consent.warning_text;
          throw e;
        }
      },
    };
    expect(await restore(ask, adapter, "att-000000000001")).toBe("done");
    expect(mockText).not.toBe("");
    expect(shown(asked[0]!)).toBe(mockText);
    expect(asked[0]!.hash).toBe(RESTORE_HASH);
    expect(m.control.attemptState("att-000000000001")).toBe("reverted");
  });

  it("a `heal_remove` accept: the text is shown as sent, and a no leaves the proposal open", async () => {
    const warning = 'This repair removes 3 stored items.\nNot undone: items "evicted" <for good>.';
    const hash = "1".repeat(64);
    const sent: (string | undefined)[] = [];
    const decide = async (_id: string, _d: string, h2?: string): Promise<Proposal> => {
      sent.push(h2);
      if (h2 !== hash) throw new ApiError({ type: "about:blank", title: "Consent required", status: 409, code: "consent_required", consent: { action: "heal_remove", subject: "p1", warning_text: warning, hash, addons: [] } });
      return proposal();
    };
    let seen = "";
    const attemptWith =
      (yes: boolean): Attempter =>
      (call) =>
        runConsent(call, async (c) => {
          seen = shown(c);
          return yes;
        });
    expect(await decideProposal({ decide }, attemptWith(false), { id: "p1", kind: "repair" }, "accepted")).toBe("cancelled");
    expect(seen).toBe(warning);
    expect(sent).toEqual([undefined]);
    expect(await decideProposal({ decide }, attemptWith(true), { id: "p1", kind: "repair" }, "accepted")).toBe("done");
    expect(sent[sent.length - 1]).toBe(hash);
  });
});

describe("the thirteen display phases (§14.2)", () => {
  const base = (): Incident => {
    const m = mock();
    return m.control.open()!;
  };
  const ctx = (over: Partial<PhaseContext> = {}): PhaseContext => ({ proposals: [], needs: [], running: false, ...over });
  const diagnosed = (cause_id: string): Incident["diagnosis"] => ({ cause_id, by: "t0", confidence: { checks_satisfied: 1000, agreement: "rule_only" } });
  const i = base();
  const open = (over: Partial<Incident>): Incident => ({ ...i, id: "inc-000000000001", ...over });
  const decided = (decision: "accepted" | "dismissed", applied?: unknown): Proposal =>
    proposal({ decision: { decision, at: "2026-12-25T10:00:00Z", ...(applied === undefined ? {} : { applied: applied as never }) } });
  const cases: [string, Incident, PhaseContext, (typeof PHASES)[number]][] = [
    ["nothing yet", open({}), ctx(), "open"],
    ["a task runs", open({}), ctx({ running: true }), "diagnosing"],
    ["an undecided proposal", open({}), ctx({ proposals: [proposal()] }), "proposed"],
    ["armed", open({ attempts: [attempt({ state: "armed" })] }), ctx(), "applying"],
    ["waiting for the confirm", open({ attempts: [attempt({ state: "awaiting_confirm" })] }), ctx(), "awaiting_confirm"],
    ["kept", open({ attempts: [attempt({ state: "kept" })] }), ctx(), "kept"],
    ["reverted", open({ attempts: [attempt({ state: "reverted" })] }), ctx(), "reverted"],
    ["revert failed", open({ attempts: [attempt({ state: "revert_failed" })] }), ctx(), "revert_failed"],
    ["revert blocked", open({ attempts: [attempt({ state: "revert_blocked" })] }), ctx(), "revert_blocked"],
    ["interrupted leaves it open", open({ attempts: [attempt({ state: "interrupted" })] }), ctx(), "open"],
    ["closed", open({ state: "closed", outcome: "fixed" }), ctx(), "resolved"],
    ["dismissed", open({ state: "closed", outcome: "dismissed" }), ctx(), "dismissed"],
    ["a person said no", open({}), ctx({ proposals: [decided("dismissed")] }), "dismissed"],
    ["the node withdrew", open({}), ctx({ proposals: [decided("dismissed", { withdrawn: true })] }), "open"],
    ["111d refused the accept", open({}), ctx({ needs: [item("refused", "p1")], proposals: [proposal()] }), "refused"],
    ["a refused fix", open({}), ctx({ needs: [item("refused", "a".repeat(64))] }), "refused"],
    ["cause unknown", open({ diagnosis: diagnosed("unknown") }), ctx(), "unable_to_diagnose"],
    ["cause known", open({ diagnosis: diagnosed("stack_down") }), ctx(), "open"],
  ];
  it.each(cases)("%s", (_name, incident, context, phase) => {
    expect(phaseOf(incident, context)).toBe(phase);
  });
  it("every phase is reached, and `refused` never by a human's no", () => {
    expect(new Set(cases.map((c) => c[3]))).toEqual(new Set(PHASES));
    expect(PHASES).toHaveLength(13);
    expect(cases.filter((c) => c[3] === "refused").every((c) => c[2].needs.some((n) => n.kind === "refused"))).toBe(true);
  });
  it("the row shows the phase and the actor of the last step", () => {
    const m = mock();
    m.control.open({ attempts: [attempt({ state: "reverted" })] });
    const page = view({}, m);
    expect(page).toContain('data-phase="reverted"');
    expect(page).toContain("last step: the node put the change back");
    expect(actorText(open({ state: "closed", outcome: "self_recovered" }), [])).toBe("nobody: it recovered by itself");
    expect(actorText(open({}), [decided("accepted")])).toBe("you decided its proposal");
    expect(actorText(open({ diagnosis: diagnosed("x") }), [])).toBe("the node's checks diagnosed it");
  });
});

describe("the changes and the acts (§7.7, §18.1)", () => {
  it("why a change cannot be undone, in the spec's words", () => {
    expect(undoReasonText({ undo_reason: "changed_since" })).toBe("changed since, cannot undo");
    expect(undoReasonText({ undo_reason: "one_shot" })).toBe("A restart cannot be undone");
    expect(undoReasonText({ undo_reason: "not_kept" })).toBe("no longer kept, cannot undo");
    const m = mock();
    m.control.keep({ undo_available: false, undo_reason: "one_shot" });
    const page = view({}, m);
    expect(page).toContain("A restart cannot be undone");
    expect(page).not.toMatch(/<button[^>]*>Undo/);
    expect(view({ changes: null, changesFailed: true })).toContain("could not be read");
  });

  it("every page of changes is read", async () => {
    const m = mock();
    for (let n = 0; n < 3; n++) m.control.keep();
    const seen: unknown[] = [];
    const all = await listAllChanges({
      changes: async (q) => {
        seen.push(q?.after_seq);
        return m.changes({ ...q, limit: 2 });
      },
    });
    expect(all).toHaveLength(3);
    expect(seen).toHaveLength(2);
  });

  it("Explain and Ask again: a task, the checks alone, a refusal in words", async () => {
    const m = mock();
    const i = m.control.open()!;
    const a: Pick<RepairsAdapter, "incidentTask"> = { incidentTask: async (id, mode) => m.incidentTask(id, mode) };
    expect(await askAbout(a, i.id, "explain")).toMatchObject({ ok: true, running: true });
    expect(await askAbout(a, i.id, "diagnose")).toMatchObject({ ok: false, running: true });
    m.control.finishTask(i.id);
    m.control.setAgent(false);
    expect(await askAbout(a, i.id, "diagnose")).toEqual({ ok: true, text: "Checked again without a model.", running: false });
    expect((await askAbout(a, i.id, "explain")).text).toBe("No local AI runs on this node.");
  });

  it("a busy node names the change only by a well-formed id, and a closed confirm window says what happens", () => {
    const err = (code: "busy" | "confirm_window_closed", detail?: string) => new ApiError({ type: "about:blank", title: "x", status: 409, code, ...(detail ? { detail } : {}) });
    expect(repairProblem(err("busy", "att-0123456789ab"))).toContain("(att-0123456789ab)");
    expect(repairProblem(err("busy", "<img src=x>"))).not.toContain("img");
    expect(repairProblem(err("confirm_window_closed"))).toContain("puts the change back");
  });
});

describe("when the page reads (§14.1: event-fed, no timer)", () => {
  it("reads on open; a proposal re-reads the verdict, an incident the changes; a reset re-reads an empty slice; no timer starts", () => {
    const timeout = vi.spyOn(globalThis, "setTimeout");
    const interval = vi.spyOn(globalThis, "setInterval");
    let listener = () => {};
    let state = { proposals: null as unknown, incidents: null as unknown, meta: {}, repairs: null as RepairsStatus | null };
    const calls: string[] = [];
    const store = {
      getState: () => state,
      subscribe: (l: () => void) => ((listener = l), () => void calls.push("off")),
      refreshRepairs: async () => void calls.push("status"),
      refreshIncidents: async () => void calls.push("incidents"),
      refreshProposals: async () => void calls.push("proposals"),
    } as unknown as RepairsSource;
    const off = watchRepairs(store, (all) => void calls.push(all ? "reload all" : "reload"));
    const next = (patch: Partial<typeof state>) => {
      calls.length = 0;
      state = { ...state, ...patch };
      listener();
      return [...calls].sort();
    };
    expect(calls.sort()).toEqual(["incidents", "proposals", "reload all", "status"]);
    expect(next({})).toEqual([]);
    expect(next({ incidents: [] })).toEqual(["reload"]);
    expect(next({ proposals: [] })).toEqual(["status"]);
    const status = mock().status();
    expect(next({ repairs: status })).toEqual(["reload"]);
    expect(next({ repairs: { ...status, open: 3 } })).toEqual([]);
    expect(next({ repairs: { ...status, needs_you: [item("confirm", "att-000000000001")] } })).toEqual(["reload"]);
    expect(next({ meta: {} })).toEqual(["reload all"]);
    expect(next({ meta: {}, repairs: null, incidents: null })).toEqual(["incidents", "reload all", "status"]);
    calls.length = 0;
    off();
    expect(calls).toEqual(["off"]);
    view();
    expect(timeout).not.toHaveBeenCalled();
    expect(interval).not.toHaveBeenCalled();
    const dir = join(__dirname, "..", "src", "views", "settings", "l9");
    for (const f of readdirSync(dir)) expect(readFileSync(join(dir, f), "utf8"), f).not.toMatch(/setTimeout|setInterval|useNow/);
  });
});

describe("what the store does not hold", () => {
  it("one pass at a time with one trailing pass; the settings only when asked for, or not read yet", async () => {
    const m = mock();
    let walks = 0;
    let settings = 0;
    let fail = true;
    const lists: unknown[] = [];
    const read = repairsReader(
      async () => ({
        changes: async (q) => (walks++, m.changes(q)),
        settings: async () => {
          settings++;
          if (fail) throw new Error("no");
          return { "heal.ask_hub": true } as never;
        },
      }),
      { changes: (l) => void lists.push(l), askHub: () => undefined },
    );
    const settle = () => new Promise((r) => setImmediate(r));
    read(true);
    for (let n = 0; n < 9; n++) read(false);
    await settle();
    expect([walks, settings, lists.length]).toEqual([2, 2, 2]);
    fail = false;
    read(false);
    await settle();
    read(false);
    await settle();
    expect([walks, settings]).toEqual([4, 3]);
    read(true);
    await settle();
    expect(settings).toBe(4);
  });
});

describe("\"diagnosing\" ends (§14.2)", () => {
  const one = { running: 1, waiting: 0 };
  const none = { running: 0, waiting: 0 };
  it("when the node counts no task, or the task wrote the record without changing what it says; a recurrence does not end it", () => {
    const i = mock().control.open()!;
    const mark = askMark(i);
    expect(stillRunning(mark, i, one)).toBe(true);
    expect(stillRunning(mark, i, { running: 0, waiting: 1 })).toBe(true);
    expect(stillRunning(mark, i, none)).toBe(false);
    const written = { ...i, last: { ...i.last, seq: i.last.seq + 1 } };
    expect(stillRunning(mark, written, one)).toBe(false);
    expect(stillRunning(mark, { ...written, count: i.count + 1 }, one)).toBe(true);
    expect(stillRunning(mark, { ...i, state: "closed" }, one)).toBe(false);
    expect(stillRunning(undefined, i, one)).toBe(false);
  });
});

describe("what a node or a clock may send", () => {
  it("a clock claim past what a date holds reads as not known", () => {
    expect(seenText(8.64e12 + 1)).toBe("time not known");
    expect(seenText(Number.MAX_SAFE_INTEGER)).toBe("time not known");
    expect(seenText(0)).not.toBe("time not known");
  });

  it("each proposals list is parsed once, however many rows ask", () => {
    const i = mock().control.open()!;
    const list = [proposal({ body: JSON.stringify({ why: "w", incident: i.id, actions: [] }) })];
    const parse = vi.spyOn(JSON, "parse");
    for (let n = 0; n < 50; n++) expect(proposalsFor({ ...i }, list)).toHaveLength(1);
    expect(parse).toHaveBeenCalledTimes(1);
  });

  it("an attempt the page cannot see says so and keeps the reach caveat; a loaded-later one offers the read", () => {
    const m = mock();
    const page = (incident_id: string | null): string =>
      view({ status: { ...m.status(), verdict: "confirm", needs_you: [{ ...item("confirm", "att-00000000000f"), incident_id }] } }, m);
    expect(page(null)).toContain("cannot show which change this is");
    expect(page(null)).toContain("It does not prove that members can still reach this hub.");
    expect(page(null)).not.toContain("Load it");
    expect(page("inc-000000000001")).toContain("Load it");
  });

  it("an expired session is not worded on the row: Explain throws it to the act's sign-in redirect", async () => {
    const gone = new ApiError({ type: "about:blank", title: "Unauthenticated", status: 401, code: "unauthenticated" });
    await expect(askAbout({ incidentTask: async () => Promise.reject(gone) }, "inc-000000000001", "explain")).rejects.toBe(gone);
  });
});

describe("the repair row's Accept is wired to the consent flow", () => {
  afterEach(() => {
    vi.doUnmock("../src/components/button");
    vi.doUnmock("../src/lib/api");
    vi.doUnmock("../src/views/messages/net/consent");
    vi.resetModules();
  });

  it("the 409's text goes to the dialog, the row renders it, and the hash is echoed", async () => {
    const warning = "This repair removes 3 stored items.";
    const hash = "2".repeat(64);
    const sent: (string | undefined)[] = [];
    let seen = "";
    const decide = async (_id: string, _d: string, h2?: string): Promise<Proposal> => {
      sent.push(h2);
      if (h2 !== hash) throw new ApiError({ type: "about:blank", title: "Consent required", status: 409, code: "consent_required", consent: { action: "heal_remove", subject: "p1", warning_text: warning, hash, addons: [] } });
      return proposal();
    };
    const attempt: Attempter = (call) =>
      runConsent(call, async (c) => {
        seen = c.warning_text;
        return true;
      });
    const clicks = new Map<unknown, () => void>();
    vi.resetModules();
    vi.doMock("../src/components/button", () => ({
      Button: (p: { children?: unknown; onClick?: () => void }) => {
        clicks.set(p.children, p.onClick!);
        return null;
      },
    }));
    vi.doMock("../src/lib/api", async (original) => ({ ...(await original<object>()), getAdapter: async () => ({ decide }), getRepairs: async () => ({}) }));
    vi.doMock("../src/views/messages/net/consent", async (original) => ({
      ...(await original<object>()),
      useConsentFlow: () => ({ dialog: h("p", null, "DIALOG-SLOT"), attempt }),
    }));
    const { NeedsSection } = await import("../src/views/settings/l9/needs");
    const page = html(h(NeedsSection, { items: [item("proposal", "p1")], proposals: [proposal()], incidents: [], onDone: () => undefined }));
    expect(page).toContain("DIALOG-SLOT");
    clicks.get("Accept, with automatic undo")!();
    await vi.waitFor(() => expect(sent).toEqual([undefined, hash]));
    expect(seen).toBe(warning);
  });
});

describe("the page is its own lazy chunk `l9`", () => {
  it("is loaded by a dynamic import and nothing imports it statically", () => {
    const root = join(__dirname, "..", "src");
    expect(readFileSync(join(root, "views", "settings", "index.tsx"), "utf8")).toContain('lazy(() => import("./l9"))');
    const statics = readdirSync(root, { recursive: true, encoding: "utf8" })
      .filter((f) => /\.tsx?$/.test(f) && !f.startsWith("views/settings/l9/"))
      .filter((f) => /^import (?!type )[^;]*?["'][^"']*(settings\/|\.\/)l9(\/[a-z]+)?["'];/m.test(readFileSync(join(root, f), "utf8")));
    expect(statics).toEqual([]);
  });
});

// ---------------------------------------------------------------- task U3: fixes, the review screen, sending, drafts

const contact = (node_id: string, alias: string, over: Partial<Contact> = {}): Contact => ({ node_id, bech32: "node1x", label: "aaaa-bbbb-cc", alias, trust: "oob", request: false, pinned: false, has_key: true, ...over });
const SENDER = "a".repeat(64);
const PID = "p-fix/1";
const fixRecord = (over: Partial<Fix> = {}): Fix => ({ ...buildFix(1), shown: "proposal", proposal_id: PID, ...over });
const fixBody = (actions: unknown[] = [{ action: "service.restart", service_id: "transport" }], why = "[restart it](http://evil.example)"): string =>
  JSON.stringify({ why, incident: "inc-000000000001", playbook: "repair-transport-stack-down", cause: "stack_down", actions });
const fixProposal = (over: Partial<Proposal> & { body?: string } = {}): Proposal => proposal({ id: PID, kind: "fix", title: "A fix for transport", body: fixBody(), ...over });
const review = (p: Proposal | null | undefined, f: Fix | undefined, over: { fixes?: Fix[] | null; failed?: boolean } = {}): string =>
  html(h(ReviewView, { proposal: p, fix: f, fixes: f ? [f] : null, failed: false, onRetry: () => undefined, contacts: [contact(SENDER, "Ada")], onDone: () => undefined, ...over }));
const buttons = (page: string): string[] => [...page.matchAll(/<button[^>]*>([^]*?)<\/button>/g)].map((m) => m[1]!.replace(/<[^>]*>/g, "").replace(/[\[\]→\s]+/g, " ").trim());
const accepts = (page: string): string[] => buttons(page).filter((b) => /accept/i.test(b));

describe("Fixes (§14.1, §11.4)", () => {
  it("names each state, counts the vouches of a sent fix, warns past a carrier's size and has no accept on any row", async () => {
    expect(fixShownText({ shown: "does_not_apply_yet", state: "undecided" })).toBe("does not apply here yet");
    expect(fixShownText({ shown: "needs_later_release", state: "parked" })).toBe("needs a later release");
    expect(fixShownText({ shown: "does_not_apply", state: "undecided" })).toBe("does not apply here");
    expect(fixShownText({ shown: "proposal", state: "refused" })).toBe("refused");
    const m = mock();
    m.control.addFix({ shown: "proposal", proposal_id: PID });
    m.control.addFix({ shown: "needs_later_release", state: "parked", fingerprint: null, cause_id: null, actions: [] });
    m.control.addFix({ direction: "sent", state: "sent", shown: "sent", sealed_size: 3100, fits_carrier: false, vouches: { accepted: 2, reverted: 0 } });
    const fixes = await listAllFixes({ fixes: async (q) => m.fixes(q) });
    const page = view({ fixes }, m);
    expect(page).toContain("waiting for your review");
    expect(page).toContain("needs a later release");
    expect(page).toContain("accepted by 2");
    expect(page).toContain("3100 B sealed");
    expect(page).toContain(TOO_LARGE);
    expect(page).toContain(`href="#${reviewHref(PID)}"`);
    expect(page.match(/Review this fix/g)).toHaveLength(1);
    expect(accepts(page)).toEqual([]);
    expect(vouchText({ accepted: 3, reverted: 1 })).toBe("accepted by 3, reverted by 1");
    expect(html(h(FixRow, { fix: fixRecord({ direction: "sent", state: "sent", shown: "sent" }), contacts: null }))).not.toContain(TOO_LARGE);
    expect(html(h(FixesSection, { fixes: null, failed: true }))).toContain("could not be read");
  });

  it("no list row, agent card or notification accepts a fix: each links to the review screen", () => {
    const m = mock();
    const needs = view({ status: { ...m.status(), verdict: "waiting", needs_you: [item("proposal", PID)] }, proposals: [fixProposal()], fixes: [fixRecord()] }, m);
    expect(accepts(needs)).toEqual([]);
    expect(needs).toContain(`href="#${reviewHref(PID)}"`);
    const card = html(h(ProposalCards, { proposals: [fixProposal()], onWhy: () => undefined, onDecided: () => undefined }));
    expect(accepts(card)).toEqual([]);
    expect(card).toContain(`href="#${reviewHref(PID)}"`);
    const src = join(__dirname, "..", "src");
    const notifying = readdirSync(src, { recursive: true, encoding: "utf8" })
      .filter((f) => /\.tsx?$/.test(f))
      .filter((f) => /new Notification\(|showNotification/.test(readFileSync(join(src, f), "utf8")));
    expect(notifying).toEqual([]);
  });
});

describe("the list of fixes is walked once at a time (§14.1)", () => {
  it("a burst of changes costs the running walk and one trailing walk; a failed read says so", async () => {
    let walks = 0;
    let fail = false;
    const got: (Fix[] | null)[] = [];
    const read = fixesReader(
      async () => ({
        fixes: async () => {
          walks++;
          if (fail) throw new Error("no");
          return { fixes: [], next_after_seq: null } as never;
        },
      }),
      (l) => void got.push(l),
    );
    const settle = () => new Promise((r) => setImmediate(r));
    for (let n = 0; n < 9; n++) read();
    await settle();
    expect([walks, got.length]).toEqual([2, 2]);
    fail = true;
    read();
    await settle();
    expect(got[got.length - 1]).toBeNull();
  });
});

describe("the review screen (§11.4 step 7, §14.5)", () => {
  it("the typed fields, the peer subset preformatted with no button, the vouch text with the alias, and the accept", () => {
    const theirs = { action: "advise", text: "Run [this](http://evil.example) \u202enow" };
    const f = fixRecord({ actions: [{ action: { action: "service.restart", service_id: "transport" }, shown_as: "action" }, { action: theirs, shown_as: "their_words" }] });
    const page = review(fixProposal(), f);
    expect(page).toContain("layer 6, transport, stack_down");
    expect(page).toContain("Node2A, release 2026.12.0, layers 1, 6");
    expect(page).toContain("812 B sealed");
    expect(page).toContain("their words, not checked");
    expect(page).toMatch(/<pre[^>]*>advise\ntext: Run \[this\]\(http:\/\/evil.example\) now<\/pre>/);
    expect(page).not.toContain('href="http');
    expect(page).not.toContain("\u202e");
    expect(page).toContain(vouchSentence("Ada"));
    expect(vouchSentence("Ada")).toBe("Accepting tells Ada that you accepted, and whether it was reverted.");
    expect(page).toContain(THEIR_TEST);
    expect(page).toContain("Their test, not this node's");
    expect(buttons(page)).toEqual(["Accept, with automatic undo", "Dismiss"]);
  });

  it("no accept until the person can read all of it", () => {
    expect(accepts(review(fixProposal(), undefined))).toEqual([]);
    expect(accepts(review(fixProposal(), fixRecord({ shown: "does_not_apply" })))).toEqual([]);
    expect(accepts(review(fixProposal(), fixRecord({ state: "refused" })))).toEqual([]);
    expect(accepts(review(fixProposal({ body: "not json" }), fixRecord()))).toEqual([]);
    expect(accepts(review(fixProposal({ body: fixBody(Array.from({ length: 9 }, () => ({ action: "identify" }))) }), fixRecord()))).toEqual([]);
    const decided = review(fixProposal({ decision: { decision: "accepted", at: "2026-12-25T10:00:00Z" } }), fixRecord());
    expect(buttons(decided)).toEqual([]);
    expect(review(undefined, undefined)).toContain("no open fix");
    expect(blockedText(fixProposal(), fixRecord())).toBeNull();
    expect(acceptLabel(fixProposal({ body: fixBody([{ action: "advise", text: "x" }]) }))).toBe("Accept");
  });

  it("says whether the fix is loading, could not be read or is no longer held, and offers a retry", () => {
    expect(review(fixProposal(), undefined)).toContain("not loaded");
    const failed = review(fixProposal(), undefined, { failed: true });
    expect(failed).toContain(NOT_READ);
    expect(buttons(failed)).toEqual(["Try again", "Dismiss"]);
    const gone = review(fixProposal(), undefined, { fixes: [] });
    expect(gone).toContain(NOT_HELD);
    expect(gone).not.toContain("not loaded");
    expect(accepts(gone)).toEqual([]);
    const noProposals = review(null, undefined, { failed: true });
    expect(noProposals).not.toContain("Loading");
    expect(buttons(noProposals)).toEqual(["Try again"]);
    expect(review(null, undefined)).toContain("Loading the fix.");
  });

  it("its route names one proposal, whatever the id holds", () => {
    expect(reviewTarget(`#${reviewHref(PID)}`)).toBe(PID);
    expect(reviewTarget("#/settings/l9")).toBeNull();
    expect(reviewTarget("#/settings/l9#heal.ask_hub")).toBeNull();
    expect(reviewTarget("#/settings/l9#fix=")).toBeNull();
    expect(reviewTarget("#/settings/l9#fix=%E0%A4")).toBeNull();
    const src = readFileSync(join(__dirname, "..", "src", "views", "settings", "l9", "index.tsx"), "utf8");
    expect(src).toContain("<ReviewScreen proposalId={review} />");
  });

  describe("its Accept is wired to the consent flow", () => {
    afterEach(() => {
      vi.doUnmock("../src/components/button");
      vi.doUnmock("../src/lib/api");
      vi.resetModules();
    });

    it("decides the fix proposal", async () => {
      const sent: unknown[] = [];
      const clicks = new Map<unknown, () => void>();
      vi.resetModules();
      vi.doMock("../src/components/button", () => ({
        Button: (p: { children?: unknown; onClick?: () => void }) => {
          clicks.set(p.children, p.onClick!);
          return null;
        },
      }));
      vi.doMock("../src/lib/api", async (original) => ({
        ...(await original<object>()),
        getAdapter: async () => ({ decide: async (...a: unknown[]) => void sent.push(a) }),
        getRepairs: async () => ({}),
      }));
      const { ReviewView: View } = await import("../src/views/settings/l9/review");
      renderToStaticMarkup(h(View, { proposal: fixProposal(), fix: fixRecord(), fixes: [fixRecord()], failed: false, onRetry: () => undefined, contacts: null, onDone: () => undefined }));
      clicks.get("Accept, with automatic undo")!();
      await vi.waitFor(() => expect(sent).toEqual([[PID, "accepted", undefined]]));
    });
  });
});

describe("\"Send this fix\" (§11.3, §17.1)", () => {
  const contacts = [contact(SENDER, "Ada"), contact(HUB_ID, "Hub"), contact("c".repeat(64), "Stranger", { request: true })];
  const sendView = (mode: "off" | "home_hub" | "contacts" | null, hub: string | null = HUB_ID, chosen: string | null = null): string =>
    html(h(SendView, { mode, hub, contacts, chosen, busy: false, onChoose: () => undefined, onSend: () => undefined }));

  it("a kept change carries the button; the picker offers what the setting allows", () => {
    const m = mock();
    m.control.keep();
    expect(view({}, m)).toContain("Send this fix");
    expect(recipients("off", HUB_ID, contacts)).toEqual([]);
    expect(recipients("home_hub", HUB_ID, contacts)).toEqual([{ id: HUB_ID, hub: true }]);
    expect(recipients("contacts", HUB_ID, contacts)).toEqual([{ id: HUB_ID, hub: true }, { id: SENDER, hub: false }]);
    expect(sendView("off")).toContain(SEND_OFF);
    expect(sendView("off")).not.toContain("radio");
    expect(sendView("home_hub", null)).toContain("no home hub");
    expect(sendView("home_hub")).toMatch(/type="radio"[^>]*checked/);
    const pick = sendView("contacts");
    expect(pick).toContain("Ada");
    expect(pick).not.toContain("Stranger");
    expect(pick).not.toMatch(/type="radio"[^>]*checked/);
    expect(pick).toMatch(/<button[^>]*aria-disabled="true"/);
    expect(sendView("contacts", HUB_ID, SENDER)).not.toContain('aria-disabled="true"');
  });

  it("says nothing is missing before it is read, and keeps two open panels' radios apart", () => {
    const view = (hub: string | null | undefined, list: Contact[] | null, failed = false) =>
      html(h(SendView, { mode: "contacts", hub, contacts: list, failed, chosen: null, busy: false, onChoose: () => undefined, onSend: () => undefined }));
    for (const page of [view(undefined, contacts), view(HUB_ID, null), view(undefined, null)]) {
      expect(page).toContain("Reading who");
      expect(page).not.toContain("radio");
      expect(page).not.toContain("no contact");
    }
    const failed = view(HUB_ID, null, true);
    expect(failed).toContain("could not be read");
    expect(failed).not.toContain("radio");
    expect(buttons(failed)).toEqual(["Try again"]);
    expect(sendView("off")).toContain("Change whom this node may send fixes to");
    const panel = () => h(SendView, { mode: "contacts", hub: HUB_ID, contacts, chosen: null, busy: false, onChoose: () => undefined, onSend: () => undefined });
    const names = [...renderToStaticMarkup(h("div", null, panel(), panel())).matchAll(/type="radio" name="([^"]*)"/g)].map((m) => m[1]);
    expect(names).toHaveLength(4);
    expect(new Set(names).size).toBe(2);
    expect(names[0]).toBe(names[1]);
  });

  it("every send asks its own consent, the text is the node's, and a no sends nothing", async () => {
    const m = mock();
    m.control.keep();
    const id = m.changes().changes[0]!.attempt_id;
    m.patchSettings({ "heal.fixes.send": "home_hub" });
    const sent: (string | undefined)[] = [];
    const adapter: Pick<RepairsAdapter, "sendFix"> = {
      sendFix: async (a, s2) => {
        sent.push(s2.accept_warning);
        m.sendFix(a, s2);
      },
    };
    let asked = 0;
    let shownText = "";
    const attemptWith =
      (yes: boolean): Attempter =>
      (call) =>
        runConsent(call, async (c) => {
          asked++;
          shownText = renderToStaticMarkup(h(ConsentPanel, { consent: c, onConfirm: () => undefined, onCancel: () => undefined }));
          return yes;
        });
    expect(await sendFix(attemptWith(false), adapter, id, HUB_ID)).toBe("cancelled");
    expect(sent).toEqual([undefined]);
    expect(m.fixes().fixes).toEqual([]);
    expect(await sendFix(attemptWith(true), adapter, id, HUB_ID)).toBe("sent");
    expect(await sendFix(attemptWith(true), adapter, id, HUB_ID)).toBe("sent");
    expect(asked).toBe(3);
    expect(sent).toEqual([undefined, undefined, CONSENT_HASHES.fix_send, undefined, CONSENT_HASHES.fix_send]);
    expect(text(shownText)).toContain("Stand-in fix_send consent for ffffffff.");
    await expect(sendFix(attemptWith(true), adapter, id, SENDER)).rejects.toMatchObject({ code: "refused" });
  });
});

describe("a draft's two downloads are shown before they are saved (§9 item 1)", () => {
  const screen = (files: { mbox: string; pr: string } | null, includeNodeId = false): string =>
    html(h(DraftScreen, { id: "dft-0123456789ab", includeNodeId, files, onIncludeNodeId: () => undefined }));

  it("nothing to save until both are on screen, in full, with the node id tick off", () => {
    const none = screen(null);
    expect(buttons(none)).toEqual([]);
    expect(none).toContain(INCLUDE_ID_TEXT);
    expect(none).not.toMatch(/type="checkbox"[^>]*checked/);
    const page = screen({ mbox: "From 0000\nSubject: [PATCH] x\n\u202eevil", pr: "# PR\nfix id" });
    expect(page).toContain("Subject: [PATCH] x\n<U+202E>evil</pre>");
    expect(page).toContain("# PR\nfix id</pre>");
    expect(buttons(page)).toEqual(["Download mbox", "Download PR.md"]);
    expect(page.indexOf("Subject: [PATCH]")).toBeLessThan(page.indexOf("Download mbox"));
    expect(page.indexOf("# PR")).toBeLessThan(page.indexOf("Download PR.md"));
    expect(screen(null, true)).toMatch(/type="checkbox"[^>]*checked/);
    expect(mboxName("../../etc/x")).toBe("fix-....etcx.mbox");
    expect(visible("a\tb\r\n")).toBe("a\tb<U+000D>\n");
    for (const n of [0xad, 0x61c, 0x200b, 0x200d, 0x2028, 0x2029, 0x2060, 0xfeff, 0x3164, 0xe0041])
      expect(visible(`a${String.fromCodePoint(n)}b`)).toBe(`a<U+${n.toString(16).toUpperCase().padStart(4, "0")}>b`);
  });
});

// ---------------------------------------------------------------- task U4: the consent block, the drafts in Fixes, Playbooks and Audit

const consents = (over: Partial<ConsentsViewProps> = {}, m = mock()): string =>
  html(h(ConsentsView, { settings: m.settings(), loopback: true, contacts: [contact(SENDER, "Ada")], busy: false, onChange: () => undefined, ...over }));
/** The markup of one setting's block. */
const block = (page: string, key: string): string => page.slice(page.indexOf(`id="${key}"`)).split(/<div id="heal\./)[0]!;
const chosen = (b: string): string[] => [...b.matchAll(/<input[^>]*>/g)].filter((m) => m[0].includes(' checked=""')).map((m) => /value="([^"]*)"/.exec(m[0])?.[1] ?? "");
const enabled = (page: string): string[] => [...page.matchAll(/<(input|button)[^>]*>/g)].map((m) => m[0]).filter((t) => !t.includes(' disabled=""'));

describe("the consent block (§14.1, §17.1, §17.2)", () => {
  it("shows each switch with the node's value, anchored by its dotted name, the links of other sections among them", async () => {
    const m = mock();
    m.control.setHub(true, true);
    m.patchSettings({ "heal.autonomy": "observe", "heal.fixes.receive": "named_contacts", "heal.fixes.senders": [SENDER], "heal.fixes.send": "contacts", "heal.serve_members": true, accept_warning: CONSENT_HASHES.heal_serve });
    const page = consents({}, m);
    const keys = Object.keys(m.settings()).filter((k) => k !== "schema");
    expect(keys).toHaveLength(8);
    for (const key of keys) expect(page).toContain(`id="${key}"`);
    for (const href of [ASK_HUB_HREF, SEND_SETTING_HREF]) expect(page).toContain(`id="${href.split("#")[1]}"`);
    expect(chosen(block(page, "heal.autonomy"))).toEqual(["observe"]);
    expect(chosen(block(page, "heal.fixes.receive"))).toEqual(["named_contacts"]);
    expect(chosen(block(page, "heal.fixes.send"))).toEqual(["contacts"]);
    expect(chosen(block(page, "heal.notify"))).toEqual(["off"]);
    expect(block(page, "heal.fixes.senders")).toContain("Holds: Ada");
    expect(block(page, "heal.ask_hub")).toMatch(/aria-pressed="false"[^>]*>[^<]*(<[^>]*>)*Off/);
    expect(block(page, "heal.serve_members")).toContain('aria-pressed="true"');
    expect(block(page, "heal.code_drafts")).toContain('aria-pressed="false"');
    expect(block(page, "heal.notify")).toContain("does nothing on Linux");
    // Before the settings are read the anchors are there and nothing claims a value.
    const unread = consents({ settings: null });
    for (const key of keys) expect(unread).toContain(`id="${key}"`);
    expect(unread).not.toContain("<input");
    expect(ROWS).toHaveLength(7);
  });

  it("is read-only in a paired session and says why; loopback writes", () => {
    const paired = consents({ loopback: false });
    expect(enabled(paired)).toEqual([]);
    expect(paired).toContain("Read-only here");
    expect(paired).toContain("not from a paired device");
    expect(enabled(consents({ loopback: undefined }))).toEqual([]);
    expect(enabled(consents()).length).toBeGreaterThan(10);
    expect(consents()).not.toContain("Read-only here");
    expect(settingsProblem(new ApiError({ type: "about:blank", title: "x", status: 403, code: "loopback_only" }))).toContain("on the node itself");
  });

  it("a widening shows the node's consent text first; a no writes nothing, a yes echoes its hash", async () => {
    const m = mock();
    const sent: (string | undefined)[] = [];
    let seen = "";
    const adapter = {
      patchSettings: async (p: Parameters<typeof m.patchSettings>[0]) => {
        sent.push(p.accept_warning);
        return m.patchSettings(p);
      },
    };
    const answering =
      (yes: boolean): Attempter =>
      (call) =>
        runConsent(call, async (c) => {
          seen = html(h(ConsentPanel, { consent: c, onConfirm: () => undefined, onCancel: () => undefined }));
          return yes;
        });
    expect(await changeSetting(answering(false), adapter, { "heal.ask_hub": true })).toBeNull();
    expect(seen).toContain("Stand-in heal_delegate consent for ffffffff.");
    expect(sent).toEqual([undefined]);
    expect(m.settings()["heal.ask_hub"]).toBe(false);
    expect((await changeSetting(answering(true), adapter, { "heal.ask_hub": true }))?.["heal.ask_hub"]).toBe(true);
    expect(sent).toEqual([undefined, undefined, CONSENT_HASHES.heal_delegate]);
    await expect(changeSetting(answering(true), adapter, { "heal.serve_members": true })).rejects.toMatchObject({ code: "needs_hub" });
  });
});

describe("the drafts in Fixes (§14.1, §9 item 1)", () => {
  const source = (m: ReturnType<typeof mock>, calls: string[], failPr = false) => async () => ({
    draftMbox: async (id: string, n?: boolean) => {
      calls.push(`mbox ${n}`);
      return m.draftMbox(id, n);
    },
    draftPr: async (id: string, n?: boolean) => {
      calls.push(`pr ${n}`);
      if (failPr) throw new Error("no");
      return m.draftPr(id, n);
    },
  });

  it("fetches both files before either is given, the mbox once a rendering, and never gives the other state's", async () => {
    const m = mock();
    const d = m.control.addDraft();
    const calls: string[] = [];
    const f = draftFetcher(source(m, calls), d.id);
    expect(f.files(false)).toBeNull();
    const both = Promise.all([f.fetch(false), f.fetch(false)]);
    expect(f.files(false)).toBeNull();
    await both;
    await f.fetch(false);
    expect(calls).toEqual(["pr false", "mbox false"]);
    expect(f.files(false)).toMatchObject({ mbox: expect.stringContaining("Subject: [PATCH]"), pr: expect.stringContaining(d.id) });
    expect(f.files(true)).toBeNull();
    await f.fetch(true);
    expect(f.files(true)!.mbox).toContain("9".repeat(64));
    expect(f.files(false)!.mbox).not.toContain("9".repeat(64));
  });

  it("a failed PR.md fetch exports nothing and leaves nothing to save", async () => {
    const m = mock();
    const d = m.control.addDraft();
    const calls: string[] = [];
    const f = draftFetcher(source(m, calls, true), d.id);
    await expect(f.fetch(false)).rejects.toThrow("no");
    expect(f.files(false)).toBeNull();
    expect(calls).toEqual(["pr false"]);
    expect(m.drafts().drafts[0]!.state).toBe("open");
  });

  it("warns before the fetch, lists newest first once each, and never calls a closed store empty", async () => {
    const panel = (state: "open" | "exported") => html(h(DraftPanel, { draft: { id: "dft-0123456789ab", state }, includeNodeId: false, files: null, busy: false, problem: null, onShow: () => undefined, onIncludeNodeId: () => undefined }));
    expect(panel("open").indexOf(EXPORT_WARNING)).toBeGreaterThan(-1);
    expect(panel("open").indexOf(EXPORT_WARNING)).toBeLessThan(panel("open").indexOf("Show the two files"));
    expect(panel("exported")).not.toContain(EXPORT_WARNING);
    const m = mock();
    const a = m.control.addDraft({ title: "first <b>" });
    const b = m.control.addDraft({ title: "second" });
    const paged = async (q: Parameters<typeof m.drafts>[0]) => {
      const page = m.drafts({ ...q, limit: 1 });
      // The first row is exported between the two pages, so it comes again with a later seq.
      if (q?.after_seq === undefined) m.draftMbox(a.id);
      return page;
    };
    const list = await listAllDrafts({ drafts: paged });
    expect(list.map((d) => [d.id, d.state])).toEqual([[a.id, "exported"], [b.id, "open"]]);
    const page = html(h(DraftsView, { drafts: list, problem: null, onExported: () => undefined }));
    expect(page).toContain("first <b>");
    expect(page.match(/data-testid="draft-row"/g)).toHaveLength(2);
    const closed = html(h(DraftsView, { drafts: null, problem: "The repairs store is unavailable.", onExported: () => undefined }));
    expect(closed).toContain("could not be read");
    expect(closed).not.toContain("No draft is held");
    expect(view()).toContain('data-testid="drafts"');
  });
});

describe("what the drafts' and the switches' wiring keeps (§9 item 1, §17.1)", () => {
  const files = (m: ReturnType<typeof mock>, lose = false) => async () => ({
    draftMbox: async (id: string, n?: boolean) => {
      const text = m.draftMbox(id, n);
      if (lose) throw new Error("the answer was lost");
      return text;
    },
    draftPr: async (id: string, n?: boolean) => m.draftPr(id, n),
  });
  const settle = () => new Promise((r) => setTimeout(r, 0));

  it("the node id tick is read before the button that exports", () => {
    const page = html(h(DraftPanel, { draft: { id: "dft-0123456789ab", state: "open" }, includeNodeId: false, files: null, busy: false, problem: null, onShow: () => undefined, onIncludeNodeId: () => undefined }));
    expect(page.indexOf('type="checkbox"')).toBeGreaterThan(-1);
    expect(page.indexOf('type="checkbox"')).toBeLessThan(page.indexOf(EXPORT_WARNING));
    expect(page.indexOf('type="checkbox"')).toBeLessThan(page.indexOf("Show the two files"));
  });

  it("a tick change leaves nothing of the other state to save", async () => {
    const m = mock();
    const row = draftRow(draftFetcher(files(m), m.control.addDraft().id), { exported: () => undefined, changed: () => undefined });
    await row.show();
    expect(row.view().files).not.toBeNull();
    row.tick(true);
    expect(row.view()).toMatchObject({ includeNodeId: true, files: null });
    await row.show();
    expect(row.view().files!.mbox).toContain("9".repeat(64));
  });

  it("the list is read again when the mbox answer is lost after the node marked the draft", async () => {
    const m = mock();
    let reads = 0;
    const row = draftRow(draftFetcher(files(m, true), m.control.addDraft().id), { exported: () => void reads++, changed: () => undefined });
    await row.show();
    expect(m.drafts().drafts[0]!.state).toBe("exported");
    expect(reads).toBe(1);
    expect(row.view()).toMatchObject({ files: null, busy: false });
    expect(row.view().problem).not.toBeNull();
  });

  it("an export does not move the row, and a new draft goes on top", async () => {
    const m = mock();
    const a = m.control.addDraft();
    const b = m.control.addDraft();
    let seen: string[] = [];
    const reload = draftsReader(async () => ({ drafts: async (q) => m.drafts(q) }), (l) => void (seen = (l ?? []).map((d) => d.id)));
    reload();
    await settle();
    expect(seen).toEqual([b.id, a.id]);
    m.draftMbox(a.id);
    reload();
    await settle();
    expect(seen).toEqual([b.id, a.id]);
    const c = m.control.addDraft();
    reload();
    await settle();
    expect(seen).toEqual([c.id, b.id, a.id]);
  });

  it("a file's shown text is worked out once, not on every render", () => {
    const held = { mbox: "first", pr: "# PR" };
    const page = () => html(h(DraftScreen, { id: "dft-0123456789ab", includeNodeId: false, files: held, onIncludeNodeId: () => undefined }));
    expect(page()).toContain("first</pre>");
    held.mbox = "second";
    expect(page()).toContain("first</pre>");
  });

  it("a switch never moves ahead of the node, a second change waits, and a refused one leaves the node's value", async () => {
    const m = mock();
    let release: () => void = () => undefined;
    let patches = 0;
    let state: ConsentsState | undefined;
    const c = consentsController(
      async () => ({
        settings: async () => m.settings(),
        patchSettings: async (p) => {
          patches++;
          await new Promise<void>((r) => (release = r));
          return m.patchSettings(p);
        },
      }),
      (call) => runConsent(call, async () => true),
      (s) => void (state = s),
    );
    await c.read();
    const refused = c.change({ "heal.serve_members": true }, () => undefined);
    await settle();
    expect(state).toMatchObject({ busy: true, settings: { "heal.serve_members": false } });
    await c.change({ "heal.notify": "transitions" }, () => undefined);
    expect(patches).toBe(1);
    release();
    await refused;
    expect(state).toMatchObject({ busy: false, settings: { "heal.serve_members": false }, last: { key: "heal.serve_members" } });
    expect(state!.last!.problem).not.toBeNull();
  });

  it("a read that started before a write does not put the older value back", async () => {
    const m = mock();
    const old = m.settings();
    let release: () => void = () => undefined;
    let state: ConsentsState | undefined;
    let reads = 0;
    const c = consentsController(
      async () => ({
        settings: async () => {
          if (reads++ > 0) return m.settings();
          await new Promise<void>((r) => (release = r));
          return old;
        },
        patchSettings: async (p) => m.patchSettings(p),
      }),
      (call) => runConsent(call, async () => true),
      (s) => void (state = s),
    );
    const slow = c.read();
    await settle();
    await c.change({ "heal.notify": "transitions" }, () => undefined);
    release();
    await slow;
    expect(state!.settings!["heal.notify"]).toBe("transitions");
  });
});

describe("Playbooks and Audit (§14.1)", () => {
  it("say what was refused and why, and list the audit newest first after walking every page", async () => {
    const m = mock();
    const books = html(h(PlaybooksView, { list: m.playbooks().playbooks, failed: false }));
    expect(books).toContain("loaded");
    expect(books).toContain("refused: unsupported grammar 2, needs release newer than 2026.12.0");
    m.control.audit({ kind: "proposed", proposal_id: "p1" });
    m.control.audit({ kind: "kept", probe_result: "pass", confirmer: "human" as never });
    const entries = await listAllAudit({ audit: async (q) => m.audit({ ...q, limit: 1 }) });
    const page = html(h(AuditView, { entries, failed: false }));
    expect(page.match(/data-testid="audit-row"/g)).toHaveLength(2);
    expect(page.indexOf("kept")).toBeLessThan(page.indexOf("proposed"));
    expect(page).toContain("probe pass · confirmed by human");
    expect(html(h(AuditView, { entries: null, failed: true }))).toContain("could not be read");
    expect(view()).toContain("Playbooks");
    expect(view()).toContain("Audit");
  });

  it("are mounted, and so read, only once opened", () => {
    const page = view();
    expect(page).not.toContain('data-testid="playbooks"');
    expect(page).not.toContain('data-testid="audit"');
  });
});
