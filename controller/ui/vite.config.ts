import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
import { resolve } from 'path'
import { readFileSync } from 'node:fs'
import { createHash } from 'node:crypto'

// Optional local build only. The public checkout does not redistribute Ocelot.
const ocelot = process.env.OZMA_OCELOT_WASM_DIR

export default defineConfig({
  base: '/ui/',
  define: { __OZMA_GRAPH_PREVIEW__: JSON.stringify(!!ocelot) },
  plugins: [
    ocelot && {
      name: 'ozma-ocelot-preview',
      apply: 'build',
      buildStart() {
        const files = {
          'substrate_wasm.js': '39b101a213d79eef810c644e08614f641f63fdc45c23b936f5c22b8baa5b9e2c',
          'substrate_wasm_bg.wasm': '8f092aad90ef02e9e571ff58b628fb1525bba9f012d5e18465f7430890c4650f',
        }
        for (const [name, digest] of Object.entries(files)) {
          const source = readFileSync(resolve(ocelot, name))
          if (createHash('sha256').update(source).digest('hex') !== digest) throw Error(`Unexpected Ocelot artifact: ${name}`)
          this.emitFile({ type: 'asset', fileName: `vendor/ocelot/${name}`, source })
        }
      },
    },
    react(),
    tailwindcss(),
  ],
  resolve: {
    dedupe: ['onnxruntime-web'],
    alias: {
      '@ozma/sdk/inference-web': resolve(__dirname, '../../sdk/typescript/src/inference-web.ts'),
      '@': resolve(__dirname, 'src'),
    },
  },
  server: {
    port: 5173,
    proxy: {
      '/api': {
        target: 'http://localhost:7380',
        changeOrigin: true,
      },
      '/graphql': {
        target: 'http://localhost:7380',
        changeOrigin: true,
      },
      '/ws': {
        target: 'http://localhost:7380',
        ws: true,
        changeOrigin: true,
      },
    },
  },
  build: {
    outDir: '../static/ui',
    emptyOutDir: true,
  },
})
