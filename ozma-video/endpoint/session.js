import init, { OzmaClient, jsCodeToHid } from './session/ozma_web.js';

export { OzmaClient, jsCodeToHid };
export { adaptCamera, captureAdmission } from './adaptation.js';
export { captureLedger } from './ledger.js';
export { continuousCapture } from './continuous.js';

let loading;

/** Share one wasm-bindgen initialization across concurrent sessions. */
export function initOzmaSession(options) {
  return loading ??= init(options).catch(error => {
    loading = undefined;
    throw error;
  });
}

/** Connect for playback. Call start_capture(video, audio) from a user gesture. */
export async function connectOzmaSession({ canvas, offer, certificateDerBase64, onStatus }) {
  if (onStatus !== undefined && typeof onStatus !== 'function') {
    throw new TypeError('onStatus must be a function');
  }
  const json = typeof offer === 'string' ? offer : JSON.stringify(offer);
  if (typeof json !== 'string' || typeof certificateDerBase64 !== 'string') {
    throw new TypeError('Expected a session offer and base64 DER certificate');
  }
  await initOzmaSession();
  const client = await OzmaClient.connect(canvas, json, certificateDerBase64);
  if (onStatus) client.set_listener(onStatus);
  return client;
}
