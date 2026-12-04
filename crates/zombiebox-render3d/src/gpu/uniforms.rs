//! Scene lighting, point lights, and upscale uniform payloads (`T03`).

use bytemuck::{Pod, Zeroable};
use glam::Vec3;

pub const MAX_POINT_LIGHTS: usize = 32;

/// Bitflags in `SceneLightingUniforms::counts_and_flags[1]`.
pub mod shading_flags {
    /// Enables 4x4 ordered Bayer screen-door dissolve using per-instance opacity (`T03`/`T07`/`T09`).
    pub const ENABLE_BAYER_DITHER: u32 = 1 << 0;
    /// Enables lower-floor dimming when `vertex.floor < active_floor` (`T07`, off by default in `T03`).
    pub const ENABLE_LOWER_FLOOR_DIM: u32 = 1 << 1;
    pub const ENABLE_WORLD_VISIBILITY: u32 = 1 << 2;
    /// Keep ceilings and walls intact when the camera is inside the world.
    pub const KEEP_INTERIORS: u32 = 1 << 3;
    /// Enables the procedural clear daytime sky and sun disc.
    pub const CLEAR_DAY_SKY: u32 = 1 << 4;
    pub const SUN_SHADOW: u32 = 1 << 5;
}

/// 32-byte point light (streetlamp, porch lamp, survivor halo, muzzle/explosion flash).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct PointLightGpu {
    /// `xyz` = position in renderer `(X, Y, Z)` space, `w` = falloff radius (`> 0.0`).
    pub pos_and_radius: [f32; 4],
    /// `rgb` = light color * intensity, `w` = floor index (`< 0.0` affects all floors).
    pub color_and_floor: [f32; 4],
}

impl PointLightGpu {
    #[must_use]
    pub fn new(render_pos: Vec3, radius: f32, color_rgb: [f32; 3], intensity: f32) -> Self {
        Self {
            pos_and_radius: [render_pos.x, render_pos.y, render_pos.z, radius.max(0.01)],
            color_and_floor: [
                color_rgb[0] * intensity,
                color_rgb[1] * intensity,
                color_rgb[2] * intensity,
                -1.0,
            ],
        }
    }
}

/// Scene lighting & atmosphere uniform buffer (`@group(0) @binding(1)`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct SceneLightingUniforms {
    /// `rgb` = hemisphere sky (`+Y`) ambient, `w` = indoor ambient scale (`0.60`).
    pub sky_ambient: [f32; 4],
    /// `rgb` = hemisphere ground (`-Y`) bounce ambient, `w` = actor min-light blend (`1.0`).
    pub ground_ambient: [f32; 4],
    /// `xyz` = unit vector TOWARD directional sun/moon in renderer `+Y`-up space, `w` = intensity.
    pub sun_dir_and_intensity: [f32; 4],
    /// `rgb` = directional sun/moon color, `w` = half-Lambert wrap (`0.15` for readable retro shadows).
    pub sun_color: [f32; 4],
    /// `rgb` = hidden-room shroud color (`[34, 38, 48] / 255`), `w` = lower-floor dim (`0.62`).
    pub shroud_and_dim: [f32; 4],
    /// `rgb` = horizon/clear background color (`[18, 20, 30] / 255`), `w` = linear fog density (`0.0` = off).
    pub fog_color_and_density: [f32; 4],
    /// `[point_light_count, shading_flags, active_floor_u32, _pad]`.
    pub counts_and_flags: [u32; 4],
    pub point_lights: [PointLightGpu; MAX_POINT_LIGHTS],
    pub visibility_grid: [i32; 4],
    pub player_position: [f32; 4],
}

impl Default for SceneLightingUniforms {
    fn default() -> Self {
        Self::dusk_default()
    }
}

impl SceneLightingUniforms {
    #[must_use]
    pub fn dusk_default() -> Self {
        let sun_dir = Vec3::new(-0.45, 0.78, 0.43).normalize();
        Self {
            sky_ambient: [0.46, 0.52, 0.64, 0.60],
            ground_ambient: [0.22, 0.24, 0.30, 1.0],
            sun_dir_and_intensity: [sun_dir.x, sun_dir.y, sun_dir.z, 0.62],
            sun_color: [0.96, 0.88, 0.80, 0.15],
            shroud_and_dim: [34.0 / 255.0, 38.0 / 255.0, 48.0 / 255.0, 0.62],
            fog_color_and_density: [18.0 / 255.0, 20.0 / 255.0, 30.0 / 255.0, 0.0],
            counts_and_flags: [0, shading_flags::ENABLE_BAYER_DITHER, 0, 0],
            point_lights: [PointLightGpu::default(); MAX_POINT_LIGHTS],
            visibility_grid: [0; 4],
            player_position: [0.0; 4],
        }
    }

    #[must_use]
    pub fn unlit_test() -> Self {
        Self {
            sky_ambient: [1.0, 1.0, 1.0, 1.0],
            ground_ambient: [1.0, 1.0, 1.0, 1.0],
            sun_dir_and_intensity: [0.0, 1.0, 0.0, 0.0],
            sun_color: [0.0, 0.0, 0.0, 0.0],
            shroud_and_dim: [0.0, 0.0, 0.0, 1.0],
            fog_color_and_density: [18.0 / 255.0, 20.0 / 255.0, 30.0 / 255.0, 0.0],
            counts_and_flags: [0, 0, 0, 0],
            point_lights: [PointLightGpu::default(); MAX_POINT_LIGHTS],
            visibility_grid: [0; 4],
            player_position: [0.0; 4],
        }
    }

    #[must_use]
    pub fn for_scene(scene: &crate::scene::DynamicSceneState, camera: &crate::CameraFrame) -> Self {
        use crate::coords::sim_to_render_point;
        use zombiebox_core::LightKind;

        let mut result = Self::dusk_default();
        let mut lamp_scale = 1.0;
        if scene.clear_day {
            use zombiebox_core::WeatherKind;
            let env = scene.environment;
            let [east, south, up] = env.sun_direction;
            let sun = Vec3::new(east, up, south).normalize_or_zero();
            let smooth = |x: f32| {
                let x = x.clamp(0.0, 1.0);
                x * x * (3.0 - 2.0 * x)
            };
            let daylight = smooth((up + 0.12) / 0.32);
            let direct = smooth(up / 0.20);
            let profile = |kind| match kind {
                WeatherKind::Sunny => (0.0, 0.0),
                WeatherKind::PartlyCloudy => (0.45, 0.001),
                WeatherKind::LightRain => (0.75, 0.008),
                WeatherKind::HeavyRain => (0.95, 0.024),
                WeatherKind::Fog => (0.9, 0.055),
                WeatherKind::Snow => (0.85, 0.018),
            };
            let (old_cloud, old_fog) = profile(env.atmosphere.previous);
            let (new_cloud, new_fog) = profile(env.atmosphere.current);
            let blend = env.atmosphere.amount;
            let cloud = old_cloud + (new_cloud - old_cloud) * blend;
            let fog = old_fog + (new_fog - old_fog) * blend;
            let sky = 0.48 + daylight * 0.14;
            result.sky_ambient = [sky * 0.88, sky * 0.96, sky * 1.10, 0.78];
            result.ground_ambient = [
                0.29 + daylight * 0.05,
                0.31 + daylight * 0.06,
                0.34 + daylight * 0.02,
                1.0,
            ];
            result.sun_dir_and_intensity = [sun.x, sun.y, sun.z, direct * (0.92 - cloud * 0.55)];
            result.sun_color = [1.0, 0.68 + 0.23 * direct, 0.48 + 0.28 * direct, 0.10];
            let day_fog = [
                0.57 + cloud * 0.10,
                0.76 - cloud * 0.08,
                0.91 - cloud * 0.18,
            ];
            result.fog_color_and_density = [
                day_fog[0] * daylight + 0.10 * (1.0 - daylight),
                day_fog[1] * daylight + 0.12 * (1.0 - daylight),
                day_fog[2] * daylight + 0.17 * (1.0 - daylight),
                fog,
            ];
            // Sky shader reads cloud and daylight from unused uniform channels.
            result.shroud_and_dim[3] = 0.62;
            result.counts_and_flags[3] =
                ((cloud * 255.0) as u32) | (((daylight * 255.0) as u32) << 8);
            result.counts_and_flags[1] |= shading_flags::CLEAR_DAY_SKY;
            if up > 0.04 && cloud < 0.9 {
                result.counts_and_flags[1] |= shading_flags::SUN_SHADOW;
            }
            lamp_scale = 1.0 - daylight;
        } else if scene.environment.lighting
            == zombiebox_core::EnvironmentLighting::AuthoredDaylight
        {
            let sun = Vec3::new(-0.621, 0.391, 0.681).normalize();
            result.sky_ambient = [0.58, 0.70, 0.86, 0.78];
            result.ground_ambient = [0.34, 0.37, 0.36, 1.0];
            result.sun_dir_and_intensity = [sun.x, sun.y, sun.z, 0.92];
            result.sun_color = [1.0, 0.91, 0.76, 0.10];
            result.fog_color_and_density = [0.57, 0.76, 0.91, 0.0];
            result.counts_and_flags[3] = 255 << 8;
            result.counts_and_flags[1] |= shading_flags::CLEAR_DAY_SKY | shading_flags::SUN_SHADOW;
            lamp_scale = 0.0;
        } else {
            let daylight = 1.0 - scene.dusk_level.clamp(0.0, 1.0);
            result.sun_dir_and_intensity[3] += daylight * 0.18;
        }
        let grid = &scene.local_visibility;
        result.visibility_grid = [
            grid.origin.x,
            grid.origin.y,
            grid.side as i32,
            i32::from(grid.floor_count),
        ];
        result.player_position = sim_to_render_point(scene.player.foot_pos)
            .extend(1.0)
            .to_array();
        result.counts_and_flags[1] |=
            shading_flags::ENABLE_WORLD_VISIBILITY | shading_flags::ENABLE_LOWER_FLOOR_DIM;
        if matches!(
            camera.mode,
            crate::CameraMode::Chase | crate::CameraMode::FirstPerson
        ) {
            result.counts_and_flags[1] |= shading_flags::KEEP_INTERIORS;
        }
        result.counts_and_flags[2] = u32::from(scene.active_floor);
        let mut candidates = Vec::with_capacity(scene.lights.len() + scene.dynamic_flashes.len());
        for light in &scene.lights {
            let outdoor_lamp = matches!(light.view.kind, LightKind::Streetlight | LightKind::Porch);
            if !light.view.active || (outdoor_lamp && lamp_scale == 0.0) {
                continue;
            }
            let color = match light.view.kind {
                LightKind::Streetlight => [1.0, 0.79, 0.49],
                LightKind::Porch => [1.0, 0.69, 0.40],
                LightKind::Cache => [0.62, 0.91, 0.71],
            };
            let mut point = PointLightGpu::new(
                sim_to_render_point(light.position),
                light.view.radius,
                color,
                f32::from(light.view.intensity) / 72.0
                    * if outdoor_lamp { lamp_scale } else { 1.0 },
            );
            if light.view.kind != LightKind::Streetlight {
                point.color_and_floor[3] = f32::from(light.view.floor);
            }
            candidates.push(point);
        }
        for flash in &scene.dynamic_flashes {
            let mut point = PointLightGpu::new(
                sim_to_render_point(flash.position),
                flash.radius,
                [1.0, 0.66, 0.35],
                f32::from(flash.intensity) / 60.0,
            );
            point.color_and_floor[3] = f32::from(flash.floor);
            candidates.push(point);
        }
        let score = |light: &PointLightGpu| {
            let [x, y, z, radius] = light.pos_and_radius;
            let position = Vec3::new(x, y, z);
            let distance = camera.focus.distance(position);
            let luminance = light.color_and_floor[0].max(light.color_and_floor[1]);
            luminance * radius / (1.0 + distance)
        };
        candidates.retain(|light| {
            let [x, y, z, radius] = light.pos_and_radius;
            camera.focus.distance_squared(Vec3::new(x, y, z)) <= (18.0 + radius).powi(2)
        });
        candidates.sort_by(|a, b| score(b).total_cmp(&score(a)));
        candidates.truncate(MAX_POINT_LIGHTS);

        // Allocate up to 6 leftover slots to spatially spaced visible heated tiles above
        // MIN_REACTIVE_HEAT so hot ground subtly warms nearby surfaces without ever starving
        // static lights or dynamic weapon/blast flashes.
        const MAX_HEATED_POINT_LIGHTS: usize = 6;
        const HEATED_LIGHT_MIN_SPACING_SQ: f32 = 2.5 * 2.5;
        let remaining_slots = MAX_POINT_LIGHTS
            .saturating_sub(candidates.len())
            .min(MAX_HEATED_POINT_LIGHTS);
        if remaining_slots > 0 && !scene.heated.is_empty() {
            use zombiebox_core::{ELEMENT_MAX_VALUE, MIN_REACTIVE_HEAT, TileVisibility};
            let mut heated_candidates = Vec::new();
            for heated in &scene.heated {
                if heated.heat <= MIN_REACTIVE_HEAT
                    || scene.local_visibility.visibility_at(heated.tile) != TileVisibility::Visible
                {
                    continue;
                }
                let hot_t = ((heated.heat.min(ELEMENT_MAX_VALUE) - MIN_REACTIVE_HEAT) as f32
                    / (ELEMENT_MAX_VALUE - MIN_REACTIVE_HEAT) as f32)
                    .clamp(0.0, 1.0);
                let curve = hot_t.powf(0.75);
                let radius = 3.6 * curve;
                let intensity = 0.65 * curve;
                if radius <= 0.02 || intensity <= 0.005 {
                    continue;
                }
                let render_pos = sim_to_render_point(heated.position) + Vec3::Y * 0.35;
                if camera.focus.distance_squared(render_pos) > (18.0 + radius).powi(2) {
                    continue;
                }
                let color = [1.0, 0.44 + 0.18 * curve, 0.10 + 0.06 * curve];
                let mut point = PointLightGpu::new(render_pos, radius, color, intensity);
                point.color_and_floor[3] = f32::from(heated.tile.floor);
                heated_candidates.push(point);
            }
            heated_candidates.sort_by(|a, b| score(b).total_cmp(&score(a)));
            let mut chosen: Vec<PointLightGpu> = Vec::with_capacity(remaining_slots);
            for light in heated_candidates {
                if chosen.len() >= remaining_slots {
                    break;
                }
                let pos = Vec3::new(
                    light.pos_and_radius[0],
                    light.pos_and_radius[1],
                    light.pos_and_radius[2],
                );
                let floor = light.color_and_floor[3];
                let too_close = chosen.iter().any(|existing| {
                    if (existing.color_and_floor[3] - floor).abs() > 0.5 {
                        return false;
                    }
                    let epos = Vec3::new(
                        existing.pos_and_radius[0],
                        existing.pos_and_radius[1],
                        existing.pos_and_radius[2],
                    );
                    pos.distance_squared(epos) < HEATED_LIGHT_MIN_SPACING_SQ
                });
                if !too_close {
                    chosen.push(light);
                }
            }
            candidates.extend(chosen);
        }

        result.set_point_lights(&candidates);
        result
    }

    /// Translate spatial inputs into the same snapped frame as the GPU camera.
    #[must_use]
    pub fn relative_to(&self, origin: Vec3) -> Self {
        let mut result = *self;
        result.player_position[0] -= origin.x;
        result.player_position[2] -= origin.z;
        result.visibility_grid[0] -= origin.x as i32;
        result.visibility_grid[1] -= origin.z as i32;
        for light in &mut result.point_lights {
            light.pos_and_radius[0] -= origin.x;
            light.pos_and_radius[2] -= origin.z;
        }
        result
    }

    pub fn set_point_lights(&mut self, lights: &[PointLightGpu]) {
        let count = lights.len().min(MAX_POINT_LIGHTS);
        self.point_lights[..count].copy_from_slice(&lights[..count]);
        self.counts_and_flags[0] = count as u32;
    }
}

/// 16-byte uniform for `upscale.wgsl` (`@group(0) @binding(2)`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct UpscaleUniforms {
    pub output_is_srgb: u32,
    pub _pad: [u32; 3],
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{CameraRig, CameraTarget};
    use crate::scene::{FlashSnapshot, HeatedTileSnapshot, SceneManager};
    use zombiebox_core::{
        ActionGame, ELEMENT_MAX_VALUE, MIN_REACTIVE_HEAT, Tile3D, TileVisibility, Vec3 as SimVec3,
    };

    #[test]
    fn heated_point_lights_fade_to_zero_at_threshold_space_out_and_never_starve_existing_lights() {
        let game = ActionGame::residential(42);
        let mut manager = SceneManager::new();
        let mut rig = CameraRig::new(640, 360);
        let focus_pos = game.player_body().position;
        let cam = rig.update(
            CameraTarget {
                position: focus_pos,
                ..Default::default()
            },
            0.016,
        );
        let mut frame = manager.prepare(&game, &cam, 0.016);
        frame.dynamic.lights.clear();
        frame.dynamic.dynamic_flashes.clear();
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        let origin = game.player_tile();

        // At MIN_REACTIVE_HEAT (140), heated light fades to zero and emits nothing.
        frame.dynamic.heated = vec![HeatedTileSnapshot {
            tile: origin,
            position: SimVec3::new(origin.x as f32, origin.y as f32, focus_pos.z),
            normal: SimVec3::Z,
            heat: MIN_REACTIVE_HEAT,
        }];
        let at_threshold = SceneLightingUniforms::for_scene(&frame.dynamic, &cam);
        assert_eq!(at_threshold.counts_and_flags[0], 0);

        // Hot tile emits warm orange floor-scoped light that strengthens with heat.
        frame.dynamic.heated[0].heat = 400;
        let mid = SceneLightingUniforms::for_scene(&frame.dynamic, &cam);
        assert_eq!(mid.counts_and_flags[0], 1);
        frame.dynamic.heated[0].heat = ELEMENT_MAX_VALUE;
        let peak = SceneLightingUniforms::for_scene(&frame.dynamic, &cam);
        assert_eq!(peak.counts_and_flags[0], 1);
        let mid_l = mid.point_lights[0];
        let peak_l = peak.point_lights[0];
        assert!(peak_l.pos_and_radius[3] > mid_l.pos_and_radius[3]);
        assert!(peak_l.color_and_floor[0] > mid_l.color_and_floor[0]);
        assert_eq!(peak_l.color_and_floor[3], f32::from(origin.floor));

        // Adjacent hot tiles are spatially spaced and capped to 6 slots.
        frame.dynamic.heated.clear();
        for i in 0..16 {
            let t = Tile3D::new(origin.x + i, origin.y, origin.floor);
            frame.dynamic.heated.push(HeatedTileSnapshot {
                tile: t,
                position: SimVec3::new(t.x as f32, t.y as f32, focus_pos.z),
                normal: SimVec3::Z,
                heat: ELEMENT_MAX_VALUE,
            });
        }
        let dense = SceneLightingUniforms::for_scene(&frame.dynamic, &cam);
        assert!(dense.counts_and_flags[0] <= 6 && dense.counts_and_flags[0] >= 3);

        // When 32 flashes already fill the budget, heated tiles never starve them.
        frame.dynamic.dynamic_flashes = (0..MAX_POINT_LIGHTS)
            .map(|i| FlashSnapshot {
                position: SimVec3::new(
                    origin.x as f32 + (i % 4) as f32,
                    origin.y as f32,
                    focus_pos.z + 0.8,
                ),
                floor: origin.floor,
                radius: 4.0,
                intensity: 180,
                ttl_ticks: 4,
            })
            .collect();
        let full = SceneLightingUniforms::for_scene(&frame.dynamic, &cam);
        assert_eq!(full.counts_and_flags[0] as usize, MAX_POINT_LIGHTS);
        // Every light in `full` comes from the flashes (intensity 180/60 = 3.0 > heated max 0.65).
        for light in &full.point_lights {
            assert!(light.color_and_floor[0] > 2.0);
        }
    }
}
