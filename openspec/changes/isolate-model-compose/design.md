## Decisions

- Pass generated YAML directly to the runner rather than publishing it in the job tree. The runner validates it and writes it beside the Compose override, after exclusively creating the attempt directory.
- Save the generated file's absolute path in the attempt's existing Compose path field. Relative paths in existing attempts still refer to the declared file inside the tree. Use the tree root as Compose's project directory for the relocated file.
