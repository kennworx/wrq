const runnerName = /^v?(\d+\.\d+\.\d+)-([a-fA-F0-9]{7})(?:-(\d{8}T\d{6}Z))?$/;

/** Extract the 7-character Git commit from a runner version string, if present. */
export function commitOf(version: string): string | undefined {
  return version.match(runnerName)?.[2];
}

/** Parse a compact UTC stamp (`YYYYMMDDTHHMMSSZ`) into Unix milliseconds. */
export function parseUtcStampMs(version: string): number | null {
  const stamp = version.match(runnerName)?.[3];
  if (!stamp) return null;
  const iso = `${stamp.slice(0, 4)}-${stamp.slice(4, 6)}-${stamp.slice(6, 8)}T${stamp.slice(9, 11)}:${stamp.slice(11, 13)}:${stamp.slice(13, 15)}Z`;
  const ms = Date.parse(iso);
  return Number.isNaN(ms) ? null : ms;
}

/** A display label, never a version identity. */
export function shortVersion(full: string): string {
  const match = full.match(runnerName);
  if (match?.[0] !== full) return full;
  return match[3] ? `${match[1]}-${match[2]}-${match[3]}` : `${match[1]}-${match[2]}`;
}

/** Disambiguate distinct builds in one history table, including Replaced references. */
export function historyVersionLabels(versions: string[]): Map<string, string> {
  const groups = new Map<string, string[]>();
  for (const full of new Set(versions)) {
    const label = shortVersion(full);
    const group = groups.get(label) ?? [];
    group.push(full);
    groups.set(label, group);
  }
  const labels = new Map<string, string>();
  for (const [label, group] of groups) {
    for (const full of group) {
      labels.set(full, group.length > 1 ? full : label);
    }
  }
  return labels;
}
