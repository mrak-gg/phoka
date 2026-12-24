#!/bin/sh
# Builds dist/Phoka.ipa on a Mac with Xcode 16 or newer. It is unsigned: a sideloading tool signs it for your phone.
set -e
cd "$(dirname "$0")"
command -v xcodebuild >/dev/null && xcodebuild -version >/dev/null 2>&1 || {
    echo "Xcode is missing. Install it from the App Store, then: sudo xcode-select -s /Applications/Xcode.app" >&2
    exit 1
}
xcodebuild -project Phoka.xcodeproj -target Phoka -configuration Release -sdk iphoneos \
    SYMROOT="$PWD/build" OBJROOT="$PWD/build/obj" CODE_SIGNING_ALLOWED=NO build
rm -rf build/ipa
mkdir -p build/ipa/Payload ../dist
cp -R build/Release-iphoneos/Phoka.app build/ipa/Payload/
rm -f ../dist/Phoka.ipa
(cd build/ipa && zip -qr ../../../dist/Phoka.ipa Payload)
echo "dist/Phoka.ipa"
