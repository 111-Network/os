// Storage page, Credits (os/8-storage/README.md §9.7), at the anchor `#credits`: each held dataset's licence and attribution as the
// publisher wrote them (text only), the ODbL notice for every map, and no single licence claimed for a ZIM.
import { useEffect, useRef } from "react";
import { routeFragment } from "../../../app/location";
import { Badge } from "../../../components/badge";
import { Panel } from "../../../components/panel";
import type { DatasetsListing } from "../../../lib/api/types";
import { FEEDBACK } from "../row";
import { clip, entryFor, shortId, useListing } from "./datasets";
import { Note } from "./space";

export const ODBL_NOTICE = "Contains information from OpenStreetMap, which is made available here under the Open Database License (ODbL).";

export function Credits({ listing }: { listing: DatasetsListing | null }) {
  const held = listing?.holdings.filter((h) => h.state !== "partial") ?? [];
  if (!listing || held.length === 0) return <Note>No datasets are held.</Note>;
  return (
    <ul className={`flex flex-col gap-3 ${FEEDBACK}`}>
      {held.map((h) => {
        const e = entryFor(listing, h.publisher, h.id, h.version);
        return (
          <li key={`${h.publisher}/${h.id}/${h.version}`} className="break-words text-muted-foreground">
            <p className="text-foreground">
              {clip(e?.name ?? h.id)} {clip(h.version, 40)} <span className="text-muted-foreground">({shortId(h.publisher)})</span>
              {e?.non_commercial ? <Badge className="ml-2">non-commercial</Badge> : null}
            </p>
            {e ? (
              <>
                <p>Licence: {clip(e.licence, 1024)}</p>
                <p className="whitespace-pre-wrap">{clip(e.attribution, 1024)}</p>
                {e.kind === "zim" ? <p>Parts of an encyclopedia, its images among them, may carry other licences.</p> : null}
              </>
            ) : (
              <p>Its catalogue no longer lists it, so its licence is not shown here.</p>
            )}
            {/* The holding says it is a map even when no catalogue entry does: the notice is owed while the file is held. */}
            {e?.kind === "pmtiles" || h.used_by.includes("map") ? <p>{ODBL_NOTICE}</p> : null}
          </li>
        );
      })}
    </ul>
  );
}

export function CreditsSection() {
  const listing = useListing();
  const at = useRef<HTMLDivElement>(null);
  const loaded = listing !== null;
  // The browser cannot scroll to a second `#` in a hash route, so do it here (after the shell's own scroll-to-top), and once
  // more when the listing arrives: the catalogues above grow then.
  useEffect(() => {
    const go = () => {
      if (routeFragment(window.location.hash) !== "credits") return;
      at.current?.scrollIntoView({ block: "start" });
      at.current?.focus({ preventScroll: true });
    };
    const t = window.setTimeout(go, 0);
    window.addEventListener("hashchange", go);
    return () => {
      window.clearTimeout(t);
      window.removeEventListener("hashchange", go);
    };
  }, [loaded]);
  return (
    <div id="credits" ref={at} tabIndex={-1}>
      <Panel title="credits" heading={2}>
        <Credits listing={listing} />
      </Panel>
    </div>
  );
}
