#!/usr/bin/env bash
# Only the protected workflow calls this. No release credentials or package code.
set -euo pipefail
repo=evb0110/evb-viewer
workflow=.github/workflows/release.yml
[[ "$GITHUB_REPOSITORY" == "$repo" && "$GITHUB_REF" == refs/heads/main && "$GITHUB_REF_PROTECTED" == true ]]
[[ "$EVB_RELEASE_TARGET_SHA" =~ ^[0-9a-f]{40}$ && "$EVB_RELEASE_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
[[ "$EVB_MACOS_DEVELOPER_TEAM_ID" =~ ^[A-Z0-9]{10}$ ]]
cd "$RUNNER_TEMP"
case "$1" in
  seal)
    run=$GITHUB_RUN_ID
    attempt=$GITHUB_RUN_ATTEMPT
    [[ "$GITHUB_SHA" == "$EVB_RELEASE_TARGET_SHA" ]]
    ;;
  promote)
    run=$PAIRED_RUN
    [[ "$run" =~ ^[1-9][0-9]*$ ]]
    attempt=$(gh api "repos/$repo/actions/runs/$run" | jq -er \
      --arg repo "$repo" --arg sha "$EVB_RELEASE_TARGET_SHA" --arg path "$workflow" --arg run "$run" '
      select((.id|tostring) == $run and .repository.full_name == $repo and .head_repository.full_name == $repo
        and .event == "workflow_dispatch" and .path == $path and .head_branch == "main" and .head_sha == $sha
        and .status == "completed" and .conclusion == "success") | .run_attempt')
    ;;
  *) exit 2 ;;
esac
[[ "$attempt" =~ ^[1-9][0-9]*$ ]]

# Reconstruct the same statement from immutable artifact metadata on both runs.
# The run-scoped listing supplies IDs. Only this attempt's exact leg names qualify.
trap 'echo "::error::Incomplete or mismatched Stable evidence. Re-run all jobs in the paired rehearsal, or start a new one." >&2' ERR
gh api "repos/$repo/actions/runs/$run/artifacts?per_page=100" > paired-artifacts.json
jq -ceS \
  --arg sha "$EVB_RELEASE_TARGET_SHA" --arg version "$EVB_RELEASE_VERSION" \
  --arg team "$EVB_MACOS_DEVELOPER_TEAM_ID" --arg publisher "$EVB_WINDOWS_UPDATER_PUBLISHER" \
  --arg certificate "$EVB_ANDROID_SIGNING_CERT_SHA256" --arg otaKeys "$EVB_ANDROID_TRUSTED_OTA_KEYS" \
  --arg run "$run" --arg attempt "$attempt" '
  def artifact($name):
    [.artifacts[] | select(.name == $name)]
    | if length == 1 then .[0] else error("missing or duplicate package: "+$name) end
    | select(.expired == false and (.id|type) == "number" and (.id|tostring|test("^[1-9][0-9]*$"))
      and (.digest|test("^sha256:[0-9a-f]{64}$")))
    | {id:(.id|tostring),digest};
  def package($v;$prefix):
    . as $listing
    | artifact("native-release-"+$v+"-"+$attempt) + {version:$v,
        legs: ["mac-arm64","win-x64","win-arm64","linux-x64","linux-arm64"]
          | map(. as $leg | {key:$leg, value:($listing | artifact("stable-"+$leg+"-"+$prefix+$attempt))})
          | from_entries};
  select(.total_count == (.artifacts|length))
  | {run:$run,attempt:$attempt,commit:$sha,appleTeam:$team,windowsPublisher:$publisher,
     outgoing:package("0.1.999";"low_"),incoming:package($version;""),
     # Both pins are compiled into the APK. A changed one needs a new rehearsal.
     android:(artifact("EVB-Viewer-"+$version+"-android-arm64-unsigned-"+$attempt+".apk") + {certificate:$certificate,otaKeys:$otaKeys})}
  | select(([.android.id,.incoming.id,.outgoing.id,(.incoming.legs[]|.id),(.outgoing.legs[]|.id)] | unique | length) == 13)' paired-artifacts.json > paired-stable.json

if [[ "$1" == seal ]]; then
  jq -e --arg low "$OUTGOING_ID" --arg high "$INCOMING_ID" \
    --arg lowLegs "$OUTGOING_LEGS" --arg highLegs "$INCOMING_LEGS" \
    --arg lowHash "sha256:${OUTGOING_DIGEST#sha256:}" --arg highHash "sha256:${INCOMING_DIGEST#sha256:}" \
    --arg android "$ANDROID_ID" --arg androidHash "sha256:$ANDROID_SHA256" '
    def leg_ids($pkg): ["mac-arm64","win-x64","win-arm64","linux-x64","linux-arm64"] | map($pkg.legs[.].id);
    .android.id == $android and .android.digest == $androidHash and .outgoing.id == $low and .incoming.id == $high and
     leg_ids(.outgoing) == ($lowLegs|split(",")) and leg_ids(.incoming) == ($highLegs|split(",")) and
     .outgoing.digest == $lowHash and .incoming.digest == $highHash' paired-stable.json
  exit 0
fi

trap - ERR
gh attestation verify paired-stable.json --repo "$repo" --signer-workflow "$repo/$workflow" \
  --source-ref refs/heads/main --source-digest "$EVB_RELEASE_TARGET_SHA" --deny-self-hosted-runners --format json |
  jq -e --arg uri "https://github.com/$repo/actions/runs/$run/attempts/$attempt" \
    'any(.[]; .verificationResult.signature.certificate.runInvocationURI == $uri)'
id=$(jq -r .incoming.id paired-stable.json)
digest=$(jq -r .incoming.digest paired-stable.json)
gh api "repos/$repo/actions/artifacts/$id/zip" > incoming.zip
actual=$(sha256sum incoming.zip)
if [[ "sha256:${actual%% *}" != "$digest" ]]; then
  echo '::error::The desktop archive differs from the attested rehearsal.'
  exit 1
fi
unzip -q incoming.zip -d promoted

# Successful old paired runs without all five current-attempt installed receipts
# are not sufficient. Check the actual receipts, not just their artifact names.
trap 'echo "::error::Installed update evidence incomplete or mismatched. Re-run all jobs in the paired rehearsal." >&2' ERR
gh api "repos/$repo/releases/latest" > public-stable.json
public=$(jq -er 'select(.draft == false and .prerelease == false) | .tag_name | select(test("^v(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)$")) | ltrimstr("v")' public-stable.json)
for system in mac-arm64 win-x64 win-arm64 linux-x64 linux-arm64; do
  read -r receipt_id size receipt_digest < <(jq -er --arg name "installed-update-$system-$attempt" '
    [.artifacts[] | select(.name == $name)] | select(length == 1) | .[0]
    | select(.expired == false and (.id|tostring|test("^[1-9][0-9]*$")) and .size_in_bytes > 0
      and (.digest|test("^sha256:[0-9a-f]{64}$"))) | [.id,.size_in_bytes,.digest] | @tsv' paired-artifacts.json)
  gh api "repos/$repo/actions/artifacts/$receipt_id/zip" > receipt.zip
  actual=$(sha256sum receipt.zip)
  [[ "sha256:${actual%% *}" == "$receipt_digest" && "$size" -eq "$(wc -c < receipt.zip)" ]]
  [[ "$(unzip -Z1 receipt.zip)" == "$system.json" ]]
  unzip -p receipt.zip "$system.json" > installed-receipt.json
  case "$system" in
    mac-arm64) suffix=arm64.dmg ;;
    win-x64) suffix=x64-setup.exe ;;
    win-arm64) suffix=arm64-setup.exe ;;
    linux-x64) suffix=amd64.deb ;;
    linux-arm64) suffix=arm64.deb ;;
  esac
  jq -e --slurpfile pair paired-stable.json --slurpfile latest public-stable.json \
    --arg system "$system" --arg suffix "$suffix" --arg public "$public" '
    def sha: type == "string" and test("^[0-9a-f]{64}$");
    def package($asset;$version):
      ($asset.name == ("EVB-Viewer-"+$version+"-"+$suffix) and ($asset.sha256|sha))
      and (if $system == "mac-arm64" then
        $asset.zip.name == ("EVB-Viewer-"+$version+"-arm64.zip") and ($asset.zip.sha256|sha)
      else $asset.zip == null end);
    def published($proof):
      [$latest[0].assets[] | select(.state == "uploaded" and .size > 0
        and .name == $proof.name and .digest == ("sha256:"+$proof.sha256))] | length == 1;
    def leg($pkg): $pkg.legs[$system] + {version:$pkg.version};
    $pair[0] as $p
    | .schemaVersion == 1 and .commit == $p.commit and .system == $system and .result == "passed"
    and .routes == ["outgoing-to-public","public-to-incoming-replacement"]
    and .paired == ($p | {run,attempt,outgoing:leg(.outgoing),incoming:leg(.incoming)} + {publicVersion:$public})
    and package(.outgoing;$p.outgoing.version) and package(.incoming;$p.incoming.version)
    and package(.public;$public) and published(.public)
    and (if $system == "mac-arm64" then published(.public.zip) else true end)
    and (if ($system|startswith("win-")) then
      .installScope == "current user" and .notCovered == ["all users, with elevation"]
    else true end)' installed-receipt.json >/dev/null
  while IFS=$'\t' read -r name digest; do
    actual=$(sha256sum "promoted/$name")
    [[ "${actual%% *}" == "$digest" ]]
  done < <(jq -r '.incoming | ., (.zip // empty) | [.name,.sha256] | @tsv' installed-receipt.json)
done

# The signing job fetches this ID and checks these bytes before it signs.
jq -r '.android | "android_id=\(.id)\nandroid_sha256=\(.digest | ltrimstr("sha256:"))"' paired-stable.json >> "$GITHUB_OUTPUT"
