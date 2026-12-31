## Decisions

Build the pool after sorting and validating the CPU lists. Keep the stored shape so older admissions and clients still decode. Detect the removed operator table separately so the error points to `[cpus] general` even if the table is empty.

## Migration Plan

Rebuild the fallback before changing the deployed file. Switch the file and build together during the #1547 deploy; roll back the pair together.
