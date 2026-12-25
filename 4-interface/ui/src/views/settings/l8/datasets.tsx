// Storage page, Datasets (os/8-storage/README.md §5.4, §7.4-§7.9, §12.4, §15.4): the trusted publishers' catalogues, what this node
// holds, the jobs, and who is followed. Every publisher string is foreign (§16.2): cleaned, bounded, text only, never Markdown or a link.
// Opening the view asks the sources once; nothing here polls or times.
import { useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { Badge } from "../../../components/badge";
import { Button } from "../../../components/button";
import { Empty } from "../../../components/empty";
import { Input } from "../../../components/input";
import { Panel } from "../../../components/panel";
import { apiStore } from "../../../lib/api";
import { formatBytes } from "../../../lib/api/bridge";
import { cleanPeerText } from "../../../lib/api/messages";
import { datasetKey, holdingOf, jobEnded, jobPaused, jobPercent, type DatasetAccept, type DatasetRef, type StorageAdapter } from "../../../lib/api/storage";
import type { DatasetEntry, DatasetsListing, Holding, Job, Publisher, StorageSettings, StorageSettingsPatch } from "../../../lib/api/types";
import { FEEDBACK } from "../row";
import type { StorageWrite } from "./model";
import { Note, OffNode, useStorageCall } from "./space";

/** A foreign string as shown: no control or bidi characters, at most `max` long. */
export const clip = (text: string, max = 120): string => {
  const t = cleanPeerText(text);
  return t.length > max ? `${t.slice(0, max)}…` : t;
};
export const shortId = (node: string): string => clip(node, 16).slice(0, 16);

export function useListing(): DatasetsListing | null {
  const get = () => apiStore.getState().datasets;
  return useSyncExternalStore(apiStore.subscribe, get, get);
}

/** The entry a holding or a job names, while its catalogue still lists it. */
export const entryFor = (l: DatasetsListing, publisher: string, id: string, version: string): DatasetEntry | undefined =>
  l.publishers.find((p) => p.node_id === publisher)?.entries.find((e) => e.id === id && e.version === version);

/** §7.9: the held versions this entry would replace: it is the newest listed of its id, and another version is held. */
export function replaces(l: DatasetsListing, p: Publisher, e: DatasetEntry): Holding[] {
  if (p.entries.some((x) => x.id === e.id && x.seq > e.seq)) return [];
  return l.holdings.filter((h) => h.publisher === p.node_id && h.id === e.id && h.version !== e.version && h.state !== "partial" && (entryFor(l, p.node_id, h.id, h.version)?.seq ?? 0) < e.seq);
}

export interface Refresh {
  next: DatasetRef;
  old: DatasetRef[];
}

/** §7.9: what a Refresh asks first: what is fetched, what goes once it is held, and the bytes that frees. */
export const refreshQuestion = (e: DatasetEntry, old: readonly Holding[]): string =>
  `Fetch ${clip(e.version, 40)} (${formatBytes(e.size)}). Once it is held, remove ${old.map((h) => clip(h.version, 40)).join(", ")}, freeing up to ${formatBytes(old.reduce((n, h) => n + h.bytes, 0))}`;

/**
 * The old versions whose replacement is now held, and only on the refresh's own job ending `done`. A job that ended otherwise is forgotten;
 * one the listing no longer names removes nothing, whoever fetched that version since: the old one stays.
 */
export function refreshDue(l: DatasetsListing, pending: Map<string, Refresh>): DatasetRef[] {
  const due: DatasetRef[] = [];
  for (const [job, r] of pending) {
    const state = l.jobs.find((j) => j.id === job)?.state;
    if (state === undefined || !jobEnded(state)) continue;
    if (state === "done") {
      if (holdingOf(l.holdings, r.next.publisher, r.next)?.state !== "present") continue;
      due.push(...r.old);
    }
    pending.delete(job);
  }
  return due;
}
// Accepted refreshes by job id, for as long as the page is loaded. Lost on a reload: the old version then simply stays.
const refreshes = new Map<string, Refresh>();

/** The consent round trip of a fetch or a resume: each confirmed text's hash is kept under its own name (§7.7, §7.8). */
export function accepting(call: (storage: StorageAdapter, accept: DatasetAccept) => Promise<unknown>): StorageWrite {
  const accept: DatasetAccept = {};
  return (storage, hash, consent) => {
    if (consent) accept[consent.action === "dataset_override" ? "override" : "warning"] = hash;
    return call(storage, accept);
  };
}

/** The fetch of a Get or a Refresh: an accepted Refresh is remembered by its job, with what goes once the new version is held. */
export const fetching = (ref: DatasetRef, old: readonly Holding[], pending: Map<string, Refresh>): StorageWrite =>
  accepting(async (s, accept) => {
    const job = await s.fetchDataset(ref, accept);
    if (old.length > 0) pending.set(job.id, { next: ref, old: old.map(({ publisher, id, version }) => ({ publisher, id, version })) });
  });

/** The write that removes what a finished Refresh replaced, or null while nothing is due. */
export function removeReplaced(l: DatasetsListing, pending: Map<string, Refresh>): StorageWrite | null {
  const due = refreshDue(l, pending);
  if (due.length === 0) return null;
  return async (s) => {
    for (const r of due) await s.removeDataset(r);
  };
}

/** `follow` and `sources` replace what was there (contract): an edit is built on the node's settings as read now, and refused without them. */
export const editing =
  (change: (now: StorageSettings) => StorageSettingsPatch): StorageWrite =>
  async (s, hash) => {
    const now = (await s.status()).settings;
    if (!now) throw new Error("The node could not read its settings, so nothing was changed.");
    await s.patchSettings(change(now), hash);
  };

/** §12.4: opening the view sends one check, however often its effect runs. */
export function viewOpened(sent: { current: boolean }, check: () => void): void {
  if (sent.current) return;
  sent.current = true;
  check();
}

const STATE_WORD: Record<DatasetEntry["state"], string> = {
  not_held: "not held",
  partial: "on its way",
  present: "held",
  unverified: "held, not verified: not served until it is checked again",
  disk_absent: "its disk is not attached",
};

const Meta = ({ children }: { children: ReactNode }) => <p className={`break-words text-muted-foreground ${FEEDBACK}`}>{children}</p>;
const Chips = ({ used }: { used: readonly string[] }) => (
  <>
    {used.map((u) => (
      <Badge key={u} className="ml-2">
        {clip(u, 20)}
      </Badge>
    ))}
  </>
);
const Title = ({ name, version }: { name: string; version: string }) => (
  <p className="break-words font-mono text-xs text-foreground">
    {clip(name)} <span className="text-muted-foreground">{clip(version, 40)}</span>
  </p>
);
const reread = () => void apiStore.refreshDatasets();

function RemoveButton({ target, name, bytes, call }: { target: DatasetRef; name: string; bytes: number; call: ReturnType<typeof useStorageCall> }) {
  return (
    <Button
      size="sm"
      variant="destructive"
      loading={call.busy}
      confirm={`Remove ${clip(name)} ${clip(target.version, 40)}, freeing up to ${formatBytes(bytes)}`}
      onClick={() => void call.run((s) => s.removeDataset(target), "Removed.").then(reread)}
    >
      Remove
    </Button>
  );
}

function EntryRow({ listing, publisher, entry }: { listing: DatasetsListing; publisher: Publisher; entry: DatasetEntry }) {
  const call = useStorageCall();
  const ref = { publisher: publisher.node_id, id: entry.id, version: entry.version };
  const holding = holdingOf(listing.holdings, publisher.node_id, entry);
  const old = entry.state === "not_held" ? replaces(listing, publisher, entry) : [];
  const busy = listing.jobs.some((j) => !jobEnded(j.state) && j.publisher === ref.publisher && j.entry === ref.id && j.version === ref.version);
  const get = () => void call.run(fetching(ref, old, refreshes), "Queued.").then(reread);
  return (
    <li className="flex flex-col gap-2 border-t border-border py-3" data-entry={datasetKey(ref)}>
      <Title name={entry.name} version={entry.version} />
      <Meta>
        {formatBytes(entry.size)} · {clip(entry.licence, 200)}
        {entry.non_commercial ? " · non-commercial" : ""} · {STATE_WORD[entry.state]}
        <Chips used={entry.used_by} />
      </Meta>
      <div className="flex flex-wrap gap-2">
        {entry.state === "not_held" && !busy ? (
          <Button
            size="sm"
            loading={call.busy}
            confirm={old.length > 0 ? refreshQuestion(entry, old) : undefined}
            onClick={get}
          >
            {old.length > 0 ? "Refresh" : "Get"}
          </Button>
        ) : null}
        {holding && holding.state !== "partial" ? <RemoveButton target={ref} name={entry.name} bytes={holding.bytes} call={call} /> : null}
      </div>
      {call.out()}
    </li>
  );
}

/** A holding its catalogue no longer lists: it can still be removed. */
function UnlistedRow({ holding }: { holding: Holding }) {
  const call = useStorageCall();
  return (
    <li className="flex flex-col gap-2 border-t border-border py-3">
      <Title name={holding.id} version={holding.version} />
      <Meta>
        {formatBytes(holding.bytes)} · no longer listed · from {shortId(holding.publisher)}
        <Chips used={holding.used_by} />
      </Meta>
      <div>
        <RemoveButton target={holding} name={holding.id} bytes={holding.bytes} call={call} />
      </div>
      {call.out()}
    </li>
  );
}

export function JobRow({ listing, job }: { listing: DatasetsListing; job: Job }) {
  const call = useStorageCall();
  const pct = jobPercent(job);
  const m = job.metered;
  return (
    <li className="flex flex-col gap-2 border-t border-border py-3" data-job={job.id}>
      <Title name={entryFor(listing, job.publisher, job.entry, job.version)?.name ?? job.entry} version={job.version} />
      <p className="font-mono text-xs text-foreground">
        {clip(job.state, 100)} · {formatBytes(job.done_bytes)} of {formatBytes(job.total_bytes)} ({pct}%)
      </p>
      <div role="progressbar" aria-label="Fetched" aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct} className="h-1 w-full border border-border">
        <div className="h-full bg-foreground" style={{ width: `${pct}%` }} />
      </div>
      {job.source === null ? null : <Meta>From {clip(job.source, 512)}</Meta>}
      {m ? (
        <Meta>
          Metered link {clip(m.match.iface ?? m.match.ssid ?? "", 64)}, daily cap {formatBytes(m.cap)}
          {m.days === null ? "" : `, about ${m.days} ${m.days === 1 ? "day" : "days"}`}.
        </Meta>
      ) : null}
      {job.override_bytes > 0 ? <Meta>{formatBytes(job.override_bytes)} fetched past the cap.</Meta> : null}
      {jobEnded(job.state) ? null : (
        <div className="flex flex-wrap gap-2">
          {jobPaused(job.state) ? (
            <Button size="sm" loading={call.busy} onClick={() => void call.run(accepting((s, a) => s.resumeDatasetJob(job.id, a)), "Resumed.").then(reread)}>
              Resume
            </Button>
          ) : null}
          <Button size="sm" variant="destructive" loading={call.busy} confirm="Cancel and delete what was fetched" onClick={() => void call.run((s) => s.cancelDatasetJob(job.id), "Cancelled.").then(reread)}>
            Cancel job
          </Button>
        </div>
      )}
      {call.out()}
    </li>
  );
}

/** One text field with its button, for who is followed and where from. */
function Field({ label, initial, action, busy, onSave }: { label: string; initial: string; action: string; busy: boolean; onSave(text: string): void }) {
  const [draft, setDraft] = useState(initial);
  return (
    <form
      className="flex flex-wrap items-center gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        onSave(draft.trim());
      }}
    >
      <Input aria-label={label} placeholder={label} value={draft} autoComplete="off" onChange={(e) => setDraft(e.target.value)} />
      <Button type="submit" size="sm" loading={busy}>
        {action}
      </Button>
    </form>
  );
}

function PublisherBlock({ listing, publisher: p, settings, loopback }: { listing: DatasetsListing; publisher: Publisher; settings: StorageSettings | undefined; loopback: boolean }) {
  const call = useStorageCall();
  const save = (change: Parameters<typeof editing>[0]) => void call.run(editing(change), "Saved.").then(reread);
  return (
    <div className="border-b border-border p-4" data-publisher={p.node_id}>
      <h3 className="break-words font-mono text-xs uppercase tracking-widest text-foreground">
        {clip(p.label, 80)} ({shortId(p.node_id)}){p.home ? " · your home hub" : ""}
      </h3>
      <Meta>{p.seq > 0 ? `Newest catalogue seen: seq ${p.seq}${p.source === null ? ", imported" : ` from ${clip(p.source, 512)}`}` : "No catalogue yet."}</Meta>
      {p.skipped > 0 ? <Meta>{p.skipped === 1 ? "1 entry needs" : `${p.skipped} entries need`} a newer 111.</Meta> : null}
      {p.sources.map((u) => (
        <Meta key={u}>Source: {clip(u, 512)}</Meta>
      ))}
      {loopback && settings ? (
        <div className="mt-2 flex flex-col gap-2">
          <Field
            label="Source URLs, separated by spaces"
            initial={p.sources.join(" ")}
            action="Save sources"
            busy={call.busy}
            onSave={(text) => save((now) => ({ sources: { ...now.sources, [p.node_id]: text.split(/\s+/).filter(Boolean) } }))}
          />
          {settings.follow.includes(p.node_id) ? (
            <div>
              <Button size="sm" loading={call.busy} confirm="Stop following. Its catalogue is no longer listed; what you hold stays" onClick={() => save((now) => ({ follow: now.follow.filter((f) => f !== p.node_id) }))}>
                Unfollow
              </Button>
            </div>
          ) : null}
        </div>
      ) : null}
      {call.out()}
      <ul className="mt-2">
        {p.entries.map((e) => (
          <EntryRow key={`${e.id}@${e.version}`} listing={listing} publisher={p} entry={e} />
        ))}
      </ul>
    </div>
  );
}

export interface ViewProps {
  listing: DatasetsListing | null;
  settings: StorageSettings | undefined;
  loopback: boolean;
  busy: boolean;
  onCheck(): void;
  onFollow(node: string): void;
}

export function DatasetsView({ listing, settings, loopback, busy, onCheck, onFollow }: ViewProps) {
  const unlisted = listing?.holdings.filter((h) => h.state !== "partial" && !entryFor(listing, h.publisher, h.id, h.version)) ?? [];
  const jobs = listing?.jobs ?? [];
  const check = (
    <Button size="sm" loading={busy} onClick={onCheck}>
      Check now
    </Button>
  );
  return (
    <>
      {listing === null || (!listing.publishers.some((p) => p.seq > 0) && listing.holdings.length === 0) ? (
        <div className="p-4">
          <Empty kicker="datasets" title="No catalogue yet">
            A catalogue lists the maps and encyclopedias your home hub, or a publisher you follow, offers.
            <div className="mt-3">{check}</div>
          </Empty>
        </div>
      ) : (
        <div className="border-b border-border p-4">{check}</div>
      )}
      {jobs.length > 0 && listing ? (
        <ul className="border-b border-border px-4">
          {jobs.map((j) => (
            <JobRow key={j.id} listing={listing} job={j} />
          ))}
        </ul>
      ) : null}
      {listing?.publishers.map((p) => <PublisherBlock key={p.node_id} listing={listing} publisher={p} settings={settings} loopback={loopback} />)}
      {unlisted.length > 0 ? (
        <ul className="border-b border-border px-4">
          {unlisted.map((h) => (
            <UnlistedRow key={datasetKey(h)} holding={h} />
          ))}
        </ul>
      ) : null}
      <div className="flex flex-col gap-2 p-4">
        {!loopback ? (
          <OffNode />
        ) : settings ? (
          <Field label="Publisher NodeId to follow" initial="" action="Follow" busy={busy} onSave={onFollow} />
        ) : (
          <Note>Who is followed, and from where, cannot be changed until the node's settings have been read.</Note>
        )}
        <Note>FAT32 caps a file at 4 GiB: put datasets on exFAT or ext4. On Termux, uninstalling Termux removes the datasets.</Note>
      </div>
    </>
  );
}

export function DatasetsSection({ settings, loopback }: { settings: StorageSettings | undefined; loopback: boolean }) {
  const listing = useListing();
  const call = useStorageCall();
  const old = useStorageCall();
  const sent = useRef(false);
  const check = () => void call.run((s) => s.checkDatasets(), "Asked the sources. A newer catalogue shows here once it arrives.").then(reread);
  useEffect(
    () =>
      viewOpened(sent, () => {
        reread(); // what is known now, without waiting for the sources
        check();
      }),
    [],
  );
  useEffect(() => {
    if (!listing) return;
    const write = removeReplaced(listing, refreshes);
    if (write) void old.run(write, "The old version is removed.").then(reread);
  }, [listing]);
  return (
    <Panel title="datasets" heading={2} flush>
      <DatasetsView
        listing={listing}
        settings={settings}
        loopback={loopback}
        busy={call.busy}
        onCheck={check}
        onFollow={(node) => void call.run(editing((now) => ({ follow: [...now.follow, node] })), "Followed. Press Check now to fetch its catalogue.").then(reread)}
      />
      <div className="px-4 pb-4">
        {call.out()}
        {old.out()}
      </div>
    </Panel>
  );
}
