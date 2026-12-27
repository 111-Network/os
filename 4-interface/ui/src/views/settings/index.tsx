// Settings (spec section 6.7). The router sends `/settings` and `/settings/:layer` here:
// no param = Essentials, `l5` = Messaging & data, `l6` = Transport, `l7` = Relay & presence, `l8` = Storage and `l9` = Repairs (real controls), the other `l0`..`l9` = a layer page, anything else = 404.
import { useParams } from "wouter";
import { Empty } from "../../components/empty";
import { ButtonLink } from "../../components/button";
import { layerBySlug } from "../../lib/layers";
import { hrefTo } from "../../app/location";
import { lazy } from "react";
import { Essentials } from "./essentials";
import { LayerPage } from "./layer-page";
import { MessagingSettings } from "./messaging";

// Layers 6, 7, 8 and 9 each have their own lazy chunk (D21: at most 64 KB gzip).
const TransportSettings = lazy(() => import("./l6"));
const RelaySettings = lazy(() => import("./l7"));
const StorageSettings = lazy(() => import("./l8"));
const RepairsSettings = lazy(() => import("./l9"));

export default function SettingsView() {
  const { layer } = useParams<{ layer?: string }>();
  if (layer === undefined) return <Essentials />;
  if (layer === "l6") return <TransportSettings />; // Layer 6: adapters, order, posture, region, relays, lists, components, confirmations (l6/)
  if (layer === "l7") return <RelaySettings />; // Layer 7: presence, gateway and carrier, paired hubs, discovery, updates, metered (l7/)
  if (layer === "l8") return <StorageSettings />; // Layer 8: disk, space set aside, export (l8/)
  if (layer === "l9") return <RepairsSettings />; // Layer 9: the verdict, Needs you, the Timeline, the Changes (l9/)
  if (layer === "l5") return <MessagingSettings />; // Layer 5 has real rows (messaging.tsx); the other layer pages are structure only
  const info = layerBySlug(layer);
  if (!info) {
    return (
      <Empty
        kicker="404"
        title="No such layer"
        action={
          <ButtonLink href={hrefTo("/settings")} size="sm">
            Back to Essentials
          </ButtonLink>
        }
      >
        There is no settings page for “{layer}”. Layers are l0 to l9.
      </Empty>
    );
  }
  return <LayerPage layer={info} />;
}
