//! Immutable geometry and roadside features for the generated county.
use super::{
    CHUNK_SIZE, Ground, Position, Tile,
    town_planner::{RoadClass, TownPlan},
};
use std::collections::BTreeMap;
pub(super) mod roadside;
pub use roadside::{RoadArrow, RoadDestination, RoadLamp, RoadSign, SidewalkTile};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crosswalk {
    pub tile: Position,
    pub center: [f32; 2],
    pub facing: [f32; 2],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoadProfile {
    pub lanes_forward: u8,
    pub lanes_reverse: u8,
    pub lane_width: f32,
    pub shoulder_width: f32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct RoadRoute {
    pub id: u64,
    pub profile: RoadProfile,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoadTile {
    pub route_id: u64,
    pub bridge: bool,
    pub junction: bool,
    pub turnaround: bool,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoadSegment {
    pub route_id: u64,
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub start_distance: f32,
    pub end_distance: f32,
}
impl RoadSegment {
    /// Closest point, signed left offset, and distance along the route.
    pub fn projection(&self, point: [f32; 2]) -> ([f32; 2], f32, f32) {
        let dx = self.b[0] - self.a[0];
        let dy = self.b[1] - self.a[1];
        let length = dx.hypot(dy);
        let t = if length > 0.0 {
            (((point[0] - self.a[0]) * dx + (point[1] - self.a[1]) * dy) / (length * length))
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        let q = [self.a[0] + t * dx, self.a[1] + t * dy];
        (
            q,
            if length > 0.0 {
                (dx * (point[1] - q[1]) - dy * (point[0] - q[0])) / length
            } else {
                0.0
            },
            self.start_distance + t * (self.end_distance - self.start_distance),
        )
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoadChunk {
    pub segments: Vec<RoadSegment>,
    pub sidewalks: Vec<SidewalkTile>,
    pub lamps: Vec<RoadLamp>,
    pub signs: Vec<RoadSign>,
    pub crosswalks: Vec<Crosswalk>,
}
#[derive(Clone, Debug, Default)]
pub struct RoadLayout {
    pub(crate) routes: Vec<RoadRoute>,
    pub(crate) tiles: BTreeMap<(i32, i32), RoadTile>,
    pub(crate) chunks: BTreeMap<(i32, i32), RoadChunk>,
}
impl RoadLayout {
    pub fn route(&self, id: u64) -> Option<&RoadRoute> {
        self.routes.get(id as usize).filter(|r| r.id == id)
    }
    pub fn tile(&self, p: Position) -> Option<RoadTile> {
        self.tiles.get(&(p.x, p.y)).copied()
    }
    pub fn chunk(&self, cx: i32, cy: i32) -> Option<&RoadChunk> {
        self.chunks.get(&(cx, cy))
    }
    pub fn sidewalk_at(&self, p: Position) -> Option<&SidewalkTile> {
        self.chunk(p.x.div_euclid(CHUNK_SIZE), p.y.div_euclid(CHUNK_SIZE))?
            .sidewalks
            .iter()
            .find(|v| v.tile == p)
    }
    pub fn lamp_at(&self, p: Position) -> Option<&RoadLamp> {
        self.chunk(p.x.div_euclid(CHUNK_SIZE), p.y.div_euclid(CHUNK_SIZE))?
            .lamps
            .iter()
            .find(|v| v.tile == p)
    }
    pub fn sign_at(&self, p: Position) -> Option<&RoadSign> {
        self.chunk(p.x.div_euclid(CHUNK_SIZE), p.y.div_euclid(CHUNK_SIZE))?
            .signs
            .iter()
            .find(|v| v.tile == p)
    }
    /// Register a starter-rim connector while retaining ownership of existing roads.
    pub(super) fn add_exit(&mut self, from: Position, to: Position, tiles: &[Position]) {
        let id = self.routes.len() as u64;
        self.routes.push(RoadRoute {
            id,
            profile: RoadProfile {
                lanes_forward: 1,
                lanes_reverse: 1,
                lane_width: 1.5,
                shoulder_width: 0.0,
            },
        });
        let a = [from.x as f32, from.y as f32];
        let b = [to.x as f32, to.y as f32];
        let segment = RoadSegment {
            route_id: id,
            a,
            b,
            start_distance: 0.0,
            end_distance: (b[0] - a[0]).hypot(b[1] - a[1]),
        };
        let mut chunks = std::collections::BTreeSet::new();
        for &p in tiles {
            self.tiles.entry((p.x, p.y)).or_insert(RoadTile {
                route_id: id,
                bridge: false,
                junction: false,
                turnaround: false,
            });
            // Paint can extend into the adjacent chunk at a seam.
            for dy in [-2, 0, 2] {
                for dx in [-2, 0, 2] {
                    chunks.insert((
                        (p.x + dx).div_euclid(CHUNK_SIZE),
                        (p.y + dy).div_euclid(CHUNK_SIZE),
                    ));
                }
            }
        }
        for key in chunks {
            self.chunks.entry(key).or_default().segments.push(segment);
        }
    }

    pub(crate) fn build(town: &TownPlan, tiles: &[Tile]) -> Self {
        let mut out = Self::default();
        for (i, road) in town.roads.iter().enumerate() {
            let profile = if i == 0 || town.highway_extension == Some(i) {
                RoadProfile {
                    lanes_forward: 2,
                    lanes_reverse: 2,
                    lane_width: 2.0,
                    shoulder_width: 0.5,
                }
            } else if road.class == RoadClass::Local {
                RoadProfile {
                    lanes_forward: 0,
                    lanes_reverse: 0,
                    lane_width: 2.0,
                    shoulder_width: 0.0,
                }
            } else {
                RoadProfile {
                    lanes_forward: 1,
                    lanes_reverse: 1,
                    lane_width: 2.0,
                    shoulder_width: 0.0,
                }
            };
            out.routes.push(RoadRoute {
                id: i as u64,
                profile,
            });
            let mut distance = if town.highway_extension == Some(i) {
                town.roads[0]
                    .continuous_centerline
                    .windows(2)
                    .map(|p| (p[1][0] - p[0][0]).hypot(p[1][1] - p[0][1]))
                    .sum()
            } else {
                0.0
            };
            for pair in road.continuous_centerline.windows(2) {
                let a = pair[0];
                let b = pair[1];
                let length = (b[0] - a[0]).hypot(b[1] - a[1]);
                if length < 0.0001 {
                    continue;
                }
                let segment = RoadSegment {
                    route_id: i as u64,
                    a,
                    b,
                    start_distance: distance,
                    end_distance: distance + length,
                };
                distance += length;
                let radius = if i == 0 || town.highway_extension == Some(i) {
                    5.0
                } else {
                    3.0
                };
                let minx = ((a[0].min(b[0]) - radius).floor() as i32).div_euclid(CHUNK_SIZE);
                let maxx = ((a[0].max(b[0]) + radius).ceil() as i32).div_euclid(CHUNK_SIZE);
                let miny = ((a[1].min(b[1]) - radius).floor() as i32).div_euclid(CHUNK_SIZE);
                let maxy = ((a[1].max(b[1]) + radius).ceil() as i32).div_euclid(CHUNK_SIZE);
                for cy in miny..=maxy {
                    for cx in minx..=maxx {
                        out.chunks
                            .entry((cx, cy))
                            .or_default()
                            .segments
                            .push(segment);
                    }
                }
            }
        }
        for (p, cell) in town.raster() {
            let Some(index) = p.index() else { continue };
            if !tiles[index].ground.is_road() {
                continue;
            }
            let road = &town.roads[cell.road_index];
            let junction = town
                .junctions
                .iter()
                .filter(|j| Some(j.road) != town.highway_extension)
                .any(|j| {
                    let q = town.roads[j.parent_road].continuous_centerline[j.parent_sample];
                    (p.x as f32 - q[0]).abs() <= 5.0 && (p.y as f32 - q[1]).abs() <= 5.0
                });
            let turnaround = road
                .turnaround
                .is_some_and(|q| (p.x - q.x).abs() <= 2 && (p.y - q.y).abs() <= 2);
            out.tiles.insert(
                (p.x, p.y),
                RoadTile {
                    route_id: cell.road_index as u64,
                    bridge: tiles[index].ground == Ground::Bridge,
                    junction,
                    turnaround,
                },
            );
        }
        // Geography stamps the western paved connector as overlapping 5x5
        // squares, including diagonal corners outside the capsule raster.
        // Attach those remaining pavement cells to its surveyed route without
        // replacing ownership already assigned to the town network.
        if let Some(junction) = town.junctions.iter().find(|j| {
            j.parent_road == 0
                && j.parent_sample == 0
                && town.roads[j.road].class == RoadClass::Collector
        }) {
            let road = &town.roads[junction.road];
            let start = road.centerline[0];
            for center in &road.centerline {
                for y in center.y - 2..=center.y + 2 {
                    for x in center.x - 2..=center.x + 2 {
                        let p = Position::new(x, y);
                        let Some(index) = p.index() else { continue };
                        if tiles[index].ground != Ground::Road
                            && tiles[index].ground != Ground::Bridge
                        {
                            continue;
                        }
                        out.tiles.entry((x, y)).or_insert(RoadTile {
                            route_id: junction.road as u64,
                            bridge: tiles[index].ground == Ground::Bridge,
                            junction: p.distance(start) <= 6,
                            turnaround: false,
                        });
                    }
                }
            }
        }
        // Geography-stamped regional connectors publish paint geometry while
        // keeping their already-resolved terrain and town raster untouched.
        for (paint_index, road) in town.paint_only_roads.iter().enumerate() {
            let route_id = town.roads.len() as u64 + paint_index as u64;
            out.routes.push(RoadRoute {
                id: route_id,
                profile: RoadProfile {
                    lanes_forward: 1,
                    lanes_reverse: 1,
                    lane_width: 2.0,
                    shoulder_width: 0.0,
                },
            });
            let mut distance = 0.0;
            for pair in road.continuous_centerline.windows(2) {
                let a = pair[0];
                let b = pair[1];
                let length = (b[0] - a[0]).hypot(b[1] - a[1]);
                if length < 0.0001 {
                    continue;
                }
                let segment = RoadSegment {
                    route_id,
                    a,
                    b,
                    start_distance: distance,
                    end_distance: distance + length,
                };
                distance += length;
                let minx = ((a[0].min(b[0]) - 3.0).floor() as i32).div_euclid(CHUNK_SIZE);
                let maxx = ((a[0].max(b[0]) + 3.0).ceil() as i32).div_euclid(CHUNK_SIZE);
                let miny = ((a[1].min(b[1]) - 3.0).floor() as i32).div_euclid(CHUNK_SIZE);
                let maxy = ((a[1].max(b[1]) + 3.0).ceil() as i32).div_euclid(CHUNK_SIZE);
                for cy in miny..=maxy {
                    for cx in minx..=maxx {
                        out.chunks
                            .entry((cx, cy))
                            .or_default()
                            .segments
                            .push(segment);
                    }
                }
            }
            for center in &road.centerline {
                for y in center.y - 2..=center.y + 2 {
                    for x in center.x - 2..=center.x + 2 {
                        let p = Position::new(x, y);
                        let Some(index) = p.index() else { continue };
                        if tiles[index].ground != Ground::Road
                            && tiles[index].ground != Ground::Bridge
                        {
                            continue;
                        }
                        out.tiles.entry((x, y)).or_insert(RoadTile {
                            route_id,
                            bridge: tiles[index].ground == Ground::Bridge,
                            junction: false,
                            turnaround: false,
                        });
                    }
                }
            }
        }
        out
    }
}
