//! Bundled CC BY Spot model, split at the four hip and knee joints.
use super::{GeometryTag, MaterialFlags, MeshBuffer, VertexMeta, WorldVertex};
use glam::{Mat4, Vec3};

pub const PARTS: usize = 9;
/// Uniform visual scale applied to the normalized asset (30% smaller).
/// Kept in sync with the robot's collision shape in the core action module.
pub const SCALE: f32 = 0.7;
const DATA: &[u8] = include_bytes!("../../../../assets/spot/spot-lod1.zbsp");

pub struct SpotMeshes {
    pub meshes: [MeshBuffer; PARTS],
    pub pivots: [Vec3; PARTS],
    pub feet: [Vec<Vec3>; 4],
}

impl SpotMeshes {
    pub fn load() -> Self {
        assert_eq!(&DATA[..4], b"SPOT");
        let mut at = 4;
        let mut pivots = [Vec3::ZERO; PARTS];
        let meshes = std::array::from_fn(|part| {
            let read_u32 = |at: &mut usize| {
                let v = u32::from_le_bytes(DATA[*at..*at + 4].try_into().unwrap());
                *at += 4;
                v
            };
            let read_f32 = |at: &mut usize| f32::from_bits(read_u32(at));
            let count = read_u32(&mut at) as usize;
            let indices = read_u32(&mut at) as usize;
            pivots[part] = Vec3::new(read_f32(&mut at), read_f32(&mut at), read_f32(&mut at));
            let mut mesh = MeshBuffer::with_capacity(count, indices);
            let meta = VertexMeta::DEFAULT
                .with_tag(GeometryTag::Actor)
                .with_flags(MaterialFlags::ACTOR_MIN_LIGHT);
            for _ in 0..count {
                let pos = Vec3::new(read_f32(&mut at), read_f32(&mut at), read_f32(&mut at));
                let normal = Vec3::new(read_f32(&mut at), read_f32(&mut at), read_f32(&mut at));
                let color = std::array::from_fn(|_| read_f32(&mut at));
                mesh.vertices
                    .push(WorldVertex::with_meta(pos, normal, color, meta));
            }
            for _ in 0..indices {
                mesh.indices.push(read_u32(&mut at));
            }
            mesh
        });
        assert_eq!(at, DATA.len());
        let feet = std::array::from_fn(|leg| {
            meshes[2 + leg * 2]
                .vertices
                .iter()
                .map(|v| Vec3::from_array(v.position))
                .collect()
        });
        Self {
            meshes,
            pivots,
            feet,
        }
    }
}

/// A diagonal trot. Lower legs inherit hip swing and bend with the stride.
pub fn transforms(
    root: Mat4,
    pivots: &[Vec3; PARTS],
    feet: &[Vec<Vec3>; 4],
    phase: f32,
    movement: f32,
) -> [Mat4; PARTS] {
    let mut result = [Mat4::IDENTITY; PARTS];
    let amount = movement.clamp(0.0, 1.0);
    for leg in 0..4 {
        let hip = 1 + leg * 2;
        let knee = hip + 1;
        let stride = (phase
            + if leg == 0 || leg == 3 {
                0.0
            } else {
                std::f32::consts::PI
            })
        .sin();
        let hip_matrix =
            Mat4::from_translation(pivots[hip]) * Mat4::from_rotation_x(stride * 0.30 * amount);
        result[hip] = hip_matrix;
        result[knee] = hip_matrix
            * Mat4::from_translation(pivots[knee] - pivots[hip])
            * Mat4::from_rotation_x((-stride).max(0.0) * 0.38 * amount);
    }
    // Keep the lowest foot on the support plane as the articulated legs swing.
    let lowest = (0..4)
        .flat_map(|leg| {
            let transform = result[2 + leg * 2];
            feet[leg]
                .iter()
                .map(move |point| transform.transform_point3(*point).y)
        })
        .fold(f32::INFINITY, f32::min);
    if lowest.is_finite() {
        let correction = Mat4::from_translation(Vec3::Y * (-lowest).clamp(-0.12, 0.12));
        for transform in &mut result {
            *transform = root * correction * *transform;
        }
    } else {
        for transform in &mut result {
            *transform = root * *transform;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bundled_parts_are_finite_and_animated() {
        let spot = SpotMeshes::load();
        for mesh in &spot.meshes {
            assert!(!mesh.is_empty());
            assert!(mesh.vertices.iter().all(|v| {
                v.position
                    .iter()
                    .chain(v.normal.iter())
                    .all(|x| x.is_finite())
            }));
            assert!(
                mesh.indices
                    .iter()
                    .all(|i| (*i as usize) < mesh.vertices.len())
            );
        }
        let idle = transforms(Mat4::IDENTITY, &spot.pivots, &spot.feet, 1.0, 0.0);
        let moving = transforms(Mat4::IDENTITY, &spot.pivots, &spot.feet, 1.0, 1.0);
        assert_ne!(idle[1], moving[1]);
        assert_ne!(moving[1], moving[3]);
        for phase in (0..24).map(|i| i as f32 * std::f32::consts::TAU / 24.0) {
            let pose = transforms(Mat4::IDENTITY, &spot.pivots, &spot.feet, phase, 1.0);
            let lowest = (0..4)
                .flat_map(|leg| {
                    spot.feet[leg]
                        .iter()
                        .map(move |point| pose[2 + leg * 2].transform_point3(*point).y)
                })
                .fold(f32::INFINITY, f32::min);
            assert!(
                lowest.abs() < 0.001,
                "foot contact at phase {phase}: {lowest}"
            );
        }
    }
}
