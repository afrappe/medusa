import { create } from 'zustand';

import type {
  NodeSnapshot,
  QueryErrorResponse,
  QueryResult,
  RcaReport,
} from '../plugins/contract';
import type { StreamConnectionStatus } from '../services/stream';

export interface ConsoleStoreState {
  selectedNodeId: string | null;
  selectedNode: NodeSnapshot | null;
  rcaReport: RcaReport;
  connectionStatus: StreamConnectionStatus;
  retryDelayMs: number | null;
  dslInput: string;
  queryResult: QueryResult | null;
  queryError: QueryErrorResponse | null;
  queryLoading: boolean;
  activePluginId: string;

  setSelectedNode: (nodeId: string | null, node: NodeSnapshot | null) => void;
  setRcaReport: (report: RcaReport) => void;
  setConnectionStatus: (status: StreamConnectionStatus, retryDelayMs: number | null) => void;
  setDslInput: (dsl: string) => void;
  setQueryLoading: (loading: boolean) => void;
  setQueryResult: (result: QueryResult | null) => void;
  setQueryError: (error: QueryErrorResponse | null) => void;
  setActivePluginId: (pluginId: string) => void;
}

const EMPTY_RCA: RcaReport = {
  root_causes: [],
  symptoms: [],
};

/**
 * Lightweight Zustand store strictly scoped to shell UI state (selection, RCA panel,
 * SSE status, DSL query feedback, and active plugin ID).
 * Network graph deltas NEVER pass through this store or React's Virtual DOM.
 */
export const useConsoleStore = create<ConsoleStoreState>((set) => ({
  selectedNodeId: null,
  selectedNode: null,
  rcaReport: EMPTY_RCA,
  connectionStatus: 'disconnected',
  retryDelayMs: null,
  dslInput: 'FIND nodes WHERE state == "DOWN"',
  queryResult: null,
  queryError: null,
  queryLoading: false,
  activePluginId: 'geo-map-2d',

  setSelectedNode: (nodeId, node) => {
    set({ selectedNodeId: nodeId, selectedNode: node });
  },
  setRcaReport: (rcaReport) => {
    set({ rcaReport });
  },
  setConnectionStatus: (connectionStatus, retryDelayMs) => {
    set({ connectionStatus, retryDelayMs });
  },
  setDslInput: (dslInput) => {
    set({ dslInput });
  },
  setQueryLoading: (queryLoading) => {
    set({ queryLoading });
  },
  setQueryResult: (queryResult) => {
    set({ queryResult, queryError: null });
  },
  setQueryError: (queryError) => {
    set({ queryError, queryResult: null });
  },
  setActivePluginId: (activePluginId) => {
    set({ activePluginId });
  },
}));
