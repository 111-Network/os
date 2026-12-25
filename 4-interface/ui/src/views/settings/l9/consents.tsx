// The consent block (os/9-evolution/README.md §14.1, §17.1, §17.2): every setting with the node's value, each anchored by its dotted name.
// A switch is never moved ahead of the node: it shows what the node last answered. A widening first answers `consent_required`, whose text
// is shown verbatim and confirmed by hand. Changes are loopback-only; a paired session reads them.
import { useEffect, useState, type ReactNode } from "react";
import { routeFragment } from "../../../app/location";
import { redirectIfUnauthenticated } from "../../../app/AuthGate";
import { Panel } from "../../../components/panel";
import { Toggle } from "../../../components/toggle";
import { apiStore, getRepairs } from "../../../lib/api";
import { useContacts, useStatus } from "../../../lib/api/hooks";
import { isApiError } from "../../../lib/api/problem";
import type { RepairsAdapter } from "../../../lib/api/repairs";
import type { Contact, NodeId, RepairsSettings, RepairsSettingsPatch } from "../../../lib/api/types";
import { useConsentFlow } from "../../messages/net/consent";
import { LOOPBACK_ONLY_TEXT } from "../model";
import { nodeName } from "./fixes";
import { repairProblem, type Attempter } from "./model";

type Key = Exclude<keyof RepairsSettings, "schema">;

const MAX_SENDERS = 8;

interface Row {
  key: Exclude<Key, "heal.fixes.senders">;
  title: string;
  help: string;
  /** The values of a choice and their words; absent for an on/off switch. */
  values?: readonly (readonly [string, string])[];
}

export const ROWS: readonly Row[] = [
  {
    key: "heal.autonomy",
    title: "How far the node goes by itself",
    help: "No rung applies a repair without a person.",
    values: [
      ["observe", "observe: record problems"],
      ["diagnose", "diagnose: also find the cause"],
      ["propose", "propose: also propose a repair for you to accept"],
    ],
  },
  {
    key: "heal.fixes.receive",
    title: "Whose fixes this node takes",
    help: "A fix that arrives is only proposed. You accept it from its review screen.",
    values: [
      ["off", "nobody's"],
      ["home_hub", "the home hub's"],
      ["paired_hubs", "paired hubs' (on a hub only)"],
      ["named_contacts", "the contacts named below"],
    ],
  },
  {
    key: "heal.fixes.send",
    title: "To whom you may send a fix",
    help: "Each send asks again and shows what would leave.",
    values: [
      ["off", "nobody"],
      ["home_hub", "the home hub"],
      ["contacts", "the home hub or a contact you pick"],
    ],
  },
  { key: "heal.ask_hub", title: "Ask the home hub about problems here", help: "When a problem has no known cause. Turning it on shows what would be told first." },
  { key: "heal.serve_members", title: "Look into members' problems (a hub only)", help: "Turning it on shows what this hub would keep first." },
  { key: "heal.code_drafts", title: "Draft code fixes (a hub with the opencode component)", help: "Drafts are only written. You read one and send it yourself." },
  {
    key: "heal.notify",
    title: "Phone notification when something needs you",
    help: "It does nothing on Linux, or where the termux-api helper is absent.",
    values: [
      ["off", "off"],
      ["transitions", "one notification when something starts to need you"],
    ],
  },
];

/** One key is written. On `consent_required` the node's text is asked about, and only its confirm repeats with the hash. Null: cancelled. */
export async function changeSetting(attempt: Attempter, a: Pick<RepairsAdapter, "patchSettings">, patch: RepairsSettingsPatch): Promise<RepairsSettings | null> {
  const out = await attempt((hash) => a.patchSettings(hash === undefined ? patch : { ...patch, accept_warning: hash }));
  if (out.ok) return out.value;
  if (out.cancelled) return null;
  throw out.error;
}

export function settingsProblem(err: unknown): string {
  if (isApiError(err) && err.code === "component_unavailable") return "This needs the opencode component, turned on.";
  if (isApiError(err) && err.code === "loopback_only") return `Changing this is ${LOOPBACK_ONLY_TEXT}.`;
  return repairProblem(err);
}

export interface ConsentsViewProps {
  /** As the node last answered; null while not read. */
  settings: RepairsSettings | null;
  failed?: boolean;
  /** `status.auth.loopback`; undefined while the node has not said. */
  loopback: boolean | undefined;
  contacts: readonly Contact[] | null;
  busy: boolean;
  onChange: (patch: RepairsSettingsPatch) => void;
  /** The consent panel and what the node said of the last change, under the switch that was used. */
  below?: { key: Key; node: ReactNode } | undefined;
}

const TITLE = "text-xs text-foreground";
const HELP = "max-w-prose text-xs text-muted-foreground";

export function ConsentsView({ settings, failed = false, loopback, contacts, busy, onChange, below }: ConsentsViewProps) {
  const off = loopback !== true || busy;
  const item = (key: Key, title: string, help: string, control: (s: RepairsSettings) => ReactNode) => (
    <div key={key} id={key} tabIndex={-1} className="flex flex-col gap-2 border border-border p-3">
      <p id={`${key}-title`} className={TITLE}>
        {title} <span className="break-all font-mono text-muted-foreground">{key}</span>
      </p>
      <p className={HELP}>{help}</p>
      {settings === null ? <p className={HELP}>Value not read yet.</p> : control(settings)}
      {below?.key === key ? below.node : null}
    </div>
  );
  const senders = (s: RepairsSettings) => {
    const held = s["heal.fixes.senders"];
    const known = (contacts ?? []).filter((c) => !c.request).map((c) => c.node_id);
    const ids: NodeId[] = [...held, ...known.filter((id) => !held.includes(id))];
    return (
      <div className="flex flex-col gap-2">
        <p className="break-words text-xs text-foreground">Holds: {held.length === 0 ? "nobody" : held.map((id) => nodeName(id, contacts)).join(", ")}</p>
        <div role="group" aria-labelledby="heal.fixes.senders-title" className="flex max-h-48 flex-col gap-1 overflow-auto">
          {ids.map((id) => (
            <label key={id} className="flex items-center gap-2 text-xs text-foreground">
              <input
                type="checkbox"
                checked={held.includes(id)}
                disabled={off || (!held.includes(id) && held.length >= MAX_SENDERS)}
                onChange={() => onChange({ "heal.fixes.senders": held.includes(id) ? held.filter((x) => x !== id) : [...held, id] })}
              />
              <span className="break-all">
                {nodeName(id, contacts)} <span className="font-mono text-muted-foreground">{id.slice(0, 16)}</span>
              </span>
            </label>
          ))}
        </div>
      </div>
    );
  };
  return (
    <Panel title="settings and consent" heading={2}>
      <div className="flex flex-col gap-3" data-testid="consent-block">
        {loopback === false ? (
          <p className={HELP}>
            Read-only here: these settings decide what leaves this node, so changing them is {LOOPBACK_ONLY_TEXT}, not from a paired device. On a
            node without a screen: 111 heal settings.
          </p>
        ) : null}
        {loopback === undefined ? <p className={HELP}>Waiting for the node to say whether changes may be made from here.</p> : null}
        {failed ? <p className="text-xs text-destructive">The settings could not be read.</p> : null}
        {ROWS.flatMap((row) => {
          const el = item(row.key, row.title, row.help, (s) =>
            row.values ? (
              <div role="radiogroup" aria-labelledby={`${row.key}-title`} className="flex flex-col gap-1">
                {row.values.map(([v, words]) => (
                  <label key={v} className="flex items-center gap-2 text-xs text-foreground">
                    <input type="radio" name={row.key} value={v} checked={s[row.key] === v} disabled={off} onChange={() => onChange({ [row.key]: v })} />
                    <span>{words}</span>
                  </label>
                ))}
              </div>
            ) : (
              <Toggle className="self-start" aria-labelledby={`${row.key}-title`} pressed={s[row.key] === true} disabled={loopback !== true} busy={busy} onPressedChange={(next) => onChange({ [row.key]: next })}>
                {s[row.key] === true ? "On" : "Off"}
              </Toggle>
            ),
          );
          return row.key === "heal.fixes.receive"
            ? [el, item("heal.fixes.senders", "Named senders", "Read only under the choice above that names contacts. Pinning a contact does not add it.", senders)]
            : [el];
        })}
      </div>
    </Panel>
  );
}

export interface ConsentsState {
  /** As the node last answered. */
  settings: RepairsSettings | null;
  failed: boolean;
  busy: boolean;
  /** The switch last used and what the node said of it. */
  last?: { key: Key; problem: string | null };
}

export const CONSENTS_UNREAD: ConsentsState = { settings: null, failed: false, busy: false };

/** The block's reads and its one write at a time. A value is only ever what the node answered. */
export function consentsController(load: () => Promise<Pick<RepairsAdapter, "settings" | "patchSettings">>, attempt: Attempter, on: (s: ConsentsState) => void) {
  let state = CONSENTS_UNREAD;
  // A read that started before a later read or write must not put an older value back.
  let version = 0;
  const set = (next: Partial<ConsentsState>) => on((state = { ...state, ...next }));
  const read = async () => {
    const mine = ++version;
    try {
      const settings = await (await load()).settings();
      if (mine === version) set({ settings, failed: false });
    } catch {
      if (mine === version) set({ failed: true });
    }
  };
  return {
    read,
    async change(patch: RepairsSettingsPatch, onChanged: () => void): Promise<void> {
      if (state.busy) return;
      const key = Object.keys(patch)[0] as Key;
      set({ busy: true, last: { key, problem: null } });
      try {
        const settings = await changeSetting(attempt, await load(), patch);
        if (settings) {
          version++;
          set({ settings, failed: false });
          onChanged();
        }
      } catch (err) {
        if (redirectIfUnauthenticated(err)) return;
        set({ last: { key, problem: settingsProblem(err) } });
        await read();
      } finally {
        set({ busy: false });
      }
    },
  };
}

/** Reads the settings, writes them, and follows a link to one of them. `onChanged` lets the rest of the page read them again. */
export function ConsentsSection({ onChanged }: { onChanged: () => void }) {
  const status = useStatus();
  const contacts = useContacts();
  const { dialog, attempt, pending } = useConsentFlow();
  const [state, setState] = useState(CONSENTS_UNREAD);
  const [controller] = useState(() => consentsController(getRepairs, attempt, setState));
  useEffect(() => {
    void controller.read();
    let { meta } = apiStore.getState();
    return apiStore.subscribe(() => {
      const now = apiStore.getState().meta;
      if (now !== meta) void controller.read();
      meta = now;
    });
  }, [controller]);
  const { busy, last } = state;

  // The browser cannot scroll to a second `#` in a hash route (as on the Storage page's credits).
  const loaded = state.settings !== null;
  useEffect(() => {
    const go = () => {
      const at = routeFragment(window.location.hash);
      if (!at?.startsWith("heal.")) return;
      const el = document.getElementById(at);
      el?.scrollIntoView({ block: "start" });
      el?.focus({ preventScroll: true });
    };
    // A frame later, so that it follows the shell's own scroll to the top.
    const later = window.requestAnimationFrame(go);
    window.addEventListener("hashchange", go);
    return () => {
      window.cancelAnimationFrame(later);
      window.removeEventListener("hashchange", go);
    };
  }, [loaded]);

  return (
    <ConsentsView
      settings={state.settings}
      failed={state.failed}
      loopback={status?.auth.loopback}
      contacts={contacts}
      busy={busy || pending}
      onChange={(patch) => void controller.change(patch, onChanged)}
      below={
        last && {
          key: last.key,
          node: (
            <>
              {dialog}
              {last.problem ? (
                <p role="alert" className="text-xs text-destructive">
                  {last.problem}
                </p>
              ) : null}
            </>
          ),
        }
      }
    />
  );
}
