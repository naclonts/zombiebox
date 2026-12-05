# Sound credits

All bundled audio is converted to mono, 22,050 Hz, 16-bit PCM WAV. Weapon reports and the rocket launch are trimmed, faded, equalized, and mastered to reduce upper-mid harshness and prevent clipping (`scripts/remaster-audio.py`).

- `pistol.wav`, `shotgun.wav`, `rifle.wav`: Michel Baradari, [Chaingun, pistol, rifle & shotgun shots](https://opengameart.org/content/chaingun-pistol-rifle-shotgun-shots), [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/). Modified by conversion, trimming, fading, equalization, and mastering.
- `rocket-launch.wav`, `rocket.wav`, `fuel-pump.wav`: Michel Baradari, [2 high quality explosions](https://opengameart.org/content/2-high-quality-explosions), [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/). Modified by conversion, fading, equalization, and mastering; the launch is also trimmed. The two detonation samples have a synthesized pressure and rumble layer (`scripts/remaster-audio.py --heavy-blasts`).
- `zombie-alert.wav`, `zombie-hurt.wav`, `zombie-death.wav`: Ogrebane, [Monster sound effects pack](https://opengameart.org/content/monster-sound-effects-pack), [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/). Converted from monster-1, monster-3 and monster-6 respectively.
- `flame.wav`: synthesized filtered noise generated for Zombiebox, equalized and mastered; no third-party source.
