import { resolve } from 'node:path';
import { defineConfig } from 'vite';

/**
 * Standalone ES library build verifying that `geo-map-2d` compiles independently
 * of the React console shell as a self-contained ES module (`build.lib`).
 */
export default defineConfig({
  root: resolve(__dirname, '../..'),
  build: {
    outDir: resolve(__dirname, 'dist'),
    emptyOutDir: true,
    lib: {
      entry: resolve(__dirname, 'src/index.ts'),
      name: 'MedusaGeoMap2dPlugin',
      fileName: () => 'geo-map-2d.es.js',
      formats: ['es'],
    },
    rollupOptions: {
      external: ['maplibre-gl', '@deck.gl/core', '@deck.gl/layers', '@deck.gl/mapbox'],
    },
  },
});
