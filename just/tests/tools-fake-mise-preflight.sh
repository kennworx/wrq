# Sourced by fake mise commands that use the tools installer.
case "$*" in
  'settings ls rust --all --json') printf '{}\n'; exit ;;
  'exec --no-deps -- /usr/bin/env -0') exec /usr/bin/env -0 ;;
esac
