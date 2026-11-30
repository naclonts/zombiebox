# Assault rifle — Zombiebox game asset

Original fictional low-poly visual prop, with graphite and olive vertex colors. No textures, functional internals, or animation clips. Designed to match the rigid-part weapon asset convention.

- `assault_rifle.glb`: glTF 2.0 mesh, named nodes and sockets, vertex colors and normals.
- `assault_rifle_rig.json`: parent-local transforms, groups and attachment points.
- `assault_rifle_mesh.json`: portable vertex positions, normals, RGBA8 colors and triangle indices per mesh node for offline native mesh conversion. Not a drop-in Rust implementation.
- `generate_assault_rifle.py`: reproducible generator (numpy, trimesh, matplotlib).
- `assault_rifle_preview.png`: actual mesh rendered from two viewpoints.

## Coordinates and integration

Y up, +Z forward, +X character-left. Units are survivor-relative, and the root origin is the right-hand grip. Apply each node's parent-local transform to its local mesh vertices. The magazine and action nodes are independent for cosmetic reload/firing animation. Sockets: `socket_grip_R`, `socket_grip_L`, `socket_muzzle`, `socket_shoulder`, `socket_eject`, `socket_optic`, `socket_sling`. For lower draw-call overhead, merge the static body groups offline while keeping the action and magazine separate. Validate attachment alignment and scale in-game; these have not been playtested.

No third-party models or textures were used. You may use, modify, and distribute the generated asset and generator with your project, including commercially, subject to applicable law. No external asset attribution is required for this package.
