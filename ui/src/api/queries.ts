/**
 * Centralized UI data layer: all React Query queries and mutations live here.
 * Components and pages only consume these hooks to display data and trigger mutations.
 */
import { keepPreviousData, useMutation, useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type Job, type RunEntry, type UpdateCommand } from "./api";

const REFRESH_FAST_MS = 2000;
const REFRESH_POLL_MS = 4000;
const REFRESH_COMPARISON_MS = 30_000;

export function useJobsQuery() {
  return useQuery({ queryKey: ["jobs"], queryFn: api.jobs, refetchInterval: REFRESH_POLL_MS });
}

export function useStatusQuery() {
  return useQuery({ queryKey: ["status"], queryFn: api.status, refetchInterval: REFRESH_FAST_MS });
}

export function useQueueQuery(enabled: boolean) {
  return useQuery({ queryKey: ["queue"], queryFn: api.queue, enabled, refetchInterval: REFRESH_FAST_MS });
}

export function useHostsQuery() {
  return useQuery({ queryKey: ["hosts"], queryFn: api.hosts, refetchInterval: REFRESH_POLL_MS });
}

export function useConfigQuery(enabled: boolean) {
  return useQuery({ queryKey: ["config"], queryFn: api.config, enabled });
}

export function useJobDetailQuery(id: string) {
  return useQuery({
    queryKey: ["job", id],
    queryFn: () => api.job(id),
    refetchInterval: REFRESH_FAST_MS,
  });
}

/** A TLA or Quint job's detail, read the way its page reads it. */
export function useModelDetail(job: Job) {
  return useQuery({
    queryKey: ["job", job.id],
    queryFn: () => api.job(job.id),
    enabled: job.kind !== "container",
    refetchInterval: job.state === "ended" ? false : REFRESH_POLL_MS,
  }).data?.tla;
}

export function useBuildLogQuery(id: string, from: number | null, live: boolean) {
  return useQuery({
    queryKey: ["build-log", id, from, live],
    queryFn: ({ signal }) => api.buildLog(id, from, signal),
    refetchInterval: live ? REFRESH_FAST_MS : false,
    placeholderData: keepPreviousData,
  });
}

export function useComparisonQuery(jobId: string, live: boolean) {
  return useQuery({
    queryKey: ["comparison", jobId],
    queryFn: () => api.comparison(jobId),
    enabled: live,
    refetchInterval: REFRESH_COMPARISON_MS,
  });
}

export function useRunsQuery(query: string) {
  return useQuery({
    queryKey: ["runs", query],
    queryFn: () => api.runs(query),
    refetchInterval: REFRESH_COMPARISON_MS,
  });
}

export function useRunSeriesQueries(chosen: RunEntry[]) {
  return useQueries({
    queries: chosen.map((entry) => ({
      queryKey: ["series", entry.run],
      queryFn: () => api.runSeries(entry.run),
      staleTime: Infinity,
      retry: false,
    })),
  });
}

export function useEndedHistoryQuery(endedNow: number, page: number, pageSize: number, newest: string, enabled: boolean) {
  return useQuery({
    queryKey: ["ended", endedNow, page, newest],
    queryFn: () => api.history(`limit=${pageSize}&offset=${page * pageSize}`),
    placeholderData: keepPreviousData,
    enabled,
  });
}

export function useStatsQuery(
  path: string,
  query: string,
  suffix: string,
  finished: number,
  newest: string,
  overview: boolean,
  enabled: boolean,
) {
  return useQuery({
    queryKey: ["stats", path, query, finished, newest],
    queryFn: async () => ({ stats: await api.stats(query), suffix }),
    placeholderData: (data, previous) =>
      overview && previous?.queryKey[1] === path ? keepPreviousData(data) : undefined,
    enabled,
  });
}

export function useUpdatesQuery() {
  return useQuery({ queryKey: ["updates"], queryFn: api.updates, refetchInterval: REFRESH_FAST_MS });
}

export function useUpdateProgressQuery(version: string | undefined) {
  return useQuery({
    queryKey: ["updates", "progress", version],
    queryFn: () => api.updateProgress(version!),
    enabled: Boolean(version),
    refetchInterval: REFRESH_FAST_MS,
  });
}

export function useUpdateCommandMutation(onSuccess: (reply: { version?: string }, input: UpdateCommand) => void) {
  const cache = useQueryClient();
  return useMutation({
    mutationFn: api.update,
    retry: false,
    onSuccess,
    onSettled: (_reply, _error, input) => {
      const refresh = cache.invalidateQueries({ queryKey: ["updates"] });
      if (input.verb === "check") return refresh;
    },
  });
}

export function useAuthSessionQuery() {
  return useQuery({
    queryKey: ["auth-session"],
    queryFn: api.authStatus,
    staleTime: 60_000,
    retry: false,
  });
}

export function useLogoutMutation() {
  const cache = useQueryClient();
  return useMutation({
    mutationFn: api.authLogout,
    onSuccess: () => {
      void cache.invalidateQueries({ queryKey: ["auth-session"] });
    },
  });
}
