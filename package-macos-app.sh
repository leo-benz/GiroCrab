#!/usr/bin/env bash
# Builds a distributable GiroCrab.app (ad-hoc signed) and zips it:
#   dist/GiroCrab.app
#   dist/GiroCrab-macOS-arm64.zip
#
#   ./package-macos-app.sh --test-copy   # dist-test/GiroCrab Test.app instead: installs next to the
#                                        # normal app with its own vault, keychain items and iCloud
#                                        # Drive folder (AppVariant.swift); no updates, no link scheme.
#                                        # GIROCRAB_SIGN_IDENTITY: identity that stays the same between
#                                        # builds, so the keychain does not ask again after each one.
#   ./package-macos-app.sh --fork        # dist-fork/GiroCrab.app: takes the place of the normal app (same
#                                        # bundle id, so same vault and settings) without in-app updates,
#                                        # which would replace it with the official release.
#                                        # GIROCRAB_SIGN_IDENTITY as above.
#
# Requirements: macOS 15+, Xcode 16+, rustup (aarch64-apple-darwin)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT"

TEST_COPY=0; FORK=0
case "${1:-}" in
  "") ;;
  --test-copy) TEST_COPY=1 ;;
  --fork) FORK=1 ;;
  *) echo "unknown option: $1" >&2; exit 2 ;;
esac

DIST=dist; APP_NAME="GiroCrab"; BUNDLE_ID="app.girocrab.mac"
if [ "$TEST_COPY" = 1 ]; then DIST=dist-test; APP_NAME="GiroCrab Test"; BUNDLE_ID="app.girocrab.mac.test"; fi
if [ "$FORK" = 1 ]; then DIST=dist-fork; fi
APP="$DIST/$APP_NAME.app"
ZIP="dist/GiroCrab-macOS-arm64.zip"
VERSION="${GIROCRAB_VERSION:-$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)}"
VERSION="${VERSION:-0.0.0}"
# CFBundleVersion: what Sparkle compares. Stable releases use the plain version;
# notarize.sh passes X.Y.ZbN for betas (sorts before X.Y.Z) and
# <last tag's version>.<UTC timestamp> for nightlies (sorts after that tag and
# before the next beta/stable) – verified against Sparkle's version comparator.
BUILD_VERSION="${GIROCRAB_BUILD_VERSION:-$VERSION}"

# In-app updates (Sparkle). Enabled only when the EdDSA public key is known:
# env GIROCRAB_SPARKLE_PUBLIC_KEY or scripts/sparkle-public-ed-key.txt (one line,
# from Sparkle's generate_keys). Without it the updater stays off entirely.
SPARKLE_PUBLIC_KEY="${GIROCRAB_SPARKLE_PUBLIC_KEY:-}"
if [ -z "$SPARKLE_PUBLIC_KEY" ] && [ -f scripts/sparkle-public-ed-key.txt ]; then
  SPARKLE_PUBLIC_KEY="$(tr -d '[:space:]' < scripts/sparkle-public-ed-key.txt)"
fi
# One signed feed for all channels, attached to the latest stable release
# (GitHub's "latest" never points at a pre-release or draft). Beta/nightly
# items are filtered by Sparkle channel in the app.
# A test copy or fork must not replace itself with the official release.
if [ "$TEST_COPY" = 1 ] || [ "$FORK" = 1 ]; then SPARKLE_PUBLIC_KEY=""; fi
SPARKLE_FEED_URL="${GIROCRAB_SPARKLE_FEED_URL:-https://github.com/GiroCrab/GiroCrab/releases/latest/download/appcast.xml}"

# Skip the Rust build when generated/ already matches sources, release profile and
# FinTS product ID (e.g. notarize.sh --ios built it just before).
if ./build-xcframework.sh --check --strict-env 2>/dev/null; then
  echo "==> XCFramework is up to date — skipping rebuild"
else
  echo "==> Building Rust core + UniFFI bindings (release)"
  ./build-xcframework.sh --macos-only
fi

echo "==> Building Swift app (release)"
MACOS_MIN_VERSION=15.0 # Keep in sync with GiroCrabApp/Package.swift.
MACOS_SDK_VERSION="$(xcrun --sdk macosx --show-sdk-version)"
# Swift Build can record the deployment target as the SDK version. macOS
# uses the linked SDK version to choose the native toolbar appearance.
SWIFT_APP_ARGS=(-c release --product GiroCrabMac
  -Xlinker -platform_version -Xlinker macos -Xlinker "$MACOS_MIN_VERSION" -Xlinker "$MACOS_SDK_VERSION")
(cd GiroCrabApp && swift build "${SWIFT_APP_ARGS[@]}")
BIN_DIR="$(cd GiroCrabApp && swift build "${SWIFT_APP_ARGS[@]}" --show-bin-path)"
LINKED_SDK_VERSION="$(xcrun vtool -show-build "$BIN_DIR/GiroCrabMac" | awk '$1 == "sdk" { print $2 }')"
if ! awk -v linked="$LINKED_SDK_VERSION" -v expected="$MACOS_SDK_VERSION" 'BEGIN {
  split(linked, l, "."); split(expected, e, ".");
  exit !(linked != "" && l[1]+0 == e[1]+0 && l[2]+0 == e[2]+0 && l[3]+0 == e[3]+0);
}'; then
  echo "error: GiroCrabMac linked SDK ${LINKED_SDK_VERSION:-unknown}; expected $MACOS_SDK_VERSION" >&2
  exit 1
fi
echo "==> Linked macOS SDK: $LINKED_SDK_VERSION (minimum: $MACOS_MIN_VERSION)"

# MCP adapter for AI assistants (#136): a small stdio helper the user's MCP client
# starts. Shipped in Contents/Helpers, signed by sign-app.sh like any nested Mach-O.
# Same toolchain, target and deployment target as the core (scripts/rust-toolchain.sh).
echo "==> Building MCP adapter (release)"
MCP_TARGET_DIR="${GIROCRAB_TARGET_DIR:-$ROOT/target/apple}"
source scripts/rust-toolchain.sh
"$CARGO" build --release -q -p girocrab-mcp --target "$MAC_TARGET" --target-dir "$MCP_TARGET_DIR"

echo "==> Assembling $APP"
rm -rf "$DIST"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN_DIR/GiroCrabMac" "$APP/Contents/MacOS/GiroCrabMac"
mkdir -p "$APP/Contents/Helpers"
cp "$MCP_TARGET_DIR/$MAC_TARGET/release/girocrab-mcp" "$APP/Contents/Helpers/girocrab-mcp"

echo "==> Embedding Sparkle.framework"
SPARKLE_SRC=""
for c in "$BIN_DIR/Sparkle.framework" "$BIN_DIR/PackageFrameworks/Sparkle.framework" \
         GiroCrabApp/.build/artifacts/sparkle/Sparkle/Sparkle.xcframework/macos-arm64_x86_64/Sparkle.framework; do
  if [ -d "$c" ]; then SPARKLE_SRC="$c"; break; fi
done
[ -n "$SPARKLE_SRC" ] || { echo "error: Sparkle.framework not found next to $BIN_DIR" >&2; exit 1; }
mkdir -p "$APP/Contents/Frameworks"
ditto "$SPARKLE_SRC" "$APP/Contents/Frameworks/Sparkle.framework"
# The XPC services are only for sandboxed apps; GiroCrab is not sandboxed.
rm -rf "$APP/Contents/Frameworks/Sparkle.framework/Versions/B/XPCServices" \
       "$APP/Contents/Frameworks/Sparkle.framework/XPCServices"
install_name_tool -add_rpath "@executable_path/../Frameworks" "$APP/Contents/MacOS/GiroCrabMac"

# App icon: rendered on every build from the master artwork into the macOS
# squircle grid (transparent outside, verified by the script), so the bundle and
# the disk image never ship a stale icon or one macOS puts on a grey plate.
ICON_MASTER="GiroCrabApp/Branding/AppIcon-master.png"
echo "==> Rendering AppIcon.icns from $ICON_MASTER"
ICON_TMP="$(mktemp -d)"
trap 'rm -rf "$ICON_TMP"' EXIT
swift scripts/make-app-icon.swift "$ICON_MASTER" "$ICON_TMP/AppIcon.iconset" --iconset
iconutil -c icns "$ICON_TMP/AppIcon.iconset" -o "$APP/Contents/Resources/AppIcon.icns"
ICON_KEY="    <key>CFBundleIconFile</key><string>AppIcon</string>"

SPARKLE_KEYS=""
if [ -n "$SPARKLE_PUBLIC_KEY" ]; then
  echo "==> In-app updates enabled (feed: $SPARKLE_FEED_URL)"
  SPARKLE_KEYS="    <key>SUFeedURL</key><string>${SPARKLE_FEED_URL}</string>
    <key>SUPublicEDKey</key><string>${SPARKLE_PUBLIC_KEY}</string>
    <key>SUVerifyUpdateBeforeExtraction</key><true/>
    <key>SURequireSignedFeed</key><true/>
    <key>SUEnableSystemProfiling</key><false/>
    <key>SUEnableInstallerLauncherService</key><false/>"
else
  echo "==> In-app updates disabled (no Sparkle public key configured)"
fi

# Build time (UTC). The banking policy bundled below counts for 90 days
# from here on devices that never reached GitHub (docs/banking-policy.md).
BUILD_DATE="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>${APP_NAME}</string>
    <key>CFBundleDisplayName</key><string>${APP_NAME}</string>
    <key>CFBundleIdentifier</key><string>${BUNDLE_ID}</string>
    <key>CFBundleExecutable</key><string>GiroCrabMac</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleDevelopmentRegion</key><string>de</string>
    <key>CFBundleLocalizations</key><array><string>de</string><string>en</string></array>
    <key>CFBundleShortVersionString</key><string>${VERSION}</string>
    <key>CFBundleVersion</key><string>${BUILD_VERSION}</string>
    <key>CFBundleURLTypes</key><array><dict>
      <key>CFBundleURLName</key><string>app.girocrab.link</string>
      <key>CFBundleURLSchemes</key><array><string>girocrab</string></array>
    </dict></array>
    <key>LSMinimumSystemVersion</key><string>${MACOS_MIN_VERSION}</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSFaceIDUsageDescription</key><string>GiroCrab nutzt Face ID / Touch ID, um Ihren verschlüsselten Tresor zu entsperren.</string>
    <key>NSPrincipalClass</key><string>NSApplication</string>
    <key>GiroCrabDistribution</key><string>developer-id</string>
    <key>GiroCrabBuildDate</key><string>${BUILD_DATE}</string>
    <key>UTExportedTypeDeclarations</key>
    <array>
        <dict>
            <key>UTTypeIdentifier</key><string>de.girocrab.transactions</string>
            <key>UTTypeDescription</key><string>GiroCrab Buchungen</string>
            <key>UTTypeConformsTo</key><array><string>public.json</string></array>
        </dict>
        <dict>
            <key>UTTypeIdentifier</key><string>de.girocrab.backup</string>
            <key>UTTypeDescription</key><string>GiroCrab-Sicherung</string>
            <key>UTTypeConformsTo</key><array><string>public.data</string></array>
            <key>UTTypeTagSpecification</key><dict><key>public.filename-extension</key><array><string>girocrab-backup</string></array></dict>
        </dict>
    </array>
${ICON_KEY}
${SPARKLE_KEYS}
</dict>
</plist>
PLIST
# girocrab:// links stay with the normal app
if [ "$TEST_COPY" = 1 ]; then plutil -remove CFBundleURLTypes "$APP/Contents/Info.plist"; fi

# Banking policy floor (docs/banking-policy.md): notarize.sh downloads the
# current signed policy into build/banking-policy before packaging. It is
# only a lower bound for fresh installs; the app still checks online.
POLICY_DIR="${GIROCRAB_BANKING_POLICY_DIR:-build/banking-policy}"
if [[ -f "$POLICY_DIR/banking-policy.json" && -f "$POLICY_DIR/banking-policy.json.sig" ]]; then
  echo "==> Bundling banking policy (floor)"
  cp "$POLICY_DIR/banking-policy.json" "$POLICY_DIR/banking-policy.json.sig" "$APP/Contents/Resources/"
  if [[ -f "$POLICY_DIR/banking-policy.json.mldsa65.sig" ]]; then
    cp "$POLICY_DIR/banking-policy.json.mldsa65.sig" "$APP/Contents/Resources/"
  fi
fi

# UI translations: the SwiftUI code looks strings up in Bundle.main (this bundle).
echo "==> Compiling localisations"
xcrun xcstringstool compile GiroCrabApp/Xcode/App/Localizable.xcstrings --output-directory "$APP/Contents/Resources"
# InfoPlist: only English; German stays the Info.plist value above.
xcrun xcstringstool compile GiroCrabApp/Xcode/App/InfoPlist.xcstrings --language en --output-directory "$APP/Contents/Resources"

if [ "$TEST_COPY" = 1 ] || [ "$FORK" = 1 ]; then
  echo "==> Signing the local build"
  scripts/sign-app.sh "${GIROCRAB_SIGN_IDENTITY:--}" "$APP"
  echo "Done: $APP"
  exit 0
fi

echo "==> Ad-hoc signing"
scripts/sign-app.sh - "$APP"

echo "==> Zipping"
ditto -c -k --keepParent "$APP" "$ZIP"

echo "Done: $ZIP"
