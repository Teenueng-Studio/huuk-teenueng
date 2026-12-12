import vue from '@vitejs/plugin-vue'
import tailwindcss from '@tailwindcss/vite'
import { fileURLToPath, URL } from 'node:url'
import { loadEnv } from 'vite'
import { defineConfig } from 'vitest/config'

// https://vite.dev/config/
export default defineConfig(({ command, mode }) => {
  if (command === 'build') {
    const env = loadEnv(mode, process.cwd(), 'VITE_')
    if ((env.VITE_USE_MOCK ?? process.env.VITE_USE_MOCK) === 'true') {
      throw new Error(
        'VITE_USE_MOCK is a development-only demo switch; a production build cannot serve mock data.',
      )
    }
  }

  return {
    plugins: [vue(), tailwindcss()],
    resolve: {
      alias: {
        '@': fileURLToPath(new URL('./src', import.meta.url)),
      },
    },
    clearScreen: false,
    server: {
      port: 5173,
      strictPort: true,
      proxy: {
        '/api': {
          target: process.env.VITE_API_PROXY ?? 'http://127.0.0.1:8787',
          changeOrigin: false,
        },
        '/healthz': {
          target: process.env.VITE_API_PROXY ?? 'http://127.0.0.1:8787',
          changeOrigin: false,
        },
      },
    },
    envPrefix: ['VITE_'],
    build: {
      target: 'es2022',
      sourcemap: false,
      rollupOptions: {
        output: {
          manualChunks(id) {
            if (id.includes('node_modules/zod')) return 'validation'
            if (
              id.includes('node_modules/vue') ||
              id.includes('node_modules/@tanstack/vue-query') ||
              id.includes('node_modules/@tanstack/vue-table')
            ) {
              return 'vendor'
            }
            if (id.includes('node_modules/motion-v')) {
              return 'motion'
            }
          },
        },
      },
    },
    test: {
      environment: 'happy-dom',
    },
  }
})
