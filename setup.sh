#!/bin/sh
# Builds Dictate from this folder, installs it, and removes everything the build needed.
# It is scripts/upgrade.sh without the look for a newer version, and takes the same options.
exec "$(dirname "$0")/scripts/upgrade.sh" --no-pull "$@"
