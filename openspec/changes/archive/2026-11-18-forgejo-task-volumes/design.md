## Design

The generated runner config adds the wrq labels to `container.options`, so the job, service and
docker-action containers the runner creates for the task carry them (the step container of a `uses: docker://` step
gets no options and is found by its name and the job's network instead; only labelled containers' mounts make a volume
removable), and keeps `valid_volumes` empty,
so a task can mount no named volume but its own `<random>` and `<random>-env`. Cleanup lists containers
by the four labels, saves their ids and the named volumes they mount, removes the containers, then removes
a volume only when it and its `-env` twin were mounted by the same labelled container and no container
outside the labelled set still mounts it. Bind mounts, anonymous and other volumes are never removed.
