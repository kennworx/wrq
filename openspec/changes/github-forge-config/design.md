## Decisions

Keep Forgejo and GitHub as distinct configuration types in the map keyed by forge name. Preserve
the existing Forgejo ledger snapshot formats: save GitHub entries in a separate config field that
the previous named-Forgejo reader ignores, then join the maps when loading. Do not read credentials
or connect to GitHub at config load or service startup. Protect configured GitHub images from
cleanup, but do not require them for a version-image record. Publish the name and status only, not
the settings. Delay deployed host config and example changes until the baked fallback can read the new kind.
