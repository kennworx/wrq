import type { Disk, Host } from "../api/api";

/** Figures shared by the bar and the queue's disk-space reason. */
export function diskFigures(disk: Disk): string {
  const gib = 2 ** 30;
  return `${(disk.free_bytes / gib).toFixed(1)} GiB free of ${(disk.total_bytes / gib).toFixed(0)} GiB · floor ${(disk.floor_bytes / gib).toFixed(0)} GiB${disk.short ? " · short" : ""}`;
}

/** Least free space relative to the floor; a zero floor cannot hold admission. */
export function worstDisk(disks: Disk[]): Disk | undefined {
  return disks.reduce<Disk | undefined>((worst, disk) => {
    const ratio = (d: Disk) => d.floor_bytes > 0 ? d.free_bytes / d.floor_bytes : Infinity;
    return !worst || ratio(disk) < ratio(worst) ? disk : worst;
  }, undefined);
}

export function diskReports(hosts: Host[] | undefined) {
  return (hosts ?? []).flatMap((host) => (host.disk ?? []).map((disk) => ({ host: host.host, disk })));
}
