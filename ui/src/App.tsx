import { useCallback, useEffect, useMemo, useRef } from 'react';
import { Radio, WifiOff } from 'lucide-react';

import { DslSearchBar } from './components/DslSearchBar';
import { PluginHost, type PluginHostHandle } from './components/PluginHost';
import { RcaInspectorPanel } from './components/RcaInspectorPanel';
import type { GraphSnapshot, NodeSnapshot } from './plugins/contract';
import { PLUGIN_REGISTRY } from './plugins/registry';
import { DeltaStreamClient, type StreamConnectionStatus } from './services/stream';
import { useConsoleStore } from './store/useConsoleStore';

const EMPTY_SNAPSHOT: GraphSnapshot = {
  nodes: [],
  edges: [],
  supernodes: [],
  rca: { root_causes: [], symptoms: [] },
};

function statusPillStyles(status: StreamConnectionStatus): string {
  switch (status) {
    case 'connected':
      return 'border-emerald-800/70 bg-emerald-950/60 text-emerald-300';
    case 'connecting':
    case 'reconnecting':
      return 'border-amber-800/70 bg-amber-950/60 text-amber-300';
    case 'disconnected':
      return 'border-zinc-700 bg-zinc-900 text-zinc-400';
  }
}

export function App() {
  const pluginHostRef = useRef<PluginHostHandle | null>(null);
  const nodeIndexRef = useRef<Map<string, NodeSnapshot>>(new Map());

  const streamClient = useMemo(() => new DeltaStreamClient(), []);

  const activePluginId = useConsoleStore((s) => s.activePluginId);
  const connectionStatus = useConsoleStore((s) => s.connectionStatus);
  const retryDelayMs = useConsoleStore((s) => s.retryDelayMs);
  const setActivePluginId = useConsoleStore((s) => s.setActivePluginId);
  const setConnectionStatus = useConsoleStore((s) => s.setConnectionStatus);
  const setRcaReport = useConsoleStore((s) => s.setRcaReport);
  const setSelectedNode = useConsoleStore((s) => s.setSelectedNode);

  useEffect(() => {
    const unsubStatus = streamClient.subscribeStatus((status, delayMs) => {
      setConnectionStatus(status, delayMs);
    });
    const unsubRca = streamClient.subscribeRca((report) => {
      setRcaReport(report);
    });
    const unsubSnapshot = streamClient.subscribeSnapshot((snapshot) => {
      const nextMap = new Map<string, NodeSnapshot>();
      for (const node of snapshot.nodes) {
        nextMap.set(node.node_id, node);
      }
      nodeIndexRef.current = nextMap;
      const currentSelected = useConsoleStore.getState().selectedNodeId;
      if (currentSelected !== null) {
        setSelectedNode(currentSelected, nextMap.get(currentSelected) ?? null);
      }
    });
    // Keep node inspector lookup map fresh imperatively without re-rendering unless selected node changed.
    const unsubDelta = streamClient.subscribeDelta((delta) => {
      if (delta.kind === 'state_delta') {
        const existing = nodeIndexRef.current.get(delta.node_id);
        const updated: NodeSnapshot = {
          node_id: delta.node_id,
          state: delta.current_state,
          position: delta.position ?? existing?.position ?? null,
          labels: existing?.labels ?? {},
          last_summary_stats:
            Object.keys(delta.summary_stats).length > 0
              ? delta.summary_stats
              : (existing?.last_summary_stats ?? {}),
          in_cycle: existing?.in_cycle ?? false,
          impact_count: existing?.impact_count ?? 0,
        };
        nodeIndexRef.current.set(delta.node_id, updated);
        if (useConsoleStore.getState().selectedNodeId === delta.node_id) {
          setSelectedNode(delta.node_id, updated);
        }
      }
    });

    streamClient.start();

    return () => {
      unsubStatus();
      unsubRca();
      unsubSnapshot();
      unsubDelta();
      streamClient.stop();
    };
  }, [streamClient, setConnectionStatus, setRcaReport, setSelectedNode]);

  const handleNodeSelect = useCallback(
    (nodeId: string) => {
      const node = nodeIndexRef.current.get(nodeId) ?? null;
      setSelectedNode(nodeId, node);
    },
    [setSelectedNode],
  );

  const handleHighlightNodes = useCallback((nodeIds: string[]) => {
    pluginHostRef.current?.highlightNodes(nodeIds);
  }, []);

  return (
    <div className="flex h-screen w-screen flex-col overflow-hidden bg-zinc-950 text-zinc-100">
      <header className="medusa-surface z-20 flex flex-col gap-3 border-b border-zinc-800/90 px-4 py-3">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-3">
            <h1 className="text-sm font-semibold tracking-tight text-zinc-100">
              Medusa Edge Topology
            </h1>
            <span
              id="sse-status-indicator"
              className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 font-mono text-[11px] ${statusPillStyles(
                connectionStatus,
              )}`}
            >
              {connectionStatus === 'disconnected' ? (
                <WifiOff className="h-3 w-3" aria-hidden="true" />
              ) : (
                <Radio className="h-3 w-3" aria-hidden="true" />
              )}
              <span>
                {connectionStatus}
                {connectionStatus === 'reconnecting' && retryDelayMs !== null
                  ? ` (${retryDelayMs}ms)`
                  : ''}
              </span>
            </span>
          </div>

          <div className="flex items-center gap-2">
            <label
              htmlFor="plugin-selector"
              className="text-[11px] font-medium uppercase tracking-wider text-zinc-400"
            >
              Canvas Plugin
            </label>
            <select
              id="plugin-selector"
              value={activePluginId}
              onChange={(e) => {
                setActivePluginId(e.target.value);
              }}
              className="rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1 text-xs text-zinc-200 focus:border-sky-500/60 focus:outline-none"
            >
              {PLUGIN_REGISTRY.map((plugin) => (
                <option key={plugin.id} value={plugin.id}>
                  {plugin.name}
                </option>
              ))}
            </select>
          </div>
        </div>

        <DslSearchBar onHighlightNodes={handleHighlightNodes} />
      </header>

      <main className="relative flex min-h-0 flex-1 overflow-hidden">
        <div className="relative min-w-0 flex-1">
          <PluginHost
            ref={pluginHostRef}
            pluginId={activePluginId}
            initialSnapshot={EMPTY_SNAPSHOT}
            streamClient={streamClient}
            onNodeSelect={handleNodeSelect}
          />
        </div>

        <RcaInspectorPanel
          onSelectNode={handleNodeSelect}
          onHighlightNodes={handleHighlightNodes}
        />
      </main>
    </div>
  );
}
