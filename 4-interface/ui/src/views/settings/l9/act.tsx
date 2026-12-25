// One human act on the Repairs page: busy while it runs, its refusal in words, and a re-read afterwards. No optimistic state.
import { useState } from "react";
import { redirectIfUnauthenticated } from "../../../app/AuthGate";
import { announce } from "../../../app/LiveRegion";
import { apiStore, getRepairs } from "../../../lib/api";
import type { RepairsAdapter } from "../../../lib/api/repairs";
import { repairProblem } from "./model";

export function useAct(onDone: () => void) {
  const [busy, setBusy] = useState<string | null>(null);
  const [note, setNote] = useState<{ ok: boolean; text: string } | null>(null);
  /** `act` answers the words to show (`ok: false` shows them as a refusal), or null when the person cancelled. */
  const run = async (id: string, act: (r: RepairsAdapter) => Promise<string | { ok: boolean; text: string } | null>) => {
    setBusy(id);
    setNote(null);
    try {
      const out = await act(await getRepairs());
      if (out === null) return;
      const words = typeof out === "string" ? { ok: true, text: out } : out;
      setNote(words);
      announce(words.text);
    } catch (err) {
      if (redirectIfUnauthenticated(err)) return;
      setNote({ ok: false, text: repairProblem(err) });
    } finally {
      setBusy(null);
      void apiStore.refreshRepairs();
      void apiStore.refreshIncidents();
      void apiStore.refreshProposals();
      onDone();
    }
  };
  const line = note ? (
    <p role={note.ok ? "status" : "alert"} className={note.ok ? "text-xs text-muted-foreground" : "text-xs text-destructive"}>
      {note.text}
    </p>
  ) : null;
  return { busy, run, line };
}
