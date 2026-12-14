## Design

Before acquiring the state lock, a start records diagnostics only. Once it owns the lock, the service publishes `startup.json` by writing a sibling temporary file and renaming it over the report. The file contains the version, PID, optional launcher-supplied start identity, step, count where available, and when the step began. The local version reply displays the report for the running service. Interim reports are best effort and do not write to stderr. Failure to publish `service up` aborts startup before admission.

The reconciliation reporter consumes the checked and total counts from the coordinator. Parallel recovery (#1234) counts completed checks independently of the order of settlement. The named startup boundaries match #1230; when the changes meet, preserve its timeout diagnostics without adding duplicate startup boundaries or blocking on a log sink.

The launcher still follows its existing readiness rules. Consuming the report for startup selection and fallback is #1240.
