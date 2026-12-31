# A small YAML override avoids feeding Compose's normalized JSON back into its
# merge layer (Compose 2.40 rejects the merged volume labels).
def labels:
  {"wrq.ci.run": $run, "wrq.managed": "true", "wrq.component": "test", "wrq.created": $created};
def labelled($entries):
  $entries | to_entries | map(select(.value.external != true)) | .[] |
  # Compose 2.40 merges successive volume label maps into a list, then rejects
  # that list. Replace just the labels with the complete, resolved mapping.
  "  \(.key | tojson):\n    labels: !override " +
  ((.value.labels // {}) + labels | tojson);
def section($name; $entries):
  $entries | with_entries(select(.value.external != true)) |
  if length > 0 then "\($name):", labelled(.) else empty end;
"services:",
(.services | to_entries[] |
  "  \(.key | tojson):\n    labels: \(labels | tojson)" +
  (if .value.image == "alpine:3.20" then "\n    image: mirror.gcr.io/library/alpine:3.20" else "" end) +
  (if .value.build then "\n    build:\n      labels:\n        wrq.ci.run: \($run | tojson)" else "" end)),
section("networks"; .networks // {}),
section("volumes"; .volumes // {})
