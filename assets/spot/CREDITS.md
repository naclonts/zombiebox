# Spot robot dog — optimized GLB LODs

Source: Spot(Boston Dynamic) High Poly by Julliani
https://sketchfab.com/3d-models/spotboston-dynamic-high-poly-058b16a8c88047e18b1f081e0d15f883
Author: https://sketchfab.com/Julliani
License: CC BY 4.0 — https://creativecommons.org/licenses/by/4.0/
Modifications: independent mechanical-part quadric decimation, texture base color sampled into vertex colors, normal recalculation, removal of texture maps. All original scene nodes and joint transforms retained.

LOD0: 14993 triangles; LOD1: 5989; LOD2: 2482; LOD3: 637.
The asset has rigid meshes parented to joints; it is not a weighted skin and contains no animation clips. Procedural gait and hydraulic linkage behavior must be implemented separately. Two leg chains attach outside the Body node; inspect hierarchy before runtime animation. Preserve node transforms and do not flatten mesh pieces. Asset bounds are roughly 3.39 x 4.39 x 8.05 scene units; normalize root scale as appropriate to your game. Vertex colors are linear RGB (glTF COLOR_0); material has uniform metalness and roughness. LOD3 has obvious geometry degradation and is for distant views only. Files were loaded and rendered in a standalone preview, not tested in Zombiebox.

Zombiebox conversion: LOD1 rigid pieces are transformed into a common coordinate
system, split at hip and knee joints, scaled to 14% and grounded for the game.
The game applies a procedural diagonal trot to those parts. `convert.py`
recreates the bundled binary from the supplied archive using Python and NumPy.
