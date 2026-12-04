//! Rigid joints and vertex-colored meshes converted from the supplied V2 GLBs.

use super::{GeometryTag, MaterialFlags, MeshBuffer, VertexMeta, WorldVertex};
use glam::{Mat4, Vec3};
use zombiebox_core::MechWeapon;

pub(crate) const BODY: &[u8] = include_bytes!("../../../../assets/mech/converted/mech_body.zbmech");

pub(crate) const WEAPONS: [(MechWeapon, &[u8]); 4] = [
    (
        MechWeapon::PowerFist,
        include_bytes!("../../../../assets/mech/converted/arm_power_fist.zbmech"),
    ),
    (
        MechWeapon::Gatling,
        include_bytes!("../../../../assets/mech/converted/arm_gatling.zbmech"),
    ),
    (
        MechWeapon::RocketLauncher,
        include_bytes!("../../../../assets/mech/converted/arm_rocket_launcher.zbmech"),
    ),
    (
        MechWeapon::Flamethrower,
        include_bytes!("../../../../assets/mech/converted/arm_flamethrower.zbmech"),
    ),
];

pub(crate) const MAX_JOINTS: usize = 16;

pub(crate) struct Joint {
    pub name: &'static str,
    parent: Option<usize>,
    translation: Vec3,
    pub mesh: MeshBuffer,
}

pub(crate) fn load(mut data: &'static [u8]) -> Vec<Joint> {
    fn read<const N: usize>(data: &mut &[u8]) -> [u8; N] {
        let (head, tail) = data.split_at(N);
        *data = tail;
        head.try_into().unwrap()
    }

    fn point(data: &mut &[u8]) -> Vec3 {
        Vec3::from_array(std::array::from_fn(|_| f32::from_le_bytes(read(data))))
    }

    assert_eq!(read(&mut data), *b"ZBM1");
    let [count] = read(&mut data);
    assert!(usize::from(count) <= MAX_JOINTS);
    let actor_flags = MaterialFlags::ACTOR_MIN_LIGHT | MaterialFlags::CUTAWAY_EXEMPT;
    let joints = (0..count)
        .map(|index| {
            let [name_length] = read(&mut data);
            let (name, tail) = data.split_at(usize::from(name_length));
            data = tail;
            let [parent] = read(&mut data);
            assert!(parent < index || (index == 0 && parent == u8::MAX));
            let translation = point(&mut data);
            let vertices = u32::from_le_bytes(read(&mut data)) as usize;
            let indices = u32::from_le_bytes(read(&mut data)) as usize;
            let mut mesh = MeshBuffer::with_capacity(vertices, indices);
            for _ in 0..vertices {
                let position = point(&mut data);
                let normal = point(&mut data);
                let [r, g, b, unlit] = read(&mut data);
                let flags = if unlit == 0 {
                    actor_flags
                } else {
                    actor_flags | MaterialFlags::UNLIT
                };
                let meta = VertexMeta::DEFAULT
                    .with_tag(GeometryTag::Actor)
                    .with_flags(flags);
                let [r, g, b] = [r, g, b].map(|channel| f32::from(channel) / 255.0);
                mesh.vertices.push(WorldVertex::with_meta(
                    position,
                    normal,
                    [r, g, b, 1.0],
                    meta,
                ));
            }
            mesh.indices
                .extend((0..indices).map(|_| u32::from(u16::from_le_bytes(read(&mut data)))));
            Joint {
                name: std::str::from_utf8(name).unwrap(),
                parent: (index != 0).then_some(usize::from(parent)),
                translation,
                mesh,
            }
        })
        .collect();
    assert!(data.is_empty());
    joints
}

#[derive(Clone, Copy)]
pub(crate) struct Bone {
    parent: Option<usize>,
    translation: Vec3,
}

impl From<&Joint> for Bone {
    fn from(joint: &Joint) -> Self {
        Self {
            parent: joint.parent,
            translation: joint.translation,
        }
    }
}

pub(crate) fn transforms(
    bones: &[Bone],
    root: Mat4,
    rotations: &[Mat4; MAX_JOINTS],
) -> [Mat4; MAX_JOINTS] {
    let mut result = [Mat4::IDENTITY; MAX_JOINTS];
    for (index, bone) in bones.iter().enumerate() {
        let parent = bone.parent.map_or(root, |parent| result[parent]);
        result[index] = parent * Mat4::from_translation(bone.translation) * rotations[index];
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authored_modules_keep_geometry_emission_and_attachment_points() {
        let body = load(BODY);
        let expected = [1848, 2456, 1880, 1844];
        assert_eq!(
            body.iter()
                .map(|joint| joint.mesh.indices.len())
                .sum::<usize>()
                / 3,
            6184
        );
        for ((_, source), expected_triangles) in WEAPONS.into_iter().zip(expected) {
            let arm = load(source);
            assert_eq!(arm[0].name, "arm");
            assert_eq!(
                arm.iter()
                    .map(|joint| joint.mesh.indices.len())
                    .sum::<usize>()
                    / 3,
                expected_triangles
            );
            assert!(arm.iter().any(|joint| {
                joint.name.starts_with("arm_muzzle") || joint.name == "arm_strike"
            }));
            assert!(arm.iter().flat_map(|joint| &joint.mesh.indices).count() > 0);
        }
        let bones: Vec<_> = body.iter().map(Bone::from).collect();
        let bind = transforms(&bones, Mat4::IDENTITY, &[Mat4::IDENTITY; MAX_JOINTS]);
        for (name, x) in [("socket_L", -1.04), ("socket_R", 1.04)] {
            let socket = body.iter().position(|joint| joint.name == name).unwrap();
            let at = bind[socket].transform_point3(Vec3::ZERO);
            assert!(at.abs_diff_eq(Vec3::new(x, 2.19, -0.035), 0.001));
        }
        assert!(
            body.iter()
                .any(|joint| joint.mesh.vertices.iter().any(|vertex| {
                    VertexMeta::unpack(vertex.meta)
                        .flags
                        .contains(MaterialFlags::UNLIT)
                }))
        );
        assert!(body.iter().all(|joint| {
            joint
                .mesh
                .indices
                .iter()
                .all(|&index| (index as usize) < joint.mesh.vertices.len())
        }));
    }
}
