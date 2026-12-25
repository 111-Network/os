// Storage page, Publishing and Serving (os/8-storage/README.md §15.4). Its own lazy chunk `l8-hub`, imported by the `l8` page only on a node
// with `hub_role`, so a member never downloads the hub-only sections.
import type { StorageSettings } from "../../../lib/api/types";
import { PublishingSection } from "./publishing";
import { ServingSection } from "./serving";

export default function HubSections({ settings, loopback }: { settings: StorageSettings | undefined; loopback: boolean }) {
  return (
    <>
      <PublishingSection />
      <ServingSection settings={settings} loopback={loopback} />
    </>
  );
}
