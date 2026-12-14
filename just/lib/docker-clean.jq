# The plan of `just docker-clean` (see docker-clean.sh): which wrq-labelled objects go and which are kept.
#
# Input (--slurpfile, each a one-element array of `docker inspect` output): $containers is EVERY
# container of the host (another tenant's too, since it can use a wrq object), $volumes, $networks and
# $images are what the label listing returned, a list of candidates that may hold other tenants' objects,
# so each object's labels are verified here. $sizes maps a volume name to bytes.
# --argjson: $now (Unix ms), $days, $pins (exact image references).
#
# Output: one tab-separated line per old wrq-labelled object: action (remove|keep), kind, id, name, why
# it is kept (`-` when it goes), component, age in days, bytes. Old images are reported but never
# selected for removal: only the runner knows the host config.

def labels: .Config.Labels // .Labels // .labels // {};
def bare: ltrimstr("sha256:");
def created: labels["wrq.created"] | if type == "string" and test("^[0-9]+$") then tonumber else null end;
# Only an object that says `wrq.managed=true` and when it was created can be shown old enough.
def managed: labels["wrq.managed"] == "true" and created != null;
def old: created <= $now - $days * 86400000;
def age: (($now - created) / 86400000 | floor);
def state: labels["wrq.persistent"] == "true" or labels["wrq.component"] == "runner";
def stopped: .State | (.Running or .Paused or .Restarting) | not;

($containers[0] // []) as $all
| ($all | map(select(managed and old and (state | not) and stopped) | .Id)) as $gone
| ($all | map(select(.Id as $id | $gone | index($id) | not))) as $left
| ($left | map(.Image | bare)) as $used_images
| ($left | map(.Mounts[]? | select(.Type == "volume") | .Name)) as $used_volumes
| ($left | map(.NetworkSettings.Networks // {} | to_entries[] | .key, .value.NetworkID)) as $used_networks
| def decide(kind; $name; $bytes; $why):
    if managed | not then empty
    elif old | not then empty
    else {
      action: (if $why == null then "remove" else "keep" end),
      kind: kind, id: (.Id // .Name | bare), name: $name, why: $why,
      component: labels["wrq.component"], days: age, bytes: $bytes
    } end;
  (
  (
    $all[]
      | decide("container"; (.Name // .Id | ltrimstr("/") | bare); (.SizeRw // 0);
          if state then "runner state" elif stopped then null else "running" end)
  ),
  (
    ($volumes[0] // [])[]
      | decide("volume"; .Name; ($sizes[.Name] // 0);
          if state then "runner state"
          elif (.Name | IN($used_volumes[])) then "in use"
          else null end)
  ),
  (
    ($networks[0] // [])[]
      | decide("network"; .Name; 0;
          if state then "runner state"
          elif ([.Name, .Id] | any(IN($used_networks[]))) then "in use"
          else null end)
  ),
  (
    ($images[0] // [] | sort_by(-(created // 0)))[]
      | decide("image"; (.Id | bare | .[0:12]); (.Size // 0);
          if ((.RepoTags // []) | any(. as $t | ($pins | index($t)) != null)) then "pinned"
          elif (.Id | bare | IN($used_images[])) then "in use"
          else "image removal belongs to the runner" end)
  )
  )
  | [.action, .kind, .id, .name, (.why // "-"), (.component // "-"), .days, .bytes] | @tsv
