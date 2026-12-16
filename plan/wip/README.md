# plan/wip — rows started and not landed

One patch per row that an agent had started when the 2026-12-13 stop came (the owner's graceful stop, then the weekly usage limit).
Each applies alone to the tree it was written on (`git apply plan/wip/<row>.patch`); together they recompose the working tree as the
agents left it. Where each row's chain stands and what it still owes: `plan/HANDOFF-2026-11-15.md`, "Parked as patches". A row that
lands deletes its patch in the same commit.
