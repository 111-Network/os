// The Map tab of Nearby (os/8-storage/README.md §10 (3), (5)-(8)): a held PMTiles set drawn to a canvas, under the radar's Meshtastic
// position cells. This module is the lazy `map` chunk (Leaflet and protomaps-leaflet with them), asked for only on this tab. It works
// with no internet: the only thing it asks for is the set's own file on this origin, by Range; labels use the browser's fonts.
// A set's name, licence and attribution are a publisher's words: drawn as React text, cut, and never handed to Leaflet, whose
// attribution control and popups take HTML (the control is off).
import "leaflet/dist/leaflet.css";
import * as L from "leaflet";
import { leafletLayer, PmtilesSource } from "protomaps-leaflet";
import { useEffect, useRef, useState } from "react";
import { hrefTo } from "../../app/location";
import { tileUrl } from "../../lib/api/storage";
import type { NearbySource, TileSet } from "../../lib/api/types";
import { COARSEST_PRECISION_BITS, MAX_RADAR_DOTS, plain, validFix } from "./model";

/** §10 (6): drawn on the map itself (the Credits section says the same sentence; a test holds the two together). */
export const ODBL_NOTICE = "Contains information from OpenStreetMap, which is made available here under the Open Database License (ODbL).";
export const UNREADABLE = "This file could not be read as a map. The set may be damaged or not a PMTiles file; Nearby's other parts still work.";
export const NOT_VECTOR = "This set is a PMTiles file, but not of vector tiles, so it cannot be drawn here.";
export const UNSUPPORTED = "This set is compressed in a way this page cannot open (only gzip), so it cannot be drawn here.";
export const NOT_FETCHED = "This set's file could not be fetched from the node. The set may have been removed, or your session may have ended; reload the page to try again.";

/** The file is a stranger's: the most one Range may ask for (a directory or a tile), and the most one may inflate to. */
export const MAX_RANGE_BYTES = 4 * 1024 * 1024;
export const MAX_INFLATED_BYTES = 16 * 1024 * 1024;

/** Degrees, as Leaflet takes them: [[south, west], [north, east]]. */
export type Bounds = [[number, number], [number, number]];

/**
 * The radar's Meshtastic positions as cells, never finer than the node gave them: each is the grid square its precision bits name (32-bit
 * degrees ×1e7 with the low bits dropped, so the reported point is not the middle of what is drawn). Unknown precision is the coarsest
 * cell. Nodes in one square share it.
 */
export function positionCells(sources: readonly NearbySource[] | null | undefined): Bounds[] {
  const cells = new Map<string, Bounds>();
  for (const s of sources ?? []) {
    if (s.kind !== "meshtastic") continue;
    for (const n of s.nodes) {
      const fix = validFix(n.position);
      if (!fix || cells.size >= MAX_RADAR_DOTS) continue;
      const b = n.position_precision_bits;
      const bits = typeof b === "number" && Number.isInteger(b) && b > COARSEST_PRECISION_BITS && b <= 32 ? b : COARSEST_PRECISION_BITS;
      const step = 2 ** (32 - bits);
      const low = (deg: number): number => Math.floor(Math.round(deg * 1e7) / step) * step;
      const south = low(fix.lat);
      const west = low(fix.lon);
      cells.set(`${bits}/${south}/${west}`, [
        [south / 1e7, west / 1e7],
        [(south + step) / 1e7, (west + step) / 1e7],
      ]);
    }
  }
  return [...cells.values()];
}

/** The file header's bounds when they are a real rectangle on the globe, else the whole world (the file's bytes are a stranger's). */
export function headerBounds(h: { minLat: number; minLon: number; maxLat: number; maxLon: number }): Bounds {
  const ok = h.minLat >= -90 && h.maxLat <= 90 && h.minLon >= -180 && h.maxLon <= 180 && h.minLat < h.maxLat && h.minLon < h.maxLon;
  return ok ? [[Math.max(h.minLat, -85), h.minLon], [Math.min(h.maxLat, 85), h.maxLon]] : [[-85, -180], [85, 180]];
}

type Archive = PmtilesSource["p"];

/** pmtiles' own gunzip has no cap, so this one stands in for it. */
export async function unpack(buf: ArrayBuffer, compression: number): Promise<ArrayBuffer> {
  if (compression === 0 || compression === 1) return buf;
  if (compression !== 2) throw new Error("compression");
  const reader = new Blob([buf]).stream().pipeThrough(new DecompressionStream("gzip")).getReader();
  const parts: BlobPart[] = [];
  let size = 0;
  for (let r = await reader.read(); !r.done; r = await reader.read()) {
    size += r.value.length;
    if (size > MAX_INFLATED_BYTES) {
      void reader.cancel();
      throw new Error("too large");
    }
    parts.push(r.value);
  }
  return new Blob(parts).arrayBuffer();
}

/** Bounds every read and inflation of the archive, and says so when a directory or a tile cannot be had (pmtiles only logs it). */
function guard(archive: Archive, problem: (text: string) => void): void {
  const unfetched = new WeakSet<object>();
  const read = archive.source.getBytes.bind(archive.source);
  archive.source.getBytes = async (offset, length, signal, etag) => {
    if (!(length <= MAX_RANGE_BYTES)) throw new Error("too large");
    try {
      return await read(offset, length, signal, etag);
    } catch (err) {
      unfetched.add(err as object);
      throw err;
    }
  };
  archive.decompress = unpack;
  (archive.cache as unknown as { decompress: typeof unpack }).decompress = unpack;
  const tile = archive.getZxy.bind(archive);
  archive.getZxy = async (z, x, y, signal) => {
    try {
      return await tile(z, x, y, signal);
    } catch (err) {
      if (!signal?.aborted) problem(unfetched.has(err as object) ? NOT_FETCHED : UNREADABLE);
      throw err;
    }
  };
}

/** The reader's data zoom and the display's range: it asks for the data one zoom below the one on screen (levelDiff 1). */
export function zoomRange(h: { minZoom: number; maxZoom: number }): { data: number; min: number; max: number } {
  // protomaps-leaflet reads a maxDataZoom of 0 as its default, so a file of zoom 0 alone is given 1 and never zoomed past it.
  const data = Math.min(Math.max(h.maxZoom, 1), 22);
  const max = h.maxZoom === 0 ? 1 : Math.min(data + 3, 22);
  return { data, max, min: Math.min(h.minZoom + 1, data + 1, max) };
}

export interface MapHandle {
  setCells(cells: readonly Bounds[]): void;
  destroy(): void;
}

/**
 * A Leaflet map in `host` with the set at `url`. The header is read first: a file that is not a map says so through `problem` and no
 * layer is added. Leaflet's attribution control stays off (it takes HTML); the page draws the words itself.
 */
export function openMap(host: HTMLElement, url: string, problem: (text: string) => void): MapHandle {
  const map = L.map(host, { attributionControl: false, center: [0, 0], zoom: 1 });
  const shapes = L.layerGroup().addTo(map);
  let gone = false;
  const say = (text: string): void => {
    if (!gone) problem(text);
  };
  void (async () => {
    const archive = new PmtilesSource(url, true).p;
    guard(archive, say);
    const header = await archive.getHeader();
    if (gone) return;
    // A version 2 archive is inflated inside pmtiles, past the cap.
    if (header.specVersion < 3) return say(UNREADABLE);
    if (header.tileType !== 1) return say(NOT_VECTOR);
    if (header.tileCompression > 2) return say(UNSUPPORTED);
    const zoom = zoomRange(header);
    map.setMaxZoom(zoom.max);
    map.setMinZoom(zoom.min);
    map.fitBounds(headerBounds(header));
    (leafletLayer({ url: archive, flavor: "dark", lang: "en", maxDataZoom: zoom.data, attribution: "" }) as unknown as L.Layer).addTo(map);
  })().catch((err: unknown) => {
    // The header's own read: a refused answer, a directory compression `unpack` does not know, or bytes that are no archive.
    const text = err instanceof Error ? err.message : "";
    say(text.startsWith("Bad response code") ? NOT_FETCHED : text === "compression" ? UNSUPPORTED : UNREADABLE);
  });
  return {
    setCells(cells) {
      shapes.clearLayers();
      for (const c of cells) L.rectangle(c, { color: "#fafafa", weight: 1, fillOpacity: 0.18, interactive: false }).addTo(shapes);
    },
    destroy() {
      gone = true;
      map.remove();
    },
  };
}

const TEXT = "font-mono text-xs leading-relaxed text-muted-foreground";
const WORDS = "break-words [unicode-bidi:isolate]";

export const setKey = (s: Pick<TileSet, "publisher" | "id" | "version">): string => `${s.publisher}/${s.id}/${s.version}`;
/** A set as the picker names it: its own name, its version and the publisher's first characters (two publishers may use one id). */
const setLabel = (s: TileSet): string => `${plain(s.name, 80) || plain(s.id, 64)} ${plain(s.version, 40)} (${plain(s.publisher, 8)})`;

export default function MapTab({ sets, sources }: { sets: readonly TileSet[]; sources: readonly NearbySource[] | null }) {
  const [picked, setPicked] = useState("");
  const set = sets.find((s) => setKey(s) === picked) ?? sets[0];
  const url = set ? tileUrl(set) : null;
  const host = useRef<HTMLDivElement>(null);
  const handle = useRef<MapHandle | null>(null);
  const [problem, setProblem] = useState<{ url: string; text: string } | null>(null);
  const cells = positionCells(sources);
  const cellsKey = JSON.stringify(cells);

  useEffect(() => {
    if (!host.current || url === null) return;
    const opened = openMap(host.current, url, (text) => setProblem({ url, text }));
    handle.current = opened;
    return () => {
      handle.current = null;
      opened.destroy();
    };
  }, [url]);
  useEffect(() => handle.current?.setCells(cells), [url, cellsKey]);

  if (!set) return null;
  const failed = problem !== null && problem.url === url ? problem.text : null;
  return (
    <div className="flex flex-col gap-3" data-testid="nearby-map">
      {sets.length > 1 ? (
        <label className={`flex flex-wrap items-center gap-2 ${TEXT}`}>
          map
          <select className="min-h-11 max-w-full border border-border bg-background px-2 text-foreground" value={setKey(set)} onChange={(e) => setPicked(e.target.value)}>
            {sets.map((s) => (
              <option key={setKey(s)} value={setKey(s)}>
                {setLabel(s)}
              </option>
            ))}
          </select>
        </label>
      ) : null}
      {failed ? (
        <p role="alert" className="border border-dashed border-border p-3 font-mono text-xs leading-relaxed text-foreground" data-testid="map-problem">
          {failed}
        </p>
      ) : null}
      <div className="relative isolate border border-border">
        {/* The host stays in the tree when the file is unreadable: Leaflet owns its insides. */}
        <div ref={host} className="h-[28rem] w-full !bg-background" />
        <div className="absolute inset-x-0 bottom-0 z-[1000] max-h-32 overflow-y-auto border-t border-border bg-background/90 px-3 py-2 font-mono text-[11px] leading-snug text-foreground" data-testid="map-attribution">
          <p>{ODBL_NOTICE}</p>
          <p className={WORDS}>
            {setLabel(set)} · licence: {plain(set.licence, 200)}
          </p>
          <p className={WORDS}>{plain(set.attribution, 1024)}</p>
          <a className="inline-flex min-h-6 items-center underline" href={`${hrefTo("/settings/l8")}#credits`}>
            Credits
          </a>
        </div>
      </div>
      <p className={`max-w-prose ${TEXT}`} data-testid="map-note">
        Shaded squares are where Meshtastic radios said they were, as coarse as the radar draws them; {cells.length === 0 ? "none has reported a position." : "a square is a claim, not a proof."} 111 nodes share no position.
      </p>
    </div>
  );
}
