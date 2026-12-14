## Design

Check both directories and take a consistent SQLite snapshot off the coordinator loop. At the quiet point, check image work and admission again before handing the version to `switching_to`. Preparation and handoff leave the staging marker alone; activation, health and restart recovery share the durable intent. HTTP request threads do preparation; the coordinator loop makes the quiet-point decision. Manual rollback selects the current version's recorded predecessor. It writes a separate intent that older cooperative predecessors ignore. The launcher observes readiness before excluding the source and settling history. On failure the source is still eligible. The coordinator loop writes no rollback history.

Image-only apply is out of scope: the image executable is not a complete retained volume version that manual rollback can use. Bootstrap with `just runner-deploy` first.
