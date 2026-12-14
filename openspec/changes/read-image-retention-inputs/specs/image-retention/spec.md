## ADDED Requirements

### Requirement: Prepare image retention inputs without changing deletion

The runner SHALL provide the latest sampled base use per immutable image ID, independent of project, and receipt-backed IDs for jobs explicitly confirmed finally ended by the caller. An absent observation or local attempt record SHALL NOT establish unused status or job finality. These inputs SHALL NOT affect deletion eligibility until separately activated.

#### Scenario: A base is used from more than one project

- **WHEN** multiple jobs record base observations of the same image ID
- **THEN** the retention input uses the newest observation even if the image also has a prepared build receipt

#### Scenario: Old image-use rows are absent from the engine

- **WHEN** a scheduled sweep has a successful inventory and completes without cancellation
- **THEN** outside admission it advances a bounded cursor and prunes examined rows at least one day old only for IDs absent from that inventory, without authorizing new image deletions

#### Scenario: The sweep is cancelled during row pruning

- **WHEN** stop is requested and observed before the pruning transaction commits
- **THEN** the transaction rolls back both the row deletions and the cursor change
