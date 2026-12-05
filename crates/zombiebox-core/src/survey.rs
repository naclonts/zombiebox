//! Shared field atlas payload used by the local web host and offline Android adapter.
use crate::action::fort::{CountyFortSite, FortBlueprint, plan_county_forts};
use crate::action::groups::{REGION_SIDE_CHUNKS, RegionKey};
use crate::action::{Material, TileKind};
use crate::world::scavengers::describe_region;
use crate::{
    Building, BuildingKind, CHUNK_SIZE, District, Feature, GENERATOR_VERSION, Ground, LandmarkKind,
    PlacedStructure, Position, RoomKind, WORLD_SIZE, World,
};
use std::collections::HashSet;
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

fn authored_name(structure: &PlacedStructure) -> &'static str {
    if structure.archetype == "gas_mart" {
        "Gas station"
    } else {
        structure.name
    }
}

fn write_landmark(
    json: &mut String,
    count: &mut usize,
    name: &str,
    entry: Position,
) -> std::fmt::Result {
    if *count > 0 {
        json.push(',');
    }
    *count += 1;
    write!(
        json,
        r#"{{"name":{},"x":{},"y":{}}}"#,
        serde_json::to_string(name).expect("landmark name"),
        entry.x,
        entry.y,
    )
}

const FORT_NAME: &str = "Scavenger fort";

struct SurveyFort {
    site: CountyFortSite,
    district: District,
    side: usize,
    floors: [Vec<Feature>; 2],
}

impl SurveyFort {
    fn new(world: &World, blueprint: &FortBlueprint, site: CountyFortSite) -> Self {
        let side = blueprint.size() as usize;
        let mut floors = std::array::from_fn(|_| vec![Feature::Empty; side * side]);
        let index = |pos: Position| {
            (pos.y - site.origin.y) as usize * side + (pos.x - site.origin.x) as usize
        };
        for (_, cells) in blueprint.structures(site.origin, site.foundation_z) {
            for cell in cells {
                let feature = match cell.kind {
                    TileKind::ExteriorWall => Feature::Wall(cell.material),
                    TileKind::Door { .. } => Feature::Door,
                    TileKind::Window | TileKind::BrokenWindow => Feature::Window,
                    TileKind::StairsUp | TileKind::StairsDown => Feature::Stairs,
                    TileKind::Empty => Feature::Floor,
                    _ => unreachable!("unexpected fort blueprint tile {:?}", cell.kind),
                };
                floors[cell.floor as usize][index(cell.pos)] = feature;
            }
        }
        for lamp in blueprint.streetlights(site.origin) {
            floors[0][index(lamp.pos())] = Feature::Streetlight;
        }
        Self {
            site,
            district: world
                .district_at(site.origin)
                .expect("surveyed fort in bounds"),
            side,
            floors,
        }
    }

    fn feature_at(&self, pos: Position, floor: u8) -> Option<Feature> {
        let x = (pos.x - self.site.origin.x) as usize;
        let y = (pos.y - self.site.origin.y) as usize;
        if x >= self.side || y >= self.side {
            return None;
        }
        self.floors
            .get(floor as usize)
            .map(|cells| cells[y * self.side + x])
    }
}

fn survey_forts(
    world: &World,
    min: Position,
    max: Position,
    ground: &mut [u8],
    features: &mut [u8],
) -> Vec<SurveyFort> {
    let region_side = CHUNK_SIZE * REGION_SIDE_CHUNKS;
    let width = (max.x - min.x + 1) as usize;
    let blueprint = FortBlueprint::standard();
    let mut forts = Vec::new();
    for y in min.y.div_euclid(region_side)..=max.y.div_euclid(region_side) {
        for x in min.x.div_euclid(region_side)..=max.x.div_euclid(region_side) {
            let region = RegionKey { x, y };
            for site in plan_county_forts(world, region, || {
                let plan = describe_region(world, region);
                plan.home.map(|home| home.shelter_slots[0])
            }) {
                let clears = blueprint.cleared_ground(site.origin);
                if !clears.iter().any(|&(low, high, _)| {
                    low.x <= max.x && high.x >= min.x && low.y <= max.y && high.y >= min.y
                }) {
                    continue;
                }

                let fort = SurveyFort::new(world, &blueprint, site);
                for (low, high, surface) in clears {
                    for ty in low.y.max(min.y)..=high.y.min(max.y) {
                        for tx in low.x.max(min.x)..=high.x.min(max.x) {
                            let at = (ty - min.y) as usize * width + (tx - min.x) as usize;
                            let feature = fort
                                .feature_at(Position::new(tx, ty), 0)
                                .unwrap_or_default();
                            features[at] = feature.symbol() as u8;
                            if surface.is_some() {
                                ground[at] = ground_key(Ground::Gravel) as u8;
                            }
                        }
                    }
                }
                forts.push(fort);
            }
        }
    }
    forts
}

fn write_fort_landmarks(
    json: &mut String,
    forts: &[SurveyFort],
    in_page: impl Fn(Position) -> bool,
    landmark_count: &mut usize,
) -> std::fmt::Result {
    for fort in forts {
        let entry = fort.site.atlas_entry();
        if in_page(entry) {
            write_landmark(json, landmark_count, FORT_NAME, entry)?;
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
    let mut ground = Vec::with_capacity(size);
    let mut district = String::with_capacity(size);
    let mut elevation = String::with_capacity(size);
    let mut features = Vec::with_capacity(size);
    for y in 0..WORLD_SIZE {
        for x in 0..WORLD_SIZE {
            let t = world.tile_at(Position::new(x, y)).expect("in bounds");
            ground.push(ground_key(t.ground) as u8);
            district.push(district_key(t.district).0);
            let altitude = char::from(33 + t.elevation / 4);
            if matches!(altitude, '"' | '\\') {
                elevation.push('\\');
            }
            elevation.push(altitude);
            features.push(t.feature.symbol() as u8);
        }
    }

    let forts = survey_forts(
        &world,
        Position::new(0, 0),
        Position::new(WORLD_SIZE - 1, WORLD_SIZE - 1),
        &mut ground,
        &mut features,
    );
    let ground = std::str::from_utf8(&ground).expect("ASCII ground");
    let features = std::str::from_utf8(&features).expect("ASCII features");
    let spawn = world.wake_position();
    let mut json = format!(
        r#"{{"seed":"{seed}","version":{GENERATOR_VERSION},"size":{WORLD_SIZE},"spawn":[{},{}],"ground":"{ground}","district":"{district}","elevation":"{elevation}","features":"{features}","landmarks":["#,
        spawn.x, spawn.y
    );
    let structures = || world.fixture_plans_iter().flat_map(|plan| &plan.structures);
    let mut landmark_count = 0;
    for l in world.landmarks() {
        write_landmark(
            &mut json,
            &mut landmark_count,
            landmark_name(l.kind),
            l.entrance,
        )
        .unwrap();
    }
    for structure in structures().filter(|s| s.archetype != "gas_canopy") {
        write_landmark(
            &mut json,
            &mut landmark_count,
            authored_name(structure),
            structure.front_door,
        )
        .unwrap();
    }
    write_fort_landmarks(
        &mut json,
        &forts,
        |p| (0..WORLD_SIZE).contains(&p.x) && (0..WORLD_SIZE).contains(&p.y),
        &mut landmark_count,
    )
    .unwrap();
    json.push_str(r#"],"buildings":["#);
    let mut building_count = 0;
    for building in &sites.buildings {
        write_building(
            &mut json,
            &mut building_count,
            SurveyBuilding::Legacy(building),
        )
        .unwrap();
    }
    for structure in structures() {
        write_building(
            &mut json,
            &mut building_count,
            SurveyBuilding::Authored(structure, world.district_at(structure.front_door).unwrap()),
        )
        .unwrap();
    }
    for fort in &forts {
        write_building(&mut json, &mut building_count, SurveyBuilding::Fort(fort)).unwrap();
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
    let mut ground = Vec::with_capacity(len);
    let mut district = String::with_capacity(len);
    let mut elevation = String::with_capacity(len);
    let mut features = Vec::with_capacity(len);
    for y in origin_y..=end_y {
        for x in origin_x..=end_x {
            let tile = world.tile_at(Position::new(x, y))?;
            ground.push(ground_key(tile.ground) as u8);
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
            features.push(tile.feature.symbol() as u8);
        }
    }

    let forts = survey_forts(
        &world,
        Position::new(origin_x, origin_y),
        Position::new(end_x, end_y),
        &mut ground,
        &mut features,
    );
    let ground = std::str::from_utf8(&ground).expect("ASCII ground");
    let features = std::str::from_utf8(&features).expect("ASCII features");
    let mut json = format!(
        r#"{{"seed":"{seed}","version":{GENERATOR_VERSION},"size":{width},"width":{width},"height":{height},"origin":[{origin_x},{origin_y}],"page":true,"spawn":[{},{}],"ground":"{ground}","district":"{district}","elevation":"{elevation}","features":"{features}","landmarks":["#,
        world.wake_position().x,
        world.wake_position().y
    );
    let in_page =
        |p: Position| (origin_x..=end_x).contains(&p.x) && (origin_y..=end_y).contains(&p.y);
    let intersects = |min: Position, max: Position| {
        max.x >= origin_x && min.x <= end_x && max.y >= origin_y && min.y <= end_y
    };
    let min_cx = origin_x.div_euclid(crate::CHUNK_SIZE);
    let max_cx = end_x.div_euclid(crate::CHUNK_SIZE);
    let min_cy = origin_y.div_euclid(crate::CHUNK_SIZE);
    let max_cy = end_y.div_euclid(crate::CHUNK_SIZE);
    let mut expansion_pages = Vec::new();
    let mut town_chunks = Vec::new();
    for cy in min_cy..=max_cy {
        for cx in min_cx..=max_cx {
            if let Some(kind) = world.expansion_encounter(cx, cy) {
                expansion_pages.push((world.expansion_sites(cx, cy), kind));
            }
            if let Some(town) = world.expansion_town(cx, cy) {
                town_chunks.push((town, cx, cy));
            }
        }
    }
    let mut seen_buildings = HashSet::new();
    let expansion_buildings: Vec<_> = expansion_pages
        .iter()
        .flat_map(|(sites, kind)| sites.buildings.iter().map(move |b| (b, *kind)))
        .filter(|(b, _)| intersects(b.min, b.max) && seen_buildings.insert((b.min, b.entry)))
        .collect();
    let mut seen_structures = HashSet::new();
    let structures: Vec<_> = world
        .fixture_plans_iter()
        .flat_map(|plan| &plan.structures)
        .chain(
            town_chunks
                .iter()
                .flat_map(|(town, cx, cy)| town.chunk_sites(*cx, *cy).structures),
        )
        .filter(|s| intersects(s.bounds.min, s.bounds.max) && seen_structures.insert(s.id))
        .collect();

    let mut landmark_count = 0;
    for l in world.landmarks().iter().filter(|l| in_page(l.entrance)) {
        write_landmark(
            &mut json,
            &mut landmark_count,
            landmark_name(l.kind),
            l.entrance,
        )
        .ok()?;
    }
    for &(building, kind) in &expansion_buildings {
        if in_page(building.entry) {
            let name = if building.kind == BuildingKind::Hospital {
                building.kind.name()
            } else {
                expansion_encounter_name(kind)
            };
            write_landmark(&mut json, &mut landmark_count, name, building.entry).ok()?;
        }
    }
    for structure in &structures {
        if structure.archetype != "gas_canopy" && in_page(structure.front_door) {
            write_landmark(
                &mut json,
                &mut landmark_count,
                authored_name(structure),
                structure.front_door,
            )
            .ok()?;
        }
    }
    write_fort_landmarks(&mut json, &forts, in_page, &mut landmark_count).ok()?;
    json.push_str(r#"],"buildings":["#);
    let starter_sites =
        (origin_x < WORLD_SIZE && origin_y < WORLD_SIZE && end_x >= 0 && end_y >= 0)
            .then(|| world.sites())
            .flatten();
    let mut building_count = 0;
    for building in starter_sites
        .into_iter()
        .flat_map(|sites| &sites.buildings)
        .filter(|b| intersects(b.min, b.max))
        .chain(expansion_buildings.iter().map(|(b, _)| *b))
    {
        write_building(
            &mut json,
            &mut building_count,
            SurveyBuilding::Legacy(building),
        )
        .ok()?;
    }
    for structure in structures {
        write_building(
            &mut json,
            &mut building_count,
            SurveyBuilding::Authored(structure, world.district_at(structure.front_door)?),
        )
        .ok()?;
    }
    for fort in &forts {
        let min = fort.site.origin;
        let last = fort.side as i32 - 1;
        let max = Position::new(min.x + last, min.y + last);
        if intersects(min, max) || in_page(fort.site.atlas_entry()) {
            write_building(&mut json, &mut building_count, SurveyBuilding::Fort(fort)).ok()?;
        }
    }
    json.push_str(r#"],"loot":["#);
    let mut loot_count = 0;
    if let Some(sites) = starter_sites {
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
    if let Some(sites) = starter_sites {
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

enum SurveyBuilding<'a> {
    Legacy(&'a Building),
    Authored(&'a PlacedStructure, District),
    Fort(&'a SurveyFort),
}

impl SurveyBuilding<'_> {
    fn feature_at(&self, position: Position, floor: u8) -> Option<Feature> {
        match self {
            Self::Legacy(building) => building.feature_at(position, floor),
            Self::Authored(structure, _) => structure
                .cell_at_world(position, floor)
                .map(|(cell, _)| cell.kind.to_feature(cell.material)),
            Self::Fort(fort) => fort.feature_at(position, floor),
        }
    }

    fn write_floor(&self, json: &mut String, min: Position, max: Position, floor: u8) {
        json.push('"');
        for y in min.y..=max.y {
            for x in min.x..=max.x {
                json.push(
                    self.feature_at(Position::new(x, y), floor)
                        .map_or('.', |feature| feature.symbol()),
                );
            }
        }
        json.push('"');
    }
}

fn write_building(
    json: &mut String,
    count: &mut usize,
    building: SurveyBuilding<'_>,
) -> std::fmt::Result {
    let (name, district, min, max, floors, entry, material) = match building {
        SurveyBuilding::Legacy(b) => (
            b.kind.name(),
            b.district,
            b.min,
            b.max,
            b.floors,
            b.entry,
            b.material,
        ),
        SurveyBuilding::Authored(s, district) => {
            let material = s
                .world_cells()
                .find(|(_, _, cell)| cell.kind == crate::BlueprintKind::ExteriorWall)
                .or_else(|| s.world_cells().next())
                .map_or(crate::action::Material::WoodSiding, |(_, _, cell)| {
                    cell.material
                });
            (
                authored_name(s),
                district,
                s.bounds.min,
                s.bounds.max,
                s.floors(),
                s.front_door,
                material,
            )
        }
        SurveyBuilding::Fort(fort) => {
            let min = fort.site.origin;
            let last = fort.side as i32 - 1;
            (
                FORT_NAME,
                fort.district,
                min,
                Position::new(min.x + last, min.y + last),
                fort.floors.len() as u8,
                fort.site.atlas_entry(),
                Material::BrickMasonry,
            )
        }
    };
    if *count > 0 {
        json.push(',');
    }
    *count += 1;
    write!(
        json,
        r#"{{"name":{},"district":"{}","x":{},"y":{},"w":{},"h":{},"floors":{},"entry":[{},{}],"material":"{:?}","ground":"#,
        serde_json::to_string(name).expect("building name"),
        district_key(district).1,
        min.x,
        min.y,
        max.x - min.x + 1,
        max.y - min.y + 1,
        floors,
        entry.x,
        entry.y,
        material,
    )?;
    building.write_floor(json, min, max, 0);
    json.push_str(r#","upper":["#);
    for floor in 1..floors {
        if floor > 1 {
            json.push(',');
        }
        building.write_floor(json, min, max, floor);
    }
    json.push_str(r#"],"rooms":["#);
    let mut count = 0;
    match building {
        SurveyBuilding::Legacy(b) => {
            for room in &b.layout {
                write_room(json, &mut count, room.kind, room.min, room.max, room.floor)?;
            }
        }
        SurveyBuilding::Authored(s, _) => {
            for room in &s.blueprint.rooms {
                let mut cells = room
                    .cells
                    .iter()
                    .map(|&cell| s.transform.local_to_world(cell));
                let Some(first) = cells.next() else {
                    continue;
                };
                let (min, max) = cells.fold((first, first), |(min, max), p| {
                    (
                        Position::new(min.x.min(p.x), min.y.min(p.y)),
                        Position::new(max.x.max(p.x), max.y.max(p.y)),
                    )
                });
                write_room(json, &mut count, room.kind, min, max, room.floor)?;
            }
        }
        SurveyBuilding::Fort(_) => {}
    }
    json.push_str("]}");
    Ok(())
}

fn write_room(
    json: &mut String,
    count: &mut usize,
    kind: RoomKind,
    min: Position,
    max: Position,
    floor: u8,
) -> std::fmt::Result {
    if *count > 0 {
        json.push(',');
    }
    *count += 1;
    write!(
        json,
        r#"{{"name":"{:?}","x":{},"y":{},"w":{},"h":{},"floor":{}}}"#,
        kind,
        min.x,
        min.y,
        max.x - min.x + 1,
        max.y - min.y + 1,
        floor,
    )
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::action::{ActionGame, Tile3D};

    fn named<'a>(records: &'a Value, name: &str) -> &'a Value {
        records
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["name"] == name)
            .unwrap_or_else(|| panic!("missing {name}"))
    }

    #[test]
    fn starter_atlas_exposes_authored_structures_and_uncropped_plans() {
        let seed = 7;
        let full: Value = serde_json::from_str(&county_survey_json(seed)).unwrap();
        let station = named(&full["buildings"], "Gas station");
        assert_eq!(
            named(&full["landmarks"], "Gas station")["x"],
            station["entry"][0]
        );
        let canopy = named(&full["buildings"], "Fuel canopy");
        assert_ne!(canopy["entry"], station["entry"]);
        named(&full["buildings"], "Open-span grocery");
        let colonial = full["buildings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["name"].as_str().unwrap().starts_with("Colonial"))
            .unwrap();
        assert_eq!(colonial["upper"].as_array().unwrap().len(), 1);
        named(&colonial["rooms"], "Kitchen");

        let x = colonial["x"].as_i64().unwrap() as i32;
        let y = colonial["y"].as_i64().unwrap() as i32;
        let cropped: Value =
            serde_json::from_str(&county_survey_page_json(seed, x, y, 1, 1).unwrap()).unwrap();
        assert_eq!(
            named(&cropped["buildings"], colonial["name"].as_str().unwrap()),
            colonial,
        );
    }

    #[test]
    fn signed_atlas_deduplicates_town_structures_across_chunks() {
        let seed = 7;
        let world = World::new(seed);
        let hospital = (-24..0)
            .flat_map(|cy| (-24..0).map(move |cx| (cx, cy)))
            .find_map(|(cx, cy)| {
                world
                    .expansion_sites(cx, cy)
                    .buildings
                    .into_iter()
                    .find(|building| building.kind == BuildingKind::Hospital)
            })
            .expect("signed hospital in reference seed");
        let town = world
            .expansion_town(
                hospital.entry.x.div_euclid(crate::CHUNK_SIZE),
                hospital.entry.y.div_euclid(crate::CHUNK_SIZE),
            )
            .unwrap();
        let station = town
            .plans()
            .flat_map(|plan| &plan.structures)
            .find(|structure| structure.archetype == "gas_mart")
            .unwrap();
        let origin_x = hospital.min.x.min(station.bounds.min.x) - 1;
        let origin_y = hospital.min.y.min(station.bounds.min.y) - 1;
        let page: Value = serde_json::from_str(
            &county_survey_page_json(seed, origin_x, origin_y, 128, 128).unwrap(),
        )
        .unwrap();
        let entry = serde_json::json!([hospital.entry.x, hospital.entry.y]);
        let buildings: Vec<_> = page["buildings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["name"] == "Hospital" && b["entry"] == entry)
            .collect();
        assert_eq!(buildings.len(), 1);
        assert_eq!(buildings[0]["floors"], hospital.floors);
        named(&buildings[0]["rooms"], "Ward");
        let pins = page["landmarks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|l| l["name"] == "Hospital" && l["x"] == entry[0] && l["y"] == entry[1])
            .count();
        assert_eq!(pins, 1);
        let station_entry = serde_json::json!([station.front_door.x, station.front_door.y]);
        let stations: Vec<_> = page["buildings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["name"] == "Gas station" && b["entry"] == station_entry)
            .collect();
        assert_eq!(stations.len(), 1);
        assert_eq!(stations[0]["district"], "Downtown");
        assert!(page["landmarks"].as_array().unwrap().iter().any(|pin| {
            pin["name"] == "Gas station"
                && pin["x"] == station_entry[0]
                && pin["y"] == station_entry[1]
        }));
    }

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
        let full = county_survey_json(seed);
        assert!(fort_entries(&full).contains(&entry));
        let full: serde_json::Value = serde_json::from_str(&full).unwrap();
        let fort = full["buildings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["name"] == FORT_NAME && b["entry"] == serde_json::json!([entry.x, entry.y]))
            .unwrap();
        assert_eq!(fort["floors"], 2);
        assert_eq!(fort["ground"].as_str().unwrap().len(), 19 * 19);
        assert_eq!(fort["upper"][0].as_str().unwrap().len(), 19 * 19);
        let (x, y) = (
            fort["x"].as_i64().unwrap() as i32,
            fort["y"].as_i64().unwrap() as i32,
        );
        assert_eq!(
            full["features"].as_str().unwrap().as_bytes()[(y * WORLD_SIZE + x) as usize],
            b'#'
        );
        let wall_only_page = county_survey_page_json(seed, x, y, 1, 1).unwrap();
        assert!(fort_entries(&wall_only_page).is_empty());
        let wall_only_page: serde_json::Value = serde_json::from_str(&wall_only_page).unwrap();
        assert_eq!(wall_only_page["features"], "#");
        assert!(
            wall_only_page["buildings"]
                .as_array()
                .unwrap()
                .contains(fort)
        );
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
        let page: serde_json::Value = serde_json::from_str(&page).unwrap();
        let fort = page["buildings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["name"] == FORT_NAME)
            .unwrap();
        let perimeter = game
            .buildings()
            .iter()
            .find(|building| {
                building.name == "Fort Perimeter"
                    && building.front_door == Position::new(entry.x, entry.y + 1)
            })
            .unwrap();
        assert_eq!(fort["x"], perimeter.x);
        assert_eq!(fort["y"], perimeter.y);

        let code = |dx: i32, dy: i32, floor| {
            let cells = if floor == 0 {
                &fort["ground"]
            } else {
                &fort["upper"][0]
            };
            let index = (dy * perimeter.width + dx) as usize;
            cells.as_str().unwrap().as_bytes()[index]
        };
        for (dx, dy, floor, feature, kind) in [
            (0, 0, 0, b'#', TileKind::ExteriorWall),
            (
                9,
                0,
                0,
                b'+',
                TileKind::Door {
                    open: false,
                    exterior: true,
                },
            ),
            (4, 0, 0, b'w', TileKind::Window),
            (1, 1, 0, b'!', TileKind::Streetlight),
            (8, 8, 0, b'^', TileKind::StairsUp),
            (9, 6, 1, b'w', TileKind::BrokenWindow),
            (9, 8, 1, b'^', TileKind::StairsDown),
        ] {
            assert_eq!(code(dx, dy, floor), feature);
            let pos = Position::new(perimeter.x + dx, perimeter.y + dy);
            assert_eq!(game.tile_render_info(pos, floor).unwrap().kind, kind);
        }
        assert_eq!(code(1, 2, 1), b'.');
    }
}
