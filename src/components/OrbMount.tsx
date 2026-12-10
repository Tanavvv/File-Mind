import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { FilemindOrb, type FilemindOrbHandle } from "../orb";
import { FILEMIND_ORB_PARAMS } from "../orb/params";

export type OrbLayout = "idle" | "active";

type OrbMountProps = {
  layout: OrbLayout;
  homeRevealed: boolean;
  vaultConnected?: boolean;
  onStartupComplete: () => void;
};

type StartupPhase = "preparing" | "assembling" | "failed";
type Rect = Pick<DOMRect, "left" | "top" | "width" | "height">;

const ORB_DISPLAY_SIZE = 0.7;
const HOME_TRAVEL_DURATION = 880;
const HOME_TRAVEL_EASING = "cubic-bezier(.22, 1, .36, 1)";

function OrbMount({ layout, homeRevealed, vaultConnected, onStartupComplete }: OrbMountProps) {
  const mount = useRef<HTMLDivElement>(null);
  const orbRef = useRef<FilemindOrbHandle>(null);
  const startupStarted = useRef(false);
  const startupFinished = useRef(false);
  const startupRect = useRef<Rect | null>(null);
  const homeAnimation = useRef<Animation | null>(null);
  const fallbackTimer = useRef<number | null>(null);
  const [startupPhase, setStartupPhase] = useState<StartupPhase>("preparing");

  const finishStartup = (animateHomeTravel = true) => {
    if (startupFinished.current) return;
    startupFinished.current = true;
    if (fallbackTimer.current !== null) window.clearTimeout(fallbackTimer.current);
    if (animateHomeTravel && !window.matchMedia("(prefers-reduced-motion: reduce)").matches && mount.current) {
      const rect = mount.current.getBoundingClientRect();
      startupRect.current = { left: rect.left, top: rect.top, width: rect.width, height: rect.height };
    }
    onStartupComplete();
  };

  const handleStartupError = (error: unknown) => {
    console.error("Filemind orb startup failed; revealing Home without the orb.", error);
    setStartupPhase("failed");
    finishStartup(false);
  };

  const handleOrbReady = () => {
    if (startupStarted.current || startupFinished.current) return;
    startupStarted.current = true;

    try {
      if (!orbRef.current) throw new Error("Filemind orb handle was unavailable after its first frame.");
      orbRef.current.replayStartup(
        vaultConnected === undefined ? "unknown" : vaultConnected ? "connected" : "disconnected",
      );
      setStartupPhase("assembling");

      if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) finishStartup(false);
    } catch (error) {
      handleStartupError(error);
    }
  };

  useEffect(() => {
    if (startupFinished.current) return;
    fallbackTimer.current = window.setTimeout(() => {
      if (!startupFinished.current) {
        handleStartupError(new Error("Filemind orb startup did not complete within 10 seconds."));
      }
    }, 10_000);

    return () => {
      if (fallbackTimer.current !== null) window.clearTimeout(fallbackTimer.current);
    };
  }, []);

  useLayoutEffect(() => {
    if (!homeRevealed || !startupRect.current || !mount.current) return;
    const element = mount.current;
    const from = startupRect.current;
    startupRect.current = null;

    const animateFromRect = (rect: Rect, duration = HOME_TRAVEL_DURATION) => {
      const target = element.getBoundingClientRect();
      const dx = rect.left + rect.width / 2 - (target.left + target.width / 2);
      const dy = rect.top + rect.height / 2 - (target.top + target.height / 2);
      const sx = rect.width / target.width;
      const sy = rect.height / target.height;
      homeAnimation.current = element.animate(
        [
          { transform: `translate3d(${dx}px, ${dy}px, 0) scale(${sx}, ${sy})` },
          { transform: "translate3d(0, 0, 0) scale(1, 1)" },
        ],
        { duration, easing: HOME_TRAVEL_EASING },
      );
      homeAnimation.current.onfinish = () => {
        homeAnimation.current = null;
        element.style.removeProperty("transform");
      };
    };

    animateFromRect(from);

    const retargetAfterResize = () => {
      if (!homeAnimation.current || homeAnimation.current.playState !== "running") return;
      const current = element.getBoundingClientRect();
      homeAnimation.current.cancel();
      homeAnimation.current = null;
      animateFromRect(current, 520);
    };
    const stage = element.parentElement;
    const resizeObserver = stage ? new ResizeObserver(retargetAfterResize) : null;
    if (stage) resizeObserver?.observe(stage);
    window.addEventListener("resize", retargetAfterResize);

    return () => {
      resizeObserver?.disconnect();
      window.removeEventListener("resize", retargetAfterResize);
      homeAnimation.current?.cancel();
      homeAnimation.current = null;
    };
  }, [homeRevealed]);

  return (
    <div
      ref={mount}
      className={`orb-mount orb-mount--${homeRevealed ? layout : "startup"} orb-mount--${startupPhase}`}
      data-orb-mount
      aria-hidden="true"
    >
      <FilemindOrb
        ref={orbRef}
        state={vaultConnected === undefined ? "unknown" : vaultConnected ? "connected" : "disconnected"}
        size={ORB_DISPLAY_SIZE}
        params={FILEMIND_ORB_PARAMS}
        onReady={handleOrbReady}
        onStartupComplete={finishStartup}
        onError={handleStartupError}
      />
    </div>
  );
}

export default OrbMount;
