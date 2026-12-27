// Settings, Storage: /settings/l8 (os/8-storage/README.md §15.4): Disk, Space set aside, Datasets, Export and Credits (and, on a hub, Publishing and Serving). The page is its own lazy chunk `l8`,
// and Layer 8's adapter is imported lazily by the store: nothing of them loads until the person opens it. Every figure is the node's,
// computed on request; a `storage` frame or `reset` reads it again (lib/api/store.ts). No poll, no timer.
import { Component, lazy, Suspense, useEffect, useSyncExternalStore, type ReactNode } from "react";
import { Button } from "../../../components/button";
import { Empty } from "../../../components/empty";
import { SectionHeader } from "../../../components/section-header";
import { apiStore } from "../../../lib/api";
import { useFabric, useStatus } from "../../../lib/api/hooks";
import { layerBySlug } from "../../../lib/layers";
import { CreditsSection } from "./credits";
import { DatasetsSection } from "./datasets";
import { DiskSection } from "./disk";
import { ExportSection } from "./export";
import { Note, SpaceSection } from "./space";
import { watchStorage } from "./watch";

// Publishing and Serving are the chunk `l8-hub`, asked for only on a node with `hub_role` (§15.4).
const HubSections = lazy(() => import("../l8-hub"));

/** A chunk that cannot be fetched (the link is down, or an update renamed it) costs its own sections, not the whole page. */
export class HubBoundary extends Component<{ children: ReactNode }, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  render() {
    if (!this.state.failed) return this.props.children;
    return (
      <div>
        <Note>Publishing and serving could not be loaded. Reload the page to try again.</Note>
        <Button size="sm" onClick={() => window.location.reload()}>
          Reload
        </Button>
      </div>
    );
  }
}

export function StorageSettings() {
  const layer = layerBySlug("l8")!;
  const get = () => apiStore.getState().storage;
  const storage = useSyncExternalStore(apiStore.subscribe, get, get);
  const status = useStatus();
  const fabric = useFabric();
  useEffect(() => watchStorage(apiStore, true), []);

  return (
    <div className="flex flex-col gap-6" data-testid="storage-settings">
      <SectionHeader level={1} kicker={`Layer ${layer.n}`} title={layer.title} />
      {storage === null ? (
        <Empty kicker="unavailable" title="Storage is not reported yet">
          The node has not sent its Layer 8 figures. If this node is older than Layer 8 it has none; otherwise this fills in once it answers.
          <div className="mt-3">
            <Button size="sm" onClick={() => void apiStore.refreshStorage()}>
              Try again
            </Button>
          </div>
        </Empty>
      ) : (
        <>
          <DiskSection disk={storage.disk} />
          {/* Only a session the node calls loopback may change anything; until it says so, the controls stay off. */}
          <SpaceSection storage={storage} loopback={status?.auth.loopback === true} hub={fabric?.settings.hub_role === true} />
          <DatasetsSection settings={storage.settings} loopback={status?.auth.loopback === true} />
          {fabric?.settings.hub_role === true ? (
            <HubBoundary>
              <Suspense fallback={<Note>Loading publishing and serving.</Note>}>
                <HubSections settings={storage.settings} loopback={status?.auth.loopback === true} />
              </Suspense>
            </HubBoundary>
          ) : null}
          <ExportSection />
          <CreditsSection />
        </>
      )}
    </div>
  );
}

export default StorageSettings;
