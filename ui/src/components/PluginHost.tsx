import { forwardRef, useEffect, useImperativeHandle, useRef } from 'react';

import type {
  GraphSnapshot,
  VisualizationPlugin,
  VisualizationPluginModule,
} from '../plugins/contract';
import { findPluginMeta } from '../plugins/registry';
import type { DeltaStreamClient } from '../services/stream';

export interface PluginHostHandle {
  highlightNodes: (nodeIds: string[]) => void;
}

export interface PluginHostProps {
  pluginId: string;
  initialSnapshot: GraphSnapshot;
  streamClient: DeltaStreamClient;
  onNodeSelect: (nodeId: string) => void;
  /** Optional loader override for deterministic unit testing without bundling WebGL. */
  pluginLoader?: (pluginId: string) => Promise<VisualizationPluginModule>;
  /** Optional render counter callback for verifying zero Virtual DOM re-renders on deltas. */
  onRender?: () => void;
}

/**
 * Isolated imperative canvas host.
 * Renders ONLY a `<div ref={containerRef} />` and bridges SSE deltas and DSL highlights
 * directly to the mounted `VisualizationPlugin` without re-rendering React.
 */
export const PluginHost = forwardRef<PluginHostHandle, PluginHostProps>(function PluginHost(
  { pluginId, initialSnapshot, streamClient, onNodeSelect, pluginLoader, onRender },
  ref,
) {
  onRender?.();

  const containerRef = useRef<HTMLDivElement | null>(null);
  const pluginRef = useRef<VisualizationPlugin | null>(null);
  const onNodeSelectRef = useRef(onNodeSelect);
  const snapshotRef = useRef(initialSnapshot);

  onNodeSelectRef.current = onNodeSelect;
  snapshotRef.current = initialSnapshot;

  useImperativeHandle(
    ref,
    () => ({
      highlightNodes: (nodeIds: string[]): void => {
        pluginRef.current?.onHighlightNodes(nodeIds);
      },
    }),
    [],
  );

  useEffect(() => {
    const container = containerRef.current;
    if (container === null) {
      return;
    }

    let cancelled = false;
    let mountedPlugin: VisualizationPlugin | null = null;
    let unsubscribeDelta: (() => void) | null = null;

    const loadModule = async (): Promise<VisualizationPluginModule | null> => {
      if (pluginLoader !== undefined) {
        return pluginLoader(pluginId);
      }
      const meta = findPluginMeta(pluginId);
      if (meta === undefined) {
        return null;
      }
      return meta.load();
    };

    void loadModule().then((mod) => {
      if (cancelled || mod === null) {
        return;
      }

      const instance = mod.createPlugin();
      const snapshot = streamClient.getLatestSnapshot() ?? snapshotRef.current;

      instance.mount(container, snapshot, {
        onNodeSelect: (nodeId: string) => {
          onNodeSelectRef.current(nodeId);
        },
      });

      mountedPlugin = instance;
      pluginRef.current = instance;

      // Imperative subscription: network deltas flow directly into WebGL/Canvas,
      // bypassing React state and the Virtual DOM entirely.
      unsubscribeDelta = streamClient.subscribeDelta((delta) => {
        instance.onGraphDelta(delta);
      });
    });

    return () => {
      cancelled = true;
      if (unsubscribeDelta !== null) {
        unsubscribeDelta();
        unsubscribeDelta = null;
      }
      if (mountedPlugin !== null) {
        mountedPlugin.unmount();
        if (pluginRef.current === mountedPlugin) {
          pluginRef.current = null;
        }
        mountedPlugin = null;
      }
    };
  }, [pluginId, streamClient, pluginLoader]);

  return (
    <div
      ref={containerRef}
      id="medusa-plugin-canvas"
      data-testid="plugin-host-container"
      className="relative h-full w-full overflow-hidden bg-zinc-950"
    />
  );
});
