# Declare a job's base image

Add an image declaration and reference it from a container job in `.wrq.toml`:

```toml
[images.veil-checker]
dockerfile = "docker.compose/veil.Dockerfile"

[jobs.check]
kind = "container"
compose = "docker.compose/check.yml"
service = "job"
cpus = 4
memory = "8GiB"
timeout = "30m"
image = "veil-checker"
tools = false
```

#### `jobs.image-declaration`

A declared image needs a Docker repository name without a registry or tag and a Dockerfile relative to the job tree root. `wrq-job` is reserved for the generic job image.

The job tree root is the build context. In the Compose file, give the main service an
`image:` (for example `ghcr.io/martynovs/wrq-job:current`) or a `build:` so Compose can
resolve it. With `tools = false` the foreign image supplies its own tools; it does not need `wrq-tools-install`.

#### `jobs.image-service`

wrq starts the main service with the declared image version instead of its Compose `image:` or `build:` and leaves sidecar images unchanged.

## Use wrq's tools in a foreign image

#### `jobs.image-tools`

With `tools = true`, the runner checks the exact declared image before startup and names any missing prerequisite on refusal. If the image lacks bundled scripts, wrq mounts `wrq-tools-exec`, `wrq-tools-install` and `wrq-tools-env` read-only at `/opt/wrq/bin` on the main service.

The existing `wrq-tools` volume still mounts at `/opt/wrq/tools`. Explicitly set the main service's entrypoint and command:

```yaml
entrypoint: [/opt/wrq/bin/wrq-tools-exec]
command: [bash, -ec, '/opt/wrq/bin/wrq-tools-install; mise exec -- cargo --version']
working_dir: /work
environment:
  WRQ_TOOLS_PROJECT: my-project
  MISE_TRUSTED_CONFIG_PATHS: /work
```

Here `/work` is the trusted checkout containing `mise.toml` and `mise.lock`. Scope
`MISE_TRUSTED_CONFIG_PATHS` to that checkout, or trust the config in the image before
entry: the wrapper checks mise configuration before it runs the command.
Use the same [namespace selection](../operating/tools-volume-isolation.md) as in the generic image.
The foreign image needs `bash`, `coreutils` (including `realpath -m` and `du -sb --exclude`),
`jq`, `flock`, `curl`, `mise`, `awk`, `grep`, `find`, `/bin/sh`
and `/usr/bin/env`. Images built `FROM` wrq's generic job image
keep their bundled scripts and existing entry; that is still the simpler route.
The `tools = true` and prerequisite check above apply to container jobs.

## Version inputs

#### `jobs.image-version`

wrq derives the version from Dockerfile bytes (including `ARG` defaults) and literal local `COPY` and `ADD` sources, including `ONBUILD` triggers. It hashes directory contents in stable order.

#### `jobs.image-sources`

wrq accepts shell and JSON forms, line continuations, `--chown` and `--chmod`. It rejects local globs, variable expansions, heredocs and direct symlink paths.

#### `jobs.image-ignore`

From the uploaded context,
wrq omits the root `.dockerignore` and `.containerignore` and the selected Dockerfile's
`.dockerignore` companion, so the builder cannot filter the upload again. These control
files are excluded from directory fingerprints and cannot be named as local sources.

`COPY --from` contributes the Dockerfile text, not bytes from another image;
local inputs to earlier stages are still counted. A remote `ADD` URL contributes only its
text: **remote bytes are not versioned**. To refresh a version when those bytes change,
bump a literal `ARG` default or change a copied file.

## Waiting for a build

#### `jobs.image-build`

The host reuses a cached image with the same name and version. Otherwise, requests with the same build key share one build, even if a waiting job is cancelled. This also applies to identical Compose `build:` inputs.

#### `jobs.image-quota`

In a pool, the manager saves the selected host before asking it to check or build images. Only that host builds and starts the job. A change in load does not move it. If the host loses contact, drains or no longer accepts the job, the manager can select a replacement.

Builds use the host's `[build] cpus` and `memory` (defaults: 4 CPUs and 8 GiB). Jobs waiting for a build remain queued before admission, without using their own CPUs, memory or timeout.

#### `jobs.image-idle`

After a minute without output the `building image` waiting reason adds `no output for N`.

**A build is never stopped by a timer.** Ask an operator to drop a stuck build.

#### `jobs.image-log`

Each waiting job receives live lines from the shared build with the `build:` prefix before its own attempt output.

`wrq wait` prints these lines. The job page shows them in **Image build log**, under the job log's retention.

#### `jobs.image-failure`

A failed build ends all its waiting jobs with `image build failed:` and the last 50 available build lines in the job log.

The failure on the page links to the retained build log.

The image build log is not redacted. It is shown with the job and shared by every job
with the same build key, including for Compose `build:` images. Never pass a secret as
a build argument, interpolate it into a build, or print it from a Dockerfile. Pass secrets
at runtime instead, through the job's runtime environment or a file mounted into the
running container.

## Publishing the current alias

#### `jobs.image-alias`

Only a new build with a repository identity can update `current` on that host. The tag must be absent or point to an image with `wrq.managed=true` and a matching `wrq.alias.project`. Cache hits do not move it.

The client derives the identity from the Git origin's host and full
repository path, not its display name. A submission without that identity builds only the version.
The client-supplied identity guards against accidental collisions between cooperating clients;
it does not authenticate clients or stop deliberate impersonation.

CI workflows can use the alias as their container image after the project has published it.
The workflow reference is not declared to wrq. If the alias is manual, belongs to another
repository, or lacks an owner label, wrq leaves it alone. The warning appears in the build
log and the submitting job's diagnostic. The versioned image is still usable. Choose a different image name rather than
relying on an alias you do not own.
