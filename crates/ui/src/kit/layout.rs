//! Layout: the properties an element is sized and placed by, and the
//! solver that turns them into rectangles.
//!
//! **Model.** Sizes are border-box: `width` and `height` include
//! padding. A container lays its in-flow children out as a flex line
//! (row or column, optionally wrapping) or as a grid; absolute children
//! are placed against the container's box by anchors, a pivot and
//! offsets, the way a rect transform is. Percentages resolve against
//! the parent's content box and fall back to `Auto` while that is not
//! known. Everything is `Fixed`, so a solve is integer arithmetic.
//!
//! **Two questions, asked recursively.** `measure` answers "how big do
//! you want to be under these constraints", caching one answer per
//! element per solve so nested containers do not re-measure
//! exponentially; `arrange` hands an element its final box and places
//! its children. Depth is capped: a tree deeper than [`MAX_DEPTH`] stops
//! being laid out below the cap rather than choosing the stack depth.

use renew_fixed::Fixed;

use super::TextMetrics;
use super::fx::{self, f};
use super::text::Shaper;
use super::tree::Element;
use super::types::Length;
use crate::{Edges, Rect};

/// The deepest nesting the solver follows.
pub const MAX_DEPTH: u32 = 96;

/// The most rows explicit grid placement reaches: an explicit row start
/// or span past it is clamped. Items placed by the automatic flow add
/// rows beyond it, at most one each.
const MAX_GRID_ROWS: usize = 1024;

/// How a container treats its in-flow children.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Display {
    /// A flex line along [`Layout::axis`].
    #[default]
    Flex,
    /// A grid of [`Layout::columns`] by rows.
    Grid,
    /// Children placed evenly around the container's centre: a wheel
    /// or pie menu. `start` is where the first child sits (zero is
    /// straight up, clockwise positive); `sweep` is the arc the children
    /// span, zero meaning the whole circle.
    Radial {
        /// Direction of the first child.
        start: renew_fixed::Angle,
        /// Arc covered by all children; zero is the full turn.
        sweep: renew_fixed::Angle,
    },
    /// Not laid out, drawn or hit at all.
    None,
}

/// The main axis of a flex container.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Axis {
    /// Children advance along x.
    #[default]
    Row,
    /// Children advance along y.
    Column,
}

/// Where children sit along the main axis when space is left over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Justify {
    /// Packed at the start.
    #[default]
    Start,
    /// Centred.
    Center,
    /// Packed at the end.
    End,
    /// First and last against the edges, equal gaps between.
    SpaceBetween,
    /// Equal space around each child.
    SpaceAround,
    /// Equal gaps everywhere, edges included.
    SpaceEvenly,
}

/// Where a child sits across the main axis.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlignItems {
    /// Against the start edge.
    Start,
    /// Centred.
    Center,
    /// Against the end edge.
    End,
    /// Filling the line, unless the child has its own cross size.
    #[default]
    Stretch,
}

/// Whether an element takes part in its parent's flow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Position {
    /// Laid out by the parent's flex line or grid.
    #[default]
    Flow,
    /// Placed by [`Layout::anchors`], [`Layout::pivot`] and
    /// [`Layout::offset`]; takes no space in the flow.
    Absolute,
}

/// What happens to content outside an element's box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Overflow {
    /// Drawn and hit as usual.
    #[default]
    Visible,
    /// Cut at the box: neither drawn nor hit outside it.
    Clip,
}

/// One grid track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Track {
    /// A fixed size in logical pixels.
    Px(Fixed),
    /// A share of what the fixed and content tracks leave.
    Fr(Fixed),
    /// As large as the largest single-span child in it.
    Auto,
}

/// Where an absolute element attaches to its parent's box, as
/// fractions of that box. Equal `min` and `max` on an axis is a point
/// anchor; different values stretch the element between them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Anchors {
    /// The low corner: `(0, 0)` is the parent's top-left.
    pub min: (Fixed, Fixed),
    /// The high corner: `(1, 1)` is the parent's bottom-right.
    pub max: (Fixed, Fixed),
}

const fn anchors(x0: (i32, i32), y0: (i32, i32), x1: (i32, i32), y1: (i32, i32)) -> Anchors {
    Anchors {
        min: (Fixed::from_ratio(x0.0, x0.1), Fixed::from_ratio(y0.0, y0.1)),
        max: (Fixed::from_ratio(x1.0, x1.1), Fixed::from_ratio(y1.0, y1.1)),
    }
}

impl Anchors {
    /// Top-left corner.
    pub const TOP_LEFT: Self = anchors((0, 1), (0, 1), (0, 1), (0, 1));
    /// Middle of the top edge.
    pub const TOP: Self = anchors((1, 2), (0, 1), (1, 2), (0, 1));
    /// Top-right corner.
    pub const TOP_RIGHT: Self = anchors((1, 1), (0, 1), (1, 1), (0, 1));
    /// Middle of the left edge.
    pub const LEFT: Self = anchors((0, 1), (1, 2), (0, 1), (1, 2));
    /// Dead centre.
    pub const CENTER: Self = anchors((1, 2), (1, 2), (1, 2), (1, 2));
    /// Middle of the right edge.
    pub const RIGHT: Self = anchors((1, 1), (1, 2), (1, 1), (1, 2));
    /// Bottom-left corner.
    pub const BOTTOM_LEFT: Self = anchors((0, 1), (1, 1), (0, 1), (1, 1));
    /// Middle of the bottom edge.
    pub const BOTTOM: Self = anchors((1, 2), (1, 1), (1, 2), (1, 1));
    /// Bottom-right corner.
    pub const BOTTOM_RIGHT: Self = anchors((1, 1), (1, 1), (1, 1), (1, 1));
    /// Stretched over the whole parent.
    pub const STRETCH: Self = anchors((0, 1), (0, 1), (1, 1), (1, 1));
    /// Stretched along the top edge.
    pub const TOP_STRETCH: Self = anchors((0, 1), (0, 1), (1, 1), (0, 1));
    /// Stretched along the bottom edge.
    pub const BOTTOM_STRETCH: Self = anchors((0, 1), (1, 1), (1, 1), (1, 1));
    /// Stretched along the left edge.
    pub const LEFT_STRETCH: Self = anchors((0, 1), (0, 1), (0, 1), (1, 1));
    /// Stretched along the right edge.
    pub const RIGHT_STRETCH: Self = anchors((1, 1), (0, 1), (1, 1), (1, 1));
    /// Stretched horizontally through the vertical middle.
    pub const MIDDLE_STRETCH_H: Self = anchors((0, 1), (1, 2), (1, 1), (1, 2));
    /// Stretched vertically through the horizontal middle.
    pub const MIDDLE_STRETCH_V: Self = anchors((1, 2), (0, 1), (1, 2), (1, 1));
}

/// Everything layout knows about one element.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// How in-flow children are laid out.
    pub display: Display,
    /// The flex main axis.
    pub axis: Axis,
    /// Whether flex children are placed in reverse document order.
    pub reverse: bool,
    /// Whether a flex line breaks when it runs out of main-axis room.
    pub wrap: bool,
    /// Main-axis placement of children (horizontal placement inside a
    /// grid cell).
    pub justify: Justify,
    /// Cross-axis placement of children (vertical placement inside a
    /// grid cell).
    pub align: AlignItems,
    /// This element's own cross placement, overriding the parent's.
    pub align_self: Option<AlignItems>,
    /// Placement of wrapped lines across the container.
    pub align_content: Justify,
    /// Box width.
    pub width: Length,
    /// Box height.
    pub height: Length,
    /// Lower bound on the width; `Auto` is zero.
    pub min_width: Length,
    /// Lower bound on the height; `Auto` is zero.
    pub min_height: Length,
    /// Upper bound on the width; `Auto` is none.
    pub max_width: Length,
    /// Upper bound on the height; `Auto` is none.
    pub max_height: Length,
    /// Width divided by height, applied when exactly one of them is
    /// otherwise unknown.
    pub aspect_ratio: Option<Fixed>,
    /// Share of the parent's leftover main-axis space taken.
    pub grow: Fixed,
    /// Share of the parent's main-axis overflow given up, weighted by
    /// the basis. `None` — the default — is zero, never shrinking, with
    /// one exception: in a row, an element whose text wraps and whose
    /// width is `Auto` shrinks as if this were one, so it breaks its
    /// lines in the room that is left. In a column text never shrinks
    /// by default (its height is its lines). `Some(0)` opts out of the
    /// exception.
    ///
    /// In a column, an item whose height comes from its content, whose
    /// `min_height` is `Auto` and whose overflow is visible never
    /// shrinks below that content, whatever its factor (the automatic
    /// minimum of CSS's `min-height: auto`): a paragraph is not squashed
    /// under its own lines. Give it a `min_height` or clip it to let it.
    pub shrink: Option<Fixed>,
    /// Main-axis size before growing or shrinking; `Auto` uses the
    /// width or height, and content when that is `Auto` too.
    pub basis: Length,
    /// Space between children on the main axis (between grid columns).
    pub gap: Fixed,
    /// Space between wrapped lines (between grid rows).
    pub cross_gap: Fixed,
    /// Space inside the box.
    pub padding: Edges,
    /// Space outside the box.
    pub margin: Edges,
    /// In the flow or absolute.
    pub position: Position,
    /// Where an absolute element attaches to its parent.
    pub anchors: Anchors,
    /// The point of an absolute element that sits on a point anchor,
    /// as fractions of its own box.
    pub pivot: (Fixed, Fixed),
    /// For a point anchor: `left`/`top` push the element right/down
    /// from the anchor, `right`/`bottom` push it left/up. For a
    /// stretched axis: insets from the anchor edges.
    pub offset: Edges,
    /// Grid column tracks; empty is one flexible column. At most 64
    /// are used.
    pub columns: Vec<Track>,
    /// Grid row tracks for the first rows; at most 16 are used, and
    /// every row past them takes [`Self::auto_row`].
    pub rows: Vec<Track>,
    /// The track every further grid row uses.
    pub auto_row: Track,
    /// Explicit grid column: zero-based start and span.
    pub column: Option<(u16, u16)>,
    /// Explicit grid row: zero-based start and span. An explicit start
    /// or span past row 1024 is clamped. A grid holds at most 1024 rows
    /// plus one per child (so the automatic flow always has room); a
    /// child whose explicit placement is pushed past that by others is
    /// left out — not laid out, drawn or hit — rather than stacked on
    /// another.
    pub row: Option<(u16, u16)>,
    /// Paint and hit order among siblings; higher is on top, ties keep
    /// document order.
    pub z_index: i16,
    /// Whether content outside the box is cut.
    pub overflow: Overflow,
    /// For an absolute child of the root: anchor to the whole screen
    /// rather than the safe area.
    pub ignore_safe_area: bool,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            display: Display::Flex,
            axis: Axis::Row,
            reverse: false,
            wrap: false,
            justify: Justify::Start,
            align: AlignItems::Stretch,
            align_self: None,
            align_content: Justify::Start,
            width: Length::Auto,
            height: Length::Auto,
            min_width: Length::Auto,
            min_height: Length::Auto,
            max_width: Length::Auto,
            max_height: Length::Auto,
            aspect_ratio: None,
            grow: Fixed::ZERO,
            shrink: None,
            basis: Length::Auto,
            gap: Fixed::ZERO,
            cross_gap: Fixed::ZERO,
            padding: Edges::ZERO,
            margin: Edges::ZERO,
            position: Position::Flow,
            anchors: Anchors::TOP_LEFT,
            pivot: (Fixed::ZERO, Fixed::ZERO),
            offset: Edges::ZERO,
            columns: Vec::new(),
            rows: Vec::new(),
            auto_row: Track::Auto,
            column: None,
            row: None,
            z_index: 0,
            overflow: Overflow::Visible,
            ignore_safe_area: false,
        }
    }
}

impl Layout {
    /// A column container.
    #[must_use]
    pub fn column() -> Self {
        Self {
            axis: Axis::Column,
            ..Self::default()
        }
    }

    /// A row container.
    #[must_use]
    pub fn row() -> Self {
        Self::default()
    }

    /// An absolute element attached at `anchors`, with the pivot that
    /// matches a point anchor (a bottom-right anchor pivots on the
    /// element's bottom-right corner).
    #[must_use]
    pub fn absolute(anchors: Anchors) -> Self {
        Self {
            position: Position::Absolute,
            anchors,
            pivot: (
                (anchors.min.0 + anchors.max.0) / f(2),
                (anchors.min.1 + anchors.max.1) / f(2),
            ),
            ..Self::default()
        }
    }

    /// A wheel: children spaced evenly around the centre, the first
    /// straight up.
    #[must_use]
    pub fn radial() -> Self {
        Self {
            display: Display::Radial {
                start: renew_fixed::Angle::ZERO,
                sweep: renew_fixed::Angle::ZERO,
            },
            ..Self::default()
        }
    }

    /// A grid of `columns` equal flexible columns.
    #[must_use]
    pub fn grid(columns: u16) -> Self {
        Self {
            display: Display::Grid,
            columns: vec![Track::Fr(Fixed::ONE); usize::from(columns.max(1))],
            ..Self::default()
        }
    }

    /// The same layout with a fixed pixel size.
    #[must_use]
    pub fn sized(mut self, width: i32, height: i32) -> Self {
        self.width = Length::Px(f(width));
        self.height = Length::Px(f(height));
        self
    }

    /// The same layout with uniform padding.
    #[must_use]
    pub fn padded(mut self, padding: i32) -> Self {
        self.padding = Edges::all(f(padding));
        self
    }

    /// The same layout with a main-axis gap (and the same cross gap).
    #[must_use]
    pub fn gapped(mut self, gap: i32) -> Self {
        self.gap = f(gap);
        self.cross_gap = f(gap);
        self
    }

    /// The same layout taking a share of leftover space.
    #[must_use]
    pub fn growing(mut self, grow: i32) -> Self {
        self.grow = f(grow);
        self
    }
}

/// The answers `measure` gave for one element during one solve.
///
/// A container asks each child up to twice (for its main size, then for
/// its cross size under that main size), and asks again when it is
/// arranged. With one remembered answer those questions evict each
/// other and every level of nesting doubles the work; four answers
/// cover every question one solve asks, so a solve stays linear in the
/// number of elements.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MeasureCache {
    generation: u32,
    used: u8,
    next: u8,
    entries: [(MeasureKey, (Fixed, Fixed)); 4],
}

/// What a measurement was asked under: forced width and height, the
/// parent's width and height, and the available width.
type MeasureKey = [Option<Fixed>; 5];

impl MeasureCache {
    fn get(&self, generation: u32, key: &MeasureKey) -> Option<(Fixed, Fixed)> {
        if self.generation != generation {
            return None;
        }
        self.entries[..usize::from(self.used)]
            .iter()
            .find(|entry| entry.0 == *key)
            .map(|entry| entry.1)
    }

    fn put(&mut self, generation: u32, key: MeasureKey, size: (Fixed, Fixed)) {
        if self.generation != generation {
            self.generation = generation;
            self.used = 0;
            self.next = 0;
        }
        self.entries[usize::from(self.next)] = (key, size);
        self.next = (self.next + 1) % 4;
        self.used = (self.used + 1).min(4);
    }
}

/// One flex child while its line is being resolved.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Item {
    idx: u32,
    basis: Fixed,
    main: Fixed,
    cross: Fixed,
    min_main: Fixed,
    max_main: Fixed,
    margin_main: (Fixed, Fixed),
    margin_cross: (Fixed, Fixed),
    grow: Fixed,
    shrink: Fixed,
    frozen: bool,
    stretch: bool,
    align: AlignItems,
    line: u32,
    // Grid placement: column, row, column span, row span.
    cell: (u16, u16, u16, u16),
    /// Left out of its grid: no room within the row cap.
    dropped: bool,
    /// The size content measurement gave, when the basis came from it:
    /// (main, cross).
    natural: Option<(Fixed, Fixed)>,
}

impl Item {
    fn outer_main(&self) -> Fixed {
        self.main + self.margin_main.0 + self.margin_main.1
    }

    fn outer_cross(&self) -> Fixed {
        self.cross + self.margin_cross.0 + self.margin_cross.1
    }
}

/// The leading space and the extra space between `count` things when
/// `free` is left over.
fn distribute(justify: Justify, free: Fixed, count: usize) -> (Fixed, Fixed) {
    if free <= Fixed::ZERO || count == 0 {
        return (Fixed::ZERO, Fixed::ZERO);
    }
    let n = f(i32::try_from(count).unwrap_or(i32::MAX));
    match justify {
        Justify::Start => (Fixed::ZERO, Fixed::ZERO),
        Justify::Center => (free / f(2), Fixed::ZERO),
        Justify::End => (free, Fixed::ZERO),
        Justify::SpaceBetween => {
            if count > 1 {
                (Fixed::ZERO, free / (n - Fixed::ONE))
            } else {
                (Fixed::ZERO, Fixed::ZERO)
            }
        }
        Justify::SpaceAround => (free / (n * f(2)), free / n),
        Justify::SpaceEvenly => (free / (n + Fixed::ONE), free / (n + Fixed::ONE)),
    }
}

fn clamp_opt(value: Fixed, min: Fixed, max: Option<Fixed>) -> Fixed {
    let value = max.map_or(value, |max| value.min(max));
    value.max(min)
}

/// Grow or shrink one line's items to fill `container_main`.
///
/// The usual freeze loop: share the free space by factor, clamp anyone
/// who crossed a bound, freeze them at it, and share again among the
/// rest. Terminates because each round freezes at least one item.
fn resolve_flex(items: &mut [Item], container_main: Fixed, gap: Fixed) {
    let gaps = gap * f(i32::try_from(items.len().saturating_sub(1)).unwrap_or(0));
    for item in items.iter_mut() {
        item.frozen = false;
        item.main = item.basis;
    }
    for _ in 0..=items.len() {
        let mut used = gaps;
        for item in items.iter() {
            let size = if item.frozen { item.main } else { item.basis };
            used = used + size + item.margin_main.0 + item.margin_main.1;
        }
        let free = container_main - used;
        if free == Fixed::ZERO {
            break;
        }
        let growing = free > Fixed::ZERO;
        let mut total = Fixed::ZERO;
        for item in items.iter().filter(|item| !item.frozen) {
            total += if growing {
                item.grow
            } else {
                item.shrink * item.basis
            };
        }
        if total <= Fixed::ZERO {
            break;
        }
        // Raw units, widened: the product of a large free space and a
        // large factor overflows the fixed multiply long before it
        // overflows the intent.
        let free_raw = i128::from(free.to_bits());
        let total_raw = i128::from(total.to_bits());
        let mut violated = false;
        for item in items.iter_mut().filter(|item| !item.frozen) {
            let factor = if growing {
                item.grow
            } else {
                item.shrink * item.basis
            };
            if factor <= Fixed::ZERO {
                continue;
            }
            let share = free_raw * i128::from(factor.to_bits()) / total_raw;
            let target = item.basis + Fixed::from_bits(i64::try_from(share).unwrap_or(0));
            let clamped = target.max(item.min_main).min(item.max_main);
            item.main = clamped;
            if clamped != target {
                item.frozen = true;
                violated = true;
            }
        }
        if !violated {
            break;
        }
        for item in items.iter_mut().filter(|item| !item.frozen) {
            item.main = item.basis;
        }
    }
}

/// The solver: a view over the element arena for one solve.
pub(crate) struct Solver<'a> {
    pub els: &'a mut Vec<Element>,
    pub metrics: &'a dyn TextMetrics,
    pub text_scale: Fixed,
    pub pool: &'a mut Vec<Vec<Item>>,
    pub generation: u32,
    /// The safe area in logical pixels: the box root-level absolute
    /// children anchor to.
    pub safe: Rect,
    /// How many measurements were computed rather than remembered.
    pub measures: u32,
}

impl Solver<'_> {
    fn in_flow(&self, child: u32) -> bool {
        let el = &self.els[child as usize];
        // The screen's children — the user root and the overlay layers —
        // always fill the safe area, whatever their layout says.
        el.visible
            && el.parent != 0
            && el.c_layout.display != Display::None
            && el.c_layout.position == Position::Flow
    }

    fn collect(&mut self, parent: u32) -> Vec<Item> {
        let mut items = self.pool.pop().unwrap_or_default();
        items.clear();
        for at in 0..self.els[parent as usize].children.len() {
            let child = self.els[parent as usize].children[at].index;
            if self.in_flow(child) {
                items.push(Item {
                    idx: child,
                    ..Item::default()
                });
            }
        }
        items
    }

    /// The border-box size element `i` wants.
    ///
    /// `forced` sizes come from the parent's decision (stretching, a
    /// resolved flex size); `parent` sizes resolve percentages; `avail`
    /// is the width text may wrap at when the width is content-driven.
    pub(crate) fn measure(
        &mut self,
        i: u32,
        forced: (Option<Fixed>, Option<Fixed>),
        parent: (Option<Fixed>, Option<Fixed>),
        avail: Option<Fixed>,
        depth: u32,
    ) -> (Fixed, Fixed) {
        if depth > MAX_DEPTH {
            return (Fixed::ZERO, Fixed::ZERO);
        }
        let el = &self.els[i as usize];
        let lay = &el.c_layout;
        // Two constraints only matter to some elements, and dropping
        // them where they do not is what lets a question asked during
        // measuring be answered from memory during arranging: the
        // parent's size resolves this element's own percentages and
        // nothing else, and the available width only reaches text or
        // lines that wrap somewhere beneath.
        let percent = |length: Length| matches!(length, Length::Percent(_));
        let parent = if percent(lay.width)
            || percent(lay.height)
            || percent(lay.min_width)
            || percent(lay.min_height)
            || percent(lay.max_width)
            || percent(lay.max_height)
        {
            parent
        } else {
            (None, None)
        };
        let avail = if el.subtree_wraps && forced.0.is_none() {
            avail
        } else {
            None
        };
        let key = [forced.0, forced.1, parent.0, parent.1, avail];
        if let Some(size) = el.cache.get(self.generation, &key) {
            return size;
        }
        self.measures += 1;
        let pad = lay.padding;
        let aspect = lay.aspect_ratio.filter(|ratio| *ratio > Fixed::ZERO);
        let width_len = el.anim_size.0.map_or(lay.width, Length::Px);
        let height_len = el.anim_size.1.map_or(lay.height, Length::Px);
        let min_w = lay.min_width.resolve(parent.0).unwrap_or(Fixed::ZERO);
        let min_h = lay.min_height.resolve(parent.1).unwrap_or(Fixed::ZERO);
        let max_w = lay.max_width.resolve(parent.0);
        let max_h = lay.max_height.resolve(parent.1);

        let mut w = forced.0.or_else(|| {
            width_len
                .resolve(parent.0)
                .map(|value| clamp_opt(value, min_w, max_w))
        });
        let mut h = forced.1.or_else(|| {
            height_len
                .resolve(parent.1)
                .map(|value| clamp_opt(value, min_h, max_h))
        });
        if let Some(ratio) = aspect {
            match (w, h) {
                (Some(width), None) => h = Some(clamp_opt(width / ratio, min_h, max_h)),
                (None, Some(height)) => w = Some(clamp_opt(height * ratio, min_w, max_w)),
                _ => {}
            }
        }

        let size = if let (Some(width), Some(height)) = (w, h) {
            (width, height)
        } else {
            let inner_w = w.map(|value| (value - pad.horizontal()).max(Fixed::ZERO));
            let inner_h = h.map(|value| (value - pad.vertical()).max(Fixed::ZERO));
            let cap = match (avail, max_w) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let inner_avail =
                inner_w.or_else(|| cap.map(|value| (value - pad.horizontal()).max(Fixed::ZERO)));
            let (content_w, content_h) = self.content_size(i, inner_w, inner_h, inner_avail, depth);
            let width = w.unwrap_or_else(|| clamp_opt(content_w + pad.horizontal(), min_w, max_w));
            let mut height =
                h.unwrap_or_else(|| clamp_opt(content_h + pad.vertical(), min_h, max_h));
            if let (Some(ratio), None, None) = (aspect, w, h) {
                height = clamp_opt(width / ratio, min_h, max_h);
            }
            (width, height)
        };
        self.els[i as usize].cache.put(self.generation, key, size);
        size
    }

    /// The size of `i`'s content: its text, its image, or its in-flow
    /// children, whichever is largest.
    fn content_size(
        &mut self,
        i: u32,
        inner_w: Option<Fixed>,
        inner_h: Option<Fixed>,
        inner_avail: Option<Fixed>,
        depth: u32,
    ) -> (Fixed, Fixed) {
        let mut size = (Fixed::ZERO, Fixed::ZERO);
        let el = &mut self.els[i as usize];
        if let Some(text) = &el.text {
            let style = el.text_style;
            let mut lines = core::mem::take(&mut el.scratch_lines);
            let shaper = Shaper {
                metrics: self.metrics,
                style: super::text::TextStyle {
                    size: style.size * self.text_scale,
                    // Measuring asks for the natural width: the cut to
                    // an ellipsis happens against the final box.
                    ellipsis: false,
                    ..style
                },
                text_scale: self.text_scale,
                spans: &text.spans,
            };
            let limit = if style.wrap {
                inner_w.or(inner_avail)
            } else {
                None
            };
            size = shaper.layout(&text.plain, limit, &mut lines);
            el.scratch_lines = lines;
            // A text field is as tall as its text and no wider for it:
            // typing must not resize the field.
            if el.kind == super::WidgetKind::TextInput {
                size.0 = Fixed::ZERO;
            }
        } else if let Some(image) = &el.image {
            size = image.size;
        }
        if el.virtual_content.is_some() {
            return size;
        }
        let children = match el.c_layout.display {
            Display::Grid => self.grid(i, inner_w, inner_h, inner_avail, None, depth),
            Display::Radial { start, sweep } => self.radial(i, start, sweep, None, depth),
            _ => self.flex(i, inner_w, inner_h, inner_avail, None, depth),
        };
        (size.0.max(children.0), size.1.max(children.1))
    }

    /// Give `i` its final box and place everything inside it.
    pub(crate) fn arrange(&mut self, i: u32, rect: Rect, depth: u32) {
        if depth > MAX_DEPTH {
            return;
        }
        let el = &mut self.els[i as usize];
        el.rect = rect;
        el.overflowed = false;
        let pad = el.c_layout.padding;
        let inner = rect.inset(pad);
        let mut content = (Fixed::ZERO, Fixed::ZERO);

        if let Some(text) = &el.text {
            let style = el.text_style;
            let mut lines = core::mem::take(&mut el.lines);
            let limit = if style.wrap || style.ellipsis || style.align != super::TextAlign::Start {
                Some(inner.width)
            } else {
                None
            };
            let set = |scale: Fixed, lines: &mut Vec<super::text::LineBox>| {
                let shaper = Shaper {
                    metrics: self.metrics,
                    style: super::text::TextStyle {
                        size: style.size * self.text_scale * scale,
                        // Fitted text is shrunk instead of cut.
                        ellipsis: style.ellipsis && !style.fit,
                        ..style
                    },
                    text_scale: self.text_scale * scale,
                    spans: &text.spans,
                };
                shaper.layout(&text.plain, limit, lines)
            };
            content = set(Fixed::ONE, &mut lines);
            el.text_fit = Fixed::ONE;
            let fits = |size: (Fixed, Fixed)| size.0 <= inner.width && size.1 <= inner.height;
            if style.fit
                && !fits(content)
                && inner.width > Fixed::ZERO
                && inner.height > Fixed::ZERO
            {
                // The largest scale that fits, by bisection between two
                // fifths and the full size.
                let (mut low, mut high) = (fx::ratio(2, 5), Fixed::ONE);
                for _ in 0..7 {
                    let middle = (low + high) / f(2);
                    if fits(set(middle, &mut lines)) {
                        low = middle;
                    } else {
                        high = middle;
                    }
                }
                content = set(low, &mut lines);
                el.text_fit = low;
            }
            let free = inner.height - content.1;
            el.text_offset = match style.valign {
                super::TextAlign::Start => Fixed::ZERO,
                super::TextAlign::Center => fx::floor(free / f(2)),
                super::TextAlign::End => free,
            };
            el.lines = lines;
        }

        if let Some((columns, item_w, item_h, gap)) = el.virtual_content {
            content = self.arrange_virtual(i, inner, columns, item_w, item_h, gap, depth);
        } else {
            let origin = Some((inner.x, inner.y));
            let children = match self.els[i as usize].c_layout.display {
                Display::Radial { start, sweep } => {
                    self.radial(i, start, sweep, Some(inner), depth)
                }
                Display::Grid => self.grid(
                    i,
                    Some(inner.width),
                    Some(inner.height),
                    Some(inner.width),
                    origin,
                    depth,
                ),
                _ => self.flex(
                    i,
                    Some(inner.width),
                    Some(inner.height),
                    Some(inner.width),
                    origin,
                    depth,
                ),
            };
            content = (content.0.max(children.0), content.1.max(children.1));
        }
        self.els[i as usize].content = content;

        // Absolute children, against this box (the safe area at the root).
        for at in 0..self.els[i as usize].children.len() {
            let child = self.els[i as usize].children[at].index;
            let cel = &self.els[child as usize];
            if !cel.visible
                || cel.c_layout.display == Display::None
                || (cel.c_layout.position != Position::Absolute && i != 0)
            {
                continue;
            }
            let lay = &cel.c_layout;
            let frame = if i == 0 && !lay.ignore_safe_area {
                self.safe
            } else {
                rect
            };
            let (anchors, pivot, offset) = if i == 0 {
                (Anchors::STRETCH, (Fixed::ZERO, Fixed::ZERO), Edges::ZERO)
            } else {
                (lay.anchors, lay.pivot, lay.offset)
            };
            let x0 = frame.x + frame.width * anchors.min.0;
            let x1 = frame.x + frame.width * anchors.max.0;
            let y0 = frame.y + frame.height * anchors.min.1;
            let y1 = frame.y + frame.height * anchors.max.1;
            let stretch_x = anchors.min.0 != anchors.max.0;
            let stretch_y = anchors.min.1 != anchors.max.1;
            let forced_w =
                stretch_x.then(|| (x1 - x0 - offset.left - offset.right).max(Fixed::ZERO));
            let forced_h =
                stretch_y.then(|| (y1 - y0 - offset.top - offset.bottom).max(Fixed::ZERO));
            let (w, h) = self.measure(
                child,
                (forced_w, forced_h),
                (Some(frame.width), Some(frame.height)),
                Some(frame.width),
                depth + 1,
            );
            let x = if stretch_x {
                x0 + offset.left
            } else {
                x0 + offset.left - offset.right - pivot.0 * w
            };
            let y = if stretch_y {
                y0 + offset.top
            } else {
                y0 + offset.top - offset.bottom - pivot.1 * h
            };
            self.arrange(child, Rect::new(x, y, w, h), depth + 1);
        }
    }

    /// Place the realised slots of a virtual list; answers the content
    /// size of the whole (mostly unrealised) list.
    fn arrange_virtual(
        &mut self,
        i: u32,
        inner: Rect,
        columns: u32,
        item_w: Option<Fixed>,
        item_h: Fixed,
        gap: Fixed,
        depth: u32,
    ) -> (Fixed, Fixed) {
        let columns = columns.max(1);
        let cols = f(i32::try_from(columns).unwrap_or(1));
        let cell_w = item_w.unwrap_or_else(|| (inner.width - gap * (cols - Fixed::ONE)) / cols);
        let count = self.els[i as usize].virtual_count;
        let rows = count.div_ceil(columns);
        let rows_f = f(i32::try_from(rows).unwrap_or(i32::MAX));
        let height = if rows == 0 {
            Fixed::ZERO
        } else {
            rows_f * item_h + (rows_f - Fixed::ONE) * gap
        };
        for at in 0..self.els[i as usize].children.len() {
            let child = self.els[i as usize].children[at].index;
            let Some(index) = self.els[child as usize].virtual_index else {
                continue;
            };
            if !self.els[child as usize].visible {
                continue;
            }
            let row = f(i32::try_from(index / columns).unwrap_or(0));
            let col = f(i32::try_from(index % columns).unwrap_or(0));
            let rect = Rect::new(
                inner.x + col * (cell_w + gap),
                inner.y + row * (item_h + gap),
                cell_w,
                item_h,
            );
            self.arrange(child, rect, depth + 1);
        }
        (cols * cell_w + (cols - Fixed::ONE) * gap, height)
    }

    /// Lay out `i`'s in-flow children as flex lines. With `commit`, the
    /// children are arranged from that origin; without, only the
    /// content size is answered.
    fn flex(
        &mut self,
        i: u32,
        inner_w: Option<Fixed>,
        inner_h: Option<Fixed>,
        avail_w: Option<Fixed>,
        commit: Option<(Fixed, Fixed)>,
        depth: u32,
    ) -> (Fixed, Fixed) {
        let lay = &self.els[i as usize].c_layout;
        let is_row = lay.axis == Axis::Row;
        let (reverse, wrap, justify, align, align_content, gap, cross_gap) = (
            lay.reverse,
            lay.wrap,
            lay.justify,
            lay.align,
            lay.align_content,
            lay.gap,
            lay.cross_gap,
        );
        let (inner_main, inner_cross) = if is_row {
            (inner_w, inner_h)
        } else {
            (inner_h, inner_w)
        };
        let mut items = self.collect(i);
        if items.is_empty() {
            self.pool.push(items);
            return (Fixed::ZERO, Fixed::ZERO);
        }
        let parent = (inner_w, inner_h);

        // Hypothetical main sizes.
        for item in &mut items {
            let cel = &self.els[item.idx as usize];
            let cl = &cel.c_layout;
            let margin = cl.margin;
            let (main_len, cross_len, min_len, max_len) = if is_row {
                (
                    cel.anim_size.0.map_or(cl.width, Length::Px),
                    cel.anim_size.1.map_or(cl.height, Length::Px),
                    cl.min_width,
                    cl.max_width,
                )
            } else {
                (
                    cel.anim_size.1.map_or(cl.height, Length::Px),
                    cel.anim_size.0.map_or(cl.width, Length::Px),
                    cl.min_height,
                    cl.max_height,
                )
            };
            item.margin_main = if is_row {
                (margin.left, margin.right)
            } else {
                (margin.top, margin.bottom)
            };
            item.margin_cross = if is_row {
                (margin.top, margin.bottom)
            } else {
                (margin.left, margin.right)
            };
            item.grow = cl.grow;
            // Text that wraps gives way by itself along its lines: beside
            // an icon in a narrow card it takes the room that is left and
            // breaks its lines there, instead of pushing out of the card.
            // Only in a row: a column's main size is the text's height,
            // which is its lines and cannot give way.
            item.shrink = cl.shrink.unwrap_or(
                if is_row && cel.text.is_some() && cel.text_style.wrap && main_len == Length::Auto {
                    Fixed::ONE
                } else {
                    Fixed::ZERO
                },
            );
            // In a column, content-sized items with visible overflow are
            // floored at their content (below).
            let auto_min =
                !is_row && cl.min_height == Length::Auto && cl.overflow == Overflow::Visible;
            item.align = cl.align_self.unwrap_or(align);
            item.min_main = min_len.resolve(inner_main).unwrap_or(Fixed::ZERO);
            item.max_main = max_len.resolve(inner_main).unwrap_or(Fixed::MAX);
            item.stretch = item.align == AlignItems::Stretch
                && cross_len.resolve(inner_cross).is_none()
                && cl.aspect_ratio.is_none();
            let basis_len = if cl.basis == Length::Auto {
                main_len
            } else {
                cl.basis
            };
            let basis = if let Some(value) = basis_len.resolve(inner_main) {
                value
            } else {
                let stretched = if item.stretch && !wrap {
                    inner_cross.map(|cross| {
                        (cross - item.margin_cross.0 - item.margin_cross.1).max(Fixed::ZERO)
                    })
                } else {
                    None
                };
                let idx = item.idx;
                let room = inner_w.or(avail_w);
                let (w, h) = if is_row {
                    self.measure(idx, (None, stretched), parent, room, depth + 1)
                } else {
                    self.measure(idx, (stretched, None), parent, room, depth + 1)
                };
                item.natural = Some(if is_row { (w, h) } else { (h, w) });
                if auto_min {
                    item.min_main = item.min_main.max(h);
                }
                if is_row { w } else { h }
            };
            item.basis = basis.max(item.min_main).min(item.max_main);
            item.main = item.basis;
        }

        // Lines.
        let wrap_limit = if wrap {
            inner_main.or(if is_row { avail_w } else { None })
        } else {
            None
        };
        let mut line = 0u32;
        let mut used = Fixed::ZERO;
        let mut in_line = 0u32;
        for item in &mut items {
            let outer = item.outer_main();
            if let Some(limit) = wrap_limit
                && in_line > 0
                && used + gap + outer > limit
            {
                line += 1;
                used = Fixed::ZERO;
                in_line = 0;
            }
            item.line = line;
            used = used + outer + if in_line > 0 { gap } else { Fixed::ZERO };
            in_line += 1;
        }
        let line_count = line + 1;
        let single = line_count == 1;

        // Flexible lengths, then cross sizes, line by line.
        let mut content_main = Fixed::ZERO;
        let mut content_cross = Fixed::ZERO;
        let mut start = 0usize;
        while start < items.len() {
            let line_index = items[start].line;
            let mut end = start;
            while end < items.len() && items[end].line == line_index {
                end += 1;
            }
            if let Some(main) = inner_main {
                resolve_flex(&mut items[start..end], main, gap);
            }
            let mut line_cross = Fixed::ZERO;
            for at in start..end {
                let item = items[at];
                let cel = &self.els[item.idx as usize];
                let cl = &cel.c_layout;
                let (cross_len, min_len, max_len) = if is_row {
                    (
                        cel.anim_size.1.map_or(cl.height, Length::Px),
                        cl.min_height,
                        cl.max_height,
                    )
                } else {
                    (
                        cel.anim_size.0.map_or(cl.width, Length::Px),
                        cl.min_width,
                        cl.max_width,
                    )
                };
                let min_cross = min_len.resolve(inner_cross).unwrap_or(Fixed::ZERO);
                let max_cross = max_len.resolve(inner_cross);
                let margins = item.margin_cross.0 + item.margin_cross.1;
                let cross = if let Some(value) = cross_len.resolve(inner_cross) {
                    value
                } else if let (true, true, Some(cross)) = (item.stretch, single, inner_cross) {
                    (cross - margins).max(Fixed::ZERO)
                } else if let Some((_, cross)) =
                    item.natural.filter(|natural| natural.0 == item.main)
                {
                    // Flexing left the main size where content put it:
                    // the cross size measured then still holds.
                    cross
                } else if is_row {
                    self.measure(item.idx, (Some(item.main), None), parent, None, depth + 1)
                        .1
                } else {
                    self.measure(
                        item.idx,
                        (None, Some(item.main)),
                        parent,
                        inner_w.or(avail_w),
                        depth + 1,
                    )
                    .0
                };
                items[at].cross = clamp_opt(cross, min_cross, max_cross);
                line_cross = line_cross.max(items[at].outer_cross());
            }
            if let (true, Some(cross)) = (single, inner_cross) {
                line_cross = cross;
            }
            let mut line_main = gap * f(i32::try_from(end - start - 1).unwrap_or(0));
            for item in &mut items[start..end] {
                if item.stretch {
                    item.cross =
                        (line_cross - item.margin_cross.0 - item.margin_cross.1).max(Fixed::ZERO);
                }
                line_main += item.outer_main();
                // The line's cross size rides in `basis` from here on:
                // the hypothetical size has done its job.
                item.basis = line_cross;
            }
            content_main = content_main.max(line_main);
            content_cross =
                content_cross + line_cross + if start > 0 { cross_gap } else { Fixed::ZERO };
            start = end;
        }

        if let Some((origin_x, origin_y)) = commit {
            let container_main = inner_main.unwrap_or(content_main);
            let container_cross = inner_cross.unwrap_or(content_cross);
            let (mut cross_cursor, cross_between) = if single {
                (Fixed::ZERO, Fixed::ZERO)
            } else {
                distribute(
                    align_content,
                    container_cross - content_cross,
                    line_count as usize,
                )
            };
            let mut start = 0usize;
            while start < items.len() {
                let line_index = items[start].line;
                let mut end = start;
                while end < items.len() && items[end].line == line_index {
                    end += 1;
                }
                let line_cross = items[start].basis;
                let mut line_main = gap * f(i32::try_from(end - start - 1).unwrap_or(0));
                for item in &items[start..end] {
                    line_main += item.outer_main();
                }
                let (lead, between) = distribute(justify, container_main - line_main, end - start);
                let mut cursor = lead;
                for step in 0..(end - start) {
                    let at = if reverse {
                        end - 1 - step
                    } else {
                        start + step
                    };
                    let item = items[at];
                    let main_pos = cursor + item.margin_main.0;
                    cursor = cursor + item.outer_main() + gap + between;
                    let free = line_cross - item.outer_cross();
                    let cross_pos = cross_cursor
                        + item.margin_cross.0
                        + match item.align {
                            AlignItems::Start | AlignItems::Stretch => Fixed::ZERO,
                            AlignItems::Center => free / f(2),
                            AlignItems::End => free,
                        };
                    let rect = if is_row {
                        Rect::new(
                            origin_x + main_pos,
                            origin_y + cross_pos,
                            item.main,
                            item.cross,
                        )
                    } else {
                        Rect::new(
                            origin_x + cross_pos,
                            origin_y + main_pos,
                            item.cross,
                            item.main,
                        )
                    };
                    self.arrange(item.idx, rect, depth + 1);
                }
                cross_cursor = cross_cursor + line_cross + cross_gap + cross_between;
                start = end;
            }
        }
        self.pool.push(items);
        if is_row {
            (content_main, content_cross)
        } else {
            (content_cross, content_main)
        }
    }

    /// Place `i`'s in-flow children around the centre of `inner`, each at
    /// its natural size. Without `inner`, answers the room the wheel
    /// wants: three of its largest child each way.
    fn radial(
        &mut self,
        i: u32,
        start: renew_fixed::Angle,
        sweep: renew_fixed::Angle,
        inner: Option<Rect>,
        depth: u32,
    ) -> (Fixed, Fixed) {
        let mut items = self.collect(i);
        let mut largest = (Fixed::ZERO, Fixed::ZERO);
        for item in &mut items {
            let (w, h) = self.measure(item.idx, (None, None), (None, None), None, depth + 1);
            item.main = w;
            item.cross = h;
            largest = (largest.0.max(w), largest.1.max(h));
        }
        let wanted = (largest.0 * f(3), largest.1 * f(3));
        if let Some(inner) = inner {
            let count = u64::try_from(items.len()).unwrap_or(1).max(1);
            let (cx, cy) = inner.center();
            let reach = (
                ((inner.width - largest.0) / f(2)).max(Fixed::ZERO),
                ((inner.height - largest.1) / f(2)).max(Fixed::ZERO),
            );
            // A full circle divides by the count; an arc puts its first
            // and last children on its two ends.
            let (span, steps) = if sweep == renew_fixed::Angle::ZERO {
                (1u64 << 32, count)
            } else {
                (u64::from(sweep.to_bits()), count.saturating_sub(1).max(1))
            };
            for (nth, item) in items.iter().enumerate() {
                let turn = span * (nth as u64) / steps;
                let angle = start + renew_fixed::Angle::from_bits((turn & 0xffff_ffff) as u32);
                let (sin, cos) = angle.sin_cos();
                let rect = Rect::new(
                    cx + sin * reach.0 - item.main / f(2),
                    cy - cos * reach.1 - item.cross / f(2),
                    item.main,
                    item.cross,
                );
                self.arrange(item.idx, rect, depth + 1);
            }
        }
        self.pool.push(items);
        wanted
    }

    /// Lay out `i`'s in-flow children on a grid.
    fn grid(
        &mut self,
        i: u32,
        inner_w: Option<Fixed>,
        inner_h: Option<Fixed>,
        avail_w: Option<Fixed>,
        commit: Option<(Fixed, Fixed)>,
        depth: u32,
    ) -> (Fixed, Fixed) {
        const MAX_COLUMNS: usize = 64;
        let mut items = self.collect(i);
        let lay = &self.els[i as usize].c_layout;
        let (gap, row_gap, justify, align, auto_row) =
            (lay.gap, lay.cross_gap, lay.justify, lay.align, lay.auto_row);
        let mut col_tracks = [Track::Fr(Fixed::ONE); MAX_COLUMNS];
        let column_count = lay.columns.len().clamp(1, MAX_COLUMNS);
        for (slot, track) in col_tracks.iter_mut().zip(lay.columns.iter()) {
            *slot = *track;
        }
        let row_tracks: [Track; 16] =
            core::array::from_fn(|at| lay.rows.get(at).copied().unwrap_or(auto_row));
        let explicit_rows = lay.rows.len().min(16);
        if items.is_empty() {
            self.pool.push(items);
            return (Fixed::ZERO, Fixed::ZERO);
        }

        // Placement: explicit cells first where given, the rest flow
        // row-major into the first free run. Occupancy is one bitmask
        // per row.
        let mut occupied = self.pool.pop().unwrap_or_default();
        occupied.clear();
        let mask_of = |column: usize, span: usize| -> u64 {
            let bits = if span >= 64 {
                u64::MAX
            } else {
                (1u64 << span) - 1
            };
            bits << column
        };
        let mut cursor = (0usize, 0usize);
        // Each child adds at most one row past the explicit cap, so the
        // automatic flow is never short of room, and the rows (and the
        // work over them) stay linear in the children.
        let row_cap = (MAX_GRID_ROWS + items.len()).min(usize::from(u16::MAX));
        for item in &mut items {
            let cl = &self.els[item.idx as usize].c_layout;
            let span_c = cl
                .column
                .map_or(1, |cell| usize::from(cell.1.max(1)))
                .min(column_count);
            // Rows are bounded: a start or span from a careless (or
            // hostile) number cannot make the grid allocate or walk
            // tens of thousands of empty rows.
            let span_r = cl
                .row
                .map_or(1, |cell| usize::from(cell.1.max(1)))
                .min(MAX_GRID_ROWS);
            let (column, row) = if let (Some(column), Some(row)) = (cl.column, cl.row) {
                (
                    usize::from(column.0).min(column_count - span_c),
                    usize::from(row.0).min(MAX_GRID_ROWS - span_r),
                )
            } else {
                let fixed_column = cl
                    .column
                    .map(|column| usize::from(column.0).min(column_count - span_c));
                let mut row = cl.row.map_or(cursor.1, |row| {
                    usize::from(row.0).min(MAX_GRID_ROWS - span_r)
                });
                let mut column =
                    fixed_column.unwrap_or(if cl.row.is_some() { 0 } else { cursor.0 });
                loop {
                    let fits = column + span_c <= column_count
                        && (row..row + span_r).all(|r| {
                            occupied.get(r).is_none_or(|taken: &Item| {
                                taken.cell_mask() & mask_of(column, span_c) == 0
                            })
                        });
                    if fits {
                        break;
                    }
                    if fixed_column.is_some() {
                        row += 1;
                    } else {
                        column += 1;
                        if column + span_c > column_count {
                            column = 0;
                            row += 1;
                        }
                    }
                    if row + span_r > row_cap {
                        // No room left: this child is left out rather
                        // than stacked on another.
                        item.dropped = true;
                        break;
                    }
                }
                if cl.column.is_none() && cl.row.is_none() {
                    cursor = (column + span_c, row);
                    if cursor.0 >= column_count {
                        cursor = (0, row + 1);
                    }
                }
                (column, row)
            };
            if item.dropped {
                continue;
            }
            while occupied.len() < row + span_r {
                occupied.push(Item::default());
            }
            for taken in &mut occupied[row..row + span_r] {
                taken.set_cell_mask(taken.cell_mask() | mask_of(column, span_c));
            }
            item.cell = (
                u16::try_from(column).unwrap_or(0),
                u16::try_from(row).unwrap_or(u16::MAX),
                u16::try_from(span_c).unwrap_or(1),
                u16::try_from(span_r).unwrap_or(1),
            );
        }
        let row_count = occupied.len();
        self.pool.push(occupied);
        let parent = (inner_w, inner_h);

        // Column widths.
        let mut col_w = [Fixed::ZERO; MAX_COLUMNS];
        let mut fr_total = Fixed::ZERO;
        // Fixed tracks first; then one pass over the items sizes every
        // content track, so the work is items plus tracks, not their
        // product.
        for column in 0..column_count {
            match col_tracks[column] {
                Track::Px(value) => col_w[column] = value,
                Track::Fr(share) if inner_w.is_some() => fr_total += share,
                _ => {}
            }
        }
        for at in 0..items.len() {
            let item = items[at];
            if item.dropped {
                continue;
            }
            let column = usize::from(item.cell.0);
            let by_content = match col_tracks[column] {
                Track::Px(_) => false,
                Track::Fr(_) => inner_w.is_none(),
                Track::Auto => true,
            };
            if by_content && item.cell.2 == 1 {
                let margin = self.els[item.idx as usize].c_layout.margin;
                let (w, _) = self.measure(item.idx, (None, None), parent, avail_w, depth + 1);
                col_w[column] = col_w[column].max(w + margin.horizontal());
            }
        }
        let gaps_w = gap * f(i32::try_from(column_count - 1).unwrap_or(0));
        if let Some(width) = inner_w
            && fr_total > Fixed::ZERO
        {
            let mut fixed_sum = gaps_w;
            for column in 0..column_count {
                if !matches!(col_tracks[column], Track::Fr(_)) {
                    fixed_sum += col_w[column];
                }
            }
            let free = (width - fixed_sum).max(Fixed::ZERO);
            for column in 0..column_count {
                if let Track::Fr(share) = col_tracks[column] {
                    col_w[column] = free * share / fr_total;
                }
            }
        }
        let span_width = |col_w: &[Fixed; MAX_COLUMNS], column: u16, span: u16| -> Fixed {
            let mut width = gap * f(i32::from(span.max(1)) - 1);
            for at in
                usize::from(column)..(usize::from(column) + usize::from(span)).min(MAX_COLUMNS)
            {
                width += col_w[at];
            }
            width
        };

        // Row heights.
        let mut row_h = self.pool.pop().unwrap_or_default();
        row_h.clear();
        row_h.resize(row_count, Item::default());
        let track_of = |row: usize| {
            if row < explicit_rows {
                row_tracks[row]
            } else {
                auto_row
            }
        };
        let mut fr_rows = Fixed::ZERO;
        for row in 0..row_count {
            match track_of(row) {
                Track::Px(value) => row_h[row].main = value,
                Track::Fr(share) if inner_h.is_some() => fr_rows += share,
                _ => {}
            }
        }
        for at in 0..items.len() {
            let item = items[at];
            if item.dropped {
                continue;
            }
            let row = usize::from(item.cell.1).min(row_count - 1);
            let by_content = match track_of(row) {
                Track::Px(_) => false,
                Track::Fr(_) => inner_h.is_none(),
                Track::Auto => true,
            };
            if by_content && item.cell.3 == 1 {
                let cel = &self.els[item.idx as usize];
                let margin = cel.c_layout.margin;
                let stretch_w = cel.c_layout.width == Length::Auto && cel.anim_size.0.is_none();
                let cell_w = span_width(&col_w, item.cell.0, item.cell.2);
                let forced = stretch_w.then(|| (cell_w - margin.horizontal()).max(Fixed::ZERO));
                let (_, h) = self.measure(
                    item.idx,
                    (forced, None),
                    (Some(cell_w), None),
                    Some(cell_w),
                    depth + 1,
                );
                row_h[row].main = row_h[row].main.max(h + margin.vertical());
            }
        }
        let gaps_h = row_gap * f(i32::try_from(row_count.saturating_sub(1)).unwrap_or(0));
        if let Some(height) = inner_h
            && fr_rows > Fixed::ZERO
        {
            let mut fixed_sum = gaps_h;
            for row in 0..row_count {
                if !matches!(track_of(row), Track::Fr(_)) {
                    fixed_sum += row_h[row].main;
                }
            }
            let free = (height - fixed_sum).max(Fixed::ZERO);
            for row in 0..row_count {
                if let Track::Fr(share) = track_of(row) {
                    row_h[row].main = free * share / fr_rows;
                }
            }
        }

        let mut content = (gaps_w, gaps_h);
        for width in &col_w[..column_count] {
            content.0 += *width;
        }
        for row in &row_h {
            content.1 += row.main;
        }

        if let Some((origin_x, origin_y)) = commit {
            // Prefix positions ride in `cross` of the row scratch.
            let mut y = Fixed::ZERO;
            for row in &mut row_h {
                row.cross = y;
                y = y + row.main + row_gap;
            }
            let mut col_x = [Fixed::ZERO; MAX_COLUMNS];
            let mut x = Fixed::ZERO;
            for column in 0..column_count {
                col_x[column] = x;
                x = x + col_w[column] + gap;
            }
            for at in 0..items.len() {
                let item = items[at];
                if item.dropped {
                    self.els[item.idx as usize].overflowed = true;
                    continue;
                }
                let (column, row, span_c, span_r) = item.cell;
                let cell_w = span_width(&col_w, column, span_c);
                let last_row = (usize::from(row) + usize::from(span_r) - 1).min(row_count - 1);
                let cell_y = row_h[usize::from(row).min(row_count - 1)].cross;
                let cell_h = row_h[last_row].cross + row_h[last_row].main - cell_y;
                let cel = &self.els[item.idx as usize];
                let cl = &cel.c_layout;
                let margin = cl.margin;
                let own_align = cl.align_self.unwrap_or(align);
                let stretch_w = cl.width == Length::Auto
                    && cel.anim_size.0.is_none()
                    && cl.aspect_ratio.is_none();
                let stretch_h = cl.height == Length::Auto
                    && cel.anim_size.1.is_none()
                    && own_align == AlignItems::Stretch
                    && cl.aspect_ratio.is_none();
                let forced = (
                    stretch_w.then(|| (cell_w - margin.horizontal()).max(Fixed::ZERO)),
                    stretch_h.then(|| (cell_h - margin.vertical()).max(Fixed::ZERO)),
                );
                let (w, h) = self.measure(
                    item.idx,
                    forced,
                    (Some(cell_w), Some(cell_h)),
                    Some(cell_w),
                    depth + 1,
                );
                let free_w = cell_w - w - margin.horizontal();
                let free_h = cell_h - h - margin.vertical();
                let dx = match justify {
                    Justify::Center => free_w / f(2),
                    Justify::End => free_w,
                    _ => Fixed::ZERO,
                };
                let dy = match own_align {
                    AlignItems::Center => free_h / f(2),
                    AlignItems::End => free_h,
                    _ => Fixed::ZERO,
                };
                let rect = Rect::new(
                    origin_x + col_x[usize::from(column)] + margin.left + dx,
                    origin_y + cell_y + margin.top + dy,
                    w,
                    h,
                );
                self.arrange(item.idx, rect, depth + 1);
            }
        }
        self.pool.push(row_h);
        self.pool.push(items);
        content
    }
}

impl Item {
    /// A row's occupancy bitmask, kept in the raw bits of two scratch
    /// fields while the grid is being filled.
    fn cell_mask(&self) -> u64 {
        self.min_main.to_bits().cast_unsigned()
    }

    fn set_cell_mask(&mut self, mask: u64) {
        self.min_main = Fixed::from_bits(mask.cast_signed());
    }
}
