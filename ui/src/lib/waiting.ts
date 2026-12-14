/** Preserve a non-resource obstacle when the ledger sentence describes other facts. */
export function waitingCause(reason: string | null, text: string, label: string | null = reason): string {
  const kind = reason?.trim().toLowerCase();
  if (!kind || kind === "cpus" || kind === "general cpus" || kind === "memory" || !label || text.toLowerCase().includes(label.toLowerCase())) return text;
  return `${label}; ${text}`;
}
