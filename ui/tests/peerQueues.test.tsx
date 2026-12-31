// @vitest-environment jsdom
import { afterEach, expect, test } from "vite-plus/test";
import { cleanup, render, screen } from "@testing-library/react";
import { PeerQueues } from "../src/components/PeerQueues";
import type { PeerQueueView } from "../src/api/api";

afterEach(cleanup);

// r[verify ui.peer-views]
test("renders nothing when no peer queues are present", () => {
  const { container } = render(<PeerQueues peers={undefined} />);
  expect(container.firstChild).toBeNull();
  const { container: empty } = render(<PeerQueues peers={[]} />);
  expect(empty.firstChild).toBeNull();
});

// r[verify ui.peer-views]
test("displays fresh and stale peer queues with project, job, and branch names", () => {
  const peers: PeerQueueView[] = [
    {
      peer_id: "peer-a",
      peer_name: "friend-lab",
      stale: false,
      last_fresh_ms: 100_000,
      entries: [
        {
          entry_id: "e1",
          project: "https://github.com/martynovs/wrq",
          job_name: "gate",
          branch: "main",
          kind: "container",
          platform: "linux/amd64",
          cpus: 4,
          memory_mib: 4096,
          timeout_secs: 1800,
          wait_secs: 25,
        },
      ],
    },
    {
      peer_id: "peer-b",
      peer_name: "silent-site",
      stale: true,
      last_fresh_ms: 10_000,
      entries: [],
    },
  ];
  render(<PeerQueues peers={peers} />);
  const section = screen.getByRole("region", { name: "Peer queues" });
  expect(section.textContent).toContain("Peer friend-lab");
  expect(section.textContent).toContain("fresh");
  expect(section.textContent).toContain("https://github.com/martynovs/wrq");
  expect(section.textContent).toContain("gate");
  expect(section.textContent).toContain("main");
  expect(section.textContent).toContain("Peer silent-site");
  expect(section.textContent).toContain("stale");
});
