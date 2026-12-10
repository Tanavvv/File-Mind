import * as THREE from 'three';
import coreVert from './shaders/core.vert.glsl?raw';
import coreFrag from './shaders/core.frag.glsl?raw';
import haloFrag from './shaders/halo.frag.glsl?raw';
import facetVert from './shaders/facet.vert.glsl?raw';
import facetFrag from './shaders/facet.frag.glsl?raw';
import { mulberry32 } from './fragments';

export const leakUniforms = {
  uCoreV: { value: new THREE.Vector3() }, uLeak: { value: 1 }, uFall: { value: 0.4 }, uCoreK: { value: 1 },
  uWarm: { value: new THREE.Color(1.0, 0.42, 0.08) },
};
/** Light leakage: faces toward the core glow amber with distance falloff; outer pieces get almost none. */
// eslint-disable-next-line @typescript-eslint/no-explicit-any
export function injectLeak(sh: any, k: number) {
  Object.assign(sh.uniforms, leakUniforms);
  sh.fragmentShader = 'uniform vec3 uCoreV, uWarm; uniform float uLeak, uFall, uCoreK;\n' + sh.fragmentShader.replace(
    '#include <emissivemap_fragment>',
    `#include <emissivemap_fragment>
    { vec3 tc = uCoreV + vViewPosition; float d = length(tc); vec3 L = tc / max(d, 1e-4);
      float inner = 0.2 + 0.8 * pow(abs(dot(normalize(normal), L)), 1.5);
      totalEmissiveRadiance += uWarm * inner * exp(-d * d * uFall) * uLeak * uCoreK * ${k.toFixed(2)}; }`);
}
function addLeak(m: THREE.MeshStandardMaterial) { m.onBeforeCompile = sh => injectLeak(sh, 0.55); m.customProgramCacheKey = () => 'orb-leak'; }
export function createGlassMaterials() {
  const glass = new THREE.MeshStandardMaterial({ color: 0x0a1418, metalness: 0.55, roughness: 0.12, flatShading: true,
    transparent: true, opacity: 0.72, depthWrite: false, side: THREE.DoubleSide, envMapIntensity: 1.4 });
  const chrome = new THREE.MeshStandardMaterial({ color: 0xffffff, metalness: 1, roughness: 0.1, flatShading: true, side: THREE.DoubleSide, envMapIntensity: 1.6 });
  const obsidian = new THREE.MeshStandardMaterial({ color: 0x2b343a, metalness: 0.85, roughness: 0.28, flatShading: true, envMapIntensity: 1.1 });
  [glass, chrome, obsidian].forEach(addLeak);
  return { glass, chrome, obsidian };
}

/** Core = (1) molten fbm sphere inside, (2) a shell of shrunken gold crystal facets with gaps the molten
 *  interior shows through, (3) tiny emissive gold embers around it, (4) two soft scatter shells. */
export function createCore() {
  const uniforms = { uTime: { value: 0 }, uIntensity: { value: 1 }, uContain: { value: 0 } };
  const group = new THREE.Group();
  const inner = new THREE.Mesh(new THREE.IcosahedronGeometry(0.52, 4), new THREE.ShaderMaterial({ uniforms, vertexShader: coreVert, fragmentShader: coreFrag }));

  const rnd = mulberry32(77), g = new THREE.IcosahedronGeometry(0.66, 2).toNonIndexed(), p = g.attributes.position;
  const face = new Float32Array(p.count), cen = new THREE.Vector3(), v = new THREE.Vector3();
  for (let f = 0; f < p.count / 3; f++) {
    cen.set(0, 0, 0); for (let k = 0; k < 3; k++) cen.add(v.fromBufferAttribute(p, f * 3 + k)); cen.divideScalar(3);
    const push = 1 + (rnd() - 0.5) * 0.14, fid = rnd();
    for (let k = 0; k < 3; k++) {
      v.fromBufferAttribute(p, f * 3 + k).sub(cen).multiplyScalar(0.84).add(cen).multiplyScalar(push);  // shrink => seams; push => crystalline relief
      p.setXYZ(f * 3 + k, v.x, v.y, v.z); face[f * 3 + k] = fid;
    }
  }
  g.setAttribute('aFace', new THREE.BufferAttribute(face, 1)); g.computeVertexNormals();
  const facets = new THREE.Mesh(g, new THREE.ShaderMaterial({ uniforms, vertexShader: facetVert, fragmentShader: facetFrag, side: THREE.DoubleSide }));

  const EMBERS = 420, embers = new THREE.InstancedMesh(new THREE.TetrahedronGeometry(1),
    new THREE.MeshBasicMaterial({ color: new THREE.Color(1, 0.62, 0.18) }), EMBERS);
  const d = new THREE.Object3D(), col = new THREE.Color();
  for (let i = 0; i < EMBERS; i++) {
    d.position.set(rnd() - .5, rnd() - .5, rnd() - .5).normalize().multiplyScalar(0.62 + rnd() * 0.35);
    d.rotation.set(rnd() * 6, rnd() * 6, rnd() * 6); d.scale.setScalar(0.012 + Math.pow(rnd(), 2) * 0.05);
    d.updateMatrix(); embers.setMatrixAt(i, d.matrix); embers.setColorAt(i, col.setScalar(0.5 + rnd() * 2.4));  // >1 blooms
  }
  group.add(inner, facets, embers);

  const mkHalo = (r: number, color: number, pow: number, alpha: number) => new THREE.Mesh(new THREE.SphereGeometry(r, 32, 24),
    new THREE.ShaderMaterial({ uniforms: { uColor: { value: new THREE.Color(color) }, uAlpha: { value: alpha }, uPow: { value: pow } },
      vertexShader: coreVert, fragmentShader: haloFrag, transparent: true, depthWrite: false, blending: THREE.AdditiveBlending }));
  return { group, uniforms, embers, haloIn: mkHalo(0.95, 0xff7a1a, 3, 0.45), haloOut: mkHalo(1.9, 0xff6a10, 2.2, 0.14) };
}

/** Faint cold-teal backdrop glow behind the orb (additive sprite, 128 px texture). */
export function createBackdrop() {
  const c = document.createElement('canvas'); c.width = c.height = 128;
  const x = c.getContext('2d')!, gr = x.createRadialGradient(64, 64, 8, 64, 64, 64);
  gr.addColorStop(0, 'rgba(12,70,95,0.30)'); gr.addColorStop(0.5, 'rgba(8,40,58,0.12)'); gr.addColorStop(1, 'rgba(0,0,0,0)');
  x.fillStyle = gr; x.fillRect(0, 0, 128, 128);
  const sp = new THREE.Sprite(new THREE.SpriteMaterial({ map: new THREE.CanvasTexture(c), blending: THREE.AdditiveBlending, depthWrite: false, transparent: true }));
  sp.scale.setScalar(9); sp.position.z = -3; return sp;
}
