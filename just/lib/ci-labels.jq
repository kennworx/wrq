# A small YAML override avoids feeding Compose's normalized JSON back into its
# merge layer (Compose 2.40 rejects the merged volume labels).
def labels:
  "      wrq.ci.run: \($run | tojson)\n      wrq.managed: \"true\"\n      wrq.component: test\n      wrq.created: \($created | tojson)";
def labelled($entries):
  $entries | to_entries | map(select(.value.external != true)) | .[] |
  "  \(.key | tojson):\n    labels:\n" + labels;
def section($name; $entries):
  $entries | with_entries(select(.value.external != true)) |
  if length > 0 then "\($name):", labelled(.) else empty end;
"services:",
(.services | to_entries[] |
  "  \(.key | tojson):\n    labels:\n" + labels +
  (if .value.image == "alpine:3.20" then "\n    image: mirror.gcr.io/library/alpine:3.20" else "" end) +
  (if .value.build then "\n    build:\n      labels:\n        wrq.ci.run: \($run | tojson)" else "" end)),
section("networks"; .networks // {}),
section("volumes"; .volumes // {})
