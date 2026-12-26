import type { E2EConfig } from "e2e";
import { mobile } from "@e2e-dev/mobile";

const apkPath =
  process.env.OZMA_ANDROID_APK ??
  "../../android/app/build/outputs/apk/foss/debug/app-foss-debug.apk";

export default {
  targets: [
    {
      name: "android",
      engine: mobile({
        platform: "android",
      }),
      app: {
        bundleId: "labs.ozma.android.foss",
        appPath: apkPath,
      },
    },
  ],
  workers: 1,
} satisfies E2EConfig;
