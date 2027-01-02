---
name: pVisor
description: Beyond Containers. Built for Agents.
colors:
  accent: "#a8cefa"
  accent-light: "#c8e0fc"
  accent-dark: "#4998f4"
  panel: "#102138"
  code: "#0d1b2e"
  line: "#304964"
  muted: "#aebed2"
  flow: "#8adbc5"
  checkpoint: "#f0c17e"
  conflict: "#ffaba5"
typography:
  display:
    fontFamily: "Adwaita Sans, system-ui, sans-serif"
    fontSize: "72px"
    fontWeight: 700
    lineHeight: 1.06
    letterSpacing: "-0.04em"
  display-zh:
    fontFamily: "Adwaita Sans, system-ui, sans-serif"
    fontSize: "72px"
    fontWeight: 700
    lineHeight: 1.17
    letterSpacing: "-0.035em"
  headline:
    fontSize: "36px"
    fontWeight: 600
    lineHeight: 1.3
    letterSpacing: "-0.035em"
  guide-title:
    fontSize: "1.8rem"
    fontWeight: 650
    lineHeight: 1.2
    letterSpacing: "-0.025em"
  body:
    fontFamily: "Inter, -apple-system, BlinkMacSystemFont, Helvetica, Arial, sans-serif"
    fontSize: "0.75rem"
    lineHeight: 1.8
    letterSpacing: "-0.01em"
  action:
    fontSize: "14px"
    fontWeight: 650
    lineHeight: 1.2
  command:
    fontFamily: "JetBrains Mono, ui-monospace, SFMono-Regular, Menlo, monospace"
    fontSize: "15px"
    lineHeight: 1.75
  playback:
    fontFamily: "ui-monospace, monospace"
    fontSize: "13px"
    lineHeight: 1.4
  mechanism:
    fontSize: "16px"
    fontWeight: 600
    lineHeight: 1.25
    letterSpacing: "-0.025em"
  comparison:
    fontSize: "15px"
    fontWeight: 600
    lineHeight: 1.8
rounded:
  control: "4px"
  mechanism: "7px"
  action: "8px"
  simulation: "9px"
  dialog: "12px"
  terminal: "16px"
  workflow: "18px"
spacing:
  cell-gap: "8px"
  action-gap: "10px"
  diagram-gap: "12px"
  toolbar-inset: "16px"
  action-inset: "18px"
  command-inset: "20px"
  section-compact: "32px"
  section: "56px"
components:
  masthead:
    backgroundColor: "#ffffff"
    textColor: "#061a39"
  navigation-tab:
    height: "2.4rem"
  button-primary:
    backgroundColor: "#145bcd"
    textColor: "#ffffff"
    typography: "{typography.action}"
    rounded: "{rounded.action}"
  button-primary-hover:
    backgroundColor: "#0e439a"
  button-film:
    backgroundColor: "#ffffff"
    textColor: "#092957"
    typography: "{typography.action}"
    rounded: "{rounded.action}"
  command-switch:
    rounded: "{rounded.action}"
  command-switch-checked:
    backgroundColor: "#142840"
    textColor: "#ffffff"
  install-command:
    backgroundColor: "#0d1b30"
    textColor: "#e8eef8"
    typography: "{typography.command}"
    rounded: "{rounded.terminal}"
  playback-speed:
    backgroundColor: "#192e48"
    textColor: "#dae7f7"
    typography: "{typography.playback}"
    rounded: "{rounded.control}"
  task-selected:
    backgroundColor: "#1a334e"
    rounded: "{rounded.control}"
    padding: "10px"
  task-applied:
    textColor: "#80dac0"
  task-conflict:
    textColor: "{colors.conflict}"
  workspace-pin:
    textColor: "{colors.checkpoint}"
  comparison-value:
    textColor: "#ffffff"
    typography: "{typography.comparison}"
  workflow-link:
    rounded: "{rounded.workflow}"
    padding: "22px"
  mechanism-card:
    backgroundColor: "{colors.panel}"
    textColor: "#e9eef8"
    rounded: "{rounded.mechanism}"
  mechanism-card-hover:
    backgroundColor: "#142840"
  film-dialog:
    backgroundColor: "#0d1b30"
    textColor: "#ffffff"
    rounded: "{rounded.dialog}"
---

# Design System: pVisor

## Overview

**Creative North Star: "The π Field / 计算矩阵"**

Seen up close, the field is made of independent cells. At a distance, the raised blue cells form the π from the original wordmark. The illustration carries the identity while the title, version and actions stay readable as text.

The white masthead gives way to a dark work surface. On that surface, a reader can follow a command, trace a task across the timeline or compare measurements. Use alignment and labels to connect related evidence, and reserve motion for changes the reader can follow.

**Key Characteristics:**

- A white field for the mark and a blue grid for technical content.
- Short, strong headings in both languages; fixed-width text for commands and traces.
- Selection, execution and acceptance have distinct visual cues.
- Labeled branches for alternatives and aligned values for comparisons.

## Colors

`colors` records shared CSS variables. Values declared directly on an element stay with its component. The JSON tonal ramps are derived swatches for inspection, not extra site colors.

### Primary

Action blue marks the primary link and keyboard focus on white. Its deeper shade is the hover state. On dark surfaces, ice blue (`--md-accent-fg-color`) marks links and focus. The field uses its own range of blues for light falling across the cells.

**The Surface Rule.** Choose the focus color from the surface beneath the control: action blue on white, ice blue on dark panels.

### Neutral

Use ink on the white masthead. The reading surface fades from `#1a3d68` through `#0d1b30` to `#07090f` beneath a 52 × 48px grid. Panels sit above this surface; toolbars separate controls from content. Articles inherit Zensical's slate foreground (`rgba(239,245,252,.9)`) and use the code token for code blocks.

### Status

Mint accompanies applied changes and passing checks. Diagrams use a lighter mint for flow and amber for checkpoint and private-state details. Coral marks failed tests and conflicts. A task's individual color follows its branch and selection edge; it does not indicate success.

## Typography

The home surface starts with Inter and falls back to the platform sans. The display face is Adwaita Sans where installed. The [artwork generator](docs/overrides/assets/logos/generate.py) uses Noto Sans CJK SC for Chinese lettering in raster assets. Browser text uses the available local glyphs.

### Hierarchy

- **Display.** Display and headline sizes in the tokens are upper bounds. The masthead scales with `clamp(40px, 4.9vw, 72px)` and switches to `clamp(30px, 9.1vw, 54px)` at 760px. Balance English across 9.8em; allow normal Chinese wrapping across 8.2em with the taller `display-zh` line height.
- **Headings.** Homepage section headings use `clamp(25px, 2.5vw, 36px)`. A reader scanning them should understand the argument without playing the demo. Guide titles shrink to 1.5rem at 600px; their second-level headings use 1.15rem at weight 650.
- **Body.** Article text uses the theme's rem scale. A guide's opening paragraph uses 0.86rem/1.75. Set the four pillar names at 18px beside the 15px/1.65 explanations, moving the names above the text on phones.
- **Code and controls.** JetBrains Mono is the theme code face. Terminal examples use 15px/1.75 on desktop, 13px on phones. Simulation labels and log entries use 12–14px. Give touch controls at least 44px of height.

**The Evidence Rule.** Keep each value and its unit together. Align comparable results in one column and name the baseline in the same view.

## Layout

The [homepage](docs/overrides/home.html) spans up to 1440px with `clamp(20px, 5vw, 72px)` gutters. Its masthead shares the content inset and places the text-free field at the right edge (56% width). State what a VM isolates and what optional staging controls before the actions. Guides use a 48rem reading measure inside the native navigation shell.

Pair a decision with the evidence needed to make it: a workload beside four constraints, a file version beside its branch diagram, or a command beside its prerequisites. Use thin horizontal rules and generous section padding. The [homepage brief](.impeccable/surfaces/docs-overrides-home-html.md) owns the reading order and examples.

| At or below | Change |
| --- | --- |
| 1100px | Place each mechanism diagram beside its explanation. Move the inspector below history and tasks; summarize the selection below its row. |
| 980px | Stack paired content in reading order within 780px. Contain the field in the right half. |
| 800px | Stack heading actions and use three columns for chapter controls. |
| 760px | Place the field in normal flow after the actions, up to 450px wide. |
| 600px | Stack pillars, main diagrams and simulation panes. Reduce section padding and hide the film duration, not the play label. |

Zensical owns the desktop tabs, mobile drawer, search, language picker and table of contents. Its desktop navigation breakpoint is 76.25em. Preserve the article and fragment when changing languages.

## Elevation & Depth

Depth belongs to the raised π cells. The underlying interface uses neighboring tones and thin borders. The language menu inherits Zensical's `--md-shadow-z2`; the film dialog dims the page with `rgb(4 16 36 / 78%)`.

**The Selection Rule.** A selected task gains a matching border and a 2px inset stripe in its branch color. Its status label still says what happened.

## Shapes

Controls inside the simulation have the smallest corners. The command switch and masthead actions share a radius. The dialog, terminal and workflow links use successively larger radii. Clip the terminal header and body together. Keep the field square at the page edge and preserve the [wordmark's proportions](docs/overrides/assets/logos/README.md).

## Components

- **Navigation.** The active tab has a thin bottom rule and full opacity. Hover and focus brighten inactive labels without moving the rule. Keep the header above the tabs when scrolling.
- **Masthead actions.** The filled start link and outlined film link share a 46px minimum height, 18px horizontal padding and a 10px gap. At 980px the padding drops to 12px, then 10px at 600px. The film link opens a native dialog on supported browsers and links to the localized media kit otherwise. Closing the dialog pauses playback.
- **Branch diagrams.** Draw the ongoing work as a straight blue line and a separate attempt as a curved branch. Label the pinned square and both destinations, including the file version used for the new run. Amber marks the saved state, not a successful test. Keep platform and build requirements visible in the caption.
- **Disclosures.** Use a native summary with a visible marker and keyboard focus. Put optional demonstrations and supporting diagrams inside; keep prerequisites, safety conditions and the primary decision outside. A direct fragment must reveal the content it names.
- **Command examples.** Use native radios with focus on the visible label. Give each example a unique copy target and a toolbar separate from the code. Wrap long lines without changing copied text.
- **Task inspector.** The [simulation](docs/overrides/home-demo.html) pairs a history graph with a task grid and file inspector. Selecting a branch or inspecting files pauses playback. Keep focus on the selected control. Show additions and removals with signs as well as color. Explain which edit was preserved. Disabled playback buttons use 40% opacity.
- **Mechanism links.** Each [main mechanism](docs/overrides/home-mechanisms.html) links a short explanation, a 10:7 SVG and a boundary or cost. Align the diagrams across each row. Keep supporting links in a disclosure below. The diagram must remain understandable when paused.
- **Measurements.** Give each experiment its own table. Name the build and workload, link the column headings to the source, and right-align tabular figures. Use 14px on phones. Keep sample size and trade-offs below each comparison.

The [site styles](docs/overrides/assets/stylesheets/extra.css) own the shell and guide layout. The [showcase styles](docs/overrides/assets/stylesheets/home-showcase.css) and [playback code](docs/overrides/assets/javascripts/home-demo.js) own the interactive states. Change these sources, not the generated site.

## Do's and Don'ts

### Do:

- **Do** use the supplied π artwork and keep the localized title selectable.
- **Do** keep focus visible on both surfaces and retain keyboard access to the timeline.
- **Do** pause offscreen motion, honor reduced motion and preserve a manual pause.
- **Do** keep a measurement's unit, baseline and limitations with the result.
- **Do** label the file state a test covered, even when the diagram is static.

### Don't:

- **Don't** redraw the wordmark or use the number of cells as a capacity claim.
- **Don't** turn a tutorial or a simulated test result into the product identity.
- **Don't** use a branch color alone to signal acceptance, failure or conflict.
- **Don't** copy the masthead treatment into every guide or replace the native documentation navigation.
