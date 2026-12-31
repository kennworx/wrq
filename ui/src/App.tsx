import { useAuthSessionQuery, useConfigQuery, useHostsQuery, useJobsQuery, useLogoutMutation, useQueueQuery, useStatusQuery } from "./api/queries";
import { ChartNoAxesColumn, CircleCheck, Download, LogOut, Server, Settings } from "lucide-react";
import clsx from "clsx";
import type { ReactNode } from "react";
import { diskFigures, diskReports, worstDisk } from "./lib/disk";
import { JobPage } from "./pages/JobPage";
import { Front } from "./pages/Front";
import { Hosts } from "./pages/Hosts";
import { Ended } from "./pages/Ended";
import { NeedsDecision } from "./components/pause";
import { ElasticTargets } from "./components/ElasticTargets";
import { PeerQueues } from "./components/PeerQueues";
import { StealPlaceholders } from "./components/StealPlaceholders";
import { QueueBanner, QueueHoldButton } from "./components/QueueHold";
import { Stats } from "./pages/Stats";
import { Updates } from "./pages/Updates";
import { navigate, usePath } from "./lib/router";
import { shortVersion } from "./lib/version";
import { usePhoneLayout } from "./components/primitives";
import type { Host, HostConfig, Job } from "./api/api";

const TABS = [
  ["/hosts", "Hosts", Server],
  ["/ended", "Ended jobs", CircleCheck],
  ["/stats", "Stats", ChartNoAxesColumn],
  ["/updates", "Updates", Download],
] as const;

function AppBrand({ version }: { version?: string }) {
  return (
    <a
      href="/"
      className="flex items-center gap-3 max-sm:gap-1.5 lg:min-w-0"
      onClick={(e) => {
        e.preventDefault();
        navigate("/");
      }}
    >
      <div className="flex size-7 items-center justify-center rounded-lg bg-indigo-600 text-sm font-bold text-white lg:shrink-0">w</div>
      <div>
        <div className="text-sm leading-tight font-semibold">wrq</div>
        <div className="text-xs leading-tight text-zinc-500 max-sm:hidden lg:wrap-anywhere dark:text-zinc-400">
          job runner · {window.location.host}
          {version && <span title={version}> · {shortVersion(version)}</span>}
        </div>
      </div>
    </a>
  );
}

function AppNav({ path, statsPage }: { path: string; statsPage: boolean }) {
  return (
    <nav className="flex flex-wrap items-center gap-1 max-sm:order-last max-sm:w-full max-sm:flex-nowrap max-sm:justify-between sm:ml-4 lg:mr-auto lg:shrink-0">
      {TABS.map(([href, label, Icon]) => {
        const active = href === "/stats" ? statsPage : path === href;
        return (
          <a
            key={href}
            href={href}
            aria-current={active ? "page" : undefined}
            className={clsx(
              "inline-flex h-7 items-center gap-1.5 rounded-md px-2.5 text-xs font-medium transition-colors max-sm:h-9 max-sm:gap-1 max-sm:px-1.5 max-sm:whitespace-nowrap",
              active ? "bg-zinc-100 text-zinc-900 dark:bg-zinc-800 dark:text-white" : "text-zinc-500 hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-white",
            )}
            onClick={(e) => {
              e.preventDefault();
              navigate(href);
            }}
          >
            <Icon className="size-3.5" /> {label}
          </a>
        );
      })}
    </nav>
  );
}

const STALE_SNAPSHOT_SECONDS = 10;

function ConnectionStatus({
  narrow,
  hosts,
  downHosts,
  isError,
  errorMessage,
  snapshotAgeSeconds,
}: {
  narrow: boolean;
  hosts: Host[] | undefined;
  downHosts: Host[];
  isError: boolean;
  errorMessage?: string;
  snapshotAgeSeconds?: number;
}) {
  const disks = diskReports(hosts);
  const worst = worstDisk(disks.map(({ disk }) => disk));
  const worstEntry = worst ? disks.find(({ disk }) => disk === worst) : undefined;
  const diskAlert = worst && (worst.short || (worst.floor_bytes > 0 && worst.free_bytes < 1.5 * worst.floor_bytes)) ? worstEntry : undefined;
  const diskDetails = [
    "new jobs are not admitted while free space is under the floor",
    ...disks.map(({ host, disk }) => `${host} · ${disk.filesystem}: ${diskFigures(disk)}`),
  ];
  const diskTone = diskAlert?.disk.short
    ? "text-red-600 dark:text-red-400"
    : diskAlert && "text-amber-700 dark:text-amber-400";
  const stale = snapshotAgeSeconds !== undefined && snapshotAgeSeconds >= STALE_SNAPSHOT_SECONDS;
  if (!isError && !stale && downHosts.length === 0 && !diskAlert) return null;

  if (narrow) {
    const summary = isError
      ? "Unreachable"
      : downHosts.length
        ? `${downHosts.length} ${downHosts.length === 1 ? "host" : "hosts"} down`
        : stale
          ? `stale · ${snapshotAgeSeconds}s`
          : diskAlert && `${diskAlert.host} disk ${diskAlert.disk.short ? "short" : "low"}`;
    const summaryTone = isError || downHosts.length
      ? "text-red-600 dark:text-red-400"
      : stale
        ? "text-amber-700 dark:text-amber-400"
        : diskTone;
    return (
      <details className="ml-auto min-w-0 flex-1 text-right text-xs text-zinc-500 dark:text-zinc-400">
        <summary className={clsx("cursor-pointer truncate py-2 tabular-nums", summaryTone)}>{summary}</summary>
        <div className="absolute inset-x-3 top-full rounded-lg border border-zinc-200 bg-white p-3 text-left shadow-md dark:border-zinc-800 dark:bg-zinc-950">
          {isError && <p className="wrap-anywhere">{errorMessage}</p>}
          {snapshotAgeSeconds !== undefined && (stale || isError) && <p>Last snapshot: {snapshotAgeSeconds}s ago</p>}
          {downHosts.map((host) => <p key={host.host}>{host.host}: {host.state ?? "unavailable"}</p>)}
          {diskAlert && diskDetails.map((line) => <p key={line} className="wrap-anywhere">{line}</p>)}
        </div>
      </details>
    );
  }

  return (
    <div className="order-3 flex w-full items-center gap-2 text-xs text-zinc-500 lg:order-none lg:w-auto lg:min-w-0 lg:flex-1 lg:flex-wrap lg:justify-end lg:wrap-anywhere dark:text-zinc-400">
      {downHosts.length > 0 && (
        <a
          href="/hosts"
          className="font-medium text-red-600 hover:underline dark:text-red-400"
          title={downHosts.map((host) => `${host.host}: ${host.state ?? "unavailable"}`).join("\n")}
          onClick={(e) => {
            e.preventDefault();
            navigate("/hosts");
          }}
        >
          {downHosts.length} {downHosts.length === 1 ? "host" : "hosts"} down
        </a>
      )}
      {diskAlert && (
        <a
          href="/hosts"
          className={clsx("tabular-nums hover:underline", diskTone)}
          title={diskDetails.join("\n")}
          onClick={(e) => {
            e.preventDefault();
            navigate("/hosts");
          }}
        >
          {diskAlert.host} disk {diskAlert.disk.short ? "short" : "low"}
        </a>
      )}
      <div className="contents lg:flex lg:min-w-0 lg:items-center lg:gap-2">
        {isError ? (
          <>
            <span className="size-2 rounded-full bg-red-500 ring-4 ring-red-500/15 lg:shrink-0" />
            <span className="text-red-600 dark:text-red-400">unreachable · {errorMessage}</span>
            {snapshotAgeSeconds !== undefined && <span className="tabular-nums">stale · {snapshotAgeSeconds}s</span>}
          </>
        ) : stale ? (
          <>
            <span className="size-2 rounded-full bg-amber-500 ring-4 ring-amber-500/15 lg:shrink-0" />
            <span className="tabular-nums text-amber-700 dark:text-amber-400">stale · {snapshotAgeSeconds}s</span>
          </>
        ) : null}
      </div>
    </div>
  );
}

function ConnectionDetails({ hostCount, version, updatedAt }: { hostCount?: string; version?: string; updatedAt: number }) {
  const lastRefresh = updatedAt ? new Date(updatedAt) : undefined;
  return (
    <details className="text-sm text-zinc-600 dark:text-zinc-400">
      <summary className="w-fit cursor-pointer rounded hover:text-zinc-900 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-indigo-500 dark:hover:text-zinc-100">Connection details</summary>
      <dl className="mt-2 grid w-fit max-w-full grid-cols-[auto_1fr] gap-x-4 gap-y-1">
        <dt>Manager</dt>
        <dd className="wrap-anywhere">{window.location.host}{version && <span title={version}> · {shortVersion(version)}</span>}</dd>
        {hostCount && <><dt>Hosts</dt><dd>{hostCount}</dd></>}
        <dt>Last refresh</dt>
        <dd>{lastRefresh ? <time dateTime={lastRefresh.toISOString()}>{lastRefresh.toLocaleTimeString()}</time> : "Not yet refreshed"}</dd>
      </dl>
    </details>
  );
}

function ConfigLink({ active }: { active: boolean }) {
  return (
    <a
      href="/config"
      aria-label="Host config"
      title="Host config"
      aria-current={active ? "page" : undefined}
      className={clsx(
        "order-2 inline-flex size-7 shrink-0 items-center justify-center rounded-md transition-colors max-sm:size-9 sm:order-none sm:ml-auto lg:ml-0",
        active ? "bg-zinc-100 text-zinc-900 dark:bg-zinc-800 dark:text-white" : "text-zinc-500 hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-white",
      )}
      onClick={(e) => {
        e.preventDefault();
        navigate("/config");
      }}
    >
      <Settings className="size-3.5" />
    </a>
  );
}

function ConfigView({ data, isPending, error }: { data?: HostConfig; isPending: boolean; error: Error | null }) {
  if (isPending) return <p>Loading…</p>;
  if (error || !data) return <p>Could not load host config: {error?.message}</p>;
  return (
    <section>
      <h1 className="text-xl font-semibold">Host config · {data.host}</h1>
      <p className="my-3 text-sm">Loaded {new Date(data.loaded_ms).toLocaleString()} · read only</p>
      <pre className="overflow-auto rounded-xl border border-zinc-200 p-4 text-xs dark:border-zinc-800">
        {JSON.stringify(data.config, null, 2)}
      </pre>
    </section>
  );
}

function AppContent({
  path,
  statsPage,
  job,
  jobList,
  jobsPending,
  onJobsChanged,
  hosts,
  hostsPending,
  hostsError,
  config,
  configPending,
  configError,
  queueHeld,
  usage,
  version,
  connectionDetails,
}: {
  path: string;
  statsPage: boolean;
  job?: string;
  jobList?: Job[];
  jobsPending: boolean;
  onJobsChanged: () => void;
  hosts?: Host[];
  hostsPending: boolean;
  hostsError: Error | null;
  config?: HostConfig;
  configPending: boolean;
  configError: Error | null;
  queueHeld: boolean;
  usage?: string | null;
  version?: string;
  connectionDetails: ReactNode;
}) {
  if (job) return <JobPage key={job} id={job} />;
  if (path === "/hosts") {
    if (hostsPending || hostsError || !hosts) {
      return <>
        {connectionDetails}
        {hostsPending ? <p>Loading…</p> : <p>Could not load hosts: {hostsError?.message}</p>}
      </>;
    }
    return <Hosts hosts={hosts} jobs={jobList} queueHeld={queueHeld} usage={usage} version={version} connectionDetails={connectionDetails} />;
  }
  if (path === "/ended") return <Ended jobs={jobList} />;
  if (statsPage) return <Stats jobs={jobList} path={path} />;
  if (path === "/updates") return <Updates />;
  if (path === "/config") return <ConfigView data={config} isPending={configPending} error={configError} />;
  return <Front jobs={jobList} hosts={hosts} pending={jobsPending} onChanged={onJobsChanged} queueHeld={queueHeld} />;
}

function SignInView({ providers }: { providers: string[] }) {
  return (
    <div className="flex min-h-screen items-center justify-center bg-zinc-50 p-6 dark:bg-zinc-950">
      <div className="w-full max-w-sm space-y-4 rounded-xl border border-zinc-200 bg-white p-6 shadow-sm dark:border-zinc-800 dark:bg-zinc-900">
        <div className="flex items-center gap-3">
          <div className="flex size-8 items-center justify-center rounded-lg bg-indigo-600 text-sm font-bold text-white">w</div>
          <div>
            <h1 className="text-base font-semibold">Sign in to wrq</h1>
            <p className="text-xs text-zinc-500 dark:text-zinc-400">Choose an identity provider to continue</p>
          </div>
        </div>
        <div className="space-y-2">
          {providers.map((provider) => (
            <a
              key={provider}
              href={`/auth/login?provider=${encodeURIComponent(provider)}`}
              className="flex w-full items-center justify-center rounded-lg bg-indigo-600 px-4 py-2 text-sm font-medium text-white transition-colors hover:bg-indigo-500"
            >
              Sign in with {provider}
            </a>
          ))}
        </div>
      </div>
    </div>
  );
}

export function App() {
  const auth = useAuthSessionQuery();
  const logout = useLogoutMutation();
  const path = usePath();
  const narrow = usePhoneLayout();
  const statsPage = path === "/stats" || path.startsWith("/stats/");
  const jobs = useJobsQuery();
  const jobList = jobs.data?.jobs;
  const snapshotAgeMs = jobs.data?.snapshotAgeMs;
  const snapshotAgeSeconds = snapshotAgeMs === undefined ? undefined : Math.floor(
    (snapshotAgeMs + Math.max(0, Date.now() - jobs.dataUpdatedAt)) / 1000,
  );
  const status = useStatusQuery();
  const recovering = status.data?.recovering;
  const queueHold = status.data?.queue_hold;
  // What a restart waits for is asked only while the queue is held, and an answer kept from an earlier hold is not shown.
  const queue = useQueueQuery(Boolean(queueHold));
  const hosts = useHostsQuery();
  const downHosts = (hosts.data ?? []).filter((host) => host.state === "down" || host.available === false);
  const hostCount = hosts.data ? `${hosts.data.length - downHosts.length}/${hosts.data.length} hosts up` : undefined;
  const config = useConfigQuery(path === "/config");
  const job = path.match(/^\/jobs\/([\w-]+)\/?$/)?.[1];

  if (auth.data?.enabled && !auth.data.authenticated) {
    return <SignInView providers={auth.data.providers ?? []} />;
  }

  return (
    <div className="min-h-screen">
      <header className="sticky top-0 z-40 border-b border-zinc-200 bg-white/80 backdrop-blur dark:border-zinc-800 dark:bg-zinc-950/80">
        <div className="mx-auto flex max-w-7xl flex-wrap items-center gap-x-3 gap-y-2 px-6 py-3 max-sm:gap-x-2 max-sm:px-3 max-sm:py-2 lg:flex-nowrap">
          <AppBrand version={status.data?.version} />
          <AppNav path={path} statsPage={statsPage} />
          <ConnectionStatus
            narrow={narrow}
            hosts={hosts.data}
            downHosts={downHosts}
            isError={jobs.isError}
            errorMessage={jobs.error?.message}
            snapshotAgeSeconds={snapshotAgeSeconds}
          />
          <NeedsDecision jobs={jobList} />
          <QueueHoldButton hold={queueHold} />
          <ConfigLink active={path === "/config"} />
          {auth.data?.enabled && auth.data.authenticated && (
            <button
              type="button"
              title={`Sign out (${auth.data.email ?? auth.data.sub ?? "user"})`}
              onClick={() => logout.mutate()}
              className="inline-flex h-7 items-center gap-1 rounded-md px-2 text-xs text-zinc-500 transition-colors hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-white"
            >
              <LogOut className="size-3.5" />
            </button>
          )}
        </div>
      </header>
      {status.data?.startup_fallback && <p role="status" className="mx-auto max-w-7xl px-4 py-2 text-sm">Runner startup: {status.data.startup_fallback}</p>}
      <ElasticTargets targets={status.data?.elastic_targets} />
      <PeerQueues peers={status.data?.peer_queues} />
      <StealPlaceholders placeholders={status.data?.steal_placeholders} />
      {queueHold && <QueueBanner hold={queueHold} jobs={jobList} drain={queue.data?.queue_hold?.since === queueHold.since ? queue.data.drain : undefined} />}
      <main className="mx-auto max-w-7xl space-y-5 px-6 py-6 max-sm:px-3 max-sm:pb-[calc(1.5rem+env(safe-area-inset-bottom))]">
        {recovering != null && (
          <p role="status" className="rounded-lg border border-amber-300 bg-amber-50 px-4 py-2 text-sm text-amber-900 dark:border-amber-800 dark:bg-amber-950 dark:text-amber-200">
            Recovering: checking {recovering} running {recovering === 1 ? "job" : "jobs"} against Docker. The list is the ledger's and may change; nothing new starts until this is done.
          </p>
        )}
        <AppContent
          path={path}
          statsPage={statsPage}
          job={job}
          jobList={jobList}
          jobsPending={jobs.isPending}
          onJobsChanged={() => void jobs.refetch()}
          hosts={hosts.data}
          hostsPending={hosts.isPending}
          hostsError={hosts.error}
          config={config.data}
          configPending={config.isPending}
          configError={config.error}
          queueHeld={Boolean(queueHold)}
          usage={status.data?.usage}
          version={status.data?.version}
          connectionDetails={path === "/hosts" && <ConnectionDetails hostCount={hostCount} version={status.data?.version} updatedAt={jobs.dataUpdatedAt} />}
        />
      </main>
    </div>
  );
}
