## ADDED Requirements

### Requirement: Deploy checks migration load and cooperative handover

Before publishing a live deploy, the deploy SHALL print the running and candidate ledger schemas, the host's one-minute load and the configured `deploy_max_load` (default 20). It SHALL refuse a schema increase above that load, or a live switch without affirmative handover support from both the running service and its launcher, unless `--force` is explicit. The deploy SHALL NOT hold the queue automatically.

#### Scenario: A busy host would have to migrate

- **WHEN** the candidate's ledger schema exceeds the running schema and host load exceeds `deploy_max_load`
- **THEN** the deploy refuses before publishing or reloading unless forced

#### Scenario: A busy host need not migrate

- **WHEN** the schemas match and both the service and launcher support cooperative handover
- **THEN** high load alone does not prevent a live deploy

#### Scenario: Handover is not established

- **WHEN** either the running service or the launcher does not affirm handover support
- **THEN** the deploy refuses live reload and names the unit restart step unless forced

### Requirement: Deploy ends with one switch verdict

After requesting reload, the deploy SHALL use evidence for the placed version to end with one verdict, and SHALL succeed only on confirmed readiness.

#### Scenario: The placed version becomes ready

- **WHEN** the placed version answers and reports service up without recovery in progress
- **THEN** the deploy prints `now running <v>` and exits zero

#### Scenario: The switch fails or the deploy gives up waiting

- **WHEN** the switch is refused or given up, progress stalls, or the deploy deadline expires without readiness or recent progress
- **THEN** the deploy prints `given up: <reason>; running <old>` with the observed running version or an explicit unconfirmed status and exits nonzero

#### Scenario: Startup is progressing at the deploy deadline

- **WHEN** the deploy deadline expires with recent progress for the placed version
- **THEN** the deploy prints `still starting: step <x> <n>/<m>, progressing`, with counts when known, names how to watch, and exits nonzero
