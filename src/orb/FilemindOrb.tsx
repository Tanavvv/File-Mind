import { forwardRef, useEffect, useImperativeHandle, useRef, CSSProperties } from 'react';
import { OrbEngine } from './OrbEngine';
import { OrbParams, OrbState } from './types';
export type { OrbParams, OrbState, OrbQuality } from './types';
export { DEFAULT_PARAMS } from './types';

export interface FilemindOrbProps {
  state?: OrbState;               // 'startup' plays the intro, then settles to disconnected
  size?: number;                  // 1 = default
  reducedMotion?: boolean;        // default: follows prefers-reduced-motion
  onReady?: () => void;           // first frame rendered
  onStartupComplete?: () => void; // intro finished
  onError?: (error: unknown) => void;
  params?: Partial<OrbParams>;    // optional look/quality tuning (dev panel uses this)
  className?: string; style?: CSSProperties;
}
export interface FilemindOrbHandle { replayStartup(state?: Exclude<OrbState, 'startup'>): void }

/** Fills its parent (position:relative + a size is required on the parent or via className/style). */
export const FilemindOrb = forwardRef<FilemindOrbHandle, FilemindOrbProps>(function FilemindOrb(
  { state = 'unknown', size = 1, reducedMotion, onReady, onStartupComplete, onError, params, className, style }, ref) {
  const host = useRef<HTMLDivElement>(null), engine = useRef<OrbEngine | null>(null);
  const cb = useRef({ onReady, onStartupComplete, onError }); cb.current = { onReady, onStartupComplete, onError };
  const first = useRef({ state, size, params, reducedMotion });

  useEffect(() => {
    const f = first.current;
    const reduced = f.reducedMotion ?? matchMedia('(prefers-reduced-motion: reduce)').matches;
    let e: OrbEngine;
    try {
      e = new OrbEngine(host.current!, { state: f.state, reducedMotion: reduced, params: { ...f.params, size: f.size },
        onReady: () => cb.current.onReady?.(),
        onStartupComplete: () => cb.current.onStartupComplete?.(),
        onError: (error) => cb.current.onError?.(error) });
    } catch (error) {
      host.current?.replaceChildren();
      cb.current.onError?.(error);
      return;
    }
    engine.current = e; return () => { e.dispose(); engine.current = null; };
  }, []);
  useEffect(() => { engine.current?.setState(state); }, [state]);
  useEffect(() => { if (reducedMotion !== undefined) engine.current?.setReducedMotion(reducedMotion); }, [reducedMotion]);
  useEffect(() => { engine.current?.setParams({ ...params, size }); }, [size, params]);
  useImperativeHandle(ref, () => ({ replayStartup: (targetState) => engine.current?.replayStartup(targetState) }), []);
  return <div ref={host} className={className} style={{ position: 'absolute', inset: 0, ...style }} aria-hidden="true" />;
});
