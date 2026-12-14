## Decisions

Use the Stats project consistently in filter choices and aggregation. For Forgejo CI, resolve the name across retained jobs before applying the window or filters. Preserve general job grouping by name and omit the memory figures on the model check overview rows.

Use a single encoded project segment on model detail URLs. The path supplies the project and kind for the Stats request; retain the overview's filters and window for the back link. No project segment means the existing kind-wide view.
