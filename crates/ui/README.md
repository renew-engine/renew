# renew-ui

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/ui) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

The engine's user interface, simulation side: everything about an
interface except drawing it. Two layers live here.

- **`renew_ui::kit`** — the game UI framework: an element tree with
  flex, grid and anchored layout, style sheets and themes, transitions
  and keyframed animation, a full widget set, pointer, keyboard and
  gamepad interaction, data binding, and a renderer-agnostic draw
  list. This is what a game builds its menus and HUD with.
- **`renew_ui::Ui`** — the compact tree: a fixed-capacity arena with a
  small flex subset, state tables and a versioned document blob, held
  to zero steady-state allocation. Compiled documents instantiate into
  it. It is described under [The compact tree](#the-compact-tree).

Both are fixed-point (`renew_fixed::Fixed`) and deterministic: no
float, no clock, no hash order. The same inputs give the same
rectangles, the same events and the same digest on every machine.
Drawing lives in `renew-ui-render`.

Machine-readable facts — maturity, dependencies, core status — live in
this crate's manifest metadata (`Cargo.toml`, `[package.metadata.renew]`).

## The kit

```rust
use renew_ui::kit::*;

let mut ui = Interface::new();
ui.set_viewport(1920, 1080);
ui.set_scale_mode(ScaleMode::ScaleWithScreen {
    reference: (1920, 1080),
    fit: ScreenMatch::WidthOrHeight(Fixed::ONE),
});
let menu = ui.panel(ui.root());
let play = ui.button(menu, "Play");

// every frame
ui.input(InputEvent::PointerMoved { x: 400, y: 300 });
ui.update(dt, &BakedMetrics);
for event in ui.drain_events() {
    if event == Event::Click(play) { /* start */ }
}
let mut list = DrawList::default();
ui.draw(&BakedMetrics, &mut list);   // hand to a renderer
```

### What exists

**Layout.** Border-box sizes in pixels, percent or from content;
min/max and aspect ratio. Flex rows and columns with grow, shrink,
basis, wrap, gap, reverse, six justifications, four alignments and
per-child `align_self`. Wrapping text in a row gives way by default
(an explicit shrink of zero opts out); in a column an item sized by
its content never shrinks below it, so paragraphs keep their lines and
a scroll view of them scrolls. Grids with fixed, fractional and content
tracks, spans, explicit and automatic placement. Radial containers
space their children around a centre, over a full turn or an arc.
Absolute elements
attach by anchors (corner, edge and stretch presets), a pivot and
offsets. `z_index` orders siblings. Overflow clips. The root fills the
display's safe area. `ScaleMode` maps logical to physical pixels —
constant, or scaled to a reference resolution by width, height, a
blend of the two, expand or shrink — times a DPI scale.

**Styling.** The theme's rules and the game's own sheet are separate
layers, so a theme switch keeps the game's rules. A `Look` per element: fill (solid or two-stop linear
gradient), border, per-corner radii, shadow, opacity, text style, a
draw-time transform and a transition. `StyleSheet` rules select on a
class and on states (hover, pressed, focused, disabled, checked,
selected, open, dragging, drop-hover); less specific rules apply
first, then sheet order, then inline overrides. Text colour, size,
face and weight inherit. `Theme` builds a sheet for every built-in
class from `Tokens`; dark, light and high-contrast themes ship.
Changes to a resolved style transition with a duration, delay and
easing (including cubic Bézier and steps); keyframed `Animation`s run
over the same properties, pixel sizes included.

**Widgets.** Label (inline markup for bold, slanted, underlined,
struck-through, colour, size and inline images; wrap,
ellipsis, line limit, shrink-to-fit, halo, typewriter reveal), image (tint,
nine-slice, horizontal, vertical and radial fill amounts, ellipse and
ring masks), panel, button, hold-to-confirm button, toggle, checkbox,
radio group, segmented control, slider, progress bar, pip meter,
scroll view (wheel, drag with inertia, draggable bars, page keys),
virtualised lists and grids, tabs (with shoulder-button cycling),
dropdown, arrow selector, popup (context) menu, one-line text input
(selection, clipboard events, character limit), tooltip, modal stack,
toast, draggable window, tree view, input-prompt rows that follow the
active device, and elements anchored to a projected world point.

**Interaction.** Hit testing through stacking, clips and scrolling.
Hover, press, click, secondary click, drag and drop with payloads.
Focus by pointer, tab order, and directional nearest-neighbour
navigation with explicit links, focus scopes that trap (modals,
popups), auto-scroll to the focused element, key and direction repeat.
The focus ring shows from the start (so focus a game sets on its
first screen is visible) and after keys or a pad, and hides after a
pointer press; `set_input_device` and `set_focus_visible` let the game
say which applies.
Everything the interface decides comes out as an `Event` carrying
element ids.

**Data.** `bind` ties an element's text, value, checked state,
selection, visibility, enabled state, fill amount or field contents to
a key; `set_data` updates only what changed, and widgets the player
changes write back. `set_text_key` and `localize` are the hook for a
string table.

**Text.** Layout measures through the `TextMetrics` trait in `Fixed`.
`BakedMetrics` is the built-in ASCII face at any size; real fonts
implement the trait (`renew-ui-render` does, over `renew-font`).

**Documents.** `Interface::adopt` rebuilds a compact tree — one
instantiated from a compiled document — as kit elements with the same
layout, so a document-authored screen can carry kit widgets and be
drawn by the kit's renderers.

**Accessibility.** `set_text_scale`, `Theme::high_contrast` (every
enabled ink and ground pair at least seven to one; disabled controls,
which contrast rules exempt, are dimmer), `set_reduced_motion`,
`navigation_order` and `set_nav_order`.

### Contract

- Layout is in logical pixels, origin top-left, y down; input arrives
  and the draw list leaves in physical pixels. Colours are authored
  sRGB with straight alpha. Time is seconds, passed in.
- A stale `ElementId` misses everywhere; it never names another
  element. Building under a stale parent builds nothing and answers
  `ElementId::NONE`.
- Focus and the press never rest on an element that is hidden,
  disabled or removed; every move of focus is an event. Focus on an
  element hidden or disabled moves to the focusable element nearest to
  where it was; after a removal the next direction press goes there.
- Every number a caller passes is survived: sizes, counts, ranges and
  scales that are zero, negative, reversed or enormous give a bounded,
  documented result, never a panic or unbounded work. Virtual lists
  realise at most 4096 rows. Explicit grid rows are clamped to 1024;
  the automatic flow adds at most one row per child, and a child pushed
  out of every row is left out (not laid out, drawn or hit), never
  stacked on another.
- Any number of pointer events between two updates gives the same
  result as one: drags are measured from the press.
- `update` allocates nothing in a frame where nothing changed; `draw`
  reuses the list it is given.
- `Interface::digest` folds the pointer, the hover, press and focus
  ids, every decision made, the interaction state that shapes the next
  input (capture, drag, open popup, where focus last was, pending
  focus and refreshes, held keys) and each live element's identity,
  flags, state bits, solved rectangle, scroll offset, text and widget
  value. Authored styles and wiring, animation progress, timers and
  queued events are left out (the rustdoc lists them); styles reach the
  digest through the rectangles and states they cause.
- Layout depth is capped at `MAX_DEPTH`; deeper subtrees are not laid
  out.

### What is not there

Multi-line text editing and input-method composition; in the one-line
field, undo, word movement, double-click selection, password and
numeric modes (the caret does step whole clusters); wrap-around in
directional navigation; overscroll, snapping and smooth wheel
scrolling; incremental layout (any layout change re-solves the whole
tree, so the cost of one change grows with the number of live
elements — a list of thousands of rows belongs in a virtual list,
which keeps only the rows in view alive); right-to-left
and complex-script shaping (measurement is per character with pair
kerning); a real italic or bold face picked from a family (both are
synthesised); multi-stop and radial gradient
fills; per-corner hit testing (hits use the box); a selector language
beyond one class plus states; a document format of the kit's own
(documents compile to the compact tree, which `adopt` brings across
without its state tables); screen-reader output.

## The compact tree

## Shape

Nodes live in one arena, linked intrusively: parent, first and last
child, previous and next sibling. Children keep insertion order —
document order — which is the order every later consumer (layout,
drawing, hit-testing) walks them in. No node owns a collection, so the
steady state allocates nothing: insertion pops a free slot, removal
pushes one back, and the arena never grows. A test holds the tree to
that promise with a counting allocator: after construction, insert,
remove, and walk touch the heap exactly zero times.

## Addressing

A `NodeId` is a slot index plus the generation the slot carried when
the node was created. Removing a node bumps its slot's generation, so
every id that named it goes stale at once and stays stale forever —
the generation is 64 bits, and no physical run recycles one slot often
enough to see it repeat. A stale id is data, not a fault: every
operation given one misses — `None`, `false`, an empty iterator, or
`UiRefused::MissingParent` — rather than panicking or touching the
slot's new tenant.

That promise is scoped to the tree that issued the id. A `NodeId`
carries no memory of its tree: two trees issue the same id sequence,
so an id used on the wrong tree is not detected — it may miss, or it
may name an unrelated node. Holding ids across trees is a logic
error. The raw halves of the address are public for presentation,
which keys its snapshots by them; they are never a serialization.

Styles carry one visual field — an integer premultiplied background,
transparent by default — which presentation converts to its own
vocabulary; richer visuals arrive with the compiled style tables.
The solver's arithmetic type is re-exported as `Fixed`, because the
API speaks it.

The `document` module reads the compiled document blob: an
eight-byte magic, a version refused outright when unknown, whole-file
size accounting checked before any entry, and a canonical tree form —
records in depth-first order under a forward-parent rule, dead size
bits required zero — so no cycle, orphan, forward reference, or
second spelling of the same tree survives `Document::read`, and
instantiation never re-checks. `capture` is the exact inverse for
every accepted blob, used by the round-trip oracle and one day by the
compiler's writer. The blob carries structure, base styles, and
the compiled state tables in version 2 — a first-use-ordered pool of
resolved patches with no dead freight, and a per-node index for every
state combination — the evolution the version field was built for. Being a parser of external data, it is fuzz-covered
from its first commit, and the recorded corpus replays as a
merge-gating test that also holds the canonical identity.

The `text` module holds the baked face's integer advance table and a
pure-integer `measure` — the same sum on every target, which is what
lets a simulation size a button to its label without a float or a
rasterizer anywhere near the digest. The table is generated by the
presentation crate's bake and committed; characters outside the baked
range measure as the question mark they will draw as.

## Bounds

`UiLimits` fixes the arena's size at construction (zero clamps to one:
a tree exists to hold at least its root). A full tree refuses insertion
with `UiRefused::Full` and stands unchanged. Nothing here grows, and
nothing here panics on data — the two refusals are the API's whole
error vocabulary, and property tests drive random operation sequences
against the tree's invariants: reachability matches the live count,
children and parents agree, capacity is a wall, and stale ids miss
everywhere at once.

## Layout

`solve` turns styles into absolute rectangles, the root filling the
viewport. The v0 surface is deliberately small — row and column
containers; pixel or content-driven sizes; start, centre, and end
placement on both axes; margin, padding, gap; and integer `grow` —
with the rest of flexbox landing when a real document needs it.

Everything is `Fixed` (Q47.16), so a solve is integer arithmetic
under the hood, the same on every target by construction. A test
builds the same tree twice and compares every rectangle to the bit,
and the `ui_digest` scenario below carries the claim to the
cross-target comparison lane. Leftover space
among growers is shared by largest remainder over raw fixed-point
units — shares sum to the leftover exactly, property-tested, with
ties breaking toward the earlier sibling. Both passes are iterative
(the tree is data, and data must not choose the stack depth), run in
scratch buffers sized at construction, and re-solving allocates
nothing — the same counting-allocator gate holds both promises.
Solving is retained behind one dirty flag: a clean tree with an
unchanged viewport returns without walking. Exact per-node damage
arrives with the compiled style tables.

## Input and decisions

The event surface is integer-only: pointer coordinates arrive as
`i32` physical pixels through `Ui::handle`, and the one documented
float-to-integer seam (`quantize_pointer`, in the maths crate beside
the render interpolation factor) is applied by windowed drivers and
the replay harness before events get here — so a recorded trace
replays into the same integers everywhere, and no float exists in
this crate for a digest to see.

The vocabulary is hover, press/release activation, focus, and — for
whichever node holds focus and is a text field — typed characters and a
closed set of editing operations. A character arrives as a Unicode
scalar rather than a key code, because what a keystroke means differs
per platform and per person and is the driver's answer to give.

Text fields are a fixed pool rather than a declared capacity:
`MAX_FIELDS` nodes may hold text, `MAX_FIELD_BYTES` each, present in
every tree at `POOL_BYTES` whether it has a field or not. `make_field`
claims a slot, `field_text` and `field_cursor` read one, and a removed
node's slot is reclaimed by the next `make_field` rather than released on
removal. A field always holds valid UTF-8:
insertion refuses rather than truncating when the last byte will not
fit, and deletion steps whole characters.

Hit-testing walks the retained rectangles topmost-first (children
over parents, later siblings over earlier); a press remembers its
node, a release on the same node activates it — queueing
`UiOutput::Activated` and moving focus there — and a release
anywhere else abandons the press, the way every toolkit lets a
mis-click be dragged off a button. The output queue is bounded by
the node count; past that, decisions are dropped and counted, never
silently lost.

`Ui::absorb` folds the discrete decisions into the engine's state
fingerprint: pointer, pressed, focus, the activation ordinal, a
running fold of every activated id in order, the overflow count, and a
running fold of every accepted text edit in order.
What the edit fold carries is the stream — which node, which operation,
which character — and never the field's contents: folding the bytes on
every keystroke is linear in the field's length for a property the
stream already has. What it therefore leaves out, and this is the half
worth naming, is a field's bytes, its cursor, and how much of the pool
is occupied.

What it leaves out is named in the source beside it — hover is
computed fresh rather than stored, geometry reaches the digest only
by changing a decision, and a test pins exactly that: a padding
tweak with no press between digests identically.

The crate's one binary, `ui_digest`, runs a fixed scripted menu
session headless and prints its digest as one JSON line — the
scenario the cross-platform comparison lane holds against itself on
every target, so the integer-arithmetic claim above is three
machines agreeing rather than one machine asserting.

## Using renew-ui 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-ui = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-ui --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
