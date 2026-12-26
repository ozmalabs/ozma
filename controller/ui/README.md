# Ozma UI

For the controller and its bundled interface follow the [root setup](../../README.md#run-the-controller-locally).
For frontend development, prepare the pinned SDK and run the controller on
loopback first. Use a separate terminal with Node.js 22, npm, Cargo, rustup and
the `wasm32-unknown-unknown` target. Both `predev` and `prebuild` call the
[Media builder](../../ozma-media-intent/build-web.sh) in this source tree.

## Development

From the repository root, in a clean development checkout:

```sh
cd controller/ui
npm ci
npm run fetch:intent-model
npm run dev
```

The model fetch needs network access. Open `/ui/` at the origin printed by Vite
(normally `http://localhost:5173/ui/`). [Vite](vite.config.ts) forwards `/api`,
`/graphql` and `/ws` to `http://localhost:7380`; `/ws` supports WebSockets.
If the page loads without data, check the controller and its port separately.
Ctrl+C stops the development server in this terminal only.

## Build and check

From `controller/ui/`, run `npm run typecheck`, `npm test` and `npm run build`.
The build verifies intent assets and runs TypeScript before Vite clears and
writes `../static/ui/`. Keep local work out of that generated directory.
Open the controller’s own `/ui/` to check the bundled result.

## Project structure

Start at [the route table](src/App.tsx) and [application layout](src/layouts/AppLayout.tsx).
The [package scripts](package.json) define the build and test commands.
