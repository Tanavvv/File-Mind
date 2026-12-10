import { useEffect, useRef } from "react";
import { createGeodesicScene, type OrbStatus } from "./geodesicScene";
import "./GeodesicOrb.css";

type GeodesicOrbProps = {
  status: OrbStatus;
  startup?: boolean;
};

type OrbRuntime = {
  reducedMotion: boolean;
  render: (time: number) => void;
  cleanup: () => void;
};

const INTRO_DURATION = 1_900;
const CONNECT_TRANSITION_DURATION = 1_150;
const REDUCED_MOTION_QUERY = "(prefers-reduced-motion: reduce)";

function easeOutCubic(value: number) {
  const t = Math.max(0, Math.min(1, value));
  return 1 - (1 - t) ** 3;
}

function GeodesicOrb({ status, startup = false }: GeodesicOrbProps) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const runtimeRef = useRef<OrbRuntime | null>(null);
  const statusRef = useRef(status);
  statusRef.current = status;

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;

    let world: ReturnType<typeof createGeodesicScene>;
    try {
      world = createGeodesicScene(canvas);
    } catch (error) {
      console.error("Filemind could not initialize the orb renderer.", error);
      return;
    }

    let frameId = 0;
    let lastFrame = 0;
    let currentStatus = statusRef.current;
    let transitionFrom: OrbStatus = statusRef.current;
    let transitionStartedAt = performance.now();
    let reducedMotion = window.matchMedia(REDUCED_MOTION_QUERY).matches;
    const startedAt = performance.now();
    const resizeObserver = new ResizeObserver((entries) => {
      const rect = entries[0]?.contentRect;
      if (rect) {
        world.resize(rect.width, rect.height);
        if (reducedMotion) draw(performance.now());
      }
    });

    const draw = (now: number) => {
      if (statusRef.current !== currentStatus) {
        transitionFrom = currentStatus;
        currentStatus = statusRef.current;
        transitionStartedAt = now;
      }

      const stateBlend = reducedMotion
        ? 1
        : easeOutCubic((now - transitionStartedAt) / CONNECT_TRANSITION_DURATION);
      const fromConnected = transitionFrom === "connected";
      const targetConnected = currentStatus === "connected";
      const lightProgress = startup && !reducedMotion
        ? easeOutCubic((now - startedAt - 320) / 1_180)
        : 1;

      world.innerLight.intensity = 0.18 + lightProgress * 2.65;
      world.coreMaterial.emissiveIntensity = 0.12 + lightProgress * 1.18;
      if (world.glowMaterial) world.glowMaterial.opacity = lightProgress * 0.5;

      for (const fragment of world.fragments) {
        const fromPosition = fromConnected ? fragment.connectedPosition : fragment.disconnectedPosition;
        const toPosition = targetConnected ? fragment.connectedPosition : fragment.disconnectedPosition;
        const statePosition = fromPosition.clone().lerp(toPosition, stateBlend);
        const stateRotation = (fromConnected ? fragment.connectedRotation : fragment.disconnectedRotation)
          .clone()
          .slerp(targetConnected ? fragment.connectedRotation : fragment.disconnectedRotation, stateBlend);
        const individualIntro = startup && !reducedMotion
          ? easeOutCubic((now - startedAt - 130 - fragment.delay) / (INTRO_DURATION - 100))
          : 1;

        fragment.group.position.copy(fragment.entryPosition).lerp(statePosition, individualIntro);
        fragment.group.quaternion.copy(fragment.entryRotation).slerp(stateRotation, individualIntro);
        fragment.group.scale.setScalar(Math.max(0.001, individualIntro));
      }

      if (!reducedMotion) {
        const elapsed = now - startedAt;
        world.orb.rotation.y = Math.sin(elapsed * 0.00017) * 0.055;
        world.orb.rotation.x = Math.sin(elapsed * 0.00013) * 0.022;
        world.orb.position.y = Math.sin(elapsed * 0.0004) * 0.025;
      } else {
        world.orb.rotation.set(0, 0, 0);
        world.orb.position.set(0, 0, 0);
      }

      world.renderer.render(world.scene, world.camera);
    };

    const scheduleFrame = (now: number) => {
      if (document.visibilityState === "hidden") return;
      if (!reducedMotion && now - lastFrame >= 1000 / 40) {
        lastFrame = now;
        draw(now);
      }
      frameId = window.requestAnimationFrame(scheduleFrame);
    };

    const motionPreference = window.matchMedia(REDUCED_MOTION_QUERY);
    const handleMotionChange = (event: MediaQueryListEvent) => {
      reducedMotion = event.matches;
      runtime.reducedMotion = event.matches;
      if (frameId) window.cancelAnimationFrame(frameId);
      if (reducedMotion) {
        draw(performance.now());
      } else {
        frameId = window.requestAnimationFrame(scheduleFrame);
      }
    };

    const handleVisibility = () => {
      if (document.visibilityState === "hidden") {
        if (frameId) window.cancelAnimationFrame(frameId);
        frameId = 0;
      } else if (reducedMotion) {
        draw(performance.now());
      } else {
        frameId = window.requestAnimationFrame(scheduleFrame);
      }
    };

    resizeObserver.observe(canvas);
    world.resize(canvas.clientWidth, canvas.clientHeight);
    motionPreference.addEventListener("change", handleMotionChange);
    document.addEventListener("visibilitychange", handleVisibility);

    const runtime: OrbRuntime = {
      reducedMotion,
      render: draw,
      cleanup: () => {
        if (frameId) window.cancelAnimationFrame(frameId);
        resizeObserver.disconnect();
        motionPreference.removeEventListener("change", handleMotionChange);
        document.removeEventListener("visibilitychange", handleVisibility);
        world.dispose();
      },
    };
    runtimeRef.current = runtime;

    if (reducedMotion) {
      draw(performance.now());
    } else {
      frameId = window.requestAnimationFrame(scheduleFrame);
    }

    return () => {
      runtimeRef.current = null;
      runtime.cleanup();
    };
  // Scene resources are created once; prop changes are applied by the effect below.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    const runtime = runtimeRef.current;
    if (!runtime) return;

    if (runtime.reducedMotion) runtime.render(performance.now());
  }, [status]);

  return <canvas ref={canvasRef} className="geodesic-orb" aria-label={`Filemind orb, ${status}`} />;
}

export default GeodesicOrb;
