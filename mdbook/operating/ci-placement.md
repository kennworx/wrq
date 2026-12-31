# Pool-wide CI placement

For integrations that use a stored registration, placement depends on where
the registration lives. See [Place jobs with a runner registration](pool-operator.md#place-jobs-with-a-runner-registration)
for setup.

## Inline registration

#### `ci.pool-placement`

The manager sends the saved registration and optional PEM certificate to the selected runner. Any eligible static or elastic host can run the job without a local copy of either file.

#### `ci.registration-snapshot`

The manager saves the registration beside the inputs in a mode-`0600` file, not in the ledger. After restart it reloads that snapshot for the start request.

#### `ci.registration-files`

The runner writes private registration and config files for the attempt without overwriting an existing registration. It rejects malformed registration data before starting a container.

#### `ci.registration-redaction`

Registration secrets must not appear in debug output, launch errors or container engine command arguments.

#### `ci.placement-ca`

The runner writes the public PEM certificate as a readable `ca.crt` in the placement directory. It rejects attempt IDs that would escape that directory.

#### `ci.registration-cleanup`

After copying a config that contains a registration token into the one-job container, wrq removes the temporary host copy.

The manager prunes the snapshot with the inputs. The runner removes temporary
placement files on exit or failure.

## Runner-local registration

#### `ci.named-registration`

With `registration_secret`, the start request carries a secret name, not a path or credential. The selected runner rejects paths and resolves the name in its secrets directory.

#### `ci.registration-refusal`

A missing or non-regular named registration prevents container startup. The error identifies the secret by name.

#### `ci.settings-pin`

A registration tied to a local file pins the job to its settings host. A named registration allows placement elsewhere on the same platform unless a local CA file or custom engine socket still requires that host.
