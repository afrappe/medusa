import type { GraphDeltaEvent, GraphSnapshot, RcaReport } from '../plugins/contract';
import { fetchTopologySnapshot, resolveApiUrl } from './api';

export const DEFAULT_SSE_BACKOFF_BASE_MS = 1_000;
export const DEFAULT_SSE_BACKOFF_CAP_MS = 30_000;

export type StreamConnectionStatus =
  | 'disconnected'
  | 'connecting'
  | 'connected'
  | 'reconnecting';

export type DeltaListener = (delta: GraphDeltaEvent) => void;
export type StatusListener = (status: StreamConnectionStatus, retryDelayMs: number | null) => void;
export type RcaListener = (report: RcaReport) => void;
export type SnapshotListener = (snapshot: GraphSnapshot) => void;

/**
 * Exponential Backoff + Full Jitter delay calculation mandated by AGENTS.md:
 * `delay = random(0..=min(cap, base * 2^attempt))`.
 */
export function computeFullJitterDelayMs(
  attempt: number,
  baseMs: number = DEFAULT_SSE_BACKOFF_BASE_MS,
  capMs: number = DEFAULT_SSE_BACKOFF_CAP_MS,
  randomFn: () => number = Math.random,
): number {
  const safeAttempt = Math.max(0, Math.floor(attempt));
  const safeBase = Math.max(0, baseMs);
  const effectiveCap = Math.max(safeBase, capMs);

  if (safeBase === 0 || effectiveCap === 0) {
    return 0;
  }

  const ceiling = Math.min(effectiveCap, safeBase * 2 ** Math.min(safeAttempt, 30));
  const sample = Math.min(Math.max(randomFn(), 0), 0.999999999999);
  return Math.floor(sample * (ceiling + 1));
}

export interface DeltaStreamClientOptions {
  baseUrl?: string;
  backoffBaseMs?: number;
  backoffCapMs?: number;
  fetchSnapshot?: (baseUrl: string) => Promise<GraphSnapshot>;
  createEventSource?: (url: string) => EventSource;
}

/**
 * Resilient SSE client delivering live `GraphDeltaEvent`s imperatively to registered
 * visualization plugins without triggering React Virtual DOM re-renders.
 */
export class DeltaStreamClient {
  private readonly baseUrl: string;
  private readonly backoffBaseMs: number;
  private readonly backoffCapMs: number;
  private readonly fetchSnapshotFn: (baseUrl: string) => Promise<GraphSnapshot>;
  private readonly createEventSourceFn: (url: string) => EventSource;

  private readonly deltaListeners = new Set<DeltaListener>();
  private readonly statusListeners = new Set<StatusListener>();
  private readonly rcaListeners = new Set<RcaListener>();
  private readonly snapshotListeners = new Set<SnapshotListener>();

  private eventSource: EventSource | null = null;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private attempt = 0;
  private hasConnectedOnce = false;
  private stopped = true;
  private status: StreamConnectionStatus = 'disconnected';
  private latestSnapshot: GraphSnapshot | null = null;

  constructor(options: DeltaStreamClientOptions = {}) {
    this.baseUrl = options.baseUrl ?? (import.meta.env.VITE_API_BASE_URL ?? '');
    this.backoffBaseMs = options.backoffBaseMs ?? DEFAULT_SSE_BACKOFF_BASE_MS;
    this.backoffCapMs = options.backoffCapMs ?? DEFAULT_SSE_BACKOFF_CAP_MS;
    this.fetchSnapshotFn = options.fetchSnapshot ?? fetchTopologySnapshot;
    this.createEventSourceFn =
      options.createEventSource ?? ((url: string) => new EventSource(url));
  }

  public getStatus(): StreamConnectionStatus {
    return this.status;
  }

  public getLatestSnapshot(): GraphSnapshot | null {
    return this.latestSnapshot;
  }

  public subscribeDelta(listener: DeltaListener): () => void {
    this.deltaListeners.add(listener);
    return () => {
      this.deltaListeners.delete(listener);
    };
  }

  public subscribeStatus(listener: StatusListener): () => void {
    this.statusListeners.add(listener);
    return () => {
      this.statusListeners.delete(listener);
    };
  }

  public subscribeRca(listener: RcaListener): () => void {
    this.rcaListeners.add(listener);
    return () => {
      this.rcaListeners.delete(listener);
    };
  }

  public subscribeSnapshot(listener: SnapshotListener): () => void {
    this.snapshotListeners.add(listener);
    return () => {
      this.snapshotListeners.delete(listener);
    };
  }

  public start(): void {
    if (!this.stopped) {
      return;
    }
    this.stopped = false;
    this.attempt = 0;
    void this.resyncSnapshot();
    this.openStream();
  }

  public stop(): void {
    this.stopped = true;
    if (this.reconnectTimer !== null) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    if (this.eventSource !== null) {
      this.eventSource.close();
      this.eventSource = null;
    }
    this.updateStatus('disconnected', null);
  }

  /**
   * Imperatively pushes a delta to all subscribed plugins without touching React state.
   * Exposed publicly so tests and resync flows can deliver deltas directly.
   */
  public emitDelta(delta: GraphDeltaEvent): void {
    if (delta.kind === 'rca_report') {
      for (const rcaListener of this.rcaListeners) {
        rcaListener(delta.report);
      }
    }

    if (delta.kind === 'resync_required') {
      void this.resyncSnapshot();
    }

    for (const listener of this.deltaListeners) {
      listener(delta);
    }
  }

  public async resyncSnapshot(): Promise<GraphSnapshot | null> {
    try {
      const snapshot = await this.fetchSnapshotFn(this.baseUrl);
      if (this.stopped) {
        return null;
      }
      this.latestSnapshot = snapshot;
      for (const listener of this.snapshotListeners) {
        listener(snapshot);
      }
      for (const rcaListener of this.rcaListeners) {
        rcaListener(snapshot.rca);
      }
      this.emitDelta({
        kind: 'topology_updated',
        nodes: snapshot.nodes,
        edges: snapshot.edges,
        supernodes: snapshot.supernodes,
      });
      return snapshot;
    } catch {
      return null;
    }
  }

  private openStream(): void {
    if (this.stopped) {
      return;
    }

    this.updateStatus(this.hasConnectedOnce ? 'reconnecting' : 'connecting', null);

    const streamUrl = resolveApiUrl('/api/v1/stream/deltas', this.baseUrl);
    const es = this.createEventSourceFn(streamUrl);
    this.eventSource = es;

    const handleRawPayload = (rawData: string): void => {
      try {
        const parsed = JSON.parse(rawData) as GraphDeltaEvent;
        this.emitDelta(parsed);
      } catch {
        // Ignore malformed or keep-alive comments cleanly.
      }
    };

    const eventNames = [
      'state_delta',
      'topology_updated',
      'rca_report',
      'resync_required',
    ] as const;

    for (const eventName of eventNames) {
      es.addEventListener(eventName, (evt: Event) => {
        if (evt instanceof MessageEvent && typeof evt.data === 'string') {
          handleRawPayload(evt.data);
        }
      });
    }

    es.onmessage = (evt: MessageEvent<unknown>): void => {
      if (typeof evt.data === 'string') {
        handleRawPayload(evt.data);
      }
    };

    es.onopen = (): void => {
      const isReconnect = this.hasConnectedOnce;
      this.hasConnectedOnce = true;
      this.attempt = 0;
      this.updateStatus('connected', null);
      if (isReconnect) {
        void this.resyncSnapshot();
      }
    };

    es.onerror = (): void => {
      es.close();
      if (this.eventSource === es) {
        this.eventSource = null;
      }
      if (this.stopped) {
        return;
      }
      const delayMs = computeFullJitterDelayMs(
        this.attempt,
        this.backoffBaseMs,
        this.backoffCapMs,
      );
      this.attempt += 1;
      this.updateStatus('reconnecting', delayMs);
      this.reconnectTimer = setTimeout(() => {
        this.reconnectTimer = null;
        this.openStream();
      }, delayMs);
    };
  }

  private updateStatus(status: StreamConnectionStatus, retryDelayMs: number | null): void {
    this.status = status;
    for (const listener of this.statusListeners) {
      listener(status, retryDelayMs);
    }
  }
}
