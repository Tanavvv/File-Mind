import { useRef, useState } from 'react';
import { FilemindOrb, FilemindOrbHandle, OrbParams, OrbState, DEFAULT_PARAMS } from './orb';

const SLIDERS: [keyof OrbParams, string, number, number, number][] = [
  ['size', 'Size', 0.5, 1.5, 0.01], ['speed', 'Animation speed', 0.2, 2, 0.01],
  ['lightIntensity', 'Core light', 0, 2, 0.01], ['leak', 'Light leakage onto glass', 0, 3, 0.01],
  ['separation', 'Fragment separation', 0.3, 1.8, 0.01], ['liquid', 'Liquid tendrils', 0, 1.5, 0.01], ['membrane', 'Shell solidity (less = more holes)', 0.3, 2, 0.01], ['glassOpacity', 'Glass opacity', 0.2, 1, 0.01],
  ['envIntensity', 'Reflection strength', 0, 3, 0.01], ['bloom', 'Bloom', 0, 1.5, 0.01], ['exposure', 'Exposure', 0.5, 2, 0.01],
];

export function Playground() {
  const [state, setState] = useState<OrbState>('startup');
  const [params, setParams] = useState<OrbParams>(DEFAULT_PARAMS);
  const [reduced, setReduced] = useState(false);
  const orb = useRef<FilemindOrbHandle>(null);
  const set = <K extends keyof OrbParams>(k: K, v: OrbParams[K]) => setParams(p => ({ ...p, [k]: v }));
  const btn = (s: OrbState, label: string) => <button aria-pressed={state === s} onClick={() => setState(s)}>{label}</button>;
  return (
    <div className="app">
      <div className="stage">
        <FilemindOrb ref={orb} state={state} size={params.size} params={params} reducedMotion={reduced ? true : undefined}
          onStartupComplete={() => setState(s => (s === 'startup' ? 'disconnected' : s))} />
      </div>
      <aside className="panel" aria-label="Development controls">
        <h2>State</h2>
        <div className="row">
          {btn('disconnected', 'Disconnected')}{btn('connected', 'Connected')}
          <button onClick={() => { setState('startup'); orb.current?.replayStartup(); }}>Replay startup</button>
        </div>
        <h2>Look</h2>
        {SLIDERS.map(([k, label, min, max, step]) => (
          <label key={k}>{label}<span>{(params[k] as number).toFixed(2)}</span>
            <input type="range" min={min} max={max} step={step} value={params[k] as number} onChange={e => set(k, +e.target.value as never)} /></label>
        ))}
        <h2>Performance</h2>
        <label>Quality <select value={params.quality} onChange={e => set('quality', e.target.value as OrbParams['quality'])}>
          <option value="high">High</option><option value="medium">Medium</option><option value="low">Low (no bloom)</option></select></label>
        <label><input type="checkbox" checked={reduced} onChange={e => setReduced(e.target.checked)} /> Force reduced motion</label>
        <div className="row" style={{ marginTop: 12 }}><button onClick={() => setParams(DEFAULT_PARAMS)}>Reset parameters</button></div>
      </aside>
    </div>
  );
}
