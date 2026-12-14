# The npm audit findings in the pinned Quint build

> Superseded: the pin is now upstream `informalsystems/quint` `v0.35.0` plus `docker.compose/quint-emit-dir.patch`; this audit covers the earlier fork pin only.

Historical triage of, 2026-11-21, on the previous pin (before ).
The triage changed neither the fork nor the pin. It audited commit
`8a5a1aaa629a1c2859e745947db27544e04d71fa` of `martynovs/quint` (`quint` 0.33.1).
The current image notes are in [QUINT.md](../docker.compose/QUINT.md).

## What was run

A wrq container job (id `eea1fd17ea2044e588efd16d037fb630`) on the Docker host `pve`, in the Quint stage's own
base image (`node:22-bookworm-slim`, digest as in `docker.compose/quint.Dockerfile`; Node 22.23.5, npm 10.9.9): it cloned the
fork, checked out the pin, ran `npm ci` as the image build does, then `npm audit --json`,
`npm audit --omit=dev --json` and `npm ls --all --json`. The advisory database is live, so the counts move
from day to day; today's are the ones below. The lockfile refresh in "What a fix is" was tried on a scratch clone
(`npm audit fix --package-lock-only`) and pushed nowhere.

| | critical | high | moderate | low | total |
| --- | --- | --- | --- | --- | --- |
| `npm audit` (all dependencies) | 2 | 17 | 7 | 4 | **30** |
| `npm audit --omit=dev` (production) | 2 | 3 | 1 | 0 | **6** |
| dev dependencies only (the rest) | 0 | 14 | 6 | 4 | **24** |

## How wrq ran Quint at the audited pin

At the audited pin, a Quint job ran `quint verify <model> --backend tlx --emit-dir <dir> …` (`quint_command` in
`crates/wrq-runner/src/supervisor.rs`) inside the image, with no network. In the fork that path is: parse, typecheck and
flatten the model locally; `compileToTlaplus` starts the **Apalache server** from the checksum-verified distribution baked into the
image (`/opt/wrq/quint-home/apalache-dist-<version>`) on a free local port and talks to it over gRPC
(`@grpc/grpc-js`, `@grpc/proto-loader`, `protobufjs`); the TLA+ text that comes back is written to the emit directory with
`adm-zip` and checked by tlx or TLC, which are not Node.

- The only peer of the gRPC client is that Apalache server, on loopback, from the image. The model's author never speaks gRPC to it.
- `tar` is used only by `downloadAndUnpackApalache`, which runs when the Apalache distribution is missing. The image carries it
  (`just/scripts/quint-dist-check.sh` fails the build otherwise) and a job has no network.
- `lodash` and `immutable` are used all over the parser, type checker and evaluator, on the model's own text.
- The image copies the whole `/src/quint` of the build stage, so its `node_modules` also holds the 24 dev-only packages.
  `quint verify` never loads them: `npm ls --omit=dev` does not contain them. `brace-expansion` and `minimatch` are also
  used at build time by `copyfiles` and `genversion` (`npm run compile`), with fixed patterns from the fork's own `package.json`.

The models come from the project's own repositories, the job has a timeout, a memory limit and no network, and a result is
a verdict, not a service. So a denial of service from a crafted model ends one job (timeout, OOM) and nothing else.

## The six production findings

| Package (installed) | Severity | Advisories | Reachable from `quint verify --backend tlx --emit-dir`? | Fix |
| --- | --- | --- | --- | --- |
| `protobufjs` 7.2.6 | critical | 11: code execution and injection in generated code, `.proto`/descriptor parsing (GHSA-xq3m-2v4x-88gg and ten more), unbounded recursion | Loaded (`protobufjs/ext/descriptor`, and by `proto-loader`). It parses the descriptors and messages that the Apalache server sends over loopback. No model text reaches the parser of schemas: the IR travels as one string field. Not reachable by a model author. | In range: 7.6.6 (lockfile only) |
| `tar` 7.5.13 | critical | 6: decompression and parse DoS, infinite loop, PAX handling (GHSA-23hp-3jrh-7fpw and five more) | Only in the Apalache download, which the image makes unnecessary and the network would refuse. Not reachable. | In range: 7.5.23 (lockfile only) |
| `@grpc/grpc-js` 1.11.1 | high | 4: malformed request or compressed message crash, `getAuthContext`, error text in status | The client side only; the server-side ones do not apply. A malformed compressed reply from Apalache could crash the client: Apalache is the image's own, over loopback. | In range: 1.14.7 (lockfile only) |
| `immutable` 4.3.8 | high | 2: `List` trie overflow, hash-collision DoS in `Map`/`Set` (GHSA-v56q-mh7h-f735, GHSA-xvcm-6775-5m9r) | Reachable in principle: the front end keys `Map`/`Set` by names from the model. Needs crafted names or more than 2³² list elements; the effect is a slow or dead job, ended by its timeout or memory limit. | In range: 4.3.9 (lockfile only) |
| `lodash` 4.17.23 | high | 2: `_.template` injection (GHSA-r5fr-rjxr-66jc), prototype pollution in `_.unset`/`_.omit`/`_.pullAt` (GHSA-f23m-r3pf-42rh) | The fork imports `difference`, `flow`, `chunk`, `times`, `range`, `unzip`, `cloneDeep`, `compact`, `groupBy`, `pickBy`, `values`, `uniqBy`, `uniqWith`, `differenceWith`, `intersectionWith`, `zipWith`, `zip` (found by `rg -n lodash src`). None of the vulnerable functions. Not reachable. | In range: 4.18.1 (lockfile only) |
| `@protobufjs/utf8` 1.1.0 | moderate | 1: overlong UTF-8 decoding (GHSA-q6x5-8v7m-xcrf) | Decodes the server's replies; the JVM does not write overlong sequences. Not reachable in practice. | In range: 1.1.2 (lockfile only) |

## The 24 dev-only findings

None is loaded by `quint verify`; they live in the fork's lint, coverage and test tools. Grouped by the direct dependency that pulls them:

| Pulled by | Packages (severity) | Fix |
| --- | --- | --- |
| `nyc` (coverage) | `@babel/core` (low), `browserslist` (high) | In range (lockfile only): 7.29.13, 4.29.6 |
| `nyc` | `nyc`, `istanbul-lib-processinfo`, `uuid` (moderate) | Major: `nyc@18` |
| `mocha` (tests) | `mocha`, `glob`, `minimatch` (moderate), `serialize-javascript` (high), `diff` (low) | Major: `mocha@12` |
| `eslint-config-recommended` and the ESLint plugins | `eslint`, `eslint-config-esnext`, `-node`, `-react-native`, `eslint-config-recommended`, `file-entry-cache`, `flat-cache`, `flatted`, `tmp` (high), `inquirer`, `external-editor` (low) | Major (npm offers `eslint-config-recommended@4.0.0`, a downgrade): drop or replace the dev dependency |
| `copyfiles`, `genversion`, `mocha` | `brace-expansion` (high) | In range (lockfile only): 1.1.22, 2.1.8 |
| `eslint`, `mocha`, `nyc` | `js-yaml` (high) | In range (lockfile only): 3.15.2, 4.3.2 |
| `@types/node-fetch` | `form-data` (high) | In range (lockfile only): 4.0.6 |

The advisories are DoS, path-traversal or prototype-pollution cases in tools that run on the fork's own sources and, as
shown, never in a wrq job.

## What a fix is

- **Lockfile refresh.** `npm audit fix` in the fork changes only `quint/package-lock.json` (323 insertions, 309 deletions; no
  `package.json` change, no major bump) and brings the count from 30 to 19: **all six production findings and both criticals are gone**,
  and so are five dev-only ones. The 19 left are the major bumps above, in lint, coverage and test tools only. Not tried:
  the fork's test suite, or a Quint job on the refreshed tree; `grpc-js` 1.11 → 1.14 and `protobufjs` 7.2 → 7.6 are the changes
  that could touch the client of the Apalache server.
- **What the owner pays for it.** A new fork commit by the bundle handoff, a new `quint.rev`, which changes the
  engine identity, so no cached Quint verdict is reused across the move (as for the move to `8a5a1aa`), a new `quint-image-tag` and
  an image rebuild, then `just ci test 'test(docker_quint_)'` for the witness and checkpoint cases.
- **Dev dependencies out of the image (no pin move).** After `npm ci`, `npm prune --omit=dev` in the Quint stage of
  `docker.compose/quint.Dockerfile` leaves `/opt/quint` with the production tree only: tried on a clean checkout of the pin, `node_modules`
  shrinks from 220 MB to 35 MB, `dist/` stays (it is built by `prepare` during `npm ci`), `quint --version` prints 0.33.1,
  `quint typecheck` of `docs/quint-throughput/replica.qnt` passes and `dist/src/apalache.js` and `verify.js` load. The image
  would then ship none of the 24 dev-only findings. It changes the image, so a new `quint-image-tag`; the engine identity does not
  change, as it is made of the pins. Not tried: a Quint job on the pruned image.

## Proposal

| Finding | Proposal |
| --- | --- |
| The six production findings, with both criticals | **Fork change, batched.** One lockfile-only commit (`npm audit fix`) in the owner's fork, taken with the next pin move that is needed anyway, so the cache ids change once. None is reachable in how wrq runs Quint, so it is not worth a move of its own; if the owner wants no critical finding in the image, it is also cheap on its own. |
| The 24 dev-only findings | **Accept in the fork** (major bumps of lint, coverage and test tools, no value for wrq). **Remove from the image** with `npm prune --omit=dev`: a wrq change that needs no pin move, proposed as a follow-up. |

Neither is done here.
