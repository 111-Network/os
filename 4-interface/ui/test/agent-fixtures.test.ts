// The agent <-> daemon drift gate (row N2). The stub daemons of 3-intelligence's tests answer the agent's tools with the files of
// 3-intelligence/crates/agent111/tests/fixtures/daemon/ (and tests/common/l8/, Layer 8's three), and the proposals those tests see the agent
// write are compared with the Proposal.<kind>.json files there. Here every file is held to api/openapi.yaml: required keys, types and closed
// words as test/helpers/validate.ts reads them, and no key the contract does not declare, so a stub that says more than 111d says fails too.
// What a test makes of a file before its stub answers it is held by the fixtures' own `set` and `off_contract`; that it uses them is held here.
import { readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { describe, expect, it } from "vitest";
import {
  actionSentence,
  parseDeviceBody,
  parseRelayBody,
  parseStorageBody,
  relayActionSentence,
  splitBridgeBody,
  storageActionSentence,
} from "../src/views/agent/proposal-body";
import { operations, schemas, type JsonSchema } from "./contract.gen";
import { resolveRef, validate, validateAgainst } from "./helpers/validate";

const REPO = resolve(__dirname, "../../..");
const AGENT = join(REPO, "3-intelligence/crates/agent111");
const DAEMON = join(AGENT, "tests/fixtures/daemon");
const L8 = join(AGENT, "tests/common/l8");
const src = (rel: string): string => readFileSync(join(AGENT, rel), "utf8");
const json = (dir: string, name: string): any => JSON.parse(readFileSync(join(dir, `${name}.json`), "utf8"));

const names = readdirSync(DAEMON)
  .filter((f) => f.endsWith(".json"))
  .map((f) => f.slice(0, -".json".length))
  .sort();
/** The tests whose stub daemons answer these files. */
const STUBS = ["daemon_tools", "layer6_tools", "layer7_tools", "task_engine", "chat_loop"];
const ops = operations as unknown as Record<string, { method: string; path: string; schema: JsonSchema; errors: number[] }>;

/** Every key of `value` that `schema` does not declare. An object the contract leaves open (`additionalProperties`, or no properties named) may hold any. */
function undeclared(value: unknown, schema: JsonSchema, path = "$"): string[] {
  if (typeof schema.$ref === "string") return undeclared(value, resolveRef(schema.$ref), path);
  const alts = (schema.oneOf ?? schema.anyOf) as JsonSchema[] | undefined;
  if (alts) {
    const found = alts.filter((s) => validate(value, s).length === 0).map((s) => undeclared(value, s, path));
    return found.find((f) => f.length === 0) ?? found[0] ?? [];
  }
  if (Array.isArray(value)) {
    return schema.items ? value.flatMap((v, i) => undeclared(v, schema.items as JsonSchema, `${path}[${i}]`)) : [];
  }
  if (typeof value !== "object" || value === null) return [];
  const props = schema.properties as Record<string, JsonSchema> | undefined;
  const rest = schema.additionalProperties as boolean | JsonSchema | undefined;
  return Object.entries(value).flatMap(([k, v]) => {
    if (props && Object.keys(props).includes(k)) return undeclared(v, props[k]!, `${path}.${k}`);
    if (typeof rest === "object") return [...validate(v, rest, `${path}.${k}`), ...undeclared(v, rest, `${path}.${k}`)];
    return rest === true || (!props && rest === undefined) ? [] : [`${path}: the contract has no "${k}"`];
  });
}
const strictly = (value: unknown, schema: JsonSchema): string[] => [...validate(value, schema), ...undeclared(value, schema)];
const ref = (name: string): JsonSchema => ({ $ref: `#/components/schemas/${name}` });

/** The one code 111d gives with a status, for the statuses the files have. */
const CODE: Record<number, string> = { 401: "unauthenticated", 404: "not_found" };

/** What a file is held to is in its name (`mod.rs` there), so no table beside it can go stale. */
function errorsOf(name: string, body: any): string[] {
  const [what, kase] = name.split(".") as [string, string | undefined];
  if (what === "health") return healthErrors(body);
  if (what === "Proposal") {
    // 111d serves the file as it is, with `decision` beside it (null while nobody decided).
    return [...strictly({ ...body, decision: null }, ref("Proposal")), ...(body.kind === kase ? [] : [`$.kind: ${body.kind}, not ${kase}`])];
  }
  if (what !== "Problem" && !ops[what]) return [`the contract has no operation ${what}`];
  if (what === "Problem" || /^\d{3}$/.test(kase ?? "")) {
    const wrong = body.status === Number(kase) ? [] : [`$.status: ${body.status}, not ${kase}`];
    if (body.code !== CODE[Number(kase)]) wrong.push(`$.code: ${body.code}, not ${CODE[Number(kase)]} (${kase})`);
    const known = what === "Problem" || ops[what]!.errors.includes(Number(kase)) ? [] : [`${what} never answers ${kase}`];
    return [...strictly(body, ref("Problem")), ...wrong, ...known];
  }
  return ops[what]!.method === "GET" ? strictly(body, ops[what]!.schema) : [`${what} is no read`];
}

/** `GET /health` is not in the contract: its body is `HealthBody` of 111d's own source. */
function healthErrors(body: any): string[] {
  const rust = readFileSync(join(REPO, "1-bootstrap/crates/node111/src/daemon/dashboard/routes.rs"), "utf8");
  const fields = (name: string): Record<string, string> => {
    const m = new RegExp(`struct ${name} \\{([^}]*)\\}`).exec(rust);
    if (!m) throw new Error(`routes.rs has no struct ${name}`);
    return Object.fromEntries([...m[1]!.matchAll(/^\s*(\w+): ([^,\n]+),$/gm)].map((f) => [f[1]!, f[2]!]));
  };
  const is: Record<string, string> = { u32: "number", bool: "boolean", "&'static str": "string", HealthComponents: "object" };
  const differ = (at: string, value: object, want: Record<string, string>): string[] => [
    ...Object.keys(value).filter((k) => !want[k]).map((k) => `${at}: 111d has no "${k}"`),
    ...Object.entries(want)
      .filter(([k, t]) => typeof (value as any)[k] !== is[t])
      .map(([k, t]) => `${at}.${k}: not ${t}`),
  ];
  return [...differ("$", body, fields("HealthBody")), ...differ("$.components", body.components, fields("HealthComponents"))];
}

/** Lists whose rows a stub also answers one by one (`fixtures::row`): the read of one record, and the list it comes from. */
const ROWS: Record<string, [list: string, key: string]> = {
  getContact: ["listContacts", "contacts"],
  getDevice: ["listDevices", "devices"],
  getRepairIncident: ["listRepairIncidents", "incidents"],
};
/** Layer 8's three files, by operation. */
const L8_FILES: Record<string, string> = { getStorage: "storage", listDatasets: "datasets", searchDatasets: "search" };

describe("what the agent's stub daemons answer", () => {
  it.each(names)("%s.json holds to the contract", (name) => {
    expect(errorsOf(name, json(DAEMON, name))).toEqual([]);
  });

  it.each(Object.entries(L8_FILES))("%s: common/l8/%s.json holds to the contract", (op, file) => {
    expect(strictly(json(L8, file), ops[op]!.schema)).toEqual([]);
  });

  it.each(Object.entries(ROWS))("%s: every row of %s holds to it", (op, [list, key]) => {
    for (const row of json(DAEMON, list)[key]) expect(strictly(row, ops[op]!.schema)).toEqual([]);
  });

  it("is on disk only when a stub names it", () => {
    const stubs = STUBS.map((t) => src(`tests/${t}.rs`)).join("\n");
    expect(names.filter((n) => !stubs.includes(`"${n}"`))).toEqual([]);
  });

  it("is changed only through set and off_contract, and typed by hand only to be refused", () => {
    const read = (of: string[]) => of.map((t) => src(`tests/${t}.rs`)).join("\n");
    const stubs = read(STUBS);
    expect(stubs.match(/^ *[\w.()]+(\[[^\]]+\])+ =[^=].*/gm) ?? []).toEqual([]);
    // What a stub sends by itself: a body too long, one that is no JSON, an object its tool cannot use; the last is the model's stub, not 111d's.
    const sent = /respond\(\s*\w+,\s*200,\s*"OK",\s*"application\/json",\s*(.*)/g;
    expect([...stubs.matchAll(sent)].map((m) => m[1])).toEqual([
      "&big);",
      '"not json"),',
      '&json!({"schema": 1, "carrier": {"token": SECRET}}).to_string(),',
      'r#"{"status":"ok"}"#);',
    ]);
    // Each lacks what its tool cannot do without: "unusable body" is the answer those two tests want. (Elsewhere a schema is the agent's own.)
    expect(read(STUBS.filter((t) => t.endsWith("_tools"))).match(/json!\(\{\s*"schema"[^]*?\}\)/g)).toEqual([
      'json!({"schema": 1})',
      'json!({"schema": 1, "publishers": []})',
      'json!({"schema": 1, "format": "opensearch-xml"})',
      'json!({"schema": 1, "carrier": {"token": SECRET}})',
    ]);
  });

  it("covers every route the agent's tools read", () => {
    const code = src("src/tools.rs").split("#[cfg(test)]")[0]!;
    const shape = (p: string) => p.split("?")[0]!.replace(/\{[^}]*\}/g, "{}");
    const read = new Set([...code.matchAll(/"(\/[a-z][^"\s]*)"/g)].map((m) => shape(m[1]!)));
    expect(read.size).toBeGreaterThan(15);
    const without: string[] = [];
    for (const path of read) {
      const op = Object.keys(ops).find((o) => ops[o]!.method === "GET" && shape(ops[o]!.path) === `/api/v1${path}`);
      expect(op, `the contract has no GET ${path}`).toBeDefined();
      const has = names.some((n) => n === op || (n.startsWith(`${op}.`) && !/\.\d{3}$/.test(n)));
      if (!has && !ROWS[op!] && !L8_FILES[op!]) without.push(op!);
    }
    expect(without).toEqual([]);
  });
});

describe("what the agent proposes", () => {
  const filed = names.filter((n) => n.startsWith("Proposal.")).map((n) => n.slice("Proposal.".length));

  it("has a file for each kind its source writes, and each is a kind 111d and the contract take", () => {
    const tools = src("src/tools.rs");
    const written = [
      ...[...tools.matchAll(/_PROPOSAL_KIND: &str = "(\w+)"/g)].map((m) => m[1]!),
      ...[...tools.matchAll(/\.save_proposal\([^;"]*"(\w+)"/g)].map((m) => m[1]!),
      ...[...src("src/tasks.rs").matchAll(/TaskKind::\w+ => "(\w+)"/g)].map((m) => m[1]!),
    ];
    expect(written).toContain("chat");
    expect(filed).toEqual([...new Set(written)].sort());
    const rust = readFileSync(join(REPO, "1-bootstrap/crates/node111/src/daemon/dashboard/api_v1/proposals.rs"), "utf8");
    const taken = [.../pub const KINDS: \[&str; \d+\] = \[([^\]]*)\]/.exec(rust)![1]!.matchAll(/"(\w+)"/g)].map((m) => m[1]!);
    expect(filed.filter((k) => !taken.includes(k))).toEqual([]);
    const kinds = (schemas.Proposal!.properties as Record<string, JsonSchema>).kind!.enum as string[];
    expect(taken.filter((k) => !kinds.includes(k))).toEqual([]);
  });

  it.each([
    ["device", parseDeviceBody, actionSentence],
    ["relay", parseRelayBody, relayActionSentence],
    ["storage", parseStorageBody, storageActionSentence],
  ] as const)("%s: the card reads the body and knows each action", (kind, parse, sentence) => {
    const body = parse(json(DAEMON, `Proposal.${kind}`).body);
    expect(body?.why).toMatch(/\S/);
    const titles = body!.actions.map((a) => sentence(a).title);
    expect(titles.length).toBeGreaterThan(0);
    for (const t of titles) expect(t).not.toContain("unknown action");
  });

  it.each(["bridge_message", "bridge_edge"])("%s: the card finds the conversations and the text", (kind) => {
    const { header, text } = splitBridgeBody(json(DAEMON, `Proposal.${kind}`).body);
    expect(header).toHaveLength(2);
    for (const line of header) expect(validateAgainst("ForeignConversationId", line.split(": ")[1])).toEqual([]);
    expect(text).toMatch(/\S/);
  });
});

describe("the gate has teeth", () => {
  const changed = (name: string, change: (v: any) => void): string[] => {
    const v = json(DAEMON, name);
    change(v);
    return errorsOf(name, v);
  };
  it.each([
    ["a key renamed", "getFabric", (v: any) => { v.hub.reached = v.hub.reachable; delete v.hub.reachable; }, "reachable"],
    ["a key the contract does not have", "listThreads", (v: any) => { v.threads[0].last.from = "x"; }, 'no "from"'],
    ["a word outside a closed vocabulary", "listNetworks", (v: any) => { v.networks[0].caps.kinds.push("evil kind"); }, "evil kind"],
    ["a kind no 111d takes", "Proposal.device", (v: any) => { v.kind = "devices"; }, "devices"],
    ["a refusal the operation never makes", "getThread.404", (v: any) => { v.status = 409; }, "409"],
    ["a refusal with another status's code", "getDevice.404", (v: any) => { v.code = "unauthenticated"; }, "not not_found"],
    ["a health key 111d does not send", "health", (v: any) => { v.marker = "x"; }, 'no "marker"'],
  ] as const)("%s is refused", (_what, name, change, says) => {
    expect(changed(name, () => {})).toEqual([]);
    expect(changed(name, change).join("\n")).toContain(says);
  });
  it("a file named for no operation is refused", () => {
    expect(errorsOf("getNothing", {})).toEqual(["the contract has no operation getNothing"]);
    expect(errorsOf("listContacts.404", { type: "about:blank", title: "t", status: 404, code: "not_found" })).toEqual(["listContacts never answers 404"]);
  });
});
