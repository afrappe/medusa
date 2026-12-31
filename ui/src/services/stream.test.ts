import { describe, expect, it, vi } from 'vitest';

import type { GraphSnapshot } from '../plugins/contract';
import {
  computeFullJitterDelayMs,
  DEFAULT_SSE_BACKOFF_BASE_MS,
  DEFAULT_SSE_BACKOFF_CAP_MS,
  DeltaStreamClient,
} from './stream';

describe('SSE Exponential Backoff + Full Jitter', () => {
  it('respects exponential ceiling and 30s cap across attempts', () => {
    const attempts = [0, 1, 2, 3, 4, 5, 10, 50];
    for (const attempt of attempts) {
      const expectedCeiling = Math.min(
        DEFAULT_SSE_BACKOFF_CAP_MS,
        DEFAULT_SSE_BACKOFF_BASE_MS * 2 ** Math.min(attempt, 30),
      );

      for (let i = 0; i < 40; i += 1) {
        const delay = computeFullJitterDelayMs(
          attempt,
          DEFAULT_SSE_BACKOFF_BASE_MS,
          DEFAULT_SSE_BACKOFF_CAP_MS,
        );
        expect(delay).toBeGreaterThanOrEqual(0);
        expect(delay).toBeLessThanOrEqual(expectedCeiling);
        expect(delay).toBeLessThanOrEqual(DEFAULT_SSE_BACKOFF_CAP_MS);
      }
    }
  });

  it('exhibits genuine full-jitter variance across samples', () => {
    const samples: number[] = [];
    for (let i = 0; i < 200; i += 1) {
      samples.push(computeFullJitterDelayMs(4, 1_000, 30_000));
    }

    const uniqueValues = new Set(samples);
    expect(uniqueValues.size).toBeGreaterThan(50);

    const min = Math.min(...samples);
    const max = Math.max(...samples);
    expect(max).toBeGreaterThan(min);
    expect(max).toBeLessThanOrEqual(16_000);
  });

  it('triggers snapshot resync upon receiving resync_required delta', async () => {
    const snapshot: GraphSnapshot = {
      nodes: [],
      edges: [],
      supernodes: [],
      rca: { root_causes: [], symptoms: [] },
    };
    const fetchSnapshot = vi.fn(async () => Promise.resolve(snapshot));
    const client = new DeltaStreamClient({
      baseUrl: 'http://127.0.0.1:8080',
      fetchSnapshot,
      createEventSource: () =>
        ({
          addEventListener: vi.fn(),
          close: vi.fn(),
          onmessage: null,
          onopen: null,
          onerror: null,
        }) as unknown as EventSource,
    });

    client.start();
    await Promise.resolve();
    expect(fetchSnapshot).toHaveBeenCalledTimes(1);

    client.emitDelta({
      kind: 'resync_required',
      missed_events: 12,
      reason: 'lagged',
    });
    await Promise.resolve();
    expect(fetchSnapshot).toHaveBeenCalledTimes(2);

    client.stop();
  });
});
