# Cleanup readiness

Do not remove the source worktrees, integration worktree, baseline snapshot, local extracted data,
targets or raw benchmark outputs without the owner's instruction. The baseline source snapshot is
outside Git and includes ignored local game-derived data; it must not be committed or distributed.
Build directories and temporary smoke logs are local artifacts. Confirm the final working-tree
status and retain binary hashes and evidence before any future cleanup.
