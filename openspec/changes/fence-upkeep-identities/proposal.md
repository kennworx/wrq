## Why

The admission write lock excludes slow periodic upkeep from all starts. Removing it alone would let a deletion act on a name a different attempt has since reused.

## What Changes

Add exclusion by attempt identity and reusable resource name at the runner. Keep the service's existing upkeep and quiescence rules in this part of #1752. A subsequent change makes upkeep concurrent with admission; image retention policy does not change here.
