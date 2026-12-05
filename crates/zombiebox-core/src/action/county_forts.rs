//! Fort encounters that live inside an ordinary county run.

use std::collections::BTreeMap;

use super::fort::{FORT_SIZE, FortBlueprint, FortLayout};
use super::groups::GroupMemberId;
use super::*;

const HAIL_RADIUS: f32 = 1.5;
const SIEGE_RANGE: i32 = 56;
const COUNTY_RALLY_TICKS: u16 = 480;

fn defense_tier(defenders: usize) -> usize {
    defenders.clamp(3, 5) - 3
}

fn county_fort_waves(defenders: usize) -> Vec<WaveSpec> {
    let tier = defense_tier(defenders);
    // Round the wave total to the nearest enemy and balance rounding with shamblers.
    let scale = |count: usize| (count * (4 + tier) + 3) / 6;
    let mut waves: Vec<_> = FORT_DEFENSE_WAVES[..3 + tier]
        .iter()
        .map(|&wave| {
            let brisks = scale(usize::from(wave.brisks));
            let bloaters = scale(usize::from(wave.bloaters));
            let shooters = scale(usize::from(wave.shooters));
            WaveSpec {
                shamblers: (scale(wave.total_count()) - brisks - bloaters - shooters) as u8,
                brisks: brisks as u8,
                bloaters: bloaters as u8,
                shooters: shooters as u8,
                ..wave
            }
        })
        .collect();
    waves[0].breather_before_ticks = COUNTY_RALLY_TICKS;
    waves
}

fn county_mech_waves(defenders: usize) -> &'static [u8] {
    const WAVES: [&[u8]; 3] = [&[1], &[2, 3], &[3, 4, 5]];
    WAVES[defense_tier(defenders)]
}

fn county_fort_seed(seed: u64, layout: &FortLayout) -> u64 {
    seed ^ pack_chunk_slot_id(layout.origin.x, layout.origin.y, 0)
}

fn is_mech_fort(seed: u64) -> bool {
    mix64(seed ^ 0x434f_554e_5459_464f).is_multiple_of(3)
}

pub(super) fn within_siege_range(focus: Position, origin: Position) -> bool {
    let center = Position::new(origin.x + FORT_SIZE / 2, origin.y + FORT_SIZE / 2);
    (focus.x - center.x).abs().max((focus.y - center.y).abs()) <= SIEGE_RANGE
}

enum FortSite {
    Available {
        layout: FortLayout,
        hailed: bool,
    },
    Defended {
        layout: FortLayout,
        roster: Vec<GroupMemberId>,
    },
    Lost,
}

pub(super) type CountyFortKey = (RegionKey, u8);

struct CountySiege {
    key: CountyFortKey,
    controller: SiegeController,
    roster: Vec<GroupMemberId>,
    dormant: Vec<Monster>,
    nearby: bool,
}

#[derive(Default)]
pub(super) struct CountyForts {
    sites: BTreeMap<CountyFortKey, FortSite>,
    active: Option<CountySiege>,
    conversation: Option<(CountyFortKey, GroupMemberId)>,
    dialogue: FortDialogue,
    last_sync: Option<Position>,
}

impl ActionGame {
    pub(super) fn sync_county_forts(&mut self, focus: Position) {
        if self.is_fort_defense() || self.county_forts.last_sync == Some(focus) {
            return;
        }
        let Stage::County(county) = &mut self.stage else {
            return;
        };
        self.county_forts.last_sync = Some(focus);
        county.activate_scavengers(&self.world, focus, self.tick);
        let sites: Vec<_> = county
            .county_fort_sites()
            .filter(|(key, site)| {
                !self.county_forts.sites.contains_key(key) && focus.distance(site.center()) <= 96
            })
            .collect();
        let mut stamped_layouts = Vec::with_capacity(sites.len());
        for (key, site) in sites {
            let layout =
                FortBlueprint::standard().stamp_county(county, &self.world, site, self.player);
            self.county_forts.sites.insert(
                key,
                FortSite::Available {
                    layout: layout.clone(),
                    hailed: false,
                },
            );
            stamped_layouts.push(layout);
        }
        for layout in &stamped_layouts {
            self.ensure_fort_motorcycle(layout);
        }
    }

    pub(super) fn ensure_fort_motorcycle(&mut self, layout: &FortLayout) {
        const FORT_MOTORCYCLE_RADIUS: f32 = 24.0;
        let center = Vec2::new(layout.center.x as f32, layout.center.y as f32);
        if self.vehicles.has_motorcycle_near(center, FORT_MOTORCYCLE_RADIUS) {
            return;
        }
        let Stage::County(county) = &self.stage else {
            return;
        };
        let ox = layout.origin.x;
        let oy = layout.origin.y;
        // Candidate spots outside each cardinal gate (avoiding gas tanks at (7,-2), (20,7), (11,20), (-2,11)),
        // plus courtyard fallbacks near the north/south gates.
        let candidates = [
            (Position::new(ox + 11, oy - 2), 0.0f32),
            (Position::new(ox + 7, oy + 20), std::f32::consts::PI),
            (Position::new(ox - 2, oy + 7), -std::f32::consts::FRAC_PI_2),
            (Position::new(ox + 20, oy + 11), std::f32::consts::FRAC_PI_2),
            (Position::new(ox + 9, oy - 3), 0.0),
            (Position::new(ox + 9, oy + 21), std::f32::consts::PI),
            (Position::new(ox + 9, oy + 2), 0.0),
            (Position::new(ox + 9, oy + 16), std::f32::consts::PI),
        ];
        for (tile, heading) in candidates {
            if self.world.tile_at(tile).is_none_or(|t| t.water.is_some()) {
                continue;
            }
            if !county.circle_walkable(Vec2::new(tile.x as f32, tile.y as f32), 0, 0.55, false) {
                continue;
            }
            if self
                .prop_anchors
                .iter()
                .any(|prop| prop.tile.floor == 0 && prop.tile.pos().distance(tile) <= 1)
            {
                continue;
            }
            if county
                .caches()
                .iter()
                .any(|cache| cache.pos.floor == 0 && cache.pos.pos().distance(tile) <= 1)
            {
                continue;
            }
            let (z, support, _) = resolve_tile_support(county.as_ref(), Tile3D::from_pos(tile, 0));
            let id = vehicles::fort_vehicle_id(self.seed, layout.origin);
            self.vehicles
                .insert_parked_motorcycle(id, tile, heading, z, support);
            return;
        }
    }

    pub fn fort_dialogue(&self) -> FortDialogue {
        self.county_forts.dialogue
    }

    pub(super) fn finish_fort_dialogue(&mut self) {
        self.county_forts.dialogue = FortDialogue::None;
        self.county_forts.conversation = None;
    }

    pub(super) fn clear_stale_fort_offer(&mut self) {
        let Some((_, speaker)) = self.county_forts.conversation else {
            return;
        };
        let Stage::County(county) = &self.stage else {
            return;
        };
        if self.control_mode() != ControlMode::OnFoot
            || !county.county_talkers().any(|(id, pose)| {
                id == speaker
                    && pose.floor == self.player.floor
                    && pose.position.distance(self.player.position) <= 2.5
            })
        {
            self.finish_fort_dialogue();
        }
    }

    pub(super) fn county_talk_candidate(
        &self,
        radius: f32,
        automatic: bool,
    ) -> Option<(CountyFortKey, GroupMemberId, Tile3D)> {
        if self.fort_dialogue() != FortDialogue::None
            || self.outcome != ActionOutcome::Playing
            || self.control_mode() != ControlMode::OnFoot
            || self.read_open
            || self.county_forts.sites.is_empty()
        {
            return None;
        }
        let Stage::County(county) = &self.stage else {
            return None;
        };
        county
            .county_talkers()
            .filter_map(|(id, pose)| {
                let distance = pose.position.distance(self.player.position);
                if distance > radius || pose.floor != self.player.floor {
                    return None;
                }
                let tile = Tile3D::from_vec2(pose.position, pose.floor);
                let key = if !automatic {
                    self.county_forts
                        .sites
                        .iter()
                        .find_map(|(&key, site)| match site {
                            FortSite::Defended { layout, roster }
                                if layout.near(tile.pos()) && roster.contains(&id) =>
                            {
                                Some(key)
                            }
                            _ => None,
                        })
                } else {
                    None
                };
                let key = key.or_else(|| {
                    if self.county_forts.active.is_some() {
                        return None;
                    }
                    self.county_forts
                        .sites
                        .iter()
                        .filter_map(|(&key, site)| {
                            let FortSite::Available { layout, hailed } = site else {
                                return None;
                            };
                            (layout.near(tile.pos()) && (!automatic || !hailed))
                                .then_some((layout.center.distance(tile.pos()), key))
                        })
                        .min()
                        .map(|(_, key)| key)
                })?;
                let z = resolve_actor_support(county.as_ref(), pose.position, tile.floor).0;
                self.has_line_of_sight_to_point(pose.position.extend(z + 0.85))
                    .then_some((distance, key, id, tile))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)))
            .map(|(_, key, id, tile)| (key, id, tile))
    }

    pub(super) fn hail_from_county_fort(&mut self) {
        if let Some((key, speaker, _)) = self.county_talk_candidate(HAIL_RADIUS, true) {
            self.open_fort_dialogue(key, speaker);
        }
    }

    pub(super) fn open_fort_dialogue(&mut self, key: CountyFortKey, speaker: GroupMemberId) {
        match self.county_forts.sites.get_mut(&key) {
            Some(FortSite::Available { hailed, .. }) => {
                *hailed = true;
                self.county_forts.conversation = Some((key, speaker));
                self.county_forts.dialogue = FortDialogue::Offer;
            }
            Some(FortSite::Defended { .. }) => self.county_forts.dialogue = FortDialogue::Thanks,
            _ => {}
        }
    }

    /// Resolve the pending dialogue. Acceptance commits the scavengers currently near the fort.
    pub fn respond_to_fort_dialogue(&mut self, accept: bool) -> bool {
        let dialogue = self.fort_dialogue();
        let conversation = self.county_forts.conversation;
        self.finish_fort_dialogue();
        if dialogue != FortDialogue::Offer || !accept {
            return dialogue != FortDialogue::None;
        }
        let (Some((key, speaker)), Stage::County(county)) = (conversation, &mut self.stage) else {
            return false;
        };
        let region = key.0;
        let Some(FortSite::Available { layout, .. }) = self.county_forts.sites.get(&key) else {
            return false;
        };
        if self.county_forts.active.is_some()
            || self.outcome != ActionOutcome::Playing
            || !county.county_talkers().any(|(id, pose)| {
                id == speaker
                    && pose.floor == self.player.floor
                    && pose.position.distance(self.player.position) <= 2.5
                    && layout.near(Tile3D::from_vec2(pose.position, pose.floor).pos())
            })
        {
            return false;
        }
        let roster = county.enroll_county_defenders(region, layout);
        if roster.is_empty() {
            return false;
        }
        let config = DefenseConfig {
            fort_min: layout.bounds.0,
            fort_max: layout.bounds.1,
            gates: layout.gates.each_ref().map(|gate| gate.door),
            posts: layout
                .defender_posts
                .iter()
                .cycle()
                .take(roster.len())
                .map(|post| (post.tile, post.facing, post.floor_role))
                .collect(),
            resupply_caches: layout.shared_resupply_cache_ids(),
            breather_active: true,
            rallying: true,
            active_threats: Vec::new(),
        };
        county.set_county_defense(Some((region, config)));
        let seed = county_fort_seed(self.seed, layout);
        let controller = if is_mech_fort(seed) {
            SiegeController::mechs(
                seed,
                county_mech_waves(roster.len()),
                COUNTY_RALLY_TICKS,
                layout,
                county,
            )
        } else {
            SiegeController::new(
                seed,
                county_fort_waves(roster.len()),
                MAX_CONCURRENT_SIEGE_MONSTERS,
                layout,
                county,
            )
        };
        self.county_forts.active = Some(CountySiege {
            key,
            controller,
            roster,
            dormant: Vec::new(),
            nearby: true,
        });
        true
    }

    pub(super) fn county_siege(&self) -> Option<&SiegeController> {
        self.county_forts
            .active
            .as_ref()
            .filter(|siege| siege.nearby)
            .map(|siege| &siege.controller)
    }

    pub(super) fn county_fort_mech_offer(&self) -> bool {
        let Some((key, _)) = self.county_forts.conversation else {
            return false;
        };
        matches!(
            self.county_forts.sites.get(&key),
            Some(FortSite::Available { layout, .. }) if is_mech_fort(county_fort_seed(self.seed, layout))
        )
    }

    pub(super) fn county_defender_counts(&self) -> Option<(u8, u8)> {
        let siege = self.county_forts.active.as_ref()?;
        let Stage::County(county) = &self.stage else {
            return None;
        };
        Some((
            count_byte(county.county_defender_poses(siege.key.0).count()),
            count_byte(siege.roster.len()),
        ))
    }

    pub(super) fn sync_county_siege_presence(&mut self) {
        let focus = self.player_tile().pos();
        let Some(siege) = &mut self.county_forts.active else {
            return;
        };
        let Some(FortSite::Available { layout, .. }) = self.county_forts.sites.get(&siege.key)
        else {
            return;
        };
        let nearby = within_siege_range(focus, layout.origin);
        if nearby != siege.nearby {
            if nearby {
                self.monsters.append(&mut siege.dormant);
            } else {
                siege.dormant.extend(
                    self.monsters
                        .extract_if(.., |monster| siege.controller.contains_member(monster.id)),
                );
            }
            if siege.controller.is_mech_siege() {
                self.mechs.set_siege_paused(!nearby);
            }
            siege.nearby = nearby;
        }
    }

    pub(super) fn step_county_siege(&mut self) {
        let focus = self.player_tile().pos();
        let Stage::County(county) = &mut self.stage else {
            return;
        };
        // A Keep can also collapse outside an active defense.
        for (&key, site) in &mut self.county_forts.sites {
            if self
                .county_forts
                .active
                .as_ref()
                .is_some_and(|siege| siege.key == key)
            {
                continue;
            }
            let layout = match site {
                FortSite::Available { layout, .. } | FortSite::Defended { layout, .. } => layout,
                FortSite::Lost => continue,
            };
            if within_siege_range(focus, layout.origin) && county.fort_keep_collapsed(layout) {
                county.remove_county_fort_supplies(layout);
                *site = FortSite::Lost;
            }
        }

        let Some(siege) = self
            .county_forts
            .active
            .as_mut()
            .filter(|siege| siege.nearby)
        else {
            return;
        };
        let Some(site @ FortSite::Available { .. }) =
            self.county_forts.sites.get_mut(&siege.key)
        else {
            return;
        };
        let FortSite::Available { layout, .. } = site else {
            unreachable!()
        };
        let region = siege.key.0;
        let lost = county.county_defender_poses(region).next().is_none()
            || county.fort_keep_collapsed(layout);
        if !lost {
            siege.controller.step(
                layout,
                county,
                &mut self.monsters,
                &mut self.mechs,
                self.player,
                self.tick,
            );
            if !siege.controller.is_victory() {
                return;
            }
        }

        if siege.controller.is_mech_siege() {
            self.mechs.finish_siege();
        }
        county.release_county_defenders(region);
        county.set_county_defense(None);
        if lost {
            county.remove_county_fort_supplies(layout);
            // The remaining attackers and standing structures stay in the county.
            *site = FortSite::Lost;
            self.county_forts.dialogue = FortDialogue::Lost;
        } else {
            *site = FortSite::Defended {
                layout: layout.clone(),
                roster: std::mem::take(&mut siege.roster),
            };
            self.county_forts.dialogue = FortDialogue::Thanks;
        }
        self.county_forts.active = None;
    }
}

fn count_byte(value: usize) -> u8 {
    value.min(usize::from(u8::MAX)) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::groups::GroupId;

    const APPROACH: Tile3D = Tile3D::new(-19, -83, 0);
    const SECOND_APPROACH: Tile3D = Tile3D::new(-109, 429, 0);
    const SECOND_REGION: RegionKey = RegionKey { x: -1, y: 3 };
    const DISTANT: Tile3D = Tile3D::new(-440, -427, 0);
    const REGION: RegionKey = RegionKey { x: -1, y: -1 };

    fn talking_game() -> ActionGame {
        let mut game = ActionGame::county(42);
        assert_eq!(game.deploy(APPROACH), Some(APPROACH));
        game.step(ActionInput::default());
        assert_eq!(game.fort_dialogue(), FortDialogue::Offer);
        assert!(!game.is_fort_defense());
        game
    }

    fn away_scavenger(game: &ActionGame, id: GroupMemberId) -> (f64, f64) {
        let atlas: serde_json::Value = serde_json::from_str(&game.scavenger_atlas_json()).unwrap();
        let id = id.view_id().unwrap().to_string();
        let member = atlas["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|member| member["id"] == id)
            .unwrap();
        (member["x"].as_f64().unwrap(), member["y"].as_f64().unwrap())
    }

    #[test]
    fn county_fort_rosters_scale_with_the_committed_defenders() {
        for defenders in 1..=6 {
            let infected: Vec<_> = county_fort_waves(defenders)
                .into_iter()
                .map(WaveSpec::total_count)
                .collect();
            let (expected_infected, expected_mechs): (&[usize], &[u8]) = match defenders {
                1..=3 => (&[107, 149, 192], &[1]),
                4 => (&[133, 187, 240, 293], &[2, 3]),
                _ => (&[160, 224, 288, 352, 448], &[3, 4, 5]),
            };
            assert_eq!(infected, expected_infected);
            assert_eq!(county_mech_waves(defenders), expected_mechs);
        }
        let mech_forts = (0..3_000).filter(|&seed| is_mech_fort(seed)).count();
        assert!((900..=1_100).contains(&mech_forts));
    }

    #[test]
    fn county_fort_sites_and_cache_ids_survive_different_stream_orders() {
        let mut first_run = ActionGame::county(42);
        let mut second_run = ActionGame::county(42);
        for (game, order) in [
            (&mut first_run, [APPROACH, SECOND_APPROACH]),
            (&mut second_run, [SECOND_APPROACH, APPROACH]),
        ] {
            for tile in order {
                assert_eq!(game.teleport(tile), Some(tile));
            }
        }
        let site_caches = |game: &ActionGame, region| {
            let FortSite::Available { layout, .. } =
                game.county_forts.sites.get(&(region, 0)).unwrap()
            else {
                panic!("fort not available in {region:?}");
            };
            (
                layout.origin,
                layout
                    .caches
                    .iter()
                    .map(|cache| cache.id)
                    .collect::<Vec<_>>(),
            )
        };
        for region in [REGION, SECOND_REGION] {
            assert_eq!(
                site_caches(&first_run, region),
                site_caches(&second_run, region)
            );
        }
        let (_, first) = site_caches(&first_run, REGION);
        let (_, second) = site_caches(&first_run, SECOND_REGION);
        assert!(first.iter().all(|id| !second.contains(id)));
    }

    #[test]
    fn county_infected_siege_uses_the_committed_roster() {
        let mut game = ActionGame::county(42);
        let approach = Tile3D::new(-109, 430, 0);
        assert_eq!(game.deploy(approach), Some(approach));
        game.step(ActionInput::default());
        assert_eq!(game.fort_dialogue(), FortDialogue::Offer);
        assert_eq!(game.siege_status()[5] & 8, 0);
        assert!(game.respond_to_fort_dialogue(true));

        let waves = county_fort_waves(usize::from(game.fort_defender_counts().1));
        assert_eq!(game.siege_status()[1], waves.len() as u8);
        for _ in 0..COUNTY_RALLY_TICKS {
            game.hurt_iframes = 255;
            game.step(ActionInput::default());
        }
        let siege = game.siege().unwrap();
        assert!(siege.is_active_wave());
        assert!(siege.live_members(&game.monsters) > 0);
        assert_eq!(game.hud().zombie_count, waves[0].total_count());
        assert_eq!(game.hud().zombies_total, waves[0].total_count());
        assert_eq!(game.mechs.siege_threats().count(), 0);
    }

    #[test]
    fn county_fort_hail_decline_rally_pause_and_permanent_overrun() {
        let mut game = talking_game();
        assert_eq!(game.siege_status(), [0, 0, 0, 0, 0, 8]);
        let FortSite::Available { layout, .. } = game.county_forts.sites.get(&(REGION, 0)).unwrap()
        else {
            panic!()
        };
        let layout = layout.clone();
        assert_eq!(layout.origin, Position::new(-26, -80));
        let fort_streetlight_count = |game: &ActionGame| {
            game.light_sources()
                .iter()
                .filter(|light| {
                    light.kind == crate::action::LightKind::Streetlight
                        && layout.streetlights.iter().any(|tile| {
                            light.floor == tile.floor
                                && light.pos == Vec2::new(tile.x as f32, tile.y as f32)
                        })
                })
                .count()
        };
        assert_eq!(fort_streetlight_count(&game), 4);
        assert!(game.respond_to_fort_dialogue(false));
        assert_eq!(game.fort_dialogue(), FortDialogue::None);
        assert!(game.siege().is_none());
        game.step(ActionInput::default());
        assert_eq!(game.hud().interact_prompt, InteractPrompt::Talk);
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        assert_eq!(game.fort_dialogue(), FortDialogue::Offer);

        let collector = GroupMemberId {
            group: GroupId::Scavengers(REGION),
            slot: 1,
        };
        let before = away_scavenger(&game, collector);
        assert!(game.respond_to_fort_dialogue(true));
        let siege = game.county_forts.active.as_ref().unwrap();
        assert!(siege.roster.len() >= 2);
        assert!(!siege.roster.contains(&collector));
        let roster = siege.roster.clone();

        for _ in 0..600 {
            game.hurt_iframes = 255;
            game.step(ActionInput::default());
            if game.siege_status()[5] & 1 != 0 && game.mechs.siege_threats().next().is_some() {
                break;
            }
        }
        let Stage::County(county) = &game.stage else {
            panic!()
        };
        let defender_poses: Vec<_> = county.county_defender_poses(REGION).collect();
        assert!(
            defender_poses.iter().any(|pose| {
                layout.contains(Tile3D::from_vec2(pose.position, pose.floor).pos())
            }),
            "defenders should rally inside, positions: {defender_poses:?}"
        );
        assert_ne!(before, away_scavenger(&game, collector));
        let wave_members = |game: &ActionGame| {
            game.mech_views()
                .into_iter()
                .filter(|mech| mech.id & 15 == 15)
                .collect::<Vec<_>>()
        };
        let mechs = wave_members(&game);
        assert!(!mechs.is_empty());
        assert!(mechs.iter().all(|mech| mech.weapons[0] != mech.weapons[1]));
        let phase = game.siege().unwrap().phase().clone();
        game.teleport(DISTANT).unwrap();
        assert!(game.siege().is_none());
        assert!(game.mechs.siege_threats().next().is_none());
        for _ in 0..10 {
            game.step(ActionInput::default());
        }
        game.teleport(APPROACH).unwrap();
        assert_eq!(game.siege().unwrap().phase(), &phase);
        assert_eq!(wave_members(&game), mechs);

        let intact = Tile3D::new(layout.origin.x + 1, layout.origin.y, 0);
        let breach = Tile3D::new(layout.origin.x + 2, layout.origin.y, 0);
        let sweep = |game: &ActionGame, tile: Tile3D| {
            let from = Vec3::new(
                tile.x as f32,
                tile.y as f32 - 0.45,
                layout.foundation_z + 0.7,
            );
            game.spatial()
                .sphere_cast(from, from + Vec3::new(0.0, 0.9, 0.0), 0.23)
        };
        assert!(sweep(&game, intact).is_some());
        for _ in 0..8 {
            game.damage_tile(breach, DamageKind::RocketBlast);
        }
        assert!(sweep(&game, breach).is_none());

        let Stage::County(county) = &mut game.stage else {
            panic!()
        };
        for id in roster {
            county.damage_scavenger(id, u8::MAX);
        }
        game.step(ActionInput::default());
        assert_eq!(game.fort_dialogue(), FortDialogue::Lost);
        assert!(game.mechs.siege_threats().next().is_none());
        assert!(
            wave_members(&game)
                .iter()
                .map(|mech| (mech.id, mech.weapons))
                .eq(mechs.iter().map(|mech| (mech.id, mech.weapons)))
        );
        assert_eq!(game.outcome(), ActionOutcome::Playing);
        assert!(game.respond_to_fort_dialogue(true));
        game.teleport(DISTANT).unwrap();
        game.teleport(APPROACH).unwrap();
        assert!(matches!(
            game.county_forts.sites.get(&(REGION, 0)),
            Some(FortSite::Lost)
        ));
        assert_eq!(game.stage.tile_kind(intact), TileKind::ExteriorWall);
        assert!(sweep(&game, intact).is_some());
        assert!(sweep(&game, breach).is_none());
        assert_eq!(fort_streetlight_count(&game), 4);
        assert!(!game.has_supply_crate(layout.caches[0].tile));
        for id in [layout.keep_id, layout.perimeter_id] {
            assert!(game.buildings().iter().any(|building| building.id == id));
        }
        assert_eq!(game.fort_dialogue(), FortDialogue::None);
    }

    #[test]
    fn county_fort_victory_is_local_and_thanks_preserve_the_fort() {
        let mut game = talking_game();
        assert!(game.respond_to_fort_dialogue(true));
        let FortSite::Available { layout, .. } = game.county_forts.sites.get(&(REGION, 0)).unwrap()
        else {
            panic!()
        };
        let gate = layout.gates[0].door;
        let cache = layout.caches[0];
        let keep = layout.keep_id;
        let Stage::County(county) = &mut game.stage else {
            panic!()
        };
        assert!(county.take_cache(cache.id).is_some());
        let wave_specs = county_mech_waves(usize::from(game.fort_defender_counts().1));
        assert_eq!(game.siege_status()[1], wave_specs.len() as u8);
        let mut spawned = vec![0; wave_specs.len()];
        for _ in 0..3_000 {
            let Some(siege) = game.siege() else {
                break;
            };
            if siege.is_active_wave() {
                let wave_index = usize::from(siege.current_wave_number()) - 1;
                let hud = game.hud();
                assert_eq!(hud.zombies_total, usize::from(wave_specs[wave_index]));
                assert_eq!(hud.zombie_count, hud.zombies_total - spawned[wave_index]);
                for mech in game
                    .mech_views()
                    .into_iter()
                    .filter(|mech| mech.id & 15 == 15)
                {
                    spawned[wave_index] += 1;
                    game.mechs.hurt(mech.id, u8::MAX, None, game.tick);
                }
            }
            game.hurt_iframes = 255;
            game.step(ActionInput::default());
        }
        assert_eq!(
            spawned,
            wave_specs
                .iter()
                .map(|&count| usize::from(count))
                .collect::<Vec<_>>()
        );
        assert_eq!(game.fort_dialogue(), FortDialogue::Thanks);
        assert_eq!(game.outcome(), ActionOutcome::Playing);
        assert!(game.respond_to_fort_dialogue(false));
        game.teleport(DISTANT).unwrap();
        game.teleport(APPROACH).unwrap();
        assert!(matches!(
            game.county_forts.sites.get(&(REGION, 0)),
            Some(FortSite::Defended { .. })
        ));
        assert!(game.buildings().iter().any(|building| building.id == keep));
        assert!(matches!(game.stage.tile_kind(gate), TileKind::Door { .. }));
        let Stage::County(county) = &mut game.stage else {
            panic!()
        };
        assert!(county.take_cache(cache.id).is_none());
        assert!(game.siege().is_none());
    }
}
