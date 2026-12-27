// Storage page, Publishing (os/8-storage/README.md §6.4, §7.5): the drafts not yet published, the hub's own published entries, Publish, and
// the first copy of a file from upstream, which writes a draft. A person's act from any signed-in session; a node without the hub role
// answers `needs_hub`. Drafts are read when the section opens, when a job ends and on "Read again" (`111 dataset add` may start
// no job); nothing here polls or times.
import { useEffect, useState, type FormEvent } from "react";
import { Button } from "../../../components/button";
import { Disclosure } from "../../../components/disclosure";
import { Input } from "../../../components/input";
import { Panel } from "../../../components/panel";
import { apiStore, getStorage } from "../../../lib/api";
import { formatBytes } from "../../../lib/api/bridge";
import { useStatus } from "../../../lib/api/hooks";
import type { StorageAdapter } from "../../../lib/api/storage";
import type { DatasetDraft, DatasetDraftRequest, DatasetEntry, DatasetPublishRequest, DatasetUsedBy } from "../../../lib/api/types";
import { problemText } from "../model";
import { Feedback, FEEDBACK } from "../row";
import { accepting, clip, useListing } from "../l8/datasets";
import type { StorageWrite } from "../l8/model";
import { Note, useStorageCall } from "../l8/space";

/** `<id>@<version>`: a draft's name, and how an entry to remove is ticked. */
const entryKey = (e: Pick<DatasetEntry, "id" | "version">): string => `${e.id}@${e.version}`;

/** What is ticked and still there, as the request of one Publish. */
export function publishRequest(drafts: readonly DatasetDraft[], published: readonly DatasetEntry[], add: ReadonlySet<string>, remove: ReadonlySet<string>): DatasetPublishRequest {
  return {
    drafts: drafts.filter((d) => add.has(d.draft)).map((d) => d.draft),
    remove: published.filter((e) => remove.has(entryKey(e))).map(({ id, version }) => ({ id, version })),
  };
}

export function publishQuestion(req: DatasetPublishRequest): string {
  const parts = [req.drafts.length > 0 ? `Publish ${req.drafts.length} new` : "", req.remove.length > 0 ? `remove ${req.remove.length} from the catalogue` : ""];
  return `${parts.filter(Boolean).join(" and ")}. Nodes that follow this hub see the new list`;
}

const USES: readonly DatasetUsedBy[] = ["map", "encyclopedia", "agent", "updates"];

export interface CopyForm {
  url: string;
  sha256: string;
  kind: "zim" | "pmtiles";
  id: string;
  name: string;
  version: string;
  licence: string;
  attribution: string;
  source_url: string;
  book: string;
  used_by: readonly DatasetUsedBy[];
}

export const EMPTY_COPY: CopyForm = { url: "", sha256: "", kind: "zim", id: "", name: "", version: "", licence: "", attribution: "", source_url: "", book: "", used_by: ["encyclopedia"] };

/** The first copy's request: trimmed, empty optional fields left out, `requires` and `book` only for a ZIM. The node validates. */
export function copyRequest(f: CopyForm): DatasetDraftRequest {
  const t = (s: string) => s.trim();
  const zim = f.kind === "zim";
  return {
    url: t(f.url),
    ...(t(f.sha256) ? { sha256: t(f.sha256).toLowerCase() } : {}),
    kind: f.kind,
    id: t(f.id),
    name: t(f.name),
    version: t(f.version),
    licence: t(f.licence),
    attribution: t(f.attribution),
    source_url: t(f.source_url),
    used_by: [...f.used_by],
    ...(zim ? { requires: "kiwix" as const } : {}),
    ...(zim && t(f.book) ? { book: t(f.book) } : {}),
  };
}

/** The first copy as a write, with the `dataset_fetch` (and, at a metered cap, `dataset_override`) round trip of a fetch. */
export const copying = (req: DatasetDraftRequest): StorageWrite =>
  accepting((s: StorageAdapter, a) =>
    s.createDatasetDraft({ ...req, ...(a.warning === undefined ? {} : { accept_warning: a.warning }), ...(a.override === undefined ? {} : { accept_override: a.override }) }),
  );

const FIELDS: ReadonlyArray<[Exclude<keyof CopyForm, "kind" | "used_by">, string]> = [
  ["url", "Upstream URL"],
  ["sha256", "Upstream sha256 (optional)"],
  ["id", "Id, lowercase"],
  ["name", "Name"],
  ["version", "Version"],
  ["licence", "Licence (SPDX)"],
  ["attribution", "Attribution"],
  ["source_url", "Source page URL"],
  ["book", "ZIM book name (optional)"],
];

function CopyFromUpstream({ onQueued }: { onQueued(): void }) {
  const [f, set] = useState(EMPTY_COPY);
  const call = useStorageCall();
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (call.busy) return;
    if (await call.run(copying(copyRequest(f)), "Queued. It is a draft once the file is copied and checked.")) {
      set(EMPTY_COPY);
      onQueued();
    }
  };
  return (
    <div className="border-t border-border p-4">
      <Disclosure summary="Copy a file from upstream (needs internet)">
        <form className="flex flex-col gap-2" onSubmit={(e) => void submit(e)} noValidate>
          <label className="font-mono text-xs text-muted-foreground">
            Kind{" "}
            <select
              className="border border-input bg-background px-2 py-2 text-foreground"
              value={f.kind}
              onChange={(e) => {
                const kind = e.target.value === "pmtiles" ? "pmtiles" : "zim";
                set({ ...f, kind, used_by: kind === "zim" ? ["encyclopedia"] : ["map"] });
              }}
            >
              <option value="zim">ZIM (encyclopedia)</option>
              <option value="pmtiles">PMTiles (map)</option>
            </select>
          </label>
          {FIELDS.filter(([k]) => k !== "book" || f.kind === "zim").map(([k, label]) => (
            <Input key={k} aria-label={label} placeholder={label} autoComplete="off" value={f[k]} onChange={(e) => set({ ...f, [k]: e.target.value })} />
          ))}
          <fieldset className="flex flex-wrap gap-3 font-mono text-xs text-muted-foreground">
            <legend>Used by</legend>
            {USES.map((u) => (
              <Tick key={u} label={u} checked={f.used_by.includes(u)} onChange={(on) => set({ ...f, used_by: USES.filter((x) => (x === u ? on : f.used_by.includes(x))) })} />
            ))}
          </fieldset>
          <div>
            <Button type="submit" size="sm" loading={call.busy}>
              Copy to a draft
            </Button>
          </div>
        </form>
        {call.out()}
      </Disclosure>
    </div>
  );
}

function Tick({ label, checked, onChange }: { label: string; checked: boolean; onChange(on: boolean): void }) {
  return (
    <label className="flex min-h-11 items-center gap-2">
      <input type="checkbox" checked={checked} onChange={(e) => onChange(e.target.checked)} />
      <span className="min-w-0 break-words">{label}</span>
    </label>
  );
}

const flip = (set: ReadonlySet<string>, key: string, on: boolean): Set<string> => {
  const next = new Set(set);
  if (on) next.add(key);
  else next.delete(key);
  return next;
};
const line = (e: DatasetEntry): string => `${clip(e.name)} ${clip(e.version, 40)}, ${formatBytes(e.size)}, ${clip(e.licence, 200)}`;

export interface PublishingViewProps {
  /** Null while unread. */
  drafts: readonly DatasetDraft[] | null;
  published: readonly DatasetEntry[];
  busy: boolean;
  onPublish(req: DatasetPublishRequest): void;
}

export function PublishingView({ drafts, published, busy, onPublish }: PublishingViewProps) {
  const [add, setAdd] = useState<ReadonlySet<string>>(new Set());
  const [remove, setRemove] = useState<ReadonlySet<string>>(new Set());
  const req = publishRequest(drafts ?? [], published, add, remove);
  const nothing = req.drafts.length === 0 && req.remove.length === 0;
  return (
    <div className={`flex flex-col gap-3 p-4 text-muted-foreground ${FEEDBACK}`}>
      {drafts === null ? null : drafts.length === 0 ? (
        <Note>No drafts. Copy a file from upstream below, or on the node's terminal: 111 dataset add.</Note>
      ) : (
        <fieldset>
          <legend className="text-foreground">Drafts</legend>
          {drafts.map((d) => (
            <Tick key={d.draft} label={line(d.entry)} checked={add.has(d.draft)} onChange={(on) => setAdd(flip(add, d.draft, on))} />
          ))}
        </fieldset>
      )}
      {published.length > 0 ? (
        <fieldset>
          <legend className="text-foreground">Published. Tick to remove from the catalogue</legend>
          {published.map((e) => (
            <Tick key={entryKey(e)} label={line(e)} checked={remove.has(entryKey(e))} onChange={(on) => setRemove(flip(remove, entryKey(e), on))} />
          ))}
        </fieldset>
      ) : null}
      <div>
        <Button
          size="sm"
          disabled={nothing}
          loading={busy}
          confirm={nothing ? undefined : publishQuestion(req)}
          onClick={() => {
            onPublish(req);
            // A tick is for one Publish: the same id@version listed again later must not come back ticked.
            setAdd(new Set());
            setRemove(new Set());
          }}
        >
          Publish
        </Button>
      </div>
    </div>
  );
}

export function PublishingSection() {
  const listing = useListing();
  const own = useStatus()?.node.node_id;
  const [drafts, setDrafts] = useState<DatasetDraft[] | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const call = useStorageCall();
  const read = () =>
    void getStorage()
      .then((s) => s.datasetDrafts())
      .then(
        (d) => {
          setDrafts(d.drafts);
          setFailed(null);
        },
        (e) => setFailed(problemText(e)),
      );
  // A first copy that ended has written its draft.
  const ended = listing?.jobs.filter((j) => j.state === "done").map((j) => j.id).join() ?? "";
  useEffect(read, [ended]);
  const reread = () => {
    read();
    void apiStore.refreshDatasets();
  };
  return (
    <Panel title="publishing" heading={2} flush>
      <PublishingView
        drafts={drafts}
        published={listing?.publishers.find((p) => p.node_id === own)?.entries ?? []}
        busy={call.busy}
        onPublish={(req) => void call.run((s) => s.publishDatasets(req), "Published.").then(reread)}
      />
      <div className="px-4 pb-4">
        <Feedback text={failed} problem />
        <Button size="sm" onClick={reread}>
          Read again
        </Button>
        {call.out()}
      </div>
      <CopyFromUpstream onQueued={reread} />
    </Panel>
  );
}
