#!/usr/bin/env bash
set -euo pipefail
umask 077
dir="$(mktemp -d)"
chain="$dir/signing.keychain-db"
pw="$(openssl rand -hex 32)"
widget_path=""
profile_path=""
cleanup() {
  security delete-keychain "$chain" >/dev/null 2>&1 || true
  if [[ -n "$profile_path" ]]; then rm -f "$profile_path"; fi
  if [[ -n "$widget_path" ]]; then rm -f "$widget_path"; fi
  rm -rf "$dir"
}
trap cleanup EXIT
security create-keychain -p "$pw" "$chain"
security unlock-keychain -p "$pw" "$chain"
security list-keychains -d user -s "$chain" "$HOME/Library/Keychains/login.keychain-db"
printf %s "$CERT" | base64 -D > "$dir/distribution.p12"
security import "$dir/distribution.p12" -k "$chain" -P "$PASSWORD" -T /usr/bin/codesign >/dev/null
security set-key-partition-list -S apple-tool:,apple: -s -k "$pw" "$chain" >/dev/null
printf %s "$PROFILE" | base64 -D > "$dir/profile"
security cms -D -i "$dir/profile" > "$dir/profile.plist"
uuid="$(/usr/libexec/PlistBuddy -c 'Print UUID' "$dir/profile.plist")"
profile_path="$HOME/Library/Developer/Xcode/UserData/Provisioning Profiles/$uuid.mobileprovision"
mkdir -p "$(dirname "$profile_path")"
cp "$dir/profile" "$profile_path"
printf '%s\n' "$KEY_P8" > "$dir/AuthKey_$KEY_ID.p8"
printf %s "$WIDGET_PROFILE" | base64 -D > "$dir/widget-profile"
security cms -D -i "$dir/widget-profile" > "$dir/widget.plist"
widget_uuid="$(/usr/libexec/PlistBuddy -c 'Print UUID' "$dir/widget.plist")"
widget_path="$(dirname "$profile_path")/$widget_uuid.mobileprovision"
cp "$dir/widget-profile" "$widget_path"
export PROFILE_UUID="$uuid" WIDGET_PROFILE_UUID="$widget_uuid"
xcodegen generate
xcodebuild -project TammaCompanion.xcodeproj -scheme TammaCompanion -configuration Release \
  -destination 'generic/platform=iOS' -archivePath "$dir/app.xcarchive" DEVELOPMENT_TEAM="$APPLE_TEAM_ID" \
  CURRENT_PROJECT_VERSION="$GITHUB_RUN_NUMBER" COMPANION_PROFILE="$uuid" ACTIVITY_PROFILE="$widget_uuid" CODE_SIGN_STYLE=Manual \
  CODE_SIGN_IDENTITY="Apple Distribution" archive
python3 - "$dir/options.plist" <<'PY'
import os, plistlib, sys
with open(sys.argv[1], "wb") as f:
    plistlib.dump(dict(method="app-store-connect", destination="upload", signingStyle="manual",
                       teamID=os.environ["APPLE_TEAM_ID"], provisioningProfiles={
                           "app.tamma.companion": os.environ["PROFILE_UUID"],
                           "app.tamma.companion.activity": os.environ["WIDGET_PROFILE_UUID"]}), f)
PY
xcodebuild -exportArchive -archivePath "$dir/app.xcarchive" -exportOptionsPlist "$dir/options.plist" \
  -exportPath "$dir/export" -authenticationKeyPath "$dir/AuthKey_$KEY_ID.p8" \
  -authenticationKeyID "$KEY_ID" -authenticationKeyIssuerID "$ISSUER"
