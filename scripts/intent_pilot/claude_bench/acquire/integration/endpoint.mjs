// Local loopback model-reply endpoint. Deterministically generates replies from
// workload_ext.mjs; no external network, credentials or inference.

import { createServer } from "node:http";

import {
  responseText,
  userLine,
  validateSession,
} from "./workload_ext.mjs";

export async function startLoopbackEndpoint({ turns, lines, maxBodyBytes = 65536 }) {
  const hits = { count: 0, turns_seen: new Set(), sessions_seen: new Set() };
  const server = createServer((req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    if (req.method !== "POST" || url.pathname !== "/reply") {
      res.writeHead(404, { "content-type": "text/plain" });
      res.end("not found\n");
      return;
    }
    let bytes = 0;
    const chunks = [];
    req.on("data", (chunk) => {
      bytes += chunk.length;
      if (bytes > maxBodyBytes) {
        req.destroy(new Error("request body too large"));
        return;
      }
      chunks.push(chunk);
    });
    req.on("end", () => {
      let payload;
      try {
        payload = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      } catch {
        res.writeHead(400, { "content-type": "text/plain" });
        res.end("invalid json\n");
        return;
      }
      const { session, turn, user } = payload ?? {};
      try {
        validateSession(session);
      } catch {
        res.writeHead(400, { "content-type": "text/plain" });
        res.end("invalid session\n");
        return;
      }
      if (
        !Number.isSafeInteger(turn) ||
        turn < 0 ||
        turn >= turns ||
        user !== userLine(session, turn)
      ) {
        res.writeHead(400, { "content-type": "text/plain" });
        res.end("invalid turn or user marker\n");
        return;
      }
      const assistant = responseText(session, turn, lines);
      hits.count += 1;
      hits.turns_seen.add(turn);
      hits.sessions_seen.add(session);
      const body = JSON.stringify({ session, turn, user, assistant });
      res.writeHead(200, {
        "content-type": "application/json",
        "content-length": Buffer.byteLength(body),
      });
      res.end(body);
    });
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => resolve());
  });
  const address = server.address();
  if (!address || typeof address === "string") {
    server.close();
    throw new Error("failed to bind loopback endpoint");
  }
  let closed = false;
  return {
    url: `http://127.0.0.1:${address.port}/reply`,
    port: address.port,
    hits,
    async close() {
      if (closed) return;
      closed = true;
      server.closeAllConnections?.();
      await new Promise((resolve) => {
        server.close(() => resolve());
        setTimeout(resolve, 1000).unref?.();
      });
    },
  };
}
