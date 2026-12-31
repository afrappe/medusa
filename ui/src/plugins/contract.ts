/**
 * Agnostic UI Visualization Plugin Contract & Core-Server JSON Wire Types.
 * Strictly typed (zero `any`); mirrors `crates/topology`, `crates/query`, and
 * `crates/core-server/src/{events.rs,http.rs}` byte-for-byte.
 */

export type NodeState = 'OK' | 'DEGRADED' | 'DOWN';

export type SpatialPosition =
  | {
      kind: 'geo';
      latitude: number;
      longitude: number;
    }
  | {
      kind: 'canvas';
      layer_id: string;
      x: number;
      y: number;
    };

export type EdgeType =
  | { type: 'hard_depends' }
  | { type: 'soft_depends' }
  | { type: 'redundant_group'; group_id: string }
  | { type: 'routes_through' };

export interface NodeSnapshot {
  node_id: string;
  state: NodeState;
  position: SpatialPosition | null;
  labels: Record<string, string>;
  last_summary_stats: Record<string, number>;
  in_cycle: boolean;
  impact_count: number;
}

export interface EdgeSnapshot {
  from: string;
  to: string;
  edge_type: EdgeType;
  source: string;
  evidence: string;
}

export interface SuperNodeSnapshot {
  id: string;
  members: string[];
  is_cycle: boolean;
}

export interface RootCause {
  node_id: string;
  impacted_nodes: string[];
}

export interface Symptom {
  node_id: string;
  root_cause_id: string;
}

export interface RcaReport {
  root_causes: RootCause[];
  symptoms: Symptom[];
}

export interface GraphSnapshot {
  nodes: NodeSnapshot[];
  edges: EdgeSnapshot[];
  supernodes: SuperNodeSnapshot[];
  rca: RcaReport;
}

export type GraphDeltaEvent =
  | {
      kind: 'state_delta';
      node_id: string;
      previous_state: NodeState;
      current_state: NodeState;
      component_id: string | null;
      reason: string | null;
      summary_stats: Record<string, number>;
      position: SpatialPosition | null;
    }
  | {
      kind: 'topology_updated';
      nodes: NodeSnapshot[];
      edges: EdgeSnapshot[];
      supernodes: SuperNodeSnapshot[];
    }
  | {
      kind: 'rca_report';
      report: RcaReport;
    }
  | {
      kind: 'resync_required';
      missed_events: number;
      reason: string;
    };

export interface NodeMatch {
  node_id: string;
  state: NodeState;
  labels: Record<string, string>;
  position: SpatialPosition | null;
  impact_count: number;
  in_cycle: boolean;
}

export type QueryResult =
  | {
      kind: 'nodes';
      total_matched: number;
      returned: number;
      nodes: NodeMatch[];
    }
  | {
      kind: 'impacted';
      source_node_id: string;
      total_impacted: number;
      impacted_nodes: string[];
    }
  | {
      kind: 'path';
      from: string;
      to: string;
      found: boolean;
      path: string[];
    }
  | {
      kind: 'root_causes';
      report: RcaReport;
    };

export interface QueryErrorResponse {
  error: string;
  line: number | null;
  column: number | null;
}

export interface VisualizationPluginCallbacks {
  onNodeSelect: (nodeId: string) => void;
}

/**
 * Framework-agnostic visualization plugin interface.
 * Plugins manage their own imperative WebGL/Canvas rendering lifecycle independently
 * of the React shell and MUST release all GPU resources inside `unmount()`.
 */
export interface VisualizationPlugin {
  readonly id: string;
  readonly name: string;
  mount(
    container: HTMLElement,
    initialSnapshot: GraphSnapshot,
    callbacks: VisualizationPluginCallbacks,
  ): void;
  onGraphDelta(delta: GraphDeltaEvent): void;
  onHighlightNodes(nodeIds: string[]): void;
  unmount(): void;
}

export interface VisualizationPluginModule {
  createPlugin: () => VisualizationPlugin;
}
