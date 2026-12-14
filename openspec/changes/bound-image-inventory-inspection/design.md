## Decisions

Use sequential bounded inspections and merge their results before publishing the record. Give each call its own deadline and retry a failed batch once. The combined service and standalone runner share the recording task and report its batch progress from their service loops. They skip scheduled version retention while recording runs, leaving the pass due. The total runtime is not itself a recording deadline. Preserve the existing live-switch wait limit independently of recording.
