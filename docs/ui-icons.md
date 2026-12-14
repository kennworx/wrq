# Job icons

The second line of the shared job cell holds icons for the job's kind and source.
State icons are reserved for the corresponding state.
All use the same size and inherit their text colour.

| Icon key | Meaning |
| --- | --- |
| `container` | Container job |
| `tla` | TLA job |
| `quint` | Quint job |
| `forgejo` | Forgejo CI job |
| `branch` | Git branch |
| `paused` | Paused job |
| `lent` | Lent CPUs |
| `size` | Job size |
| `unknownSize` | Unknown size |
| `priority` | Job priority |
| `split` | Split job |
| `copy` | Copy job id |

On the icon line, kind, size, priority, split and lending badges use these
icons. Focus or hover shows their full text; priority also keeps its number visible.
The copy icon copies the full job id and changes to a check on success.
