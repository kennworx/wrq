## 1. Labels for a `.runner` registration (#437)

- [x] Read a registration's own labels in both formats.
- [x] Put the registration's labels, else wrq's, in `runner.labels` for a `.runner` registration, and in the connection for a connections one.
- [x] Check with the pinned image: the Declare request of `one-job` carries `wrq-ci` and `cpu-4` with `runner.labels` set beside a `.runner` file without labels, and none without.
