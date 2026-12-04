//! Seeded geography outside the starter county.
use super::*;
use std::collections::HashMap;
use std::sync::Mutex;

mod towns;
pub(crate) use towns::ExpansionTown;
pub(super) use towns::{TownCache, town_for_chunk};

// Cover the 19×19 simulation window with room for the renderer's halo and
// recently visited edge chunks. At 512 chunks the sample arrays use 1.75 MiB.
const SAMPLE_CHUNK_LIMIT: usize = 512;
const SAMPLES_PER_CHUNK: usize = (CHUNK_SIZE * CHUNK_SIZE) as usize;

/// Shared by clones of a seeded county. Samples are generated lazily so a
/// raycast or atlas request does not have to populate an entire chunk.
/// Town generation uses raw terrain and never takes this lock.
#[derive(Debug, Default)]
pub(super) struct SampleCache(Mutex<SampleCacheInner>);

#[derive(Debug, Default)]
struct SampleCacheInner {
    clock: u64,
    chunks: HashMap<(i32, i32), Box<ChunkSamples>>,
}

#[derive(Debug)]
struct ChunkSamples {
    last_used: u64,
    tiles: [Option<Tile>; SAMPLES_PER_CHUNK],
    heights: [Option<f32>; SAMPLES_PER_CHUNK],
}

impl SampleCacheInner {
    fn height(&mut self, seed: u64, county: &County, p: Position) -> f32 {
        let (chunk, index) = self.chunk(p);
        *chunk.heights[index].get_or_insert_with(|| generate_height(seed, county, p.x, p.y))
    }

    fn chunk(&mut self, p: Position) -> (&mut ChunkSamples, usize) {
        let cx = p.x.div_euclid(CHUNK_SIZE);
        let cy = p.y.div_euclid(CHUNK_SIZE);
        let lx = p.x.rem_euclid(CHUNK_SIZE);
        let ly = p.y.rem_euclid(CHUNK_SIZE);
        let index = (ly * CHUNK_SIZE + lx) as usize;

        self.clock += 1;
        if self.chunks.len() == SAMPLE_CHUNK_LIMIT && !self.chunks.contains_key(&(cx, cy)) {
            let oldest = self
                .chunks
                .iter()
                .min_by_key(|(_, chunk)| chunk.last_used)
                .map(|(&key, _)| key)
                .expect("a full sample cache has an oldest chunk");
            self.chunks.remove(&oldest);
        }
        let chunk = self.chunks.entry((cx, cy)).or_insert_with(|| {
            Box::new(ChunkSamples {
                last_used: 0,
                tiles: [None; SAMPLES_PER_CHUNK],
                heights: [None; SAMPLES_PER_CHUNK],
            })
        });
        chunk.last_used = self.clock;
        (chunk, index)
    }
}

fn value(seed: u64, x: i32, y: i32, scale: i32, domain: u64) -> f32 {
    let ix = x.div_euclid(scale);
    let iy = y.div_euclid(scale);
    let fx = x.rem_euclid(scale) as f32 / scale as f32;
    let fy = y.rem_euclid(scale) as f32 / scale as f32;
    let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
    let (fx, fy) = (smooth(fx), smooth(fy));
    let v = |a, b| (noise(seed, domain, a, b) >> 40) as f32 / (1u32 << 24) as f32;
    let a = v(ix, iy) * (1.0 - fx) + v(ix + 1, iy) * fx;
    let b = v(ix, iy + 1) * (1.0 - fx) + v(ix + 1, iy + 1) * fx;
    a * (1.0 - fy) + b * fy
}

fn road_offsets(seed: u64) -> (i32, i32) {
    (
        (noise(seed, 0x524f4144, 0, 0) % 128) as i32,
        (noise(seed, 0x524f4144, 1, 0) % 128) as i32,
    )
}

fn road(seed: u64, x: i32, y: i32) -> bool {
    // The same corridors continue through every regional boundary.
    let (ox, oy) = road_offsets(seed);
    let highway = (x.rem_euclid(128) - ox).rem_euclid(128) <= 2
        || (y.rem_euclid(128) - oy).rem_euclid(128) <= 2;
    highway
        || (value(seed, x, y, 256, 0x45585032) > 0.67
            && ((x.rem_euclid(64) - ox).rem_euclid(64) <= 1
                || (y.rem_euclid(64) - oy).rem_euclid(64) <= 1))
}
fn river(y: i32) -> bool {
    (80..=85).contains(&y.rem_euclid(256))
}

fn encounter(seed: u64, cx: i32, cy: i32) -> bool {
    let x = cx.saturating_mul(CHUNK_SIZE).saturating_add(8);
    let y = cy.saturating_mul(CHUNK_SIZE).saturating_add(8);
    let city = value(seed, x, y, 256, 0x45585032) > 0.67;
    noise(seed, 0x53495445, cx, cy) % if city { 2 } else { 5 } == 0
}

fn lake_distance(seed: u64, x: i32, y: i32) -> f32 {
    let sx = x.div_euclid(512);
    let sy = y.div_euclid(512);
    let h = noise(seed, 0x4c414b45, sx, sy);
    if h % 3 != 0 {
        return 1000.0;
    }
    let dx = x.rem_euclid(512) - (128 + ((h >> 8) % 256) as i32);
    let dy = y.rem_euclid(512) - (128 + ((h >> 16) % 256) as i32);
    ((dx * dx + dy * dy) as f32).sqrt() - (25 + ((h >> 24) % 20) as i32) as f32
}

fn site_eligible(seed: u64, county: &County, cx: i32, cy: i32) -> bool {
    if !encounter(seed, cx, cy) || town_for_chunk(seed, county, cx, cy).is_some() {
        return false;
    }
    let Some(x) = cx.checked_mul(CHUNK_SIZE) else {
        return false;
    };
    let Some(y) = cy.checked_mul(CHUNK_SIZE) else {
        return false;
    };
    // Starter-edge roads continue as short spurs; keep shelter footprints clear of them.
    if ((-8..0).contains(&cx) || (32..40).contains(&cx)) && (0..32).contains(&cy) {
        let ex = if cx < 0 { 0 } else { WORLD_SIZE - 1 };
        if (5..=12).any(|dy| {
            let p = Position::new(ex, y + dy);
            county.tiles[p.index().unwrap()].ground.is_road()
        }) {
            return false;
        }
    }
    if ((-8..0).contains(&cy) || (32..40).contains(&cy)) && (0..32).contains(&cx) {
        let ey = if cy < 0 { 0 } else { WORLD_SIZE - 1 };
        if (5..=11).any(|dx| {
            let p = Position::new(x + dx, ey);
            county.tiles[p.index().unwrap()].ground.is_road()
        }) {
            return false;
        }
    }
    // Corridors are axis aligned, so testing one row and column is enough.
    (5..=11).all(|dx| !road(seed, x + dx, y + 8))
        && (5..=12).all(|dy| !road(seed, x + 8, y + dy) && !river(y + dy))
        && lake_distance(seed, x + 8, y + 8) > 12.0
}

// The starter-edge relief blend can keep river/lake beds above the water
// plane near the valley rim. Tiles there must read like the terrain the
// player sees, so only stamp water where the raw bed is actually submerged.
fn raw_submerged(seed: u64, county: &County, p: Position) -> bool {
    const BED_MARGIN: f32 = 0.05;
    [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().all(|(dx, dy)| {
        raw_height(seed, county, p.x + dx, p.y + dy) < WATER_SURFACE_Z - BED_MARGIN
    })
}

fn base_tile(seed: u64, county: &County, p: Position) -> Tile {
    let climate = value(seed, p.x, p.y, 192, 0x45585031);
    let urban = value(seed, p.x, p.y, 256, 0x45585032);
    let district = if urban > 0.67 {
        District::City
    } else if climate > 0.48 {
        District::Woods
    } else {
        District::Farm
    };
    let edge_road = if (0..WORLD_SIZE).contains(&p.y)
        && ((-128..0).contains(&p.x) || (WORLD_SIZE..WORLD_SIZE + 128).contains(&p.x))
    {
        let q = Position::new(if p.x < 0 { 0 } else { WORLD_SIZE - 1 }, p.y);
        county
            .parcels
            .tile_at(q, q.index().unwrap(), seed, &county.tiles)
            .ground
            .is_road()
    } else if (0..WORLD_SIZE).contains(&p.x)
        && ((-128..0).contains(&p.y) || (WORLD_SIZE..WORLD_SIZE + 128).contains(&p.y))
    {
        let q = Position::new(p.x, if p.y < 0 { 0 } else { WORLD_SIZE - 1 });
        county
            .parcels
            .tile_at(q, q.index().unwrap(), seed, &county.tiles)
            .ground
            .is_road()
    } else {
        false
    };
    let road = road(seed, p.x, p.y) || edge_road;
    let lake = lake_distance(seed, p.x, p.y) <= 0.0;
    let candidate = river(p.y) || lake;
    // Non-road water candidates stay walkable dry ground until the bed
    // actually dips below the plane, but a road keeps its bridge (and the
    // underlying water flag) continuously across the corridor.
    let water = candidate && raw_submerged(seed, county, p);
    let ground = if road && candidate {
        Ground::Bridge
    } else if road {
        Ground::Road
    } else if water {
        if lake { Ground::Lake } else { Ground::River }
    } else if climate > 0.72 {
        Ground::Mountain
    } else if district == District::City {
        Ground::Pavement
    } else if district == District::Woods {
        Ground::Forest
    } else {
        Ground::Grass
    };
    let feature = if ground == Ground::Forest && noise(seed, 0x54524545, p.x, p.y) % 13 == 0 {
        Feature::Tree
    } else {
        Feature::Empty
    };
    Tile {
        ground,
        district,
        water: if ground == Ground::Bridge || water {
            Some(if lake { Water::Lake } else { Water::River })
        } else {
            None
        },
        feature,
        ..Tile::default()
    }
}

pub(super) fn tile(seed: u64, county: &County, p: Position) -> Tile {
    let mut cache = county.expansion_samples.0.lock().unwrap();
    let (chunk, index) = cache.chunk(p);
    *chunk.tiles[index].get_or_insert_with(|| generate_tile(seed, county, p))
}

fn generate_tile(seed: u64, county: &County, p: Position) -> Tile {
    if let Some(tile) = towns::tile(seed, county, p) {
        return tile;
    }
    let mut tile = base_tile(seed, county, p);
    let cx = p.x.div_euclid(CHUNK_SIZE);
    let cy = p.y.div_euclid(CHUNK_SIZE);
    let lx = p.x.rem_euclid(CHUNK_SIZE);
    let ly = p.y.rem_euclid(CHUNK_SIZE);
    let footprint = (5..=11).contains(&lx) && (5..=11).contains(&ly);
    let apron = lx == 8 && ly == 12;
    if !(footprint || apron)
        || tile.ground.is_road()
        || tile.water.is_some()
        || !site_eligible(seed, county, cx, cy)
    {
        return tile;
    }
    let city = tile.district == District::City;
    tile.ground = if city {
        Ground::Pavement
    } else {
        Ground::Gravel
    };
    tile.feature = if apron {
        Feature::Empty
    } else if lx == 8 && ly == 11 {
        Feature::Door
    } else if ly == 5 && (lx == 7 || lx == 9) {
        Feature::Window
    } else if lx == 5 || lx == 11 || ly == 5 || ly == 11 {
        Feature::Wall(if city {
            crate::action::Material::BrickMasonry
        } else {
            crate::action::Material::WoodSiding
        })
    } else {
        Feature::Floor
    };
    tile.cache = lx == 8 && ly == 8;
    tile
}

fn raw_height(seed: u64, county: &County, x: i32, y: i32) -> f32 {
    let cx = x.clamp(0, WORLD_SIZE);
    let cy = y.clamp(0, WORLD_SIZE);
    let dx = (i64::from(x) - i64::from(cx)).abs();
    let dy = (i64::from(y) - i64::from(cy)).abs();
    let distance = dx.max(dy) as f32;
    if distance == 0.0 {
        return county.terrain.grid_height(cx, cy).unwrap();
    }
    let climate = value(seed, x, y, 192, 0x45585031);
    let natural = 1.5
        + 8.0 * value(seed, x, y, 256, 0x48454947)
        + 2.0 * value(seed, x, y, 64, 0x48454948)
        + (climate - 0.60).max(0.0) * 70.0;
    // Gradually lower the bed around the river, including its bridge approaches.
    let river_distance =
        ((y.rem_euclid(256) - 83).abs()).min(256 - (y.rem_euclid(256) - 83).abs()) as f32;
    let river_blend = ((river_distance - 3.0) / 20.0)
        .clamp(0.0, 1.0)
        .min((lake_distance(seed, x, y) / 20.0).clamp(0.0, 1.0));
    let mut natural = -1.0 * (1.0 - river_blend) + natural * river_blend;
    let water_distance = (river_distance - 3.0).min(lake_distance(seed, x, y));
    // Lake shore vertices are shared by water and dry tiles. Keeping this
    // narrow rim at deck height gives bridges continuous road approaches.
    if lake_distance(seed, x, y).abs() <= 1.5 {
        natural = 0.5;
    }
    // Bridge end vertices meet the road surface, while the interior remains a bed.
    if road(seed, x, y) && (y.rem_euclid(256) == 80 || y.rem_euclid(256) == 86) {
        natural = 0.5;
    }
    if road(seed, x, y) && water_distance > 0.0 {
        let approach = ((water_distance - 1.0) / 20.0).clamp(0.0, 1.0);
        natural = 0.5 * (1.0 - approach) + natural * approach;
    }
    let edge = county.terrain.grid_height(cx, cy).unwrap();
    let blend = (distance / 64.0).clamp(0.0, 1.0);
    edge * (1.0 - blend) + natural * blend
}

pub(super) fn height(seed: u64, county: &County, x: i32, y: i32) -> f32 {
    let mut cache = county.expansion_samples.0.lock().unwrap();
    cache.height(seed, county, Position::new(x, y))
}

pub(super) fn normal(seed: u64, county: &County, x: i32, y: i32) -> Vec3 {
    let mut cache = county.expansion_samples.0.lock().unwrap();
    let mut height = |x, y| cache.height(seed, county, Position::new(x, y));
    let dx = height((x + 1).min(WORLD_LIMIT), y) - height((x - 1).max(-WORLD_LIMIT), y);
    let dy = height(x, (y + 1).min(WORLD_LIMIT)) - height(x, (y - 1).max(-WORLD_LIMIT));
    Vec3::new(-dx * 0.5, -dy * 0.5, 1.0).normalized()
}

pub(super) fn terrain_quad(seed: u64, county: &County, p: Position) -> [f32; 4] {
    let mut cache = county.expansion_samples.0.lock().unwrap();
    [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| {
        let x = p.x + dx;
        let y = p.y + dy;
        // Starter and expansion tiles can share corner vertices on the border.
        county
            .terrain
            .grid_height(x, y)
            .unwrap_or_else(|| cache.height(seed, county, Position::new(x, y)))
    })
}

fn generate_height(seed: u64, county: &County, x: i32, y: i32) -> f32 {
    let raw = raw_height(seed, county, x, y);
    if let Some(height) = towns::height(seed, county, Position::new(x, y), raw) {
        return height;
    }
    let cx = x.div_euclid(CHUNK_SIZE);
    let cy = y.div_euclid(CHUNK_SIZE);
    let lx = x.rem_euclid(CHUNK_SIZE);
    let ly = y.rem_euclid(CHUNK_SIZE);
    if lx <= 1 || ly <= 1 || !site_eligible(seed, county, cx, cy) {
        return raw;
    }
    let distance = (5 - lx).max(lx - 12).max(5 - ly).max(ly - 12).max(0);
    let blend = (1.0 - distance as f32 / 4.0).clamp(0.0, 1.0);
    if blend == 0.0 {
        return raw;
    }
    let anchor = raw_height(seed, county, cx * CHUNK_SIZE + 8, cy * CHUNK_SIZE + 8);
    raw * (1.0 - blend) + anchor * blend
}

pub(super) fn kind(seed: u64, county: &County, cx: i32, cy: i32) -> Option<ExpansionEncounterKind> {
    if let Some(town) = town_for_chunk(seed, county, cx, cy) {
        let sites = town.chunk_sites(cx, cy);
        return (!sites.buildings.is_empty() || !sites.structures.is_empty())
            .then_some(ExpansionEncounterKind::CityBlock);
    }
    if !site_eligible(seed, county, cx, cy) {
        return None;
    }
    let x = cx.checked_mul(CHUNK_SIZE)?.checked_add(8)?;
    let y = cy.checked_mul(CHUNK_SIZE)?.checked_add(8)?;
    let center = tile(seed, county, Position::new(x, y));
    if !center.cache {
        return None;
    }
    let climate = value(seed, x, y, 192, 0x45585031);
    Some(if center.district == District::City {
        ExpansionEncounterKind::CityBlock
    } else if climate > 0.72 {
        ExpansionEncounterKind::MountainCache
    } else if center.district == District::Woods {
        ExpansionEncounterKind::ForestCamp
    } else {
        ExpansionEncounterKind::RuralCamp
    })
}

pub(super) fn sites(seed: u64, county: &County, cx: i32, cy: i32) -> Sites {
    if let Some(town) = town_for_chunk(seed, county, cx, cy) {
        let sites = town.chunk_sites(cx, cy);
        return Sites {
            buildings: sites.buildings.into_iter().cloned().collect(),
            loot: sites.loot.into_iter().copied().collect(),
            infected: sites.infected.into_iter().copied().collect(),
        };
    }
    if !site_eligible(seed, county, cx, cy) {
        return Sites::default();
    }
    let Some(x) = cx.checked_mul(CHUNK_SIZE) else {
        return Sites::default();
    };
    let Some(y) = cy.checked_mul(CHUNK_SIZE) else {
        return Sites::default();
    };
    let p = |dx, dy| Position::new(x + dx, y + dy);
    let center = p(8, 8);
    let tile = tile(seed, county, center);
    if !tile.cache {
        return Sites::default();
    }
    let loot = match tile.district {
        District::City => LootKind::Ammo,
        District::Woods => LootKind::Tools,
        _ => LootKind::Household,
    };
    let mut out = Sites::default();
    out.buildings.push(super::sites::expansion_building(
        p(5, 5),
        tile.district,
        height(seed, county, x + 8, y + 8),
    ));
    out.loot.push(LootSite {
        position: center,
        floor: 0,
        kind: loot,
    });
    let variants = if tile.district == District::City {
        [
            crate::action::MonsterKind::Shooter,
            crate::action::MonsterKind::Brisk,
            crate::action::MonsterKind::Shambler,
        ]
    } else {
        [
            crate::action::MonsterKind::Shambler,
            crate::action::MonsterKind::Brisk,
            crate::action::MonsterKind::Bloater,
        ]
    };
    for ((dx, dy), kind) in [(6, 9), (10, 9), (8, 12)].into_iter().zip(variants) {
        let pos = p(dx, dy);
        if tile_at_walkable(seed, county, pos) {
            out.infected.push(InfectedSite {
                position: pos,
                floor: 0,
                kind,
            });
        }
    }
    out
}
fn tile_at_walkable(seed: u64, county: &County, p: Position) -> bool {
    tile(seed, county, p).walkable()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_samples_survive_signed_seams_and_eviction() {
        let world = World::new(42);
        let clone = world.clone();
        let county = world.county.as_ref().unwrap();
        let sample = Position::new(-1, WORLD_SIZE);
        let expected_tile = generate_tile(world.seed, county, sample);
        let expected_height = generate_height(world.seed, county, sample.x, sample.y);
        let expected_normal = Vec3::new(
            -0.5 * (generate_height(world.seed, county, sample.x + 1, sample.y)
                - generate_height(world.seed, county, sample.x - 1, sample.y)),
            -0.5 * (generate_height(world.seed, county, sample.x, sample.y + 1)
                - generate_height(world.seed, county, sample.x, sample.y - 1)),
            1.0,
        )
        .normalized();

        assert_eq!(world.tile_at(sample), Some(expected_tile));
        assert_eq!(world.grid_height(sample.x, sample.y), Some(expected_height));
        assert_eq!(clone.grid_normal(sample.x, sample.y), Some(expected_normal));
        let expected_quad = [(0, 0), (1, 0), (0, 1), (1, 1)]
            .map(|(dx, dy)| world.grid_height(sample.x + dx, sample.y + dy).unwrap());
        assert_eq!(clone.terrain_quad(sample), Some(expected_quad));
        for cx in 40..40 + SAMPLE_CHUNK_LIMIT as i32 {
            assert!(clone.grid_height(cx * CHUNK_SIZE, -CHUNK_SIZE).is_some());
        }
        {
            let cache = county.expansion_samples.0.lock().unwrap();
            assert_eq!(cache.chunks.len(), SAMPLE_CHUNK_LIMIT);
            assert!(!cache.chunks.contains_key(&(-1, CHUNKS_PER_SIDE)));
        }
        assert_eq!(clone.tile_at(sample), Some(expected_tile));
        assert_eq!(clone.grid_height(sample.x, sample.y), Some(expected_height));
        assert_eq!(clone.grid_normal(sample.x, sample.y), Some(expected_normal));
        assert_eq!(clone.terrain_quad(sample), Some(expected_quad));
    }
}
