import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { vitePreprocess } from '@sveltejs/vite-plugin-svelte';
import { svelteTesting } from '@testing-library/svelte/vite';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vitest/config';
import { resolveCommit } from './build-info.ts';

const { commit, dirty } = resolveCommit(process.env);
const target = process.env.VP_API_TARGET ?? 'http://localhost:8080';

export default defineConfig({
  define: {
    __VP_COMMIT__: JSON.stringify(commit),
    __VP_COMMIT_DIRTY__: JSON.stringify(dirty)
  },
  plugins: [
    sveltekit({
      preprocess: vitePreprocess(),
      adapter: adapter({ pages: 'dist', assets: 'dist', fallback: 'index.html' })
    }),
    svelteTesting()
  ],
  // Vite does not probe extensions/index files through package.json "imports" (used by tsc).
  resolve: { alias: { '#lib': fileURLToPath(new URL('./src/lib', import.meta.url)) } },
  server: { proxy: { '/api': { target, changeOrigin: true, ws: true } } },
  test: {
    environment: 'jsdom',
    include: ['src/**/*.test.ts', 'build-info.test.ts'],
    setupFiles: ['src/test-setup.ts']
  }
});
