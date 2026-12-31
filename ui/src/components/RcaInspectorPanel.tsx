import { Activity, AlertTriangle, CheckCircle2, Layers, ShieldAlert } from 'lucide-react';

import type { NodeState } from '../plugins/contract';
import { useConsoleStore } from '../store/useConsoleStore';

export interface RcaInspectorPanelProps {
  onSelectNode: (nodeId: string) => void;
  onHighlightNodes: (nodeIds: string[]) => void;
}

function stateBadgeClass(state: NodeState): string {
  switch (state) {
    case 'OK':
      return 'bg-emerald-950/80 text-emerald-300 border-emerald-800/70';
    case 'DEGRADED':
      return 'bg-amber-950/80 text-amber-300 border-amber-800/70';
    case 'DOWN':
      return 'bg-red-950/80 text-red-300 border-red-800/70';
  }
}

export function RcaInspectorPanel({ onSelectNode, onHighlightNodes }: RcaInspectorPanelProps) {
  const rcaReport = useConsoleStore((s) => s.rcaReport);
  const selectedNodeId = useConsoleStore((s) => s.selectedNodeId);
  const selectedNode = useConsoleStore((s) => s.selectedNode);

  return (
    <aside
      aria-label="RCA and Node Inspector"
      className="medusa-surface medusa-scrollbar flex h-full w-80 shrink-0 flex-col gap-5 overflow-y-auto p-4 lg:w-96"
    >
      <section className="flex flex-col gap-2.5">
        <div className="flex items-center justify-between">
          <h2 className="flex items-center gap-2 text-xs font-semibold uppercase tracking-wider text-zinc-400">
            <ShieldAlert className="h-4 w-4 text-red-400" aria-hidden="true" />
            Active Root Causes
          </h2>
          <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[11px] text-zinc-300">
            {rcaReport.root_causes.length}
          </span>
        </div>

        {rcaReport.root_causes.length === 0 ? (
          <div className="flex items-center gap-2 rounded-md border border-zinc-800/80 bg-zinc-900/50 px-3 py-2.5 text-xs text-zinc-400">
            <CheckCircle2 className="h-4 w-4 text-emerald-400" aria-hidden="true" />
            <span>No active root-cause incidents</span>
          </div>
        ) : (
          <ul className="flex flex-col gap-2">
            {rcaReport.root_causes.map((rc) => (
              <li
                key={rc.node_id}
                className="rounded-md border border-red-900/50 bg-red-950/25 p-2.5"
              >
                <div className="flex items-center justify-between gap-2">
                  <button
                    type="button"
                    onClick={() => {
                      onSelectNode(rc.node_id);
                      onHighlightNodes([rc.node_id, ...rc.impacted_nodes]);
                    }}
                    className="font-mono text-xs font-semibold text-red-200 hover:underline"
                  >
                    {rc.node_id}
                  </button>
                  <span className="rounded bg-red-950 px-1.5 py-0.5 font-mono text-[10px] text-red-300">
                    {rc.impacted_nodes.length} impacted
                  </span>
                </div>
                {rc.impacted_nodes.length > 0 && (
                  <div className="mt-2 flex flex-wrap gap-1">
                    {rc.impacted_nodes.map((impactedId) => (
                      <button
                        key={impactedId}
                        type="button"
                        onClick={() => {
                          onSelectNode(impactedId);
                          onHighlightNodes([rc.node_id, impactedId]);
                        }}
                        className="rounded border border-zinc-700/70 bg-zinc-900/80 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300 transition hover:border-zinc-500"
                      >
                        {impactedId}
                      </button>
                    ))}
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
      </section>

      <section className="flex flex-col gap-2">
        <div className="flex items-center justify-between">
          <h2 className="flex items-center gap-2 text-xs font-semibold uppercase tracking-wider text-zinc-400">
            <AlertTriangle className="h-4 w-4 text-amber-400" aria-hidden="true" />
            Suppressed Symptoms
          </h2>
          <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[11px] text-zinc-300">
            {rcaReport.symptoms.length}
          </span>
        </div>

        {rcaReport.symptoms.length === 0 ? (
          <p className="text-xs text-zinc-500">None suppressed.</p>
        ) : (
          <ul className="flex flex-col gap-1.5">
            {rcaReport.symptoms.map((sym) => (
              <li
                key={sym.node_id}
                className="flex items-center justify-between rounded border border-zinc-800/80 bg-zinc-900/50 px-2.5 py-1.5 font-mono text-[11px]"
              >
                <button
                  type="button"
                  onClick={() => {
                    onSelectNode(sym.node_id);
                  }}
                  className="text-zinc-200 hover:underline"
                >
                  {sym.node_id}
                </button>
                <span className="text-zinc-500">← {sym.root_cause_id}</span>
              </li>
            ))}
          </ul>
        )}
      </section>

      <section className="flex flex-col gap-2.5 border-t border-zinc-800/80 pt-4">
        <h2 className="flex items-center gap-2 text-xs font-semibold uppercase tracking-wider text-zinc-400">
          <Activity className="h-4 w-4 text-sky-400" aria-hidden="true" />
          Node Inspector
        </h2>

        {selectedNodeId === null || selectedNode === null ? (
          <p className="text-xs text-zinc-500">
            Click a node on the topology canvas or RCA list to inspect its live state and summary
            statistics.
          </p>
        ) : (
          <div className="flex flex-col gap-3 rounded-md border border-zinc-800 bg-zinc-900/60 p-3">
            <div className="flex items-center justify-between gap-2">
              <span className="truncate font-mono text-sm font-semibold text-zinc-100">
                {selectedNode.node_id}
              </span>
              <span
                className={`rounded border px-2 py-0.5 font-mono text-[11px] font-semibold ${stateBadgeClass(
                  selectedNode.state,
                )}`}
              >
                {selectedNode.state}
              </span>
            </div>

            <div className="grid grid-cols-2 gap-2 font-mono text-[11px] text-zinc-400">
              <div className="rounded bg-zinc-950/70 px-2 py-1.5">
                <div className="text-[10px] uppercase text-zinc-500">Impact</div>
                <div className="text-zinc-200">{selectedNode.impact_count} nodes</div>
              </div>
              <div className="rounded bg-zinc-950/70 px-2 py-1.5">
                <div className="text-[10px] uppercase text-zinc-500">SCC Cycle</div>
                <div className="text-zinc-200">{selectedNode.in_cycle ? 'Yes' : 'No'}</div>
              </div>
            </div>

            {selectedNode.position !== null && (
              <div className="rounded bg-zinc-950/70 px-2.5 py-1.5 font-mono text-[11px] text-zinc-300">
                <div className="mb-0.5 flex items-center gap-1 text-[10px] uppercase text-zinc-500">
                  <Layers className="h-3 w-3" aria-hidden="true" />
                  Position ({selectedNode.position.kind})
                </div>
                {selectedNode.position.kind === 'geo' ? (
                  <span>
                    {selectedNode.position.latitude.toFixed(4)},{' '}
                    {selectedNode.position.longitude.toFixed(4)}
                  </span>
                ) : (
                  <span>
                    {selectedNode.position.layer_id} ({selectedNode.position.x},{' '}
                    {selectedNode.position.y})
                  </span>
                )}
              </div>
            )}

            <div>
              <div className="mb-1 text-[10px] font-semibold uppercase tracking-wider text-zinc-500">
                Labels
              </div>
              {Object.keys(selectedNode.labels).length === 0 ? (
                <span className="text-xs text-zinc-500">No labels</span>
              ) : (
                <div className="flex flex-wrap gap-1">
                  {Object.entries(selectedNode.labels).map(([k, v]) => (
                    <span
                      key={k}
                      className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300"
                    >
                      {k}={v}
                    </span>
                  ))}
                </div>
              )}
            </div>

            <div>
              <div className="mb-1 text-[10px] font-semibold uppercase tracking-wider text-zinc-500">
                Latest Summary Stats (Zero TSDB)
              </div>
              {Object.keys(selectedNode.last_summary_stats).length === 0 ? (
                <span className="text-xs text-zinc-500">No recent summary statistics</span>
              ) : (
                <dl className="flex flex-col gap-1 font-mono text-[11px]">
                  {Object.entries(selectedNode.last_summary_stats).map(([k, v]) => (
                    <div
                      key={k}
                      className="flex items-center justify-between rounded bg-zinc-950/70 px-2 py-1"
                    >
                      <dt className="text-zinc-400">{k}</dt>
                      <dd className="text-zinc-100">{Number.isInteger(v) ? v : v.toFixed(2)}</dd>
                    </div>
                  ))}
                </dl>
              )}
            </div>
          </div>
        )}
      </section>
    </aside>
  );
}
