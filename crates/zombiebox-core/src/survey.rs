//! Shared field atlas payload used by the local web host and offline Android adapter.
use crate::action::fort::plan_county_fort;
use crate::action::groups::{REGION_SIDE_CHUNKS, RegionKey};
use crate::world::scavengers::describe_region;
use crate::{
    CHUNK_SIZE, District, GENERATOR_VERSION, Ground, LandmarkKind, Position, WORLD_SIZE, World,
};
use std::fmt::Write;

/// Maximum raster side returned by a bounded atlas request. Pages keep memory
/// bounded while allowing signed-world inspection around a live run.
pub const SURVEY_PAGE_MAX: i32 = 128;

fn district_key(district: District) -> (char, &'static str) {
    match district {
        District::Residential => ('R', "Residential"),
        District::City => ('C', "Downtown"),
        District::Hospital => ('H', "Hospital"),
        District::Police => ('P', "Police"),
        District::MilitaryBase => ('A', "Army base"),
        District::Woods => ('W', "Woods"),
        District::Farm => ('F', "Countryside"),
    }
}

fn ground_key(ground: Ground) -> char {
    match ground {
        Ground::Grass => 'g',
        Ground::Field => 'f',
        Ground::Forest => 't',
        Ground::Mountain => 'm',
        Ground::River => 'r',
        Ground::Lake => 'l',
        Ground::Road => 'A',
        Ground::Street => 's',
        Ground::Trail => 'd',
        Ground::Bridge => 'b',
        Ground::Gravel => 'v',
        Ground::Pavement => 'p',
    }
}

fn landmark_name(kind: LandmarkKind) -> &'static str {
    match kind {
        LandmarkKind::Residential => "Residential",
        LandmarkKind::Downtown => "Downtown",
        LandmarkKind::Hospital => "Hospital",
        LandmarkKind::Police => "Police station",
        LandmarkKind::ArmyBase => "Army base",
        LandmarkKind::Cabin => "Woodland cabin",
        LandmarkKind::Lake => "Lakeshore",
        LandmarkKind::Mountain => "Mountain pass",
    }
}

fn expansion_encounter_name(kind: crate::ExpansionEncounterKind) -> &'static str {
    match kind {
        crate::ExpansionEncounterKind::ForestCamp => "Forest camp",
        crate::ExpansionEncounterKind::MountainCache => "Mountain cache",
        crate::ExpansionEncounterKind::CityBlock => "City block",
        crate::ExpansionEncounterKind::RuralCamp => "Rural camp",
    }
}

fn write_fort_landmarks(
    json: &mut String,
    world: &World,
    min: Position,
    max: Position,
    mut landmark_count: usize,
) -> std::fmt::Result {
    let side = CHUNK_SIZE * REGION_SIDE_CHUNKS;
    for y in min.y.div_euclid(side)..=max.y.div_euclid(side) {
        for x in min.x.div_euclid(side)..=max.x.div_euclid(side) {
            let region = RegionKey { x, y };
            let Some(site) = plan_county_fort(world, region, || {
                let plan = describe_region(world, region);
                plan.home.map(|home| home.shelter_slots[0])
            }) else {
                continue;
            };
            let entry = site.atlas_entry();
            if !(min.x..=max.x).contains(&entry.x) || !(min.y..=max.y).contains(&entry.y) {
                continue;
            }
            if landmark_count > 0 {
                json.push(',');
            }
            landmark_count += 1;
            write!(
                json,
                r#"{{"name":"Scavenger fort","x":{},"y":{}}}"#,
                entry.x, entry.y
            )?;
        }
    }
    Ok(())
}

/// Generate an ASCII JSON survey for a full unsigned 64-bit seed. Maps use
/// one character per tile, in row-major order, to keep phone memory use small.
pub fn county_survey_json(seed: u64) -> String {
    let world = World::new(seed);
    let sites = world.sites().expect("generated county");
    let size = (WORLD_SIZE * WORLD_SIZE) as usize;
    let mut ground = String::with_capacity(size);
    let mut district = String::with_capacity(size);
    let mut elevation = String::with_capacity(size);
    let mut features = String::with_capacity(size);
    for y in 0..WORLD_SIZE {
        for x in 0..WORLD_SIZE {
            let t = world.tile_at(Position::new(x, y)).expect("in bounds");
            ground.push(ground_key(t.ground));
            district.push(district_key(t.district).0);
            let altitude = char::from(33 + t.elevation / 4);
            if matches!(altitude, '"' | '\\') {
                elevation.push('\\');
            }
            elevation.push(altitude);
            features.push(t.feature.symbol());
        }
    }

    let spawn = world.wake_position();
    let mut json = format!(
        r#"{{"seed":"{seed}","version":{GENERATOR_VERSION},"size":{WORLD_SIZE},"spawn":[{},{}],"ground":"{ground}","district":"{district}","elevation":"{elevation}","features":"{features}","landmarks":["#,
        spawn.x, spawn.y
    );
    for (i, l) in world.landmarks().iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        write!(
            json,
            r#"{{"name":"{}","x":{},"y":{}}}"#,
            landmark_name(l.kind),
            l.entrance.x,
            l.entrance.y
        )
        .unwrap();
    }
    write_fort_landmarks(
        &mut json,
        &world,
        Position::new(0, 0),
        Position::new(WORLD_SIZE - 1, WORLD_SIZE - 1),
        world.landmarks().len(),
    )
    .unwrap();
    json.push_str(r#"],"buildings":["#);
    for (i, b) in sites.buildings.iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        write!(json, r#"{{"name":"{}","district":"{}","x":{},"y":{},"w":{},"h":{},"floors":{},"entry":[{},{}],"material":"{:?}","upper":["#,
            b.kind.name(),district_key(b.district).1,b.min.x,b.min.y,b.max.x-b.min.x+1,b.max.y-b.min.y+1,b.floors,b.entry.x,b.entry.y,b.material).unwrap();
        for floor in 1..b.floors {
            if floor > 1 {
                json.push(',');
            }
            json.push('"');
            for y in b.min.y..=b.max.y {
                for x in b.min.x..=b.max.x {
                    json.push(
                        b.feature_at(Position::new(x, y), floor)
                            .map_or('.', |f| f.symbol()),
                    );
                }
            }
            json.push('"');
        }
        json.push_str(r#"],"rooms":["#);
        for (i, room) in b.layout.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            write!(
                json,
                r#"{{"name":"{:?}","x":{},"y":{},"w":{},"h":{},"floor":{}}}"#,
                room.kind,
                room.min.x,
                room.min.y,
                room.max.x - room.min.x + 1,
                room.max.y - room.min.y + 1,
                room.floor
            )
            .unwrap();
        }
        json.push_str("]}");
    }
    json.push_str(r#"],"loot":["#);
    for (i, s) in sites.loot.iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        write!(
            json,
            r#"{{"name":"{}","x":{},"y":{},"floor":{}}}"#,
            s.kind.name(),
            s.position.x,
            s.position.y,
            s.floor
        )
        .unwrap();
    }
    json.push_str(r#"],"infected":["#);
    for (i, s) in sites.infected.iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        write!(
            json,
            r#"{{"name":"{:?}","x":{},"y":{},"floor":{}}}"#,
            s.kind, s.position.x, s.position.y, s.floor
        )
        .unwrap();
    }
    json.push_str("]}");
    json
}

/// Generate a bounded atlas page at an absolute signed tile origin. The
/// legacy full-county payload remains the default; callers opt into pages by
/// supplying an origin and side lengths. Site records retain absolute world
/// coordinates so selecting a page destination can deploy directly.
pub fn county_survey_page_json(
    seed: u64,
    origin_x: i32,
    origin_y: i32,
    width: i32,
    height: i32,
) -> Option<String> {
    let width = width.clamp(1, SURVEY_PAGE_MAX);
    let height = height.clamp(1, SURVEY_PAGE_MAX);
    if width != height {
        return None;
    }
    let end_x = origin_x.checked_add(width - 1)?;
    let end_y = origin_y.checked_add(height - 1)?;
    let world = World::new(seed);
    if !world.contains_tile(Position::new(origin_x, origin_y))
        || !world.contains_tile(Position::new(end_x, end_y))
    {
        return None;
    }

    let len = (width * height) as usize;
    let mut ground = String::with_capacity(len);
    let mut district = String::with_capacity(len);
    let mut elevation = String::with_capacity(len);
    let mut features = String::with_capacity(len);
    for y in origin_y..=end_y {
        for x in origin_x..=end_x {
            let tile = world.tile_at(Position::new(x, y))?;
            ground.push(ground_key(tile.ground));
            district.push(district_key(tile.district).0);
            let altitude_value = world
                .elevation_at(crate::Vec2::new(x as f32, y as f32))
                .unwrap_or(tile.elevation as f32)
                .round() as i32;
            let altitude = char::from(33 + (altitude_value / 4).clamp(0, 222) as u8);
            if matches!(altitude, '"' | '\\') {
                elevation.push('\\');
            }
            elevation.push(altitude);
            features.push(tile.feature.symbol());
        }
    }

    let mut json = format!(
        r#"{{"seed":"{seed}","version":{GENERATOR_VERSION},"size":{width},"width":{width},"height":{height},"origin":[{origin_x},{origin_y}],"page":true,"spawn":[{},{}],"ground":"{ground}","district":"{district}","elevation":"{elevation}","features":"{features}","landmarks":["#,
        world.wake_position().x,
        world.wake_position().y
    );
    let in_page =
        |p: Position| (origin_x..=end_x).contains(&p.x) && (origin_y..=end_y).contains(&p.y);
    let mut landmark_count = 0;
    for l in world.landmarks().iter().filter(|l| in_page(l.entrance)) {
        if landmark_count > 0 {
            json.push(',');
        }
        landmark_count += 1;
        write!(
            json,
            r#"{{"name":"{}","x":{},"y":{}}}"#,
            landmark_name(l.kind),
            l.entrance.x,
            l.entrance.y
        )
        .ok()?;
    }

    // Expansion encounters are chunk-owned and generated on demand. Expose a
    // compact landmark label for each generated building in this page; the
    // action runtime remains authoritative for the full encounter contents.
    let min_cx = origin_x.div_euclid(crate::CHUNK_SIZE);
    let max_cx = end_x.div_euclid(crate::CHUNK_SIZE);
    let min_cy = origin_y.div_euclid(crate::CHUNK_SIZE);
    let max_cy = end_y.div_euclid(crate::CHUNK_SIZE);
    let mut expansion_pages = Vec::new();
    for cy in min_cy..=max_cy {
        for cx in min_cx..=max_cx {
            if let Some(kind) = world.expansion_encounter(cx, cy) {
                expansion_pages.push((world.expansion_sites(cx, cy), kind));
            }
        }
    }
    for cy in min_cy..=max_cy {
        for cx in min_cx..=max_cx {
            let Some((sites, kind)) = expansion_pages.iter().find(|(sites, _)| {
                sites.buildings.iter().any(|b| {
                    b.entry.x.div_euclid(crate::CHUNK_SIZE) == cx
                        && b.entry.y.div_euclid(crate::CHUNK_SIZE) == cy
                })
            }) else {
                continue;
            };
            for b in &sites.buildings {
                if !in_page(b.entry) {
                    continue;
                }
                if landmark_count > 0 {
                    json.push(',');
                }
                landmark_count += 1;
                write!(
                    json,
                    r#"{{"name":"{}","x":{},"y":{}}}"#,
                    expansion_encounter_name(*kind),
                    b.entry.x,
                    b.entry.y
                )
                .ok()?;
            }
        }
    }
    write_fort_landmarks(
        &mut json,
        &world,
        Position::new(origin_x, origin_y),
        Position::new(end_x, end_y),
        landmark_count,
    )
    .ok()?;
    json.push_str(r#"],"buildings":["#);
    let mut building_count = 0;
    if let Some(sites) = world.sites() {
        for b in sites.buildings.iter().filter(|b| {
            b.max.x >= origin_x && b.min.x <= end_x && b.max.y >= origin_y && b.min.y <= end_y
        }) {
            if building_count > 0 {
                json.push(',');
            }
            building_count += 1;
            write_page_building(&mut json, b).ok()?;
        }
    }
    for (sites, _) in &expansion_pages {
        for b in &sites.buildings {
            if b.max.x < origin_x || b.min.x > end_x || b.max.y < origin_y || b.min.y > end_y {
                continue;
            }
            if building_count > 0 {
                json.push(',');
            }
            building_count += 1;
            write_page_building(&mut json, b).ok()?;
        }
    }
    json.push_str(r#"],"loot":["#);
    let mut loot_count = 0;
    if let Some(sites) = world.sites() {
        for s in sites.loot.iter().filter(|s| in_page(s.position)) {
            if loot_count > 0 {
                json.push(',');
            }
            loot_count += 1;
            write!(
                json,
                r#"{{"name":"{}","x":{},"y":{},"floor":{}}}"#,
                s.kind.name(),
                s.position.x,
                s.position.y,
                s.floor
            )
            .ok()?;
        }
    }
    for (sites, _) in &expansion_pages {
        for s in &sites.loot {
            if !in_page(s.position) {
                continue;
            }
            if loot_count > 0 {
                json.push(',');
            }
            loot_count += 1;
            write!(
                json,
                r#"{{"name":"{}","x":{},"y":{},"floor":{}}}"#,
                s.kind.name(),
                s.position.x,
                s.position.y,
                s.floor
            )
            .ok()?;
        }
    }
    json.push_str(r#"],"infected":["#);
    let mut infected_count = 0;
    if let Some(sites) = world.sites() {
        for s in sites.infected.iter().filter(|s| in_page(s.position)) {
            if infected_count > 0 {
                json.push(',');
            }
            infected_count += 1;
            write!(
                json,
                r#"{{"name":"{:?}","x":{},"y":{},"floor":{}}}"#,
                s.kind, s.position.x, s.position.y, s.floor
            )
            .ok()?;
        }
    }
    for (sites, _) in &expansion_pages {
        for s in &sites.infected {
            if !in_page(s.position) {
                continue;
            }
            if infected_count > 0 {
                json.push(',');
            }
            infected_count += 1;
            write!(
                json,
                r#"{{"name":"{:?}","x":{},"y":{},"floor":{}}}"#,
                s.kind, s.position.x, s.position.y, s.floor
            )
            .ok()?;
        }
    }
    json.push_str("]}");
    Some(json)
}

fn write_page_building(json: &mut String, b: &crate::Building) -> std::fmt::Result {
    write!(
        json,
        r#"{{"name":"{}","district":"{}","x":{},"y":{},"w":{},"h":{},"floors":{},"entry":[{},{}],"material":"{:?}","upper":["#,
        b.kind.name(),
        district_key(b.district).1,
        b.min.x,
        b.min.y,
        b.max.x - b.min.x + 1,
        b.max.y - b.min.y + 1,
        b.floors,
        b.entry.x,
        b.entry.y,
        b.material
    )?;
    for floor in 1..b.floors {
        if floor > 1 {
            json.push(',');
        }
        json.push('"');
        for y in b.min.y..=b.max.y {
            for x in b.min.x..=b.max.x {
                json.push(
                    b.feature_at(Position::new(x, y), floor)
                        .map_or('.', |f| f.symbol()),
                );
            }
        }
        json.push('"');
    }
    json.push_str(r#"],"rooms":[]}"#);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{ActionGame, Tile3D};

    fn fort_entries(survey: &str) -> Vec<Position> {
        let survey: serde_json::Value = serde_json::from_str(survey).unwrap();
        survey["landmarks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|landmark| landmark["name"] == "Scavenger fort")
            .map(|landmark| {
                Position::new(
                    landmark["x"].as_i64().unwrap() as i32,
                    landmark["y"].as_i64().unwrap() as i32,
                )
            })
            .collect()
    }

    #[test]
    fn starter_overview_and_page_show_the_same_fort() {
        let seed = 1;
        let entry = Position::new(396, 229);
        assert!(fort_entries(&county_survey_json(seed)).contains(&entry));
        let one_cell_page = county_survey_page_json(seed, entry.x, entry.y, 1, 1).unwrap();
        assert_eq!(fort_entries(&one_cell_page), [entry]);
        let adjacent_page = county_survey_page_json(seed, entry.x + 1, entry.y, 1, 1).unwrap();
        assert!(fort_entries(&adjacent_page).is_empty());
    }

    #[test]
    fn signed_survey_fort_marker_deploys_to_the_real_north_gate() {
        let page = county_survey_page_json(42, -128, -128, 128, 128).unwrap();
        let entries = fort_entries(&page);
        assert_eq!(entries.len(), 1);
        let entry = entries[0];
        let target = Tile3D::from_pos(entry, 0);
        let mut game = ActionGame::county(42);
        assert_eq!(game.deploy(target), Some(target));
        assert!(game.buildings().iter().any(|building| {
            building.name == "Fort Perimeter"
                && building.front_door == Position::new(entry.x, entry.y + 1)
        }));
    }
}
