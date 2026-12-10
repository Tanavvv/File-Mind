export function tryAcquireEjectConfirmation(
  phase: "idle" | "preparing" | "prepared" | "ejecting",
  inFlight: { current: boolean },
): boolean {
  if (phase !== "prepared" || inFlight.current) return false;
  inFlight.current = true;
  return true;
}
