# Filemind orb playground

Standalone React + TypeScript + Three.js (direct, no R3F) + Vite. Nothing here touches your Filemind project.

## Run
    npm install
    npm run dev        # opens http://localhost:5173
    npm run build      # type-check + production build

## Component API (`src/orb`)
    <FilemindOrb ref state size reducedMotion onReady onStartupComplete params />
- `state`: `'startup' | 'disconnected' | 'connected'`. `startup` plays the ~2.9 s intro, then settles to disconnected and fires `onStartupComplete`.
- `size`: scale, 1 = default. `reducedMotion`: defaults to the OS `prefers-reduced-motion`; when on, no intro, no drift/spin, fast state changes.
- `onReady`: fires after the first frame renders.
- `params` (optional): `lightIntensity, leak, separation, glassOpacity, envIntensity, bloom, exposure, speed, quality ('high'|'medium'|'low')`.
- ref handle: `replayStartup()`.
- The component fills its parent: give the parent `position: relative` and a size.

## Integrating into Filemind (replacing `GeodesicOrb`)
1. `npm i three && npm i -D @types/three` (keep three on ^0.160).
2. Copy `src/orb/` into the app. Vite is required for the `?raw` GLSL imports.
3. Swap `<GeodesicOrb .../>` for `<FilemindOrb state={vaultConnected ? 'connected' : 'disconnected'} />`; use `state="startup"` on first launch.
4. Pick `quality` per device (`'medium'` is a good laptop default).

## Structure
`fragments.ts` layout (seeded, deterministic) · `environment.ts` procedural reflections · `materials.ts` glass + core + leak injection · `shaders/` GLSL · `OrbEngine.ts` scene, loop, states · `FilemindOrb.tsx` React wrapper.

## How the core lights the glass (and the limits)
- Real `PointLight` at the core, plus a shader injection on every glass material: faces toward the core glow amber with distance falloff, outer pieces get almost none.
- Core is a domain-warped fbm shader (veins, hot centre, moving convection); two additive fresnel shells give scatter without a flat sprite.
- **Limit:** there are no shadow-cast light shafts through gaps (would need volumetric shadowing). Gap leakage comes from the bright core being visible through gaps plus the falloff-lit fragment edges.
- **Limit:** glass is alpha-blended, not refractive (true transmission on 1,200 instances is too costly on a 4 GB GPU); depth reads come from reflections, layering and opacity variation.
- Transparent instanced shards are not depth-sorted; at the default opacity this is hard to notice.

## v2: layers from core to outside
1. **Core:** molten noise sphere inside a shell of shrunken gold crystal facets (per-facet tint, glints, twinkle) plus ~420 emissive embers.
2. **Glass layer:** tiny shards and plates near the core, getting darker and more matte with radius. 320 larger triangular panes double as the connected shell.
3. **Liquid layer (`liquid.ts`):** glossy-black perforated membrane with swells and sparse tendrils.
- Connected: panes snap onto a geodesic tiling, the front window closes, tendrils retract, holes shrink, and the core tightens.
- New dev sliders: *Liquid tendrils*, *Shell solidity*. The orb sways instead of fully spinning so the front window keeps facing the viewer.
- Not verified on a GPU yet: hole density, tendril height and leak strength are first estimates and will need tuning.
