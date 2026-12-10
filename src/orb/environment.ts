import * as THREE from 'three';
/** Procedural studio: near-black room, a few very bright panels. Big white panels low/left/right create the
 *  blazing triangular glints on the rim; cyan strips give the cold edge light; a faint warm bounce. */
export function makeEnvironment(renderer: THREE.WebGLRenderer): THREE.Texture {
  const s = new THREE.Scene(); s.background = new THREE.Color(0x010305);
  const panel = (w: number, h: number, p: [number, number, number], c: number, k: number) => {
    const m = new THREE.Mesh(new THREE.PlaneGeometry(w, h),
      new THREE.MeshBasicMaterial({ color: new THREE.Color(c).multiplyScalar(k), side: THREE.DoubleSide }));
    m.position.set(...p); m.lookAt(0, 0, 0); s.add(m);
  };
  panel(8, 3, [-6, 6, 4], 0xffffff, 10);
  panel(2.5, 8, [7, 1, 2], 0x9fd8ff, 6);
  panel(6, 2, [0, -6, 5], 0xffc890, 2.2);
  panel(3, 3, [0, 2, -8], 0x8fc4ff, 3.5);
  panel(1.2, 5, [-8, -1, -2], 0xffffff, 6);
  panel(1.2, 4, [5, -4, -5], 0xffffff, 4);
  panel(3, 6, [-8, -3, 3], 0xffffff, 9);      // left rim glints
  panel(3, 6, [8, -4, 3], 0xffffff, 9);       // right rim glints
  panel(7, 2.5, [0, -8, 4], 0xffffff, 7);     // bottom big triangle flare
  const pm = new THREE.PMREMGenerator(renderer);
  const tex = pm.fromScene(s, 0.015).texture; pm.dispose();
  s.traverse(o => { const m = o as THREE.Mesh; if (m.isMesh) { m.geometry.dispose(); (m.material as THREE.Material).dispose(); } });
  return tex;
}
