# Robot ally implementation plan

Put one controllable robot dog beside the survivor at the start of Birch Street and a new county run. It follows, responds to orders, engages infected in melee, and can take damage. The supplied Spot model makes the companion recognizable at normal play distance. The first release shares gameplay systems with the existing infected and gives the robot its own movement and decision policy. [NPC design notes](ideas.md) · [Product decisions](../product-decisions.md)

## Simulation and behavior

- Give combatants stable typed identities for the player, infected, and robot. Use faction relationships to filter eligible targets. Share small actor observations, world queries, and damage routing while keeping each actor’s existing health, hit reactions, and presentation. Keep infected sight, noise response, windups, and species-specific attacks in their current policy.
- Store the robot with the run. Spawn at a deterministic clear tile near the survivor. Keep its body, orders, and health across county streaming and same-run atlas travel. Suspend movement and combat when its position leaves materialized collision and show it as separated. Resume from that position when the area streams back in. A new run creates a fresh robot.
- Reuse `CombatWorld`, `Pathfinder`, and the 3D kinematic movement used by infected. Check cached routes when the goal, collision revision, or active window changes. Bound replanning and back off when a blocked route makes no progress. A capped search can return a partial path, so report arrival only when the robot reaches the goal. Follow at an offset, slow to arrive, give the survivor room, and use speed and turn limits for readable movement. Follow speed still matches the survivor's pace; other travel tops out at 60 mph. Handle stairs and open doors through the same world geometry as the survivor.
- Keep the selected mode independent of the current behavior. At a lower decision rate than the fixed simulation tick, evaluate the visible threats and feasible movement objectives. Keep a short-lived last-seen position for brief occlusion. Favor the selected behavior until an attack finishes, the order changes, a route stops making progress, or an imminent hazard calls for evasion. Keep movement, attack phases, and damage resolution on the fixed tick.

| Order | Robot response |
| --- | --- |
| Defensive | Follow near the survivor, intercept approaching or attacking infected, and return afterward. |
| Offensive | Search a wider area and pursue visible infected within a leash. |
| Stay | Hold the position where the order was issued and respond to immediate threats in reach. |
| Scout | Travel toward the aimed tile about eight units away and report arrival or a blocked route. Hold near the destination once reached. |
| Recall | Drop the current objective, rejoin the survivor, and resume defensive behavior. |
| Repair | Spend one medkit to restore some health when the survivor is on foot beside an operational robot. |

## Combat and presentation

- Give the robot one repeatable melee attack with a visible windup and recovery. Validate hostility, attack range, elevation, and line of sight at contact. Use the existing infected damage and death handling. Let infected choose a visible robot and retain their chosen actor through an attack. Resolve Shooter bolts against the first eligible actor or world obstruction. Feed damage and disabled status into the robot view.
- Expose `ActionGame::command_robot(RobotCommand)` and `ActionGame::robot() -> RobotView` for the action frontends and renderer. The view includes pose, base elevation, velocity, facing, health, active status, mode, and behavior. Add a robot command and status row to the browser and Android HUDs, alongside the existing controls.
- Convert the supplied Spot GLBs to a runtime asset, retaining the rigid-part hierarchy, joint transforms, vertex colors, and source credit. Render the normalized model at 70% scale. Animate the chassis and four leg chains from simulation speed and attack state. Integrate the robot through the shared 3D presentation so it follows world elevation, cutaways, and visibility in both action builds.

## Completion checks

1. Start Birch Street and county seed `42`. Check the spawn and the robot’s silhouette, foot placement, following distance, and turns. Walk through open doors, around a blocked or closed entrance, and up and down stairs. Open an obstructed route and check that the robot can resume following.
2. Issue Defensive, Offensive, Stay, Scout, Recall, and Repair through the playable controls. Check changes in movement and combat, including a blocked scout destination and recall during an active order. Confirm that the HUD reports the current mode and behavior.
3. Watch the robot attack an infected and take damage from infected melee and Shooter bolts. Check that walls and different floors stop inappropriate hits, the existing infected attack cues remain readable, and the survivor can still aim, attack, interact, and ride as before.
4. Cross county chunks on foot and leave the robot behind while riding or using the atlas. Verify separation, preserved position and health, resumption on returning to its area, and fresh state on a new run. Replay the same initial actions on the same seed and compare spawn and behavior.
5. Exercise the shared renderer and controls on host builds. Review the same reference scenes on a modest physical Android handset, recording the device and frame pacing during movement and combat when hardware is available. [Device criteria](../architecture.md#first-device-decision)

## Verification record

- Core tests exercised brisk following without warping, Birch Street stair transitions, and a scout route that resumed after a closed door opened. They also covered offensive melee, infected attack commitment, Shooter bolt contact order, medkit repair, and robot position, health, and orders across a county atlas revisit.
- Headless Chrome exercised the four modes and Recall from the seed `42` HUD. Offscreen rendering covered Birch Street and county seed `42`, and a Birch Street movement sequence was visually checked. GPU tests covered upper-floor placement and the disabled pose.
- The signed Android release APK built for ARM64 and x86-64. Physical handset play, frame pacing, and a live motorcycle separation and reunion remain open.
