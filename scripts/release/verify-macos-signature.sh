#!/bin/bash
set -euo pipefail

release_dir="release"
check_app=1
check_dmg=1
release_dir_set=0

for arg in "$@"; do
  case "$arg" in
    --app-only)
      check_app=1
      check_dmg=0
      ;;
    --dmg-only)
      check_app=0
      check_dmg=1
      ;;
    --*)
      echo "::error::Unknown option for verify-macos-signature.sh: $arg"
      exit 1
      ;;
    *)
      if [ "$release_dir_set" -ne 0 ]; then
        echo "::error::Unexpected positional argument for verify-macos-signature.sh: $arg"
        exit 1
      fi
      release_dir="$arg"
      release_dir_set=1
      ;;
  esac
done

if [ "$check_app" -eq 1 ]; then
  app_path="$(find "$release_dir" -maxdepth 3 -type d -name '*.app' | head -n 1)"

  if [ -z "$app_path" ]; then
    echo "::error::No .app bundle found in $release_dir/"
    exit 1
  fi

  sign_info="$(codesign -dv --verbose=4 "$app_path" 2>&1 || true)"
  echo "$sign_info"

  if ! codesign --verify --deep --strict --verbose=2 "$app_path"; then
    echo "::error::App bundle signature is invalid"
    exit 1
  fi

  if [ "${MAC_EXPECT_DEVELOPER_ID:-false}" = "true" ] && echo "$sign_info" | grep -q "TeamIdentifier=not set"; then
    echo "::error::App bundle is not signed with a Developer ID certificate"
    exit 1
  fi

  if [ "${EVB_RELEASE_CHANNEL:-stable}" = "nightly" ]; then
    # Squirrel's native updater needs the same Developer ID team and bundle
    # identity as the installed Stable app, not just some valid signature.
    expected_team="${MAC_EXPECT_DEVELOPER_TEAM_ID:-}"
    if [[ ! "$expected_team" =~ ^[A-Z0-9]{10}$ ]] ||
       [ "${MAC_EXPECT_DEVELOPER_ID:-false}" != "true" ] ||
       ! grep -Fxq "TeamIdentifier=$expected_team" <<<"$sign_info" ||
       ! grep -Fxq 'Identifier=com.evb.viewer' <<<"$sign_info" ||
       ! grep -Eq '^Authority=Developer ID Application: .+' <<<"$sign_info"; then
      echo "::error::Nightly app signature does not match the verified Stable Developer ID team and bundle identifier"
      exit 1
    fi
  fi

  if [ "${MAC_EXPECT_DEVELOPER_ID:-false}" = "true" ] && ! spctl --assess --type execute --verbose=4 "$app_path"; then
    echo "::error::App bundle is not accepted by macOS Gatekeeper"
    exit 1
  fi
fi

if [ "$check_dmg" -eq 1 ] && [ "${MAC_EXPECT_DEVELOPER_ID:-false}" = "true" ]; then
  dmg_count=0
  while IFS= read -r -d '' dmg_path; do
    dmg_count=$((dmg_count + 1))
    codesign --verify --verbose=2 "$dmg_path"
    xcrun stapler validate "$dmg_path"
  done < <(find "$release_dir" -maxdepth 1 -type f -name '*.dmg' -print0)
  if [ "$dmg_count" -eq 0 ]; then
    echo "::error::No .dmg artifact found in $release_dir/"
    exit 1
  fi
fi
