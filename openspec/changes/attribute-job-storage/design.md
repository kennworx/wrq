## Design

Mappings translate a Docker host path to a runner-visible path. Resolve that path through the
filesystem before using it as evidence: a missing or inaccessible path has no attribution. Paths
containing symlinks are unknown because the host and runner namespaces can resolve them differently. The pure
attribution rule consumes canonical evidence and a complete observed mount table, including
unguarded nested mounts. A single guarded filesystem uses the explicitly accepted deployment assumption
that it holds all Docker-managed storage. This step adds no mount and does not sample disk use.
