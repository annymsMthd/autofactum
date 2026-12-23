import react from '@vitejs/plugin-react';
import {defineConfig} from 'vitest/config';

export default defineConfig({
  plugins: [react()],
  build: {outDir: 'dist', emptyOutDir: true, sourcemap: false},
  server: {
    proxy: {
      '/v1': 'http://127.0.0.1:8081',
      '/health': 'http://127.0.0.1:8081',
      '/ready': 'http://127.0.0.1:8081'
    }
  },
  test: {environment: 'jsdom', setupFiles: './src/test/setup.ts'}
});
