import { test } from "e2e";

const SAMPLE_ENROLL_URI =
  "ozma-enroll://v1/tok_test_e2e_0123456789abcdef/deadbeef01234567/10.0.2.2:7380";

test("un-enrolled Fleet screen navigates to Enroll QR and classifies URI", async ({
  agent,
}) => {
  await agent.assert("The Fleet screen shows the Enroll this device onboarding card");
  await agent.act("Tap the Enroll QR button on the onboarding card");
  await agent.assert("The Enroll QR screen is visible with a URI input field");
  await agent.act(`Enter "${SAMPLE_ENROLL_URI}" into the enrollment URI field`);
  await agent.assert(
    "The UI recognizes the URI as a Phone Enrollment payload for 10.0.2.2:7380",
  );
});

test("KVM Console toolbar switches pointer modes, codecs, and opens Clipboard dialog", async ({
  agent,
}) => {
  await agent.act("Navigate to the KVM tab");
  await agent.assert("The KVM Console toolbar is visible");
  await agent.act("Switch pointer mode to Trackpad");
  await agent.act("Toggle the video codec chip to H265");
  await agent.assert("The telemetry strip shows H265");
  await agent.act("Open the Clipboard dialog");
  await agent.assert(
    "The Clipboard dialog shows Fetch from Host and Send to Host buttons",
  );
  await agent.act("Close the Clipboard dialog");
});

test("Devices and Settings screens show Phone-as-Node and Device Auth controls", async ({
  agent,
}) => {
  await agent.act("Navigate to the Devices tab");
  await agent.assert("The Phone as Ozma Node card is visible");
  await agent.act("Navigate to the Settings tab");
  await agent.assert(
    "The Settings screen shows Require Device Auth for Tunnel and WireGuard tunnel controls",
  );
});
