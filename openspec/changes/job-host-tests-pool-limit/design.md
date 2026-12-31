## Decision

The existing limit-mode compose override gives each container the pool cpuset and the declared CPU quota, reduced by a lower service cap. We retain the per-container quota for sidecars: measured-demand admission will account for all containers, whereas today admission counts the job declaration once. The owner applies the example's configuration to the job host separately; running jobs are not moved by this change.
