# superapp v2

A keyboard-first, touch-ready personal operating environment built on a **universal UI language** and rendered natively with [GPUI](https://gpui.rs/).

## Core Architecture

Read the full specification in [docs/DESIGN.md](docs/DESIGN.md).

- **Universal UI Language**: A small, expressive vocabulary of composable UI primitives (`Hero`, `List`, `Prose`, `Metadata`, `Editor`, `QueryLog`, `StatStrip`, etc.) capable of expressing every application cleanly with uniform typography, selectable text, and keyboard/touch parity.
- **Locus & Linear Hierarchies**: Structured workspaces where the active stage holds a single linear parent → child panel chain (each panel has at most one parent and one child), paired with an optional right-side **Sidebar** listing all hierarchies in the Locus.
- **Preview & Shared Footer**: Opening a child in preview keeps focus on the parent while showing both panels fully on screen. All panel actions live in a unified bottom **Footer** showing focused actions, preview actions, global records, and notifications.
- **Dedicated Navigation History & Local Undo**: Cross-app undo is removed. `Cmd+Z` / `Cmd+Shift+Z` route directly to the focused panel, while opening, closing, and switching panels/hierarchies/loci are tracked by a dedicated navigational history.
- **Overview Mode**: Bird's-eye spatial view of all Loci and hierarchies with full drag-and-drop reorganization (extract to new Locus, move to sidebar, transfer across Loci).

## Workspace Layout

- `docs/DESIGN.md` — Organized v2 product & UI specification.
- `crates/core/` — Pure, framework-agnostic v2 domain model (Locus, Panel, Hierarchy, Preview, Layout math, UI Language IR, Context provenance, Navigation History, Local Undo, Demo Apps).
- `crates/desktop/` — Native macOS/desktop GPUI prototype implementing the full shell, typography system, selectable text, shared footer, sidebar, launcher, context inspector, and drag-and-drop overview.

## Running the Desktop Prototype

```sh
cargo run -p superapp-desktop
```

## Running Tests

```sh
cargo test --workspace
```
