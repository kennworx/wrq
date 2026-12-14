## 1. Shared pool placement

- [x] Reproduce the stalled queue and isolate staging plus queue order.
- [x] Use one CPU admission check for both pools and report why each cannot fit.
- [x] Launch borrowers directly and preserve reclaim and uncertain-create protections.
