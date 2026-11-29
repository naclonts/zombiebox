//! Seeded county geography, roads and buildable parcels.
use super::{
    District, Ground, Landmark, LandmarkKind, Lot, Position, Tile, WORLD_SIZE, Water,
    blueprint::GridRect, noise, relief::NaturalTerrainField, town_planner::TownPlan,
};

// Work in a local valley coordinate system, then rotate and reflect the entire
// plan. This keeps the watershed, streets and building frontages aligned.
#[derive(Clone, Copy)]
struct Plan {
    seed: u64,
    rotation: u64,
    mirror: bool,
}
impl Plan {
    fn point(&self, mut x: i32, y: i32) -> Position {
        if self.mirror {
            x = WORLD_SIZE - 1 - x;
        }
        let n = WORLD_SIZE - 1;
        match self.rotation {
            0 => Position::new(x, y),
            1 => Position::new(n - y, x),
            2 => Position::new(n - x, n - y),
            _ => Position::new(y, n - x),
        }
    }
    fn index(&self, x: i32, y: i32) -> usize {
        let p = self.point(x, y);
        (p.y * WORLD_SIZE + p.x) as usize
    }
    fn river_x(&self, y: i32) -> i32 {
        let phase = (noise(self.seed, 2, 0, 0) % 80) as i32;
        // Interpolated coarse offsets form a continuous, winding channel.
        let k = (y + phase) / 64;
        let t = (y + phase) % 64;
        let a = (noise(self.seed, 3, k, 0) % 29) as i32 - 14;
        let b = (noise(self.seed, 3, k + 1, 0) % 29) as i32 - 14;
        355 + (a * (64 - t) + b * t) / 64
    }
    fn road(&self, tiles: &mut [Tile], x: i32, y: i32, ground: Ground) {
        if !(0..WORLD_SIZE).contains(&x) || !(0..WORLD_SIZE).contains(&y) {
            return;
        }
        let t = &mut tiles[self.index(x, y)];
        t.ground = match t.ground {
            Ground::River | Ground::Lake | Ground::Bridge => Ground::Bridge,
            _ => ground,
        };
        if t.elevation > 100 {
            t.elevation = 100;
        }
    }
    fn line(&self, tiles: &mut [Tile], a: (i32, i32), b: (i32, i32), ground: Ground) {
        self.paint_corridor(a, b, |x, y| self.road(tiles, x, y, ground));
    }

    /// Regional approaches join the classified town raster without changing
    /// the pavement class where their five-tile corridors meet.
    fn extension_line(&self, tiles: &mut [Tile], a: (i32, i32), b: (i32, i32), ground: Ground) {
        self.paint_corridor(a, b, |x, y| {
            if let Some(index) = self.point(x, y).index() {
                let tile = &mut tiles[index];
                if !tile.ground.is_road() {
                    tile.ground = if tile.water.is_some() {
                        Ground::Bridge
                    } else {
                        ground
                    };
                }
            }
        });
    }

    fn road_centerline(&self, a: (i32, i32), b: (i32, i32)) -> Vec<Position> {
        let (mut x, mut y) = a;
        let dx = (b.0 - x).abs();
        let dy = (b.1 - y).abs();
        let sx = if x < b.0 { 1 } else { -1 };
        let sy = if y < b.1 { 1 } else { -1 };
        let mut err = dx - dy;
        let mut out = Vec::new();
        loop {
            let point = self.point(x, y);
            if out.last() != Some(&point) {
                out.push(point);
            }
            if (x, y) == b {
                break;
            }
            let e = 2 * err;
            if e > -dy {
                err -= dy;
                x += sx;
            }
            if e < dx {
                err += dx;
                y += sy;
            }
        }
        out
    }

    fn paint_corridor(&self, a: (i32, i32), b: (i32, i32), mut paint: impl FnMut(i32, i32)) {
        let (mut x, mut y) = a;
        let dx = (b.0 - x).abs();
        let dy = (b.1 - y).abs();
        let sx = if x < b.0 { 1 } else { -1 };
        let sy = if y < b.1 { 1 } else { -1 };
        let mut err = dx - dy;
        loop {
            for oy in -2..=2 {
                for ox in -2..=2 {
                    paint(x + ox, y + oy);
                }
            }
            if (x, y) == b {
                break;
            }
            let e = 2 * err;
            if e > -dy {
                err -= dy;
                x += sx;
            }
            if e < dx {
                err += dx;
                y += sy;
            }
        }
    }
    fn lot(
        &self,
        tiles: &mut [Tile],
        lots: &mut Vec<Lot>,
        rect: (i32, i32, i32, i32),
        district: District,
        front: (i32, i32),
    ) {
        let (x0, y0, x1, y1) = rect;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let t = &mut tiles[self.index(x, y)];
                t.district = district;
                t.ground = Ground::Grass;
                let lot_rolling =
                    (((x as f32) / 14.0).sin() * 8.0) as i32 + field(self.seed, 6, x, y, 32) / 10;
                t.elevation = (80 + lot_rolling).clamp(55, 115) as u8;
            }
        }
        let corners = [
            self.point(x0, y0),
            self.point(x0, y1),
            self.point(x1, y0),
            self.point(x1, y1),
        ];
        let min = Position::new(
            corners.iter().map(|p| p.x).min().unwrap(),
            corners.iter().map(|p| p.y).min().unwrap(),
        );
        let max = Position::new(
            corners.iter().map(|p| p.x).max().unwrap(),
            corners.iter().map(|p| p.y).max().unwrap(),
        );
        lots.push(Lot {
            min,
            max,
            district,
            front: self.point(front.0, front.1),
        });
    }
    fn cabin(&self, tiles: &mut [Tile], lots: &mut Vec<Lot>, cx: i32, top: i32, bottom: i32) {
        let cy = (top + bottom) / 2;
        for y in cy - 22..=cy + 22 {
            for x in cx - 23..=cx + 23 {
                let t = &mut tiles[self.index(x, y)];
                if (x - cx) * (x - cx) * 400 + (y - cy) * (y - cy) * 529 < 529 * 484
                    && t.water.is_none()
                    && !t.ground.is_road()
                    && !((cx - 13..=cx + 13).contains(&x) && (top..=bottom).contains(&y))
                {
                    t.ground = Ground::Forest;
                    t.district = District::Woods;
                }
            }
        }
        self.lot(
            tiles,
            lots,
            (cx - 13, top, cx + 13, bottom),
            District::Woods,
            (cx, bottom),
        );
    }
    fn landmark(
        &self,
        tiles: &mut [Tile],
        kind: LandmarkKind,
        district: District,
        x: i32,
        y: i32,
    ) -> Landmark {
        tiles[self.index(x, y)].district = district;
        Landmark {
            kind,
            entrance: self.point(x, y),
        }
    }
}

// Bilinear interpolation avoids square-edged biome patches.
fn field(seed: u64, domain: u64, x: i32, y: i32, scale: i32) -> i32 {
    let (cx, cy) = (x / scale, y / scale);
    let (u, v) = (x % scale, y % scale);
    let n = |a, b| (noise(seed, domain, a, b) % 256) as i32;
    let a = n(cx, cy) * (scale - u) + n(cx + 1, cy) * u;
    let b = n(cx, cy + 1) * (scale - u) + n(cx + 1, cy + 1) * u;
    (a * (scale - v) + b * v) / (scale * scale)
}

struct NaturalLayout {
    plan: Plan,
    pass_y: i32,
    lake_x: i32,
    lake_y: i32,
    rx: i32,
    ry: i32,
}

/// Paint only the seed-stable natural classification and base elevation. New
/// geography can plan roads from this untouched field; legacy generation uses
/// the same function so its initial raster remains byte-for-byte compatible.
fn paint_natural(seed: u64, tiles: &mut [Tile]) -> NaturalLayout {
    let plan = Plan {
        seed,
        rotation: noise(seed, 0, 0, 0) % 4,
        mirror: noise(seed, 1, 0, 0).is_multiple_of(2),
    };
    let lake_y = 365 + (noise(seed, 9, 0, 0) % 27) as i32;
    let lake_x = plan.river_x(lake_y);
    let rx = 34 + (noise(seed, 10, 0, 0) % 12) as i32;
    let ry = 33 + (noise(seed, 11, 0, 0) % 16) as i32;
    let pass_y = 212 + (noise(seed, 33, 0, 0) % 49) as i32;
    let ridge_edge = |y: i32| {
        let spine = 25 + field(seed, 12, 0, y, 57) / 5;
        spine * ((y - pass_y).abs() - 5).clamp(0, 32) / 32
    };
    for y in 0..WORLD_SIZE {
        let mountain_edge = ridge_edge(y);
        let channel = plan.river_x(y);
        let water_level = 40 - y / 32;
        for x in 0..WORLD_SIZE {
            let t = &mut tiles[plan.index(x, y)];
            let ridge = x < mountain_edge;
            let bank_distance = (x - channel).abs();
            let river = bank_distance <= 4 + field(seed, 34, 0, y, 39) / 72;
            let dx = x - lake_x;
            let dy = y - lake_y;
            let local_rx = rx + (field(seed, 20, x, y, 32) - 128) / 24;
            let lake =
                dx * dx * ry * ry + dy * dy * local_rx * local_rx < local_rx * local_rx * ry * ry;
            let woodland =
                field(seed, 5, x, y, 78) + (x - 365).clamp(0, 70) + (115 - y).clamp(0, 48) > 146;
            let cultivated = y + (field(seed, 35, x, y, 75) - 128) / 2 > 320;
            t.water = if lake {
                Some(Water::Lake)
            } else if river {
                Some(Water::River)
            } else {
                None
            };
            t.ground = if ridge {
                Ground::Mountain
            } else if lake {
                Ground::Lake
            } else if river {
                Ground::River
            } else if woodland {
                Ground::Forest
            } else if cultivated {
                Ground::Field
            } else {
                Ground::Grass
            };
            t.district = if woodland {
                District::Woods
            } else {
                District::Farm
            };
            let floodplain = water_level + (bank_distance - 5).clamp(0, 36);
            let rolling = field(seed, 6, x, y, 64) / 14;
            let relief = (mountain_edge + 24 - x).max(0) * 2;
            t.elevation = if lake {
                (40 - lake_y / 32) as u8
            } else if river {
                water_level as u8
            } else {
                (floodplain + rolling * bank_distance.min(30) / 30 + relief).clamp(0, 255) as u8
            };
        }
    }
    NaturalLayout {
        plan,
        pass_y,
        lake_x,
        lake_y,
        rx,
        ry,
    }
}

/// Fit a square lot on a cardinal frontage, leaving a public approach from
/// the selected road tile to the tile immediately outside the parcel.
fn place_roadside_lot(
    tiles: &mut [Tile],
    lots: &mut Vec<Lot>,
    reserved: &[GridRect],
    road: Position,
    normal: (i32, i32),
    half_size: i32,
    district: District,
) -> bool {
    let outward = |steps| Position::new(road.x + normal.0 * steps, road.y + normal.1 * steps);
    for gap in 3..=13 {
        let front = outward(gap);
        let center = outward(gap + half_size);
        let min = Position::new(center.x - half_size, center.y - half_size);
        let max = Position::new(center.x + half_size, center.y + half_size);
        let rect = GridRect::new(min, max);
        if min.x < 1 || min.y < 1 || max.x >= WORLD_SIZE - 1 || max.y >= WORLD_SIZE - 1 {
            continue;
        }
        if lots
            .iter()
            .map(|lot| GridRect::new(lot.min, lot.max))
            .chain(reserved.iter().copied())
            .any(|occupied| {
                rect.intersects(occupied) || (1..gap).any(|step| occupied.contains(outward(step)))
            })
            || (1..gap).any(|step| tiles[outward(step).index().unwrap()].water.is_some())
        {
            continue;
        }
        if (min.y - 1..=max.y + 1).any(|y| {
            (min.x - 1..=max.x + 1).any(|x| {
                let t = &tiles[(y * WORLD_SIZE + x) as usize];
                t.water.is_some() || t.ground.is_road()
            })
        }) {
            continue;
        }
        for y in min.y..=max.y {
            for x in min.x..=max.x {
                let tile = &mut tiles[(y * WORLD_SIZE + x) as usize];
                tile.district = district;
                tile.ground = Ground::Grass;
            }
        }
        for step in 1..gap {
            let tile = &mut tiles[outward(step).index().unwrap()];
            if !tile.ground.is_road() {
                tile.ground = Ground::Street;
            }
        }
        lots.push(Lot {
            min,
            max,
            district,
            front,
        });
        return true;
    }
    false
}

/// Fit nearest the preferred longitudinal position, allowing a parcel to
/// slide along the street past earlier reservations, bends and wetlands.
fn infill_street(
    tiles: &mut [Tile],
    lots: &mut Vec<Lot>,
    reserved: &[GridRect],
    road: &[Position],
    fraction: usize,
    radius: i32,
    district: District,
) -> Option<Position> {
    let first = road.first()?;
    let last = road.last()?;
    let normal = if first.x.abs_diff(last.x) >= first.y.abs_diff(last.y) {
        (0, 1)
    } else {
        (1, 0)
    };
    let preferred = (road.len() - 1) * fraction / 100;
    let mut indices: Vec<_> = (0..road.len()).collect();
    indices.sort_by_key(|i| (i.abs_diff(preferred), *i));
    indices.into_iter().find_map(|index| {
        let p = road[index];
        [normal, (-normal.0, -normal.1)].into_iter().find_map(|n| {
            place_roadside_lot(tiles, lots, reserved, p, n, radius, district).then_some(p)
        })
    })
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ValleyMeta {
    pub rotation: u64,
    pub mirror: bool,
    pub pass_y: i32,
    pub town_min: (i32, i32),
    pub town_max: (i32, i32),
    pub lake_center: (i32, i32),
    pub lake_radii: (i32, i32),
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn generate(seed: u64, tiles: &mut [Tile]) -> (Vec<Landmark>, Vec<Lot>) {
    let (landmarks, lots, _) = generate_with_meta(seed, tiles, false);
    (landmarks, lots)
}

pub(super) fn generate_with_meta(
    seed: u64,
    tiles: &mut [Tile],
    reserve_starting_houses: bool,
) -> (Vec<Landmark>, Vec<Lot>, ValleyMeta) {
    let natural = paint_natural(seed, tiles);
    let plan = natural.plan;
    let (lake_x, lake_y, rx, ry, pass_y) = (
        natural.lake_x,
        natural.lake_y,
        natural.rx,
        natural.ry,
        natural.pass_y,
    );
    let ridge_edge = |y: i32| {
        let spine = 25 + field(seed, 12, 0, y, 57) / 5;
        spine * ((y - pass_y).abs() - 5).clamp(0, 32) / 32
    };
    // Independent block widths give each seed its own network and frontage.
    let mut xs = [0; 6];
    let mut ys = [0; 6];
    xs[0] = 130 + (noise(seed, 14, 0, 0) % 13) as i32;
    ys[0] = 150 + (noise(seed, 15, 0, 0) % 17) as i32;
    for i in 1..6 {
        xs[i] = xs[i - 1] + 32 + (noise(seed, 16, i as i32, 0) % 7) as i32;
        ys[i] = ys[i - 1] + 32 + (noise(seed, 17, i as i32, 0) % 7) as i32;
    }
    // The town sits on the broad shelf between the ridge and river. Civic
    // frontages keep their central neighbors as the outer city corners vary.
    // Leave both banks intact. A large southern lake can extend into the
    // proposed town apron. Slide the whole street plan up-valley to the
    // nearest dry shelf, preserving the road widths and lot frontages.
    let bank_setback = (xs[5] - 330).max(0);
    for x in &mut xs {
        *x -= bank_setback;
    }
    while (ys[0] - 2..=ys[5] + 2)
        .any(|y| (xs[0] - 2..=xs[5] + 2).any(|x| tiles[plan.index(x, y)].water.is_some()))
    {
        for y in &mut ys {
            *y -= 4;
        }
    }
    let hospital_col = if noise(seed, 24, 0, 0).is_multiple_of(2) {
        0
    } else {
        4
    };
    let police_col = 4 - hospital_col;
    let city_block = |col: usize, row: usize| {
        (1..=3).contains(&col)
            && (1..=3).contains(&row)
            && (col == 2
                || row >= 2
                || col == police_col.clamp(1, 3)
                || !noise(seed, 36, col as i32, row as i32).is_multiple_of(3))
    };
    // Roads and their adjacent blocks share the same town footprint.
    for y in ys[0] - 2..=ys[5] + 2 {
        for x in xs[0] - 2..=xs[5] + 2 {
            let col = xs.partition_point(|&v| v <= x).saturating_sub(1);
            let row = ys.partition_point(|&v| v <= y).saturating_sub(1);
            let city = city_block(col, row);
            let t = &mut tiles[plan.index(x, y)];
            t.district = if city {
                District::City
            } else {
                District::Residential
            };
            t.ground = Ground::Grass;
            let town_rolling =
                (((x as f32) / 14.0).sin() * 8.0) as i32 + field(seed, 6, x, y, 32) / 10;
            t.elevation = (80 + town_rolling).clamp(55, 115) as u8;
            debug_assert!(t.water.is_none(), "town shelf must be above water");
        }
    }
    // Selected suburban side streets end in pairs of short lanes. Lots
    // retain their cross-street entrances, and the central grid stays open.
    for (col, &x) in xs.iter().enumerate() {
        for row in 0..ys.len() - 1 {
            let (start, end) = (ys[row], ys[row + 1]);
            let lane = noise(seed, 38, col as i32, row as i32);
            if (1..5).contains(&col) && (row == 0 || row == 4) && lane.is_multiple_of(2) {
                let tip = start + 7 + (lane % 9) as i32;
                plan.line(tiles, (x, start), (x, tip), Ground::Street);
                plan.line(tiles, (x, end - 6), (x, end), Ground::Street);
            } else {
                plan.line(tiles, (x, start), (x, end), Ground::Street);
            }
        }
    }
    for &y in &ys {
        plan.line(tiles, (xs[0], y), (xs[5], y), Ground::Street);
    }
    let arterial = ys[3];
    let cabin_x = 412 + (noise(seed, 21, 0, 0) % 21) as i32;
    let base_x = 90 + (noise(seed, 22, 0, 0) % 3) as i32;
    let base_y = 330 + (noise(seed, 23, 0, 0) % 22) as i32;
    plan.line(tiles, (85, arterial), (cabin_x, arterial), Ground::Road);
    // Seed-varied rural branch ends in a quiet cul-de-sac.
    let branch_y = ys[5] + 18 + (noise(seed, 18, 0, 0) % 20) as i32;
    let branch_x = xs[1] + (noise(seed, 19, 0, 0) % ((xs[4] - xs[1]) as u64)) as i32;
    plan.line(
        tiles,
        (branch_x, ys[5]),
        (branch_x, branch_y),
        Ground::Street,
    );
    plan.line(
        tiles,
        (branch_x - 8, branch_y),
        (branch_x + 8, branch_y),
        Ground::Street,
    );
    plan.line(tiles, (cabin_x, arterial), (cabin_x, 225), Ground::Trail);
    let bend_x = 74 + (noise(seed, 25, 0, 0) % 12) as i32;
    plan.line(
        tiles,
        (85, arterial),
        (bend_x, (arterial + base_y) / 2),
        Ground::Road,
    );
    plan.line(
        tiles,
        (bend_x, (arterial + base_y) / 2),
        (85, base_y),
        Ground::Road,
    );
    plan.line(tiles, (85, base_y), (base_x + 15, base_y), Ground::Road);
    let mut shore_x = lake_x;
    while tiles[plan.index(shore_x, lake_y)].water == Some(Water::Lake) {
        shore_x += 1;
    }
    shore_x += 2;
    plan.line(tiles, (cabin_x, arterial), (cabin_x, lake_y), Ground::Trail);
    plan.line(tiles, (cabin_x, lake_y), (shore_x, lake_y), Ground::Trail);
    if noise(seed, 26, 0, 0).is_multiple_of(2) {
        let crossing_y = ys[0] - 15 - (noise(seed, 37, 0, 0) % 22) as i32;
        let east_bank = cabin_x - 12;
        plan.line(
            tiles,
            (xs[5], ys[0]),
            (xs[5] + 12, crossing_y + 5),
            Ground::Road,
        );
        plan.line(
            tiles,
            (xs[5] + 12, crossing_y + 5),
            (east_bank, crossing_y),
            Ground::Road,
        );
        plan.line(
            tiles,
            (east_bank, crossing_y),
            (cabin_x + 22, crossing_y + 28),
            Ground::Road,
        );
        plan.line(
            tiles,
            (cabin_x + 22, crossing_y + 28),
            (cabin_x + 20, 225),
            Ground::Road,
        );
        plan.line(tiles, (cabin_x + 20, 225), (cabin_x, 225), Ground::Road);
    }
    let trail_y = pass_y - 20;
    let trail_x = ridge_edge(trail_y) + 3;
    plan.line(tiles, (85, arterial), (55, pass_y), Ground::Trail);
    plan.line(tiles, (55, pass_y), (trail_x, trail_y), Ground::Trail);
    let mut lots = Vec::new();
    for row in 0..5 {
        for col in 0..5 {
            let (x, y) = (xs[col], ys[row]);
            let (right, bottom) = (xs[col + 1], ys[row + 1]);
            let district = if (row, col) == (3, hospital_col) {
                District::Hospital
            } else if (row, col) == (1, police_col) {
                District::Police
            } else if city_block(col, row) {
                District::City
            } else {
                District::Residential
            };
            // Keep the starting street's five blocks deep enough for the
            // furnished families, including the two larger footprints.
            let starter_frontage = reserve_starting_houses && row == 0;
            if district == District::Residential
                && !starter_frontage
                && (bottom - y >= 33)
                && !noise(seed, 31, col as i32, row as i32).is_multiple_of(3)
            {
                let middle = (y + bottom) / 2;
                plan.lot(
                    tiles,
                    &mut lots,
                    (x + 3, y + 3, right - 3, middle),
                    district,
                    ((x + right) / 2, y + 3),
                );
                plan.lot(
                    tiles,
                    &mut lots,
                    (x + 3, middle + 1, right - 3, bottom - 3),
                    district,
                    ((x + right) / 2, bottom - 3),
                );
            } else {
                plan.lot(
                    tiles,
                    &mut lots,
                    (x + 3, y + 3, right - 3, bottom - 3),
                    district,
                    ((x + right) / 2, y + 3),
                );
            }
        }
    }
    // Cabin clearings remain surrounded by actual woodland even where the
    // regional noise happens to favor grass. Additional lanes keep their
    // parcels well east of the lake and the main clearing.
    let mut cabins = vec![(cabin_x, 198, 222)];
    let extras = (noise(seed, 32, 0, 0) % 3) as usize;
    if extras > 0 {
        plan.line(tiles, (cabin_x, arterial), (480, arterial), Ground::Trail);
        plan.line(tiles, (480, arterial), (480, 77), Ground::Trail);
        plan.line(tiles, (480, 77), (460, 77), Ground::Trail);
        cabins.push((460, 50, 74));
    }
    if extras > 1 {
        plan.line(tiles, (480, arterial), (480, 327), Ground::Trail);
        plan.line(tiles, (480, 327), (460, 327), Ground::Trail);
        cabins.push((460, 300, 324));
    }
    for (cx, top, bottom) in cabins {
        plan.cabin(tiles, &mut lots, cx, top, bottom);
    }
    let hospital_x = (xs[hospital_col] + xs[hospital_col + 1]) / 2;
    let police_x = (xs[police_col] + xs[police_col + 1]) / 2;
    let landmarks = vec![
        plan.landmark(
            tiles,
            LandmarkKind::Residential,
            District::Residential,
            (xs[0] + xs[1]) / 2,
            ys[0],
        ),
        plan.landmark(
            tiles,
            LandmarkKind::Downtown,
            District::City,
            (xs[2] + xs[3]) / 2,
            ys[2],
        ),
        plan.landmark(
            tiles,
            LandmarkKind::Hospital,
            District::Hospital,
            hospital_x,
            ys[3],
        ),
        plan.landmark(
            tiles,
            LandmarkKind::Police,
            District::Police,
            police_x,
            ys[1],
        ),
        plan.landmark(tiles, LandmarkKind::Cabin, District::Woods, cabin_x, 225),
        plan.landmark(tiles, LandmarkKind::Lake, District::Woods, shore_x, lake_y),
        plan.landmark(
            tiles,
            LandmarkKind::Mountain,
            District::Farm,
            trail_x,
            trail_y,
        ),
    ];
    let meta = ValleyMeta {
        rotation: plan.rotation,
        mirror: plan.mirror,
        pass_y,
        town_min: (xs[0], ys[0]),
        town_max: (xs[5], ys[5]),
        lake_center: (lake_x, lake_y),
        lake_radii: (rx, ry),
    };
    (landmarks, lots, meta)
}

/// Generate the WP 3.8 highway-ribbon fixture. Natural terrain is painted
/// before any road or pad is chosen, so planner scores never see modified
/// elevations or the rectangular legacy town mask.
pub(super) fn generate_ribbon(
    seed: u64,
    tiles: &mut [Tile],
) -> (
    Vec<Landmark>,
    Vec<Lot>,
    ValleyMeta,
    NaturalTerrainField,
    TownPlan,
) {
    let natural = paint_natural(seed, tiles);
    let plan = natural.plan;
    let (lake_x, lake_y, rx, ry, pass_y) = (
        natural.lake_x,
        natural.lake_y,
        natural.rx,
        natural.ry,
        natural.pass_y,
    );

    // Keep the ribbon on the broad valley shelf west of the river. Small
    // seed-keyed shifts change its position while retaining a long dry spine.
    // The bounds are rectangular only as a planner search window; no perimeter
    // streets or rectangular district grid are emitted.
    let field_x = 112 + (noise(seed, 44, 0, 0) % 15) as i32;
    let field_y = 132 + (noise(seed, 45, 0, 0) % 29) as i32;
    let field_meta = ValleyMeta {
        rotation: plan.rotation,
        mirror: plan.mirror,
        pass_y,
        town_min: (field_x, field_y),
        town_max: (field_x + 218, field_y + 150),
        lake_center: (lake_x, lake_y),
        lake_radii: (rx, ry),
    };
    let natural_field = NaturalTerrainField::new(seed, &field_meta, tiles);
    let mut windows = [0, -12, 12, -24, 24, -36, 36]
        .into_iter()
        .map(|shift| (field_x + shift / 3, (field_y + shift).clamp(90, 185), 168))
        .chain([(104, 138, 164)]);
    let (mut town_plan, meta) = windows
        .find_map(|(x0, y0, depth)| {
            let (x1, y1) = (x0 + 218, y0 + depth);
            // Valley transforms are cardinal rotations and reflections.
            let a = plan.point(x0, y0);
            let b = plan.point(x1, y1);
            let bounds = GridRect::new(
                Position::new(a.x.min(b.x), a.y.min(b.y)),
                Position::new(a.x.max(b.x), a.y.max(b.y)),
            );
            let portals = [plan.point(x0 + 5, y0 + 75), plan.point(x0 + 213, y0 + 75)];
            let town = TownPlan::build(seed, bounds, portals, |p| natural_field.sample(p))?;
            Some((
                town,
                ValleyMeta {
                    town_min: (x0, y0),
                    town_max: (x1, y1),
                    ..field_meta
                },
            ))
        })
        .expect("a dry valley shelf fits the ribbon road plan");
    let (town_x0, town_y0) = meta.town_min;
    use super::town_planner::{RoadClass, TownMorphology};
    town_plan.requested_morphology = match noise(seed, 93, 0, 0) % 4 {
        0 => TownMorphology::HighwayRibbon,
        1 => TownMorphology::Crossroads,
        2 => TownMorphology::SplitBank,
        _ => TownMorphology::Lakeshore,
    };
    // The opposite side of the collector creates a second arterial approach.
    // Candidates are checked against the same terrain and raster constraints.
    if town_plan.requested_morphology == TownMorphology::Crossroads {
        let j = town_plan.collector_junction;
        let end = town_plan.local_junction;
        let dx = (j.x - end.x).signum();
        let dy = (j.y - end.y).signum();
        let sample_index = town_plan.junctions[0].parent_sample;
        let world_bounds = GridRect::new(
            Position::new(2, 2),
            Position::new(WORLD_SIZE - 3, WORLD_SIZE - 3),
        );
        for length in [70, 60, 50, 40] {
            let tip = Position::new(j.x + dx * length, j.y + dy * length);
            if town_plan.add_dry_branch(
                RoadClass::Arterial,
                0,
                sample_index,
                tip,
                world_bounds,
                &|p| natural_field.sample(p),
            ) {
                town_plan.morphology = TownMorphology::Crossroads;
                break;
            }
        }
    }

    for (p, cell) in town_plan.raster() {
        if let Some(i) = p.index() {
            let tile = &mut tiles[i];
            tile.district = if town_plan.roads[cell.road_index].class
                == super::town_planner::RoadClass::Local
            {
                District::Residential
            } else {
                District::City
            };
            tile.ground = if tile.water.is_some() {
                Ground::Bridge
            } else if town_plan.roads[cell.road_index].class
                == super::town_planner::RoadClass::Arterial
            {
                Ground::Road
            } else {
                Ground::Street
            };
            tile.elevation = tile.elevation.min(100);
        }
    }

    let mut lots = Vec::new();
    // Preserve the legacy rural destinations and their connecting road/trail
    // approaches around the new town. These remain outside the ribbon plan.
    let cabin_x = 412 + (noise(seed, 21, 0, 0) % 21) as i32;
    let base_x = 90 + (noise(seed, 22, 0, 0) % 3) as i32;
    let base_y = 330 + (noise(seed, 23, 0, 0) % 22) as i32;
    let arterial_y = town_y0 + 75;
    let regional_centerline =
        plan.road_centerline((town_x0 + 5, arterial_y), (base_x + 10, base_y));
    town_plan.paint_only_roads.push(super::town_planner::Road {
        class: RoadClass::Collector,
        turnaround: None,
        bridge: None,
        continuous_centerline: regional_centerline
            .iter()
            .map(|p| [p.x as f32, p.y as f32])
            .collect(),
        centerline: regional_centerline,
    });
    plan.extension_line(
        tiles,
        (town_x0 + 5, arterial_y),
        (base_x + 10, base_y),
        Ground::Road,
    );
    let trail_y = pass_y - 20;
    let spine = 25 + field(seed, 12, 0, trail_y, 57) / 5;
    let mountain_edge = spine * ((trail_y - pass_y).abs() - 5).clamp(0, 32) / 32;
    let trail_x = mountain_edge;
    let mountain = plan.point(trail_x, trail_y);
    plan.extension_line(
        tiles,
        (town_x0 + 5, arterial_y),
        (55, pass_y),
        Ground::Trail,
    );
    plan.extension_line(tiles, (55, pass_y), (trail_x, trail_y), Ground::Trail);
    let mut shore_x = lake_x;
    while tiles[plan.index(shore_x, lake_y)].water == Some(Water::Lake) {
        shore_x += 1;
    }
    shore_x += 5;
    let lake = plan.point(shore_x, lake_y);
    // Pick the nearest latitude where all five rows under the bridge share
    // exactly the same river banks. This prevents a one-tile wet nose from
    // locking a bridge corner to riverbed height.
    let river_interval = |y: i32| {
        let center = plan.river_x(y);
        if tiles[plan.index(center, y)].water != Some(Water::River) {
            return None;
        }
        let (mut west, mut east) = (center, center);
        while west > 0 && tiles[plan.index(west - 1, y)].water == Some(Water::River) {
            west -= 1;
        }
        while east + 1 < WORLD_SIZE && tiles[plan.index(east + 1, y)].water == Some(Water::River) {
            east += 1;
        }
        Some((west, east))
    };
    let mut crossing_options = Vec::new();
    for delta in -40..=40 {
        let y = arterial_y + delta;
        if !(4..WORLD_SIZE - 4).contains(&y) {
            continue;
        }
        let rows: Vec<_> = (y - 4..=y + 4).filter_map(river_interval).collect();
        if rows.len() == 9 && rows.iter().all(|r| *r == rows[0]) {
            crossing_options.push((delta.abs(), y, rows[0]));
        }
    }
    crossing_options.sort_by_key(|&(distance, y, _)| (distance, y));
    let (_, crossing_y, (river_west, river_east)) =
        crossing_options.first().copied().unwrap_or_else(|| {
            let interval = river_interval(arterial_y).expect("river crosses the arterial shelf");
            (0, arterial_y, interval)
        });
    let approach_west = ((arterial_y.min(crossing_y) - 5)..=(arterial_y.max(crossing_y) + 5))
        .filter_map(river_interval)
        .map(|(west, _)| west)
        .min()
        .unwrap_or(river_west)
        - 5;
    let bridge_east = river_east + 5;
    let equal_bank_rows = (crossing_y - 2..=crossing_y + 2)
        .all(|y| river_interval(y) == Some((river_west, river_east)));
    plan.extension_line(
        tiles,
        (town_x0 + 213, arterial_y),
        (approach_west, arterial_y),
        Ground::Road,
    );
    plan.extension_line(
        tiles,
        (approach_west, arterial_y),
        (approach_west, crossing_y),
        Ground::Road,
    );
    plan.extension_line(
        tiles,
        (approach_west, crossing_y),
        (bridge_east, crossing_y),
        Ground::Road,
    );
    plan.extension_line(
        tiles,
        (bridge_east, crossing_y),
        (cabin_x, crossing_y),
        Ground::Trail,
    );
    // Run the woodland lane along the front of the main cabin clearing.
    // Reach the lake and outlying cabins from a trunk east of every clearing.
    let cabin = plan.point(cabin_x, crossing_y);
    plan.cabin(tiles, &mut lots, cabin_x, crossing_y - 27, crossing_y - 3);
    plan.extension_line(
        tiles,
        (cabin_x, crossing_y),
        (480, crossing_y),
        Ground::Trail,
    );
    plan.extension_line(tiles, (480, crossing_y), (480, lake_y), Ground::Trail);
    plan.extension_line(tiles, (480, lake_y), (shore_x, lake_y), Ground::Trail);

    // Candidate geometry and its distant residential parcel commit together.
    let variant_tiles = tiles.to_vec();
    let variant_plan = town_plan.clone();
    let mut distant_parcel_rejected = false;
    // Promote the surveyed river approach into the town graph only when all
    // five bridge rows have identical banks and the remaining pavement is dry.
    if town_plan.requested_morphology == TownMorphology::SplitBank && equal_bank_rows {
        let mut points = Vec::new();
        let vertices = [
            (town_x0 + 213, arterial_y),
            (approach_west, arterial_y),
            (approach_west, crossing_y),
            (bridge_east, crossing_y),
            (bridge_east + 36, crossing_y),
        ];
        let mut bridge_first = 0;
        let mut bridge_last = 0;
        for (segment, pair) in vertices.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            let steps = (b.0 - a.0).abs().max((b.1 - a.1).abs());
            if segment == 2 {
                bridge_first = points.len().saturating_sub(1);
            }
            for i in 0..=steps {
                if segment > 0 && i == 0 {
                    continue;
                }
                let p = if steps == 0 {
                    a
                } else {
                    (a.0 + (b.0 - a.0) * i / steps, a.1 + (b.1 - a.1) * i / steps)
                };
                let point = plan.point(p.0, p.1);
                if points.last() != Some(&point) {
                    points.push(point);
                }
            }
            if segment == 2 {
                bridge_last = points.len().saturating_sub(1);
            }
        }
        let mut candidate = town_plan.clone();
        let parent_sample = candidate.roads[0].continuous_centerline.len() - 1;
        let road_index = candidate.roads.len();
        let added = candidate.add_surveyed_route(
            RoadClass::Collector,
            0,
            parent_sample,
            points,
            Some(super::town_planner::BridgeSpan {
                first_sample: bridge_first,
                last_sample: bridge_last,
            }),
            true,
        );
        let allowed: std::collections::HashSet<_> = (crossing_y - 2..=crossing_y + 2)
            .flat_map(|y| (river_west..=river_east).map(move |x| plan.point(x, y)))
            .collect();
        if added
            && candidate
                .raster()
                .filter(|(_, c)| c.road_index == road_index)
                .all(|(p, _)| {
                    p.index().is_some_and(|i| {
                        tiles[i].water.is_none()
                            || (tiles[i].water == Some(Water::River) && allowed.contains(&p))
                    })
                })
        {
            candidate.morphology = TownMorphology::SplitBank;
            town_plan = candidate;
            for (p, _cell) in town_plan
                .raster()
                .filter(|(_, c)| c.road_index == road_index)
            {
                if let Some(i) = p.index() {
                    tiles[i].ground = if tiles[i].water.is_some() {
                        Ground::Bridge
                    } else {
                        Ground::Street
                    };
                    tiles[i].district = District::Residential;
                }
            }
        }
    }
    if town_plan.requested_morphology == TownMorphology::Lakeshore {
        // Follow the lake's western shore at a dry public setback. The
        // approach and the contour share the normal town raster and grading.
        let mut contour = Vec::new();
        for y in lake_y - 20..=lake_y + 20 {
            if let Some(west) = (lake_x - rx - 12..=lake_x)
                .find(|&x| tiles[plan.index(x, y)].water == Some(Water::Lake))
            {
                if let Some(x) = (west - 15..=west - 5).rev().find(|&x| {
                    natural_field
                        .sample(plan.point(x, y))
                        .is_some_and(|s| (6.0..=8.0).contains(&s.water_distance))
                }) {
                    contour.push((x, y));
                }
            }
        }
        if contour.len() >= 30 {
            let first = contour[0];
            let mut vertices = vec![
                (town_x0 + 213, arterial_y),
                (first.0 - 8, arterial_y),
                (first.0 - 8, first.1),
                first,
            ];
            vertices.extend(contour.into_iter().skip(1));
            let mut points = Vec::new();
            let mut contour_start = 0;
            for (segment, pair) in vertices.windows(2).enumerate() {
                let (a, b) = (pair[0], pair[1]);
                let steps = (b.0 - a.0).abs().max((b.1 - a.1).abs());
                for i in 0..=steps {
                    if segment > 0 && i == 0 {
                        continue;
                    }
                    let p = if steps == 0 {
                        a
                    } else {
                        (a.0 + (b.0 - a.0) * i / steps, a.1 + (b.1 - a.1) * i / steps)
                    };
                    let p = plan.point(p.0, p.1);
                    if points.last() != Some(&p) {
                        points.push(p);
                    }
                }
                if segment == 2 {
                    contour_start = points.len().saturating_sub(1);
                }
            }
            let shore_valid = points[contour_start..].iter().all(|&p| {
                natural_field
                    .sample(p)
                    .is_some_and(|s| (5.0..=9.0).contains(&s.water_distance))
            });
            let mut candidate = town_plan.clone();
            let parent_sample = candidate.roads[0].continuous_centerline.len() - 1;
            let road_index = candidate.roads.len();
            if candidate.add_surveyed_route(
                RoadClass::Collector,
                0,
                parent_sample,
                points,
                None,
                true,
            ) && shore_valid
                && candidate
                    .raster()
                    .filter(|(_, c)| c.road_index == road_index)
                    .all(|(p, _)| {
                        natural_field
                            .sample(p)
                            .is_some_and(|s| s.water_distance > 0.0)
                    })
            {
                candidate.morphology = TownMorphology::Lakeshore;
                town_plan = candidate;
                for (p, _) in town_plan
                    .raster()
                    .filter(|(_, c)| c.road_index == road_index)
                {
                    if let Some(i) = p.index() {
                        tiles[i].ground = Ground::Street;
                        tiles[i].district = District::Residential;
                    }
                }
            }
        }
    }
    // Provide a destination on the far bank or along the lakeshore, not
    // merely a scenic extension of the network. Keep these parcels separate
    // from the guaranteed starter neighborhood.
    if matches!(
        town_plan.morphology,
        TownMorphology::SplitBank | TownMorphology::Lakeshore
    ) {
        let road = &town_plan.roads[3];
        let start = road.bridge.map_or_else(
            || road.centerline.len().saturating_sub(45),
            |b| (b.last_sample + 5).min(road.centerline.len() - 1),
        );
        let neighborhood = &road.centerline[start..];
        if infill_street(
            tiles,
            &mut lots,
            &[],
            neighborhood,
            55,
            9,
            District::Residential,
        )
        .is_none()
        {
            tiles.copy_from_slice(&variant_tiles);
            town_plan = variant_plan;
            distant_parcel_rejected = true;
        }
    }

    // Publish and grade the shared highway continuation, including its river deck.
    // Keep the split-bank branch as a separate road; the highway owns their
    // overlapping pavement and the branch continues beyond the crossing.
    let vertices = [
        (town_x0 + 213, arterial_y),
        (approach_west, arterial_y),
        (approach_west, crossing_y),
        (bridge_east, crossing_y),
    ];
    let mut extension = Vec::new();
    let mut first = 0;
    let mut last = 0;
    for (segment, pair) in vertices.windows(2).enumerate() {
        let (a, b) = (pair[0], pair[1]);
        let steps = (b.0 - a.0).abs().max((b.1 - a.1).abs());
        if segment == 2 {
            first = extension.len().saturating_sub(1);
        }
        if steps == 0 {
            continue;
        }
        for i in 0..=steps {
            let p = plan.point(a.0 + (b.0 - a.0) * i / steps, a.1 + (b.1 - a.1) * i / steps);
            if extension.last() != Some(&p) {
                extension.push(p);
            }
        }
        if segment == 2 {
            last = extension.len().saturating_sub(1);
        }
    }
    let parent_sample = town_plan.roads[0].continuous_centerline.len() - 1;
    let index = town_plan.roads.len();
    if town_plan.add_surveyed_route(
        RoadClass::Collector,
        0,
        parent_sample,
        extension,
        Some(super::town_planner::BridgeSpan {
            first_sample: first,
            last_sample: last,
        }),
        false,
    ) {
        town_plan.mark_highway_extension(index);
        for (p, cell) in town_plan.raster() {
            if cell.road_index == index {
                if let Some(i) = p.index() {
                    tiles[i].ground = if tiles[i].water.is_some() {
                        Ground::Bridge
                    } else {
                        Ground::Road
                    };
                }
            }
        }
    }

    // The western rural road is a narrower collector connected to the
    // highway portal. Publish it too, so markings and junctions follow the
    // same route that was stamped in the geography raster.
    let a = (town_x0 + 5, arterial_y);
    let b = (base_x + 10, base_y);
    let steps = (b.0 - a.0).abs().max((b.1 - a.1).abs());
    let mut western = Vec::new();
    for i in 0..=steps {
        let p = plan.point(a.0 + (b.0 - a.0) * i / steps, a.1 + (b.1 - a.1) * i / steps);
        if western.last() != Some(&p) {
            western.push(p);
        }
    }
    // Preserve the established raster path when its portal orientation fits;
    // the exact paint-only route above covers seeds where this legacy attempt
    // cannot attach to the first arterial endpoint.
    town_plan.add_surveyed_route(RoadClass::Collector, 0, 0, western, None, false);

    let arterial_line = town_plan.roads[0].centerline.clone();
    let local_line = town_plan.roads[2].centerline.clone();
    let arterial = &arterial_line;
    let local = &local_line;
    let normal = if local[0].x == local.last().unwrap().x {
        (1, 0)
    } else {
        (0, 1)
    };
    // The local street supports parallel rows. Try the closest pair first so
    // the three primary house families stay within walking distance of spawn.
    let mut starter_count = 0;
    for along in [18, 49, 80] {
        for side in [1, -1] {
            if starter_count < 5
                && place_roadside_lot(
                    tiles,
                    &mut lots,
                    &[],
                    local[along],
                    (normal.0 * side, normal.1 * side),
                    15,
                    District::Residential,
                )
            {
                starter_count += 1;
            }
        }
    }
    let collector_line = town_plan.roads[1].centerline.clone();
    let collector = &collector_line;
    for _ in starter_count..5 {
        [collector, arterial]
            .into_iter()
            .find_map(|road| {
                infill_street(tiles, &mut lots, &[], road, 50, 15, District::Residential)
            })
            .expect("starter frontage");
    }
    let hospital = infill_street(tiles, &mut lots, &[], arterial, 50, 15, District::Hospital)
        .expect("hospital frontage");
    let police = infill_street(tiles, &mut lots, &[], arterial, 25, 15, District::Police)
        .expect("police frontage");
    // Scout buildable blocks before infill consumes the larger envelopes.
    // Protect the whole public connector alongside each selected block, then
    // let the final frontage pass fill gaps between the materialized parcels.
    let mut candidates = super::frontage::reserve(seed, &town_plan, &natural_field, tiles, &lots);
    use super::frontage::FrontageUse;
    let gas_capable = |slots: &[super::frontage::FrontageSlot]| {
        slots.iter().any(|slot| {
            slot.use_hint == FrontageUse::Commercial
                && slot.bounds.width() >= 28
                && slot.bounds.height() >= 28
        })
    };
    if !gas_capable(&candidates) {
        // Scarce sites can use a short, dry access street. Survey it and
        // its gas frontage together before modifying the real town.
        let bounds = GridRect::new(
            Position::new(2, 2),
            Position::new(WORLD_SIZE - 3, WORLD_SIZE - 3),
        );
        let parent = 2;
        let sample_index = town_plan.roads[parent].continuous_centerline.len() - 1;
        let start = *town_plan.roads[parent].centerline.last().unwrap();
        'survey: for length in [60, 80, 40, 100] {
            for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                let end = Position::new(start.x + dx * length, start.y + dy * length);
                let mut candidate = town_plan.clone();
                if !candidate.add_dry_branch(
                    RoadClass::Collector,
                    parent,
                    sample_index,
                    end,
                    bounds,
                    &|p| natural_field.sample(p),
                ) {
                    continue;
                }
                let road_index = candidate.roads.len() - 1;
                if candidate.roads[road_index]
                    .centerline
                    .iter()
                    .skip(6)
                    .any(|&p| town_plan.road_at(p).is_some())
                {
                    continue;
                }
                if candidate
                    .raster()
                    .filter(|(_, c)| c.road_index == road_index)
                    .any(|(p, _)| {
                        lots.iter()
                            .any(|lot| GridRect::new(lot.min, lot.max).contains(p))
                    })
                {
                    continue;
                }
                let mut trial_tiles = tiles.to_vec();
                for (p, _) in candidate
                    .raster()
                    .filter(|(_, c)| c.road_index == road_index)
                {
                    let tile = &mut trial_tiles[p.index().unwrap()];
                    tile.ground = Ground::Street;
                    tile.district = District::Residential;
                }
                let slots =
                    super::frontage::reserve(seed, &candidate, &natural_field, &trial_tiles, &lots);
                if gas_capable(&slots) {
                    tiles.copy_from_slice(&trial_tiles);
                    town_plan = candidate;
                    candidates = slots;
                    break 'survey;
                }
            }
        }
    }
    for use_hint in [FrontageUse::Commercial, FrontageUse::Residential] {
        town_plan.frontages.extend(
            candidates
                .iter()
                .filter(|s| s.use_hint == use_hint)
                .take(2)
                .cloned(),
        );
    }
    for slot in candidates {
        if town_plan.frontages.len() >= 4 {
            break;
        }
        if !town_plan.frontages.iter().any(|s| s.id == slot.id) {
            town_plan.frontages.push(slot);
        }
    }
    let reserved: Vec<_> = town_plan
        .frontages
        .iter()
        .flat_map(|slot| [slot.bounds, slot.connector_bounds()])
        .collect();
    let mut place_city = |fraction| {
        [13, 11, 9]
            .into_iter()
            .find_map(|radius| {
                [arterial, collector].into_iter().find_map(|road| {
                    infill_street(
                        tiles,
                        &mut lots,
                        &reserved,
                        road,
                        fraction,
                        radius,
                        District::City,
                    )
                })
            })
            .expect("downtown frontage")
    };
    let downtown = place_city(35);
    place_city(55);
    place_city(70);
    // Step down to compact detached homes along the county approach. Keeping
    // this row outside the core leaves the arterial's retail reserves usable.
    let verge = plan.point(1, 0);
    let origin = plan.point(0, 0);
    let normal = (verge.x - origin.x, verge.y - origin.y);
    let west_x = town_x0 + 5;
    let mut houses = 0;
    for y in (arterial_y + 15)..base_y - 12 {
        let x = west_x + (base_x + 10 - west_x) * (y - arterial_y) / (base_y - arterial_y);
        let p = plan.point(x, y);
        for side in [-1, 1] {
            if houses < 3
                && place_roadside_lot(
                    tiles,
                    &mut lots,
                    &reserved,
                    p,
                    (normal.0 * side, normal.1 * side),
                    9,
                    District::Residential,
                )
            {
                houses += 1;
            }
        }
        if houses == 3 {
            break;
        }
    }
    assert_eq!(houses, 3, "residential approach frontages");

    let residential = town_plan.local_junction;
    for (p, district) in [
        (residential, District::Residential),
        (downtown, District::City),
        (hospital, District::Hospital),
        (police, District::Police),
    ] {
        if let Some(i) = p.index() {
            tiles[i].district = district;
        }
    }
    let mut landmarks = vec![
        Landmark {
            kind: LandmarkKind::Residential,
            entrance: residential,
        },
        Landmark {
            kind: LandmarkKind::Downtown,
            entrance: downtown,
        },
        Landmark {
            kind: LandmarkKind::Hospital,
            entrance: hospital,
        },
        Landmark {
            kind: LandmarkKind::Police,
            entrance: police,
        },
        Landmark {
            kind: LandmarkKind::Cabin,
            entrance: cabin,
        },
        Landmark {
            kind: LandmarkKind::Lake,
            entrance: lake,
        },
        Landmark {
            kind: LandmarkKind::Mountain,
            entrance: mountain,
        },
    ];
    let extras = (noise(seed, 32, 0, 0) % 3) as usize;
    for (cx, top, bottom) in [(460, 50, 74), (460, 300, 324)].into_iter().take(extras) {
        let route_y = bottom + 3;
        plan.extension_line(tiles, (480, crossing_y), (480, route_y), Ground::Trail);
        plan.extension_line(tiles, (480, route_y), (cx, route_y), Ground::Trail);
        plan.cabin(tiles, &mut lots, cx, top, bottom);
        landmarks.push(Landmark {
            kind: LandmarkKind::Cabin,
            entrance: plan.point(cx, route_y),
        });
    }
    if town_plan.morphology != town_plan.requested_morphology {
        town_plan.fallback_reason = Some(if distant_parcel_rejected {
            "no usable distant residential parcel"
        } else {
            "no eligible dry route or validated crossing"
        });
    }
    (landmarks, lots, meta, natural_field, town_plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn unavailable_morphology_records_fallback() {
        let mut tiles = vec![Tile::default(); (WORLD_SIZE * WORLD_SIZE) as usize];
        // Seed 43 requests a split-bank crossing that fails the dry/validated
        // route survey, so generation must record the ribbon fallback.
        let (_, _, _, _, town) = generate_ribbon(43, &mut tiles);
        assert_eq!(
            town.requested_morphology,
            super::super::town_planner::TownMorphology::SplitBank
        );
        assert_eq!(
            town.morphology,
            super::super::town_planner::TownMorphology::HighwayRibbon
        );
        assert!(town.fallback_reason.is_some());
    }

    #[test]
    fn shoreline_and_far_bank_have_residential_destinations() {
        for seed in [0, 2, 4, 20] {
            let mut tiles = vec![Tile::default(); (WORLD_SIZE * WORLD_SIZE) as usize];
            let (_, lots, _, natural, town) = generate_ribbon(seed, &mut tiles);
            // The morphology route is added at index 3; the highway extension
            // and western rural link are appended afterward.
            let road = &town.roads[3];
            if town.morphology == super::super::town_planner::TownMorphology::Lakeshore {
                for &p in road.centerline.iter().rev().take(30) {
                    let d = natural.sample(p).unwrap().water_distance;
                    assert!(
                        (5.0..=9.0).contains(&d),
                        "seed {seed}: shore setback {d} at {p:?}"
                    );
                }
            }
            assert!(matches!(
                town.morphology,
                super::super::town_planner::TownMorphology::SplitBank
                    | super::super::town_planner::TownMorphology::Lakeshore
            ));
            let end = *road.centerline.last().unwrap();
            assert!(
                lots.iter()
                    .filter(|lot| lot.district == District::Residential)
                    .any(|lot| lot.front.distance(end) < 40),
                "seed {seed} has no shore destination"
            );
        }
    }

    #[test]
    fn county_roads_frontages_and_natural_landmarks_across_seeds() {
        for seed in 0..16 {
            let mut tiles = vec![Tile::default(); (WORLD_SIZE * WORLD_SIZE) as usize];
            let (landmarks, lots) = generate(seed, &mut tiles);
            let index = |p: Position| (p.y * WORLD_SIZE + p.x) as usize;
            let mut seen = vec![false; tiles.len()];
            let mut queue = VecDeque::from([landmarks[0].entrance]);
            seen[index(landmarks[0].entrance)] = true;
            while let Some(p) = queue.pop_front() {
                for (dx, dy) in [(0, 1), (0, -1), (1, 0), (-1, 0)] {
                    let q = Position::new(p.x + dx, p.y + dy);
                    if (0..WORLD_SIZE).contains(&q.x)
                        && (0..WORLD_SIZE).contains(&q.y)
                        && !seen[index(q)]
                        && tiles[index(q)].ground.is_road()
                    {
                        seen[index(q)] = true;
                        queue.push_back(q);
                    }
                }
            }
            for landmark in &landmarks {
                assert!(
                    tiles[index(landmark.entrance)].ground.is_road()
                        && seen[index(landmark.entrance)],
                    "seed {seed}: {:?}",
                    landmark.kind
                );
            }
            let gap = |a: &Lot, b: &Lot| {
                let dx = (a.min.x - b.max.x - 1).max(b.min.x - a.max.x - 1).max(0);
                let dy = (a.min.y - b.max.y - 1).max(b.min.y - a.max.y - 1).max(0);
                dx + dy
            };
            for civic in [District::Hospital, District::Police] {
                let compound = lots.iter().find(|lot| lot.district == civic).unwrap();
                for neighbor in [District::City, District::Residential] {
                    assert!(
                        lots.iter()
                            .any(|lot| lot.district == neighbor && gap(compound, lot) <= 5),
                        "seed {seed} {civic:?} away from {neighbor:?}"
                    );
                }
            }
            assert!(
                lots.iter()
                    .all(|lot| lot.district != District::MilitaryBase)
            );
            assert!(
                landmarks
                    .iter()
                    .all(|landmark| landmark.kind != LandmarkKind::ArmyBase)
            );
            for (i, lot) in lots.iter().enumerate() {
                for other in &lots[i + 1..] {
                    assert!(
                        lot.max.x < other.min.x
                            || other.max.x < lot.min.x
                            || lot.max.y < other.min.y
                            || other.max.y < lot.min.y,
                        "seed {seed}: overlapping lots"
                    );
                }
                if lot.district == District::Woods {
                    let count = (lot.min.y.saturating_sub(8)..=(lot.max.y + 8).min(WORLD_SIZE - 1))
                        .flat_map(|y| {
                            (lot.min.x.saturating_sub(8)..=(lot.max.x + 8).min(WORLD_SIZE - 1))
                                .map(move |x| Position::new(x, y))
                        })
                        .filter(|p| tiles[index(*p)].ground == Ground::Forest)
                        .count();
                    assert!(count > 30, "seed {seed}: cabin lacks woodland");
                }
                let p = lot.front;
                assert!(
                    p.x == lot.min.x || p.x == lot.max.x || p.y == lot.min.y || p.y == lot.max.y
                );
                assert!(
                    [(0, 1), (0, -1), (1, 0), (-1, 0)].iter().any(|(dx, dy)| {
                        let q = Position::new(p.x + dx, p.y + dy);
                        tiles[index(q)].ground.is_road() && seen[index(q)]
                    }),
                    "seed {seed}: {:?} frontage",
                    lot.district
                );
            }
            for (kind, water) in [(LandmarkKind::Lake, true), (LandmarkKind::Mountain, false)] {
                let p = landmarks.iter().find(|l| l.kind == kind).unwrap().entrance;
                assert!(
                    (-5..=5).any(|dy| (-5..=5).any(|dx| {
                        let t = tiles[index(Position::new(p.x + dx, p.y + dy))];
                        if water {
                            t.water == Some(Water::Lake)
                        } else {
                            t.ground == Ground::Mountain
                        }
                    })),
                    "seed {seed}: {kind:?} trailhead"
                );
            }
            assert!(
                tiles
                    .iter()
                    .any(|t| t.ground == Ground::Bridge && t.water == Some(Water::River)),
                "seed {seed}: river bridge"
            );
            assert!(
                tiles.iter().all(|t| !t.ground.is_road()
                    || t.water.is_none()
                    || t.ground == Ground::Bridge)
            );
        }
    }
}
