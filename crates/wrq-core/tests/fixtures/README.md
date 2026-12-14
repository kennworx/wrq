# Fixtures

`ruex-ci.yml` and `ruex-db.yml` are ruex's `docker.compose/ci.yml` and `docker.compose/db.yml`, copied
unchanged from `sergey/ruex` on `main` at commit `8333a4f4c8a747666d90e6c55361d0998c6df0e4`
(`ci.yml` last changed in `6dab853383a0774f80dad83d830d8814d75f456d`, `db.yml` in
`daccc9dcb1eb8d3b19053fc231a2dfe4bed43cb7`). The tests read them as the real compose files a wrq job
has to work with: `job`, the database `db` it extends from `db.yml`, `job-pg`, and the privileged
`job-dtest`. To refresh them, copy the files from ruex and put the new commit here.
