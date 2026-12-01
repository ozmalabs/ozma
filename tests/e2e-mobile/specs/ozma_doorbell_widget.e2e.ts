import { test } from "e2e";

test("Devices tab Two-Way Video Doorbell Widget UI completes Ring, Answer, Push-to-Talk, Unlock, and Hang Up flow", async ({
  agent,
}) => {
  await agent.act("Navigate to the Devices tab");
  await agent.assert(
    "The Two-Way Video Doorbell Widget card is visible with Idle status and Ring button",
  );

  await agent.act("Tap the Ring button on the Two-Way Video Doorbell Widget");
  await agent.assert(
    "The Doorbell Widget status updates to Ringing and the Answer button is enabled",
  );

  await agent.act("Tap the Answer button on the Two-Way Video Doorbell Widget");
  await agent.assert(
    "The Doorbell Widget status updates to Two-Way Active and shows Video Up/Down and Audio Up/Down counters",
  );

  await agent.act("Tap the Push-to-Talk button on the Two-Way Video Doorbell Widget");
  await agent.assert(
    "The Doorbell Widget talkback badge updates to Talkback: Active",
  );

  await agent.act("Tap the Unlock Door button on the Two-Way Video Doorbell Widget");
  await agent.assert(
    "The Doorbell Widget status badge shows Unlocked",
  );

  await agent.act("Tap the Hang Up button on the Two-Way Video Doorbell Widget");
  await agent.assert(
    "The Doorbell Widget returns to Idle status and Locked state",
  );
});
