# County mech

Zombiebox uses the supplied Grimdark modular walker V2 chassis and four arm
modules. The original package describes the geometry and textures as
procedurally authored without external assets. The selected source GLBs,
authoring scripts, and [original integration guide](INTEGRATION.md) accompany
the runtime assets.

The browser and Android renderer share the vertex-colored mobile variant.
Run `python3 assets/mech/convert.py` to regenerate the embedded rig files from
the five GLBs in `mobile/`. Conversion retains the authored joints and weapon
locators and uses unlit material colors for the optics and indicators.
