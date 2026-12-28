import type { IncomingMessage } from 'node:http'
import { TLSSocket } from 'node:tls'
import { fileURLToPath, URL } from 'node:url'
import vue from '@vitejs/plugin-vue'
import { defineConfig } from 'vitest/config'

// `pnpm dev` talks to a running ref-web (`ref-web --no-open --port 7480`); open
// http://127.0.0.1:5173/#key=K once (K: the key ref-web prints), the page keeps it for this origin.
// Use 127.0.0.1 throughout, not localhost. Only the WS channel is sealed through the proxy.
const REF_WEB = process.env.REF_WEB_URL ?? 'http://127.0.0.1:7480' // another port: set REF_WEB_URL
const imageBind = /^\/api\/image\/v1\/[a-f0-9]{64}\/bind$/

// Check the original dev request, not the outgoing Host replaced by changeOrigin.
// Never make an unrelated origin (even REF_WEB itself) look same-origin to the bridge.
function bridgeOrigin(req: IncomingMessage): string {
  const { host, origin } = req.headers
  const scheme = req.socket instanceof TLSSocket ? 'https' : 'http'
  if (!host || origin !== `${scheme}://${host}`) return 'null'
  return new URL(REF_WEB).origin
}

export default defineConfig({
  publicDir: '../assets/app/web', // favicons
  plugins: [vue()],
  resolve: {
    alias: { '@': fileURLToPath(new URL('./src', import.meta.url)) },
  },
  server: {
    proxy: {
      // `secure: false`: a ref-web with TLS has a self-signed certificate.
      '/api': {
        target: REF_WEB,
        changeOrigin: true,
        secure: false,
        configure: (proxy) => {
          proxy.on('proxyReq', (request, req) => {
            if (req.method === 'POST' && imageBind.test(req.url ?? '')) {
              request.setHeader('origin', bridgeOrigin(req))
            }
          })
        },
      },
      '/ws': {
        target: REF_WEB,
        ws: true,
        changeOrigin: true,
        secure: false,
        // ref-web checks Origin against its own address.
        configure: (proxy) => {
          proxy.on('proxyReqWs', (request, req) => request.setHeader('origin', bridgeOrigin(req)))
        },
      },
    },
  },
  test: {
    environment: 'happy-dom',
    include: ['src/**/*.test.ts', 'scripts/**/*.test.ts'],
  },
})
