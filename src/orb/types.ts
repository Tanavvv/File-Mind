export type OrbState = 'startup' | 'unknown' | 'disconnected' | 'connected';
export type OrbQuality = 'high' | 'medium' | 'low';

/** Tunable look parameters. All are live-updatable (no rebuild) except `quality`, which resizes instance counts. */
export interface OrbParams {
  size: number;          // overall scale, 1 = default
  speed: number;         // animation speed multiplier
  lightIntensity: number;// core emission + point light
  leak: number;          // how strongly the core lights nearby glass
  separation: number;    // multiplier on fragment distance from core (gap size)
  glassOpacity: number;  // smoked-glass opacity
  envIntensity: number;  // strength of procedural reflections
  bloom: number;         // bloom strength (0 = off)
  exposure: number;      // tone-mapping exposure
  liquid: number;        // outer liquid shell tendril amount (0 = calm skin)
  membrane: number;      // how much of the liquid shell is solid vs. perforated web
  quality: OrbQuality;
}
export const DEFAULT_PARAMS: OrbParams = {
  size: 1, speed: 1, lightIntensity: 1, leak: 1, separation: 1,
  glassOpacity: 0.72, envIntensity: 1.4, bloom: 0.55, exposure: 1.1, liquid: 1, membrane: 1, quality: 'high',
};
