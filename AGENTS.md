# Agent instructions

## Submodules

Commit a change in a submodule under `external/` on the branch that `.gitmodules` names for it, such as `context-switch` for gemini-live-rs. Only the context-switch repository itself gets a new working branch per change, and its commit moves the submodule pointer.
