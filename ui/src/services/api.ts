import type {
  GraphSnapshot,
  QueryErrorResponse,
  QueryResult,
} from '../plugins/contract';

const DEFAULT_API_BASE = import.meta.env.VITE_API_BASE_URL ?? '';

export function resolveApiUrl(path: string, baseUrl: string = DEFAULT_API_BASE): string {
  const normalizedBase = baseUrl.endsWith('/') ? baseUrl.slice(0, -1) : baseUrl;
  return `${normalizedBase}${path}`;
}

export async function fetchTopologySnapshot(
  baseUrl: string = DEFAULT_API_BASE,
  signal?: AbortSignal,
): Promise<GraphSnapshot> {
  const res = await fetch(resolveApiUrl('/api/v1/topology/snapshot', baseUrl), {
    method: 'GET',
    headers: { Accept: 'application/json' },
    signal,
  });

  if (!res.ok) {
    throw new Error(`Failed to fetch topology snapshot (HTTP ${res.status})`);
  }

  return (await res.json()) as GraphSnapshot;
}

export type QueryApiOutcome =
  | { ok: true; data: QueryResult }
  | { ok: false; error: QueryErrorResponse };

export async function executeDslQuery(
  dsl: string,
  baseUrl: string = DEFAULT_API_BASE,
  signal?: AbortSignal,
): Promise<QueryApiOutcome> {
  const res = await fetch(resolveApiUrl('/api/v1/query', baseUrl), {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Accept: 'application/json',
    },
    body: JSON.stringify({ dsl }),
    signal,
  });

  if (res.ok) {
    const data = (await res.json()) as QueryResult;
    return { ok: true, data };
  }

  try {
    const errPayload = (await res.json()) as QueryErrorResponse;
    return { ok: false, error: errPayload };
  } catch {
    return {
      ok: false,
      error: {
        error: `Query request failed with HTTP ${res.status}`,
        line: null,
        column: null,
      },
    };
  }
}

export function extractNodeIdsFromQueryResult(result: QueryResult): string[] {
  switch (result.kind) {
    case 'nodes':
      return result.nodes.map((node) => node.node_id);
    case 'impacted':
      return [result.source_node_id, ...result.impacted_nodes];
    case 'path':
      return result.found ? result.path : [];
    case 'root_causes': {
      const ids = new Set<string>();
      for (const rc of result.report.root_causes) {
        ids.add(rc.node_id);
        for (const impacted of rc.impacted_nodes) {
          ids.add(impacted);
        }
      }
      return Array.from(ids);
    }
  }
}
