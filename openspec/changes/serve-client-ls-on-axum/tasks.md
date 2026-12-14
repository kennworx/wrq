## 1. Private client list

- [x] Mount the generated operation using independent bounded read dispatch.
- [x] Compare the listeners for mixed live and ended rows, paging, keyed reads, malformed input and size caps.
- [x] Prove an ordinary private read still completes while replay reads, wait projections and list reads saturate their permits.
- [x] Prove that an admitted list can wait past two seconds, that expiry closes the connection without releasing its permit, and that the body deadline is unchanged.
