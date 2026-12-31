import { createRef } from 'react';
import { render, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { PluginHost, type PluginHostHandle } from './PluginHost';
import type {
  GraphDeltaEvent,
  GraphSnapshot,
  VisualizationPlugin,
  VisualizationPluginModule,
} from '../plugins/contract';
import { DeltaStreamClient } from '../services/stream';

interface MockPluginRecord {
  plugin: VisualizationPlugin;
  mountSpy: ReturnType<typeof vi.fn>;
  deltaSpy: ReturnType<typeof vi.fn>;
  highlightSpy: ReturnType<typeof vi.fn>;
  unmountSpy: ReturnType<typeof vi.fn>;
}

function createMockPlugin(id: string): MockPluginRecord {
  const mountSpy = vi.fn();
  const deltaSpy = vi.fn();
  const highlightSpy = vi.fn();
  const unmountSpy = vi.fn();

  const plugin: VisualizationPlugin = {
    id,
    name: `Mock ${id}`,
    mount: mountSpy,
    onGraphDelta: deltaSpy,
    onHighlightNodes: highlightSpy,
    unmount: unmountSpy,
  };

  return { plugin, mountSpy, deltaSpy, highlightSpy, unmountSpy };
}

const EMPTY_SNAPSHOT: GraphSnapshot = {
  nodes: [],
  edges: [],
  supernodes: [],
  rca: { root_causes: [], symptoms: [] },
};

describe('PluginHost imperative lifecycle & zero re-render guarantee', () => {
  it('delivers deltas imperatively without re-rendering host and calls unmount() exactly once on switch and unmount', async () => {
    const pluginA = createMockPlugin('plugin-a');
    const pluginB = createMockPlugin('plugin-b');

    const loader = vi.fn((pluginId: string): Promise<VisualizationPluginModule> => {
      if (pluginId === 'plugin-a') {
        return Promise.resolve({ createPlugin: () => pluginA.plugin });
      }
      return Promise.resolve({ createPlugin: () => pluginB.plugin });
    });

    const streamClient = new DeltaStreamClient({ baseUrl: 'http://127.0.0.1:8080' });
    const onNodeSelect = vi.fn();
    let hostRenderCount = 0;
    const hostRef = createRef<PluginHostHandle>();

    const { rerender, unmount } = render(
      <PluginHost
        ref={hostRef}
        pluginId="plugin-a"
        initialSnapshot={EMPTY_SNAPSHOT}
        streamClient={streamClient}
        onNodeSelect={onNodeSelect}
        pluginLoader={loader}
        onRender={() => {
          hostRenderCount += 1;
        }}
      />,
    );

    await waitFor(() => {
      expect(pluginA.mountSpy).toHaveBeenCalledTimes(1);
    });
    expect(hostRenderCount).toBe(1);

    // Push 25 live network deltas imperatively: pluginA receives all 25, React host renders 0 extra times!
    for (let i = 0; i < 25; i += 1) {
      const delta: GraphDeltaEvent = {
        kind: 'state_delta',
        node_id: `node-${i}`,
        previous_state: 'OK',
        current_state: 'DOWN',
        component_id: 'icmp:reachability',
        reason: 'timeout',
        summary_stats: { loss_pct: 100 },
        position: null,
      };
      streamClient.emitDelta(delta);
    }

    expect(pluginA.deltaSpy).toHaveBeenCalledTimes(25);
    expect(hostRenderCount).toBe(1);

    // Imperative DSL highlight also bypasses React re-renders.
    hostRef.current?.highlightNodes(['node-1', 'node-2']);
    expect(pluginA.highlightSpy).toHaveBeenCalledWith(['node-1', 'node-2']);
    expect(hostRenderCount).toBe(1);

    // Switching pluginId must unmount pluginA exactly once and mount pluginB.
    rerender(
      <PluginHost
        ref={hostRef}
        pluginId="plugin-b"
        initialSnapshot={EMPTY_SNAPSHOT}
        streamClient={streamClient}
        onNodeSelect={onNodeSelect}
        pluginLoader={loader}
        onRender={() => {
          hostRenderCount += 1;
        }}
      />,
    );

    await waitFor(() => {
      expect(pluginB.mountSpy).toHaveBeenCalledTimes(1);
    });
    expect(pluginA.unmountSpy).toHaveBeenCalledTimes(1);
    expect(pluginB.unmountSpy).toHaveBeenCalledTimes(0);

    // Subsequent deltas must ONLY go to pluginB (pluginA unsubscribed cleanly).
    streamClient.emitDelta({
      kind: 'state_delta',
      node_id: 'gw-01',
      previous_state: 'OK',
      current_state: 'DEGRADED',
      component_id: 'icmp:reachability',
      reason: 'high rtt',
      summary_stats: { rtt_avg_ms: 95 },
      position: null,
    });
    expect(pluginA.deltaSpy).toHaveBeenCalledTimes(25);
    expect(pluginB.deltaSpy).toHaveBeenCalledTimes(1);

    // Unmounting PluginHost must call pluginB.unmount() exactly once (zero WebGL leaks).
    unmount();
    expect(pluginA.unmountSpy).toHaveBeenCalledTimes(1);
    expect(pluginB.unmountSpy).toHaveBeenCalledTimes(1);
  });
});
