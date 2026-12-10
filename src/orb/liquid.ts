import * as THREE from 'three';
import noise from './shaders/noise.glsl?raw';
import { injectLeak } from './materials';

/** Viscous glossy-black outer shell: a displaced, perforated membrane with sparse tendrils.
 *  Shape is computed in the vertex shader (domain-warped noise: slow swells + sparse pulled-out tendrils,
 *  normals by finite differences). Holes are noise-thresholded in the fragment shader, leaving thin
 *  membranes/webs. Connected = tendrils retract and holes close. */
export function createLiquid() {
  const u = { uTime: { value: 0 }, uCoh: { value: 0 }, uReveal: { value: 1 }, uR: { value: 1.5 }, uAmt: { value: 1 }, uW: { value: 0.2 } };
  const glossyBlack = { color: 0x020304, roughness: 0.28, metalness: 0, clearcoat: 0.9, clearcoatRoughness: 0.1, envMapIntensity: 0.7, side: THREE.DoubleSide } as const;

  const shellMat = new THREE.MeshPhysicalMaterial(glossyBlack);
  shellMat.onBeforeCompile = sh => {
    Object.assign(sh.uniforms, u);
    sh.vertexShader = `uniform float uTime,uCoh,uReveal,uR,uAmt; varying vec3 vDir;\n${noise}
      vec3 warp(vec3 p){ float t=uTime*.10; return vec3(ofbm(p+vec3(t,0.,0.)), ofbm(p+vec3(5.2,t,1.3)), ofbm(p+vec3(2.7,-t,9.1))); }
      float radiusAt(vec3 d){
        vec3 w = warp(d*1.3);
        float lump = ofbm(d*1.8 + w*1.6) - .5;                                     // slow viscous swells
        float tn = ofbm(d*4.2 + w*2.2 + vec3(0.,uTime*.05,0.));
        float tendril = pow(smoothstep(.62,.85,tn), 1.6);                          // sparse pulled-out peaks
        return uR*(.75+.25*uReveal)*(1. + lump*.34*(1.-.5*uCoh)) + tendril*.95*(1.-.8*uCoh)*uAmt*uReveal;
      }\n` + sh.vertexShader
      .replace('#include <beginnormal_vertex>', `
        vec3 dir = normalize(position); vDir = dir;
        vec3 t1 = normalize(cross(dir, vec3(0.,1.,.0001))), t2 = cross(dir, t1); float e = .012;
        vec3 d1 = normalize(dir + t1*e), d2 = normalize(dir + t2*e);
        vec3 P0 = dir*radiusAt(dir), P1 = d1*radiusAt(d1), P2 = d2*radiusAt(d2);
        vec3 objectNormal = normalize(cross(P1-P0, P2-P0)); if (dot(objectNormal, dir) < 0.) objectNormal = -objectNormal;`)
      .replace('#include <begin_vertex>', 'vec3 transformed = P0;');
    sh.fragmentShader = `uniform float uTime,uW; varying vec3 vDir;\n${noise}\n` + sh.fragmentShader.replace('#include <clipping_planes_fragment>', `#include <clipping_planes_fragment>
      { vec3 d = vDir; vec3 w = vec3(ofbm(d*1.7+uTime*.04), ofbm(d*1.7+4.1), ofbm(d*1.7+8.3));
        float hf = abs(2.*ofbm(d*2.7 + 1.5*w) - 1.);                              // distance from an iso-surface => thin webs
        float vis = uW * (1. - .85*smoothstep(.25,.8,d.z));                       // window in front of the core
        if (hf > vis) discard; }`);
    injectLeak(sh, 0.1);
  };
  shellMat.customProgramCacheKey = () => 'orb-liquid-shell';
  const shell = new THREE.Mesh(new THREE.IcosahedronGeometry(1, 32), shellMat);
  shell.frustumCulled = false;

  function update(time: number, conn: number, reveal: number, amt: number, membrane: number) {
    u.uTime.value = time; u.uCoh.value = conn; u.uReveal.value = reveal; u.uAmt.value = amt;
    u.uR.value = 1.5 + 0.35 * (1 - conn);
    u.uW.value = (0.2 + 0.16 * conn) * membrane * reveal;
  }
  const group = new THREE.Group(); group.add(shell);
  return { group, update };
}
