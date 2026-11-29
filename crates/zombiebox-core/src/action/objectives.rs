use serde::Deserialize;

use super::{Monster, MonsterId, ObjectiveKind, Pose, PropAnchor, Tile3D};

#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ObjectiveDef {
    ReadThenReach {
        clue: String,
        destination: String,
        radius_tiles: f32,
    },
    ResolveGroup {
        group: String,
    },
}

pub(super) enum Objective {
    ReadThenReach {
        directory: u64,
        destination: Tile3D,
        radius_tiles: f32,
        clue_known: bool,
    },
    ResolveGroup(Vec<MonsterId>),
}

impl ObjectiveDef {
    pub fn bind(
        &self,
        fixtures: &[(&str, PropAnchor)],
        group_export: &str,
        members: &[Monster],
    ) -> Result<Objective, String> {
        let fixture = |key: &str| {
            let mut matches = fixtures.iter().filter(|(export, _)| *export == key);
            match (matches.next(), matches.next()) {
                (Some((_, anchor)), None) => Ok(*anchor),
                _ => Err(format!("expected one fixture export named {key}")),
            }
        };
        match self {
            Self::ReadThenReach {
                clue,
                destination,
                radius_tiles,
            } => {
                if !radius_tiles.is_finite() || *radius_tiles <= 0.0 {
                    return Err(format!("invalid rendezvous radius {radius_tiles}"));
                }
                Ok(Objective::ReadThenReach {
                    directory: fixture(clue)?.anchor_uid,
                    destination: fixture(destination)?.tile,
                    radius_tiles: *radius_tiles,
                    clue_known: false,
                })
            }
            Self::ResolveGroup { group } if group == group_export && !members.is_empty() => Ok(
                Objective::ResolveGroup(members.iter().map(|m| m.id).collect()),
            ),
            Self::ResolveGroup { group } => Err(format!("missing or empty group {group}")),
        }
    }
}

impl Objective {
    pub fn read(&mut self, uid: u64) {
        if let Self::ReadThenReach {
            directory,
            clue_known,
            ..
        } = self
            && *directory == uid
        {
            *clue_known = true;
        }
    }

    pub fn settled(
        &mut self,
        player: Pose,
        monsters: &[Monster],
        destroyed: impl Fn(u64) -> bool,
    ) -> bool {
        match self {
            Self::ReadThenReach {
                directory,
                destination,
                radius_tiles,
                clue_known,
            } => {
                *clue_known |= destroyed(*directory);
                *clue_known
                    && player.floor == destination.floor
                    && player.position.distance(destination.center()) <= *radius_tiles
            }
            Self::ResolveGroup(members) => !monsters.iter().any(|m| members.contains(&m.id)),
        }
    }

    pub fn hud(&self) -> ObjectiveKind {
        match self {
            Self::ReadThenReach {
                clue_known: true, ..
            } => ObjectiveKind::ReachStation,
            Self::ReadThenReach { .. } => ObjectiveKind::ReadDirectory,
            Self::ResolveGroup(_) => ObjectiveKind::ClearBlock,
        }
    }
}
