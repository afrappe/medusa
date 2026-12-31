import type { VisualizationPluginModule } from './contract';

export interface RegisteredPluginMeta {
  readonly id: string;
  readonly name: string;
  readonly description: string;
  readonly load: () => Promise<VisualizationPluginModule>;
}

/**
 * Dynamic ES module registry for decoupled visualization plugins.
 * Each plugin is loaded lazily via native `import()` outside React's component tree.
 */
export const PLUGIN_REGISTRY: readonly RegisteredPluginMeta[] = [
  {
    id: 'geo-map-2d',
    name: 'Geo Map 2D (Deck.gl + MapLibre)',
    description: 'Imperative WebGL geospatial topology map with live RCA halos and directed edges.',
    load: () => import('../../plugins/geo-map-2d/src/index.ts'),
  },
];

export function findPluginMeta(pluginId: string): RegisteredPluginMeta | undefined {
  return PLUGIN_REGISTRY.find((entry) => entry.id === pluginId);
}
