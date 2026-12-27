// Storage page, Serving (os/8-storage/README.md §11.5, §15.1 `origin.*`, §15.2): what this hub lets the LAN download. Turning a switch on
// asks the node's consent text (`datasets_serve`, `components_serve`); turning one off asks nothing. Loopback only (§15.1): a paired session
// reads them.
import { useState, type FormEvent, type ReactNode } from "react";
import { Button } from "../../../components/button";
import { Input } from "../../../components/input";
import { Panel } from "../../../components/panel";
import { Toggle } from "../../../components/toggle";
import type { StorageSettings, StorageSettingsPatch } from "../../../lib/api/types";
import { Row } from "../row";
import type { StorageWrite } from "../l8/model";
import { Note, OffNode, useStorageCall } from "../l8/space";

/**
 * §11.5: the "Termux install files" tick is offered only by a release whose `LICENSING.md` carries verified licences for those pins; v1's
 * does not. The contract has no field that says so, so this build says it. A node that reports the tick on still shows it, to turn off.
 */
export const TERMUX_FILES_OFFERED = false;

/** A stream cap typed in: a whole number 1 to 16, else null (§15.1). */
export function parseStreams(text: string): number | null {
  const t = text.trim();
  const n = /^\d{1,2}$/.test(t) ? Number(t) : 0;
  return n >= 1 && n <= 16 ? n : null;
}

/** The write of one switch: only the key it turns. */
export const switchPatch = (key: "datasets" | "components" | "termux", on: boolean): StorageSettingsPatch => ({ origin: { [key]: on } });

/** A switch or the cap as a write; the hash of the confirmed consent text goes back with it (§15.2). */
export const serving = (patch: StorageSettingsPatch): StorageWrite => (s, hash) => s.patchSettings(patch, hash);

function ServeSwitch({ id, label, help, on, loopback, disabled = false, field }: { id: string; label: string; help: ReactNode; on: boolean; loopback: boolean; disabled?: boolean; field: "datasets" | "components" | "termux" }) {
  const call = useStorageCall();
  return (
    <Row id={id} label={label} help={help}>
      <Toggle
        pressed={on}
        disabled={!loopback || disabled}
        busy={call.busy}
        onPressedChange={(next) => void call.run(serving(switchPatch(field, next)), next ? "On." : "Off.")}
      >
        <span>{label}</span> <span aria-hidden="true">{on ? "[ON]" : "[OFF]"}</span>
      </Toggle>
      {loopback ? null : <OffNode />}
      {call.out()}
    </Row>
  );
}

function StreamCap({ value, loopback }: { value: number; loopback: boolean }) {
  const [draft, setDraft] = useState("");
  const [invalid, setInvalid] = useState<string | null>(null);
  const call = useStorageCall();
  const save = async (e: FormEvent) => {
    e.preventDefault();
    if (call.busy || !loopback) return;
    const n = parseStreams(draft);
    if (n === null) return setInvalid("Type a whole number from 1 to 16.");
    setInvalid(null);
    if (await call.run(serving({ origin: { max_streams: n } }), "Saved.")) setDraft("");
  };
  return (
    <Row id="max-streams" label="Downloads at once" help="How many downloads this hub serves at the same time, 1 to 16.">
      <p className="mb-2 font-mono text-xs text-foreground">{value}</p>
      {loopback ? (
        <form className="flex flex-wrap items-center gap-2" onSubmit={(e) => void save(e)} noValidate>
          <Input aria-label="Downloads at once" value={draft} inputMode="numeric" autoComplete="off" onChange={(e) => setDraft(e.target.value)} />
          <Button type="submit" size="sm" loading={call.busy}>
            Save
          </Button>
        </form>
      ) : (
        <OffNode />
      )}
      {call.out(invalid)}
    </Row>
  );
}

export function ServingSection({ settings, loopback, termuxOffered = TERMUX_FILES_OFFERED }: { settings: StorageSettings | undefined; loopback: boolean; termuxOffered?: boolean }) {
  const origin = settings?.origin;
  return (
    <Panel title="serving" heading={2} flush>
      {origin ? (
        <>
          <ServeSwitch
            id="serve-datasets"
            label="Serve dataset files"
            help="Devices on this network can download this hub's maps and encyclopedias without signing in. Needs LAN sharing."
            field="datasets"
            on={origin.datasets}
            loopback={loopback}
          />
          <ServeSwitch
            id="serve-components"
            label="Serve program files"
            help="Devices on this network can download the program files this hub cached, without signing in. Needs LAN sharing."
            field="components"
            on={origin.components}
            loopback={loopback}
          />
          {termuxOffered || origin.termux ? (
            <ServeSwitch
              id="serve-termux"
              label="Termux install files"
              help="The hub first downloads them, then serves them with the program files."
              field="termux"
              on={origin.termux}
              disabled={!origin.components && !origin.termux}
              loopback={loopback}
            />
          ) : null}
          <StreamCap value={origin.max_streams} loopback={loopback} />
        </>
      ) : (
        <div className="p-4">
          <Note>What this hub serves cannot be shown or changed until the node's settings have been read.</Note>
        </div>
      )}
    </Panel>
  );
}
