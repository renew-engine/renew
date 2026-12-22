//! A cost grid for path search, exported from tile layers.

use crate::coord::{TileCoord, TileRect};
use crate::edit::MAX_FLOOD_AREA;
use crate::layer::LayerId;
use crate::map::{MapError, TileMap};
use crate::tileset::NavCost;
use renew_fixed::{Digest, Fixed};

/// Path-search costs over a rectangle of cells: blocked, or walkable at a cost multiplier.
///
/// Cells are row-major from `min`. Costs are positive fixed-point multipliers up to 65535; a
/// path search multiplies its step length by the cost of the cell it enters. On hexagonal and
/// staggered grids the cells are in the grid's own coordinates; walk them with
/// [`Grid::neighbours`](crate::Grid::neighbours).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CostGrid {
    min: TileCoord,
    width: u32,
    height: u32,
    /// Raw fixed-point bits of each cost, 0 for blocked.
    costs: Vec<u32>,
}

impl CostGrid {
    /// The first cell (top-left).
    #[must_use]
    pub const fn min(&self) -> TileCoord {
        self.min
    }

    /// Columns.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Rows.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// The rectangle covered.
    #[must_use]
    pub const fn rect(&self) -> TileRect {
        TileRect::from_size(self.min, self.width, self.height)
    }

    fn index(&self, cell: TileCoord) -> Option<usize> {
        if !self.rect().contains(cell) {
            return None;
        }
        let x = (i64::from(cell.x) - i64::from(self.min.x)) as usize;
        let y = (i64::from(cell.y) - i64::from(self.min.y)) as usize;
        Some(y * self.width as usize + x)
    }

    /// The cost of entering `cell`; `None` when blocked or outside the grid.
    #[must_use]
    pub fn cost(&self, cell: TileCoord) -> Option<Fixed> {
        let raw = *self.costs.get(self.index(cell)?)?;
        (raw != 0).then(|| Fixed::from_bits(i64::from(raw)))
    }

    /// Whether `cell` can be entered.
    #[must_use]
    pub fn is_walkable(&self, cell: TileCoord) -> bool {
        self.cost(cell).is_some()
    }

    /// Every cell with its cost (`None` for blocked), row-major.
    pub fn cells(&self) -> impl Iterator<Item = (TileCoord, Option<Fixed>)> + '_ {
        self.rect().cells().zip(
            self.costs
                .iter()
                .map(|&raw| (raw != 0).then(|| Fixed::from_bits(i64::from(raw)))),
        )
    }

    /// FNV-1a over the grid.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_i32(self.min.x);
        d.write_i32(self.min.y);
        d.write_u32(self.width);
        d.write_u32(self.height);
        for &c in &self.costs {
            d.write_u32(c);
        }
        d.finish()
    }
}

fn to_raw(cost: Fixed) -> u32 {
    let max = Fixed::from_int(65535);
    let c = cost.clamp(Fixed::EPSILON, max);
    u32::try_from(c.to_bits()).unwrap_or(u32::MAX)
}

/// Build the cost grid of `region` from the tiles of `layers`.
///
/// A cell is blocked when any layer's tile there blocks ([`NavCost::Blocked`], or under
/// [`NavCost::Default`] a whole-cell collision solid from every side). Otherwise its cost is the
/// largest [`NavCost::Cost`] among its tiles, below one included (a road at one half on a grass
/// layer with no cost of its own costs one half), or one when no tile states a cost. A cell with no tile in any layer costs
/// `empty`, or is blocked when `empty` is `None` (side views, where empty cells are air).
///
/// # Errors
///
/// [`MapError::RegionTooLarge`] past [`MAX_FLOOD_AREA`] cells, or a bad layer.
pub fn cost_grid(
    map: &TileMap,
    layers: &[LayerId],
    region: TileRect,
    empty: Option<Fixed>,
) -> Result<CostGrid, MapError> {
    if region.area() > MAX_FLOOD_AREA {
        return Err(MapError::RegionTooLarge {
            cells: region.area(),
        });
    }
    let tile_layers = layers
        .iter()
        .map(|&l| map.tile_layer(l))
        .collect::<Result<Vec<_>, _>>()?;
    let empty_raw = empty.map_or(0, to_raw);
    let mut costs = Vec::with_capacity(region.area() as usize);
    for cell in region.cells() {
        let mut any = false;
        let mut blocked = false;
        let mut cost: Option<Fixed> = None;
        for layer in &tile_layers {
            let Some(tile) = layer.get(cell) else {
                continue;
            };
            any = true;
            let Some(data) = map.tile_data(tile) else {
                continue;
            };
            if data.blocks_navigation() {
                blocked = true;
                break;
            }
            if let NavCost::Cost(c) = data.nav {
                cost = Some(cost.map_or(c, |k| k.max(c)));
            }
        }
        costs.push(match (any, blocked) {
            (_, true) => 0,
            (true, false) => to_raw(cost.unwrap_or(Fixed::ONE)),
            (false, false) => empty_raw,
        });
    }
    Ok(CostGrid {
        min: region.min,
        width: region.width(),
        height: region.height(),
        costs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::Grid;
    use crate::layer::{Layer, TileLayer};
    use crate::tile::Tile;
    use crate::tileset::{TileCollision, TileSet};

    #[test]
    fn walls_block_and_mud_costs() {
        let mut set = TileSet::new("s", 8, 8, 3).expect("set");
        set.set_collision(1, Some(TileCollision::full()))
            .expect("wall");
        set.tile_mut(2).expect("mud").nav = NavCost::Cost(Fixed::from_int(3));
        let mut map = TileMap::new(Grid::orthogonal(8, 8).expect("grid"));
        map.add_tile_set(set).expect("set");
        let ground = map
            .add_layer(Layer::Tiles(TileLayer::new("g")))
            .expect("layer");
        map.put(ground, TileCoord::new(0, 0), Tile::new(0, 0))
            .expect("floor");
        map.put(ground, TileCoord::new(1, 0), Tile::new(0, 1))
            .expect("wall");
        map.put(ground, TileCoord::new(2, 0), Tile::new(0, 2))
            .expect("mud");
        let region = TileRect::from_size(TileCoord::new(0, 0), 4, 1);
        let g = cost_grid(&map, &[ground], region, None).expect("grid");
        assert_eq!(g.cost(TileCoord::new(0, 0)), Some(Fixed::ONE));
        assert_eq!(g.cost(TileCoord::new(1, 0)), None);
        assert_eq!(g.cost(TileCoord::new(2, 0)), Some(Fixed::from_int(3)));
        assert_eq!(g.cost(TileCoord::new(3, 0)), None);
        let open = cost_grid(&map, &[ground], region, Some(Fixed::ONE)).expect("grid");
        assert_eq!(open.cost(TileCoord::new(3, 0)), Some(Fixed::ONE));
        assert_ne!(g.digest(), open.digest());
    }
}
