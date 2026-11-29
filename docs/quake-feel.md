I think Zombiebox is actually quite well positioned to become a Quake-like game. **I'd evolve your existing engine into a fast, fully 3D FPS engine rather than migrate the game to the original Quake engine.**

Having looked at the current repository, you've already implemented much of the infrastructure necessary. The project has evolved considerably beyond its original isometric architecture.

The end result could be something like **Quake meets Project Zomboid and STALKER**:

- Fast, fluid, momentum-based movement and satisfying shooting.
- Procedurally generated towns, highways, forests and buildings.
- Destructible environments with interacting elemental systems.
- Motorcycles and other vehicles.
- Autonomous NPCs, robot companions and eventually robotic swarms.
- An interconnected survival sandbox rather than a sequence of handcrafted levels.

None of these features inherently conflicts with Quake-style gameplay.

## **1. How difficult would it be?**

Quake-style movement and jumping

Moderate

First-person shooting and weapon feel

Moderate

Quake-style lighting and visual presentation

Moderate

General-purpose 3D collision and geometry

Hard

Adapting existing procedural worlds

Moderate–hard

Migrating everything to an actual Quake engine

Very hard

The important distinction is that **Quake's game feel does not require Quake's engine architecture.** Its movement algorithms, collision response, weapon feedback, camera behavior and encounter design can all be implemented independently of its BSP map format, renderer and scripting system.

## **2. What you already have**

Your latest code is surprisingly close to a suitable foundation for a first-person shooter.

| Existing system                  | Migration approach |
| -------------------------------- | ------------------ |
| Rust 60 Hz simulation            | Keep               |
| wgpu 3D renderer                 | Keep               |
| Procedural county generation     | Keep               |
| Terrain elevation and slopes     | Keep               |
| Chunk streaming                  | Keep, optimize     |
| 3D body positions and velocities | Keep               |
| Gravity and falling physics      | Extend             |
| Swept collision detection        | Extend             |
| First-person camera              | Improve            |
| First-person weapon rig          | Improve            |
| Hitscan and projectile combat    | Adapt              |
| Destructible structures          | Keep               |
| Fire, water, thermal systems     | Keep               |
| Zombie AI and pathfinding        | Extend             |
| Spot companion AI                | Keep               |
| Motorcycle physics               | Keep               |
| Android native integration       | Keep               |

In particular, these existing files are important:

- [spatial/kinematics.rs](https://github.com/naclonts/zombiebox/blob/main/crates/zombiebox-core/src/spatial/kinematics.rs?utm_source=chatgpt.com) — continuous movement, collision, gravity, slopes, steps and landing.
- [spatial/query.rs](https://github.com/naclonts/zombiebox/blob/main/crates/zombiebox-core/src/spatial/query.rs?utm_source=chatgpt.com) — shared spatial interface supporting raycasts, sphere casts and colliders.
- [camera.rs](https://github.com/naclonts/zombiebox/blob/main/crates/zombiebox-render3d/src/camera.rs?utm_source=chatgpt.com) — five camera modes, projection, look controls and frustum culling.
- [player_rig.rs](https://github.com/naclonts/zombiebox/blob/main/crates/zombiebox-render3d/src/player_rig.rs?utm_source=chatgpt.com) — already has a dedicated first-person weapon rendering function.
- [action/weapons.rs](https://github.com/naclonts/zombiebox/blob/main/crates/zombiebox-core/src/action/weapons.rs?utm_source=chatgpt.com) — already supports 3D bullet tracing, projectiles, blasts and material damage.

You're no longer starting with a fundamentally 2D engine. You have a 3D simulation with some remaining tile-based architectural constraints and gameplay conventions inherited from the isometric game.

## **3. What makes Quake feel like Quake?**

I'd separate the game feel into four independently implementable systems.

### **A. Movement physics**

This is probably the single biggest improvement you could make.

Currently, `step_player_movement()` in `action/mod.rs` computes horizontal velocity directly from movement input:

```
let horiz_vel =
    dir * (mag * PLAYER_MAX_SPEED * speed_mult)
    + self.player_knockback * (1.0 / DT);
```

That is effectively input-driven velocity rather than momentum-driven movement.

Quake instead accelerates an existing velocity toward a desired direction, applying friction when grounded and different acceleration rules when airborne.&#x20;

[image](https://www.google.com/s2/favicons?domain=https://github.com\&sz=32)

GitHub+1



### **Movement model comparison**

Conceptual comparison on level ground, excluding other forces.

I'd implement:

- Ground acceleration and friction.
- Air acceleration and air strafing.
- Jumping and bunny hopping.
- Momentum-preserving wall sliding.
- Step-slide movement.
- Rocket jumping.
- Surface-dependent traction.
- Optional crouching and swimming.

The good news is that your `BodyState` already has position, velocity, heading, pitch, roll and grounded/airborne state. Your kinematic solver even explicitly handles upward jump impulses.

I'd introduce a new module:

```
spatial/
    kinematics.rs
    locomotion.rs       # NEW
    collision.rs
    support.rs
    query.rs
```

The new locomotion controller could use the existing kinematic solver initially, rather than replacing collision physics outright.

An independent implementation of the basic directional acceleration algorithm looks like this:

```
fn accelerate(
    velocity: Vec3,
    wish_dir: Vec3,
    wish_speed: f32,
    acceleration: f32,
    dt: f32,
) -> Vec3 {
    let current_speed = velocity.dot(wish_dir);
    let remaining = wish_speed - current_speed;

    if remaining <= 0.0 {
        return velocity;
    }

    let gain = (acceleration * wish_speed * dt)
        .min(remaining);

    velocity + wish_dir * gain
}
```

The interesting property of this algorithm is that it limits speed in the requested direction rather than simply limiting total velocity. That enables advanced movement techniques involving strafing and jumping.

You could also integrate this beautifully with your existing elemental systems: wet floors become slippery, ice dramatically reduces friction, mud slows acceleration, and explosions impart momentum.

### **B. First-person shooting**

There is one particularly important limitation in the current architecture.

Your `ActionInput` contains:

```
pub movement: Vec2,
pub aim: Option<Vec2>,
pub fire: bool,
```

Although the renderer can look up and down, the core receives horizontal aiming input.

The existing `compute_player_aim_3d()` function compensates by automatically selecting nearby targets along the horizontal aiming corridor and calculating an appropriate vertical firing direction.

This was a sensible solution for isometric gameplay. For an FPS, however, it needs to change.

I'd introduce a proper simulation-owned view orientation:

```
pub struct ViewAngles {
    pub yaw: f32,
    pub pitch: f32,
}

pub struct PlayerCommand {
    pub movement: Vec2,
    pub view: ViewAngles,
    pub jump: bool,
    pub crouch: bool,
    pub fire_pressed: bool,
    pub fire_held: bool,
    pub interact: bool,
    pub reload: bool,
}
```

The simulation would derive a true 3D aim ray from those view angles.

The camera determines the desired target; the physical muzzle checks whether a shot can actually reach it without hitting intervening geometry.

Most of your weapon damage, inventory, elemental interactions and projectile logic can remain intact.

I'd also work on the presentation of shooting:

| Feature                       | Purpose                              |
| ----------------------------- | ------------------------------------ |
| Immediate muzzle flash        | Responsive firing                    |
| Weapon kick and recovery      | Sense of force                       |
| Viewmodel bob and sway        | Physical movement                    |
| Enemy knockback               | Impact feedback                      |
| Directional hit reactions     | Combat readability                   |
| Weapon-specific audio         | Distinctive weapon identity          |
| Surface impact particles      | Environmental feedback               |
| Explosion impulses            | Rocket jumping and dynamic combat    |
| Separate viewmodel projection | Avoid weapon clipping and distortion |

You already have many of the foundations for these effects.

### **C. Camera and responsiveness**

Quake feels particularly good because looking around is immediate and predictable.

I would make first-person camera behavior significantly different from the isometric camera:

- Raw relative mouse input without acceleration or excessive smoothing.
- Camera-relative WASD movement.
- Immediate yaw and pitch changes.
- Interpolation between simulation ticks.
- Configurable FOV, initially 90° horizontal at a 4:3 reference aspect ratio.
- Subtle movement bob and strafe roll.
- Configurable recoil and landing effects.

One important issue specific to Zombiebox: your browser client currently receives rendered frames over HTTP from the Rust host. That introduces input-to-display latency that may become quite noticeable with fast FPS gameplay.

For testing game feel, I'd prioritize your existing native desktop viewer and Android builds. Longer term, local browser rendering through WASM/WebGPU could be worthwhile.

### **D. Visual style and atmosphere**

[Quake Screenshots · SteamDB](https://images.openai.com/static-rsc-4/NWtdKYCYyY0cUNe44RMlmmbLZrLvx1o9bOIGJQbwDGczLgnYzVdft1-xqFEzsho3xi-oME1xrPMWrG_F-EO0WzpWN_zWZJL_Cpb4HyE3TEcyCEh6xIom3ttefxkVco6rdZnjZn0y3VFTQvbh3VHu6eXUdDhtk6ZyEWIhNBVfhac?purpose=inline)

**Original Quake**

Low-poly geometry, moody lighting, readable silhouettes.

[S.T.A.L.K.E.R.: Shadow of Chernobyl - PC performance graphics benchmarks of Graphics Cards and Processors](https://images.openai.com/static-rsc-4/U5cjuT8E_hDhvwWE-9EO8H2xNtD-ZZ1rkV6Pn9J7CKJ9HaPnJjsPGqlWyrv0k7iFdHsI27WwvXmZTffulpAHSGwL8I_wA_x8PhIDChoZYjlv0JM0d80hugOB2OpB1aicSLh7YTt4ePDbwne4OiYluKbFHcYU75fhjAs99SJWk7k?purpose=inline)

**Survival atmosphere**

Realistic environments, derelict buildings and outdoor exploration.

[The old-school shooter Dusk will launch on Steam Early Access in January | PC Gamer](https://images.openai.com/static-rsc-4/vZD_smMZ_SjncKSGHqT4ORepZGuD3IK0rWEUAX9cVBFmrVg0lGDJEJR7HGixfW0Kni_nPXxKB_7SNfJlh_Cmr8iLW59Att5mHbiru76r5IDp_NwaKAe1aiUuvlm2Rowscwg2fGXpmc0mFvL1TOd-m8SfqOkDylX6q7tIrYo4l28?purpose=inline)

**Retro rural horror**

Simple geometry and atmospheric environments.

[Hrot screenshots - MobyGames](https://images.openai.com/static-rsc-4/sUAJJPw-A9ZWOWbwHb1fkyMbOROQQs9NqhSHnvIVOfZW6VJSglZRMjJA1IWtRl_0MJJZ9ibAit8sR-Qr8ZiNCtm2OmzewlHHT6q8JtQwrbwM_9VyxdRF_gMloB996bnG_XHKwfhZ-HlKnl5RbI-SviMVuIaW_MbrBugel-3h1vk?purpose=inline)

**Industrial environments**

Gritty textures, constrained lighting and strong atmosphere.

I think your existing wgpu renderer could achieve this aesthetic without major architectural changes.

It already supports lighting, sun shadows, skeletal animation, low-resolution rendering, nearest-neighbor upscaling, instancing and LODs.

I'd add textured surfaces, material-specific decals, atmospheric fog, localized dynamic lights and stronger environmental contrast. I'd retain the relatively realistic proportions of the assets you've been creating.

## **4. The harder part: a general-purpose 3D world**

This is where the distinction between Quake-like gameplay and a Quake-like engine becomes important.

Zombiebox currently has continuous 3D physics, but a large portion of the world remains represented through tiles, floor indices, rectangular colliders and sampled support surfaces.

For example:

```
pub struct Tile3D {
    pub x: i32,
    pub y: i32,
    pub floor: Floor,
}
```

This is perfectly reasonable for generated houses, roads, terrain and multi-story buildings.

However, what if you want:

- Underground tunnels and caves.
- Overhanging cliffs.
- Arbitrarily angled walls.
- Curved corridors.
- Walkable rooftops.
- Moving platforms and elevators.
- Irregular ramps.
- Large vertical shafts.
- Flyable aircraft and drones.

Eventually, you would benefit from moving beyond exclusively tile-derived collision geometry.

### **Traditional Quake versus Zombiebox**

**Traditional Quake**

Compiled BSP geometry, collision hulls and precomputed visibility.

**Proposed Zombiebox**

Runtime-generated chunks, terrain meshes, mutable colliders and spatial indexing.

Quake's traditional BSP and precomputed visibility model is excellent for fixed, handcrafted levels. Your procedurally generated, destructible open world has different requirements.

I would retain the procedural world as a semantic representation and generate spatial geometry from it.

That means tiles remain useful for gameplay without defining the limits of the physical world.

For example, a tile could still track:

```
struct ElementCell {
    temperature: f32,
    wetness: f32,
    fuel: f32,
    fire_intensity: f32,
}
```

Meanwhile, physical geometry could include triangles, convex hulls, boxes, terrain heightfields and dynamic bodies.

**You don't have to abandon your tile system to achieve true 3D gameplay.** You just have to decouple spatial geometry from it.

## **5. Recommended engine architecture**

I'd gradually evolve Zombiebox toward something like this:

Priority changes

Long-term extension

A nice property of this architecture is that all of your systems would continue to interact through the same world.

For instance, an explosion could simultaneously:

\#chatgpt-mermaid-\_r_tu\_{font-family:-apple-system-body,ui-sans-serif,-apple-system,system-ui,"Segoe UI","Helvetica","Apple Color Emoji","Arial",sans-serif,"Segoe UI Emoji","Segoe UI Symbol";font-size:16px;fill:rgb(237, 237, 237);}@keyframes edge-animation-frame{from{stroke-dashoffset:0;}}@keyframes dash{to{stroke-dashoffset:0;}}#chatgpt-mermaid-\_r_tu\_ .edge-animation-slow{stroke-dasharray:9,5!important;stroke-dashoffset:900;animation:dash 50s linear infinite;stroke-linecap:round;}#chatgpt-mermaid-\_r_tu\_ .edge-animation-fast{stroke-dasharray:9,5!important;stroke-dashoffset:900;animation:dash 20s linear infinite;stroke-linecap:round;}#chatgpt-mermaid-\_r_tu\_ .error-icon{fill:rgb(48, 48, 48);}#chatgpt-mermaid-\_r_tu\_ .error-text{fill:rgb(237, 237, 237);stroke:rgb(237, 237, 237);}#chatgpt-mermaid-\_r_tu\_ .edge-thickness-normal{stroke-width:1px;}#chatgpt-mermaid-\_r_tu\_ .edge-thickness-thick{stroke-width:3.5px;}#chatgpt-mermaid-\_r_tu\_ .edge-pattern-solid{stroke-dasharray:0;}#chatgpt-mermaid-\_r_tu\_ .edge-thickness-invisible{stroke-width:0;fill:none;}#chatgpt-mermaid-\_r_tu\_ .edge-pattern-dashed{stroke-dasharray:3;}#chatgpt-mermaid-\_r_tu\_ .edge-pattern-dotted{stroke-dasharray:2;}#chatgpt-mermaid-\_r_tu\_ .marker{fill:rgb(175, 175, 175);stroke:rgb(175, 175, 175);}#chatgpt-mermaid-\_r_tu\_ .marker.cross{stroke:rgb(175, 175, 175);}#chatgpt-mermaid-\_r_tu\_ svg{font-family:-apple-system-body,ui-sans-serif,-apple-system,system-ui,"Segoe UI","Helvetica","Apple Color Emoji","Arial",sans-serif,"Segoe UI Emoji","Segoe UI Symbol";font-size:16px;}#chatgpt-mermaid-\_r_tu\_ p{margin:0;}#chatgpt-mermaid-\_r_tu\_ .label{font-family:-apple-system-body,ui-sans-serif,-apple-system,system-ui,"Segoe UI","Helvetica","Apple Color Emoji","Arial",sans-serif,"Segoe UI Emoji","Segoe UI Symbol";color:rgb(237, 237, 237);}#chatgpt-mermaid-\_r_tu\_ .cluster-label text{fill:rgb(237, 237, 237);}#chatgpt-mermaid-\_r_tu\_ .cluster-label span{color:rgb(237, 237, 237);}#chatgpt-mermaid-\_r_tu\_ .cluster-label span p{background-color:transparent;}#chatgpt-mermaid-\_r_tu\_ .label text,#chatgpt-mermaid-\_r_tu\_ span{fill:rgb(237, 237, 237);color:rgb(237, 237, 237);}#chatgpt-mermaid-\_r_tu\_ .node rect,#chatgpt-mermaid-\_r_tu\_ .node circle,#chatgpt-mermaid-\_r_tu\_ .node ellipse,#chatgpt-mermaid-\_r_tu\_ .node polygon,#chatgpt-mermaid-\_r_tu\_ .node path{fill:rgb(19, 33, 54);stroke:rgb(31, 78, 148);stroke-width:1px;}#chatgpt-mermaid-\_r_tu\_ .rough-node .label text,#chatgpt-mermaid-\_r_tu\_ .node .label text,#chatgpt-mermaid-\_r_tu\_ .image-shape .label,#chatgpt-mermaid-\_r_tu\_ .icon-shape .label{text-anchor:middle;}#chatgpt-mermaid-\_r_tu\_ .node .katex path{fill:#000;stroke:#000;stroke-width:1px;}#chatgpt-mermaid-\_r_tu\_ .rough-node .label,#chatgpt-mermaid-\_r_tu\_ .node .label,#chatgpt-mermaid-\_r_tu\_ .image-shape .label,#chatgpt-mermaid-\_r_tu\_ .icon-shape .label{text-align:center;}#chatgpt-mermaid-\_r_tu\_ .node.clickable{cursor:pointer;}#chatgpt-mermaid-\_r_tu\_ .root .anchor path{fill:rgb(175, 175, 175)!important;stroke-width:0;stroke:rgb(175, 175, 175);}#chatgpt-mermaid-\_r_tu\_ .arrowheadPath{fill:rgb(175, 175, 175);}#chatgpt-mermaid-\_r_tu\_ .edgePath .path{stroke:rgb(175, 175, 175);stroke-width:1px;}#chatgpt-mermaid-\_r_tu\_ .flowchart-link{stroke:rgb(175, 175, 175);fill:none;}#chatgpt-mermaid-\_r_tu\_ .edgeLabel{background-color:rgb(14, 14, 14);text-align:center;}#chatgpt-mermaid-\_r_tu\_ .edgeLabel p{background-color:rgb(14, 14, 14);}#chatgpt-mermaid-\_r_tu\_ .edgeLabel rect{opacity:0.5;background-color:rgb(14, 14, 14);fill:rgb(14, 14, 14);}#chatgpt-mermaid-\_r_tu\_ .labelBkg{background-color:rgba(14, 14, 14, 0.5);}#chatgpt-mermaid-\_r_tu\_ .cluster rect{fill:rgb(48, 48, 48);stroke:rgba(255, 255, 255, 0.15);stroke-width:1px;}#chatgpt-mermaid-\_r_tu\_ .cluster text{fill:rgb(237, 237, 237);}#chatgpt-mermaid-\_r_tu\_ .cluster span{color:rgb(237, 237, 237);}#chatgpt-mermaid-\_r_tu\_ div.mermaidTooltip{position:absolute;text-align:center;max-width:200px;padding:2px;font-family:-apple-system-body,ui-sans-serif,-apple-system,system-ui,"Segoe UI","Helvetica","Apple Color Emoji","Arial",sans-serif,"Segoe UI Emoji","Segoe UI Symbol";font-size:12px;background:rgb(48, 48, 48);border:1px solid rgba(255, 255, 255, 0.15);border-radius:2px;pointer-events:none;z-index:100;}#chatgpt-mermaid-\_r_tu\_ .flowchartTitleText{text-anchor:middle;font-size:18px;fill:rgb(237, 237, 237);}#chatgpt-mermaid-\_r_tu\_ rect.text{fill:none;stroke-width:0;}#chatgpt-mermaid-\_r_tu\_ .icon-shape,#chatgpt-mermaid-\_r_tu\_ .image-shape{background-color:rgb(14, 14, 14);text-align:center;}#chatgpt-mermaid-\_r_tu\_ .icon-shape p,#chatgpt-mermaid-\_r_tu\_ .image-shape p{background-color:rgb(14, 14, 14);padding:2px;}#chatgpt-mermaid-\_r_tu\_ .icon-shape .label rect,#chatgpt-mermaid-\_r_tu\_ .image-shape .label rect{opacity:0.5;background-color:rgb(14, 14, 14);fill:rgb(14, 14, 14);}#chatgpt-mermaid-\_r_tu\_ .label-icon{display:inline-block;height:1em;overflow:visible;vertical-align:-0.125em;}#chatgpt-mermaid-\_r_tu\_ .node .label-icon path{fill:currentColor;stroke:revert;stroke-width:revert;}#chatgpt-mermaid-\_r_tu\_ .node .neo-node{stroke:rgb(31, 78, 148);}#chatgpt-mermaid-\_r_tu\_ [data-look="neo"].node rect,#chatgpt-mermaid-\_r_tu\_ [data-look="neo"].cluster rect,#chatgpt-mermaid-\_r_tu\_ [data-look="neo"].node polygon{stroke:url(#chatgpt-mermaid-\_r_tu\_-gradient);filter:drop-shadow( 1px 2px 2px rgba(185,185,185,1));}#chatgpt-mermaid-\_r_tu\_ [data-look="neo"].swimlane.cluster rect{filter:none;}#chatgpt-mermaid-\_r_tu\_ [data-look="neo"].node path{stroke:url(#chatgpt-mermaid-\_r_tu\_-gradient);stroke-width:1px;}#chatgpt-mermaid-\_r_tu\_ [data-look="neo"].node .outer-path{filter:drop-shadow( 1px 2px 2px rgba(185,185,185,1));}#chatgpt-mermaid-\_r_tu\_ [data-look="neo"].node .neo-line path{stroke:rgb(31, 78, 148);filter:none;}#chatgpt-mermaid-\_r_tu\_ [data-look="neo"].node circle{stroke:url(#chatgpt-mermaid-\_r_tu\_-gradient);filter:drop-shadow( 1px 2px 2px rgba(185,185,185,1));}#chatgpt-mermaid-\_r_tu\_ [data-look="neo"].node circle .state-start{fill:#000000;}#chatgpt-mermaid-\_r_tu\_ [data-look="neo"].icon-shape .icon{fill:url(#chatgpt-mermaid-\_r_tu\_-gradient);filter:drop-shadow( 1px 2px 2px rgba(185,185,185,1));}#chatgpt-mermaid-\_r_tu\_ [data-look="neo"].icon-shape .icon-neo path{stroke:url(#chatgpt-mermaid-\_r_tu\_-gradient);filter:drop-shadow( 1px 2px 2px rgba(185,185,185,1));}#chatgpt-mermaid-\_r_tu\_ .node text{font-size:14px;font-weight:600;letter-spacing:normal;fill:rgb(153, 206, 255);}#chatgpt-mermaid-\_r_tu\_ .edgeLabels text{font-size:13px;font-weight:600;letter-spacing:-0.08px;fill:rgb(153, 206, 255);}#chatgpt-mermaid-\_r_tu\_ .node tspan[font-weight="normal"],#chatgpt-mermaid-\_r_tu\_ .edgeLabels tspan[font-weight="normal"]{font-weight:600;}#chatgpt-mermaid-\_r_tu\_ .edgeLabel .label rect{opacity:1;rx:13px;ry:13px;fill:rgb(0, 14, 26);stroke:rgb(26, 62, 95);stroke-width:1px;}#chatgpt-mermaid-\_r_tu\_ .node rect,#chatgpt-mermaid-\_r_tu\_ .node circle,#chatgpt-mermaid-\_r_tu\_ .node ellipse,#chatgpt-mermaid-\_r_tu\_ .node polygon,#chatgpt-mermaid-\_r_tu\_ .node path{fill:rgb(0, 40, 77);stroke:rgba(255, 255, 255, 0.1);stroke-width:1px;}#chatgpt-mermaid-\_r_tu\_ .node rect{rx:16px;ry:16px;}#chatgpt-mermaid-\_r_tu\_ .mermaid-decision .label-container{fill:rgb(0, 14, 26);stroke:rgb(26, 62, 95);stroke-dasharray:2px,2px;}#chatgpt-mermaid-\_r_tu\_ .edgePaths .flowchart-link{stroke:rgb(175, 175, 175);stroke-width:1px;stroke-linecap:round;stroke-linejoin:round;}#chatgpt-mermaid-\_r_tu\_ .marker{fill:rgb(175, 175, 175);stroke:rgb(175, 175, 175);}#chatgpt-mermaid-\_r_tu\_ :root{--mermaid-font-family:-apple-system-body,ui-sans-serif,-apple-system,system-ui,"Segoe UI","Helvetica","Apple Color Emoji","Arial",sans-serif,"Segoe UI Emoji","Segoe UI Symbol";}ExplosionDamage nearby actorsApply physical impulseDamage structural geometryDeposit heat and ignitematerialsEmit noisePlayer rocket jumpUpdate collision andnavigationFire propagationNPCs investigate

That is substantially more interesting than what the original Quake engine provides out of the box.

## **6. Would using an existing engine be easier?**

| Engine                         | Advantages                                       | Fit for Zombiebox                  |
| ------------------------------ | ------------------------------------------------ | ---------------------------------- |
| Existing Rust/wgpu engine      | Retains existing systems and complete control    | Excellent                          |
| QuakeSpasm                     | Authentic Quake physics and rendering            | Poor                               |
| DarkPlaces / other Quake forks | More advanced Quake-derived features             | Fair–poor                          |
| Godot                          | General 3D physics, tools and editor             | Good, but migration expensive      |
| Bevy                           | Rust-native architecture and rendering ecosystem | Good, but considerable refactoring |

There is also a licensing consideration. Your repository currently uses the **Zero-Clause BSD license**, which is extremely permissive.

The original Quake source is GPL-licensed, and its original game assets are separately licensed. Directly incorporating GPL engine code into a combined derivative engine would introduce GPL obligations on distribution.&#x20;

[image](https://www.google.com/s2/favicons?domain=https://github.com\&sz=32)

GitHub+1



Given your preference for keeping the project as permissively licensed as possible, I'd independently implement the movement algorithms and engine behavior rather than directly port Quake's source code.

## **7. Suggested implementation phases**

Given that you're delegating implementation work to lightweight coding agents, I'd break this into isolated packages with clearly defined interfaces and acceptance tests.

| Phase | Work                                           | Rough engineering effort |
| ----- | ---------------------------------------------- | ------------------------ |
| 1     | Simulation-owned FPS input and aiming          | 1–2 days                 |
| 2     | Quake-style acceleration, friction and jumping | 2–4 days                 |
| 3     | Collision response and step-slide improvements | 2–5 days                 |
| 4     | Weapon feel, recoil, bobbing and explosions    | 2–5 days                 |
| 5     | First-person visibility, lighting and controls | 3–6 days                 |
| 6     | Procedural-world FPS integration and balancing | 3–7 days                 |
| 7     | General-purpose 3D geometry and collision      | 1–4+ weeks               |
| 8     | Navigation extensions and optimization         | Ongoing                  |

These are rough focused engineering estimates, not measured implementation times.

Initial playable FPS prototype

# **3–7 days**

Polished Quake-like gameplay

# **2–4 weeks**

Full general-purpose 3D engine evolution

# **1–3+ months**

Assuming substantial reuse of existing systems, agent-assisted development and regular playtesting.

You wouldn't need to complete the general-purpose geometry work before having a very enjoyable FPS.

## **8. Interactive movement tuning example**

Here's an illustrative set of movement parameters using your existing engine's world units. These would be starting points for playtesting, not final values.

### **Quake-style movement sandbox**

Maximum ground speed

6.5 units/s

Ground acceleration coefficient

10.0

Ground friction

4.0

Jump velocity

5.2 units/s

Gravity

16.0 units/s²

Jump height

# **0.85 units**

Time airborne

# **0.65 s**

Horizontal jump distance

# **4.23 units**

Approx. acceleration time

# **0.10 s**

Simplified ballistic trajectory at constant horizontal speed. Ground friction affects stopping rather than this airborne trajectory; actual movement would include collisions and directional acceleration.Reset parameters

Your current player height is 1.05 world units, maximum movement speed is 5.2 units/s, and default gravity is 24 units/s². These give you a useful baseline for calibrating Quake-inspired movement without rescaling your existing environments.

## **9. Where I would start**

I'd create an experimental `quake-movement` branch and a small dedicated FPS testing scenario.

[s&box](https://images.openai.com/static-rsc-4/PQ-8J26lkFoYOcgKbR-pOwznr0C2RpkyiimUBgCyx7p2Z1NElj-jyY0boDjPg1LJ25ZjZMdNhp8En1oC56lbx_lFmO-8UVGHCeXsXGGQSzn3awNJDvUZpb5AzecV2EylcEFEkoiCZG4VQPT2EXE52L-FdykWWbnKsbT0RqyYFxM?purpose=inline)

[Alexander Busnyuk - Technical Gameplay & System Designer](https://images.openai.com/static-rsc-4/zjvm9S41WW8grLm8Gwy2JE1EtCu3T1HNdv0CQW5YbGO0C7e7ZsyAaJhR6bgKfDY6V0S-c2qL8evPLXAH2Rwg6S6JDgYyiSc2k_P2SsICsHxyyBkBG-NqcaONQZNWEGzRC5eLjsDRjhM9D4pm2815R20Upu9eJE_jK3YpYnh8gW8?purpose=inline)

[Babylon.js docs](https://images.openai.com/static-rsc-4/PERBOlHVtOzdRx8rkAdy0GPJYl8-OORqgcMv2wE9ugIUMZdpPFnwbMrmG2KMSL3ehAR1d3NDA3z7zLLaMgD2Xs4O0kNFXPuYemi8Rug0B4JS6fQT0_S2jZ4mQoHAU3M27swL8MCWbq3VHL0U9-Exdp5AQtL2Zmz_pBakATELIyo?purpose=inline)

16

The scenario would contain a long corridor, a staircase, ramps, low obstacles, elevated platforms, breakable walls, a few zombies and explosive weapons.

I'd use it to validate movement, jumping, collision and shooting before integrating the new behavior into the county. Then playtest the existing Birch Street scenario, followed by the procedural county.

I would retain all five camera modes. First-person and chase modes could use the new movement system, while overhead and isometric modes could retain their existing control conventions. All would operate on the same world state.

This assessment is based on static inspection of your current `main` branch; I haven't compiled or benchmarked the game. I've assumed that Android performance, procedural generation, existing survival systems and permissive licensing remain priorities.

**Overall, I'd prioritize this transition now, before adding significantly more content.** Getting the underlying movement and combat to feel excellent will pay dividends across every subsequent gameplay system. You can accomplish that without throwing away your existing engine.
