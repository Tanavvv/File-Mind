import assert from "node:assert/strict";
import test from "node:test";
import { tryAcquireEjectConfirmation } from "./ejectConfirmationGate.ts";

test("duplicate confirmation clicks cannot start a second sequence", async () => {
  const inFlight = { current: false };
  let phase = "prepared";
  let releaseFirst;
  const firstSequence = new Promise((resolve) => {
    releaseFirst = resolve;
  });
  let requestCount = 0;
  const clickEject = async () => {
    if (!tryAcquireEjectConfirmation(phase, inFlight)) return;
    phase = "ejecting";
    try {
      requestCount += 1;
      await firstSequence;
    } finally {
      phase = "prepared";
      inFlight.current = false;
    }
  };

  const firstClick = clickEject();
  await clickEject();
  assert.equal(requestCount, 1);
  assert.equal(phase, "ejecting");
  assert.equal(inFlight.current, true);

  releaseFirst();
  await firstClick;
  assert.equal(inFlight.current, false);
});
