import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { describe, expect, it } from "vitest";
import {
  CHAT_EVENT_NAMES,
  COMPONENT_STARTS,
  CONSENT_ACTIONS,
  FIXES_RECEIVE,
  FIXES_SEND,
  FIX_DIRECTIONS,
  DRAFT_CLASSES,
  DRAFT_STATES,
  FIX_SHOWN,
  FIX_SHOWN_AS,
  FIX_STATES,
  REPAIRS_AUTONOMY,
  REPAIRS_NOTIFY,
  DATASET_KINDS,
  DATASET_LOCATIONS,
  DATASET_STATES,
  DATASET_USED_BY,
  DEVICE_KINDS,
  DEVICE_STATES,
  ATTEMPT_CONFIRM_BY,
  ATTEMPT_STATES,
  AUDIT_KINDS,
  DEVICE_TRANSPORTS,
  EVENTS_EVENT_NAMES,
  EVIDENCE_TRANSPORTS,
  EXPORT_OFFER_CLASSES,
  INCIDENT_AGREEMENTS,
  INCIDENT_EVIDENCE_KINDS,
  INCIDENT_OUTCOMES,
  INCIDENT_SEVERITIES,
  INCIDENT_STATES,
  NEEDS_YOU_KINDS,
  REPAIRS_STORE_STATES,
  REPAIRS_VERDICTS,
  JOB_STATES,
  NEARBY_KINDS,
  PAIR_ROLES,
  PAIR_TLS,
  PAIR_VIAS,
  PROBLEM_CODES,
  CHANGE_UNDO_REASONS,
  PROPOSAL_KINDS,
  REGISTRY_ANSWERS,
  RELAY_GATEWAY_STATES,
  SERVICE_IDS,
  SERVICE_STATES,
  STORAGE_CLASS_IDS,
  STORAGE_INTEGRITY_STATES,
  STORAGE_KEEP_RULES,
  STORAGE_NODE_STATES,
  STORAGE_NOTICE_KINDS,
  STORAGE_STORES,
} from "../src/lib/api/types";
import { operations, schemas, sse } from "./contract.gen";

const root = resolve(__dirname, "..");

describe("generated types are fresh", () => {
  it("sse.gen.ts and contract.gen.ts match api/openapi.yaml (gen-sse.mjs --check)", () => {
    execFileSync(process.execPath, [join(root, "scripts/gen-sse.mjs"), "--check"], { cwd: root, stdio: "pipe" });
  });

  it("types.gen.ts matches a fresh openapi-typescript run", () => {
    const bin = join(root, "node_modules/.bin/openapi-typescript");
    expect(existsSync(bin), "openapi-typescript is not installed (pnpm install)").toBe(true);
    const dir = mkdtempSync(join(tmpdir(), "oas-"));
    try {
      const out = join(dir, "types.gen.ts");
      execFileSync(bin, [resolve(root, "../api/openapi.yaml"), "-o", out], { cwd: root, stdio: "pipe" });
      expect(readFileSync(out, "utf8")).toBe(readFileSync(join(root, "src/lib/api/types.gen.ts"), "utf8"));
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }, 30_000);
});

describe("runtime tuples mirror the contract", () => {
  it("event names include the devices frame", () => {
    expect([...EVENTS_EVENT_NAMES]).toContain("devices");
  });

  it("event names", () => {
    expect([...EVENTS_EVENT_NAMES]).toEqual(Object.keys(sse.events));
    expect([...CHAT_EVENT_NAMES]).toEqual(Object.keys(sse.chat));
  });

  it("enums", () => {
    expect([...SERVICE_IDS]).toEqual(schemas.ServiceId!.enum);
    expect([...SERVICE_STATES]).toEqual(schemas.ServiceState!.enum);
    expect([...DEVICE_KINDS]).toEqual(schemas.DeviceKind!.enum);
    expect([...DEVICE_STATES]).toEqual(schemas.DeviceState!.enum);
    expect([...DEVICE_TRANSPORTS]).toEqual(schemas.DeviceTransport!.enum);
    expect([...PROBLEM_CODES]).toEqual((schemas.Problem!.properties as { code: { enum: string[] } }).code.enum);
  });

  it("Layer 7 enums (the tuples gen-sse.mjs lists in ENUMS)", () => {
    const at = (name: string, ...path: string[]) => path.reduce((n: unknown, k) => (n as Record<string, unknown>)[k], schemas[name]!) as { enum: string[] };
    expect([...CONSENT_ACTIONS]).toEqual(at("ConsentRequired", "properties", "action").enum);
    expect([...NEARBY_KINDS]).toEqual(at("NearbySource", "properties", "kind").enum);
    expect([...PROPOSAL_KINDS]).toEqual(at("Proposal", "properties", "kind").enum);
    expect([...RELAY_GATEWAY_STATES]).toEqual(schemas.RelayGatewayState!.enum);
    expect([...PAIR_ROLES]).toEqual(schemas.PairRole!.enum);
    expect([...PAIR_VIAS]).toEqual(schemas.PairVia!.enum);
    expect([...PAIR_TLS]).toEqual(schemas.PairTls!.enum);
    expect([...REGISTRY_ANSWERS]).toEqual(schemas.RegistryAnswer!.enum);
    expect([...EVIDENCE_TRANSPORTS]).toEqual(schemas.NearbyEvidenceTransport!.enum);
  });

  it("the Layer 7 events are in the map and the tuple", () => {
    expect(sse.events.relay).toBe("SseRelay");
    expect(sse.events.registry).toBe("SseRegistry");
    expect([...EVENTS_EVENT_NAMES]).toContain("relay");
    expect([...EVENTS_EVENT_NAMES]).toContain("registry");
  });

  it("Layer 8 enums, part 1 (the tuples gen-sse.mjs lists in ENUMS)", () => {
    const at = (name: string, ...path: string[]) => path.reduce((n: unknown, k) => (n as Record<string, unknown>)[k], schemas[name]!) as { enum: unknown[] };
    expect([...STORAGE_CLASS_IDS]).toEqual(schemas.StorageClassId!.enum);
    expect([...STORAGE_STORES]).toEqual(schemas.StorageStore!.enum);
    expect([...STORAGE_NOTICE_KINDS]).toEqual(at("StorageNotice", "properties", "kind").enum);
    expect([...STORAGE_KEEP_RULES]).toEqual(at("StorageKeep", "properties", "rule").enum);
    expect([...STORAGE_INTEGRITY_STATES]).toEqual(schemas.StorageIntegrityState!.enum);
    expect([...STORAGE_NODE_STATES]).toEqual(at("StorageNodeState", "properties", "state").enum);
    expect([...EXPORT_OFFER_CLASSES]).toEqual(at("StorageExportOfferRequest", "properties", "class").enum);
  });

  it("the Layer 8 `storage` event is in the map and the tuple", () => {
    expect(sse.events.storage).toBe("SseStorage");
    expect([...EVENTS_EVENT_NAMES]).toContain("storage");
  });

  it("Layer 8 enums, part 2 (the dataset tuples gen-sse.mjs lists in ENUMS)", () => {
    expect([...DATASET_KINDS]).toEqual(schemas.DatasetKind!.enum);
    expect([...DATASET_STATES]).toEqual(["not_held", "partial", "present", "unverified", "disk_absent"]);
    expect([...DATASET_STATES]).toEqual(schemas.DatasetState!.enum);
    expect([...DATASET_LOCATIONS]).toEqual(["origin", "in_place", null]);
    expect([...DATASET_USED_BY]).toEqual(["map", "encyclopedia", "agent", "updates"]);
    const jobState = schemas.JobState as { anyOf: { enum?: unknown[]; pattern?: string }[] };
    expect([...JOB_STATES]).toEqual(jobState.anyOf[0]!.enum);
    // the closed part holds every state of §7.4, with `paused (metered link)` and `failed (source cannot resume)` among them
    expect([...JOB_STATES]).toEqual(expect.arrayContaining(["queued", "running", "paused (offline)", "paused (metered cap)", "paused (metered link)", "paused (disk low)", "paused (source busy)", "done", "failed (name mismatch)", "failed (source cannot resume)", "cancelled"]));
    expect([...COMPONENT_STARTS]).toEqual(["always", "on_demand"]);
  });

  it("the Layer 8 `dataset` event is in the map and the tuple, after `storage`", () => {
    expect(sse.events.dataset).toBe("SseDataset");
    expect([...EVENTS_EVENT_NAMES].slice(-3, -1)).toEqual(["storage", "dataset"]);
  });

  it("Layer 9 enums, part 1 (the tuples gen-sse.mjs lists in ENUMS)", () => {
    expect([...REPAIRS_VERDICTS]).toEqual(schemas.RepairsVerdict!.enum);
    expect([...NEEDS_YOU_KINDS]).toEqual(schemas.NeedsYouKind!.enum);
    expect([...REPAIRS_STORE_STATES]).toEqual(schemas.RepairsStoreState!.enum);
    expect([...INCIDENT_STATES]).toEqual(schemas.IncidentState!.enum);
    expect([...INCIDENT_OUTCOMES]).toEqual(schemas.IncidentOutcome!.enum);
    expect([...INCIDENT_SEVERITIES]).toEqual(schemas.IncidentSeverity!.enum);
    expect([...INCIDENT_EVIDENCE_KINDS]).toEqual(schemas.IncidentEvidenceKind!.enum);
    expect([...INCIDENT_AGREEMENTS]).toEqual(schemas.IncidentAgreement!.enum);
    expect([...ATTEMPT_STATES]).toEqual(schemas.AttemptState!.enum);
    expect([...ATTEMPT_CONFIRM_BY]).toEqual(schemas.AttemptConfirmBy!.enum);
    expect([...AUDIT_KINDS]).toEqual(schemas.AuditKind!.enum);
  });

  it("Layer 9 enums, part 4: the settings' and the fixes' tuples, and the three consents appended after `heal_remove`", () => {
    expect([...REPAIRS_AUTONOMY]).toEqual(["observe", "diagnose", "propose"]);
    expect([...FIXES_RECEIVE]).toEqual(["off", "home_hub", "paired_hubs", "named_contacts"]);
    expect([...FIXES_SEND]).toEqual(["off", "home_hub", "contacts"]);
    expect([...REPAIRS_NOTIFY]).toEqual(["transitions", "off"]);
    expect([...FIX_DIRECTIONS]).toEqual(["received", "sent"]);
    expect([...FIX_STATES]).toEqual(["undecided", "parked", "refused", "decided", "sent"]);
    expect([...FIX_SHOWN]).toEqual(["proposal", "does_not_apply_yet", "does_not_apply", "needs_later_release", "sent"]);
    expect([...FIX_SHOWN_AS]).toEqual(["action", "their_words"]);
    expect([...CONSENT_ACTIONS].slice(15)).toEqual(["heal_remove", "fix_send", "heal_delegate", "heal_serve"]);
  });

  it("Layer 9 enums, part 5: the draft's classes and states", () => {
    expect([...DRAFT_CLASSES]).toEqual(["code", "kb"]);
    expect([...DRAFT_STATES]).toEqual(["open", "exported"]);
  });

  it("the Layer 9 `incident` event is in the map and the tuple", () => {
    expect(sse.events.incident).toBe("SseIncident");
    expect([...EVENTS_EVENT_NAMES]).toContain("incident");
  });

  it("Layer 9 parts 0 and 2: `busy`, then `heal_full`, are appended to the Problem codes, and the posture and decision routes list it", () => {
    // by position: later rows append behind them
    expect(PROBLEM_CODES.slice(32, 34)).toEqual(["busy", "heal_full"]);
    const yaml = readFileSync(resolve(root, "../api/openapi.yaml"), "utf8");
    for (const path of ["/api/v1/transport/posture:", "/api/v1/proposals/{id}/decision:"]) {
      const at = yaml.indexOf(`\n  ${path}`);
      expect(at, path).toBeGreaterThan(0);
      const next = yaml.indexOf("\n  /api/", at + 1);
      const block = yaml.slice(at, next);
      const line = block.split("\n").find((l) => l.trimStart().startsWith('"409"'));
      expect(line, path).toBeDefined();
      expect(line).toMatch(/busy/);
      expect(line).toMatch(/att-/);
    }
    for (const id of ["patchTransportPosture", "decideProposal"] as const) {
      expect(operations[id]!.errors).toContain(409);
    }
  });

  it("Layer 9 part 3: the codes, `heal_remove` and the four kinds, each by position", () => {
    expect(PROBLEM_CODES.slice(34, 38)).toEqual(["nothing_to_undo", "changed_since", "confirm_window_closed", "refused"]);
    expect(CONSENT_ACTIONS[15]).toBe("heal_remove");
    expect(PROPOSAL_KINDS.slice(10, 14)).toEqual(["repair", "fix", "human_step", "kb_draft"]);
    expect([...CHANGE_UNDO_REASONS]).toEqual(["changed_since", "not_kept", "one_shot"]);
  });
});
