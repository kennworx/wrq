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

Use a Docker repository name without a registry or tag. The Dockerfile path and the build
context are relative to the job tree root. In the Compose file, give the main service an
`image:` (for example `localhost/veil-checker:placeholder`) or a `build:` so Compose can
resolve it. wrq uses the declared image instead of either, and leaves sidecars unchanged.
With `tools = false` the foreign image supplies its own tools; it does not need `wrq-tools-install`.

## Use wrq's tools in a foreign image

Set `tools = true` in the job declaration. For a declared image without the bundled scripts,
wrq mounts its own version of `wrq-tools-exec`, `wrq-tools-install` and `wrq-tools-env`
read-only at `/opt/wrq/bin` on the main service. The existing `wrq-tools` volume still
mounts at `/opt/wrq/tools`. Explicitly set the main service's entrypoint and command:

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
Use the same [namespace selection](tools-volume-isolation.md) as in the generic image.
The foreign image needs `bash`, `coreutils` (including `realpath -m` and `du -sb --exclude`),
`jq`, `flock`, `curl`, `mise`, `awk`, `grep`, `find`, `/bin/sh`
and `/usr/bin/env`. The runner checks the exact image before starting the service and
refuses with the missing prerequisite named. Images built `FROM` wrq's generic job image
keep their bundled scripts and existing entry; that is still the simpler route.
The `tools = true` and prerequisite check above apply to container jobs.

wrq derives the version from the Dockerfile bytes (including `ARG` defaults) and each
literal local `COPY` or `ADD` source, including instructions declared as `ONBUILD`
triggers in the Dockerfile, with directory contents hashed in stable order. Shell and
JSON forms, line continuations, `--chown` and `--chmod` are supported. wrq rejects local
globs, variable expansions, heredocs and direct symlink paths. From the uploaded context,
wrq omits the root `.dockerignore` and `.containerignore` and the selected Dockerfile's
`.dockerignore` companion, so the builder cannot filter the upload again. These control
files are excluded from directory fingerprints and cannot be named as local sources. `COPY --from` contributes the Dockerfile text, not bytes from another image;
local inputs to earlier stages are still counted. A remote `ADD` URL contributes only its
text: **remote bytes are not versioned**. To refresh a version when those bytes change,
bump a literal `ARG` default or change a copied file.

The selected host reuses `localhost/<name>:<version>` if present. Otherwise, jobs needing
that version share one image build, just as jobs with identical Compose `build:` inputs do.
The build runs before admission: the job stays Queued with the reason `building image`,
holds no CPUs or memory of its own, and does not spend any of its job timeout.

The build uses the host's `[build] cpus` and `memory` (defaults: 4 CPUs and 8 GiB).
**A build is never stopped by a timer.** After a minute without output, the waiting reason
adds `no output for N`; ask an operator to drop a stuck build. Cancelling a
waiting job does not stop the build; the next job with the same key can use its result.

`wrq wait` prints live lines prefixed `build:` before the job's output. The job page
shows the same lines in **Image build log**, under the job log's retention. A failed
build ends all its waiting jobs with `image build failed:` and the last 50 available
build lines in the job log. The failure on the page links to the retained build log.

The image build log is not redacted. It is shown with the job and shared by every job
with the same build key, including for Compose `build:` images. Never pass a secret as
a build argument, interpolate it into a build, or print it from a Dockerfile. Pass secrets
at runtime instead, through the job's runtime environment or a file mounted into the
running container.

After a new build, wrq publishes `localhost/<name>:current` on that host if the tag is
absent, or if its current image has `wrq.managed=true` and `wrq.alias.project` matches the
submitting repository. The client derives the identity from the Git origin's host and full
repository path, not its display name. A submission without that identity builds only the
version. Cache hits do not move the alias. `wrq-job` is reserved for the generic job image.
The client-supplied identity guards against accidental collisions between cooperating clients;
it does not authenticate clients or stop deliberate impersonation.

Forgejo workflows name the alias as their container image after the project has published it.
The workflow reference is not declared to wrq. If the alias is manual, belongs to another
repository, or lacks an owner label, wrq leaves it alone. The warning appears in the build
log and the submitting job's diagnostic. The versioned image is still usable. Choose a different image name rather than
relying on an alias you do not own.
