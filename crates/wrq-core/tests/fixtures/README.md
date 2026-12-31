# Fixtures

The tests load `demo-ci.yml` and `demo-db.yml` as `docker.compose/ci.yml` and
`docker.compose/db.yml`. Keep the files together: the CI file extends `db`
from the sibling file and defines `job`, `job-pg` and the privileged `job-dtest`.
The `DEMO_CI_*` variables exercise Compose interpolation from the job environment.
