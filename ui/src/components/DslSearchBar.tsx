import type { SyntheticEvent } from 'react';
import { AlertCircle, Search, X } from 'lucide-react';

import { executeDslQuery, extractNodeIdsFromQueryResult } from '../services/api';
import { useConsoleStore } from '../store/useConsoleStore';

export interface DslSearchBarProps {
  onHighlightNodes: (nodeIds: string[]) => void;
  apiBaseUrl?: string;
}

const PRESET_QUERIES = [
  'FIND nodes WHERE state == "DOWN"',
  'FIND root_causes',
  'FIND nodes WHERE in_cycle == true',
] as const;

export function DslSearchBar({ onHighlightNodes, apiBaseUrl }: DslSearchBarProps) {
  const dslInput = useConsoleStore((s) => s.dslInput);
  const queryResult = useConsoleStore((s) => s.queryResult);
  const queryError = useConsoleStore((s) => s.queryError);
  const queryLoading = useConsoleStore((s) => s.queryLoading);
  const setDslInput = useConsoleStore((s) => s.setDslInput);
  const setQueryLoading = useConsoleStore((s) => s.setQueryLoading);
  const setQueryResult = useConsoleStore((s) => s.setQueryResult);
  const setQueryError = useConsoleStore((s) => s.setQueryError);

  const runQuery = async (dsl: string): Promise<void> => {
    const trimmed = dsl.trim();
    if (trimmed.length === 0) {
      setQueryResult(null);
      setQueryError(null);
      onHighlightNodes([]);
      return;
    }

    setQueryLoading(true);
    try {
      const outcome = await executeDslQuery(trimmed, apiBaseUrl);
      if (outcome.ok) {
        setQueryResult(outcome.data);
        onHighlightNodes(extractNodeIdsFromQueryResult(outcome.data));
      } else {
        setQueryError(outcome.error);
        onHighlightNodes([]);
      }
    } catch (err: unknown) {
      const message = err instanceof Error ? err.message : 'Unexpected query error';
      setQueryError({ error: message, line: null, column: null });
      onHighlightNodes([]);
    } finally {
      setQueryLoading(false);
    }
  };

  const handleSubmit = (event: SyntheticEvent<HTMLFormElement>): void => {
    event.preventDefault();
    void runQuery(dslInput);
  };

  const handleClear = (): void => {
    setDslInput('');
    setQueryResult(null);
    setQueryError(null);
    onHighlightNodes([]);
  };

  return (
    <div className="flex flex-col gap-2">
      <form
        onSubmit={handleSubmit}
        className="flex items-center gap-2 rounded-lg border border-zinc-800 bg-zinc-900/90 px-3 py-2 focus-within:border-sky-500/60"
      >
        <Search className="h-4 w-4 shrink-0 text-zinc-400" aria-hidden="true" />
        <input
          id="dsl-query-input"
          type="text"
          value={dslInput}
          onChange={(e) => {
            setDslInput(e.target.value);
          }}
          placeholder='FIND nodes WHERE state == "DOWN" AND impact_count > 1'
          aria-label="Medusa DSL Query"
          className="w-full bg-transparent font-mono text-xs text-zinc-100 placeholder:text-zinc-500 focus:outline-none"
        />
        {dslInput.length > 0 && (
          <button
            type="button"
            onClick={handleClear}
            aria-label="Clear query"
            className="rounded p-1 text-zinc-400 transition hover:bg-zinc-800 hover:text-zinc-200"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        )}
        <button
          id="dsl-query-submit"
          type="submit"
          disabled={queryLoading}
          className="shrink-0 rounded-md bg-sky-600 px-3 py-1 text-xs font-medium text-white transition hover:bg-sky-500 disabled:opacity-50"
        >
          {queryLoading ? 'Running…' : 'Query'}
        </button>
      </form>

      <div className="flex flex-wrap items-center gap-1.5">
        {PRESET_QUERIES.map((preset) => (
          <button
            key={preset}
            type="button"
            onClick={() => {
              setDslInput(preset);
              void runQuery(preset);
            }}
            className="rounded border border-zinc-800 bg-zinc-900/60 px-2 py-0.5 font-mono text-[11px] text-zinc-400 transition hover:border-zinc-700 hover:text-zinc-200"
          >
            {preset}
          </button>
        ))}
      </div>

      {queryError !== null && (
        <div
          role="alert"
          className="flex items-start gap-2 rounded-md border border-red-900/70 bg-red-950/60 px-3 py-2 text-xs text-red-200"
        >
          <AlertCircle className="mt-0.5 h-4 w-4 shrink-0 text-red-400" aria-hidden="true" />
          <div className="font-mono leading-relaxed">
            {queryError.line !== null && queryError.column !== null && (
              <span className="mr-1.5 font-semibold text-red-300">
                [{queryError.line}:{queryError.column}]
              </span>
            )}
            <span>{queryError.error}</span>
          </div>
        </div>
      )}

      {queryResult !== null && (
        <div className="rounded-md border border-zinc-800 bg-zinc-900/80 px-3 py-1.5 font-mono text-[11px] text-zinc-300">
          {queryResult.kind === 'nodes' && (
            <span>
              Matched {queryResult.total_matched} node(s) (showing {queryResult.returned})
            </span>
          )}
          {queryResult.kind === 'impacted' && (
            <span>
              Impacted by <strong className="text-zinc-100">{queryResult.source_node_id}</strong>:{' '}
              {queryResult.total_impacted} node(s)
            </span>
          )}
          {queryResult.kind === 'path' && (
            <span>
              {queryResult.found
                ? `Path: ${queryResult.path.join(' -> ')}`
                : `No directed path from ${queryResult.from} to ${queryResult.to}`}
            </span>
          )}
          {queryResult.kind === 'root_causes' && (
            <span>
              Active root causes: {queryResult.report.root_causes.length} · Suppressed symptoms:{' '}
              {queryResult.report.symptoms.length}
            </span>
          )}
        </div>
      )}
    </div>
  );
}
