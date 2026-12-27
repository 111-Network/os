// The verdict and the store line (os/9-evolution/README.md §14.1, §4.1 rule 4).
import { hrefTo } from "../../../app/location";
import type { RepairsStatus } from "../../../lib/api/types";
import { openText, storeLine, verdictText } from "./model";

export function Verdict({ status }: { status: RepairsStatus }) {
  const store = storeLine(status.store);
  return (
    <div className="flex flex-col gap-1 border border-border p-4" data-testid="repairs-verdict">
      <p role="status" className="text-lg text-foreground">
        {verdictText(status)}
      </p>
      <p className="text-xs text-muted-foreground">{openText(status)}</p>
      {store ? (
        <p className="text-xs text-destructive" data-testid="repairs-store">
          {store.text}
          {store.href ? (
            <>
              {" "}
              <a className="underline" href={hrefTo(store.href)}>
                Export on the Storage page
              </a>
            </>
          ) : null}
        </p>
      ) : null}
    </div>
  );
}
