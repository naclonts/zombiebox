//! Shared NPC prototypes plus authored survivor and weapon meshes.
use super::{
    FaceMask, GeometryTag, MaterialFlags, MeshBuffer, MeshBuilder, VertexMeta, emit_cuboid,
    survivor::{SurvivorNode, survivor_mesh},
    weapons::{WeaponModel, weapon_mesh, weapon_nodes},
};
use glam::{Mat4, Vec3};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ActorPart {
    Body,
    Head,
    Limb,
    Sac,
    Axe,
    Pistol,
    Shotgun,
    RocketLauncher,
    Flamethrower,
    BoltLauncher,
    ZombieBody,
    ZombieHead,
    ZombieArmL,
    ZombieArmR,
    ZombieLegL,
    ZombieLegR,
    Survivor(SurvivorNode),
    AssaultRifle,
}

const SURVIVOR_RENDER_NODES: [SurvivorNode; 15] = [
    SurvivorNode::Pelvis,
    SurvivorNode::Torso,
    SurvivorNode::Head,
    SurvivorNode::UpperArmL,
    SurvivorNode::ForearmL,
    SurvivorNode::HandL,
    SurvivorNode::ThighL,
    SurvivorNode::ShinL,
    SurvivorNode::FootL,
    SurvivorNode::UpperArmR,
    SurvivorNode::ForearmR,
    SurvivorNode::HandR,
    SurvivorNode::ThighR,
    SurvivorNode::ShinR,
    SurvivorNode::FootR,
];
const ACTOR_PARTS: [ActorPart; 22] = [
    ActorPart::Body,
    ActorPart::Survivor(SurvivorNode::Pelvis),
    ActorPart::Survivor(SurvivorNode::Torso),
    ActorPart::Survivor(SurvivorNode::Head),
    ActorPart::Survivor(SurvivorNode::UpperArmL),
    ActorPart::Survivor(SurvivorNode::ForearmL),
    ActorPart::Survivor(SurvivorNode::HandL),
    ActorPart::Survivor(SurvivorNode::ThighL),
    ActorPart::Survivor(SurvivorNode::ShinL),
    ActorPart::Survivor(SurvivorNode::FootL),
    ActorPart::Survivor(SurvivorNode::UpperArmR),
    ActorPart::Survivor(SurvivorNode::ForearmR),
    ActorPart::Survivor(SurvivorNode::HandR),
    ActorPart::Survivor(SurvivorNode::ThighR),
    ActorPart::Survivor(SurvivorNode::ShinR),
    ActorPart::Survivor(SurvivorNode::FootR),
    ActorPart::Axe,
    ActorPart::Pistol,
    ActorPart::Shotgun,
    ActorPart::RocketLauncher,
    ActorPart::Flamethrower,
    ActorPart::AssaultRifle,
];
impl ActorPart {
    pub const MESH_PARTS: [Self; 22] = ACTOR_PARTS;
    pub const MESH_COUNT: usize = Self::MESH_PARTS.len();
    #[must_use]
    pub fn mesh_index(self) -> usize {
        // Shooter infected carry the same authored rifle as the survivor, so
        // share that prototype instead of registering a duplicate mesh.
        if self == Self::BoltLauncher {
            return Self::AssaultRifle.mesh_index();
        }
        Self::MESH_PARTS
            .iter()
            .position(|p| *p == self)
            .unwrap_or(0)
    }

    /// Authored weapon-local `socket_muzzle` position (+Y up, +Z bore forward, primary grip at origin).
    #[must_use]
    pub fn muzzle_local(self) -> Option<Vec3> {
        match self {
            Self::Pistol => {
                super::weapons::weapon_socket_translation(WeaponModel::Pistol, "socket_muzzle")
                    .map(Vec3::from_array)
            }
            Self::Shotgun => {
                super::weapons::weapon_socket_translation(WeaponModel::Shotgun, "socket_muzzle")
                    .map(Vec3::from_array)
            }
            Self::RocketLauncher => super::weapons::weapon_socket_translation(
                WeaponModel::RocketLauncher,
                "socket_muzzle",
            )
            .map(Vec3::from_array),
            Self::AssaultRifle | Self::BoltLauncher => Some(Vec3::new(0.0, 0.120, 0.564)),
            Self::Flamethrower => Some(Vec3::new(0.0, 0.082, 0.501)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ActorMeshLibrary {
    unit: MeshBuffer,
    survivor: Vec<(SurvivorNode, MeshBuffer)>,
    weapons: Vec<(ActorPart, MeshBuffer)>,
}
impl Default for ActorMeshLibrary {
    fn default() -> Self {
        Self::new()
    }
}
impl ActorMeshLibrary {
    #[must_use]
    pub fn new() -> Self {
        let mut b = MeshBuilder::new();
        emit_cuboid(
            &mut b,
            Vec3::ZERO,
            Vec3::splat(0.5),
            FaceMask::ALL,
            [1.0; 4],
            VertexMeta::DEFAULT
                .with_tag(GeometryTag::Actor)
                .with_flags(MaterialFlags::ACTOR_MIN_LIGHT | MaterialFlags::CUTAWAY_EXEMPT),
        );
        let survivor = SURVIVOR_RENDER_NODES
            .into_iter()
            .filter_map(|n| survivor_mesh(n).map(|m| (n, m)))
            .collect();
        let mut weapons: Vec<_> = [
            (WeaponModel::Axe, ActorPart::Axe),
            (WeaponModel::Pistol, ActorPart::Pistol),
            (WeaponModel::Shotgun, ActorPart::Shotgun),
            (WeaponModel::RocketLauncher, ActorPart::RocketLauncher),
        ]
        .into_iter()
        .map(|(model, part)| {
            let mut mesh = MeshBuffer::new();
            let mut transforms = std::collections::BTreeMap::<&str, Mat4>::new();
            for node in weapon_nodes(model) {
                let local = Mat4::from_translation(Vec3::from_array(node.translation));
                let transform = node
                    .parent
                    .and_then(|parent| transforms.get(parent).copied())
                    .map_or(local, |parent| parent * local);
                transforms.insert(node.name, transform);
                if node.has_mesh
                    && let Some(part_mesh) = weapon_mesh(model, node.name)
                {
                    mesh.append_transformed(&part_mesh, transform);
                }
            }
            (part, mesh)
        })
        .collect();
        weapons.push((ActorPart::Flamethrower, flame_tool_mesh()));
        weapons.push((ActorPart::AssaultRifle, rifle_mesh()));
        Self {
            unit: b.build(),
            survivor,
            weapons,
        }
    }
    #[must_use]
    pub fn mesh(&self, part: ActorPart) -> &MeshBuffer {
        match part {
            ActorPart::Survivor(n) => self
                .survivor
                .iter()
                .find(|(node, _)| *node == n)
                .map(|(_, m)| m)
                .unwrap_or(&self.unit),
            ActorPart::Axe
            | ActorPart::Flamethrower
            | ActorPart::Pistol
            | ActorPart::Shotgun
            | ActorPart::RocketLauncher
            | ActorPart::AssaultRifle => self
                .weapons
                .iter()
                .find(|(p, _)| *p == part)
                .map(|(_, m)| m)
                .unwrap_or(&self.unit),
            // Shooter infected reuse the survivor's assault-rifle prototype.
            ActorPart::BoltLauncher => self
                .weapons
                .iter()
                .find(|(p, _)| *p == ActorPart::AssaultRifle)
                .map(|(_, m)| m)
                .unwrap_or(&self.unit),
            _ => &self.unit,
        }
    }
}

fn rifle_mesh() -> MeshBuffer {
    weapon_stream(include_bytes!(
        "../../../../assets/assault_rifle/assault_rifle.zbweapon"
    ))
}

fn flame_tool_mesh() -> MeshBuffer {
    // Flattened triangles from the supplied GLB; the asset uses +Y up, +Z forward,
    // and the primary hand socket at the origin, just like the other weapons.
    const DATA: &[u8] = include_bytes!("../../../../assets/flamethrower/flamethrower.zbweapon");
    weapon_stream(DATA)
}

fn weapon_stream(data: &[u8]) -> MeshBuffer {
    let meta = VertexMeta::DEFAULT
        .with_tag(GeometryTag::Actor)
        .with_flags(MaterialFlags::ACTOR_MIN_LIGHT | MaterialFlags::CUTAWAY_EXEMPT);
    let mut b = MeshBuilder::new();
    for tri in data.chunks_exact(48) {
        let vertex = |i: usize| {
            let p = &tri[i * 16..i * 16 + 16];
            let f = |offset| f32::from_le_bytes(p[offset..offset + 4].try_into().unwrap());
            (
                Vec3::new(f(0), f(4), f(8)),
                [
                    p[12] as f32 / 255.0,
                    p[13] as f32 / 255.0,
                    p[14] as f32 / 255.0,
                    p[15] as f32 / 255.0,
                ],
            )
        };
        let (a, color) = vertex(0);
        let (c, _) = vertex(1);
        let (d, _) = vertex(2);
        b.push_triangle(a, c, d, color, meta);
    }
    b.build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authored_survivor_and_gameplay_weapon_prototypes_are_registered() {
        let library = ActorMeshLibrary::new();
        let unit_vertex_count = library.mesh(ActorPart::Body).vertices.len();
        for node in SURVIVOR_RENDER_NODES {
            let mesh = library.mesh(ActorPart::Survivor(node));
            assert!(
                mesh.vertices.len() > unit_vertex_count,
                "{} fell back to the cuboid",
                node.name()
            );
            assert!(mesh.validate().is_ok(), "{}", node.name());
        }
        for part in [
            ActorPart::Axe,
            ActorPart::Pistol,
            ActorPart::Shotgun,
            ActorPart::RocketLauncher,
            ActorPart::Flamethrower,
            ActorPart::AssaultRifle,
        ] {
            let mesh = library.mesh(part);
            assert!(
                mesh.vertices.len() > unit_vertex_count,
                "{part:?} fell back to the cuboid"
            );
            assert!(mesh.validate().is_ok(), "{part:?}");
        }
        let rifle = library.mesh(ActorPart::AssaultRifle);
        let shooter_rifle = library.mesh(ActorPart::BoltLauncher);
        assert_eq!(shooter_rifle.vertices.len(), rifle.vertices.len());
        assert!(
            shooter_rifle.vertices.len() > unit_vertex_count,
            "BoltLauncher fell back to the cuboid"
        );
        assert!(shooter_rifle.validate().is_ok(), "BoltLauncher");
        assert_eq!(
            ActorPart::BoltLauncher.mesh_index(),
            ActorPart::AssaultRifle.mesh_index()
        );
        assert_eq!(ActorPart::MESH_PARTS.len(), ActorPart::MESH_COUNT);
        assert_eq!(
            ActorPart::MESH_PARTS
                .iter()
                .map(|part| part.mesh_index())
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            ActorPart::MESH_COUNT
        );
    }
}
