// @vitest-environment jsdom
import { afterEach, expect, test } from "vite-plus/test";
import { cleanup, render, screen } from "@testing-library/react";
import { StealPlaceholders } from "../src/components/StealPlaceholders";

afterEach(cleanup);

// r[verify ui.steal-progress]
test("renders nothing when absent or empty", () => {
  const { container } = render(<StealPlaceholders placeholders={undefined} />);
  expect(container.firstChild).toBeNull();
  const { container: empty } = render(<StealPlaceholders placeholders={[]} />);
  expect(empty.firstChild).toBeNull();
});

// r[verify ui.steal-progress]
test("renders project, job, branch, capacity, host, and stage for active placeholders", () => {
  render(
    <StealPlaceholders
      placeholders={[
        {
          placeholder_id: "ph-1",
          peer_id: "peer-abc",
          peer_name: "friend-lab",
          project: "https://github.com/martynovs/wrq",
          job_name: "gate",
          branch: "main",
          kind: "container",
          host: "host1",
          cpus: 4,
          memory_mib: 4096,
          stage: "running",
        },
      ]}
    />,
  );
  const section = screen.getByRole("region", { name: "Steal placeholders" });
  expect(section.textContent).toContain("stealing from friend-lab:");
  expect(section.textContent).toContain("https://github.com/martynovs/wrq / gate");
  expect(section.textContent).toContain("main");
  expect(section.textContent).toContain("4c, 4096 MiB on host1");
  expect(section.textContent).toContain("running");
});
