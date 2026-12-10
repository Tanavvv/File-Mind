import * as THREE from 'three';
import { EffectComposer } from 'three/examples/jsm/postprocessing/EffectComposer.js';
import { RenderPass } from 'three/examples/jsm/postprocessing/RenderPass.js';
import { UnrealBloomPass } from 'three/examples/jsm/postprocessing/UnrealBloomPass.js';
import { OutputPass } from 'three/examples/jsm/postprocessing/OutputPass.js';
import { buildFragments, KIND_GEOMETRY, KINDS, Kind } from './fragments';
import { makeEnvironment } from './environment';
import { createBackdrop, createCore, createGlassMaterials, leakUniforms } from './materials';
import { createLiquid } from './liquid';
import { DEFAULT_PARAMS, OrbParams, OrbState } from './types';

export interface EngineOptions {
  state: OrbState; params?: Partial<OrbParams>; reducedMotion: boolean;
  onReady?: () => void; onStartupComplete?: () => void; onError?: (error: unknown) => void;
}
const smooth = (a: number, b: number, x: number) => { const t = Math.min(1, Math.max(0, (x - a) / (b - a))); return t * t * (3 - 2 * t); };
const easeOut = (t: number) => 1 - Math.pow(1 - t, 3);
const QUALITY = { high: { density: 1, pr: 2, bloom: true }, medium: { density: 0.6, pr: 1.5, bloom: true }, low: { density: 0.35, pr: 1, bloom: false } };
const STARTUP_DURATION = 2.9;

/** Owns everything Three.js. React only calls the setters; the loop never touches React. */
export class OrbEngine {
  private renderer: THREE.WebGLRenderer; private scene = new THREE.Scene(); private camera: THREE.PerspectiveCamera;
  private composer: EffectComposer; private bloomPass: UnrealBloomPass; private backdrop = createBackdrop();
  private root = new THREE.Group(); private env: THREE.Texture;
  private mats = createGlassMaterials(); private core = createCore(); private liquid = createLiquid(); private light: THREE.PointLight;
  private meshes = {} as Record<Kind, THREE.InstancedMesh>; private layout = buildFragments(1337);
  private p: OrbParams; private reduced: boolean; private opts: EngineOptions;
  private target = 0; private conn = 0; private startT = 99; private startDone = true; private time = 0;
  private last = performance.now(); private raf = 0; private ready = false; private ro: ResizeObserver; private disposed = false;
  private renderable = false; private failed = false;
  private dummy = new THREE.Object3D(); private qa = new THREE.Quaternion(); private qb = new THREE.Quaternion(); private tmpV = new THREE.Vector3();

  constructor(private container: HTMLElement, opts: EngineOptions) {
    this.opts = opts; this.reduced = opts.reducedMotion; this.p = { ...DEFAULT_PARAMS, ...opts.params };
    const r = this.renderer = new THREE.WebGLRenderer({ alpha: true, antialias: false, powerPreference: 'high-performance' });
    r.toneMapping = THREE.ACESFilmicToneMapping; r.setClearColor(0x000000, 0);
    container.appendChild(r.domElement); r.domElement.style.cssText = 'position:absolute;inset:0;width:100%;height:100%;display:block';
    this.env = makeEnvironment(r); this.scene.environment = this.env; this.scene.background = null;
    this.camera = new THREE.PerspectiveCamera(34, 1, 0.1, 50); this.camera.position.set(0, 0, 8.8);
    this.scene.add(this.root, this.backdrop);

    const { group, haloIn, haloOut } = this.core;
    this.light = new THREE.PointLight(0xff9a3c, 14, 0, 2);
    this.root.add(group, haloIn, haloOut, this.light, this.liquid.group);
    const rim = new THREE.DirectionalLight(0xbfe0ff, 0.6); rim.position.set(-4, 5, 3);
    const cyan = new THREE.DirectionalLight(0x58c8ff, 0.7); cyan.position.set(5, -2, -4); this.scene.add(rim, cyan);

    const mat = (k: Kind) => (k === 'pane' ? this.mats.glass : this.mats[k]), c = new THREE.Color();
    KINDS.forEach(k => {
      const list = this.layout.frags[k], m = new THREE.InstancedMesh(KIND_GEOMETRY[k](), mat(k), list.length);
      m.instanceMatrix.setUsage(THREE.DynamicDrawUsage); m.frustumCulled = false; m.renderOrder = k === 'glass' || k === 'pane' ? 2 : 1;
      // outer fragments are darker and more matte: the glass fades toward the liquid shell
      list.forEach((f, i) => m.setColorAt(i, c.setScalar(f.shade * (1 - 0.6 * smooth(1.2, 1.8, f.rHome)))));
      this.meshes[k] = m; this.root.add(m);
    });
    haloIn.renderOrder = haloOut.renderOrder = 3;

    this.composer = new EffectComposer(r);
    this.composer.addPass(new RenderPass(this.scene, this.camera));
    this.bloomPass = new UnrealBloomPass(new THREE.Vector2(256, 256), 0.55, 0.45, 0.85);
    this.composer.addPass(this.bloomPass); this.composer.addPass(new OutputPass());

    this.setParams({}); this.setState(opts.state, true);
    this.ro = new ResizeObserver(() => this.resize()); this.ro.observe(container);
    document.addEventListener('visibilitychange', this.handleVisibilityChange);
    this.resize();
  }

  private handleVisibilityChange = () => {
    if (document.hidden) {
      this.renderable = false;
      this.stopFrame();
    } else {
      this.last = performance.now();
      this.resize();
    }
  };

  private scheduleFrame() {
    if (this.disposed || this.failed || !this.renderable || document.hidden || this.raf) return;
    this.raf = requestAnimationFrame(this.frame);
  }

  private stopFrame() {
    if (!this.raf) return;
    cancelAnimationFrame(this.raf);
    this.raf = 0;
  }

  setState(s: OrbState, initial = false) {
    if (s === 'startup') { this.replayStartup(); return; }
    if (s === 'unknown') return;
    this.target = s === 'connected' ? 1 : 0;
    if (initial) { this.conn = this.target; this.startT = 99; this.startDone = true; }
    this.scheduleFrame();
  }
  setReducedMotion(r: boolean) { this.reduced = r; this.last = performance.now(); this.scheduleFrame(); }
  replayStartup(targetState: Exclude<OrbState, 'startup'> = 'disconnected') {
    this.conn = 0;
    this.target = targetState === 'connected' ? 1 : 0;
    this.startT = this.reduced ? 99 : 0;
    this.startDone = this.reduced;
    this.scheduleFrame();
  }
  setParams(part: Partial<OrbParams>) {
    this.p = { ...this.p, ...part }; const q = QUALITY[this.p.quality], p = this.p;
    this.renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, q.pr)); this.renderer.toneMappingExposure = p.exposure;
    this.bloomPass.enabled = q.bloom && p.bloom > 0; this.bloomPass.strength = p.bloom;
    KINDS.forEach(k => { const tc = this.layout.tileCount[k], n = this.layout.frags[k].length; this.meshes[k].count = tc + Math.floor((n - tc) * q.density); });
    this.core.embers.count = Math.floor(420 * q.density);
    this.mats.glass.opacity = p.glassOpacity;
    this.mats.glass.envMapIntensity = p.envIntensity; this.mats.chrome.envMapIntensity = p.envIntensity * 1.15; this.mats.obsidian.envMapIntensity = p.envIntensity * 0.8;
    this.resize();
  }
  private resize() {
    const w = this.container.clientWidth, h = this.container.clientHeight;
    if (!w || !h || document.hidden) {
      this.renderable = false;
      this.stopFrame();
      return;
    }
    this.renderable = true;
    this.renderer.setSize(w, h, false); this.composer.setPixelRatio(this.renderer.getPixelRatio()); this.composer.setSize(w, h);
    this.camera.aspect = w / h; this.camera.fov = w / h < 0.8 ? 44 : 34; this.camera.updateProjectionMatrix();
    this.last = performance.now();
    this.scheduleFrame();
  }

  private frame = (now: number) => {
    this.raf = 0;
    if (this.disposed || !this.renderable || document.hidden) return;
    try {
    const dt = Math.min(0.05, (now - this.last) / 1000); this.last = now;
    const p = this.p, red = this.reduced;
    this.time += dt * (red ? 0 : p.speed); if (this.startT < 50) this.startT += dt;
    if (!this.startDone && this.startT >= STARTUP_DURATION) {
      this.startDone = true; this.opts.onStartupComplete?.();
    }
    const rate = red ? 4 : p.speed / 3;
    this.conn += Math.sign(this.target - this.conn) * Math.min(Math.abs(this.target - this.conn), dt * rate);
    const conn = this.conn, cK = smooth(0.1, 1.4, this.startT), pulse = 1 + 0.05 * Math.sin(this.time * 1.3), L = p.lightIntensity * cK * pulse;

    // Core: faceted gold crystal + molten interior + embers. Connected = hotter, tighter.
    const { group, haloIn, haloOut, uniforms, embers } = this.core;
    uniforms.uTime.value = this.time; uniforms.uIntensity.value = L * (1 + 0.25 * conn); uniforms.uContain.value = conn;
    group.scale.setScalar(0.25 + 0.75 * smooth(0, 1.2, this.startT)); group.rotation.y = this.time * 0.15; group.rotation.x = this.time * 0.05;
    embers.scale.setScalar(1 - 0.14 * conn);
    haloIn.scale.setScalar(1 - 0.18 * conn); haloOut.scale.setScalar(1 - 0.35 * conn);
    (haloIn.material as THREE.ShaderMaterial).uniforms.uAlpha.value = 0.45 * L;
    (haloOut.material as THREE.ShaderMaterial).uniforms.uAlpha.value = 0.14 * L * (1 - 0.4 * conn);
    this.light.intensity = 14 * L * p.size * p.size * (1 + 0.3 * conn);
    // gentle sway (not a full spin) keeps the window onto the core facing the viewer
    this.root.scale.setScalar(p.size); this.root.rotation.y = Math.sin(this.time * 0.12) * 0.55; this.root.rotation.x = Math.sin(this.time * 0.09 + 1) * 0.12;
    leakUniforms.uLeak.value = p.leak; leakUniforms.uCoreK.value = cK;
    leakUniforms.uFall.value = (0.4 * (1 + 0.9 * conn)) / (p.size * p.size);
    this.camera.updateMatrixWorld(); leakUniforms.uCoreV.value.set(0, 0, 0).applyMatrix4(this.camera.matrixWorldInverse);

    this.liquid.update(this.time, conn, smooth(0.8, 2.6, this.startT), p.liquid, p.membrane);

    const d = this.dummy, qa = this.qa, qb = this.qb, v = this.tmpV, sepK = (m: number) => p.separation * (1 - m) + m;
    KINDS.forEach(k => {
      const mesh = this.meshes[k], list = this.layout.frags[k], n = mesh.count;
      for (let i = 0; i < n; i++) {
        const f = list[i];
        const m = smooth(0, 1, Math.min(1, Math.max(0, conn * 1.6 - f.connDelay * 0.6)));
        const r = 1 + (f.rHome + (f.rConn - f.rHome) * m - 1) * sepK(m);
        const dr = Math.sin(this.time * 0.5 + f.phase) * 0.035 * (1 - 0.75 * m);
        v.copy(f.dirHome).lerp(f.dirConn, m).normalize().multiplyScalar(r).addScaledVector(f.drift, dr);
        const sp0 = Math.min(1, Math.max(0, (this.startT - f.startDelay) / 0.9)), e = easeOut(sp0);
        d.position.copy(v).multiplyScalar(1 + (1 - e) * 0.9);
        qa.copy(f.qHome).slerp(f.qConn, m);
        qb.setFromAxisAngle(f.spinAxis, this.time * f.spinSpeed * (1 - m) + (1 - e) * 3.5);
        d.quaternion.copy(qa).multiply(qb);
        d.scale.copy(f.scale).multiplyScalar((f.homeScale + (f.connScale - f.homeScale) * m) * smooth(0, 1, sp0));
        d.updateMatrix(); mesh.setMatrixAt(i, d.matrix);
      }
      mesh.instanceMatrix.needsUpdate = true;
    });
    this.composer.render();
    if (!this.ready) { this.ready = true; this.opts.onReady?.(); }
    const stateAnimating = Math.abs(this.target - this.conn) > 0.0001 || (!this.startDone && this.startT < STARTUP_DURATION);
    if (!this.reduced || stateAnimating) this.scheduleFrame();
    } catch (error) {
      this.failed = true;
      this.stopFrame();
      try { this.dispose(); } catch (disposeError) { console.error('Filemind orb cleanup failed.', disposeError); }
      this.opts.onError?.(error);
    }
  };

  dispose() {
    if (this.disposed) return;
    this.disposed = true; this.stopFrame(); this.ro.disconnect();
    document.removeEventListener('visibilitychange', this.handleVisibilityChange);
    this.scene.traverse(o => { const m = o as THREE.Mesh; if (m.isMesh) { m.geometry.dispose(); const mt = m.material as THREE.Material | THREE.Material[]; (Array.isArray(mt) ? mt : [mt]).forEach(x => x.dispose()); } });
    const bm = this.backdrop.material; bm.map?.dispose(); bm.dispose();
    (Object.values(this.meshes) as THREE.InstancedMesh[]).forEach(m => m.dispose());
    this.env.dispose(); this.composer.dispose(); this.bloomPass.dispose(); this.renderer.dispose(); this.renderer.domElement.remove();
  }
}
