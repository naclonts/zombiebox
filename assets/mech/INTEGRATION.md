# Zombiebox — Grimdark modular walker V2

Original procedural low-poly geometry inspired by the supplied reference. The silhouette is lower and broader than V1, with recessed asymmetric red/green optics, armor plating, exposed pivots and pistons, stencilled unit numbers, hazard stripes, and procedurally weathered materials. No external mesh or texture assets used.

## Assets

| File | Triangles | Textured primitives | Mobile primitives |
|---|---:|---:|---:|
| mech_body.glb | 6184 | 43 | 12 |
| arm_power_fist.glb | 1848 | 13 | 3 |
| arm_gatling.glb | 2456 | 14 | 4 |
| arm_rocket_launcher.glb | 1880 | 12 | 3 |
| arm_flamethrower.glb | 1844 | 14 | 4 |
| top_rocket_pod.glb | 612 | 4 | 1 |
| mech_assembled.glb (fist + Gatling) | 10488 | 70 | 19 |
| mech_heavy.glb (fist + Gatling + top pod) | 11100 | 74 | 20 |

The root GLBs have embedded 512x512 procedural color textures and separate PBR material factors. Mobile GLBs retain identical geometry and hierarchy but have no texture maps; opaque colors are baked into COLOR_0 vertex attributes with a common material. Emission is retained in both. Primitive count is not a guaranteed draw-call count. Mobile variant requires vertex color support. No normal maps, baked animation, collision meshes, or lower-poly LODs are included.

## Coordinates and attachment

Right-handed glTF, meters, +Y up, +Z forward. Root at ground center. Chassis height 3.03 m including antenna; equipped width 2.82 m. V2 has different proportions and socket translations than V1; do not reuse hardcoded old offsets.

- `mech_root` -> `pelvis` -> `torso` -> `sensor_head`, `socket_L`, `socket_R`, `socket_top`.
- `pelvis` -> `hip_L/R` -> `knee_L/R` -> `ankle_L/R`.
- `socket_L/R` are at (-/+1.04, .65, -.035) relative to torso, labels L=negative X/R=positive X. Each standalone arm asset has `arm` as its attachment root. Reparent `arm` to chosen socket with identity local transform. Both sockets support all four weapons. The fist is modeled for L; for R its cosmetic thumb may be mirrored if desired. Namespace duplicate names on runtime instances. In the assembled models arm roots are `arm_L` and `arm_R`.
- Optional `top_rocket_pod.glb` has root `top_pod`; attach under `socket_top` with identity local transform. Its four visual muzzle locators are `top_pod_muzzle_0` through `_3`.
- Arm articulation: `arm_elbow` (local X), `arm_wrist` for fist, `arm_barrel_spin` (local +Z rotation) for Gatling. Hip/knee/elbow flexion around local X; hip can additionally rotate for stride direction, torso yaw around local Y. Note the pre-bent leg positions in bind pose; animation should offset the existing local transforms, not overwrite translations. Rigid transform hierarchy, no skinning.
- Visual/gameplay locators: `arm_muzzle` (Gatling and flame), `arm_muzzle_0` through `arm_muzzle_3` (rocket), `arm_strike` (fist). Projectile visual direction is transformed local +Z. Keep empty transform nodes during import. Gatling muzzle is not on rotating barrel node. Assembled nodes use `arm_L_` / `arm_R_` prefixes.
- Red/green/amber emissive materials are separately named. Use renderer emissive support or treat them as unlit if needed; no actual point lights or bloom are included in GLBs. Preview uses approximate bloom.

## Integration

Load `mech_heavy.glb` for a visual test. For gameplay, load body and instantiate selected arm modules at runtime. Cache mesh resources and retain joint transforms. Implement procedural walking, aiming and barrel spin separately from loadout. Use simplified colliders for gameplay. Test the textured version first for appearance and mobile version for rendering performance. The GLBs were exported and reloaded with trimesh and verified for geometry, counts, hierarchy and locators; not tested in Zombiebox or on Android.

## Rebuild

`pip install numpy scipy trimesh pillow` then `python build_mech.py` and `python render_preview.py`. `base.py` contains reusable geometry helpers, `build_mech.py` contains V2 geometry and texture generation. `mech_preview.png` is an offline rasterized preview of the exported textured heavy model, not concept art. Source files included for further modifications.
