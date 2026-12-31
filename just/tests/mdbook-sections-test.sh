#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."

validate() {
    jq -n --arg content "$1" '[{}, {items: [{Chapter: {
        path: "parent.md", content: $content,
        sub_items: [{Chapter: {path: "child.md", content: "# Child\n\nSection\n---", sub_items: []}}]
    }}]}]' | jq -f just/lib/mdbook-sections.jq
}

for section in '## Section' $'  Subsection\n  --  ' $'Section\r\n---\r\n'; do
    if error=$(validate "$section" 2>&1); then
        echo "accepted a parent section: $section" >&2
        exit 1
    fi
    [[ $error == *'parent.md: move sections into child pages'* ]] || { echo "$error" >&2; exit 1; }
done

# A thematic break, code examples and comments must not hide a valid child page.
validate 'Parent
======

Overview.

---

````markdown
```
Section
---
````

~~~
## Section
~~~

    Section
    ---

<!--
Section
---
-->' | jq -e '.items[0].Chapter.sub_items[0].Chapter.path == "child.md"' >/dev/null
