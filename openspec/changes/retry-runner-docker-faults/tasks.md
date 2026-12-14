## 1. Preserve service through Docker hiccups

- [x] Handle objects removed between list, inspect and cleanup.
- [x] Back off on service-level Docker failures and report the last failure at the limit.
- [x] Cover missing objects, a transient listing fault and the consecutive-failure limit.
