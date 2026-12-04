# Elemental simulation in the action core

## Playable heat and wetness

Select slot **5** in a debug loadout and hold fire. Each pulse spends one unit of fuel and heats tiles along a short stream clipped by solid cover. A rocket deposits heat on its impact tile and deals its ordinary immediate blast damage. Surface water absorbs incoming heat. Repeated hits on dry wood reach its damage threshold sooner than on wet wood. Sustained heat also damages infected, the survivor, Spot and motorcycles. Check the tank and reserve on the HUD before reloading. The shared renderer shows the stream, distinguishes burning embers from molten drips, and renders glowing hot ground that fades smoothly as tiles cool past the reactive hazard threshold (`140`) to ambient.

Use a sparse run-owned field with integer game units of heat above ambient and wetness. Index by absolute tile x, y and logical floor. On input, water consumes heat one for one, leaving any excess on the tile; heat evaporates existing water by the same rule. Each channel saturates at 1,000 units. A rocket supplies 100 heat. Each flamethrower pulse supplies 75 heat per traversed tile. Every six active 60 Hz action ticks, before processing new impacts, wetness relaxes by one while heat relaxes by one on actively burning tiles and by `1 + heat / 64` (`heat_cooling_step`) on non-burning tiles, removing ambient entries. Non-burning ground heated to max cools below the reactive hazard threshold (`MIN_REACTIVE_HEAT = 140`) in ~11.5 seconds and back to ambient in ~21.3 seconds, with rain and water accelerating cooling. At 4,096 active cells, deposits into new cells fail. Existing entries can still react, decay and free capacity. Center-only deposition makes blast radius and exposure distinct tuning knobs. Revisit and teleport within a run use the same keys and clock. Starting another run starts an empty field.

The core API is `ActionGame::deposit_heat(tile, amount)`, `deposit_water(tile, amount)`, `deposit_rain(tile, amount)`, `element_sample(tile)`, and `heated_tiles(minimum)`. The controlled rain trial checks overhead support geometry before applying water. Deposits report whether the field accepted the input. Sampling an absent tile returns zero for both channels without allocating an entry. Fire transfers use a stable ordered snapshot, and loaded cells relax independently of hash-map iteration order. Off-window cells pause until revisited. At capacity a rocket still delivers its ordinary combat effects.

## Implemented target responses

Every six action ticks, hot cells are processed in stable floor and coordinate order. The material registry supplies ignition and melting thresholds in game units. The action core applies structural damage through the stage, fixture damage through its anchor, injuries through actor health, and motorcycle damage through vehicle condition. A multi-cell fixture receives one hit per update. The underlying surface and any wall or fixture on it have distinct material profiles. Floor-indexed storage preserves heat across same-run teleports. Fire spreads between nearby supported cells from a stable snapshot, debiting the source; intact walls can receive heat but block transfer through them. Surface, structural-tile, and fixture-anchor fuel is finite and remains spent within a run. A damaged streetlight produces one bounded shock through connected wet tiles once it becomes wet, interrupting Spot briefly. Destroyed fuel pumps queue one fictional blast each, including chain reactions. Multiple support layers within a single tile remain future work.

## Extending targets and materials

Keep the spatial field, target identity, and physical response separate. Two people can share a wet tile; a single tree canopy can cover several tiles. A target adapter should return a stable ID, an occupied footprint with height limits, and an elemental profile. Sample the maximum contact dose per target per step as a starting rule. Moving targets resample at their current body position; attached fuel, corrosion or stun timers follow the ID. Faction belongs to combat and AI. The same physical exposure applies to allies and enemies by default for thermal contact.

| Target | Identity and sampling | Proposed response and owner |
| --- | --- | --- |
| Survivor, human NPC, infected | Player or stable actor ID and body bounds; allocate a distinct actor ID for future humans | Organic tissue responds to heat, acid and shock. Actor combat owns injury, death and reactions. |
| Spot and future robots | Robot actor ID and live chassis bounds | Conductive chassis transfers shock to an electronics response. Robot state owns interruption and recovery. |
| Walls, doors, windows, trees and tile crates | World Tile3D and live cell material; each garage segment uses its existing tile | Wood can burn, glass can break, masonry stores heat. Stage damage owns removal, revisions and collapse. |
| Catalog fixtures and boxes | PropAnchor.anchor_uid shared across occupied cells | Resolve profile by catalog entry. Route damage once to fixture HP so large objects do not take repeated hits. |
| Vehicles | VehicleId and current body footprint | Split chassis, contents and occupants only when exposed independently. Vehicle condition and actor health each have one owner. |
| Gas station | Resolve pump fixture, building cells and vehicles independently | A fuel-bearing fixture can emit a finite authored release on destruction. The station label alone carries no fuel. |
| Ground, decks, roofs and water | World tile plus support layer where multiple surfaces overlap | Supply background moisture and sky exposure; retain irreversible support edits through the stage. |

Reuse exact action Material variants for authored response profiles. WoodSiding and BrickMasonry both map to the Stone impact category today, but require separate ignition and fuel values. Profiles should specify ignition threshold, fuel capacity, transfer rate, conductivity and corrosion susceptibility as features land. Resolve overlapping objects from authoritative world geometry. Renderer cutaways, catalog type IDs and array offsets cannot identify a persistent target.

## Boundary between the solver and the action world

For the target-effects increment, use these proposed records. Names here describe the contract and can evolve with the Rust implementation.

```text
TargetId = Actor(ActorId) | Vehicle(VehicleId) | Fixture(anchor_uid)
         | Structure(Tile3D) | Support(Tile3D, layer)
Contact = { target, profile, cell, min_z, max_z }
Exposure = { target, source_event, kind, strength }
TargetState = { remaining_fuel, attached_wetness, corrosion_dose }
```

During a solver step, gather contacts from the loaded region, reduce them by target and exposure kind, then hand the resulting effects to the owning action systems. Use one source event ID per instantaneous pulse so overlapping cells do not multiply the dose. Continuous effects accrue once per solver step. Apply destruction after sampling completes; rebuild affected contacts for the next step. This keeps a wall destroyed mid-step from shielding different targets depending on iteration order. A moving actor leaves heat deposited on the ground behind it and carries any attached wetness to its next contact.

Chunk-local buckets can index cells once neighbor queries warrant them. Keep absolute coordinates as identity across county window shifts; a transfer at a chunk seam must have exactly one source and destination. A later save format should store persistent edits with the scenario and seed. On reload, resolve target IDs against the owner's restored state before replaying pending effects.

## Extending the field

1. **Fire.** Build a stable list of active cells and immediate reachable neighbors. Read the previous step, accumulate transfer into a second buffer, then commit. Across an open face, transfer a bounded fraction of the temperature difference, debiting the source. Consume moisture before testing ignition. Burning consumes target fuel and emits heat. Persist spent fuel and structural edits even after temperature returns to ambient. Defer excess frontier work in stable order.
2. **Weather.** Sample a seeded county episode from the fixed simulation tick. Start June 1, advance one 24-hour day every ten active minutes, and use seven-day months with Seattle-inspired weather weights. Only sky-exposed surfaces receive rain. Query intact roofs and overhead slabs so collapse changes shelter. Use the same episode to supply ambient temperature, precipitation drift, and a bounded wind bias for outdoor thermal transfer. Keep the Rain Trial comparison on authored rainfall and lighting. [Calendar and weather plan](calendar-and-weather-plan.md)
3. **Water and snow.** Give mobile water a volume distinct from surface wetness. Reserve downhill transfers first, then lateral transfers, bounding each by source supply and remaining destination capacity. Commit debits and credits together across chunk edges. Melt stored snow into the same volume budget.
4. **Electricity.** Process a bounded event frontier across conductive contacts, reducing strength at each hop. Remember greatest received strength per cell and apply each target’s strongest exposure once per pulse. Let wetness change conductivity and robot profiles change the resulting interruption.
5. **Acid and volatile fixtures.** Track finite acid dose and material susceptibility. Consume dose on reaction. Queue secondary releases for a later step and mark consumed sources so a cycle cannot repeatedly trigger the same fixture. Tune fictional area effects against existing combat damage before adding any new sources.

## Verification and play decisions

Check cancellation in both input orders, independent floors, cooling and cleanup, saturation, capacity behavior, and normal rocket event delivery. For propagation, replay identical inputs around a chunk seam in opposite insertion orders. For targets, cross two cells with one vehicle and park beside an ally to check single-hit accounting. For water, audit total volume including evaporation and outflow. For electricity, close a conductive loop and check termination.

Before enabling persistent hazards, decide whether they can kill allies, whether unattended fires advance outside the loaded region, and what cues warn the player before damage. Before increasing simulation density, measure worst-case step time and active-cell counts on a physical Android handset. A floor-indexed field is sufficient for the first pulse; stacked roofs, bridges and airborne contacts need explicit height and support queries before spread ships.
