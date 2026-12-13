#!/bin/sh
# The version lives only in the workspace Cargo.toml; copy it into the built app's Info.plist.
set -eu
root="$(cd "$(dirname "$0")/../.." && pwd)"
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' "$root/Cargo.toml" | head -1)
plist="$TARGET_BUILD_DIR/$INFOPLIST_PATH"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $version" "$plist"
