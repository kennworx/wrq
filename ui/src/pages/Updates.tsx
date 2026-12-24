import { useEffect, useRef, useState } from "react";
import { type FleetHostVersion, type UpdateBuild, type UpdateRecord } from "../api/api";
import { useUpdateCommandMutation, useUpdateProgressQuery, useUpdatesQuery } from "../api/queries";
import { dur } from "../lib/format";
import { Badge, Button, Card, Muted, Table, Td } from "../components/primitives";
import { commitOf, historyVersionLabels, parseUtcStampMs, shortVersion } from "../lib/version";

const date = (ms?: number | null) => ms == null ? "Unknown" : new Date(ms).toLocaleString();
const duration = (ms?: number | null) => ms == null ? "Unknown" : dur(ms / 1000);
const elapsed = (start?: number | null, end?: number | null) => start == null || end == null ? null : Math.max(0, end - start);
const sameCommit = (versionCommit: string | undefined, fullCommit: string | undefined) =>
  Boolean(versionCommit && fullCommit && fullCommit.toLowerCase().startsWith(versionCommit.toLowerCase()));
const activeBuild = (build: UpdateBuild) => ["pending", "Queued", "Running", "Stopping", "Ended", "passed"].includes(build.state);
const commitClass = "font-mono text-xs break-all";
const bodyClass = "space-y-3 p-4 text-sm";

export function Updates() {
  const status = useUpdatesQuery();
  const { data } = status;
  const [requested, setRequested] = useState<string>();
  const [appliedRequest, setAppliedRequest] = useState<string>();
  const attempted = useRef<string | undefined>(undefined);
  const command = useUpdateCommandMutation((reply, input) => {
    if (input.verb === "build") setRequested(reply.version);
    if (input.verb === "apply") setAppliedRequest(input.version);
  });
  // The read contract is also used by `wrq update status`. Treat unrecognized text as informational.
  const head = data?.check?.match(/^newer: ([a-f0-9]{40}), gate (green|red|pending|unknown)$/);
  const headCommit = head?.[1];
  const current = data?.history.find((record) => record.version === data.current);
  const saved = headCommit && data?.history.find((record) => record.commit === headCommit &&
    record.applied_outcome === "never_applied" && record.schema_changing != null);
  // A fresh check can move on from this tab's earlier build without applying it.
  const requestedForHead = requested && sameCommit(commitOf(requested), headCommit) ? requested : undefined;
  const version = requestedForHead ?? (saved || undefined)?.version;
  const progress = useUpdateProgressQuery(version);
  const tracked = progress.data?.version === version ? progress.data : undefined;
  const staged = tracked?.state === "staged" ? tracked : undefined;
  const mutate = command.mutate;
  const busy = command.isPending || status.isError;
  useEffect(() => {
    if (!busy && requestedForHead && staged?.version === requestedForHead && appliedRequest !== requestedForHead &&
        !progress.isError && staged.schema_changing === false && attempted.current !== requestedForHead) {
      attempted.current = requestedForHead;
      mutate({ verb: "apply", version: requestedForHead });
    }
  }, [appliedRequest, busy, mutate, progress.isError, requestedForHead, staged]);

  if (!data) return <p role={status.isError ? "alert" : "status"}>{status.isError ? `Could not load updates: ${status.error.message}` : "Loading updates…"}</p>;
  const builds = data.builds.filter(activeBuild);
  if (!builds.length && data.latest_failed_build?.state === "failed") builds.push(data.latest_failed_build);
  const schema = staged?.schema_changing;
  const headSchema = staged && sameCommit(commitOf(staged.version), headCommit) ? schema : undefined;
  const configured = data.configured !== false;
  const waitingForBuild = Boolean(requestedForHead && !tracked && !progress.isError);
  const canBuild = configured && !busy && !waitingForBuild && head?.[2] === "green" && !builds.some(activeBuild) && !(tracked && activeBuild(tracked));
  const canApply = staged && schema != null && !busy && !progress.isError && staged.version !== appliedRequest;
  const builtMs = current?.build_finished_ms ?? data.current_built_ms ?? parseUtcStampMs(data.current);

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h1 className="text-xl font-semibold">Runner updates</h1>
        <div className="flex flex-wrap items-center gap-2">
          <Badge tone={data.autoupdate ? "good" : "neutral"} dot>Autoupdate {data.autoupdate ? "on" : "off"}</Badge>
          {data.restart ? (
            data.restart.state === "draining" && (
              <Button disabled={busy} onClick={() => mutate({ verb: "cancel-restart" })}>Cancel restart</Button>
            )
          ) : (
            <Button disabled={busy} onClick={() => mutate({ verb: "restart" })}>Restart</Button>
          )}
        </div>
      </div>
      {data.restart && (
        <Card title="Graceful restart" actions={<Badge tone="warn" dot>{data.restart.state === "restarting" ? "Restarting" : "Draining"}</Badge>}>
          <div className={bodyClass} role="status">
            <p>
              {data.restart.state === "restarting"
                ? `Restarting fleet (${data.restart.reason})…`
                : `Queue held (${data.restart.reason}). Waiting for ${data.restart.running_jobs} running ${data.restart.running_jobs === 1 ? "job" : "jobs"} to finish before restarting.`}
            </p>
          </div>
        </Card>
      )}
      {data.autoupdate_status && <p className="text-sm">Autoupdate: {data.autoupdate_status}</p>}
      {status.isError && <p role="alert" className="text-sm">Could not refresh updates: {status.error.message}</p>}
      <div className="grid gap-4 lg:grid-cols-2">
        <Card title="Current version"><div className={bodyClass}>
          <p className={commitClass} title={data.current}>{shortVersion(data.current)}</p>
          <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-2">
            <dt>Commit</dt><dd className={commitClass}>{current?.commit ?? commitOf(data.current) ?? "Unknown"}</dd>
            <dt>Built at</dt><dd>{date(builtMs)}</dd>
            <dt>Running for</dt><dd>{duration(data.running_ms)}</dd>
          </dl>
        </div></Card>
        <Card title="New version" actions={data.held && <Badge tone="warn" dot>Held</Badge>}><div className={bodyClass}>
          {head ? <>
            <p className={commitClass}>{head[1]}</p>
            <div className="flex flex-wrap gap-2">
              <Badge tone={head[2] === "green" ? "good" : head[2] === "red" ? "bad" : "warn"}>Gate: {head[2]}</Badge>
              <Badge tone={headSchema === true ? "warn" : "neutral"}>{headSchema === true ? "Schema change" : headSchema === false ? "Same schema" : "Schema not yet verified"}</Badge>
            </div>
          </> : !configured ? <p>Runner updates are not configured.</p> : data.check === "up to date" ? <p>Nothing newer.</p> : data.check?.startsWith("check failed: ") ? <div><Badge tone="bad">Check failed</Badge><p className="mt-2 break-words">{data.check.slice(14)}</p></div> : <p>{data.check ?? "No check has run yet."}</p>}
          {data.held && <Muted>Scheduled checks are held. Manual checks and updates are still available.</Muted>}
          {staged && schema === true && staged.version !== appliedRequest && <div className="space-y-1" role="status">
            <p className="font-medium">Confirm the ledger schema change</p>
            <p className={commitClass} title={staged.version}>{shortVersion(staged.version)}</p>
            <Muted>Applying this version may prevent rollback to the current runner. The runner takes a ledger backup before applying.</Muted>
          </div>}
          <div className="flex flex-wrap gap-2">
            <Button disabled={busy || !configured} onClick={() => mutate({ verb: "check" })}>Check now</Button>
            <Button disabled={busy || !configured} onClick={() => mutate({ verb: data.held ? "unhold" : "hold" })}>{data.held ? "Unhold" : "Hold"}</Button>
            {staged && staged.version !== appliedRequest ? <Button active disabled={!canApply} onClick={() => mutate({ verb: "apply", version: staged.version, ...(schema ? { confirm_schema: true } : {}) })}>{schema ? "Confirm and apply" : "Apply staged version"}</Button> : <Button active disabled={!canBuild || Boolean(appliedRequest && staged)} onClick={() => { if (headCommit) mutate({ verb: "build", expected_commit: headCommit }); }}>Update</Button>}
          </div>
          {waitingForBuild && <Muted>Waiting for build status…</Muted>}
          {command.isPending && <p role="status">Sending {command.variables.verb} request…</p>}
          {command.isError && <p role="alert" className="break-words text-red-700 dark:text-red-300">{command.error.message}</p>}
          {command.isSuccess && command.variables.verb !== "check" && <p role="status">{command.data.message}</p>}
          {progress.isError && <p role="alert">Could not read build status: {progress.error.message}</p>}
          {tracked?.state === "failed" && !data.history.some((record) => record.version === tracked.version && record.build_failure) && !data.latest_failed_build && !builds.length && tracked.detail && <p role="alert">Build failed: {tracked.detail}</p>}
          {tracked && ["unknown", "recorded", "superseded"].includes(tracked.state) && requested === tracked.version && <Muted>This build is no longer pending or staged. See History for its outcome.</Muted>}
        </div></Card>
      </div>
      {!!data.hosts?.length && <Fleet hosts={data.hosts} current={data.current} />}
      {!!builds.length && <Card title="Build status">{builds.map((build) => <div className={bodyClass} key={build.version}>
        <div className="flex flex-wrap items-center gap-2">
          <Badge tone={build.state === "failed" ? "bad" : "info"}>{build.state === "passed" || build.state === "Ended" ? "Publishing result" : build.state === "failed" ? "Build failed" : build.state}</Badge>
          <span className={commitClass} title={build.version}>{shortVersion(build.version)}</span>
        </div>
        <Muted>Elapsed: {duration(build.elapsed_ms)}</Muted>
        {build.detail && <p className="break-words">{build.detail}</p>}
        {build.has_job && <a className="font-medium text-indigo-700 underline dark:text-indigo-300" href={`/jobs/${encodeURIComponent(build.job_id)}#log-scroller`}>Build log</a>}
      </div>)}</Card>}
      <History records={data.history} current={data.current} uptime={data.running_ms} />
    </div>
  );
}

const fleetHead = ["Host", "Role", "Version", "Status"];

function Fleet({ hosts, current }: { hosts: FleetHostVersion[]; current: string }) {
  return <Card title="Fleet" count={hosts.length}>
    <Table head={fleetHead}>
      {hosts.map((host) => {
        const mismatch = Boolean(host.version && host.version !== current);
        return <tr key={`${host.role}:${host.host}`}>
          <Td className="font-mono text-xs">{host.host}</Td>
          <Td>{host.role === "coordinator" ? "Coordinator" : "Runner"}</Td>
          <Td>
            <div className="flex flex-wrap items-center gap-2">
              <span className={commitClass} title={host.version ?? undefined}>{host.version ? shortVersion(host.version) : "Unknown"}</span>
              {mismatch && <Badge tone="warn">Mismatch</Badge>}
            </div>
          </Td>
          <Td><Badge tone={host.available ? "good" : "bad"} dot>{host.available ? "Up" : "Down"}</Badge></Td>
        </tr>;
      })}
    </Table>
  </Card>;
}

const historyHead = ["Version / commit", "Triggered by", "Built / duration", "Applied / ran for", "Outcome", "Replaced"];

function History({ records, current, uptime }: { records: UpdateRecord[]; current: string; uptime?: number }) {
  const labels = historyVersionLabels(records.flatMap(({ version, replaces }) => replaces ? [version, replaces] : [version]));
  return <Card title="History" count={records.length}>
    {records.length ? <div className="max-md:[&_thead]:sr-only max-md:[&_table]:block max-md:[&_tbody]:block max-md:[&_tr]:grid max-md:[&_tr]:grid-cols-2 max-md:[&_tr]:border-b max-md:[&_tr]:border-zinc-200 max-md:dark:[&_tr]:border-zinc-800 max-md:[&_td]:block max-md:[&_td]:whitespace-normal"><Table head={historyHead}>
      {records.map((record) => {
        const outcome = record.applied_outcome;
        const rolledBack = typeof outcome === "object" ? outcome.rolled_back : null;
        const label = rolledBack != null ? "Rolled back" : outcome === "applied" ? "Applied" : outcome === "never_applied" ? "Never applied" : "Unknown";
        const cells = [
          <><span className={commitClass} title={record.version}>{labels.get(record.version)}</span><Muted className="font-mono">{record.commit?.slice(0, 12) ?? "Unknown commit"}</Muted></>,
          ({ person: "Person", api: "API", autoupdate: "Autoupdate" } as Record<string, string>)[record.trigger ?? ""] ?? "Unknown",
          <>{date(record.build_finished_ms)}<Muted>{duration(elapsed(record.build_started_ms, record.build_finished_ms))}</Muted></>,
          <>{date(record.applied_ms)}<Muted>{duration(record.version === current && record.applied_ms != null && record.ended_ms == null ? uptime : elapsed(record.applied_ms, record.ended_ms))}</Muted></>,
          <><Badge tone={rolledBack != null ? "bad" : outcome === "applied" ? "good" : "neutral"}>{label}</Badge>{(rolledBack ?? record.apply_failure ?? record.build_failure) && <Muted className="mt-1 max-w-64 whitespace-normal">{rolledBack ?? record.apply_failure ?? record.build_failure}</Muted>}</>,
          record.replaces ? <span title={record.replaces} className={commitClass}>{labels.get(record.replaces)}</span> : "—",
        ];
        return <tr key={record.version}>{cells.map((cell, i) => <Td key={historyHead[i]}><Muted className="mb-1 md:hidden">{historyHead[i]}</Muted>{cell}</Td>)}</tr>;
      })}
    </Table></div> : <p className={bodyClass}>No versions recorded yet.</p>}
  </Card>;
}
