import { sveltekit } from '@sveltejs/kit/vite';
import { svelteTesting } from '@testing-library/svelte/vite';
import { defineConfig } from 'vitest/config';

const target = process.env.VP_API_TARGET ?? 'http://localhost:8080';

export default defineConfig({
  plugins: [sveltekit(), svelteTesting()],
  server: { proxy: { '/api': { target, changeOrigin: true, ws: true } } },
  test: {
    environment: 'jsdom',
    include: ['src/**/*.test.ts'],
    setupFiles: ['src/test-setup.ts']
  }
});
