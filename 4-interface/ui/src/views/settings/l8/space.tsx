// Storage page, Space set aside (os/8-storage/README.md §4.2-§4.5, §13.6 (5), §13.7, §15.4): the one budget and its class table, the caps
// (editable on the node itself), the export offers, and what needs a person: a store being checked, set-aside files, a refused update,
// unreadable agent files.
import { useId, useState, type FormEvent, type ReactNode } from "react";
import { redirectIfUnauthenticated } from "../../../app/AuthGate";
import { Button } from "../../../components/button";
import { Input } from "../../../components/input";
import { Panel } from "../../../components/panel";
import { apiStore, getStorage } from "../../../lib/api";
import { formatBytes } from "../../../lib/api/bridge";
import { cleanPeerText } from "../../../lib/api/messages";
import type { StorageAdapter } from "../../../lib/api/storage";
import type { StorageSettingsPatch, StorageStatus } from "../../../lib/api/types";
import { useConsentFlow } from "../../messages/net/consent";
import { LOOPBACK_ONLY_TEXT, problemText } from "../model";
import { Feedback, FEEDBACK, Row } from "../row";
import { Commands } from "./export";
import {
  asideKind,
  awaitingRoom,
  capPlan,
  classLabel,
  ENCRYPTION_COPY,
  hubSuggestion,
  IDLE,
  IMPORT_COMMAND,
  offers,
  offerText,
  refusedUpdates,
  runStorageWrite,
  setAside,
  sizeText,
  ruleText,
  storeWords,
  transitSuggestion,
  unreadableFiles,
  type SetAside,
} from "./model";

/** One control's writes: the consent panel while the node asks, the node's words when it refuses, a note after it went through. */
function useStorageCall() {
  const { dialog, attempt, pending } = useConsentFlow();
  const [state, set] = useState(IDLE);
  const run = (write: (storage: StorageAdapter, hash: string | undefined) => Promise<unknown>, done: string) =>
    runStorageWrite({ attempt, storage: getStorage, set, refresh: () => void apiStore.refreshStorage(), unauthenticated: redirectIfUnauthenticated, errorText: problemText }, write, done);
  const busy = state.pending || pending;
  const out = (problem: string | null = null) => (
    <>
      {dialog ? <div className="mt-3">{dialog}</div> : null}
      <Feedback text={problem ?? state.error} problem />
      <Feedback text={state.note} />
    </>
  );
  return { run, busy, out };
}

const Note = ({ children }: { children: ReactNode }) => <p className={`max-w-prose text-muted-foreground ${FEEDBACK}`}>{children}</p>;
const OffNode = () => <Note>Changing this is {LOOPBACK_ONLY_TEXT}.</Note>;

interface CapProps {
  id: string;
  label: string;
  help: string;
  /** The value in force, and whether a person set it (so "Use the default" is offered when `reset` exists). */
  value: number | null;
  set: boolean;
  loopback: boolean;
  patch(bytes: number): StorageSettingsPatch;
  reset?: StorageSettingsPatch;
}

interface CapFormProps {
  label: string;
  value: number | null;
  draft: string;
  busy: boolean;
  onDraft(text: string): void;
  /** Send the typed figure; `confirmed` says the question was answered. */
  onSave(confirmed: boolean): void;
  onReset?(): void;
}

/** The typed figure with its unit and echo; a figure below the one in force is sent only after the two-step Save. */
export function CapForm({ label, value, draft, busy, onDraft, onSave, onReset }: CapFormProps) {
  const inputId = useId();
  const plan = capPlan(draft, value);
  return (
    <form
      className="flex flex-wrap items-center gap-2"
      // Enter lands here: it never answers the question for the person.
      onSubmit={(e: FormEvent) => {
        e.preventDefault();
        onSave(false);
      }}
      noValidate
    >
      <label htmlFor={inputId} className="sr-only">
        {label}, megabytes
      </label>
      <Input id={inputId} value={draft} inputMode="numeric" autoComplete="off" onChange={(e) => onDraft(e.target.value)} />
      <span className="font-mono text-xs text-muted-foreground">MB{plan.echo === null ? "" : ` = ${plan.echo}`}</span>
      <Button type={plan.confirm ? "button" : "submit"} size="sm" arrow={false} loading={busy} confirm={plan.confirm ?? undefined} onClick={plan.confirm ? () => onSave(true) : undefined}>
        Save
      </Button>
      {onReset ? (
        <Button size="sm" loading={busy} onClick={onReset}>
          Use the default
        </Button>
      ) : null}
    </form>
  );
}

function CapRow({ id, label, help, value, set, loopback, patch, reset }: CapProps) {
  const [draft, setDraft] = useState("");
  const [invalid, setInvalid] = useState<string | null>(null);
  const call = useStorageCall();
  const save = async (confirmed: boolean) => {
    if (call.busy || !loopback) return;
    const plan = capPlan(draft, value);
    const bytes = plan.bytes;
    if (bytes === null) return setInvalid("Type a whole number of megabytes, at least 1.");
    if (plan.confirm !== null && !confirmed) return setInvalid(`${plan.echo} is less than now: press Save, then Yes.`);
    setInvalid(null);
    if (await call.run((s, hash) => s.patchSettings(patch(bytes), hash), "Saved.")) setDraft("");
  };
  return (
    <Row id={id} label={label} help={help}>
      <p className="mb-2 font-mono text-xs text-foreground">
        {value === null ? "unknown" : formatBytes(value)} {set ? "(your figure)" : "(default)"}
      </p>
      {loopback ? (
        <CapForm
          label={label}
          value={value}
          draft={draft}
          busy={call.busy}
          onDraft={setDraft}
          onSave={(confirmed) => void save(confirmed)}
          onReset={set && reset ? () => void call.run((s, hash) => s.patchSettings(reset, hash), "Back to the default.") : undefined}
        />
      ) : (
        <OffNode />
      )}
      {call.out(invalid)}
    </Row>
  );
}

function OfferRow({ cls }: { cls: ReturnType<typeof offers>[number] }) {
  const call = useStorageCall();
  return (
    <Row id={`offer-${cls.id}`} label={`Export offer: ${classLabel(cls.id)}`} help={offerText(cls.id)}>
      <Button size="sm" loading={call.busy} onClick={() => void call.run((s) => s.answerExportOffer(cls.id), "Answered.")}>
        I have read this
      </Button>
      {call.out()}
    </Row>
  );
}

function AsideRow({ aside, loopback }: { aside: SetAside; loopback: boolean }) {
  const del = useStorageCall();
  const empty = useStorageCall();
  const name = cleanPeerText(aside.file);
  return (
    <Row id={`aside-${name}`} label={`Store file, ${asideKind(aside.file)}`} help={`${name}, ${formatBytes(aside.bytes)}: ${storeWords(aside.store)}. It stays until you delete it.`}>
      <div className="flex flex-col gap-3">
        <div className="flex flex-wrap gap-2">
          <Button size="sm" variant="destructive" confirm={`Delete ${name}`} disabled={!loopback} loading={del.busy} onClick={() => void del.run((s) => s.deleteSetAside(aside.file), "Deleted.")}>
            Delete
          </Button>
          {aside.damaged ? (
            <Button
              size="sm"
              disabled={!loopback}
              loading={empty.busy}
              onClick={() =>
                void empty.run(
                  (s, hash) => s.startEmpty(aside.store, hash),
                  aside.store === "fabric" ? "Done. The empty store is created at the next start of the node." : "Done. The empty store is created at its next use.",
                )
              }
            >
              Start an empty store (the damaged file is kept)
            </Button>
          ) : null}
        </div>
        {loopback ? null : <OffNode />}
        {del.out()}
        {empty.out()}
        {aside.damaged ? (
          <div className="flex flex-col gap-2">
            <Note>Import an export: what the damaged store held comes back only from one ({IMPORT_COMMAND}).</Note>
            <Commands verb={IMPORT_COMMAND} />
          </div>
        ) : null}
      </div>
    </Row>
  );
}

function RefusedRow({ id, release, store, needed }: { id: string; release: string; store: "fabric" | "node_state"; needed: number }) {
  const call = useStorageCall();
  const name = cleanPeerText(release);
  return (
    <Row id={id} label="Update refused for space" help={`Release ${name} was refused: there is no room to keep a rollback copy of ${storeWords(store)} (${formatBytes(needed)} needed).`}>
      <Button size="sm" loading={call.busy} onClick={() => void call.run((s, hash) => s.acceptUpdateWithoutCopy(release, store, hash), "Recorded. The node installs it at its next update check.")}>
        Update without a rollback copy
      </Button>
      {call.out()}
    </Row>
  );
}

function ClassTable({ storage }: { storage: StorageStatus }) {
  const beside = storage.classes.find((c) => c.id === "agent")?.beside;
  return (
    <div className="overflow-x-auto">
      <table className="w-full text-left font-mono text-xs">
        <thead className="text-muted-foreground">
          <tr>
            {["class", "layer", "used", "cap", "state"].map((h) => (
              <th key={h} scope="col" className="py-1 pr-3 font-normal">
                {h}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {storage.classes.map((c) => (
            <tr key={c.id} data-class={c.id} className="border-t border-border">
              <th scope="row" className="py-1 pr-3 font-normal">
                {classLabel(c.id)}
              </th>
              <td className="pr-3">{c.layer}</td>
              <td className="pr-3">{sizeText(c.bytes, c.at_least)}</td>
              <td className="pr-3">{c.cap === null ? "not budgeted" : formatBytes(c.cap)}</td>
              <td>{c.full ? "full" : ""}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <ul className={`mt-3 text-muted-foreground ${FEEDBACK}`}>
        <li>Agent and repair store file: {storage.node_state.file_bytes === null ? "none yet" : formatBytes(storage.node_state.file_bytes)}</li>
        {beside
          ? (
              [
                ["Agent spool", beside.spool],
                ["agent/work/", beside.work],
                ["agent/legacy-v0/", beside.legacy_v0],
              ] as const
            ).map(([label, w]) => (
              <li key={label}>
                {label} (measured on request): {sizeText(w.bytes, w.at_least)}
              </li>
            ))
          : null}
      </ul>
    </div>
  );
}

export function SpaceSection({ storage, loopback, hub }: { storage: StorageStatus; loopback: boolean; hub: boolean }) {
  const { keep, settings, integrity } = storage;
  const suggestion = hubSuggestion(storage, hub);
  const transit = transitSuggestion(storage);
  const unreadable = unreadableFiles(storage.notices);
  const capOf = (id: string) => storage.classes.find((c) => c.id === id)?.cap ?? null;
  return (
    <Panel title="space set aside" heading={2} flush>
      <div className="flex flex-col gap-3 border-b border-border p-4">
        <p className="font-mono text-xs text-foreground">
          {formatBytes(keep.bytes)} set aside. Default {formatBytes(keep.default)}; rule: {ruleText(keep.rule)}.
        </p>
        {keep.effective !== keep.bytes ? <p className="font-mono text-xs text-foreground">In force: {formatBytes(keep.effective)}, the sum of the caps.</p> : null}
        {suggestion === null ? null : <Note>As a hub, {formatBytes(suggestion)} would be the default. Suggestion only.</Note>}
        <ClassTable storage={storage} />
        {transit === null ? null : <Note>Suggested Transit quota: {formatBytes(transit)}, a quarter of the messages share. It does not change by itself.</Note>}
        {(["fabric", "node_state"] as const).map((store) =>
          integrity[store] === "checking" ? (
            <p key={store} role="status" className="font-mono text-xs text-foreground">
              Checking {storeWords(store)} after an unclean shutdown.
            </p>
          ) : integrity[store] === "failed" ? (
            <p key={store} role="alert" className="font-mono text-xs text-destructive">
              The check of {storeWords(store)} failed.
            </p>
          ) : null,
        )}
        {unreadable > 0 ? <Note>Unreadable agent files: {unreadable}. The node keeps them and never ingests them.</Note> : null}
        <Note>{ENCRYPTION_COPY}</Note>
      </div>
      <CapRow id="keep" label="Set aside, in total" help="The budget of messages, agent state, repair records and logs." value={keep.bytes} set={settings ? settings.keep_bytes !== null : keep.rule === "user"} loopback={loopback} patch={(n) => ({ keep_bytes: n })} reset={{ keep_bytes: null }} />
      <CapRow id="cap-agent" label="Agent state cap" help="Its share of the total unless you set it." value={capOf("agent")} set={settings?.caps.agent != null} loopback={loopback} patch={(n) => ({ caps: { agent: n } })} reset={{ caps: { agent: null } }} />
      <CapRow id="cap-heal" label="Repair records cap" help="Its share of the total unless you set it." value={capOf("heal")} set={settings?.caps.heal != null} loopback={loopback} patch={(n) => ({ caps: { heal: n } })} reset={{ caps: { heal: null } }} />
      {settings ? (
        <CapRow id="log-file" label="Log file cap" help="A log past this keeps its last half." value={settings.logs.max_file_bytes} set={settings.logs.max_file_bytes !== 4 * 1024 * 1024} loopback={loopback} patch={(n) => ({ logs: { max_file_bytes: n } })} />
      ) : null}
      {offers(storage).map((c) => (
        <OfferRow key={c.id} cls={c} />
      ))}
      {awaitingRoom(storage).map((c) => (
        <div key={c.id} className="border-b border-border p-4">
          <Note>{classLabel(c.id)}: the export offer is answered; room is made at the node's next pass.</Note>
        </div>
      ))}
      {refusedUpdates(storage.notices).map((n, i) => (
        <RefusedRow key={`${n.release}:${n.store}`} id={`refused-${i}`} release={n.release} store={n.store} needed={n.needed_bytes ?? 0} />
      ))}
      {setAside(storage.notices).map((a) => (
        <AsideRow key={a.file} aside={a} loopback={loopback} />
      ))}
    </Panel>
  );
}
