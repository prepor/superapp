# Superapp v2 — Design Specification

## 1. Vision: A Universal UI Language

Superapp v2 refines the mission of v1 around a single disciplined goal: establishing a **universal UI language**—intentionally constrained in its primitives, yet expressive enough to represent any application or workflow efficiently.

Rather than letting every app invent bespoke chrome, layout idioms, and interaction models, apps declare their interfaces using a shared grammar of semantic blocks, actions, and panel relationships. The shell owns spatial organization, typography, text selection, action presentation, navigation history, and device adaptation (desktop keyboard-first and mobile touch-only from the same underlying grammar).

---

## 2. Fundamental Building Block: The Reusable ListView

A single universal **ListView** component powers every collection across Superapp v2 (mailboxes, file directories, contacts, notes indexes, task roadmaps, SQL tables, backlinks, agent sessions, search results). Apps supply rows, tag definitions, and actions; the shell renders and operates every list uniformly.

- **Search & Structured Filtering**:
  - Press `/` (or tap the filter field) to search inline across all searchable columns.
  - Supports structured `@tag` syntax: boolean flags (`@unread`, `@starred`, `@dir`), field filters (`@from:elena`, `@ext:rs`, `@tag:design`), negation (`@not:unread`), and free-text substring search combined with AND semantics.
  - Typing `@` opens inline **tag & value autocomplete** (`↑`/`↓`, `Tab`/`Enter` to accept).
  - Invalid or unknown tags display clean inline diagnostics without discarding valid filter terms.
- **Multi-Selection (`Marks`)**:
  - Marks are stored by stable row key so selections survive filtering and live updates.
  - `Space` toggles mark on the cursor row; `Shift+↑`/`↓` extends range marks; `Cmd+A` marks all matching rows; `Esc` clears marks. On touch/pointer, tapping the left mark gutter toggles marks.
  - **Hidden Marks Band**: Marked rows temporarily hidden by the active filter remain selected and surface in a dedicated band above the visible rows, continuing to participate in batch verbs.
  - **Shared Footer Batch Verbs**: Whenever marks are active, the shared footer adapts to show batch actions with live counts (e.g., `Archive (3)`, `Mark Read (3)`, `Clear Marks`).
- **Live Preview & Stable Cursor**:
  - Walking rows (`↑`/`↓`, `j`/`k`) or single-clicking/tapping a row automatically **previews** the target in a child panel while keeping focus inside the list.
  - `Enter` (or double-click) promotes/opens the row with focus.
  - If a mutation causes the cursor row to stop matching the current filter (e.g. reading an item under `@unread`), it stays gently **retained** in place until the cursor moves or the filter changes.

---

## 3. Structural Model: Panels, Linear Hierarchies, and Loci

### 2.1 Panels
- A **Panel** is the primary independent UI unit in the system.
- Each panel has a typed identity (kind + arguments), a semantic title and eyebrow, a preferred width ceiling, a structured UI tree written in the universal UI language, a set of declared actions, and inspectable **Context**.

### 2.2 Locus
Superapp v2 replaces freeform workspaces with the **Locus**—a more structured, intentional workspace container.

- **Single Active Linear Hierarchy**: Inside a Locus, the main canvas presents exactly **one linear chain of panels** ordered from parent to child:
  - `Root → Child → Grandchild → ...`
  - Every panel has **at most one parent** and **at most one child**.
  - Opening a new child from a panel that already has a child replaces that child (along with its downstream descendants).
- **Optional Sidebar (Hierarchy Shelf)**:
  - Each Locus owns a list of **hierarchies** (each hierarchy is a self-contained linear chain of panels).
  - **Only one hierarchy is active** in the Locus at any given time.
  - The Locus's optional **Sidebar** lists these hierarchies, clearly marking the active hierarchy and letting the user switch active hierarchies or organize parked chains.

### 2.3 Panel & Hierarchy Operations
- **Launch Panel**:
  - Can open a panel in a **new Locus**.
  - Can open a panel in the **sidebar of the current Locus** (as a new hierarchy).
  - Can open/navigate into the active hierarchy.
  - **Existing Panel Handling**: When a launch target matches an already open panel, the launcher offers both:
    1. **Switch** to the existing panel where it lives, or
    2. **Move to Sidebar** — leave the current view intact and relocate that existing panel (with its child chain) into the current Locus's sidebar instead of switching away.
- **Extract & Move Existing Panels**:
  - Any existing panel can be **extracted into a new Locus** or **moved to the current Locus's sidebar**.
  - Moving or extracting a panel always carries its **entire child hierarchy** with it and **severs its parent link**.
- **Overview Mode**:
  - Provides a spatial overview of all Loci, their active hierarchies, and their sidebar hierarchies.
  - Every structural operation—extracting a panel subtree to a new Locus, moving a panel subtree to a sidebar, moving hierarchies between Loci, reordering, or activating—is directly operable via **drag and drop** on both desktop and mobile.

---

## 3. Preview & Shared Footer Action Space

### 3.1 Preview
- A **Preview** opens a child panel beside its parent **without moving focus** to the child.
- Focus stays in the parent panel (for example, stepping through items in an inbox or directory while reading each item live in the preview panel).
- Promoting/entering the preview moves focus into that child panel, making it a normal active member of the chain.

### 3.2 Shared Footer
- Panel actions are **removed from inside individual panels** and unified into a **shared footer space** spanning the bottom of the screen.
- This keeps panels visually calm, uncluttered, and typographically pure, while giving every action a single predictable home for both keyboard hints and touch taps.
- The footer surfaces four zones:
  1. **Focused Panel Actions**: Verbs available on the currently focused panel, with explicit keyboard accelerators and tappable affordances.
  2. **Preview Panel Actions**: Verbs available on the currently previewed child panel (visually distinguished with a secondary accent), enabling actions on a previewed item without switching focus.
  3. **Global Records**: Persistent shell state indicators (current Locus, navigation history depth/controls, panel count, sync/system records).
  4. **Notifications**: Non-intrusive live status messages and alerts anchored cleanly in the footer rather than floating over content.

---

## 4. Spatial Layout & Responsive Geometry

### 4.1 12-Unit Width System
- Screen width is divided into **12 layout units** (`12` = full screen width).
- Every panel declares its **maximum width** in units, constrained to **`4..=12`** (a panel is never narrower than **4 units**, i.e. 1/3 of screen width).

### 4.2 Sidebar Adaptation
- When toggled open, the **Sidebar** always occupies the **right 1/3 of the screen** (4 of 12 units).
- Panels in the main stage occupy the remaining 2/3 width and adapt seamlessly so nothing overflows or feels cramped.

### 4.3 Horizontal Scrollable Stage & Visibility Guarantees
- The main stage is a **horizontally scrollable space** displaying the active linear hierarchy left-to-right.
- **Focus Visibility Guarantee**: The **focused panel** is always 100% visible on screen.
- **Focus + Preview Guarantee**: When a preview panel is open, **both the focused panel and the preview panel** are guaranteed to be 100% visible on screen simultaneously. If the sum of their desired widths exceeds the available stage width (for instance, while the right sidebar is open), their rendered widths adapt proportionally within bounds so both remain completely on screen without clipping.

---

## 5. Visual Identity & Typography

- **Monochrome-First, Accent-Informed**:
  - The core canvas and surfaces use a refined, high-contrast monochrome palette (subtle surface steps rather than heavy black borders).
  - Purposeful **color accents** are reserved for meaningful signals: focus state, preview state, active Locus/hierarchy markers, destructive actions, and live notifications.
- **Modern Softness (Beyond v1's Squareness)**:
  - Replaces v1's stark square boxes and heavy 1pt borders with refined corner radii, quiet hairline separators, subtle tonal elevation, and generous breathing room.
- **Typography as Structure (Windows Phone / Metro Spirit)**:
  - Typography carries the visual hierarchy instead of ornate boxes or heavy chrome.
  - Large, light-to-regular **display headings** anchor each panel and Locus with calm authority and horizontal panorama flow.
  - Crisp, tracked **micro-eyebrows** label hierarchy position, panel kind, and section structure.
  - Clean readable body prose and tabular/monospaced technical values create clear contrast between reading content and operational data.

---

## 6. Text Selection

- **Selectable by Default**: All textual content across panels—prose, list descriptions, metadata values, headings, code/SQL views, and logs—is selectable and copyable (`Cmd+C`) by default, without requiring special "copy mode" toggles.

---

## 7. Panel Context (Provenance & Introspection)

Every panel exposes a structured **Panel Context** record (continuing and refining the v1 concept) describing:
1. **What the panel is**: Kind, canonical identity, and parameters.
2. **What it is about**: Title, summary, and subject entity.
3. **Hierarchy links**: Its parent panel (if any) and child panel (if any, including whether it is in preview).
4. **Data provenance**: The SQL queries used to materialize the panel's view.
5. **Available actions**: The complete catalog of actions currently exposed by the panel.

Context can be inspected live inside the shell or copied as structured Markdown (`Cmd+I`) for sharing with agents, notes, or external tools.

---

## 8. Undo/Redo vs. Navigational History

### 8.1 Local Panel Undo Only
- **No cross-app or shell-wide undo.** Global workspace undo is intentionally dropped.
- Applications implement undo/redo locally only where it makes semantic sense (e.g., text/note editing, draft composition, canvas manipulation).
- `Cmd+Z` (undo) and `Cmd+Shift+Z` (redo) are dispatched directly to the **currently focused panel**.

### 8.2 Dedicated Navigational History
- Navigating the environment is tracked independently in a **dedicated navigational history stack**.
- Recorded events include:
  - Opening panels (including preview / promote)
  - Closing panels
  - Switching focus between panels
  - Switching active hierarchies within a Locus
  - Switching between Loci
- Users can move **Back** and **Forward** through navigational history or open a visual History browser to jump directly to any prior location.

---

## 9. Input Philosophy: Keyboard-First, Touch-Ready

- **Keyboard-First**: Every single capability—panel focus traversal, previewing, invoking focused or preview actions, toggling the sidebar, launching/relocating panels, inspecting context, extracting to a Locus, navigating history, and entering Overview—is immediately accessible from the keyboard without touching a pointer.
- **Touch Parity**: The exact same UI language and spatial mechanics are designed to work smoothly with touch-only interaction on mobile (to be implemented for Android after the desktop prototype stabilizes):
  - Tapping footer action pills instead of pressing shortcuts.
  - Direct horizontal swipe across the linear hierarchy.
  - Drag-and-drop reorganization in Overview mode.
  - Single-tap sidebar reveal and hierarchy switching.

---

## 10. Prototype Scope & Roadmap

1. **Phase 1 (Current — Desktop Prototype in GPUI)**:
   - Establish clean `v2` repository and architecture (`core` + `desktop`).
   - Implement the Universal UI Language primitives and demo apps (Mail, Notes with local undo, Files/SQL Inspector, Agent/Tasks) to stress-test the grammar.
   - Implement Locus, linear parent→child hierarchy, Preview, 12-unit responsive width math, right 1/3 Sidebar, Shared Footer (focused + preview actions + global records + notifications), Default Selectable Text, Panel Context inspection/copy, Local Panel Undo, Dedicated Navigational History, Launcher (open in new Locus / sidebar / move existing to sidebar), and Overview mode with full drag-and-drop.
2. **Phase 2 (Iteration & Refinement)**:
   - Iterate on aesthetics, motion, typography, and Universal UI Language ergonomics based on real usage.
3. **Phase 3 (Data Substrate & Android)**:
   - Connect live SQLite store / sync and port the same shell & UI language to Android touch.
