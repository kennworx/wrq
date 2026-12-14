## 1. The cap (issue #278)

- [x] 1.1 Test and add `disk_cap` to a size in the host config.
- [x] 1.2 Test and add the measure of scratch, recover and emit, with a time limit.
- [x] 1.3 Test and add the supervisor's stop: a pause with a checkpoint, an error without, a resume at a
  bigger size, no stop below the cap or without one.
- [x] 1.4 Show the disk and the cap in `wrq status`, its JSON and the job page.
- [x] 1.5 Name the caps in `docs/pve-operator.md`; run the gate and strict OpenSpec validation.
