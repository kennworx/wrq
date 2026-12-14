## Decisions

- Group the same filtered set of finished jobs that feeds `names`, using the source project only for the container key. Host totals are unchanged.
- Calculate each group's numbers from its runs, not from per-name percentiles. Suppress declared and peak memory and their ratio only when serializing the model-check groups; keep the waste figure.
- Use a separate contract row for `overview` so nullable model-check fields do not change the `names` or `sizes` contract.
