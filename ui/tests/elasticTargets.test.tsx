// @vitest-environment jsdom
import { afterEach, expect, test } from "vite-plus/test";
import { cleanup, render, screen } from "@testing-library/react";
import { ElasticTargets } from "../src/components/ElasticTargets";
import type { ElasticGroupTarget } from "../src/api/generated/apiClient";

afterEach(cleanup);

test("renders nothing when no elastic targets are configured", () => {
  const { container } = render(<ElasticTargets targets={undefined} />);
  expect(container.firstChild).toBeNull();
  const { container: empty } = render(<ElasticTargets targets={[]} />);
  expect(empty.firstChild).toBeNull();
});

test("displays dry-run target size, serving/draining counts, unmet demand, and cap note", () => {
  const targets: ElasticGroupTarget[] = [
    {
      group: "gcp-small",
      serving_hosts: 1,
      draining_hosts: 1,
      desired_hosts: 3,
      min_hosts: 0,
      max_hosts: 4,
      unmet_jobs: 5,
      host_hours_used_today: 2.5,
      max_host_hours_per_day: 24,
      spending_cap_reached: false,
      dry_run: true,
      reason: "unmet_demand",
    },
    {
      group: "gcp-capped",
      serving_hosts: 0,
      draining_hosts: 0,
      desired_hosts: 0,
      min_hosts: 0,
      max_hosts: 2,
      unmet_jobs: 2,
      host_hours_used_today: 12.0,
      max_host_hours_per_day: 12,
      spending_cap_reached: true,
      dry_run: true,
      reason: "spending_cap",
    },
  ];
  render(<ElasticTargets targets={targets} />);
  const section = screen.getByRole("region", { name: "Elastic sizing targets" });
  expect(section.textContent).toContain("gcp-small");
  expect(section.textContent).toContain("dry-run");
  expect(section.textContent).toContain("desired 3/4");
  expect(section.textContent).toContain("serving 1, draining 1");
  expect(section.textContent).toContain("unmet 5");
  expect(section.textContent).toContain("2.5/24h");
  expect(section.textContent).toContain("unmet_demand");
  expect(section.textContent).toContain("gcp-capped");
  expect(section.textContent).toContain("(cap reached)");
});
