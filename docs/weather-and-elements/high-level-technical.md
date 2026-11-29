The trick to making weather, fire, water, electricity, and massive explosions interact without melting your CPU—or turning your codebase into a tangle of `if (fire && wood)` checks—is to build a **data-driven Chemistry Engine** on top of a **sparse simulation grid**.

Instead of scripting pairwise interactions between objects, every material exposes physical properties, and lightweight simulation passes read and mutate a shared spatial grid.

The [action-core framework](framework.md) specifies the first increment, target identities and simulation steps.

---

## 1. The Foundation: Sparse Grid + Material Registry

Keep your visual meshes and physics colliders decoupled from the elemental simulation.

* **Sparse Active-Cell Grid:** Divide the world into coarse simulation cells (e.g., **0.5m to 1.0m cubes**), grouped into chunks. Only allocate and tick chunks that have active energy (heat, flowing water, gas, or live current). Once a chunk returns to ambient temperature and settles, put it to sleep.
* **Material Property Table:** Every voxel, prop, or robot/zombie part references a `MaterialId` with fixed physical constants:

| Property | Purpose | Example (`Wood` vs. `Steel` vs. `Robot Chassis`) |
| --- | --- | --- |
| `ignition_temp` | Temp where combustion starts | `300°C` / `∞` / `∞` |
| `melt_temp` | Temp where state changes | `∞` / `1400°C` / `1100°C` |
| `fuel` | How long it burns before turning to ash/destroyed | `100` / `0` / `15` (wiring/oil) |
| `thermal_cond` | How fast heat spreads to neighbors | `Low` / `High` / `High` |
| `elec_cond` | Whether electricity arcs through it | `0.0` (dry), `0.6` (wet) / `0.95` / `0.9` |
| `structural_hp` | Resistance to blast pressure | `40` / `400` / `250` |

With this table, "burning," "melting," and "short-circuiting" are just threshold checks—not bespoke scripts.

---

## 2. How Each System Plugs In

### Weather (Global State → Local Boundary Conditions)

Treat weather as a lightweight global state machine driven by your calendar/season: **Temperature, Wind Vector, Precipitation Type/Rate, and Fog Density**.

* **Rain:** Raycast or heightmap-check exposed top cells. Increase their `wetness` (which dampens `temperature`, raises `ignition_temp`, and boosts `elec_cond`), and spawn water volume in low-lying basins.
* **Snow:** Accumulate a snow layer on exposed top cells when ambient temp is below `0°C`. Because snow is just a material with a `melt_temp` of `0°C`, nearby fire or explosions automatically melt it into water.
* **Wind:** Don't simulate full 3D airflow. Pass the global wind vector directly into your fire and gas propagation rules as a directional bias.

### Fire & Heat (Thermal Diffusion)

Run a fixed-timestep cellular automata pass (e.g., **5–10 Hz**, not 60 Hz) on active cells:

1. Cells above `ignition_temp` with `fuel > 0` are **on fire**: they decrement `fuel`, emit heat to neighbors (biased upward + along the wind vector), and spawn smoke/fire particles.
2. Cells above `melt_temp` transition state (e.g., `Ice → Water`, `Plastic → Molten/Destroyed`, `Steel → Weakened/Slag`).
3. If `wetness > 0`, incoming heat boils off wetness first (emitting steam) before raising the cell's temperature.

### Water (Cellular Automata, Not Navier-Stokes)

Full 3D fluid dynamics will destroy your frame budget in a procedural sandbox. Use **volume-conserving cellular automata** (similar to *Dwarf Fortress* or *Minecraft* with fractional levels 0–8):

* **Gravity first:** Move water into the cell directly below if it has capacity.
* **Horizontal equalization:** Spread remaining excess to lower-volume horizontal neighbors.
* **Fire interaction:** Water entering a hot cell immediately cools it and spawns steam; if the cell is hot enough (e.g., molten metal or a massive blaze), the water flashes to steam instead of extinguishing it.

### Electricity (Event-Driven Graph Flood-Fill)

Electricity moves near-instantly, so don't tick it like a slow fluid. Run an **event-driven BFS (breadth-first search)** from a live source (like a damaged transformer):

* Traverse adjacent cells where `elec_cond > threshold` (metal, water puddles, rain-soaked ground, or metallic robots).
* Decay voltage per step; stop when voltage drops below a minimum threshold.
* Apply shock damage/stun to zombies and **EMP/short-circuit states to robots** inside energized cells.
* If an energized cell touches flammable gas, emit a **spark** (instant localized temp spike) to trigger ignition.

### Explosive Gas, Bombs, and the A-Bomb

* **Explosive Gas:** Lightweight cellular automata like water, but with a `buoyancy` flag (methane rises, propane sinks). When any gas cell hits `ignition_temp` or a spark, it triggers a fast chain-reaction pressure + heat wave across connected gas cells.
* **Standard Bombs:** Sphere query + raycasts from the epicenter to apply radial impulse, heat, and `structural_hp` damage (blocked by thick cover).
* **The A-Bomb (Staged Radial Shockwave):** Never simulate a nuclear blast cell-by-cell in one frame—it will freeze the game. Break it into **time-sliced radial phases**:
1. **Thermal Flash ($t = 0\text{s}$):** Fast line-of-sight check out to radius $R_1$. Instantly spike surface temperatures, igniting flammables and melting low-`melt_temp` materials.
2. **Expanding Blast Ring ($t = 0.2\text{s} \to 4\text{s}$):** Advance a thin hollow shell (annulus) outward each frame. Only evaluate destruction, physics impulses, and chunk re-meshing for cells inside the ring on that frame—spreading the heavy CPU/mesh-rebuild cost across hundreds of frames.
3. **Weather Override:** Push heavy ash/fog and a fallout modifier into the Global Weather State so the aftermath lingers across the map.





