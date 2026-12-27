# Architecture

> Explore the [interactive LikeC4 viewer](../c4/) directly in the browser (or run `just architecture ui` locally).

`wrq` separates global scheduling and durable state (the **manager**, `wrq-coordinator`), pure scheduling/policy logic (`wrq-core`), host-local container execution (`wrq-runner`), generated wire contracts (`wrq-api`), and user/agent interfaces (`wrq-cli` + React Web UI).

The model lives in [architecture/wrq.c4](https://github.com/martynovs/wrq/blob/main/architecture/wrq.c4) (LikeC4). Each container and component declares the requirement IDs it owns in `metadata { requirements [...] }`. Because `anchr.toml` includes `"architecture/**/*.c4"` in `sources`, `anchr` parses that file directly with `tree-sitter-likec4`, renders `owner:` on every requirement card in this book, and fails `anchr check` if the `.c4` model ever references a missing or renamed requirement.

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
    Wrq.Coordinator@{ shape: rectangle, label: "Manager (wrq-coordinator)" }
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
  Wrq.Cli -- "`HTTP /api/v1`" --> Wrq.Coordinator
  Wrq.Web_ui -- "`HTTP /api/v1`" --> Wrq.Coordinator
  Wrq.Coordinator -- "`serves generated routes`" --> Wrq.Api
  Wrq.Coordinator -- "`evaluates ledger & policies`" --> Wrq.Core
  Wrq.Coordinator -- "`dispatches attempts,
leases & sweep keys`" --> Wrq.Runner
  Wrq.Coordinator -- "`persists queue & ledger`" --> Wrq.Store
  Wrq.Coordinator -- "`reads profiles & writes samples`" --> Wrq.Metrics
  Wrq.Runner -. "`outbound QUIC/iroh
(wrq/runner/1) & telemetry`" .-> Wrq.Coordinator
  Wrq.Runner -- "`writes placement lease deadlines`" --> Wrq.Watchdog
  Wrq.Coordinator -- "`polls waiting CI jobs`" --> Forges
  Wrq.Coordinator -. "`NAT traversal (manager
iroh endpoint)`" .-> Iroh_relay
  Wrq.Coordinator -. "`work stealing & blobs
(wrq/peer/1 & peer-blob/1)`" .-> Peer_site
  Wrq.Runner -- "`runs containers,
images & telemetry`" --> Engine
  Wrq.Runner -. "`NAT traversal
(remote/cloud runners)`" .-> Iroh_relay
  Wrq.Watchdog -- "`stops expired containers
& records stop proof`" --> Engine
  classDef primary fill:#3b82f6,stroke:#2563eb,color:#eff6ff
  class Developer,Operator,Wrq.Cli,Wrq.Web_ui,Wrq.Coordinator,Wrq.Api,Wrq.Core,Wrq.Runner,Wrq.Store,Wrq.Metrics,Forges,Peer_site,Wrq.Watchdog,Iroh_relay,Engine primary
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
    subgraph Wrq.Coordinator["`Manager (wrq-coordinator)`"]
      Wrq.Coordinator.Runner_gateway@{ shape: rectangle, label: "Runner Gateway" }
      Wrq.Coordinator.Peer_link@{ shape: rectangle, label: "Peer Link (iroh)" }
    end
    Wrq.Runner@{ shape: rectangle, label: "wrq-runner" }
    Wrq.Watchdog@{ shape: rectangle, label: "wrq-watchdog" }
  end
  Peer_site@{ shape: rectangle, label: "Peer Site (Remote Manager)" }
  Iroh_relay@{ shape: rectangle, label: "Iroh Relay" }
  Engine@{ shape: rectangle, label: "Container Engine" }
  Wrq.Coordinator.Runner_gateway -- "`dispatches attempts,
leases & sweep keys
(noq / iroh / runner.sock)`" --> Wrq.Runner
  Wrq.Runner -. "`Hello/Welcome &
RunnerTelemetryBatchV1
(wrq/runner/1)`" .-> Wrq.Coordinator.Runner_gateway
  Wrq.Runner -- "`writes placement lease deadlines`" --> Wrq.Watchdog
  Wrq.Coordinator.Runner_gateway -. "`NAT traversal (manager
iroh endpoint)`" .-> Iroh_relay
  Wrq.Coordinator.Peer_link -. "`NAT traversal & hole-punching`" .-> Iroh_relay
  Wrq.Runner -. "`NAT traversal
(remote/cloud runners)`" .-> Iroh_relay
  Wrq.Coordinator.Peer_link -. "`RPC (wrq/peer/1) & SHA-
256 blobs (wrq/peer-blob/1)`" .-> Peer_site
  Wrq.Runner -- "`runs sibling containers,
builds & cgroup stats`" --> Engine
  Wrq.Watchdog -- "`stops expired containers
& records stop proof`" --> Engine
  classDef primary fill:#3b82f6,stroke:#2563eb,color:#eff6ff
  class Wrq.Coordinator.Runner_gateway,Wrq.Coordinator.Peer_link,Wrq.Runner,Peer_site,Wrq.Watchdog,Iroh_relay,Engine primary
  linkStyle 0,2,7,8 stroke:#8D8D8D
  linkStyle 1,3,4,5,6 stroke:#8D8D8D,stroke-dasharray:8 4
```
<!-- generated:end architecture-networking -->

## Manager Components

<!-- generated:begin architecture-coordinator -->
```mermaid
---
title: "Manager Components"
---
graph LR
  WrqCli@{ shape: rectangle, label: "wrq-cli" }
  WrqWeb_ui@{ shape: rectangle, label: "Web UI" }
  WrqRunner@{ shape: rectangle, label: "wrq-runner" }
  subgraph WrqCoordinator["`Manager (wrq-coordinator)`"]
    WrqCoordinator.Http_api@{ shape: rectangle, label: "HTTP & UI Server" }
    WrqCoordinator.Forges_adapter@{ shape: rectangle, label: "Forge Adapters" }
    WrqCoordinator.Peer_link@{ shape: rectangle, label: "Peer Link (iroh)" }
    WrqCoordinator.Queue_placement@{ shape: rectangle, label: "Queue & Placement" }
    WrqCoordinator.Runner_gateway@{ shape: rectangle, label: "Runner Gateway" }
  end
  WrqApi@{ shape: rectangle, label: "wrq-api" }
  Forges@{ shape: rectangle, label: "Git Forges" }
  Peer_site@{ shape: rectangle, label: "Peer Site (Remote Manager)" }
  WrqCore@{ shape: rectangle, label: "wrq-core" }
  WrqStore@{ shape: cylinder, label: "Durable Store" }
  WrqMetrics@{ shape: cylinder, label: "Metric Store" }
  Iroh_relay@{ shape: rectangle, label: "Iroh Relay" }
  WrqCli -- "`HTTP /api/v1`" --> WrqCoordinator.Http_api
  WrqWeb_ui -- "`HTTP /api/v1`" --> WrqCoordinator.Http_api
  WrqRunner -. "`Hello/Welcome &
RunnerTelemetryBatchV1
(wrq/runner/1)`" .-> WrqCoordinator.Runner_gateway
  WrqCoordinator.Queue_placement -- "`dispatches attempts`" --> WrqCoordinator.Runner_gateway
  WrqCoordinator.Forges_adapter -- "`enqueues CI jobs`" --> WrqCoordinator.Queue_placement
  WrqCoordinator.Peer_link -- "`reserves steal placeholders`" --> WrqCoordinator.Queue_placement
  WrqCoordinator.Http_api -- "`submits & mutates jobs`" --> WrqCoordinator.Queue_placement
  WrqCoordinator.Queue_placement -- "`evaluates ledger & policies`" --> WrqCore
  WrqCoordinator.Queue_placement -- "`persists queue & ledger`" --> WrqStore
  WrqCoordinator.Queue_placement -- "`reads profiles & writes samples`" --> WrqMetrics
  WrqCoordinator.Forges_adapter -- "`polls waiting CI jobs`" --> Forges
  WrqCoordinator.Runner_gateway -. "`NAT traversal (manager
iroh endpoint)`" .-> Iroh_relay
  WrqCoordinator.Runner_gateway -- "`dispatches attempts,
leases & sweep keys`" --> WrqRunner
  WrqCoordinator.Peer_link -. "`NAT traversal & hole-punching`" .-> Iroh_relay
  WrqCoordinator.Peer_link -. "`RPC (wrq/peer/1) & SHA-
256 blobs (wrq/peer-blob/1)`" .-> Peer_site
  WrqCoordinator.Http_api -- "`serves generated routes`" --> WrqApi
  WrqCli -- "`uses generated client`" --> WrqApi
  WrqRunner -. "`NAT traversal
(remote/cloud runners)`" .-> Iroh_relay
  classDef primary fill:#3b82f6,stroke:#2563eb,color:#eff6ff
  class WrqCli,WrqWeb_ui,WrqRunner,WrqCoordinator.Http_api,WrqCoordinator.Forges_adapter,WrqCoordinator.Peer_link,WrqApi,Forges,WrqCoordinator.Queue_placement,Peer_site,WrqCoordinator.Runner_gateway,WrqCore,WrqStore,WrqMetrics,Iroh_relay primary
  linkStyle 0,1,3,4,5,6,7,8,9,10,12,15,16 stroke:#8D8D8D
  linkStyle 2,11,13,14,17 stroke:#8D8D8D,stroke-dasharray:8 4
```
<!-- generated:end architecture-coordinator -->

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
  subgraph WrqCoordinator["`Manager (wrq-coordinator)`"]
    WrqCoordinator.Runner_gateway@{ shape: rectangle, label: "Runner Gateway" }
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
  WrqRunner.Sampling -. "`pushes RunnerTelemetryBatchV1`" .-> WrqCoordinator.Runner_gateway
  WrqCoordinator.Runner_gateway -- "`starts, leases, reclaims
& cancels attempts`" --> WrqRunner.Execution
  WrqCoordinator.Runner_gateway -- "`syncs protected sweep
keys (runner-info)`" --> WrqRunner.Image_upkeep
  WrqWatchdog -- "`stops expired containers
& records stop proof`" --> Engine
  classDef primary fill:#3b82f6,stroke:#2563eb,color:#eff6ff
  class WrqRunner.Sampling,WrqCoordinator.Runner_gateway,WrqRunner.Execution,WrqRunner.Image_upkeep,WrqRunner.Model_checking,WrqRunner.Ci_proxy,WrqWatchdog,Engine primary
  linkStyle 0,1,2,3,4,5,6,8,9,10 stroke:#8D8D8D
  linkStyle 7 stroke:#8D8D8D,stroke-dasharray:8 4
```
<!-- generated:end architecture-runner -->

All five diagrams are generated from [architecture/wrq.c4](https://github.com/martynovs/wrq/blob/main/architecture/wrq.c4) via `just architecture` (`likec4 validate` + `likec4 gen mermaid`) and rendered offline in this book by `mdbook-pele`. Run `just architecture check` to verify the blocks are up to date.
