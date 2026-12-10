import * as THREE from 'three';
export type Kind = 'glass' | 'chrome' | 'obsidian' | 'pane';
export const KINDS: Kind[] = ['glass', 'chrome', 'obsidian', 'pane'];
export interface Fragment {
  dirHome: THREE.Vector3; dirConn: THREE.Vector3; rHome: number; rConn: number;
  qHome: THREE.Quaternion; qConn: THREE.Quaternion; scale: THREE.Vector3; homeScale: number; connScale: number;
  spinAxis: THREE.Vector3; spinSpeed: number; phase: number; drift: THREE.Vector3;
  connDelay: number; startDelay: number; shade: number;
}
export interface Layout { frags: Record<Kind, Fragment[]>; tileCount: Record<Kind, number> }
const TAU = Math.PI * 2;
export const mulberry32 = (a: number) => () => {
  a |= 0; a = (a + 0x6d2b79f5) | 0; let t = Math.imul(a ^ (a >>> 15), 1 | a);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
export const KIND_GEOMETRY: Record<Kind, () => THREE.BufferGeometry> = {
  glass: () => new THREE.TetrahedronGeometry(1),               // tiny sharp shards
  chrome: () => new THREE.CylinderGeometry(1, 1, 0.08, 3, 1),  // triangular plates (bright glints)
  obsidian: () => new THREE.BoxGeometry(1, 1, 1),              // dark slabs
  pane: () => new THREE.CylinderGeometry(1, 1, 0.08, 3, 1),    // smoked-glass triangular panes
};
const R_TILE = 1.1;

/**
 * Two populations share the same instances:
 *  - TILES (320): one triangular plate per face of a geodesic sphere. Connected = they snap onto their faces
 *    and form a coherent faceted shell. Disconnected = they are the large scattered panes.
 *  - DEBRIS (~2,400): tiny shards on a jittered Fibonacci lattice, dense at the rim, sparse in front of the core,
 *    sprayed upward (the reference dissolves toward the top). Connected = they settle into the seams.
 */
export function buildFragments(seed: number): Layout {
  const rnd = mulberry32(seed), Y = new THREE.Vector3(0, 1, 0);
  const tiles = { glass: [], chrome: [], obsidian: [], pane: [] } as Record<Kind, Fragment[]>;
  const debris = { glass: [], chrome: [], obsidian: [], pane: [] } as Record<Kind, Fragment[]>;
  const rv = (k = 1) => new THREE.Vector3(rnd() - .5, rnd() - .5, rnd() - .5).multiplyScalar(k);

  const ico = new THREE.IcosahedronGeometry(1, 3).toNonIndexed(), pos = ico.attributes.position;
  const a = new THREE.Vector3(), b = new THREE.Vector3(), c = new THREE.Vector3(), cen = new THREE.Vector3();
  for (let f = 0; f < pos.count / 3; f++) {
    a.fromBufferAttribute(pos, f * 3); b.fromBufferAttribute(pos, f * 3 + 1); c.fromBufferAttribute(pos, f * 3 + 2);
    cen.copy(a).add(b).add(c).divideScalar(3);
    const dirConn = cen.clone().normalize(), rad = (a.distanceTo(cen) + b.distanceTo(cen) + c.distanceTo(cen)) / 3;
    const zA = a.clone().sub(cen); zA.addScaledVector(dirConn, -zA.dot(dirConn)).normalize();   // vertex 0 of the prism points here
    const qConn = new THREE.Quaternion().setFromRotationMatrix(new THREE.Matrix4().makeBasis(dirConn.clone().cross(zA), dirConn, zA));
    const window = dirConn.z > 0.4, kind: Kind = window ? 'pane' : rnd() < 0.4 ? 'chrome' : 'pane';
    const base = rad * R_TILE * 0.93, axis = rv().normalize();
    const homeScale = window ? (rnd() < 0.6 ? 0 : 0.8) : rnd() < 0.08 ? 0 : 0.6 + rnd() * 0.7;   // window opens onto the core
    tiles[kind].push({
      dirHome: dirConn.clone().add(rv(0.14)).normalize(), dirConn, rHome: 1.05 + Math.pow(rnd(), 1.5) * 0.5, rConn: R_TILE,
      qHome: new THREE.Quaternion().setFromAxisAngle(axis, rnd() * TAU), qConn,
      scale: new THREE.Vector3(base, base * (2.5 + rnd() * 2), base), homeScale, connScale: 1,
      spinAxis: rv().normalize(), spinSpeed: (rnd() - .5) * 0.3, phase: rnd() * TAU, drift: rv(),
      connDelay: rnd(), startDelay: 0.5 + rnd() * 1.4, shade: kind === 'chrome' ? 0.05 + Math.pow(rnd(), 1.6) * 1.5 : 0.5 + rnd() * 0.9,
    });
  }

  const N = 2600, ga = Math.PI * (3 - Math.sqrt(5));
  for (let i = 0; i < N; i++) {
    const z = 1 - (2 * (i + 0.5)) / N, r0 = Math.sqrt(1 - z * z), ang = i * ga;
    const dir = new THREE.Vector3(r0 * Math.cos(ang), z, r0 * Math.sin(ang)).add(rv(0.07)).normalize();
    if (dir.z > 0.35 && rnd() < 0.7) continue;      // window onto the core
    if (rnd() < 0.08) continue;
    const layer = rnd(), outlier = layer >= 0.9;
    let rHome = layer < 0.6 ? 1 + rnd() * 0.15 : layer < 0.9 ? 1.15 + rnd() * 0.35 : 1.5 + rnd() * 0.8;
    if (dir.y > 0.2) rHome += rnd() * rnd() * 0.7 * dir.y;   // upward dissolve
    const k = rnd(), kind: Kind = k < 0.4 ? 'glass' : k < 0.7 ? 'chrome' : k < 0.92 ? 'obsidian' : 'pane';
    const base = (0.016 + Math.pow(rnd(), 3) * 0.1) * (outlier ? 0.8 : 1);
    const sx = kind === 'glass' ? [1, .6 + rnd() * .8, .5 + rnd() * .7] : kind === 'obsidian' ? [1, .2 + rnd() * .3, .4 + rnd() * .8] : [1, 1 + rnd() * 2, .8 + rnd() * .4];
    const axis = rv().normalize();
    const qConn = new THREE.Quaternion().setFromUnitVectors(Y, dir).multiply(new THREE.Quaternion().setFromAxisAngle(Y, rnd() * TAU));
    debris[kind].push({
      dirHome: dir, dirConn: dir, rHome, rConn: outlier ? 1.22 : 1.09 + rnd() * 0.1,
      qHome: new THREE.Quaternion().setFromAxisAngle(axis, rnd() * TAU), qConn,
      scale: new THREE.Vector3(base * sx[0], base * sx[1], base * sx[2]), homeScale: 1, connScale: 1.1,
      spinAxis: rv().normalize(), spinSpeed: (rnd() - .5) * 0.5, phase: rnd() * TAU, drift: rv(),
      connDelay: rnd(), startDelay: 0.5 + rnd() * 1.4,
      shade: kind === 'chrome' ? 0.03 + Math.pow(rnd(), 2) * 1.8 : kind === 'glass' ? 0.5 + rnd() * 0.9 : 0.4 + rnd() * 0.8,
    });
  }
  const frags = {} as Record<Kind, Fragment[]>, tileCount = {} as Record<Kind, number>;
  KINDS.forEach(kd => {           // shuffle debris only, so a prefix is an even subsample; tiles always come first
    const d = debris[kd]; for (let i = d.length - 1; i > 0; i--) { const j = (rnd() * (i + 1)) | 0; [d[i], d[j]] = [d[j], d[i]]; }
    frags[kd] = tiles[kd].concat(d); tileCount[kd] = tiles[kd].length;
  });
  return { frags, tileCount };
}
