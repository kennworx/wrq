# Architecture

> Explore the [interactive LikeC4 viewer](../c4/) directly in the browser (or run `just architecture ui` locally).

`wrq` separates global scheduling and durable state (the **manager**, `wrq-manager`), pure scheduling/policy logic (`wrq-core`), host-local container execution (`wrq-runner`), generated wire contracts (`wrq-api`), and user/agent interfaces (`wrq-cli` + React Web UI).

The model lives in [architecture/wrq.c4](https://github.com/martynovs/wrq/blob/main/architecture/wrq.c4) (LikeC4). Each container and component declares the requirement IDs it owns in `metadata { requirements [...] }`. Because `anchr.toml` includes `"architecture/**/*.c4"` in `sources`, `anchr` parses that file directly with `tree-sitter-likec4`, renders `owner:` on every requirement card in this book, and fails `anchr check` if the `.c4` model ever references a missing or renamed requirement.

## System design

- **Hosts and the pool.** A pool is a configured list of any number of hosts, each with its own `wrq-runner`, CPU layout, memory, platform, and allowed job kinds. A smaller host can be limited to container jobs.
- **Manager.** One manager (`wrq-manager`) holds the global queue, the ledger of what each host has free, and durable results. It normally chooses the least-loaded host that fits the job’s kind, platform, and capacity needs. For a container job, it prefers an eligible host that holds all declared persistent volumes if its load is within `volume_margin` of the lowest eligible load. Runners execute and report. Clients talk to the manager.
- **Cooperation, not enforcement.** wrq is the documented path; it does not wrap or block the container engine daemon.

See [placement policy](../operating/scheduling.md#multi-host-placement), [client transport](../using/cli-commands.md#connection-and-fallback), [runner transport](../operating/mgr-and-runners.md#transport-modes), and [persistent state](../operating/state-and-restarts.md).

## System Context

<!-- generated:begin architecture-index -->
```mermaid
---
title: "System Context"
---
graph LR
  Developer@{ shape: rectangle, label: "Developer / Agent" }
  Operator@{ shape: rectangle, label: "Operator" }
  Wrq@{ shape: rectangle, label: "wrq" }
  Forges@{ shape: rectangle, label: "Git Forges" }
  Engine@{ shape: rectangle, label: "Container Engine" }
  Iroh_relay@{ shape: rectangle, label: "Iroh Relay" }
  Peer_site@{ shape: rectangle, label: "Peer Site (Remote Manager)" }
  Developer -- "`submits jobs & monitors queue`" --> Wrq
  Operator -- "`manages pool, hosts & controls`" --> Wrq
  Wrq -- "`polls waiting CI jobs`" --> Forges
  Wrq -- "`runs containers, images,
leases & telemetry`" --> Engine
  Wrq -. "`NAT traversal &
hole-punching (iroh)`" .-> Iroh_relay
  Wrq -. "`work stealing & SHA-256 blobs
(iroh wrq/peer/1 & peer-blob/1)`" .-> Peer_site
  classDef primary fill:#3b82f6,stroke:#2563eb,color:#eff6ff
  class Developer,Operator,Wrq,Forges,Engine,Iroh_relay,Peer_site primary
  linkStyle 0,1,2,3 stroke:#8D8D8D
  linkStyle 4,5 stroke:#8D8D8D,stroke-dasharray:8 4
```
<!-- generated:end architecture-index -->

## Containers

<!-- generated:begin architecture-containers -->
```mermaid
---
title: "wrq Containers"
---
graph LR
  Developer@{ shape: rectangle, label: "Developer / Agent" }
  Operator@{ shape: rectangle, label: "Operator" }
  subgraph Wrq["`wrq`"]
    Wrq.Cli@{ shape: rectangle, label: "wrq-cli" }
    Wrq.Web_ui@{ shape: rectangle, label: "Web UI" }
    Wrq.Manager@{ shape: rectangle, label: "Manager (wrq-manager)" }
    Wrq.Api@{ shape: rectangle, label: "wrq-api" }
    Wrq.Core@{ shape: rectangle, label: "wrq-core" }
    Wrq.Runner@{ shape: rectangle, label: "wrq-runner" }
    Wrq.Store@{ shape: cylinder, label: "Durable Store" }
    Wrq.Metrics@{ shape: cylinder, label: "Metric Store" }
    Wrq.Watchdog@{ shape: rectangle, label: "wrq-watchdog" }
  end
  Forges@{ shape: rectangle, label: "Git Forges" }
  Peer_site@{ shape: rectangle, label: "Peer Site (Remote Manager)" }
  Iroh_relay@{ shape: rectangle, label: "Iroh Relay" }
  Engine@{ shape: rectangle, label: "Container Engine" }
  Developer -- "`runs jobs / queries status`" --> Wrq.Cli
  Developer -- "`monitors queue & logs`" --> Wrq.Web_ui
  Operator -- "`deploys & inspects pool`" --> Wrq.Cli
  Operator -- "`manages hosts & controls`" --> Wrq.Web_ui
  Wrq.Cli -- "`uses generated client`" --> Wrq.Api
  Wrq.Cli -- "`HTTP /api/v1`" --> Wrq.Manager
  Wrq.Web_ui -- "`HTTP /api/v1`" --> Wrq.Manager
  Wrq.Manager -- "`serves generated routes`" --> Wrq.Api
  Wrq.Manager -- "`evaluates ledger & policies`" --> Wrq.Core
  Wrq.Manager -- "`dispatches attempts,
leases & sweep keys`" --> Wrq.Runner
  Wrq.Manager -- "`persists queue & ledger`" --> Wrq.Store
  Wrq.Manager -- "`reads profiles & writes samples`" --> Wrq.Metrics
  Wrq.Runner -. "`outbound QUIC/iroh
(wrq/runner/1) & telemetry`" .-> Wrq.Manager
  Wrq.Runner -- "`writes placement lease deadlines`" --> Wrq.Watchdog
  Wrq.Manager -- "`polls waiting CI jobs`" --> Forges
  Wrq.Manager -. "`NAT traversal (manager
iroh endpoint)`" .-> Iroh_relay
  Wrq.Manager -. "`work stealing & blobs
(wrq/peer/1 & peer-blob/1)`" .-> Peer_site
  Wrq.Runner -- "`runs containers,
images & telemetry`" --> Engine
  Wrq.Runner -. "`NAT traversal
(remote/cloud runners)`" .-> Iroh_relay
  Wrq.Watchdog -- "`stops expired containers
& records stop proof`" --> Engine
  classDef primary fill:#3b82f6,stroke:#2563eb,color:#eff6ff
  class Developer,Operator,Wrq.Cli,Wrq.Web_ui,Wrq.Manager,Wrq.Api,Wrq.Core,Wrq.Runner,Wrq.Store,Wrq.Metrics,Forges,Peer_site,Wrq.Watchdog,Iroh_relay,Engine primary
  linkStyle 0,1,2,3,4,5,6,7,8,9,10,11,13,14,17,19 stroke:#8D8D8D
  linkStyle 12,15,16,18 stroke:#8D8D8D,stroke-dasharray:8 4
```
<!-- generated:end architecture-containers -->

## Manager, Runner & Peer Networking

<!-- generated:begin architecture-networking -->
```mermaid
---
title: "Manager, Runner & Peer Networking"
---
graph LR
  subgraph Wrq["`wrq`"]
    subgraph Wrq.Manager["`Manager (wrq-manager)`"]
      Wrq.Manager.Runner_gateway@{ shape: rectangle, label: "Runner Gateway" }
      Wrq.Manager.Peer_link@{ shape: rectangle, label: "Peer Link (iroh)" }
    end
    Wrq.Runner@{ shape: rectangle, label: "wrq-runner" }
    Wrq.Watchdog@{ shape: rectangle, label: "wrq-watchdog" }
  end
  Peer_site@{ shape: rectangle, label: "Peer Site (Remote Manager)" }
  Iroh_relay@{ shape: rectangle, label: "Iroh Relay" }
  Engine@{ shape: rectangle, label: "Container Engine" }
  Wrq.Manager.Runner_gateway -- "`dispatches attempts,
leases & sweep keys
(noq / iroh / runner.sock)`" --> Wrq.Runner
  Wrq.Runner -. "`Hello/Welcome &
RunnerTelemetryBatchV1
(wrq/runner/1)`" .-> Wrq.Manager.Runner_gateway
  Wrq.Runner -- "`writes placement lease deadlines`" --> Wrq.Watchdog
  Wrq.Manager.Runner_gateway -. "`NAT traversal (manager
iroh endpoint)`" .-> Iroh_relay
  Wrq.Manager.Peer_link -. "`NAT traversal & hole-punching`" .-> Iroh_relay
  Wrq.Runner -. "`NAT traversal
(remote/cloud runners)`" .-> Iroh_relay
  Wrq.Manager.Peer_link -. "`RPC (wrq/peer/1) & SHA-
256 blobs (wrq/peer-blob/1)`" .-> Peer_site
  Wrq.Runner -- "`runs sibling containers,
builds & cgroup stats`" --> Engine
  Wrq.Watchdog -- "`stops expired containers
& records stop proof`" --> Engine
  classDef primary fill:#3b82f6,stroke:#2563eb,color:#eff6ff
  class Wrq.Manager.Runner_gateway,Wrq.Manager.Peer_link,Wrq.Runner,Peer_site,Wrq.Watchdog,Iroh_relay,Engine primary
  linkStyle 0,2,7,8 stroke:#8D8D8D
  linkStyle 1,3,4,5,6 stroke:#8D8D8D,stroke-dasharray:8 4
```
<!-- generated:end architecture-networking -->

## Manager Components

<!-- generated:begin architecture-manager -->
```mermaid
---
title: "Manager Components"
---
graph LR
  WrqCli@{ shape: rectangle, label: "wrq-cli" }
  WrqWeb_ui@{ shape: rectangle, label: "Web UI" }
  WrqRunner@{ shape: rectangle, label: "wrq-runner" }
  subgraph WrqManager["`Manager (wrq-manager)`"]
    WrqManager.Http_api@{ shape: rectangle, label: "HTTP & UI Server" }
    WrqManager.Forges_adapter@{ shape: rectangle, label: "Forge Adapters" }
    WrqManager.Peer_link@{ shape: rectangle, label: "Peer Link (iroh)" }
    WrqManager.Queue_placement@{ shape: rectangle, label: "Queue & Placement" }
    WrqManager.Runner_gateway@{ shape: rectangle, label: "Runner Gateway" }
  end
  WrqApi@{ shape: rectangle, label: "wrq-api" }
  Forges@{ shape: rectangle, label: "Git Forges" }
  Peer_site@{ shape: rectangle, label: "Peer Site (Remote Manager)" }
  WrqCore@{ shape: rectangle, label: "wrq-core" }
  WrqStore@{ shape: cylinder, label: "Durable Store" }
  WrqMetrics@{ shape: cylinder, label: "Metric Store" }
  Iroh_relay@{ shape: rectangle, label: "Iroh Relay" }
  WrqCli -- "`HTTP /api/v1`" --> WrqManager.Http_api
  WrqWeb_ui -- "`HTTP /api/v1`" --> WrqManager.Http_api
  WrqRunner -. "`Hello/Welcome &
RunnerTelemetryBatchV1
(wrq/runner/1)`" .-> WrqManager.Runner_gateway
  WrqManager.Queue_placement -- "`dispatches attempts`" --> WrqManager.Runner_gateway
  WrqManager.Forges_adapter -- "`enqueues CI jobs`" --> WrqManager.Queue_placement
  WrqManager.Peer_link -- "`reserves steal placeholders`" --> WrqManager.Queue_placement
  WrqManager.Http_api -- "`submits & mutates jobs`" --> WrqManager.Queue_placement
  WrqManager.Queue_placement -- "`evaluates ledger & policies`" --> WrqCore
  WrqManager.Queue_placement -- "`persists queue & ledger`" --> WrqStore
  WrqManager.Queue_placement -- "`reads profiles & writes samples`" --> WrqMetrics
  WrqManager.Forges_adapter -- "`polls waiting CI jobs`" --> Forges
  WrqManager.Runner_gateway -. "`NAT traversal (manager
iroh endpoint)`" .-> Iroh_relay
  WrqManager.Runner_gateway -- "`dispatches attempts,
leases & sweep keys`" --> WrqRunner
  WrqManager.Peer_link -. "`NAT traversal & hole-punching`" .-> Iroh_relay
  WrqManager.Peer_link -. "`RPC (wrq/peer/1) & SHA-
256 blobs (wrq/peer-blob/1)`" .-> Peer_site
  WrqManager.Http_api -- "`serves generated routes`" --> WrqApi
  WrqCli -- "`uses generated client`" --> WrqApi
  WrqRunner -. "`NAT traversal
(remote/cloud runners)`" .-> Iroh_relay
  classDef primary fill:#3b82f6,stroke:#2563eb,color:#eff6ff
  class WrqCli,WrqWeb_ui,WrqRunner,WrqManager.Http_api,WrqManager.Forges_adapter,WrqManager.Peer_link,WrqApi,Forges,WrqManager.Queue_placement,Peer_site,WrqManager.Runner_gateway,WrqCore,WrqStore,WrqMetrics,Iroh_relay primary
  linkStyle 0,1,3,4,5,6,7,8,9,10,12,15,16 stroke:#8D8D8D
  linkStyle 2,11,13,14,17 stroke:#8D8D8D,stroke-dasharray:8 4
```
<!-- generated:end architecture-manager -->

## Runner Components

<!-- generated:begin architecture-runner -->
```mermaid
---
title: "Runner Components"
---
graph LR
  subgraph WrqRunner["`wrq-runner`"]
    WrqRunner.Sampling@{ shape: rectangle, label: "Cgroup Sampler" }
    WrqRunner.Execution@{ shape: rectangle, label: "Container Execution" }
    WrqRunner.Image_upkeep@{ shape: rectangle, label: "Image Builds & Sweeps" }
    WrqRunner.Model_checking@{ shape: rectangle, label: "TLA & Quint Supervisor" }
    WrqRunner.Ci_proxy@{ shape: rectangle, label: "Container API Proxy" }
  end
  subgraph WrqManager["`Manager (wrq-manager)`"]
    WrqManager.Runner_gateway@{ shape: rectangle, label: "Runner Gateway" }
  end
  WrqWatchdog@{ shape: rectangle, label: "wrq-watchdog" }
  Engine@{ shape: rectangle, label: "Container Engine" }
  WrqRunner.Execution -- "`expands & supervises models`" --> WrqRunner.Model_checking
  WrqRunner.Execution -- "`mounts filtered engine socket`" --> WrqRunner.Ci_proxy
  WrqRunner.Execution -- "`runs sibling containers`" --> Engine
  WrqRunner.Execution -- "`writes placement lease deadlines`" --> WrqWatchdog
  WrqRunner.Ci_proxy -- "`forwards filtered API calls`" --> Engine
  WrqRunner.Image_upkeep -- "`builds & removes images`" --> Engine
  WrqRunner.Sampling -- "`reads cgroup & load stats`" --> Engine
  WrqRunner.Sampling -. "`pushes RunnerTelemetryBatchV1`" .-> WrqManager.Runner_gateway
  WrqManager.Runner_gateway -- "`starts, leases, reclaims
& cancels attempts`" --> WrqRunner.Execution
  WrqManager.Runner_gateway -- "`syncs protected sweep
keys (runner-info)`" --> WrqRunner.Image_upkeep
  WrqWatchdog -- "`stops expired containers
& records stop proof`" --> Engine
  classDef primary fill:#3b82f6,stroke:#2563eb,color:#eff6ff
  class WrqRunner.Sampling,WrqManager.Runner_gateway,WrqRunner.Execution,WrqRunner.Image_upkeep,WrqRunner.Model_checking,WrqRunner.Ci_proxy,WrqWatchdog,Engine primary
  linkStyle 0,1,2,3,4,5,6,8,9,10 stroke:#8D8D8D
  linkStyle 7 stroke:#8D8D8D,stroke-dasharray:8 4
```
<!-- generated:end architecture-runner -->

All five diagrams are generated from [architecture/wrq.c4](https://github.com/martynovs/wrq/blob/main/architecture/wrq.c4) via `just architecture` (`likec4 validate` + `likec4 gen mermaid`) and rendered offline in this book by `mdbook-pele`. Run `just architecture check` to verify the blocks are up to date.
