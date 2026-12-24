// When a Layer 8 view reads `GET /storage` (os/8-storage/README.md §15.4, §16.6 (8)). No React and no DOM: the chat view's notice and
// the Storage page both mount it in an effect. No timer: it listens to the store it already has.
import type { apiStore } from "../../../lib/api";

export type StorageSource = Pick<typeof apiStore, "getState" | "subscribe" | "refreshStorage">;

/**
 * Read now (`always`, or while nothing is loaded), and again when the stream comes back while the slice is still empty: the store's own
 * `reset` refetch covers only a loaded slice, so a first read that failed would otherwise never be repeated. Returns the unsubscribe.
 */
export function watchStorage(store: StorageSource, always: boolean): () => void {
  let read = always || store.getState().storage === null ? store.refreshStorage() : Promise.resolve();
  let open = store.getState().connection.state === "open";
  return store.subscribe(() => {
    const now = store.getState().connection.state === "open";
    // After the read in flight, so that one still on its way is not asked twice.
    if (now && !open)
      void read.then(() => {
        if (store.getState().storage === null) read = store.refreshStorage();
      });
    open = now;
  });
}
