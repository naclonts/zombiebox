# Expanding county architecture

The default county starts in the seeded highway-ribbon valley. Travel continues past its four edges into seeded forests, mountain ridges, rivers and lakes, and patches of urban terrain with playable sites. Browser and Android use the same Rust world and action runtime. The county remains one run from the starter neighborhood to the next site and back.

This milestone covers generated terrain, connected travel, encounter materialization, and revisits within a run. The [town and regional highways plan](world-and-town-layout-plan.md) covers larger road hierarchies, downhill drainage networks and organic town growth. Disk saves, distant horde simulation, and exploration fog have their own milestones.

## Coordinates and ownership

| Data | Representation | Owner and lifetime |
| --- | --- | --- |
| Tile | `Position { x: i32, y: i32 }` and an optional floor in `Tile3D` | Absolute simulation, atlas, and transport address. Integer tile coordinates denote tile centers. |
| Chunk | Signed `(cx, cy)` | Holds `16 × 16` tiles. Derive each chunk key with `div_euclid(16)` and the local index with `rem_euclid(16)`. Tile `(-1, -1)` has chunk `(-1, -1)` and local index `(15, 15)`. |
| Grid vertex | Signed `(gx, gy)` | Tile `(x, y)` has corners at grid vertices `(x, y)` through `(x + 1, y + 1)`, with a half-tile offset in simulation space. Two neighboring chunks address the same seam vertices. |
| Starter baseline | Existing `County`, including parcels, relief and road layout | Immutable and shared by clones of `World`. `WORLD_SIZE` and `CHUNKS_PER_SIDE` describe its dense storage and the bounded fixtures. |
| Outer baseline | Stateless `Tile`, corner-height, `ExpansionEncounterKind`, and `Sites` queries | Derived on demand from the seed and absolute coordinate. Rural, woodland and mountain shelters belong to one chunk. Roadside towns plan whole parcels in road-aligned regions and expose the buildings intersecting each chunk. Towns are cached in a bounded memo shared by clones of the world. |
| Run state | Signed chunk keys, generated IDs and run-owned IDs | `CountyStage` and the action runtime own cells, consumed caches, live and sleeping actors, damage, doors, props, and vehicles. |
| Presentation | Signed chunk snapshots, chunk-local meshes and camera-relative draw translation | `zombiebox-render3d` reuses its local cache and floating render origin as the focus moves. Rendering consumes the same baseline and current cells as gameplay. |

`World::new(seed)` enables expansion. Explicit county fixtures and authored scenarios retain their bounded extents. `World::contains_tile` and `World::contains_chunk` are the shared membership predicates. The supported tile range on each axis is `[-262144, 262144)`. Chunks span `[-16384, 16384)` and grid vertices include the upper endpoint. Bounds checks protect coordinate arithmetic and ID packing. The simulation uses absolute `f32` positions, with coarser position precision farther from the origin. Chunk-relative simulation is a later milestone.

## Baseline generation

1. `World::open_exits` searches inward from each side of the starter valley for a dry three-tile road with a clear run to the edge. It extends the road through the rim and tapers its terrain adjustment into the adjacent ground. The final perimeter vertices anchor the outer relief, which blends to the procedural terrain over 64 tiles. Starter spawn, parcels, and the existing road plan remain in use.
2. `expansion::value` hashes neighboring signed lattice points and blends them with smoothstep interpolation. Separate domains drive elevation, forest and mountain cover, urban patches, and tree placement. Sampling works directly in world coordinates, so chunk generation has no dependency on earlier visits or a global region allocation.
3. Road corridors use seed-specific offsets at a fixed world interval, with denser roads in urban patches. Starter-edge road tiles extend as short spurs towards those corridors. Repeating river bands and seeded lake basins provide water. Road and water intersections become `Ground::Bridge` and retain the underlying `Water`. The outer deck is sampled from terrain corners with a minimum height, and natural terrain eases into river crossings. Organic routes, general downhill drainage, and a road-grade solver for the outer world remain in the regional design.
4. Encounter placement hashes the chunk coordinate and checks whether the proposed 7 × 7 footprint and door apron clear road corridors and water. The generator flattens the pad and stamps a single-floor building with a door, windows and one cache. `ExpansionEncounterKind` classifies it as `ForestCamp`, `MountainCache`, `CityBlock` or `RuralCamp`. Urban sites use masonry and more armed infected. Rural sites use wood siding and a different threat roster. Each site's building, loot and infected share one owning chunk.
5. Adjacent chunks use the same absolute coordinates for shared `World::grid_height` samples. `grid_normal` uses the starter terrain normals on its grid and sampled height differences outside it. `terrain_quad` and `terrain_at` keep the existing diagonal and interpolation. Terrain, water, bridge decks and site tiles feed both simulation and rendering.

| File | Interfaces |
| --- | --- |
| `zombiebox-core/src/world.rs` | `World::is_expanding` and membership checks select the coordinate scope. `tile_at`, `grid_height`, `grid_normal`, `terrain_at`, `water_level_at` and `bridge_quad` dispatch to the appropriate baseline. `Position::index` continues to address the dense starter raster. |
| `zombiebox-core/src/world/expansion.rs` | `tile` and `height` sample geography. `kind` and `sites` derive encounter metadata and owned site records. |
| `zombiebox-core/src/world/sites.rs` | `expansion_building` builds the runtime building descriptor and floor cells for an outer site. |
| `zombiebox-core/src/world.rs` and `action/county.rs` | `World::chunk_sites` lends starter parcel records. `World::expansion_sites` exposes outer legacy buildings and chunk-owned spawn records. The town plan also supplies the authored houses and commercial structures that intersect the chunk. `CountyStage::materialize_chunk` uses both paths and routes their records through the same cell, cache and infected setup. |

## Runtime streaming and identity

`action/county.rs` centers expanding simulation on the player's signed chunk. A `19 × 19` chunk window provides collision and actor activation around the player, with lighting and visibility indexed relative to its origin. `CountyStage` stores `CountyChunk` cells and hibernating `Monster` records in separate maps keyed by `(cx, cy)`. On focus change it materializes entering chunks in a stable order, hibernates actors by their current position, reactivates stored actors, rebuilds active building metadata, and invalidates lighting and room visibility. `action/mod.rs` continues to step actors and vehicles at the fixed rate.

Seeded cache and infected IDs derive from the signed chunk and a stable local slot using `pack_chunk_slot_id`. Two biased 24-bit coordinates and a 15-bit slot occupy the lower 63 bits. Runtime spawns reserve bit 63. `BuildingUid` derives from an absolute anchor and a local structure slot. Compact `BuildingId` handles serve cells and the renderer's cutaway tables. The current runtime retains handles for visited sites. After 8,191 assignments, subsequent sites retain ground cells and receive handle zero, which omits building-specific cutaway and support metadata. The later resident-handle design should recycle handles after their cells and snapshots leave the window. Building UIDs remain the persistence keys.

During materialization, the runtime marks pristine terrain-only chunks as evictable. Edits clear that flag. When the focus changes, it checks the departing window for eligible chunks and discards their cells so they can be derived again on demand. Site and edited chunks retain their cells, while infected hibernate by position. Opened caches, vehicles, and companion state have their own run storage. Retained sites and edits grow with travel. `CountyStage::find_teleport_destination` validates the requested signed tile, materializes its neighborhood, then resolves a usable tile and floor before moving the player. Full `ChunkDelta` eviction would reconstruct cells from baseline plus tile edits, cache state and actor records before publishing a returning chunk. Save-format versioning and process restart recovery belong to the [persistence milestone](../architecture.md#platform-and-persistence).

## Presentation and atlas

- `zombiebox-render3d/src/scene/cache.rs` enumerates signed candidates and asks the world which chunks are valid. The same membership checks apply to snapshots, halo tiles and fingerprints in `scene/snapshot.rs`. Snapshots read bridge and terrain data from `World`. Chunk-local meshes and camera-relative draw translations retain their existing cache and invalidation lifecycle.
- `zombiebox-core/src/survey.rs` exposes `county_survey_page_json(seed, origin_x, origin_y, width, height)`. Pages have a signed tile origin, up to 128 tiles per side, and row-major terrain and feature strings. The seed is a decimal string. Building anchors, survey pins and action teleport payloads use absolute tile coordinates. The starter overview uses `county_survey_json(seed)`. Both payloads report authored building records alongside the original site records. Survey page size controls atlas coverage and is independent of road region, parcel, and streaming chunk sizes.
- Both hosts serve the same schema at `/api/county/<seed>`. `ox` and `oy` select a page, with optional `w` and `h` dimensions. Android's `CountyActivity` handles the route offline via `NativeGame.countySurveyPage` and the `zb_survey_v1_page` C ABI. Atlas code subtracts the current page origin when indexing terrain and drawing markers. Same-seed deployment uses the existing action run. A new seed starts a new baseline and run.
- The atlas opens on the player's current page when the player is beyond the starter valley. The four **Page** arrows navigate signed atlas pages, and **Full County** returns to the starter overview.

## Completion checks

- Compare seeds `42`, `7`, and `18446744073709551615`. Compare terrain, site data and IDs for the same seed in reversed query and traversal orders. Record distinct site and terrain samples across seeds.
- Check all four former valley edges and a negative-coordinate corner. Compare shared `17 × 17` corner data, bridge-deck interpolation, wet tiles and passable road alignment across neighboring chunks. Walk across the former boundary with real action input and ride a route with a river crossing.
- Reach forest, mountain, water and city areas beyond the starter valley. Enter a generated site from its approach, scavenge a cache, and engage an infected. Leave the active window, return, and confirm that the cache, structural edit, infected and parked vehicle reflect the same run. Start a fresh run on the same seed and confirm the initial state returns.
- Load a signed destination through each supported atlas host and confirm that world coordinates, current seed and gear survive the trip. Compare a browser frame with a native frame from a signed county chunk. Exercise the default county, authored Birch Street and Rain Trial entry points.
- Record host tests and native build results separately. On a modest physical Android handset, record frame pacing and memory during movement and motorcycle travel from the starter valley into urban and wilderness areas. Compare first-visit generation with repeated traversal and check baseline terrain after eviction.

## Verification record

- Roadside town checks passed on seeds `7`, `42`, `99`, and `18446744073709551615`. Host tests cover dry road access, multiple furnished house families, hospital rooms and chunk overlap, reverse-order structure materialization, doorway capsule sweeps, gas station car placement, and an opened hospital door and depleted upper-floor cache on revisit.
- Headless Chrome inspected the seed `7` signed page at `(-384, -384)`, paged east and back, and deployed at the hospital entrance `(-266, -296)`. Reopening the signed atlas retained the active run. Native FFI and renderer libraries linked offline for Android ARM64 and x86-64. Physical handset play and frame pacing remain open.

- Five focused generator tests passed. They covered replay and bounded fixtures, shared signed chunk vertices, an outer river bridge, site discovery and entrances, and four road exits in seeds `42`, `7`, and `18446744073709551615`.
- Seed `42` passed an input-driven walk across `x = 512`. The action run retained a consumed outer cache after leaving and revisiting its chunk. A separate stage test kept the open door, consumed cache and infected IDs of a signed site through hibernation.
- The local browser host returned a signed survey page at `(-128, -128)` with 13 named sites. Headless Chrome deployed into the action run at `(-40, -70)` and reopened the atlas on the live signed page. Both shared atlas scripts passed syntax checks.
- The final Android release rebuild produced the sideloadable APK with `arm64-v8a` and `x86_64` native libraries, Kotlin and JNI. Its SHA-256 begins with `689bdaff`. A clean rerun of the full host suite remains pending.
- No Android device appeared in ADB during verification. Physical play, frame pacing, and memory measurements remain open.
