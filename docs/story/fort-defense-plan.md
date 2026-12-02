# Fort Defense Scenario — Architecture & Implementation Plan

The current Fort Defense supply layout, defender behavior, and completion checks are tracked with the product decisions. [Fort Defense checklist](../product-decisions.md#current-build)

## 1. Goals & Architectural Principles

**Fort Defense** (`fort-defense`) is a new selectable preset scenario alongside Procedural County, Birch Street, and Rain Trial. Rather than building a one-off minigame, every subsystem is designed as a **reusable testing ground for upcoming procedural scenarios** (fortified county compounds, compound defense events, multi-floor allied gunfights, and directional horde sieges):

| Subsystem | Reusable Abstraction | Future Proc-Gen Reuse |
| :--- | :--- | :--- |
| Fort layout & placement | `action::fort` (`FortBlueprint`, `FortLayout`, `find_fort_site`, `stamp_fort`) | Procedural survivor compounds, fortified roadblocks, militia outposts stamped onto `CountyStage` |
| Allied defenders | `GroupDuty::Defend(DefenseConfig)` + `CountyStage::install_fort_defenders` in `action/county/scavengers.rs` | Faction base defense, compound garrisons, escort/guard duties on the real `Population` / `GroupRoster<Human>` |
| Multi-floor combat | 3D multi-floor target selection + ledge-aware `scavenger_fire_3d` in `action/mod.rs` & `action/weapons.rs` | Any scavenger firing from 2F/3F windows, balconies, or hills in the procedural county |
| Wave & siege pressure | `action::siege` (`SiegeController`, `WaveSpec`, `SiegeHud`) + directional `Investigate` rally | Procedural county horde attacks, dynamic compound sieges, noise-triggered raids |
| Cross-platform HUD & wire | Additive `ObjectiveKind::DefendFort`/`FortBreather`, `ZBF9` (opt-in), `zb_action_siege_status` sideband | Any wave/siege/defense scenario on Browser, Android, and Desktop Viewer without breaking `ZBF2`–`ZBF8` or `zombiebox.h` |

### Approved Product Decisions
1. **Pacing & Win/Loss:** 5 escalating discrete waves with brief breathers (initial prep + between-wave breathers). Victory (`ActionOutcome::Won`) triggers when Wave 5 is fully spawned and all wave infected (including swelling Bloaters) are eliminated. Defeat (`ActionOutcome::Dead`) triggers on player death (taking precedence on simultaneous ticks). Infected spawn around all 4 cardinal sides (N/E/S/W) and actively converge on and breach the fort.
2. **Fort & Stage Foundation:** 2-story fort stamped onto `CountyStage` (seed-driven terrain, same foundation pattern as `ActionGame::rain_trial` in `crates/zombiebox-core/src/action/precipitation.rs`). Walled open-sky courtyard with 4 breachable cardinal exterior gates (explicit `DoorAxis` + 3×3 clearance stencil) and flanking windows, plus a central 2-story Keep with interior stairs up to a 2F overlooking firing deck with 360° embrasures and ground + 2F supply caches.
3. **Scavenger Allies:** 6 scavenger defenders integrated into the real `CountyStage.scavengers` (`Population` / `GroupRoster<Human>`) via a reusable `Defend` duty. Hold F0 perimeter and 2F Keep posts, fire cleanly across floor elevations, react to interior breaches, use mixed weapons + medkits, and resupply from unprotected fort supply caches during breathers or when critically low. **Spot is not spawned** in Fort Defense (pure human-scavenger testbed).
4. **Atmosphere & Starting Loadout:** Seed-driven county calendar, daylight, and seasonal weather (`EnvironmentLighting::County`, honoring `--seed`/seed input). Player starts inside the fort with Pistol + Axe (+ 1 medkit), while `ZOMBIEBOX_DEBUG_LOADOUT=1` continues to override consistently. Fort caches hold Shotgun, Assault Rifle, Flamethrower, Rocket Launcher, ammo, and medkits.
5. **Cross-Platform Wiring & Docs:** Catalog entry `content/story/scenarios/fort-defense.json`, `ScenarioBackend::FortDefense`, full Browser + FFI/Android + Desktop Viewer integration, backwards-compatible wire/FFI contracts, automated tests, and `docs/product-decisions.md` updates.

---

## 2. Verified Engine Invariants & Technical Findings

Direct inspection of the codebase uncovered several invariants that directly shape this design:

1. **Roof generation on `BuildingInfo` cells (`action_adapter.rs:1289-1309`, `render3d/src/mesh/buildings.rs:396-428`):**
   - Any cell with `building_id > 0 && surface != Surface::Air` that has no cell of the *same* `building_id` on `floor + 1` emits a roof slab collider (`ColliderKind::BuildingSlab { is_roof: true }`) and roof mesh.
   - **Implication:** Courtyard floor tiles MUST NOT be included in `CustomCellSpec` cells (they stay `building_id == 0`, open sky, `Surface::Gravel`, `rain_exposed == true`). The outer curtain wall and central 2-story Keep are stamped as **two separate `BuildingInfo`s** with `BuildingStyle::ArmyBarracks` (`has_pitched_roof() == false`). Because `clipped_footprint` (`action_adapter.rs:480-515`) clips 1-tile-thick perimeter walls to `±WALL_HALF_THICKNESS` (`±0.12m`), the curtain wall receives a clean flat masonry parapet coping at `foundation_z + FLOOR_H` (`1.75m`) with **zero overhang over the courtyard**.
2. **Terrain slope vs `MoveParams::max_step_up` (`spatial/kinematics.rs:24-25`):**
   - Default on-foot `max_step_up = 0.22m`, `max_step_down = 0.30m`.
   - **Implication:** `find_fort_site` must select a clear site whose `max_terrain_z - min_terrain_z <= 0.36m` across the `19×19` fort footprint + 1-tile gate aprons, setting `foundation_z = 0.5 * (min_z + max_z)` so `|foundation_z - terrain_z| <= 0.18m < 0.22m` at every gate and keep doorway.
3. **Chunk eviction of custom buildings (`action/county.rs:590-618`, `2527-2594`):**
   - `CountyStage::stamp_custom_building` currently does **not** call `self.mark_chunk_dirty(spec.pos)`, leaving stamped chunks in `self.evictable_chunks`.
   - **Fix (WP1):** Call `self.mark_chunk_dirty(spec.pos)` in `stamp_custom_building` (and in `clear_outdoor_rect`) so stamped structures persist permanently if chunks ever leave the active window.
4. **2F downward firing geometry (`spatial/mod.rs:34-50`, `action/weapons.rs:49-58, 1102-1190`, `action/mod.rs:1771-1835`):**
   - Constants: `FLOOR_H = 1.75`, `WINDOW_SILL_HEIGHT = 0.38`, `WINDOW_LINTEL_Z = 1.02`, `WEAPON_MUZZLE_HEIGHT = 0.68`, `UPPER_LEDGE_MUZZLE_HEIGHT = 0.84`, `PLAYER_EYE_HEIGHT = 0.92`, `UPPER_WINDOW_EXTRA_RANGE = 2.5`.
   - Two existing bugs in `step_scavenger_combat` (`action/mod.rs:1771-1835`):
     1. `m.floor == person.pose.floor` blocks cross-floor engagement, and `.min_by(...)` picks only the single nearest monster by 2D distance *before* checking LOS/walls/floor slabs—so a 2F defender would fixate on a zombie directly beneath the floor slab instead of shooting visible courtyard threats.
     2. `step_scavenger_combat` computes `pitch` from `muzzle` (`+0.68`), then calls `weapons::scavenger_fire_3d`, which delegates to `direct_player_aim_3d` (casting from `eye` at `+0.92` and re-aiming from `muzzle` at `+0.68`)—a `0.24m` parallax offset that clips window sills/lintels when firing downward from 2F!
   - **Math verification for a `7×7` Keep inside a `19×19` fort (5-tile courtyard ring):**
     - A 2F defender standing 1 tile inside a 2F embrasure (`dx_sill = 1.12`) firing from `UPPER_LEDGE_MUZZLE_HEIGHT = 0.84` (`z = 2.59` above foundation) at an F0 zombie chest (`z = 0.55`) at the outer gate (`dx = 6.0`): at the outer sill face, `z_ray = 2.59 - 2.04 * (1.12 / 6.0) = 2.21 > 2.13` (`1.75 + 0.38`), clearing the sill cleanly! And rays over the `1.75m` outer curtain wall reach F0 targets outside at `dx = 11..14` tiles (within `Pistol`/`AssaultRifle` upper-floor range `10.5 + 2.5 = 13.0` and `RocketLauncher` `14.0`).
5. **Scavenger scheduler sleep & auto-activation (`action/county/scavengers.rs:121-133, 265-273`):**
   - `Population::step` calls `self.activate(world, focus, tick)` every tick, which would spawn ambient county scavenger factions around the fort and risk hitting `DETAIL_LIMIT = 24`.
   - When `group.target.is_none()`, the scheduler sleeps until `group.next_decision` (`+300` ticks). A `Defend` group must **never** sleep 300 ticks—it must reschedule every tick (`event.tick + 1`), and `Population` needs an `auto_activate_regions: bool` toggle (default `true`; `false` in Fort Defense).
6. **Disabling Spot cleanly (`action/mod.rs:1067-1187`, `action/actors.rs:66-74`, `render3d/src/presentation.rs:133`):**
   - `spot_instances` skips rendering whenever `!robot.active`, `CombatTarget::robot` returns `None` when `!active || health == 0`, and `command_robot` rejects all commands when `health == 0`. Adding `robot_enabled: bool` on `ActionGame` (and `Robot::disabled`) ensures `sync_robot_region` keeps `active = false`, `robot.step` is skipped, and UI hides the robot panel cleanly.
7. **`MonsterId` & `CacheId` bit-packing (`action/types.rs:41-57`, `action/county/road_pack.rs:13-15`, `action/county.rs:529-533, 1622`):**
   - Chunk spawns use bit 63 = `0`. Road packs use `(1 << 63) | (1 << 60)` and `(1 << 63) | (2 << 60)`.
   - `CountyStage::alloc_monster_id()` allocates starting at `1u64 << 63` (high nibble `8`), guaranteed collision-free with chunk IDs and road packs.
   - Custom caches use bit 63 = `1` (`(1u64 << 63) | slot`). Setting `CountyStage::set_suppress_ambient_monsters(true)` ensures zero ambient county infected spawn in Fort Defense so `self.monsters` and `hud.zombie_count` reflect wave infected exclusively.

---

## 3. Work Package Breakdown & Dependency Graph

```mermaid
flowchart TD
    WP1["WP1: Reusable Fort Blueprint,\nCountyStage Helpers & Catalog"]
    WP2["WP2: Scavenger Defend Duty\n& Multi-Floor 3D Combat"]
    WP3["WP3: Reusable Siege/Wave Spawner\n& Directional Convergence AI"]
    WP4["WP4: Web Host, FFI, Mobile UI,\nDesktop Viewer & Wire/HUD"]
    WP5["WP5: Integration Tests, Completion\nChecks & Product Decisions Doc"]

    WP1 --> WP2
    WP1 --> WP3
    WP2 --> WP3
    WP1 --> WP4
    WP3 --> WP4
    WP2 --> WP5
    WP3 --> WP5
    WP4 --> WP5
```

- **Stage 1:** **WP1** lands foundational data structures, `CountyStage` helpers, `fort.rs`, `ScenarioBackend::FortDefense`, `fort-defense.json`, and the `ActionGame::fort_defense(seed)` skeleton.
- **Stage 2 (Parallelizable):** **WP2** (scavenger `Defend` duty + multi-floor combat) and **WP3** (`SiegeController` + wave spawning + directional convergence + win/loss) touch mostly disjoint files; WP3 wires into WP2's `set_fort_breather` hook at the integration boundary defined in §5.
- **Stage 3:** **WP4** wires Web (`ZBF9`, `action.js`), FFI (`zombiebox.h`, `action.rs`), Android (`zombiebox_jni.c`, `NativeGame.java`, `ZombieboxSurfaceView.kt`, `ZombieboxSurfaceNativeComponent.ts`, `App.tsx`), and Desktop Viewer (`viewer.rs`).
- **Stage 4:** **WP5** adds end-to-end integration tests, multi-seed determinism/geometry audits, updates `docs/product-decisions.md`, and runs the full verification suite.

---

## 4. Detailed Work Packages

### WP1: Reusable Fort Blueprint, `CountyStage` Extensions & Scenario Catalog

**Goal:** Build the reusable 2-story fort generator, site-selection logic, custom cache/clearing primitives in `CountyStage`, `robot_enabled` flag, scenario catalog entry, and `ActionGame::fort_defense(seed)` constructor shell.

#### Files to Create / Modify
- **Create** `content/story/scenarios/fort-defense.json`
- **Create** `crates/zombiebox-core/src/action/fort.rs`
- **Modify** `crates/zombiebox-core/src/scenario.rs`
- **Modify** `crates/zombiebox-core/src/action/county.rs`
- **Modify** `crates/zombiebox-core/src/action/robot.rs`
- **Modify** `crates/zombiebox-core/src/action/types.rs`
- **Modify** `crates/zombiebox-core/src/action/mod.rs`
- **Modify** `crates/zombiebox-core/src/lib.rs`

#### Concrete Design Details

1. **Scenario Catalog (`content/story/scenarios/fort-defense.json` & `scenario.rs`):**
   - `build.rs` auto-globs `content/story/scenarios/*.json` sorted lexicographically, so adding `fort-defense.json` automatically embeds it into `SCENARIO_CATALOG_JSON`:
     ```json
     {
       "id": "fort-defense",
       "title": "Fort Defense",
       "backend": "fort_defense",
       "description": "Hold a two-story fortified compound with allied scavengers against five escalating waves from all sides.",
       "action": "Defend the fort",
       "atlas": false,
       "seed_label": true,
       "objective_stages": [
         "Prepare defenses and gather gear",
         "Hold the fort against incoming waves"
       ]
     }
     ```
   - Add `ScenarioBackend::FortDefense` to `crates/zombiebox-core/src/scenario.rs:22`. Update `scenario::tests::catalog_ids_are_unique_and_authored_variant_launches` to assert `scenario("fort-defense").unwrap().backend == ScenarioBackend::FortDefense` and `!atlas && seed_label`.

2. **Reusable Fort Blueprint (`crates/zombiebox-core/src/action/fort.rs`):**
   - Public types (re-exported from `action/mod.rs` and `lib.rs` as needed):
     - `pub const FORT_SIZE: i32 = 19;` (footprint `[origin.x .. origin.x + 19) × [origin.y .. origin.y + 19)`, center at `origin + (9, 9)`).
     - `pub const KEEP_OFFSET: i32 = 6; pub const KEEP_SIZE: i32 = 7;` (footprint `[origin.x + 6 .. origin.x + 13) × [origin.y + 6 .. origin.y + 13)`).
     - `#[derive(Clone, Copy, Debug, Eq, PartialEq)] pub enum CardinalSide { North, East, South, West }`
     - `#[derive(Clone, Debug)] pub struct FortGate { pub side: CardinalSide, pub door: Tile3D, pub outside_apron: Tile3D, pub inside_apron: Tile3D }`
     - `#[derive(Clone, Copy, Debug)] pub struct FortPostSpec { pub tile: Tile3D, pub facing: Vec2, pub floor_role: FortPostRole }` (`PerimeterGround` vs `KeepRampart`)
     - `#[derive(Clone, Copy, Debug)] pub struct FortCacheSpec { pub id: CacheId, pub tile: Tile3D, pub kind: CacheKind, pub loot: CacheLoot, pub protected: bool }`
     - `#[derive(Clone, Debug)] pub struct FortLayout`:
       - `origin: Position`, `center: Position`, `bounds: (Position, Position)` (inclusive `(origin, origin + (18, 18))`)
       - `foundation_z: f32`
       - `perimeter_id: BuildingId`, `keep_id: BuildingId`
       - `gates: [FortGate; 4]` (N/E/S/W)
       - `keep_doors: [Tile3D; 4]`
       - `stairs_bottom: Tile3D`, `stairs_top: Tile3D`
       - `player_spawn: Tile3D`
       - `defender_posts: Vec<FortPostSpec>` (6 posts: 3 F0 + 3 F1)
       - `caches: Vec<FortCacheSpec>` (8 caches: 4 protected player weapon caches + 4 unprotected shared ammo/medkit resupply caches)
   - **Exact 19×19 Layout Grid (relative to `origin`):**
     - **Outer Curtain Wall (`BuildingInfo`, `"Fort Perimeter"`, `floors: 1`, `style: BuildingStyle::ArmyBarracks`, `indoor: false`):**
       - Only the 1-tile ring (`dx == 0 || dx == 18 || dy == 0 || dy == 18`), `floor = 0`, `surface = Surface::Gravel`, `load_bearing = true`.
       - **4 breachable cardinal gates** (`TileKind::Door { open: false, exterior: true }`, `Material::WoodDoor`):
         - North `(9, 0)` `door_axis: Some(DoorAxis::AlongX)`
         - South `(9, 18)` `door_axis: Some(DoorAxis::AlongX)`
         - West `(0, 9)` `door_axis: Some(DoorAxis::AlongY)`
         - East `(18, 9)` `door_axis: Some(DoorAxis::AlongY)`
       - **8 flanking F0 windows** (`TileKind::Window`, `Material::Glass`, `door_axis: None`) at `(4, 0), (14, 0), (4, 18), (14, 18), (0, 4), (0, 14), (18, 4), (18, 14)` — 3 tiles away from every gate and 4 tiles from every corner, strictly preserving the 3×3 jamb-and-apron clearance stencil!
       - All remaining perimeter tiles: `TileKind::ExteriorWall`, `Material::BrickMasonry`.
     - **Courtyard (`1..=17 × 1..=17` outside Keep):**
       - Not stamped into any `BuildingInfo` (`building_id == 0`, open sky).
       - Cleared via `CountyStage::clear_outdoor_rect` to `Surface::Gravel`, `TileKind::Empty` (plus 2-tile outer aprons around each of the 4 gates cleared of trees/fences/props so gates are never obstructed).
     - **Central 2-Story Keep (`BuildingInfo`, `"Fort Keep"`, `x: origin.x + 6`, `y: origin.y + 6`, `width: 7`, `height: 7`, `floors: 2`, `style: BuildingStyle::ArmyBarracks`, `indoor: true`):**
       - **F0 (`floor = 0`, `surface: Surface::WoodFloor`, `indoor: true`):**
         - Perimeter walls along `dx in {6, 12}` or `dy in {6, 12}` (`ExteriorWall`, `BrickMasonry`, `load_bearing: true`).
         - 4 cardinal Keep doors starting **open** (`TileKind::Door { open: true, exterior: true }`, `Material::WoodDoor`): `(9, 6)` `AlongX`, `(9, 12)` `AlongX`, `(6, 9)` `AlongY`, `(12, 9)` `AlongY`.
         - Interior `StairsUp` at `(8, 8, 0)` with `stair_dir: (-1, 0)` (bottom approach from West `(7, 8, 0)`).
         - Player spawn at `(9, 10, 0)` facing North `(0, -1)`.
       - **F1 (`floor = 1`, `surface: Surface::WoodFloor`, `indoor: true`):**
         - Solid 7×7 upper floor deck.
         - Corners `(6,6), (12,6), (6,12), (12,12)` and piers `(8,6), (10,6), (8,12), (10,12), (6,8), (6,10), (12,8), (12,10)` are `ExteriorWall` (`BrickMasonry`).
         - **12 open firing embrasures** (`TileKind::BrokenWindow`, `Material::BrickMasonry`) at 3 per cardinal face: `(7,6),(9,6),(11,6)`, `(7,12),(9,12),(11,12)`, `(6,7),(6,9),(6,11)`, `(12,7),(12,9),(12,11)`. Provides unobstructed 360° 3D firing angles down into the courtyard, gates, and approaches without accidental walk-off falls (while allowing player emergency `DropWindow`).
         - `StairsDown` at `(8, 8, 1)` with `stair_dir: (1, 0)` (top landing East at `(9, 8, 1)`). Both `(7, 8, 0)` and `(9, 8, 1)` are guaranteed `TileKind::Empty`.
     - **6 Defender Posts (`FortPostSpec`):**
       - Ground (F0): North Gate `(9, 2, 0)` facing `(0, -1)`, South Gate `(9, 16, 0)` facing `(0, 1)`, West/East Courtyard Flex `(4, 9, 0)` facing `(-1, 0)` (or East `(14, 9, 0)` — alternating/balanced coverage).
       - 2F Firing Deck (F1): North Overlook `(9, 7, 1)` facing `(0, -1)`, East Overlook `(11, 9, 1)` facing `(1, 0)`, South/West Overlook `(7, 10, 1)` facing `(-0.7, 0.7)`.
     - **8 Fort Supply Caches (`FortCacheSpec`, custom `CacheId = (1u64 << 63) | (0x4654 << 16) | slot`):**
       - *Protected (player arsenal — `protected: true`):*
         1. Keep F0 `(10, 10, 0)`: `CacheKind::Weapon` — `Shotgun`, `shotgun_ammo: 16`, `medkits: 1`
         2. Keep F0 `(10, 8, 0)`: `CacheKind::Weapon` — `AssaultRifle`, `rifle_ammo: 72`
         3. Keep F1 `(11, 7, 1)`: `CacheKind::Weapon` — `Flamethrower`, `flame_fuel: 150`, `medkits: 1`
         4. Keep F1 `(7, 11, 1)`: `CacheKind::Weapon` — `RocketLauncher`, `rockets: 5`
       - *Shared Fort Resupply (`protected: false` — claimable by both player and scavengers):*
         5. Keep F0 `(7, 11, 0)`: `CacheKind::Mixed` — `pistol_ammo: 24`, `shotgun_ammo: 12`, `rifle_ammo: 48`, `medkits: 2`
         6. Courtyard N `(9, 3, 0)`: `CacheKind::Mixed` — `pistol_ammo: 24`, `shotgun_ammo: 8`, `rifle_ammo: 24`, `medkits: 2`
         7. Courtyard S `(9, 15, 0)`: `CacheKind::Mixed` — `pistol_ammo: 24`, `shotgun_ammo: 8`, `rifle_ammo: 24`, `medkits: 2`
         8. Keep F1 `(11, 11, 1)`: `CacheKind::Mixed` — `pistol_ammo: 24`, `rifle_ammo: 48`, `medkits: 2`
   - **Site Finder (`find_fort_site(world, stage, near_spawn) -> Result<(Position, f32), &'static str>`):**
     - Pass 1: Spiral/ring search around `near_spawn` (stride `2`, radius up to `64` tiles) checking:
       - All tiles in `[ox-2 .. ox+21) × [oy-2 .. oy+21)` are inside playable valley bounds `[32..WORLD_SIZE-32)`, have no existing building (`building_id == 0`), and ground is not `Water` or `Mountain` or `Bridge`.
       - Terrain elevation span across `[ox-1 .. ox+20) × [oy-1 .. oy+20)`: `max_z - min_z <= 0.36`.
       - At least 1 walkable spawn tile exists in each of the 4 cardinal outer bands (distance `16..26` from fort center).
     - Pass 2 (fallback for unusually hilly seeds): Deterministic coarse scan across `[40..WORLD_SIZE-40)` (stride `6`), minimizing `max_z - min_z` among clear, dry, building-free sites with cardinal approach clearance; accept best site with `delta_z <= 0.42` (or smallest available).
     - Returns `(origin, foundation_z)` where `foundation_z = 0.5 * (min_z + max_z)`.

3. **`CountyStage` Extensions (`crates/zombiebox-core/src/action/county.rs`):**
   - Add `suppress_ambient_monsters: bool` field (default `false`), plus `CountyStage::new_with_options(world, seed, suppress_ambient_monsters: bool)` so `materialize_chunk` skips step 4 (`infected_sites`) when `suppress_ambient_monsters == true`.
   - In `stamp_custom_building` (`county.rs:2571-2588`), call `self.mark_chunk_dirty(spec.pos)` on every stamped cell so custom buildings are never evicted.
   - Add `pub(in crate::action) fn clear_outdoor_rect(&mut self, world: &World, min: Position, max: Position, surface: Option<Surface>)`: materializes covered chunks, clears F0 non-building props/trees/fences/streetlights to `TileKind::Empty` (`Material::None`), optionally paints `surface` (e.g. `Surface::Gravel`), calls `mark_chunk_dirty`, and bumps `terrain_version`.
   - Add `pub(in crate::action) fn add_custom_cache(&mut self, id: CacheId, pos: Tile3D, kind: CacheKind, loot: CacheLoot, protected: bool)`: pushes a `SupplyCache` into `self.caches` + `self.cache_index_by_id` and inserts `id` into `self.protected_cache_ids` if `protected`.

4. **Disabling Spot (`crates/zombiebox-core/src/action/robot.rs` & `action/mod.rs`):**
   - Add `Robot::disabled(pose: Pose, body: BodyState) -> Self` (`health: 0`, `active: false`, `behavior: RobotBehavior::Inactive`).
   - Add `robot_enabled: bool` field to `ActionGame` (default `true`; `false` in `fort_defense`).
   - Guard `sync_robot_region` (`if !self.robot_enabled { self.robot.set_active(false); return; }`), `self.robot.step(...)`, and `self.robot_enabled.then_some(&mut self.robot)` in `step_projectiles_with_humans` and `step_monsters_3d`.

5. **Starting Loadout & `ActionGame::fort_defense(seed)` (`crates/zombiebox-core/src/action/mod.rs`):**
   - `pub fn fort_defense(seed: u64) -> Result<Self, &'static str>` and `pub fn fort_defense_with_world(world: World) -> Result<Self, &'static str>`:
     - Creates `CountyStage::new_with_options(&world, seed, true)` with zero ambient monsters, no road packs, no vehicles (`Vehicles::default()`), and `robot_enabled: false`.
     - Calls `fort::find_fort_site` -> `fort::stamp_fort`, teleports/places player at `layout.player_spawn` facing North, updates visibility.
     - Starting inventory: `let mut inv = Inventory::for_new_run();` — if `option_env!("ZOMBIEBOX_DEBUG_LOADOUT") != Some("1")`, grants `Axe` + `Pistol` (8 loaded + 24 reserve = 32 rounds) + 1 medkit with `Pistol` equipped. (If debug loadout is enabled, keeps all 6 weapons and ensures at least 1 medkit.)
     - Keeps `rain_trial = false` so `ActionGame::environment()` uses the real seed-driven county calendar/daylight/weather (`EnvironmentLighting::County`).
     - Exposes `pub fn is_fort_defense(&self) -> bool` and `pub fn fort_layout(&self) -> Option<&FortLayout>` (for tests and Siege/Scavenger setup).

6. **Objective & HUD Base Types (`crates/zombiebox-core/src/action/types.rs`):**
   - Append to `ObjectiveKind` (`types.rs:736`):
     - `DefendFort = 7`
     - `FortBreather = 8`
   - Add `SiegeHud`:
     ```rust
     #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
     pub struct SiegeHud {
         pub wave: u8,
         pub total_waves: u8,
         pub breather_secs: u8,
         pub defenders_alive: u8,
         pub defenders_total: u8,
         pub active_wave: bool,
     }
     ```
   - Add `pub siege: Option<SiegeHud>` to `ActionHud` (`types.rs:1152`), defaulting to `None` outside siege scenarios.

---

### WP2: Scavenger `Defend` Duty & Multi-Floor 3D Combat

**Goal:** Extend the real county scavenger system (`scavengers.rs`) with a reusable `Defend` duty + custom fort garrison registration + cache resupply, and lift the same-floor targeting restriction in `step_scavenger_combat` with geometrically accurate 3D LOS and friendly-fire checks.

#### Files to Modify
- `crates/zombiebox-core/src/action/county/scavengers.rs`
- `crates/zombiebox-core/src/action/weapons.rs`
- `crates/zombiebox-core/src/action/mod.rs`
- `crates/zombiebox-core/src/action/county/scavengers/combat_tests.rs`

#### Concrete Design Details

1. **Reusable `GroupDuty` & `DefenseConfig` (`crates/zombiebox-core/src/action/county/scavengers.rs`):**
   - Define:
     ```rust
     #[derive(Clone, Debug)]
     pub(in crate::action) struct DefenderSpec {
         pub post: Tile3D,
         pub facing: Vec2,
         pub floor_role: crate::action::fort::FortPostRole,
         pub initial_loot: Vec<CacheLoot>,
     }

     #[derive(Clone, Debug)]
     pub(in crate::action) struct DefenseConfig {
         pub fort_min: Position,
         pub fort_max: Position,
         pub posts: Vec<(Tile3D, Vec2, crate::action::fort::FortPostRole)>,
         pub resupply_caches: Vec<CacheId>,
         pub breather_active: bool,
         pub active_threats: Vec<Tile3D>,
     }

     pub(super) enum GroupDuty {
         Scavenge,
         Defend(DefenseConfig),
     }
     ```
   - Add `duty: GroupDuty` field to `Group` (`scavengers.rs:47`, default `GroupDuty::Scavenge`).
   - Add `auto_activate_regions: bool` to `Population` (`scavengers.rs:71`, default `true` via a custom `Default` or `Population::new(auto_activate)`):
     - Guard `self.activate(world, focus, tick)` inside `Population::step` (`scavengers.rs:245`) and `CountyStage::activate_scavengers` (`scavengers.rs:1001`) with `if self.auto_activate_regions`.
   - Add `CountyStage::install_fort_defenders(&mut self, region: RegionKey, home: SitePlan, specs: &[DefenderSpec], config: DefenseConfig, auto_activate_regions: bool)`:
     - Builds a `GroupRoster<Human>` using `GroupId::Scavengers(region)` with `specs.len()` members (6 for Fort Defense).
     - Each member starts at `spec.post.center()` on `spec.post.floor`, `hp: 6`, `facing: spec.facing`, with `Inventory::new()` populated via `inventory.accept_loot(...)` from `spec.initial_loot`.
     - **6 Fort Defender Loadouts (mixed weapons + medkits):**
       - Slot 0 (F0 North Gate): Shotgun (4/16) + Pistol (8/24) + Axe + 1 medkit
       - Slot 1 (F0 South Gate): Shotgun (4/16) + Pistol (8/24) + Axe + 1 medkit
       - Slot 2 (F0 Courtyard Flex): Assault Rifle (24/72) + Axe + 1 medkit
       - Slot 3 (F1 2F North Overlook): Assault Rifle (24/72) + Pistol (8/24) + Axe + 1 medkit
       - Slot 4 (F1 2F East Overlook): Assault Rifle (24/72) + Pistol (8/24) + Axe + 1 medkit
       - Slot 5 (F1 2F South/West Overlook): Pistol (8/40) + Shotgun (4/16) + Axe + 1 medkit
     - Inserts the `Group` with `duty: GroupDuty::Defend(config)` and schedules a `Deadline` at `tick + 1`.
     - Calls `population.select_detailed(...)` immediately so all 6 defenders are active and rendered from tick 0.
   - Add `CountyStage::update_fort_defense_context(&mut self, breather_active: bool, threats: &[Tile3D])` and `CountyStage::fort_defender_counts(&self) -> (u8, u8)` (returning `(alive, total)` for `SiegeHud`).

2. **`Duty::Defend` Per-Tick Behavior (`scavengers.rs`):**
   - **Scheduler fix (`scavengers.rs:265`):**
     ```rust
     let next = if matches!(group.duty, GroupDuty::Scavenge)
         && group.target.is_none()
         && group.next_decision > event.tick
     {
         group.next_decision
     } else {
         event.tick.saturating_add(1)
     };
     ```
   - When `GroupDuty::Defend(ref config)`:
     - Keep existing door auto-close and fire-hazard fleeing (`fleeing` set).
     - For each living member `(id, human)` not currently fleeing:
       - **Priority 1 — Resupply:** Triggered if `(config.breather_active && needs_top_off(&human.inventory, human.hp))` OR `critically_low(&human.inventory, human.hp)` (zero firearm ammo across all owned firearms, or `hp <= 3 && medkits == 0`):
         - First draw any matching stock from `group.stock.equip(&mut human.inventory)`.
         - If still needy, find nearest unclaimed unprotected cache in `config.resupply_caches` via `stage.preview_scavenger_cache(cid)` (preferring same floor unless no same-floor cache remains).
         - Set `human.goal = Some(cache_tile)`. On arrival (`distance < 0.35` and `at.floor == cache_tile.floor`), wait `SEARCH_TICKS / 4` (30 ticks = 0.5s, quick tactical grab) or claim immediately after short search, call `stage.try_take_county_cache(cid, CacheClaimant::Scavenger, tick)`, directly apply `let rem = human.inventory.accept_loot(loot);` and deposit leftover `rem` into `group.stock.add_loot(rem)`.
       - **Priority 2 — Breach Response (Ground Defenders only):** If `!config.breather_active` and `floor_role == FortPostRole::PerimeterGround` and there is an active threat inside `fort_min..=fort_max` on F0 while this defender has no nearby threat within 5 tiles of its post:
         - Pick a walkable rally tile inside the courtyard 3–4 tiles from the breach threat (staying strictly inside `fort_min..=fort_max`), navigate via `self.pathfinder.find_human_path(stage, here, goal, &mut human.route)` (raising per-tick `search_budget` to `2` for `Defend` groups so multiple defenders can react promptly).
       - **Priority 3 — Hold Assigned Post:** Otherwise, `goal = assigned_post`. If `at != post || distance > 0.35`, pathfind back using `find_human_path` (supporting doors & stairs cleanly!) and step via `stage.move_body(..., MOVE_SPEED * DT, 0.25, false, false)`. Once at post and not firing (`human.firing_until <= tick`), smoothly face `post.facing`.
   - **Activity mapping in `scavenger_views` (`scavengers.rs:1231`):**
     - `Searching` while resupplying, `Traveling` while moving to breach/post/cache, `Holding` while stationed at post in `GroupDuty::Defend`.

3. **Lifting Same-Floor Combat Restriction & Fixing 3D Aim (`action/mod.rs:1759-1848` & `action/weapons.rs:718-752`):**
   - In `weapons.rs`:
     - Add `pub(super) fn scavenger_fire_at_point_3d(...)` (or update `scavenger_fire_3d` to take `muzzle_height: f32` and `aim_dir3: Vec3` directly) that passes the exact `(muzzle_pos, aim_dir3)` into `fire_or_swing_owned_3d` instead of going through `direct_player_aim_3d`'s eye-ray parallax.
     - Verify `trace_bullet_ray_3d` (`weapons.rs:1489`) already adds `UPPER_WINDOW_EXTRA_RANGE` when `from_floor > 0 && dir3.z < -0.05` and shatters `ColliderKind::WindowGlass` on hit.
   - In `action/mod.rs` (`step_scavenger_combat`):
     - Build `neutrals` once per defender (player, other local scavengers, active robot).
     - Remove `m.floor == person.pose.floor` filter!
     - Gather candidate targets: all `m` where `m.is_targetable()` and 3D distance to `person` `<= max_firearm_range + UPPER_WINDOW_EXTRA_RANGE` (`16.5`), sorted by 3D distance ascending.
     - For each candidate monster (up to a tight cap, e.g., check nearest 12 candidates so worst-case cost is tiny):
       - Compute `target_point = m.body.position.with_z(m.body.position.z + m.spec().height * 0.5)`.
       - Compute `downward_from_upper = person.pose.floor > 0 && target_point.z < person.base_z - 0.30`.
       - Compute `muzzle_h = if downward_from_upper { weapons::UPPER_LEDGE_MUZZLE_HEIGHT } else { WEAPON_MUZZLE_HEIGHT }` and `muzzle = person.pose.position.extend(person.base_z + muzzle_h)`.
       - Compute `aim = target_point - muzzle`, `dist3 = aim.length()`, `dz_feet = (m.body.position.z - person.base_z).abs()`.
       - Select best valid weapon from `[AssaultRifle, Pistol, Shotgun, Flamethrower, RocketLauncher, Axe]` that:
         1. Is owned and has ammo (or is `Axe`),
         2. Satisfies range: `dist3 <= weapon_spec(w).range + if downward_from_upper && matches!(w, Pistol | Shotgun | AssaultRifle | RocketLauncher) { UPPER_WINDOW_EXTRA_RANGE } else { 0.0 }`,
         3. Satisfies vertical band: for `Axe` (or unarmed shove), requires `dz_feet <= 0.78`; for `Flamethrower`, requires `dz_feet <= 0.90`,
         4. Passes 3D friendly-fire check (`human_segment_hit(&neutrals, muzzle, target_point, 0.0).is_none()`, plus existing Flamethrower width/reach check and RocketLauncher blast radius check),
         5. Passes 3D world LOS raycast: use `QueryFilter::LINE_OF_SIGHT` for bullets/rockets (so solid walls, sills, lintels, closed doors, and `BuildingSlab` floors STILL block, while intact glass windows can be shot through and shattered!), and `QueryFilter::DEFAULT` for `Flamethrower` and `Axe`.
       - Select the **first (nearest) candidate** with a valid weapon + clear 3D shot, equip that weapon, and fire via `scavenger_fire_at_point_3d`!
     - When no engageable target exists this tick, reload any owned firearm whose `mag < mag_capacity && reserve > 0` (not only `mag == 0`) so defenders top off during lulls/breathers!
   - Verify all existing tests in `crates/zombiebox-core/src/action/county/scavengers/combat_tests.rs` still pass, and add new tests for 2F-to-F0 firing through a window, floor-slab occlusion rejection, and vertical melee exclusion.

---

### WP3: Reusable Siege / Wave Spawner & Directional Convergence AI

**Goal:** Implement the reusable `SiegeController`, 5-wave escalating encounter table, deterministic 4-side perimeter spawn selection, active siege convergence stimulus so infected always converge and breach doors from all 4 sides, and win/loss integration.

#### Files to Create / Modify
- **Create** `crates/zombiebox-core/src/action/siege.rs`
- **Modify** `crates/zombiebox-core/src/action/ai.rs`
- **Modify** `crates/zombiebox-core/src/action/objectives.rs`
- **Modify** `crates/zombiebox-core/src/action/mod.rs`
- **Modify** `crates/zombiebox-core/src/lib.rs`

#### Concrete Design Details

1. **Reusable `SiegeController` (`crates/zombiebox-core/src/action/siege.rs`):**
   - Data structures:
     ```rust
     #[derive(Clone, Copy, Debug)]
     pub struct WaveSpec {
         pub shamblers: u8,
         pub brisks: u8,
         pub bloaters: u8,
         pub shooters: u8,
         pub breather_before_ticks: u16,
         pub spawn_interval_ticks: u8,
     }

     pub const FORT_DEFENSE_WAVES: [WaveSpec; 5] = [
         // Wave 1 (160): probing perimeter from all 4 sides
         WaveSpec { shamblers: 128, brisks: 32, bloaters: 0, shooters: 0, breather_before_ticks: 360, spawn_interval_ticks: 18 },
         // Wave 2 (224): fast flankers + first ranged pressure
         WaveSpec { shamblers: 112, brisks: 80, bloaters: 0, shooters: 32, breather_before_ticks: 600, spawn_interval_ticks: 15 },
         // Wave 3 (288): Bloater breachers enter the siege
         WaveSpec { shamblers: 112, brisks: 80, bloaters: 48, shooters: 48, breather_before_ticks: 600, spawn_interval_ticks: 14 },
         // Wave 4 (352): sustained mixed pressure on all 4 gates
         WaveSpec { shamblers: 96, brisks: 112, bloaters: 64, shooters: 80, breather_before_ticks: 600, spawn_interval_ticks: 12 },
         // Wave 5 (448): final all-archetype siege
         WaveSpec { shamblers: 128, brisks: 128, bloaters: 96, shooters: 96, breather_before_ticks: 600, spawn_interval_ticks: 10 },
     ];
     ```
     - `pub const MAX_CONCURRENT_SIEGE_MONSTERS: usize = 28;` (caps live count for smooth 60 Hz mobile frame pacing; queued infected spawn as slots open up).
   - State machine (`SiegePhase`):
     - `Breather { next_wave: usize, ticks_remaining: u16 }`
     - `ActiveWave { wave_index: usize, pending: VecDeque<(MonsterKind, CardinalSide)>, spawn_cooldown: u8, wave_total: u16 }`
     - `Victory`
   - **Deterministic 4-Side Spawn Queue & Cardinal Placement:**
     - For each wave, build `pending` deterministically from `seed ^ wave_index` by interleaving archetypes across `[North, East, South, West]` (round-robin with seeded shuffle per wave) so **every single wave attacks from all four sides**!
     - Precompute (and verify against live walkability) cardinal perimeter spawn pools for each `CardinalSide` at `fort_defense` creation:
       - For each side (e.g., North: `y in origin.y - 18 ..= origin.y - 10`, `x in origin.x - 4 ..= origin.x + 22`), collect outdoor F0 tiles where `stage.is_walkable(tile, false)`, `stage.building_id(tile) == 0`, `surface != Surface::Water`, terrain grade `<= 0.70`, and no existing monster/player within `1.2` tiles.
       - Guarantee at least 6 valid spawn tiles per side (expanding search band out to `28` tiles if a river/hill clips part of one side).
     - Allocate IDs via `county.alloc_monster_id()`, track active wave membership in `wave_members: HashMap<MonsterId, CardinalSide>`, and record `Monster::new_in_world(...)`.
   - **Directional Convergence AI (No Idle Wandering Outside Sight Range):**
     - Add a small helper in `crates/zombiebox-core/src/action/ai.rs`:
       ```rust
       pub(in crate::action) fn direct_monster_investigate(
           monster: &mut Monster,
           target: Tile3D,
           linger_ticks: u16,
       )
       ```
       which sets `AwarenessState::Investigate { target, priority: 3, linger_ticks }`, updates `facing` toward `target` if not currently moving, and marks `monster.path_dirty = true` — **only** when the monster is in `Wander` or `Investigate` (never interrupting `Alert`, `Attack`, or `DyingSwell`).
     - On spawn: immediately call `direct_monster_investigate` targeting the **inside apron** of the monster's assigned cardinal gate (`gate.inside_apron`). Because `Pathfinder::find_path` traverses `TileObstruction::DoorClosed` with `COST_CLOSED_DOOR = 45` (far cheaper than walking 20+ tiles around), infected march straight to their cardinal gate and bash it down (`ai.rs:2047-2075`), or vault through any flanking broken window (`COST_BROKEN_WINDOW = 22`).
     - **Staggered Siege Rally Refresh (every 30 ticks, staggered by `m.id.0 % 30 == tick % 30`):**
       - For each alive wave monster in `Wander`, or in `Investigate` with `linger_ticks < 90` and `!m.has_los`:
         - If monster is still outside `fort_bounds`: target `gate.inside_apron` (or nearest breached/open gate if its own gate is crowded).
         - If monster is already inside `fort_bounds`: target the nearest living defender/player tile (including 2F tiles so `Pathfinder` routes them through Keep doors and up the stairs!).
       - Note on `Pathfinder::MAX_ASTAR_EXPANSIONS`: currently `384` (`ai.rs:43`). Verify in tests that a zombie 24 tiles outside a closed fort gate reaches the gate cleanly within `384` expansions; if a cluttered terrain/forest seed hits the expansion cap before reaching the gate, either step via an intermediate rally waypoint (`gate.outside_apron` -> `gate.inside_apron`) or raise `MAX_ASTAR_EXPANSIONS` conservatively (e.g. `512` — still tiny in CPU time since `MAX_REPATHS_PER_TICK = 4`). Using a 2-stage waypoint (`outside_apron` when distance > 10 tiles, then `inside_apron` once within 10 tiles, then `nearest_defender_or_player` once inside courtyard) keeps A* paths short (<12 tiles) and 100% reliable even on rough terrain without increasing A* budget!
   - **Wave Progression, Win State & HUD Accounting (`action/mod.rs`):**
     - Hook `self.step_siege()` into `ActionGame::step_impl` right after dead-monster compaction (`action/mod.rs:1738`) and before outcome evaluation (`action/mod.rs:1740`):
       - Prune dead/non-swelling IDs from `siege.wave_members`.
       - When `ActiveWave` has `pending.is_empty()` and `wave_members.is_empty()` (note: Bloaters in `DyingSwell` stay in `self.monsters`, so victory/next breather waits for the final Bloater burst to resolve!):
         - If `wave_index + 1 == waves.len()` -> transition to `SiegePhase::Victory`.
         - Else -> transition to `SiegePhase::Breather { next_wave: wave_index + 1, ticks_remaining: waves[wave_index + 1].breather_before_ticks }`.
       - Update `county.update_fort_defense_context(siege.is_breather(), &live_threat_tiles)` so WP2 defenders know when breathers start and where active interior threats are!
       - Update `self.zombies_total` during each active wave to `wave_total` (so `zombies / zombies_total` in legacy HUDs cleanly shows remaining vs wave size, or `0 / 0` during breathers).
     - Add `Objective::SurviveSiege` variant in `crates/zombiebox-core/src/action/objectives.rs` (or let `ActionGame::step_impl` check `self.siege.as_ref().is_some_and(SiegeController::is_victory)`):
       - Outcome precedence stays identical to `action/mod.rs:1746`: `if self.health == 0 { Dead } else if objective_complete || siege_victory { Won }`.
       - `hud().objective_kind` maps `SiegePhase::Breather` -> `ObjectiveKind::FortBreather`, `SiegePhase::ActiveWave` -> `ObjectiveKind::DefendFort`, `Won` -> `ObjectiveKind::Won`, `Dead` -> `ObjectiveKind::Dead`.
       - Add `ActionGame::siege_status(&self) -> [u8; 6]` returning `[wave_1based, total_waves, breather_secs, defenders_alive, defenders_total, flags]` (all zeroes outside siege scenarios; `flags` bit 0 = `active_wave`, bit 1 = `is_siege_scenario`).

---

### WP4: Web Host, FFI, Mobile UI, Desktop Viewer & Wire/HUD Integration

**Goal:** Wire Fort Defense across all four hosts (`zombiebox-web`, `zombiebox-ffi`, `apps/web`, `apps/mobile`, and `zombiebox-render3d/examples/viewer.rs`) while preserving 100% backwards compatibility with `ZBF2`–`ZBF8` and `zombiebox.h`.

#### Files to Modify
- `crates/zombiebox-web/src/main.rs`
- `apps/web/action.js`
- `apps/web/index.html` (only if minor HUD label/aria tweak needed; existing `#hud-eyebrow`, `#hud-objective`, `#hud-threats`, `#hud-caches`, `.robot-panel` already exist!)
- `crates/zombiebox-ffi/include/zombiebox.h`
- `crates/zombiebox-ffi/src/action.rs`
- `apps/mobile/android/zombiebox_jni.c`
- `apps/mobile/android/app/src/main/java/game/zombiebox/mobile/NativeGame.java`
- `apps/mobile/android/app/src/main/java/game/zombiebox/mobile/ZombieboxSurfaceView.kt`
- `apps/mobile/specs/ZombieboxSurfaceNativeComponent.ts`
- `apps/mobile/App.tsx`
- `crates/zombiebox-render3d/examples/viewer.rs`

#### Concrete Design Details

1. **Web Host (`crates/zombiebox-web/src/main.rs`):**
   - `handle_action_create` (`main.rs:771`): add `ScenarioBackend::FortDefense => match ActionGame::fort_defense_with_world(state.county_world(seed)) { Ok(game) => game, Err(message) => return response_conn(422, "text/plain", message.as_bytes(), keep_alive) }`.
   - `handle_action_teleport` (`main.rs:879`): guard with `&& !session.game.is_fort_defense()`.
   - `action_run_json` (`main.rs:1481`):
     ```rust
     let mode = match game.mode() {
         ActionMode::BirchStreet => "birch",
         ActionMode::County if game.is_rain_trial() => "rain",
         ActionMode::County if game.is_fort_defense() => "fort-defense",
         ActionMode::County => "county",
     };
     ```
   - **Additive `ZBF9` Frame Format (preserving `ZBF2`–`ZBF8` byte-for-byte):**
     - `ZBF2` (64B header) .. `ZBF7` (88B header) .. `ZBF8` (88B header + pixels + trailing spatial audio `u32`s) remain **completely untouched**.
     - Add `encode_zbf9_frame`: starts from `encode_zbf7_frame(game, w, h, audio.centered, &[])`, overwrites magic to `b"ZBF9"`, appends `game.siege_status()` (6 bytes at offsets `88..94`: `[wave, total_waves, breather_secs, defenders_alive, defenders_total, siege_flags]`), appends `pixels`, and appends trailing `audio.spatial` `u32` words (matching `ZBF8`).
     - Accept `format=zbf9` in frame route handler alongside `zbf2`..`zbf8`.
   - Update `catalog_serves_and_launches_exact_ids` (`main.rs:1921`) to launch `["county", "birch", "birch-edited", "rain", "fort-defense"]`.

2. **Browser Client (`apps/web/action.js`):**
   - Request `format=zbf9` on frame fetches; extend ZBF decoder (`action.js:990-1095`) to detect `ZBF9` (`headerSize = 94`, reading `siegeWave`, `siegeTotalWaves`, `siegeBreatherSecs`, `siegeDefendersAlive`, `siegeDefendersTotal`, `siegeFlags` at bytes `88..94`, and trailing spatial cues after pixels just like `ZBF8`).
   - Hide `.robot-panel` when Spot is disabled (`hud.robotHealth === 0 && hud.robotBehavior === 10 && (hud.robotFlags & 1) === 0`).
   - HUD updates (`updateHud`, `objectiveTextFor`):
     - When `state.runMode === "fort-defense"` (or `(hud.siegeFlags & 2) !== 0`):
       - `hudEyebrow`: `FORT DEFENSE · WAVE ${hud.siegeWave}/${hud.siegeTotalWaves}` (or `FORT DEFENSE · PREP` during initial breather).
       - `objectiveTextFor`:
         - `objectiveKind === 7` (`DefendFort`): `Hold the fort — Wave ${hud.siegeWave}/${hud.siegeTotalWaves} (${hud.zombies} left)`
         - `objectiveKind === 8` (`FortBreather`): `Breather — Wave ${hud.siegeWave}/${hud.siegeTotalWaves} in ${hud.siegeBreatherSecs}s · Resupply`
         - `objectiveKind === 2` (`Won`): `Fort held — all ${hud.siegeTotalWaves || 5} waves cleared`
         - `objectiveKind === 3` (`Dead`): `Survivor lost`
       - `hudThreats`: `WAVE ${hud.siegeWave}/${hud.siegeTotalWaves} · ${hud.zombies} LEFT · ALLIES ${hud.siegeDefendersAlive}/${hud.siegeDefendersTotal}`.
       - `hudCaches`: show `CACHES ${hud.cachesFound}/${hud.cachesTotal}` (just like Birch!) so players can track fort supply caches.
   - Modal copy (`openModal`, `action.js:851-867`):
     - `won` when `state.runMode === "fort-defense"`: title `"Fort Held"`, copy `"You and your allied defenders survived all 5 waves. Replay this seed or try a new one."`
     - `dead` when `state.runMode === "fort-defense"`: title `"Fort Fallen"`, copy `"The horde overwhelmed the compound. Adjust your seed and hold the line again."`

3. **Native FFI & Android Bridge (`zombiebox.h`, `zombiebox-ffi/src/action.rs`, `zombiebox_jni.c`, `NativeGame.java`, `ZombieboxSurfaceView.kt`, `ZombieboxSurfaceNativeComponent.ts`, `App.tsx`):**
   - `zombiebox.h`:
     - Append `ZB_OBJECTIVE_DEFEND_FORT = 7`, `ZB_OBJECTIVE_FORT_BREATHER = 8` to `enum ZbObjectiveKind` (`zombiebox.h:98`).
     - Declare `ZbAction *zb_action_v2_create_fort_defense(uint64_t seed);` and `bool zb_action_siege_status(const ZbAction *run, uint8_t *out);` (writes 6 bytes; zero changes to existing `ZbActionFrameOutput` or `ZbActionFrameOutputV3` structs!).
   - `zombiebox-ffi/src/action.rs`:
     - Implement `zb_action_v2_create_fort_defense` and `zb_action_siege_status`.
     - Wire `Some(ScenarioBackend::FortDefense) => zb_action_v2_create_fort_defense(seed)` in `zb_action_v2_create_scenario` (`action.rs:503`).
   - Android JNI + Kotlin + TS:
     - Add `NativeGame_siegeStatus` in `zombiebox_jni.c` returning a packed `jlong` (exact same pattern as `NativeGame_environment` at `zombiebox_jni.c:308`!), declare `static native long siegeStatus(long handle);` in `NativeGame.java`, forward `siegeLow` / `siegeHigh` (or individual `siegeWave`, `siegeTotalWaves`, `siegeBreatherSecs`, `siegeDefendersAlive`, `siegeDefendersTotal`, `siegeFlags` Int32 fields) in `ZombieboxSurfaceView.kt` and `ZombieboxSurfaceNativeComponent.ts`.
     - Update `apps/mobile/App.tsx`:
       - Add `'fort_defense'` to `ScenarioBackend` (`App.tsx:32`).
       - Add `fort_defense` entry to `menuContentByScenario` (`App.tsx:146`) with Fort Held / Fort Fallen win/dead copy.
       - Update `objectiveEyebrow`, `objectiveText`, threat readout, and `menuLocationLabel` for `scenarioKind === 'fort_defense'`.
       - Hide the `robotPanel` when `robotHealth === 0 && (robotFlags & 1) === 0 && hud?.robotBehavior === 10` (or `scenarioKind === 'fort_defense'`).

4. **Desktop Viewer (`crates/zombiebox-render3d/examples/viewer.rs`):**
   - Add `--fort-defense` CLI argument (and `F` restart hotkey / window title showing `Fort Defense · Wave W/T · Allies A/B · HP ...`) so developers can launch `cargo run -p zombiebox-render3d --example viewer --features viewer -- --fort-defense --seed 42` for fast interactive GPU playtesting and cutaway inspection.

---

### WP5: Automated Tests, Completion Checks & `docs/product-decisions.md`

**Goal:** Build comprehensive deterministic unit/integration tests across crates, run cross-platform checks, and update `docs/product-decisions.md` per `AGENTS.md`.

#### Files to Create / Modify
- **Create** `crates/zombiebox-core/tests/fort_defense.rs`
- **Modify** `crates/zombiebox-core/src/action/county/scavengers/combat_tests.rs`
- **Modify** `crates/zombiebox-web/src/main.rs` (tests)
- **Modify** `crates/zombiebox-ffi/src/action.rs` (tests)
- **Modify** `docs/product-decisions.md`

#### Automated Test Coverage Matrix
1. **Fort Geometry & Doorway Invariants (`crates/zombiebox-core/tests/fort_defense.rs`):**
   - Multi-seed audit across `seeds = [1, 7, 42, 99, 1337, 2026]`:
     - `ActionGame::fort_defense(seed)` succeeds deterministically; replaying the same seed produces identical fort origin, `foundation_z`, cache IDs/positions, defender positions, and Wave 1 spawns.
     - All 4 cardinal outer gates + 4 Keep doors pass bilateral `0.23m` capsule sweep (closed blocks, open passes) and `|foundation_z - outside_terrain_z| <= 0.22`!
     - Courtyard tiles have `building_id == 0`, `rain_exposed == true`, and zero overhead roof colliders (`is_roof == true`).
     - Keep F1 has solid `BuildingSlab` support, valid bidirectional `stair_links` between `stairs_bottom` and `stairs_top`, and clear stair landings.
     - Spot is disabled (`!game.robot().active && game.robot().health == 0 && !game.command_robot(RobotCommand::Recall)`).
     - Environment uses real `EnvironmentLighting::County` with `date.is_some()` (not `AuthoredDusk` or `AuthoredDaylight`).
     - Starting loadout has `Pistol` + `Axe` (and `ZOMBIEBOX_DEBUG_LOADOUT` invariant verified).
2. **Scavenger `Defend` Duty, Multi-Floor Combat & Cache Resupply (`combat_tests.rs` & `fort_defense.rs`):**
   - 2F defender fires downward through Keep F1 embrasure and hits/damages an F0 infected in the courtyard/gate, while a zombie directly underneath the F1 floor slab is rejected by `BuildingSlab` occlusion (and does NOT prevent shooting a second visible courtyard zombie!).
   - 2F defender does NOT select `Axe` against an F0 zombie below it.
   - Friendly-fire safety: defender holds fire when the player or another defender stands in the 3D shot corridor between 2F muzzle and F0 target.
   - Breather/low-ammo resupply: emptying a defender's firearm reserve during a breather causes them to walk to an unprotected fort cache, claim it atomically via `try_take_county_cache`, gain ammo, and return to their assigned post—while **protected** player weapon caches remain untouched by scavengers!
   - Ground defender responds to a breach inside the courtyard and returns to post once cleared.
3. **5-Wave Siege, Directional Convergence & Win/Loss (`fort_defense.rs`):**
   - Initial breather counts down to Wave 1 (`ObjectiveKind::FortBreather` -> `ObjectiveKind::DefendFort`).
   - Every wave spawns infected across **all 4 cardinal sides** (`N/E/S/W`).
   - Directional convergence: stepping headless ticks with zero player movement/noise causes outside wave infected to march toward the fort, bash down closed cardinal gates, enter the courtyard, and engage defenders/player (never stalling indefinitely in `Wander`).
   - Full 5-wave completion test: clearing waves 1..=5 advances through each breather (`wave 1 -> breather -> wave 2 -> ... -> wave 5`) and transitions to `ActionOutcome::Won` (`ActionEvent::Won`, `ObjectiveKind::Won`) only after Wave 5's final infected (including Bloater swell fuse!) is resolved.
   - Player death transitions to `ActionOutcome::Dead` (`ActionEvent::Died`, `ObjectiveKind::Dead`), and simultaneous death + last-zombie kill resolves as `Dead`.
4. **Cross-Platform & Build Verification:**
   - `cargo test -p zombiebox-core` (including `--test fort_defense`)
   - `cargo test -p zombiebox-web` (verify `ZBF2`–`ZBF8` byte-compatibility + `ZBF9` siege header + `/api/scenarios` includes `fort-defense` + `POST /api/action/runs` with `mode=fort-defense&seed=42`)
   - `cargo test -p zombiebox-ffi` (verify `zb_action_v2_create_scenario(42, "fort-defense")` + `zb_action_siege_status`)
   - `cargo test -p zombiebox-render3d --lib` (and offscreen GPU capture / visual inspection of Fort Defense F0 courtyard + 2F Keep cutaway + defenders if GPU is available)
   - `cd apps/mobile && npx tsc --noEmit` (verify React Native TypeScript types)
5. **`docs/product-decisions.md` Update:**
   - Add a **Fort Defense** entry under `## Current build` (or `## Planned milestones and completion checks` checked/unchecked per verification status) documenting the scenario, reusable fort/defender/siege architecture, and concrete player-visible completion checks (launch with seed, verify daylight/weather, 6 allies holding F0/2F posts with no Spot, 2F cross-floor fire, 4-side breaching waves, breather cache resupply, 5-wave win modal, and death loss modal on browser and Android).

---

## 5. Explicit Inter-WP Contracts & Interfaces

To allow parallel or clean sequential delegation with minimal merge conflicts, lock these exact signatures in WP1:

| Boundary | Exact Symbol / Signature | Producer | Consumer(s) |
| :--- | :--- | :--- | :--- |
| Fort blueprint | `action::fort::{CardinalSide, FortPostRole, FortGate, FortPostSpec, FortCacheSpec, FortLayout, find_fort_site, stamp_fort}` | WP1 | WP2, WP3, WP5 |
| Custom caches & clearing | `CountyStage::clear_outdoor_rect`, `CountyStage::add_custom_cache`, `CountyStage::new_with_options` | WP1 | WP1, WP2, WP3 |
| Fort defender install | `CountyStage::install_fort_defenders(region, home, specs, config, auto_activate)` | WP2 | WP1/WP3 wiring in `ActionGame::fort_defense` |
| Fort defender runtime sync | `CountyStage::update_fort_defense_context(breather_active: bool, threats: &[Tile3D])`, `CountyStage::fort_defender_counts() -> (u8, u8)` | WP2 | WP3 (`step_siege` + `ActionGame::hud`) |
| Siege rally helper | `ai::direct_monster_investigate(monster: &mut Monster, target: Tile3D, linger_ticks: u16)` | WP3 | WP3 (`siege.rs`) |
| Siege HUD & wire status | `ActionHud::siege: Option<SiegeHud>`, `ObjectiveKind::{DefendFort, FortBreather}`, `ActionGame::siege_status(&self) -> [u8; 6]`, `ActionGame::is_fort_defense(&self) -> bool` | WP1 (types) + WP3 (values) | WP4 (Web, FFI, Mobile, Viewer), WP5 |
| Scenario launch | `ScenarioBackend::FortDefense`, `ActionGame::fort_defense(seed: u64) -> Result<Self, &'static str>`, `ActionGame::fort_defense_with_world(world: World) -> Result<Self, &'static str>` | WP1 | WP4, WP5 |

**`siege_status()` 6-Byte Wire Layout (shared by `ZBF9` bytes `88..94` and `zb_action_siege_status`):**
- `byte[0]`: `wave` (`1..=total_waves`, or upcoming wave number during breather; `0` if not a siege)
- `byte[1]`: `total_waves` (`5` for Fort Defense; `0` if not a siege)
- `byte[2]`: `breather_secs` (`0..=255`, ceiling seconds remaining in breather; `0` during active wave)
- `byte[3]`: `defenders_alive` (`0..=255`)
- `byte[4]`: `defenders_total` (`0..=255`)
- `byte[5]`: `flags` (`bit 0` = active wave, `bit 1` = siege scenario active, `bit 2` = victory)

---

## 6. Risks, Edge Cases & Mitigations

| Risk / Edge Case | Root Cause | Concrete Mitigation |
| :--- | :--- | :--- |
| **Roof accidentally covers the courtyard** | `action_adapter.rs:1289` and `buildings.rs:396` roof every `building_id > 0` cell lacking a same-building cell above it. | Stamp Outer Perimeter Wall and Central 2F Keep as two separate `BuildingInfo`s; omit courtyard floor tiles from `cells` so courtyard stays `building_id == 0` (open sky). |
| **Vertical step blocks fort doorways on sloped terrain** | `MoveParams::max_step_up = 0.22m`, while county terrain has Seattle-style hills. | `find_fort_site` requires `max_z - min_z <= 0.36m` across footprint + gate aprons and sets `foundation_z = avg`, capping step delta to `<= 0.18m`. Enforce in multi-seed capsule sweep test. |
| **Fort straddles chunk boundaries & gets evicted** | `19×19` exceeds `CHUNK_SIZE = 16`, and `stamp_custom_building` didn't remove chunks from `evictable_chunks`. | Call `self.mark_chunk_dirty(pos)` in `stamp_custom_building` and `clear_outdoor_rect`. |
| **2F defenders fail to shoot downward or fixate on occluded F0 zombies** | `step_scavenger_combat` had `m.floor == person.pose.floor`, picked single nearest before LOS, and used `direct_player_aim_3d` eye/muzzle parallax. | Iterate nearest `<= 12` 3D targets across all floors, use `UPPER_LEDGE_MUZZLE_HEIGHT` (`0.84m`) + `UPPER_WINDOW_EXTRA_RANGE` (`+2.5m`), check 3D LOS + friendly fire per candidate, and fire directly along exact `aim_dir3`. |
| **Ambient county scavengers crowd `DETAIL_LIMIT = 24` or loot fort caches** | `Population::step` auto-activates nearby county regions every tick. | Add `Population::auto_activate_regions: bool` (`false` in Fort Defense) and scope fort defender resupply to `DefenseConfig::resupply_caches`. |
| **Defenders sleep 300 ticks instead of reacting** | `scavengers.rs:265` sleeps until `next_decision` when `group.target.is_none()`. | Exempt `GroupDuty::Defend` from the 300-tick sleep so defenders reschedule every tick (`event.tick + 1`). |
| **Scavengers steal player's only Shotgun/Rifle/Flamethrower/Rocket Launcher** | Unprotected caches are claimable by scavengers. | Mark the 4 specialty weapon caches `protected: true` (`protected_cache_ids`) and provide 4 unprotected shared ammo/medkit resupply caches (`protected: false`). |
| **Wave zombies stall outside sight range or fail A* expansion cap** | Default `Wander` does not converge; long paths around closed walls can hit `MAX_ASTAR_EXPANSIONS = 384`. | Two-stage siege rally (`outside_apron` -> `inside_apron` -> `nearest_defender_or_player`) refreshed every 30 ticks for any wave zombie in `Wander` or expiring `Investigate`. |
| **Ambient county zombies or Spot corrupt wave count / combat** | `CountyStage::new` spawns chunk monsters; `ActionGame` spawns Spot by default. | `CountyStage::new_with_options(..., suppress_ambient_monsters: true)` and `ActionGame::robot_enabled = false` (`Robot::disabled`). |
| **Existing web/FFI tests or legacy clients break** | `zombiebox-web::tests::catalog_serves_and_launches_exact_ids`, `ZBF2`–`ZBF8` header size assertions, and `ZbActionFrameOutput` struct layout in `host.c`. | Keep `ZBF2`–`ZBF8` and `ZbActionFrameOutput`/`V3` byte-for-byte unchanged; add opt-in `ZBF9` + `zb_action_siege_status`; update exact scenario list test in `zombiebox-web/src/main.rs`. |

---

## 7. Follow-Ups for Procedural County Forts & Mid-Run Defense Events

The core mechanics introduced for Fort Defense—multi-floor scavenger 3D combat (`step_scavenger_combat` + `AimOverride::ExplicitRay`), `GroupDuty::Defend`, `action::fort`, and `action::siege`—are designed as reusable building blocks. When promoting forts and defense encounters into the main procedural county, the following follow-ups remain:

1. **Parameterize or diversify fort blueprints (`action::fort`):**
   - `FortBlueprint::standard()` currently generates a fixed `19×19` courtyard with a central `7×7` 2-story Keep. To place varied fortified compounds across a procedural county (small roadblocks, walled gas-station outposts, large survivor compounds), derive cell/gate/window/post coordinates from blueprint dimensions or add an enum/registry of blueprint templates that all emit `FortLayout`.
2. **Promote fort placement from runtime stamping to `world/` site generation:**
   - Currently `stamp_fort` stamps onto `CountyStage` at scenario start via `stamp_custom_building` + `clear_outdoor_rect`. Promoting fort layouts into `world/` (chunk/site generation) lets procedural forts appear deterministically in the Field Atlas before chunks stream, integrate with county road connections, and stream cleanly without pre-dirtying chunks.
3. **Trigger mid-run defense events in County (`action::siege`):**
   - `SiegeController::new(seed, waves, max_concurrent, layout, stage)` already accepts arbitrary wave tables and `FortLayout`s, but `ActionGame` currently initializes a single `Option<SiegeController>` at scenario start and maps `SiegePhase::Victory` to `ActionOutcome::Won`.
   - For mid-run county encounters, add a proximity/interaction trigger (e.g., entering a defended settlement or activating a radio/flare) that spawns a `SiegeController` around that site's `FortLayout` and hooks `SiegePhase::Victory` to an in-world reward/state transition rather than ending the county run.
4. **Coexisting `Defend` garrisons and roaming `Scavenge` factions:**
   - `GroupDuty::Defend` already runs inside `Population` alongside `GroupDuty::Scavenge`; when enabling both simultaneously (`auto_activate_regions = true`), verify `DETAIL_LIMIT = 24` budget allocation so garrison defenders don't starve nearby roaming scavenger squads (or raise/partition the detail budget for active settlements).
5. **Expanded zombie breaching & player fort repair (optional future gameplay):**
   - Zombies currently bash closed doors (`WoodDoor`), vault broken F0 windows, and breach walls/windows via Bloater blasts. Extending monster breaching to intact windows/fences/barricades—or allowing players/defenders to repair or barricade breached gates during breathers—can plug directly into `FortLayout::gates` and `SiegePhase::Breather`.
6. **Physical Android handset validation & visual review:**
   - Exercise Fort Defense on a physical Android handset and in Chrome to verify 60 Hz frame pacing with up to 28 live infected with 6 active defenders, 2F cutaway readability, directional audio panning/muffling, and touch HUD layout (tracked in `docs/product-decisions.md`).
