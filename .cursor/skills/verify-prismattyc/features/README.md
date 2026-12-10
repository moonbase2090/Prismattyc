# Prismattyc verification map

Read this index before selecting proof. Each feature file names the user entry points, prerequisites, observable results, and limitations. This map covers six feature groups; it is not a claim that every application action has a recipe.

- [Sessions and mail](sessions-mail.md): real shell output, pane inspection, lifecycle events and `pmux wait`, mailbox claim/commit, live process preservation, and `pmux dir list` directory listings.
- [Saved spaces](spaces.md): create, save, open, rename, and delete saved definitions while sessions remain alive.
- [Desktop UI](desktop.md): native rail deletion, session naming, restart rendering, settings and plug-in management, complete updates with session restoration, and macOS Dock restoration.
- [Native terminal sessions](native.md): direct local activation, grid and uploaded images, source recovery, retained endpoints, image budgets and animation.
- [Windows](windows.md): installer lifecycle, matched plug-in provenance, launcher repair, console newlines, and new-pane shell selection.
- [Agent activity](activity.md): headless ingestion, bounded hook-profile edits, contained monitor and connector, native mouse input, grants, native MCP, bundle identity, and updater migration.

Before a release, run the [release smoke matrix](../../../../docs/release-smoke.md) on macOS, Linux and Windows; it reuses these recipes against the shipped packages.

Start each CLI feature with the skill's fresh private daemon. Desktop fixtures own separate windows and data. Check doctor before driving and after surprises. Do not share sockets, artifact paths, or build targets between concurrent writers.

Record feature and entry point, tested revision, OS/backend, command, action, visible result, and durable side effect. Capture both action and result for UI changes. An unreachable entry needs the attempted command and missing prerequisite; another platform's pass does not verify it.
