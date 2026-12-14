## 1. Deploy

- [x] The verb `version` answers `runner_version`; `GET /api/status` carries `version`; `wrq version --runner` prints it.
- [x] The page shows the version; the page of the running version is served from `versions/<version>/ui`.
- [x] `just runner-deploy`: build, place with manifest, reload, wait; a refused or unswitched version is removed; tested with a fake Docker and a fake client.
- [x] The operator guide, the glossary and the API note.
