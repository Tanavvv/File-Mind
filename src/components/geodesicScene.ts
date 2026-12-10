import * as THREE from "three";

export type OrbStatus = "disconnected" | "connected";

export type OrbFragment = {
  group: THREE.Group;
  entryPosition: THREE.Vector3;
  disconnectedPosition: THREE.Vector3;
  connectedPosition: THREE.Vector3;
  entryRotation: THREE.Quaternion;
  disconnectedRotation: THREE.Quaternion;
  connectedRotation: THREE.Quaternion;
  delay: number;
  opacity: number;
  material: THREE.MeshPhysicalMaterial;
};

export type GeodesicScene = {
  renderer: THREE.WebGLRenderer;
  scene: THREE.Scene;
  camera: THREE.PerspectiveCamera;
  orb: THREE.Group;
  fragments: OrbFragment[];
  innerLight: THREE.PointLight;
  coreMaterial: THREE.MeshPhysicalMaterial;
  glowMaterial: THREE.SpriteMaterial | null;
  resize: (width: number, height: number) => void;
  dispose: () => void;
};

const palette = [0x463e34, 0x5c5346, 0x766957, 0x988570, 0x4d493f, 0x827d70];
const zAxis = new THREE.Vector3(0, 0, 1);

function makeEnvironmentTexture() {
  const canvas = document.createElement("canvas");
  canvas.width = 1024;
  canvas.height = 512;
  const context = canvas.getContext("2d");
  if (!context) return null;

  const base = context.createLinearGradient(0, 0, 0, canvas.height);
  base.addColorStop(0, "#4a443a");
  base.addColorStop(0.45, "#25221d");
  base.addColorStop(1, "#0f0e0c");
  context.fillStyle = base;
  context.fillRect(0, 0, canvas.width, canvas.height);

  const glow = context.createRadialGradient(500, 230, 10, 500, 230, 460);
  glow.addColorStop(0, "rgba(193, 107, 61, .24)");
  glow.addColorStop(0.42, "rgba(129, 91, 61, .12)");
  glow.addColorStop(1, "rgba(15, 14, 12, 0)");
  context.fillStyle = glow;
  context.fillRect(0, 0, canvas.width, canvas.height);

  context.save();
  context.filter = "blur(24px)";
  context.fillStyle = "rgba(232, 223, 208, .48)";
  context.fillRect(132, 92, 190, 15);
  context.fillStyle = "rgba(232, 223, 208, .32)";
  context.fillRect(760, 152, 86, 12);
  context.fillStyle = "rgba(217, 164, 107, .3)";
  context.fillRect(410, 390, 250, 8);
  context.restore();

  const texture = new THREE.CanvasTexture(canvas);
  texture.mapping = THREE.EquirectangularReflectionMapping;
  texture.colorSpace = THREE.SRGBColorSpace;
  texture.needsUpdate = true;
  return texture;
}

function makeGlowTexture() {
  const canvas = document.createElement("canvas");
  canvas.width = 128;
  canvas.height = 128;
  const context = canvas.getContext("2d");
  if (!context) return null;

  const gradient = context.createRadialGradient(64, 64, 2, 64, 64, 63);
  gradient.addColorStop(0, "rgba(235, 137, 73, .6)");
  gradient.addColorStop(0.3, "rgba(193, 107, 61, .27)");
  gradient.addColorStop(0.7, "rgba(160, 78, 42, .08)");
  gradient.addColorStop(1, "rgba(160, 78, 42, 0)");
  context.fillStyle = gradient;
  context.fillRect(0, 0, 128, 128);

  const texture = new THREE.CanvasTexture(canvas);
  texture.colorSpace = THREE.SRGBColorSpace;
  return texture;
}

function fragmentMaterial(variation: number, materials: Map<number, THREE.MeshPhysicalMaterial>) {
  const variant = Math.min(11, Math.floor(variation * 12));
  const existing = materials.get(variant);
  if (existing) return existing;

  const opacity = 0.48 + (variant / 11) * 0.39;
  const material = new THREE.MeshPhysicalMaterial({
    color: palette[variant % palette.length],
    metalness: 0.36 + (variant % 4) * 0.07,
    roughness: 0.14 + ((variant + 1) % 4) * 0.035,
    clearcoat: 0.95,
    clearcoatRoughness: 0.09 + (variant % 3) * 0.035,
    reflectivity: 0.9,
    envMapIntensity: 1.45,
    transparent: true,
    opacity,
    depthWrite: true,
    side: THREE.DoubleSide,
  });
  materials.set(variant, material);
  return material;
}

function createFragmentLayer(
  detail: number,
  layerRadius: number,
  shardScale: number,
  seedOffset: number,
  orb: THREE.Group,
  fragments: OrbFragment[],
  materials: Map<number, THREE.MeshPhysicalMaterial>,
) {
  const sphere = new THREE.IcosahedronGeometry(1, detail);
  const positions = sphere.getAttribute("position");
  const up = new THREE.Vector3(0, 1, 0);

  for (let vertexIndex = 0; vertexIndex < positions.count; vertexIndex += 3) {
    const a = new THREE.Vector3().fromBufferAttribute(positions, vertexIndex);
    const b = new THREE.Vector3().fromBufferAttribute(positions, vertexIndex + 1);
    const c = new THREE.Vector3().fromBufferAttribute(positions, vertexIndex + 2);
    const faceCenter = a.clone().add(b).add(c).multiplyScalar(1 / 3);
    const direction = faceCenter.clone().normalize();
    let tangent = a.clone().sub(faceCenter).normalize();
    if (Math.abs(tangent.dot(direction)) > 0.98) tangent = up.clone().cross(direction).normalize();
    const bitangent = direction.clone().cross(tangent).normalize();
    const seed = (Math.sin((vertexIndex / 3 + seedOffset) * 78.233) * 43758.5453) % 1;
    const variation = (seed + 1) % 1;
    const size = shardScale * (0.78 + variation * 0.42);
    const points = [a, b, c].map((point) => {
      const relative = point.clone().sub(faceCenter);
      return {
        x: relative.dot(tangent) * layerRadius * size,
        y: relative.dot(bitangent) * layerRadius * size,
      };
    });

    const shape = new THREE.Shape();
    shape.moveTo(points[0].x, points[0].y);
    shape.lineTo(points[1].x, points[1].y);
    shape.lineTo(points[2].x, points[2].y);
    shape.closePath();

    const thickness = 0.035 + variation * 0.055;
    const geometry = new THREE.ExtrudeGeometry(shape, {
      depth: thickness,
      bevelEnabled: true,
      bevelSegments: 1,
      bevelSize: 0.018 + variation * 0.012,
      bevelThickness: 0.018 + variation * 0.012,
      curveSegments: 1,
    });
    geometry.translate(0, 0, -thickness / 2);
    geometry.computeVertexNormals();

    const material = fragmentMaterial(variation, materials);
    const group = new THREE.Group();
    const mesh = new THREE.Mesh(geometry, material);
    mesh.castShadow = false;
    mesh.receiveShadow = false;
    group.add(mesh);
    orb.add(group);

    const disconnectedDistance = layerRadius + (variation - 0.5) * (detail === 0 ? 0.14 : 0.38);
    const connectedDistance = layerRadius * (detail === 0 ? 0.9 : 0.865);
    const entryDistance = disconnectedDistance + 0.3 + variation * 0.42;
    const tangentDrift = new THREE.Vector3().crossVectors(direction, tangent).normalize();
    const drift = tangent.clone().multiplyScalar((variation - 0.5) * 0.12)
      .add(tangentDrift.multiplyScalar((0.5 - variation) * 0.1));

    const disconnectedPosition = direction.clone().multiplyScalar(disconnectedDistance).add(drift);
    const connectedPosition = direction.clone().multiplyScalar(connectedDistance);
    const entryPosition = direction.clone().multiplyScalar(entryDistance)
      .add(drift.clone().multiplyScalar(1.5));
    const baseRotation = new THREE.Quaternion().setFromUnitVectors(zAxis, direction);
    const disconnectedRotation = baseRotation.clone().multiply(
      new THREE.Quaternion().setFromAxisAngle(direction, (variation - 0.5) * 0.58),
    );
    const entryTilt = new THREE.Quaternion().setFromEuler(
      new THREE.Euler((variation - 0.5) * 0.48, (0.5 - variation) * 0.62, (variation - 0.5) * 0.8),
    );

    fragments.push({
      group,
      entryPosition,
      disconnectedPosition,
      connectedPosition,
      entryRotation: baseRotation.clone().multiply(entryTilt),
      disconnectedRotation,
      connectedRotation: baseRotation,
      delay: variation * 280,
      opacity: material.opacity,
      material,
    });
  }

  sphere.dispose();
}

export function createGeodesicScene(canvas: HTMLCanvasElement): GeodesicScene {
  const scene = new THREE.Scene();
  const orb = new THREE.Group();
  scene.add(orb);
  const camera = new THREE.PerspectiveCamera(35, 1, 0.1, 30);
  camera.position.set(0, 0, 7.35);

  const renderer = new THREE.WebGLRenderer({
    canvas,
    alpha: true,
    antialias: true,
    powerPreference: "low-power",
    premultipliedAlpha: false,
  });
  renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1.5));
  renderer.setClearColor(0x000000, 0);
  renderer.outputColorSpace = THREE.SRGBColorSpace;
  renderer.toneMapping = THREE.ACESFilmicToneMapping;
  renderer.toneMappingExposure = 1.15;

  const environment = makeEnvironmentTexture();
  if (environment) scene.environment = environment;

  scene.add(new THREE.HemisphereLight(0xd6c5aa, 0x171411, 1.12));

  const keyLight = new THREE.DirectionalLight(0xe8dfd0, 2.7);
  keyLight.position.set(-3.5, 4.2, 4.5);
  scene.add(keyLight);

  const rimLight = new THREE.DirectionalLight(0xd9a46b, 1.65);
  rimLight.position.set(4.4, -1.2, -2.5);
  scene.add(rimLight);

  const innerLight = new THREE.PointLight(0xc16b3d, 0, 4.3, 2);
  orb.add(innerLight);

  const glowTexture = makeGlowTexture();
  let glowMaterial: THREE.SpriteMaterial | null = null;
  if (glowTexture) {
    glowMaterial = new THREE.SpriteMaterial({
      map: glowTexture,
      color: 0xd88754,
      transparent: true,
      opacity: 0,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
      toneMapped: false,
    });
    const glow = new THREE.Sprite(glowMaterial);
    glow.scale.set(2.75, 2.75, 1);
    glow.position.z = -0.36;
    glow.renderOrder = -1;
    orb.add(glow);
  }

  const coreMaterial = new THREE.MeshPhysicalMaterial({
    color: 0x763719,
    emissive: 0x9c421e,
    emissiveIntensity: 0.2,
    metalness: 0.18,
    roughness: 0.26,
    clearcoat: 0.9,
    clearcoatRoughness: 0.2,
    envMapIntensity: 1.2,
  });
  const core = new THREE.Mesh(new THREE.IcosahedronGeometry(0.56, 1), coreMaterial);
  orb.add(core);

  const innerShell = new THREE.Mesh(
    new THREE.IcosahedronGeometry(0.97, 1),
    new THREE.MeshPhysicalMaterial({
      color: 0x494035,
      metalness: 0.38,
      roughness: 0.28,
      clearcoat: 0.8,
      clearcoatRoughness: 0.17,
      transparent: true,
      opacity: 0.28,
      depthWrite: false,
      side: THREE.DoubleSide,
      envMapIntensity: 1.25,
    }),
  );
  orb.add(innerShell);

  const fragments: OrbFragment[] = [];
  const fragmentMaterials = new Map<number, THREE.MeshPhysicalMaterial>();
  createFragmentLayer(1, 1.77, 1, 0, orb, fragments, fragmentMaterials);
  createFragmentLayer(0, 1.12, 0.63, 160, orb, fragments, fragmentMaterials);

  const resize = (width: number, height: number) => {
    const safeWidth = Math.max(1, width);
    const safeHeight = Math.max(1, height);
    camera.aspect = safeWidth / safeHeight;
    camera.updateProjectionMatrix();
    renderer.setSize(safeWidth, safeHeight, false);
  };

  const dispose = () => {
    scene.traverse((object) => {
      if (object instanceof THREE.Mesh) {
        object.geometry.dispose();
        const materials = Array.isArray(object.material) ? object.material : [object.material];
        materials.forEach((material) => material.dispose());
      } else if (object instanceof THREE.Sprite) {
        object.material.dispose();
      }
    });
    fragmentMaterials.forEach((material) => material.dispose());
    environment?.dispose();
    glowTexture?.dispose();
    renderer.dispose();
  };

  return { renderer, scene, camera, orb, fragments, innerLight, coreMaterial, glowMaterial, resize, dispose };
}
